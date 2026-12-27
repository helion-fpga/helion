//! Hard blocks for the Xilinx 7-series back end (off unless [`super::set_hard`]):
//! memories become `RAMB18E1` / `RAMB36E1` cells, and instances of device
//! primitives (`DSP48E1`, `MMCME2_ADV`, ...) pass through as cells.
//!
//! A memory is an unpacked array with one dimension. It goes to block RAM
//! when every use is `mem[addr]`, it is written only in clocked processes
//! (whole elements or whole bytes of one), and each read is either loaded
//! straight into a register (`q <= mem[a]`, optionally under an enable) or
//! taken through an address register (`assign q = mem[a_q]`). Anything
//! else, including a read with no register in front of it, is built from
//! flops as before: elaboration is rerun with that memory excluded.
//!
//! A read register may also carry a synchronous reset (`RSTRAM`, with the
//! reset value in `SRVAL_A`/`SRVAL_B`), and a second register stage loading
//! the first folds into the output register (`DOx_REG`). Element bits past
//! a port's data width ride the parity pins (`DIP`/`DOP`, contents in
//! `INITP_xx`), and a 72-bit simple-dual-port memory is one `RAMB36E1` in
//! `SDP` mode (read on A, write on B).
//!
//! Semantics kept exactly: a registered read sees the contents before the
//! clock edge (`READ_FIRST`); a read through an address register sees the
//! write of the same edge when it shares the write's address
//! (`WRITE_FIRST`), and a memory with such a read may have no other write.
//! Initial contents come from declarations, `initial` blocks and
//! `$readmemh` / `$readmemb`.

use super::ast::*;
use super::dag::{bits_for_u, Op, N};
use super::elab::{Elab, Sig, Ty, R};
use super::exec::{Env, LStep, Lv, Mode, Root};
use super::lower::{Drv, Hard, Reg};
use std::collections::{HashMap, HashSet};

/// Marks an error that asks for a rerun with one memory built from flops.
pub const RETRY: &str = "\u{1}flops:";

/// Memories smaller than this are not block RAM (LUT RAM, see [`super::lutram`]).
pub const MIN_BITS: u32 = 1024;

/// Memories smaller than this stay in flops. There is no floor any more:
/// a multi-element array of any total size builds as LUT RAM (a cell holds
/// at least 32 entries, and the unused INIT bits read 0); a one-element
/// array is still not a memory candidate (see `mem_candidate`).
const MIN_LUTRAM_BITS: u32 = 1;

pub struct WPort {
    proc: u32,
    pub(super) clk: N,
    pub(super) neg: bool,
    pub(super) addr: N,
    /// Hidden signals: write data (element wide) and byte enables.
    pub(super) wd: u32,
    pub(super) we: u32,
}

pub struct RPort {
    /// Clocked process of a registered read; `None` outside one.
    proc: Option<(u32, N, bool)>,
    pub(super) addr: N,
    /// Hidden signal standing for the value read.
    pub(super) r: u32,
}

pub struct Mem {
    pub(super) sig: u32,
    pub(super) depth: u32,
    pub(super) ew: u32,
    pub(super) lo: i64,
    pub(super) w: Vec<WPort>,
    pub(super) r: Vec<RPort>,
    /// Some write covers only part of an element (whole bytes).
    pub(super) partial: bool,
}

#[derive(Default)]
pub struct MemState {
    pub on: bool,
    /// Memories to build from flops (flattened names).
    pub no_bram: HashSet<String>,
    pub(super) mems: Vec<Mem>,
    of_sig: HashMap<u32, usize>,
    hidden: HashSet<u32>,
    /// Hidden write data: its value where nothing is written does not matter.
    dont_care: HashSet<u32>,
    /// The clocked process being run: (number, clock, falling edge).
    pub proc: Option<(u32, N, bool)>,
    nproc: u32,
    /// (memory, process) pairs with a blocking write.
    blocking: HashSet<(usize, u32)>,
    /// Set when an `initial` block took a branch that depends on a value.
    pub init_branch: bool,
    /// Wire -> the hidden read value it wholly is (`assign t = mem[a]`).
    alias: HashMap<u32, u32>,
}

/// A port of the block RAM as built.
struct LPort {
    clk: N,
    addr: N,
    write: Option<usize>,
    read: Option<Out>,
    write_first: bool,
}

/// A synchronous reset: (reset node, reset value bits).
type SyncRst = (N, Vec<bool>);

/// A second register stage that can fold into the RAM's output register
/// (`DOx_REG`): it loads the first stage whole.
struct Pipe {
    /// The second-stage register signal.
    q: u32,
    /// Its load enable.
    en: N,
    /// Its synchronous reset, if any.
    rst: Option<SyncRst>,
}

enum Out {
    /// Registered read into register signal `q`, loading when `en`.
    /// `rst` is a synchronous reset on the output latch (`RSTRAM`);
    /// `pipe` is a second register stage folded into the output register.
    Reg { q: u32, en: N, rst: Option<SyncRst>, pipe: Option<Pipe> },
    /// Read through an address register: hidden signal `r` shows the data.
    Direct { r: u32, init_addr: u64 },
}

fn clog2(x: u64) -> u32 {
    bits_for_u(x.saturating_sub(1) as u128)
}

fn hex(bits: &[bool]) -> String {
    let w = bits.len();
    let digits = w.div_ceil(4).max(1);
    let mut s = String::with_capacity(digits);
    for d in (0..digits).rev() {
        let mut v = 0;
        for b in 0..4 {
            if bits.get(d * 4 + b).copied().unwrap_or(false) {
                v |= 1 << b;
            }
        }
        s.push(char::from_digit(v, 16).unwrap().to_ascii_uppercase());
    }
    format!("{w}'h{s}")
}

impl Elab {
    pub fn next_proc(&mut self, clocked: Option<(N, bool)>) {
        self.mem.nproc += 1;
        self.mem.proc = clocked.map(|(c, n)| (self.mem.nproc, c, n));
    }

    pub fn is_hidden(&self, sig: u32) -> bool {
        self.mem.hidden.contains(&sig)
    }

    pub fn mem_of(&self, sig: u32) -> Option<usize> {
        self.mem.of_sig.get(&sig).copied()
    }

    pub fn mem_sig(&self, m: usize) -> u32 {
        self.mem.mems[m].sig
    }

    /// The memory an indexed name refers to, if it is one.
    pub fn mem_base(&mut self, b: &Expr, sc: usize) -> R<Option<usize>> {
        if self.mem.of_sig.is_empty() {
            return Ok(None);
        }
        let Expr::Id(path) = b else { return Ok(None) };
        Ok(match self.lookup_path(sc, path)? {
            super::elab::Sym::Sig(s) => self.mem_of(s),
            _ => None,
        })
    }

    pub fn retry<X>(&self, m: usize, why: &str) -> R<X> {
        // A memory too small for block RAM went to flops before LUT RAM existed: no warning for it.
        let quiet = if self.sigs[self.mem.mems[m].sig as usize].ty.w() < MIN_BITS { "\u{2}" } else { "" };
        Err(format!("{RETRY}{}\u{1}{quiet}{why}", self.sigs[self.mem.mems[m].sig as usize].name))
    }

    pub(super) fn hidden_sig(&mut self, name: String, w: u32) -> u32 {
        self.sigs.push(Sig { debug: false, allow_comb_loop: false, ps7_dedicated: false, hier: name.clone(), name, ty: Ty::bits(w, false), drv: vec![Drv::None; w as usize], init: vec![false; w as usize], line: self.line });
        let id = self.sigs.len() as u32 - 1;
        self.mem.hidden.insert(id);
        id
    }

    /// Called for every declared signal: a one-dimensional unpacked array of
    /// at least `MIN_LUTRAM_BITS` becomes a memory candidate.
    pub fn mem_candidate(&mut self, sig: u32) {
        if !self.mem.on || self.mem.no_bram.contains(&self.sigs[sig as usize].name) {
            return;
        }
        let Ty::Array { elem, lo, hi, packed: false, .. } = &*self.sigs[sig as usize].ty else { return };
        if matches!(&**elem, Ty::Array { packed: false, .. }) || self.sigs[sig as usize].ty.w() < MIN_LUTRAM_BITS || hi == lo {
            return;
        }
        let m = Mem { sig, depth: (hi - lo + 1) as u32, ew: elem.w(), lo: *lo, w: Vec::new(), r: Vec::new(), partial: false };
        self.mem.of_sig.insert(sig, self.mem.mems.len());
        self.mem.mems.push(m);
    }

    /// Element number (0 for the lowest index) of index value `i`.
    pub fn mem_addr(&mut self, m: usize, i: N, signed: bool) -> N {
        let lo = self.mem.mems[m].lo;
        if lo == 0 && !signed {
            return i;
        }
        let w = self.dag.w(i).max(bits_for_u(lo.unsigned_abs() as u128)) + 2;
        let x = self.dag.ext(i, w, signed);
        let k = self.kint(lo, w);
        self.dag.sub(x, k)
    }

    /// `mem[i]` as a value.
    pub fn mem_read(&mut self, m: usize, i: &Expr, sc: usize, env: &mut Env) -> R<N> {
        let iv = self.eval_self(i, sc, env)?;
        let addr = self.mem_addr(m, iv.n, iv.ty.signed());
        let (sig, ew, depth) = (self.mem.mems[m].sig, self.mem.mems[m].ew, self.mem.mems[m].depth);
        if env.mode == Mode::Init {
            let Some(a) = self.dag.const_u128(addr).filter(|a| *a < depth as u128) else { return self.err("initial block: memory index is not constant or out of range") };
            let off = self.mem_bit(m, a as u32) as usize;
            let bits = self.sigs[sig as usize].init[off..off + ew as usize].to_vec();
            return Ok(self.dag.konst(bits));
        }
        let proc = if env.mode == Mode::Seq { self.mem.proc } else { None };
        if let Some((p, ..)) = proc {
            if self.mem.blocking.contains(&(m, p)) {
                return self.retry(m, "it is read after a blocking write in the same block");
            }
        }
        let key = proc.map(|p| p.0);
        let r = match self.mem.mems[m].r.iter().find(|r| r.proc.map(|p| p.0) == key && r.addr == addr) {
            Some(r) => r.r,
            None => {
                let k = self.mem.mems[m].r.len();
                let name = format!("{}__rd{k}", self.sigs[sig as usize].name);
                let r = self.hidden_sig(name, ew);
                self.mem.mems[m].r.push(RPort { proc, addr, r });
                r
            }
        };
        Ok(self.dag.read(r, ew))
    }

    /// Bit offset of element `a` in the memory signal.
    fn mem_bit(&self, m: usize, a: u32) -> u32 {
        let mm = &self.mem.mems[m];
        self.sigs[mm.sig as usize].ty.offset(mm.lo + a as i64).unwrap()
    }

    /// Write `v` through `lv` (rooted at memory `m`, first step the element).
    pub(super) fn mem_write(&mut self, m: usize, lv: &Lv, v: N, nonblocking: bool, env: &mut Env) -> R<()> {
        let ew = self.mem.mems[m].ew;
        if lv.steps.is_empty() {
            // The whole memory is written at once (no element index): not a
            // RAM write port. Decline the memory so it is built from flops
            // instead of indexing past the end of the step list.
            return self.retry(m, "the whole memory is written");
        }
        let LStep::Elem { idx: addr, .. } = lv.steps[0] else { return self.retry(m, "an element is written without an index") };
        // A variable indexed part-select (`mem[a][off +: w]`) is a Slide
        // step: expand it into one write per byte lane (see
        // `mem_write_slide`). Anything else variable still goes to flops.
        if env.mode == Mode::Seq && let [LStep::Slide { off, w: sw }] = &lv.steps[1..] {
            return self.mem_write_slide(m, addr, *off, *sw, v, nonblocking, env);
        }
        let (mut lo, mut w) = (0, ew);
        for s in &lv.steps[1..] {
            let LStep::Fixed(l, sw) = s else { return self.retry(m, "a variable part of an element is written") };
            lo += l;
            w = *sw;
        }
        if env.mode == Mode::Init {
            let Some(a) = self.dag.const_u128(addr).filter(|a| *a < self.mem.mems[m].depth as u128) else {
                return self.err("initial block: memory index is not constant or out of range");
            };
            let Some(bits) = self.dag.as_const(v).map(|b| b.to_vec()) else { return self.err("initial block: the value is not constant") };
            let off = (self.mem_bit(m, a as u32) + lo) as usize;
            let sig = self.mem.mems[m].sig as usize;
            self.sigs[sig].init[off..off + w as usize].copy_from_slice(&bits);
            return Ok(());
        }
        if self.mem.proc.filter(|_| env.mode == Mode::Seq).is_none() {
            return self.retry(m, "it is written outside a clocked process");
        }
        if !(lo == 0 && w == ew) && !(lo % 8 == 0 && (w % 8 == 0 || lo + w == ew)) {
            return self.retry(m, "part of an element that is not whole bytes is written");
        }
        let (wd, we) = self.mem_write_port(m, addr, !(lo == 0 && w == ew), nonblocking, env)?;
        let lv_d = Lv { root: Root::Sig(wd), steps: vec![LStep::Fixed(lo, w)], ty: Ty::bits(w, false) };
        self.store_lv(&lv_d, v, true, env)?;
        let (b0, b1) = (lo / 8, (lo + w).div_ceil(8));
        let ones = self.dag.ones(b1 - b0);
        let lv_e = Lv { root: Root::Sig(we), steps: vec![LStep::Fixed(b0, b1 - b0)], ty: Ty::bits(b1 - b0, false) };
        self.store_lv(&lv_e, ones, true, env)
    }

    /// Register (or find) the write port for the current clocked process at
    /// `addr`, and return its hidden write-data and byte-enable signals.
    /// `partial` marks the memory as partly written. A blocking write marks
    /// the (memory, process) pair so a later read in the same block declines
    /// the memory. The caller has already checked the write is in a
    /// clocked process.
    fn mem_write_port(&mut self, m: usize, addr: N, partial: bool, nonblocking: bool, env: &mut Env) -> R<(u32, u32)> {
        let ew = self.mem.mems[m].ew;
        let Some((p, clk, neg)) = self.mem.proc.filter(|_| env.mode == Mode::Seq) else {
            return self.retry(m, "it is written outside a clocked process");
        };
        if !nonblocking {
            self.mem.blocking.insert((m, p));
        }
        self.mem.mems[m].partial |= partial;
        let nb = ew.div_ceil(8);
        let k = match self.mem.mems[m].w.iter().position(|x| x.proc == p && x.addr == addr) {
            Some(k) => k,
            None => {
                let k = self.mem.mems[m].w.len();
                let name = self.sigs[self.mem.mems[m].sig as usize].name.clone();
                let wd = self.hidden_sig(format!("{name}__wd{k}"), ew);
                self.mem.dont_care.insert(wd);
                let we = self.hidden_sig(format!("{name}__we{k}"), nb);
                self.mem.mems[m].w.push(WPort { proc: p, clk, neg, addr, wd, we });
                k
            }
        };
        Ok((self.mem.mems[m].w[k].wd, self.mem.mems[m].w[k].we))
    }

    /// Whether the bit offset `off` is provably a multiple of 8: a constant
    /// multiple of 8, a shift left by at least 3, a multiple-of-8 multiply,
    /// a sum or difference of aligned offsets, or a concatenation ending in
    /// at least three zero bits.
    fn slide_aligned(&self, off: N) -> bool {
        match self.dag.op(off).clone() {
            Op::Const(b) => super::dag::to_u128(&b).is_some_and(|v| v % 8 == 0),
            Op::Shl(_, amt) => self.dag.const_u128(amt).is_some_and(|k| k >= 3),
            Op::Mul(a, b) => [a, b].iter().any(|&x| self.dag.const_u128(x).is_some_and(|v| v % 8 == 0)),
            Op::Add(a, b) => self.slide_aligned(a) && self.slide_aligned(b),
            Op::Sub(a, b) => self.slide_aligned(a) && self.dag.const_u128(b).is_some_and(|v| v % 8 == 0),
            Op::Concat(parts) => {
                let mut zeros = 0u32;
                for p in parts.iter().rev() {
                    match self.dag.as_const(*p) {
                        Some(bits) if bits.iter().all(|b| !b) => zeros += bits.len() as u32,
                        _ => break,
                    }
                    if zeros >= 3 {
                        return true;
                    }
                }
                false
            }
            _ => false,
        }
    }

    /// A variable byte part-select write (`mem[a][off +: w] <= v`) in a
    /// clocked process. The slide must cover a whole number of bytes at a
    /// byte-aligned offset that fits the element; each byte lane then gets
    /// its own write, enabled only where the slide covers that lane, so the
    /// LUT RAM byte lanes carry the write exactly. The fit condition
    /// (`off + w <= ew`) matches `write`'s all-or-nothing slide: a window
    /// that would run past the element writes nothing.
    #[allow(clippy::too_many_arguments)]
    fn mem_write_slide(&mut self, m: usize, addr: N, off: N, w: u32, v: N, nonblocking: bool, env: &mut Env) -> R<()> {
        let ew = self.mem.mems[m].ew;
        if w == 0 || w > ew || !w.is_multiple_of(8) || !self.slide_aligned(off) {
            return self.retry(m, "a variable part of an element is written");
        }
        let (wd, we) = self.mem_write_port(m, addr, true, nonblocking, env)?;
        let nb = ew.div_ceil(8);
        let sb = w / 8; // slide bytes
        let ow = self.dag.w(off).max(bits_for_u((nb * 8) as u128)).max(bits_for_u(ew as u128));
        let offx = self.dag.zext(off, ow);
        let lim = self.dag.kval((ew - w + 1) as u128, ow);
        let fit = self.dag.ult(offx, lim);
        for b in 0..nb {
            // A slide byte can never land in a short last lane: the window
            // is byte-aligned and whole bytes, so it would run past the
            // element and the fit condition already refuses the write.
            if ew - b * 8 < 8 {
                continue;
            }
            // Lane b takes slide byte k when the offset is (b - k) bytes in.
            let mut hit = self.dag.bit(false);
            let mut data = self.dag.zero(8);
            for k in 0..sb {
                if k > b {
                    break;
                }
                let kv = self.dag.kval(((b - k) * 8) as u128, ow);
                let eq = self.dag.eq(offx, kv);
                hit = self.dag.or(hit, eq);
                let vb = self.dag.slice(v, k * 8, 8);
                data = self.dag.mux(eq, vb, data);
            }
            let hit = self.dag.and(fit, hit);
            let cur_wd = env.nba.get(&wd).copied().or_else(|| env.sig.get(&wd).copied()).unwrap_or_else(|| self.dag.read(wd, ew));
            let old = self.dag.slice(cur_wd, b * 8, 8);
            let lane_v = self.dag.mux(hit, data, old);
            let lv_d = Lv { root: Root::Sig(wd), steps: vec![LStep::Fixed(b * 8, 8)], ty: Ty::bits(8, false) };
            self.store_lv(&lv_d, lane_v, true, env)?;
            let cur_we = env.nba.get(&we).copied().or_else(|| env.sig.get(&we).copied()).unwrap_or_else(|| self.dag.read(we, nb));
            let old_e = self.dag.slice(cur_we, b, 1);
            let one = self.dag.bit(true);
            let lane_e = self.dag.mux(hit, one, old_e);
            let lv_e = Lv { root: Root::Sig(we), steps: vec![LStep::Fixed(b, 1)], ty: Ty::bits(1, false) };
            self.store_lv(&lv_e, lane_e, true, env)?;
        }
        Ok(())
    }

    /// `initial` block: power-up values. Only constant code is allowed.
    pub fn initial(&mut self, body: &Stmt, sc: usize) -> R<()> {
        self.mem.init_branch = false;
        let mut env = Env { mode: Mode::Init, ..Default::default() };
        self.exec(body, sc, &mut env)?;
        if self.mem.init_branch {
            return self.err("initial block: a branch depends on a value that is not constant");
        }
        Ok(())
    }

    /// Store into a signal's power-up value (`initial` blocks).
    pub(super) fn init_store(&mut self, id: u32, lv: &Lv, v: N, env: &mut Env) -> R<()> {
        if let Some(m) = self.mem_of(id) {
            return self.mem_write(m, lv, v, false, env);
        }
        let mut off = 0;
        let mut w = self.sigs[id as usize].ty.w();
        for s in &lv.steps {
            let LStep::Fixed(l, sw) = s else { return self.err("initial block: index is not constant") };
            off += l;
            w = *sw;
        }
        let Some(bits) = self.dag.as_const(v).map(|b| b.to_vec()) else { return self.err("initial block: the value is not constant") };
        self.sigs[id as usize].init[off as usize..(off + w) as usize].copy_from_slice(&bits[..w as usize]);
        Ok(())
    }

    /// `$readmemh(file, mem [, start [, end]])` / `$readmemb`.
    pub fn readmem(&mut self, hexa: bool, args: &[Expr], sc: usize, env: &mut Env) -> R<()> {
        if env.mode != Mode::Init {
            return self.err("$readmemh / $readmemb is only supported in an initial block");
        }
        let (Some(fe), Some(Expr::Id(path))) = (args.first(), args.get(1)) else {
            return self.err("$readmem needs a file name and a memory");
        };
        // A literal, or a constant string (a parameter, G95).
        let file = &match fe {
            Expr::Str(f) => f.clone(),
            _ => {
                let v = self.eval_self(fe, sc, &mut super::exec::Env::default())?;
                let Some(bits) = self.dag.as_const(v.n) else { return self.err("$readmem: the file name is not a constant string") };
                let bytes: Vec<u8> = bits.chunks(8).rev().map(|c| c.iter().enumerate().fold(0u8, |a, (i, &b)| a | (u8::from(b) << i))).skip_while(|&b| b == 0).collect();
                String::from_utf8(bytes).map_err(|_| format!("line {}: $readmem: the file name is not a string", self.line))?
            }
        };
        let super::elab::Sym::Sig(sig) = self.lookup_path(sc, path)? else { return self.err("$readmem needs a memory") };
        let ty = self.sigs[sig as usize].ty.clone();
        let Ty::Array { elem, lo, hi, asc, .. } = &*ty else { return self.err("$readmem needs an unpacked array") };
        let ew = elem.w() as usize;
        let _ = (hi, asc);
        // From the lowest address up, unless the range given runs down.
        let mut addr = match args.get(2) {
            Some(e) => self.const_int(e, sc)?,
            None => *lo,
        };
        let stop = match args.get(3) {
            Some(e) => Some(self.const_int(e, sc)?),
            None => None,
        };
        let step: i64 = if stop.map(|s| s < addr).unwrap_or(false) { -1 } else { 1 };
        // Vivado warns and builds with the memory empty; so does Helion
        // (user decision 2026-12-08, G194). Bad contents stay errors.
        let Some(text) = self.read_file(file) else {
            let (line, name) = (self.line, self.sigs[sig as usize].name.clone());
            self.warnings.push(format!(
                "line {line}: $readmem: cannot read '{file}' (looked in the working directory, next to the sources and in HELION_INCDIRS): memory '{name}' IS LEFT ALL ZERO"
            ));
            return Ok(());
        };
        let mut words: Vec<&str> = Vec::new();
        for line in text.lines() {
            let line = line.split("//").next().unwrap_or("");
            words.extend(line.split_whitespace());
        }
        let radix = if hexa { 16 } else { 2 };
        for w in words {
            if let Some(a) = w.strip_prefix('@') {
                addr = i64::from_str_radix(a, 16).map_err(|_| format!("line {}: $readmem: bad address '{w}' in {file}", self.line))?;
                continue;
            }
            if stop.map(|s| (step > 0 && addr > s) || (step < 0 && addr < s)).unwrap_or(false) {
                break;
            }
            let Some(off) = ty.offset(addr) else {
                return self.err(format!("$readmem: address {addr} in {file} is outside the memory"));
            };
            let mut bits = Vec::with_capacity(ew);
            for c in w.chars().rev().filter(|c| *c != '_') {
                let d = c.to_digit(radix).unwrap_or(0); // x and z read as 0
                if !c.is_digit(radix) && !matches!(c, 'x' | 'X' | 'z' | 'Z') {
                    return self.err(format!("$readmem: bad value '{w}' in {file}"));
                }
                for b in 0..(if hexa { 4 } else { 1 }) {
                    bits.push((d >> b) & 1 == 1);
                }
            }
            bits.resize(ew, false);
            self.sigs[sig as usize].init[off as usize..off as usize + ew].copy_from_slice(&bits);
            addr += step;
        }
        Ok(())
    }

    fn read_file(&self, file: &str) -> Option<String> {
        let mut tried = vec![std::path::PathBuf::from(file)];
        for d in &self.src_dirs {
            tried.push(d.join(file));
        }
        tried.iter().find_map(|p| std::fs::read_to_string(p).ok())
    }

    /// After a clocked process: the hidden write-port signals it assigned
    /// are its combinational outputs (0 where not assigned).
    pub fn hidden_comb(&mut self, id: u32, d: N) -> R<()> {
        let w = self.sigs[id as usize].ty.w();
        let mut d = d;
        if self.mem.dont_care.contains(&id) {
            // Where nothing is written the data is free: drop those muxes.
            let hold = self.dag.read(id, w);
            while let Op::Mux(_, a, b) = *self.dag.op(d) {
                if a == hold {
                    d = b;
                } else if b == hold {
                    d = a;
                } else {
                    break;
                }
            }
        }
        let mut memo = HashMap::new();
        let mut fix = |g: &mut super::dag::Dag, n: N| -> Option<N> { (*g.op(n) == Op::Read(id)).then(|| g.zero(w)) };
        let v = self.dag.subst(d, &mut fix, &mut memo);
        for b in 0..w {
            self.drive(id, b, Drv::Comb(v, b))?;
        }
        Ok(())
    }

    /// Build every memory candidate as block RAM.
    /// `keep`: the output ports' signals.
    pub fn build_mems(&mut self, keep: &HashSet<u32>) -> R<()> {
        let mems = std::mem::take(&mut self.mem.mems);
        for (m, mem) in mems.iter().enumerate() {
            if self.dag.nodes.iter().any(|n| matches!(n.op, Op::Read(s) | Op::Hold(s) if s == mem.sig)) {
                self.mem.mems = mems;
                return self.retry(m, "it is used other than as mem[index]");
            }
        }
        self.mem.mems = mems;
        // Which hidden read signals each node depends on (nodes are built
        // after their operands, so one pass in order covers the graph).
        let rsigs: HashSet<u32> = self.mem.mems.iter().flat_map(|m| m.r.iter().map(|r| r.r)).collect();
        // A wire that is wholly one read value stands for it where it is
        // read (the VHDL front end writes every read as `assign t = mem[a]`),
        // unless it is an output port or a kept net.
        let mut alias: HashMap<u32, u32> = HashMap::new();
        for (t, sg) in self.sigs.iter().enumerate() {
            let Some(&Drv::Comb(v, 0)) = sg.drv.first() else { continue };
            let Op::Read(r) = *self.dag.op(v) else { continue };
            if rsigs.contains(&r) && !sg.debug && !keep.contains(&(t as u32)) && self.dag.w(v) as usize == sg.drv.len() && sg.drv.iter().enumerate().all(|(i, d)| *d == Drv::Comb(v, i as u32)) {
                alias.insert(t as u32, r);
            }
        }
        // A wire is read through: what loads `wire t = en ? mem[a] : q`
        // into a register reads the memory (the VHDL front end names every
        // shared subexpression). A wire may be declared after its readers,
        // so the pass repeats until nothing changes.
        let wire: HashMap<u32, N> = self
            .sigs
            .iter()
            .enumerate()
            .filter_map(|(t, sg)| {
                let Some(&Drv::Comb(v, 0)) = sg.drv.first() else { return None };
                (!sg.debug && !keep.contains(&(t as u32)) && self.dag.w(v) as usize == sg.drv.len() && sg.drv.iter().enumerate().all(|(i, d)| *d == Drv::Comb(v, i as u32))).then_some((t as u32, v))
            })
            .collect();
        let mut reads: Vec<Vec<u32>> = vec![Vec::new(); self.dag.nodes.len()];
        for _ in 0..64 {
            let mut changed = false;
            for n in 0..self.dag.nodes.len() as N {
                let mut v: Vec<u32> = match self.dag.op(n) {
                    Op::Read(s) if rsigs.contains(s) => vec![*s],
                    Op::Read(s) => wire.get(s).map(|w| reads[*w as usize].clone()).unwrap_or_default(),
                    _ => Vec::new(),
                };
                for k in self.dag.kids(n) {
                    for &s in &reads[k as usize] {
                        if !v.contains(&s) {
                            v.push(s);
                        }
                    }
                }
                if v != reads[n as usize] {
                    reads[n as usize] = v;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        let mut users: HashMap<u32, Vec<Option<usize>>> = HashMap::new();
        let note = |n: N, who: Option<usize>, users: &mut HashMap<u32, Vec<Option<usize>>>| {
            for &s in &reads[n as usize] {
                users.entry(s).or_default().push(who);
            }
        };
        for (ri, r) in self.regs.iter().enumerate() {
            note(r.d, Some(ri), &mut users);
            note(r.clk, None, &mut users);
        }
        let mut seen = HashSet::new();
        for (t, s) in self.sigs.iter().enumerate() {
            if wire.contains_key(&(t as u32)) {
                continue;
            }
            for d in &s.drv {
                if let Drv::Comb(n, _) = d {
                    if seen.insert(*n) {
                        note(*n, None, &mut users);
                    }
                }
            }
        }
        for l in &self.latches {
            note(l.d, None, &mut users);
            note(l.gate, None, &mut users);
        }
        for h in &self.hard {
            for (_, n, _) in &h.ins {
                if seen.insert(*n) {
                    note(*n, None, &mut users);
                }
            }
        }
        self.mem.alias = alias;
        for m in 0..self.mem.mems.len() {
            self.build_mem(m, &users)?;
        }
        Ok(())
    }

    fn build_mem(&mut self, m: usize, users: &HashMap<u32, Vec<Option<usize>>>) -> R<()> {
        let mem = &self.mem.mems[m];
        if mem.r.is_empty() {
            return Ok(()); // nothing reads it: no hardware
        }
        let (ew, depth) = (mem.ew, mem.depth);
        let partial = mem.partial;
        // Two write ports exist only in block RAM, however small the array.
        if depth * ew < MIN_BITS && mem.w.len() < 2 {
            return self.build_lutram(m, users, "it is too small for block RAM");
        }
        let nw = mem.w.len();
        let mut ports: Vec<LPort> = mem.w.iter().enumerate().map(|(k, w)| LPort { clk: w.clk, addr: w.addr, write: Some(k), read: None, write_first: false }).collect();
        if mem.w.iter().any(|w| w.neg) {
            return self.build_lutram(m, users, "it is written on a falling clock edge");
        }
        let rports: Vec<(Option<(u32, N, bool)>, N, u32)> = mem.r.iter().map(|r| (r.proc, r.addr, r.r)).collect();
        for (proc, addr, r) in rports {
            // A continuous read loaded whole into one register is that
            // register's clocked read (`assign t = mem[a]; always_ff q <= en
            // ? t : q`): the address pin takes `a` itself and `q` is the
            // RAM's output latch, not flops behind a RAM that absorbed the
            // address register.
            let proc = proc.map(|(_, clk, neg)| (clk, neg)).or_else(|| match users.get(&r).map(|u| u.as_slice()) {
                Some([Some(ri)]) if !self.regs[*ri].negedge && self.load_of(*ri, r, ew).is_some() => Some((self.regs[*ri].clk, false)),
                _ => None,
            });
            match proc {
                Some((clk, neg)) => {
                    let us = users.get(&r).cloned().unwrap_or_default();
                    let (ri, q, en, rst) = match us.as_slice() {
                        [Some(ri)] => match self.load_of(*ri, r, ew) {
                            Some((q, en, rst)) => (*ri, q, en, rst),
                            None => return self.build_lutram(m, users, "a value read is not loaded straight into a whole register"),
                        },
                        [] => continue,
                        _ => return self.build_lutram(m, users, "a value read is used other than by loading one register"),
                    };
                    if neg {
                        return self.build_lutram(m, users, "it is read on a falling clock edge");
                    }
                    let pipe = self.pipe_of(ri, q, ew, clk, &rst);
                    let one = self.dag.as_const(en) == Some(&[true]);
                    let mut shared = ports.iter().position(|p| p.write.is_some() && p.read.is_none() && p.clk == clk && p.addr == addr);
                    // The enable pin gates the port's writes as well, so a
                    // read with an enable shares the port only when nothing
                    // is written while it is off: the write enables, seen
                    // through wires, are 0 once the read enable is 0 (the
                    // HLS RAM: `if ce then q <= mem(a); if we then ...`).
                    if let (false, Some(k)) = (one, shared) {
                        let we = self.mem.mems[m].w[ports[k].write.unwrap()].we;
                        let (wv, e) = (self.dag.read(we, ew.div_ceil(8)), self.through_wires(en));
                        let wv = self.through_wires(wv);
                        // Every way the enable can be 0 (`zero_cases`) must
                        // leave the write enables 0.
                        let quiet = self.zero_cases(e).is_some_and(|cases| {
                            cases.iter().all(|case| {
                                let mut off = |g: &mut super::dag::Dag, n: N| -> Option<N> { (n == en || case.contains(&n)).then(|| g.zero(g.w(n))) };
                                let q = self.dag.subst(wv, &mut off, &mut HashMap::new());
                                self.dag.as_const(q).is_some_and(|b| b.iter().all(|x| !x))
                            })
                        });
                        if !quiet {
                            shared = None;
                        }
                    }
                    let out = Out::Reg { q, en, rst, pipe };
                    match shared {
                        Some(k) => ports[k].read = Some(out),
                        None => ports.push(LPort { clk, addr, write: None, read: Some(out), write_first: false }),
                    }
                }
                None => {
                    // The address must be a register's output (seen through
                    // wires: `assign a10 = a_q[9:0]; ... mem[a10]`).
                    let addr = self.through_wires(addr);
                    let Some((ri, s)) = self.addr_reg(addr) else {
                        return self.build_lutram(m, users, "a read has no register in front of it (asynchronous read)");
                    };
                    let (rd, clk, neg) = (self.regs[ri].d, self.regs[ri].clk, self.regs[ri].negedge);
                    if neg {
                        return self.build_lutram(m, users, "its read address register is clocked on the falling edge");
                    }
                    let w = self.sigs[s as usize].ty.w();
                    let mut memo = HashMap::new();
                    let mut fix = |g: &mut super::dag::Dag, n: N| -> Option<N> { (*g.op(n) == Op::Read(s)).then_some(rd) };
                    let next = self.dag.subst(addr, &mut fix, &mut memo);
                    let init = self.dag.konst(self.sigs[s as usize].init.clone());
                    let mut memo = HashMap::new();
                    let mut fix0 = |g: &mut super::dag::Dag, n: N| -> Option<N> { (*g.op(n) == Op::Read(s) && g.w(n) == w).then_some(init) };
                    let ia = self.dag.subst(addr, &mut fix0, &mut memo);
                    let init_addr = self.dag.const_u128(ia).unwrap_or(0) as u64;
                    let out = Out::Direct { r, init_addr };
                    if nw == 0 {
                        ports.push(LPort { clk, addr: next, write: None, read: Some(out), write_first: false });
                        continue;
                    }
                    let k = ports.iter().position(|p| p.read.is_none() && p.write.is_some() && p.clk == clk && p.addr == next);
                    match k {
                        Some(k) if nw == 1 => {
                            ports[k].read = Some(out);
                            ports[k].write_first = true;
                        }
                        _ => return self.build_lutram(m, users, "a read through an address register does not share the address of its only write"),
                    }
                }
            }
        }
        if ports.iter().any(|p| p.write_first) && ports.len() > 1 {
            return self.build_lutram(m, users, "a write-first port and a second port would collide");
        }
        if ports.len() > 2 {
            return self.build_lutram(m, users, "it needs more than two ports");
        }
        if !ports.iter().any(|p| p.read.is_some()) {
            return Ok(());
        }
        // Simple dual port: one write-only port and one read-only port.
        // A 72-bit word in that shape can use the SDP 72-bit mode of one
        // RAMB36E1 (read on A, write on B); the ports are reordered for it
        // only once that mode is the one selected, below.
        let sdp_shape = ports.len() == 2
            && ((ports[0].write.is_some() && ports[0].read.is_none() && ports[1].write.is_none() && ports[1].read.is_some())
                || (ports[0].write.is_none() && ports[0].read.is_some() && ports[1].write.is_some() && ports[1].read.is_none()));
        // Shape: (total width, data width) per RAM. A column carries the
        // data bits on DI/DO and, where the element has bits past them,
        // the rest on the parity pins DIP/DOP; a partial write would
        // rewrite a parity bit through its lane's shared enable, so the
        // parity form is only used for whole-element writes.
        let mut best: Option<(u32, u32, bool, u32, u32, bool)> = None; // (cost, cells, ramb36, tw, dw, parity)
        // (ramb36, total width, data width, parity) in the order the old
        // code tried them, so ties keep the old shape.
        let mut cands: Vec<(bool, u32, u32, bool)> = Vec::new();
        for (big, widths) in [(false, &[(1, 1), (2, 2), (4, 4), (9, 8), (18, 16)][..]), (true, &[(1, 1), (2, 2), (4, 4), (9, 8), (18, 16), (36, 32)][..])] {
            for &(tw, dw) in widths {
                cands.push((big, tw, dw, false));
                if tw != dw && !partial {
                    cands.push((big, tw, dw, true));
                }
            }
        }
        if sdp_shape && ew == 72 {
            cands.push((true, 72, 64, true));
        }
        for (big, tw, dw, parity) in cands {
            let words = if big { 32768 } else { 16384 } / dw;
            let colw = if parity { tw } else { dw };
            let cells = ew.div_ceil(colw) * depth.div_ceil(words);
            let cost = cells * if big { 2 } else { 1 };
            // On a cost tie RAMB18s win: the router does not wire
            // RAMB36E1 yet (G11). Cost first, then the primitive,
            // then fewer cells.
            if best.map(|b| (cost, big, cells) < (b.0, b.2, b.1)).unwrap_or(true) {
                best = Some((cost, cells, big, tw, dw, parity));
            }
        }
        let (_, _, big, tw, dw, parity) = best.unwrap();
        let sdp72 = sdp_shape && big && tw == 72;
        if sdp72 && ports[0].write.is_some() {
            ports.swap(0, 1);
        }
        let words = if big { 32768 } else { 16384 } / dw;
        let lw = clog2(words as u64);
        // Element bits per column: the data width, or the total width
        // where the parity pins carry element bits.
        let colw = if parity { tw } else { dw };
        let pw = if parity { tw - dw } else { 0 };
        let ncol = ew.div_ceil(colw);
        let nrow = depth.div_ceil(words);
        let abits = clog2(depth as u64).max(1);
        let rbits = clog2(nrow as u64);
        let module = if big { "RAMB36E1" } else { "RAMB18E1" };
        let (n_addr, n_we, init_w) = if big { (16, 4, 36) } else { (14, 2, 18) };
        // The word address sits at pins [low + lw - 1 : low].
        let low = clog2(dw as u64);
        // A read whose second stage folds into the output register: only
        // with a single row, where no row select needs pipelining too.
        let do_reg = |p: &LPort| matches!(&p.read, Some(Out::Reg { pipe: Some(_), .. })) && nrow == 1;
        let mem = &self.mem.mems[m];
        let (msig, mname) = (mem.sig, self.sigs[mem.sig as usize].name.clone());
        let wps: Vec<(N, u32, u32)> = mem.w.iter().map(|w| (w.addr, w.wd, w.we)).collect();
        let nb = ew.div_ceil(8);
        // Element bits at power-up.
        let elem_init = |e: &Elab, a: u64| -> Vec<bool> {
            if a >= depth as u64 {
                return vec![false; ew as usize];
            }
            let off = e.mem_bit(m, a as u32) as usize;
            e.sigs[msig as usize].init[off..off + ew as usize].to_vec()
        };
        let mut hard: Vec<Hard> = Vec::new();
        let mut outs: Vec<Vec<Vec<u32>>> = Vec::new(); // per port, row, column: hidden data-out signal
        let zero = self.dag.bit(false);
        let one = self.dag.bit(true);
        for row in 0..nrow {
            for col in 0..ncol {
                let name = format!("{mname}_bram{}", row * ncol + col);
                let mut attrs = vec![("RAM_MODE".to_string(), if sdp72 { "SDP" } else { "TDP" }.to_string())];
                // Port widths: a 72-bit SDP word reads on A and writes on B.
                let (rwa, rwb, wwa, wwb) = if sdp72 { (72, 0, 0, 72) } else { (tw, tw, tw, tw) };
                for (x, w) in [("READ_WIDTH_A", rwa), ("READ_WIDTH_B", rwb), ("WRITE_WIDTH_A", wwa), ("WRITE_WIDTH_B", wwb)] {
                    attrs.push((x.into(), w.to_string()));
                }
                attrs.push(("DOA_REG".into(), if ports.first().is_some_and(do_reg) { "1" } else { "0" }.into()));
                attrs.push(("DOB_REG".into(), if ports.get(1).is_some_and(do_reg) { "1" } else { "0" }.into()));
                // Contents: word `a` of this RAM is element `row * words + a`.
                // Data bits go to INIT_xx, parity bits to INITP_xx.
                let mut data = vec![false; (words * dw) as usize];
                let mut parity = vec![false; (words * pw) as usize];
                for a in 0..words {
                    let e = (row * words + a) as u64;
                    if e >= depth as u64 {
                        break;
                    }
                    let bits = elem_init(self, e);
                    for k in 0..dw {
                        let eb = col * colw + k;
                        if eb < ew {
                            data[(a * dw + k) as usize] = bits[eb as usize];
                        }
                    }
                    for j in 0..pw {
                        let eb = col * colw + dw + j;
                        if eb < ew {
                            parity[(a * pw + j) as usize] = bits[eb as usize];
                        }
                    }
                }
                for (r, chunk) in data.chunks(256).enumerate() {
                    if chunk.iter().any(|b| *b) {
                        attrs.push((format!("INIT_{r:02X}"), hex(chunk)));
                    }
                }
                for (r, chunk) in parity.chunks(256).enumerate() {
                    if chunk.iter().any(|b| *b) {
                        attrs.push((format!("INITP_{r:02X}"), hex(chunk)));
                    }
                }
                let mut ins: Vec<(String, N, u32)> = Vec::new();
                let mut hout: Vec<(String, u32, u32)> = Vec::new();
                for (pi, p) in ports.iter().enumerate() {
                    let (s, ab, en_pin, clk_pin, di, dout, dop, we_pin) = if pi == 0 {
                        ("A", "ADDRARDADDR", "ENARDEN", "CLKARDCLK", "DIADI", "DOADO", "DOPADOP", "WEA")
                    } else {
                        ("B", "ADDRBWRADDR", "ENBWREN", "CLKBWRCLK", "DIBDI", "DOBDO", "DOPBDOP", "WEBWE")
                    };
                    attrs.push((format!("WRITE_MODE_{s}"), if p.write_first { "WRITE_FIRST" } else { "READ_FIRST" }.into()));
                    ins.push((clk_pin.into(), p.clk, 0));
                    // The enable also carries a latch reset: RSTRAM only
                    // acts while the port is enabled, and the write side is
                    // gated by the byte enables, not by this pin.
                    let en = match &p.read {
                        Some(Out::Reg { en, rst: Some((rn, _)), .. }) => self.dag.or(*en, *rn),
                        Some(Out::Reg { en, .. }) => *en,
                        _ => one,
                    };
                    ins.push((en_pin.into(), en, 0));
                    // Output-latch reset, output-register reset and enable:
                    // the register pins only where a stage folds in.
                    let (rst_node, regce_node, rstreg_node) = match &p.read {
                        Some(Out::Reg { rst, pipe, .. }) => {
                            let rn = rst.as_ref().map(|(n, _)| *n).unwrap_or(zero);
                            if do_reg(p) {
                                match pipe {
                                    Some(pp) => (rn, pp.en, pp.rst.as_ref().map(|(n, _)| *n).unwrap_or(zero)),
                                    None => (rn, zero, zero),
                                }
                            } else {
                                (rn, zero, zero)
                            }
                        }
                        _ => (zero, zero, zero),
                    };
                    let ctl: [(&str, N); 3] = if pi == 0 {
                        [("RSTRAMARSTRAM", rst_node), ("RSTREGARSTREG", rstreg_node), ("REGCEAREGCE", regce_node)]
                    } else {
                        [("RSTRAMB", rst_node), ("RSTREGB", rstreg_node), ("REGCEB", regce_node)]
                    };
                    for (x, n) in ctl {
                        ins.push((x.into(), n, 0));
                    }
                    // Address: word address at bits [lw + low - 1 : low]; the rest 1.
                    let aw = self.dag.w(p.addr);
                    let addr = if aw < abits { self.dag.zext(p.addr, abits) } else { p.addr };
                    for k in 0..n_addr {
                        let pin = format!("{ab}{k}");
                        if k >= low && k < low + lw && k - low < abits {
                            ins.push((pin, addr, k - low));
                        } else if k >= low && k < low + lw {
                            ins.push((pin, zero, 0));
                        } else {
                            ins.push((pin, one, 0));
                        }
                    }
                    // Write: data and byte enables, gated to this row and to addresses in range.
                    if let Some(wk) = p.write {
                        let (waddr, wd, we) = wps[wk];
                        let waw = self.dag.w(waddr);
                        let mut ok = if waw <= abits && depth == 1 << abits { one } else {
                            let d = self.dag.kval(depth as u128, waw.max(abits + 1));
                            let a = self.dag.zext(waddr, waw.max(abits + 1));
                            self.dag.ult(a, d)
                        };
                        if nrow > 1 {
                            let rsel = self.dag.slice(addr, lw, rbits.min(abits - lw));
                            let rk = self.dag.kval(row as u128, self.dag.w(rsel));
                            let hit = self.dag.eq(rsel, rk);
                            ok = self.dag.and(ok, hit);
                        }
                        let wdn = self.dag.read(wd, ew);
                        let wen = self.dag.read(we, nb);
                        if sdp72 {
                            // The 72-bit write word rides both ports' data
                            // pins: low half on A, high half on B, parity
                            // on the DIP pins.
                            for k in 0..32 {
                                ins.push((format!("DIADI{k}"), wdn, k));
                            }
                            for k in 0..32 {
                                ins.push((format!("DIBDI{k}"), wdn, 32 + k));
                            }
                            for k in 0..4 {
                                ins.push((format!("DIPADIP{k}"), wdn, 64 + k));
                            }
                            for k in 0..4 {
                                ins.push((format!("DIPBDIP{k}"), wdn, 68 + k));
                            }
                        } else {
                            for k in 0..dw {
                                let eb = col * colw + k;
                                if eb < ew {
                                    ins.push((format!("{di}{k}"), wdn, eb));
                                } else {
                                    ins.push((format!("{di}{k}"), zero, 0));
                                }
                            }
                            // Parity bits ride the DIP pins.
                            let dip = if pi == 0 { "DIPADIP" } else { "DIPBDIP" };
                            for j in 0..pw {
                                let eb = col * colw + dw + j;
                                if eb < ew {
                                    ins.push((format!("{dip}{j}"), wdn, eb));
                                } else {
                                    ins.push((format!("{dip}{j}"), zero, 0));
                                }
                            }
                        }
                        // The 72-bit SDP write has eight byte enables; the
                        // other ports one per byte lane of this RAM (still
                        // tying unused upper WEBWE lanes to zero so all
                        // physical site pins are driven).
                        let n_we_port = if pi == 1 { n_we * 2 } else { n_we };
                        let n_we_p = if sdp72 { 8 } else { n_we_port };
                        for k in 0..n_we_p {
                            // Byte lane `k` of this RAM is element byte
                            // `col * colw / 8 + k`; a narrower RAM uses
                            // every enable for its one byte.
                            let byte = if sdp72 {
                                k
                            } else if dw >= 16 {
                                (col * colw) / 8 + k
                            } else {
                                (col * colw) / 8
                            };
                            let lane = if !sdp72 && (k >= n_we || (dw >= 16 && k >= dw / 8)) { zero } else if byte < nb {
                                let b = self.dag.slice(wen, byte, 1);
                                self.dag.and(b, ok)
                            } else {
                                zero
                            };
                            ins.push((format!("{we_pin}{k}"), lane, 0));
                        }
                    } else {
                        let n_we_port = if pi == 1 { n_we * 2 } else { n_we };
                        for k in 0..n_we_port {
                            ins.push((format!("{we_pin}{k}"), zero, 0));
                        }
                    }
                    if p.read.is_some() {
                        // This column's bits of the element: data first,
                        // parity after, on the DO and DOP pins. A 72-bit
                        // SDP read word rides both ports' output pins: low
                        // half on A, high half on B, parity on the DOP pins.
                        let w = colw.min(ew - col * colw);
                        let o = self.hidden_sig(format!("{name}_do{s}"), w);
                        for k in 0..w {
                            let pin = if sdp72 {
                                match k {
                                    0..=31 => format!("DOADO{k}"),
                                    32..=63 => format!("DOBDO{}", k - 32),
                                    64..=67 => format!("DOPADOP{}", k - 64),
                                    _ => format!("DOPBDOP{}", k - 68),
                                }
                            } else if k < dw {
                                format!("{dout}{k}")
                            } else {
                                format!("{dop}{}", k - dw)
                            };
                            hout.push((pin, o, k));
                            self.sigs[o as usize].drv[k as usize] = Drv::Hard(self.hard.len() as u32 + hard.len() as u32);
                        }
                        while outs.len() <= pi {
                            outs.push(Vec::new());
                        }
                        while outs[pi].len() <= row as usize {
                            outs[pi].push(Vec::new());
                        }
                        outs[pi][row as usize].push(o);
                        // Output latch at power-up: what the RTL shows before the first edge.
                        // The visible register is the second stage where it
                        // folds into the output register.
                        let init_bits = match &p.read {
                            Some(Out::Reg { q, pipe, .. }) => {
                                let vis = if do_reg(p) { pipe.as_ref().map(|pp| pp.q).unwrap_or(*q) } else { *q };
                                self.sigs[vis as usize].init.clone()
                            }
                            Some(Out::Direct { init_addr, .. }) => elem_init(self, *init_addr),
                            None => unreachable!(),
                        };
                        // The reset value, if the read resets: the latch
                        // reset, else the folded stage's (they agree where
                        // both are present).
                        let reset_val: Option<Vec<bool>> = match &p.read {
                            Some(Out::Reg { rst: Some((_, v)), .. }) => Some(v.clone()),
                            Some(Out::Reg { pipe: Some(pp), .. }) if do_reg(p) => pp.rst.as_ref().map(|(_, v)| v.clone()),
                            _ => None,
                        };
                        // Latch values are `{parity, data}`: one attr per
                        // port, except the 72-bit SDP word, whose low and
                        // high 36 bits are INIT_A and INIT_B.
                        let latch = |v: &[bool]| -> (Vec<bool>, Option<Vec<bool>>) {
                            if sdp72 {
                                let mut a = vec![false; 36];
                                let mut b = vec![false; 36];
                                a[..32].copy_from_slice(&v[..32]);
                                b[..32].copy_from_slice(&v[32..64]);
                                a[32..36].copy_from_slice(&v[64..68]);
                                b[32..36].copy_from_slice(&v[68..72]);
                                (a, Some(b))
                            } else {
                                let mut ib = vec![false; init_w];
                                for k in 0..w {
                                    ib[k as usize] = v[(col * colw + k) as usize];
                                }
                                (ib, None)
                            }
                        };
                        let (ib, ib2) = latch(&init_bits);
                        attrs.push((format!("INIT_{s}"), hex(&ib)));
                        if let Some(b) = ib2 {
                            attrs.push((format!("INIT_{}", if s == "A" { "B" } else { "A" }), hex(&b)));
                        }
                        if let Some(v) = reset_val {
                            let (sb, sb2) = latch(&v);
                            attrs.push((format!("SRVAL_{s}"), hex(&sb)));
                            if let Some(b) = sb2 {
                                attrs.push((format!("SRVAL_{}", if s == "A" { "B" } else { "A" }), hex(&b)));
                            }
                        }
                    }
                }
                if ports.len() == 1 {
                    ins.push(("ENBWREN".into(), zero, 0));
                    attrs.push(("WRITE_MODE_B".into(), "READ_FIRST".into()));
                }
                hard.push(Hard { name, module: module.into(), attrs, ins, outs: hout });
            }
        }
        // Read data: the RAM of each row, chosen by the row of the address
        // the data was read from.
        for (pi, p) in ports.iter().enumerate() {
            let Some(out) = &p.read else { continue };
            let rows: Vec<N> = (0..nrow as usize)
                .map(|row| {
                    let parts: Vec<N> = outs[pi][row].iter().rev().map(|&o| self.dag.read(o, self.sigs[o as usize].ty.w())).collect();
                    self.dag.concat(parts)
                })
                .collect();
            let aw = self.dag.w(p.addr);
            let addr = if aw < abits { self.dag.zext(p.addr, abits) } else { p.addr };
            let (target, v, piped, first) = match out {
                Out::Reg { q, en, pipe, .. } => {
                    let v = if nrow > 1 {
                        let rsel = self.dag.slice(addr, lw, rbits.min(abits - lw));
                        let sw = self.dag.w(rsel);
                        let sel = self.hidden_sig(format!("{mname}_bramsel{pi}"), sw);
                        let held = self.dag.read(sel, sw);
                        let d = self.dag.mux(*en, rsel, held);
                        self.regs.push(Reg { sig: sel, d, clk: p.clk, negedge: false, mask: vec![true; sw as usize], arst: None, arst_mask: vec![false; sw as usize] });
                        let ri = self.regs.len() as u32 - 1;
                        for b in 0..sw {
                            self.sigs[sel as usize].drv[b as usize] = Drv::Reg(ri);
                        }
                        self.select(&rows, held)
                    } else {
                        rows[0]
                    };
                    // The visible register: the second stage where it folds
                    // into the RAM's output register; the first stage then
                    // has no driver (it is the RAM's output latch).
                    let piped = pipe.is_some() && nrow == 1;
                    (if piped { pipe.as_ref().unwrap().q } else { *q }, v, piped, *q)
                }
                Out::Direct { r, .. } => {
                    // `p.addr` is the next address; the data belongs to the registered one.
                    let reg_addr = self.mem.mems[m].r.iter().find(|x| x.r == *r).unwrap().addr;
                    let v = if nrow > 1 {
                        let ra = if self.dag.w(reg_addr) < abits { self.dag.zext(reg_addr, abits) } else { reg_addr };
                        let rsel = self.dag.slice(ra, lw, rbits.min(abits - lw));
                        self.select(&rows, rsel)
                    } else {
                        rows[0]
                    };
                    (*r, v, false, *r)
                }
            };
            for b in 0..ew {
                self.sigs[target as usize].drv[b as usize] = Drv::Comb(v, b);
            }
            if piped {
                // The first stage is the RAM latch now: undriven in the
                // netlist, so no flop is built for it.
                for b in 0..ew {
                    self.sigs[first as usize].drv[b as usize] = Drv::None;
                }
            }
        }
        self.hard.extend(hard);
        Ok(())
    }

    /// Register `ri` loads hidden read value `r` whole, or holds: returns
    /// (register signal, load enable, synchronous reset). The reset is
    /// `Some((node, value))` when a constant side of a mux in the next
    /// value dominates the load: the register takes `value` while `node`
    /// is true. An asynchronous reset still declines.
    fn load_of(&mut self, ri: usize, r: u32, ew: u32) -> Option<(u32, N, Option<SyncRst>)> {
        let reg = &self.regs[ri];
        let q = reg.sig;
        if reg.arst.is_some() || !reg.mask.iter().all(|m| *m) || self.sigs[q as usize].ty.w() != ew || self.is_hidden(q) {
            return None;
        }
        let d = reg.d;
        let d = self.through_wires(d);
        // (load enable, reset) of a node: it loads `r` when the enable is
        // true and the reset is inactive, holds `q` otherwise, and takes
        // the reset value while the reset node is true.
        type Load = (N, Option<SyncRst>);
        fn en(e: &mut Elab, n: N, r: u32, q: u32, ew: u32, memo: &mut HashMap<N, Option<Load>>) -> Option<Load> {
            if let Some(x) = memo.get(&n) {
                return x.clone();
            }
            let x = match e.dag.op(n).clone() {
                Op::Read(s) if s == r || e.mem.alias.get(&s) == Some(&r) => Some((e.dag.bit(true), None)),
                Op::Read(s) if s == q => Some((e.dag.bit(false), None)),
                Op::Mux(c, a, b) => {
                    // A constant side is a reset value for that branch.
                    let ca = e.dag.as_const(a).filter(|bits| bits.len() == ew as usize).map(|bits| bits.to_vec());
                    let cb = e.dag.as_const(b).filter(|bits| bits.len() == ew as usize).map(|bits| bits.to_vec());
                    match (ca, cb) {
                        (Some(_), Some(_)) => None, // never loads `r`
                        (Some(va), None) => {
                            let (eb, rb) = en(e, b, r, q, ew, memo)?;
                            if rb.is_some() {
                                None // two resets on one output
                            } else {
                                Some((eb, Some((c, va))))
                            }
                        }
                        (None, Some(vb)) => {
                            let (ea, ra) = en(e, a, r, q, ew, memo)?;
                            if ra.is_some() {
                                None // two resets on one output
                            } else {
                                Some((ea, Some((e.dag.not(c), vb))))
                            }
                        }
                        (None, None) => {
                            let (ea, ra) = en(e, a, r, q, ew, memo)?;
                            let (eb, rb) = en(e, b, r, q, ew, memo)?;
                            let nc = e.dag.not(c);
                            let enm = e.dag.mux(c, ea, eb);
                            // A reset nested in a branch is gated by the
                            // branch condition; both branches may reset
                            // only to the same value.
                            match (ra, rb) {
                                (None, None) => Some((enm, None)),
                                (Some((na, va)), None) => Some((enm, Some((e.dag.and(c, na), va)))),
                                (None, Some((nb, vb))) => Some((enm, Some((e.dag.and(nc, nb), vb)))),
                                (Some((na, va)), Some((nb, vb))) if va == vb => {
                                    let left = e.dag.and(c, na);
                                    let right = e.dag.and(nc, nb);
                                    Some((enm, Some((e.dag.or(left, right), va))))
                                }
                                (Some(_), Some(_)) => None,
                            }
                        }
                    }
                }
                _ => None,
            };
            memo.insert(n, x.clone());
            x
        }
        let mut memo: HashMap<N, Option<Load>> = HashMap::new();
        en(self, d, r, q, ew, &mut memo).map(|(e, rst)| (q, e, rst))
    }

    /// Whether each DAG node depends on a read of signal `sig` (nodes are
    /// built after their operands, so one pass in order covers the graph).
    fn mentions(&self, sig: u32) -> Vec<bool> {
        let mut m = vec![false; self.dag.nodes.len()];
        for n in 0..self.dag.nodes.len() as N {
            m[n as usize] = matches!(self.dag.op(n), Op::Read(s) if *s == sig) || self.dag.kids(n).iter().any(|&k| m[k as usize]);
        }
        m
    }

    /// A second register stage loading `q1` whole, if it can fold into the
    /// RAM's output register: same clock, no asynchronous reset, the only
    /// loader of `q1`, and `q1` used nowhere else. `rst1` is the first
    /// stage's reset: where both stages reset, the values must agree (one
    /// `SRVAL_A`), and the stages must power up alike (one `INIT_A`).
    fn pipe_of(&mut self, ri1: usize, q1: u32, ew: u32, clk: N, rst1: &Option<SyncRst>) -> Option<Pipe> {
        if self.sigs[q1 as usize].debug {
            return None;
        }
        let mentions = self.mentions(q1);
        let mut found: Option<(usize, u32, N, Option<SyncRst>)> = None;
        for ri2 in 0..self.regs.len() {
            if ri2 == ri1 {
                continue;
            }
            let (clk2, neg2, d2) = (self.regs[ri2].clk, self.regs[ri2].negedge, self.regs[ri2].d);
            if clk2 != clk || neg2 || !mentions[d2 as usize] {
                continue;
            }
            let Some((q2, en2, rst2)) = self.load_of(ri2, q1, ew) else { continue };
            if found.is_some() {
                return None; // two loaders: ambiguous
            }
            found = Some((ri2, q2, en2, rst2));
        }
        let (ri2, q2, en2, rst2) = found?;
        // Both stages reset: the values must agree (one SRVAL_A).
        if matches!((rst1, &rst2), (Some((_, v1)), Some((_, v2))) if v1 != v2) {
            return None;
        }
        if self.sigs[q1 as usize].init != self.sigs[q2 as usize].init {
            return None;
        }
        // `q1` must be used nowhere but the two stages' next values.
        let mut reach = HashSet::new();
        let mut stack = vec![self.regs[ri1].d, self.regs[ri2].d];
        while let Some(n) = stack.pop() {
            if reach.insert(n) {
                stack.extend(self.dag.kids(n));
            }
        }
        for n in 0..self.dag.nodes.len() as N {
            if matches!(self.dag.op(n), Op::Read(s) if *s == q1) && !reach.contains(&n) {
                return None;
            }
        }
        Some(Pipe { q: q2, en: en2, rst: rst2 })
    }

    /// `n` with every read of a wire that is wholly one node's value
    /// replaced by that node.
    /// The ways a one-bit node can be 0, each as the nodes that are then 0:
    /// an OR needs all its terms off, an AND any one. `None` past 64 ways.
    fn zero_cases(&self, n: N) -> Option<Vec<Vec<N>>> {
        let cases = match *self.dag.op(n) {
            Op::Or(a, b) if self.dag.w(n) == 1 => {
                let (za, zb) = (self.zero_cases(a)?, self.zero_cases(b)?);
                za.iter().flat_map(|x| zb.iter().map(move |y| [x.as_slice(), y.as_slice()].concat())).collect()
            }
            Op::And(a, b) if self.dag.w(n) == 1 => [self.zero_cases(a)?, self.zero_cases(b)?].concat(),
            _ => vec![vec![n]],
        };
        (cases.len() <= 64).then_some(cases)
    }

    fn through_wires(&mut self, n: N) -> N {
        let mut n = n;
        for _ in 0..64 {
            let sigs = &self.sigs;
            let mut fix = |g: &mut super::dag::Dag, x: N| -> Option<N> {
                let Op::Read(s) = *g.op(x) else { return None };
                let drv = &sigs[s as usize].drv;
                let Some(Drv::Comb(v, 0)) = drv.first() else { return None };
                (g.w(*v) as usize == drv.len() && drv.iter().enumerate().all(|(i, d)| *d == Drv::Comb(*v, i as u32))).then_some(*v)
            };
            let m = self.dag.subst(n, &mut fix, &mut HashMap::new());
            if m == n {
                break;
            }
            n = m;
        }
        n
    }

    /// The register whose output an address is built from: (register, signal).
    fn addr_reg(&self, addr: N) -> Option<(usize, u32)> {
        let mut leaves = Vec::new();
        let mut stack = vec![addr];
        let mut seen = HashSet::new();
        while let Some(n) = stack.pop() {
            if !seen.insert(n) {
                continue;
            }
            match self.dag.op(n) {
                Op::Read(s) => leaves.push(*s),
                Op::Const(_) => {}
                Op::Hold(_) | Op::VHold(_) => return None,
                _ => stack.extend(self.dag.kids(n)),
            }
        }
        leaves.dedup();
        let [s] = leaves.as_slice() else { return None };
        let drv = &self.sigs[*s as usize].drv;
        let Some(Drv::Reg(ri)) = drv.first() else { return None };
        let reg = &self.regs[*ri as usize];
        (drv.iter().all(|d| *d == Drv::Reg(*ri)) && reg.mask.iter().all(|m| *m) && reg.arst.is_none()).then_some((*ri as usize, *s))
    }
}

/// Ports of the device primitives that pass through: (name, input, width).
/// Primitives the back end describes at run time (the Zynq `PS7`, whose
/// ports come from the device database): `(port, is_input, width)`.
static REGISTERED: std::sync::Mutex<Vec<(&'static str, &'static [(&'static str, bool, u32)])>> = std::sync::Mutex::new(Vec::new());

/// Make `module` an instantiable primitive with `ports`, for this process.
/// Registering a module again replaces its ports.
pub fn register_prim(module: &str, ports: &[(String, bool, u32)]) {
    let ports: Vec<(&'static str, bool, u32)> = ports.iter().map(|(n, i, w)| (&*Box::leak(n.clone().into_boxed_str()), *i, *w)).collect();
    let entry = (&*Box::leak(module.to_string().into_boxed_str()), &*Box::leak(ports.into_boxed_slice()));
    let mut r = REGISTERED.lock().unwrap_or_else(|e| e.into_inner());
    r.retain(|(m, _)| *m != module);
    r.push(entry);
}

pub fn prim_ports(module: &str) -> Option<&'static [(&'static str, bool, u32)]> {
    const RAMB18: &[(&str, bool, u32)] = &[
        ("ADDRARDADDR", true, 14), ("ADDRBWRADDR", true, 14), ("CLKARDCLK", true, 1), ("CLKBWRCLK", true, 1), ("DIADI", true, 16), ("DIBDI", true, 16),
        ("DIPADIP", true, 2), ("DIPBDIP", true, 2), ("ENARDEN", true, 1), ("ENBWREN", true, 1), ("REGCEAREGCE", true, 1), ("REGCEB", true, 1),
        ("RSTRAMARSTRAM", true, 1), ("RSTRAMB", true, 1), ("RSTREGARSTREG", true, 1), ("RSTREGB", true, 1), ("WEA", true, 2), ("WEBWE", true, 4),
        ("DOADO", false, 16), ("DOBDO", false, 16), ("DOPADOP", false, 2), ("DOPBDOP", false, 2),
    ];
    const RAMB36: &[(&str, bool, u32)] = &[
        ("ADDRARDADDR", true, 16), ("ADDRBWRADDR", true, 16), ("CASCADEINA", true, 1), ("CASCADEINB", true, 1), ("CLKARDCLK", true, 1), ("CLKBWRCLK", true, 1),
        ("DIADI", true, 32), ("DIBDI", true, 32), ("DIPADIP", true, 4), ("DIPBDIP", true, 4), ("ENARDEN", true, 1), ("ENBWREN", true, 1),
        ("INJECTDBITERR", true, 1), ("INJECTSBITERR", true, 1), ("REGCEAREGCE", true, 1), ("REGCEB", true, 1), ("RSTRAMARSTRAM", true, 1), ("RSTRAMB", true, 1),
        ("RSTREGARSTREG", true, 1), ("RSTREGB", true, 1), ("WEA", true, 4), ("WEBWE", true, 8),
        ("CASCADEOUTA", false, 1), ("CASCADEOUTB", false, 1), ("DBITERR", false, 1), ("DOADO", false, 32), ("DOBDO", false, 32), ("DOPADOP", false, 4),
        ("DOPBDOP", false, 4), ("ECCPARITY", false, 8), ("RDADDRECC", false, 9), ("SBITERR", false, 1),
    ];
    const DSP: &[(&str, bool, u32)] = &[
        ("A", true, 30), ("ACIN", true, 30), ("ALUMODE", true, 4), ("B", true, 18), ("BCIN", true, 18), ("C", true, 48), ("CARRYCASCIN", true, 1),
        ("CARRYIN", true, 1), ("CARRYINSEL", true, 3), ("CEA1", true, 1), ("CEA2", true, 1), ("CEAD", true, 1), ("CEALUMODE", true, 1), ("CEB1", true, 1),
        ("CEB2", true, 1), ("CEC", true, 1), ("CECARRYIN", true, 1), ("CECTRL", true, 1), ("CED", true, 1), ("CEINMODE", true, 1), ("CEM", true, 1),
        ("CEP", true, 1), ("CLK", true, 1), ("D", true, 25), ("INMODE", true, 5), ("MULTSIGNIN", true, 1), ("OPMODE", true, 7), ("PCIN", true, 48),
        ("RSTA", true, 1), ("RSTALLCARRYIN", true, 1), ("RSTALUMODE", true, 1), ("RSTB", true, 1), ("RSTC", true, 1), ("RSTCTRL", true, 1),
        ("RSTD", true, 1), ("RSTINMODE", true, 1), ("RSTM", true, 1), ("RSTP", true, 1),
        ("ACOUT", false, 30), ("BCOUT", false, 18), ("CARRYCASCOUT", false, 1), ("CARRYOUT", false, 4), ("MULTSIGNOUT", false, 1), ("OVERFLOW", false, 1),
        ("P", false, 48), ("PATTERNBDETECT", false, 1), ("PATTERNDETECT", false, 1), ("PCOUT", false, 48), ("UNDERFLOW", false, 1),
    ];
    const MMCM_ADV: &[(&str, bool, u32)] = &[
        ("CLKFBIN", true, 1), ("CLKIN1", true, 1), ("CLKIN2", true, 1), ("CLKINSEL", true, 1), ("DADDR", true, 7), ("DCLK", true, 1), ("DEN", true, 1),
        ("DI", true, 16), ("DWE", true, 1), ("PSCLK", true, 1), ("PSEN", true, 1), ("PSINCDEC", true, 1), ("PWRDWN", true, 1), ("RST", true, 1),
        ("CLKFBOUT", false, 1), ("CLKFBOUTB", false, 1), ("CLKFBSTOPPED", false, 1), ("CLKINSTOPPED", false, 1), ("CLKOUT0", false, 1),
        ("CLKOUT0B", false, 1), ("CLKOUT1", false, 1), ("CLKOUT1B", false, 1), ("CLKOUT2", false, 1), ("CLKOUT2B", false, 1), ("CLKOUT3", false, 1),
        ("CLKOUT3B", false, 1), ("CLKOUT4", false, 1), ("CLKOUT5", false, 1), ("CLKOUT6", false, 1), ("DO", false, 16), ("DRDY", false, 1),
        ("LOCKED", false, 1), ("PSDONE", false, 1),
    ];
    const MMCM_BASE: &[(&str, bool, u32)] = &[
        ("CLKFBIN", true, 1), ("CLKIN1", true, 1), ("PWRDWN", true, 1), ("RST", true, 1), ("CLKFBOUT", false, 1), ("CLKFBOUTB", false, 1),
        ("CLKOUT0", false, 1), ("CLKOUT0B", false, 1), ("CLKOUT1", false, 1), ("CLKOUT1B", false, 1), ("CLKOUT2", false, 1), ("CLKOUT2B", false, 1),
        ("CLKOUT3", false, 1), ("CLKOUT3B", false, 1), ("CLKOUT4", false, 1), ("CLKOUT5", false, 1), ("CLKOUT6", false, 1), ("LOCKED", false, 1),
    ];
    const PLL_ADV: &[(&str, bool, u32)] = &[
        ("CLKFBIN", true, 1), ("CLKIN1", true, 1), ("CLKIN2", true, 1), ("CLKINSEL", true, 1), ("DADDR", true, 7), ("DCLK", true, 1), ("DEN", true, 1),
        ("DI", true, 16), ("DWE", true, 1), ("PWRDWN", true, 1), ("RST", true, 1), ("CLKFBOUT", false, 1), ("CLKOUT0", false, 1), ("CLKOUT1", false, 1),
        ("CLKOUT2", false, 1), ("CLKOUT3", false, 1), ("CLKOUT4", false, 1), ("CLKOUT5", false, 1), ("DO", false, 16), ("DRDY", false, 1), ("LOCKED", false, 1),
    ];
    Some(match module {
        "RAMB18E1" => RAMB18,
        "RAMB36E1" => RAMB36,
        "DSP48E1" => DSP,
        "MMCME2_ADV" => MMCM_ADV,
        "MMCME2_BASE" => MMCM_BASE,
        "PLLE2_ADV" => PLL_ADV,
        "PLLE2_BASE" => &[
            ("CLKFBIN", true, 1), ("CLKIN1", true, 1), ("PWRDWN", true, 1), ("RST", true, 1), ("CLKFBOUT", false, 1), ("CLKOUT0", false, 1),
            ("CLKOUT1", false, 1), ("CLKOUT2", false, 1), ("CLKOUT3", false, 1), ("CLKOUT4", false, 1), ("CLKOUT5", false, 1), ("LOCKED", false, 1),
        ],
        "BUFG" => &[("I", true, 1), ("O", false, 1)],
        "BUFGCE" => &[("I", true, 1), ("CE", true, 1), ("O", false, 1)],
        "BUFGCTRL" => &[
            ("CE0", true, 1), ("CE1", true, 1), ("I0", true, 1), ("I1", true, 1), ("IGNORE0", true, 1),
            ("IGNORE1", true, 1), ("S0", true, 1), ("S1", true, 1), ("O", false, 1),
        ],
        "BUFIO" => &[("I", true, 1), ("O", false, 1)],
        "BUFR" => &[("I", true, 1), ("CE", true, 1), ("CLR", true, 1), ("O", false, 1)],
        "IBUFDS" | "IBUFGDS" => &[("I", true, 1), ("IB", true, 1), ("O", false, 1)],
        "OBUFDS" => &[("I", true, 1), ("O", false, 1), ("OB", false, 1)],
        "OBUFTDS" => &[("I", true, 1), ("T", true, 1), ("O", false, 1), ("OB", false, 1)],
        "IOBUFDS" => &[("I", true, 1), ("T", true, 1), ("O", false, 1), ("IO", false, 1), ("IOB", false, 1)],
        "ISERDESE2" => &[
            ("BITSLIP", true, 1), ("CE1", true, 1), ("CE2", true, 1), ("CLK", true, 1), ("CLKB", true, 1),
            ("CLKDIV", true, 1), ("CLKDIVP", true, 1), ("D", true, 1), ("DDLY", true, 1),
            ("DYNCLKDIVSEL", true, 1), ("DYNCLKSEL", true, 1), ("OCLK", true, 1), ("OCLKB", true, 1),
            ("OFB", true, 1), ("RST", true, 1), ("SHIFTIN1", true, 1), ("SHIFTIN2", true, 1),
            ("O", false, 1), ("Q1", false, 1), ("Q2", false, 1), ("Q3", false, 1), ("Q4", false, 1),
            ("Q5", false, 1), ("Q6", false, 1), ("Q7", false, 1), ("Q8", false, 1),
            ("SHIFTOUT1", false, 1), ("SHIFTOUT2", false, 1),
        ],
        "OSERDESE2" => &[
            ("CLK", true, 1), ("CLKDIV", true, 1), ("D1", true, 1), ("D2", true, 1), ("D3", true, 1),
            ("D4", true, 1), ("D5", true, 1), ("D6", true, 1), ("D7", true, 1), ("D8", true, 1),
            ("OCE", true, 1), ("RST", true, 1), ("SHIFTIN1", true, 1), ("SHIFTIN2", true, 1),
            ("T1", true, 1), ("T2", true, 1), ("T3", true, 1), ("T4", true, 1),
            ("TBYTEIN", true, 1), ("TCE", true, 1),
            ("OFB", false, 1), ("OQ", false, 1), ("SHIFTOUT1", false, 1), ("SHIFTOUT2", false, 1),
            ("TBYTEOUT", false, 1), ("TFB", false, 1), ("TQ", false, 1),
        ],
        "DNA_PORT" => &[("CLK", true, 1), ("DIN", true, 1), ("READ", true, 1), ("SHIFT", true, 1), ("DOUT", false, 1)],
        "STARTUPE2" => &[
            ("CLK", true, 1), ("GSR", true, 1), ("GTS", true, 1), ("KEYCLEARB", true, 1), ("PACK", true, 1),
            ("USRCCLKO", true, 1), ("USRCCLKTS", true, 1), ("USRDONEO", true, 1), ("USRDONETS", true, 1),
            ("CFGCLK", false, 1), ("CFGMCLK", false, 1), ("EOS", false, 1), ("PREQ", false, 1),
        ],
        "BSCANE2" => &[
            ("TDO", true, 1), ("CAPTURE", false, 1), ("DRCK", false, 1), ("RESET", false, 1), ("RUNTEST", false, 1),
            ("SEL", false, 1), ("SHIFT", false, 1), ("TCK", false, 1), ("TDI", false, 1), ("TMS", false, 1),
            ("UPDATE", false, 1),
        ],
        "ICAPE2" => &[("CLK", true, 1), ("CSIB", true, 1), ("I", true, 32), ("RDWRB", true, 1), ("O", false, 32)],
        "FRAME_ECCE2" => &[
            ("CRCERROR", false, 1), ("ECCERROR", false, 1), ("ECCERRORSINGLE", false, 1), ("FAR", false, 26),
            ("SYNBIT", false, 5), ("SYNDROME", false, 13), ("SYNDROMEVALID", false, 1), ("SYNWORD", false, 7),
        ],
        "USR_ACCESSE2" => &[("CFGCLK", false, 1), ("DATA", false, 32), ("DATAVALID", false, 1)],
        "CAPTUREE2" => &[("CAP", true, 1), ("CLK", true, 1)],
        "IDDR" => &[("C", true, 1), ("CE", true, 1), ("D", true, 1), ("R", true, 1), ("S", true, 1), ("Q1", false, 1), ("Q2", false, 1)],
        "ODDR" => &[("C", true, 1), ("CE", true, 1), ("D1", true, 1), ("D2", true, 1), ("R", true, 1), ("S", true, 1), ("Q", false, 1)],
        "SRL16E" => &[("A0", true, 1), ("A1", true, 1), ("A2", true, 1), ("A3", true, 1), ("CE", true, 1), ("CLK", true, 1), ("D", true, 1), ("Q", false, 1)],
        "SRLC32E" => &[("A", true, 5), ("CE", true, 1), ("CLK", true, 1), ("D", true, 1), ("Q", false, 1), ("Q31", false, 1)],
        "CARRY4" => &[("CI", true, 1), ("CYINIT", true, 1), ("DI", true, 4), ("S", true, 4), ("CO", false, 4), ("O", false, 4)],
        // LUT RAM (see `super::lutram`).
        "RAM32M" | "RAM64M" => {
            const M32: &[(&str, bool, u32)] = &[
                ("ADDRA", true, 5), ("ADDRB", true, 5), ("ADDRC", true, 5), ("ADDRD", true, 5), ("DIA", true, 2), ("DIB", true, 2), ("DIC", true, 2),
                ("DID", true, 2), ("WCLK", true, 1), ("WE", true, 1), ("DOA", false, 2), ("DOB", false, 2), ("DOC", false, 2), ("DOD", false, 2),
            ];
            const M64: &[(&str, bool, u32)] = &[
                ("ADDRA", true, 6), ("ADDRB", true, 6), ("ADDRC", true, 6), ("ADDRD", true, 6), ("DIA", true, 1), ("DIB", true, 1), ("DIC", true, 1),
                ("DID", true, 1), ("WCLK", true, 1), ("WE", true, 1), ("DOA", false, 1), ("DOB", false, 1), ("DOC", false, 1), ("DOD", false, 1),
            ];
            if module == "RAM32M" { M32 } else { M64 }
        }
        "RAM32X1S" => &[("A0", true, 1), ("A1", true, 1), ("A2", true, 1), ("A3", true, 1), ("A4", true, 1), ("D", true, 1), ("WCLK", true, 1), ("WE", true, 1), ("O", false, 1)],
        "RAM64X1S" => &[("A0", true, 1), ("A1", true, 1), ("A2", true, 1), ("A3", true, 1), ("A4", true, 1), ("A5", true, 1), ("D", true, 1), ("WCLK", true, 1), ("WE", true, 1), ("O", false, 1)],
        "RAM128X1S" => &[
            ("A0", true, 1), ("A1", true, 1), ("A2", true, 1), ("A3", true, 1), ("A4", true, 1), ("A5", true, 1), ("A6", true, 1), ("D", true, 1),
            ("WCLK", true, 1), ("WE", true, 1), ("O", false, 1),
        ],
        "RAM256X1S" => &[("A", true, 8), ("D", true, 1), ("WCLK", true, 1), ("WE", true, 1), ("O", false, 1)],
        "RAM32X1D" => &[
            ("A0", true, 1), ("A1", true, 1), ("A2", true, 1), ("A3", true, 1), ("A4", true, 1), ("DPRA0", true, 1), ("DPRA1", true, 1), ("DPRA2", true, 1),
            ("DPRA3", true, 1), ("DPRA4", true, 1), ("D", true, 1), ("WCLK", true, 1), ("WE", true, 1), ("SPO", false, 1), ("DPO", false, 1),
        ],
        "RAM64X1D" => &[
            ("A0", true, 1), ("A1", true, 1), ("A2", true, 1), ("A3", true, 1), ("A4", true, 1), ("A5", true, 1), ("DPRA0", true, 1), ("DPRA1", true, 1),
            ("DPRA2", true, 1), ("DPRA3", true, 1), ("DPRA4", true, 1), ("DPRA5", true, 1), ("D", true, 1), ("WCLK", true, 1), ("WE", true, 1),
            ("SPO", false, 1), ("DPO", false, 1),
        ],
        "RAM128X1D" => &[("A", true, 7), ("DPRA", true, 7), ("D", true, 1), ("WCLK", true, 1), ("WE", true, 1), ("SPO", false, 1), ("DPO", false, 1)],
        _ => return REGISTERED.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(m, _)| *m == module).map(|(_, p)| *p),
    })
}

impl Elab {
    /// An instance of a device primitive: a hard cell with its parameters
    /// as attributes and one pin per port bit (`NAME<i>` for a bus).
    pub fn prim_instance(&mut self, d: &InstDecl, ports: &[(&str, bool, u32)], sc: usize, name: String) -> R<()> {
        let env = &mut Env::default();
        let mut attrs = Vec::new();
        for (p, arg) in &d.params {
            let Some(p) = p else { return self.err(format!("parameters of primitive '{}' must be given by name", d.module)) };
            let ParamArg::Expr(e) = arg else { return self.err(format!("parameter '{p}' needs a value")) };
            let v = match e {
                Expr::Str(s) | Expr::Real(s) => s.clone(),
                Expr::Unary("-", x) if matches!(**x, Expr::Real(_)) => match &**x {
                    Expr::Real(s) => format!("-{s}"),
                    _ => unreachable!(),
                },
                _ if self.is_real(e, sc) => format!("{:?}", self.const_real(e, sc)?),
                _ => {
                    let v = self.eval_self(e, sc, env)?;
                    let Some(bits) = self.dag.as_const(v.n).map(|b| b.to_vec()) else { return self.err(format!("parameter '{p}' is not constant")) };
                    if p.starts_with("INIT") || p.starts_with("SRVAL") || bits.len() > 32 {
                        hex(&bits)
                    } else {
                        let x = super::dag::to_u128(&bits).unwrap();
                        if v.ty.signed() && bits.last() == Some(&true) && bits.len() < 128 {
                            format!("{}", x as i128 - (1i128 << bits.len()))
                        } else {
                            format!("{x}")
                        }
                    }
                }
            };
            attrs.push((p.clone(), v));
        }
        if d.wildcard {
            return self.err(format!("'.*' on primitive '{}' is not supported", d.module));
        }
        let hi = self.hard.len() as u32;
        let (mut ins, mut outs) = (Vec::new(), Vec::new());
        let pin = |p: &str, w: u32, k: u32| if w == 1 { p.to_string() } else { format!("{p}{k}") };
        for c in &d.conns {
            let Some(port) = &c.port else { return self.err(format!("ports of primitive '{}' must be connected by name", d.module)) };
            let Some(&(_, input, w)) = ports.iter().find(|x| x.0 == port) else {
                return self.err(format!("primitive '{}' has no port '{port}'", d.module));
            };
            let Some(e) = &c.expr else { continue };
            if input {
                let v = self.eval_assign(e, w, sc, env)?;
                for k in 0..w {
                    ins.push((pin(port, w, k), v, k));
                }
            } else if d.module == "IOBUFDS" && matches!(port.as_str(), "IO" | "IOB") {
                let targets = self.static_targets(e, sc, env)?;
                for (sig, lo, tw, _) in targets {
                    for i in 0..tw {
                        if !self.inout_ports.contains(&sig) {
                            return self.err(format!("port '{port}' of IOBUFDS must connect to a top-level inout port"));
                        }
                        outs.push((pin(port, w, i), sig, lo + i));
                    }
                }
            } else {
                let targets = self.static_targets(e, sc, env)?;
                let total: u32 = targets.iter().map(|t| t.2).sum();
                let mut hi_bit = total;
                for (sig, lo, tw, _) in targets {
                    hi_bit -= tw;
                    for i in 0..tw {
                        let k = hi_bit + i;
                        if k < w {
                            self.drive(sig, lo + i, Drv::Hard(hi))?;
                            outs.push((pin(port, w, k), sig, lo + i));
                        }
                    }
                }
            }
        }
        self.hard.push(Hard { name, module: d.module.clone(), attrs, ins, outs });
        Ok(())
    }
}
