//! LUT RAM (7-series distributed RAM in SLICEM LUTs) for the memories block
//! RAM does not take: an asynchronous read, more ports than block RAM has,
//! or fewer than [`super::mem::MIN_BITS`] bits. Like block RAM it is built
//! only with [`super::set_hard`] on.
//!
//! The memory needs one write port, or two write ports on the same clock
//! and edge and at depth 16 or deeper (a shallower two-port memory costs
//! more LUTs as two RAM copies plus an owner register than as flops); a
//! falling-edge write sets `IS_WCLK_INVERTED` on the cells (the svcheck RAM
//! models honour it) and keeps the root clock on `WCLK`. A variable byte
//! part-select write is expanded into per-byte-lane enables in
//! [`super::mem::mem_write`], so it lands here like a whole-byte write.
//! There is no minimum size: a multi-element array of any total size builds
//! as LUT RAM, with the unused INIT bits reading 0. A memory with no write
//! port at all (a ROM) builds with its write enable tied off.
//!
//! Two write ports get one copy of the RAM each, plus a per-byte
//! last-writer owner register (one flop per address per byte): a read byte
//! comes from the copy that wrote it most recently, so the second port wins
//! a same-address conflict and the ports merge byte-wise on a shared
//! address. The owner is capped at 1024 flops; past that the memory goes to
//! flops. The dual path also needs depth at least 16 (see above).
//!
//! Every read is asynchronous: a read inside a clocked process sees the
//! contents before the edge, which is what the LUT shows until the write
//! lands at the edge. Cells (UG953), by depth:
//!
//! * up to 32: `RAM32M` (LUTs A-C hold 32 x 2 each and read anywhere, LUT D
//!   reads at the write address), `RAM32X1S` / `RAM32X1D` for one bit;
//! * up to 64: `RAM64M`, `RAM64X1S` / `RAM64X1D`;
//! * up to 128, or deeper in banks of 128 picked by the high address bits:
//!   `RAM128X1D` per bit and read address (`RAM128X1S` when every read is
//!   at the write address);
//! * up to 256 with every read at the write address: `RAM256X1S`.
//!
//! Contents are the memory's power-up value. Writes outside the memory do
//! nothing; a read address wider than the cells needs reads aliased, as the
//! flop-built memory does.

use super::dag::{bits_for_u, N};
use super::elab::{Elab, R};
use super::lower::{Drv, Hard, Reg};
use std::collections::HashMap;

fn clog2(x: u64) -> u32 {
    bits_for_u(x.saturating_sub(1) as u128)
}

fn hex(bits: &[bool]) -> String {
    let digits = bits.len().div_ceil(4).max(1);
    let s: String = (0..digits)
        .rev()
        .map(|d| {
            let v = (0..4).filter(|b| bits.get(d * 4 + b).copied().unwrap_or(false)).fold(0, |v, b| v | 1 << b);
            char::from_digit(v, 16).unwrap().to_ascii_uppercase()
        })
        .collect();
    format!("{}'h{s}", bits.len())
}

/// A cell being built.
struct Cell {
    module: &'static str,
    attrs: Vec<(String, String)>,
    ins: Vec<(String, N, u32)>,
    /// (pin, read address index, data bit).
    outs: Vec<(String, usize, u32)>,
}

/// One copy of a LUT RAM memory: the hidden signals its reads come from,
/// per read address and bank, with the address width of the cells.
struct LutramCopy {
    outs: Vec<Vec<u32>>,
    cbits: u32,
    nbank: u32,
    /// Read addresses, extended to `cbits + clog2(nbank)` bits.
    ras: Vec<N>,
}

impl Elab {
    /// Build memory `m` as LUT RAM, or ask for it in flops. `why` says why
    /// block RAM did not take it; `users` is [`Elab::build_mems`]' map of
    /// what reads each hidden read signal.
    pub(super) fn build_lutram(&mut self, m: usize, users: &HashMap<u32, Vec<Option<usize>>>, why: &str) -> R<()> {
        // Write ports: none (a ROM), one, or two on the same clock and edge.
        let (nw, clk, neg, depth, ew) = {
            let mem = &self.mem.mems[m];
            let (clk, neg) = mem.w.first().map(|w| (w.clk, w.neg)).unwrap_or((0, false));
            (mem.w.len(), clk, neg, mem.depth, mem.ew)
        };
        if nw > 2 {
            return self.retry(m, &format!("{why}; LUT RAM needs at most two write ports, it has {nw}"));
        }
        if self.mem.mems[m].w.iter().any(|w| w.clk != clk || w.neg != neg) {
            return self.retry(m, &format!("{why}; LUT RAM needs its write ports on the same clock and edge"));
        }
        // Each address read and used, once; the reads it serves.
        let (addrs, reads) = {
            let mem = &self.mem.mems[m];
            let mut addrs: Vec<N> = Vec::new();
            let mut reads: Vec<(u32, usize)> = Vec::new();
            for r in &mem.r {
                if users.get(&r.r).is_none_or(|u| u.is_empty()) {
                    continue;
                }
                let k = addrs.iter().position(|a| *a == r.addr).unwrap_or_else(|| {
                    addrs.push(r.addr);
                    addrs.len() - 1
                });
                reads.push((r.r, k));
            }
            (addrs, reads)
        };
        if addrs.is_empty() {
            return Ok(());
        }
        // Every read address is one more copy of the RAM. Once the copies
        // hold as many LUTs as the array has bits, registers are smaller
        // (an array read at each index at once is a set of registers).
        if addrs.len() as u32 * depth.div_ceil(64) >= depth {
            return self.retry(m, &format!("{why}; it is read at {} addresses at once, which is smaller in registers", addrs.len()));
        }
        // The write port as Dag nodes: (clock, address, write data, byte
        // enables, falling edge). No write port is a ROM, whose write
        // enable is tied off and whose clock and address are constant.
        let port = |e: &mut Elab, wp: usize| -> (N, N, N, N, bool) {
            if wp >= nw {
                let abits = clog2(depth as u64).max(1);
                return (e.dag.bit(false), e.dag.zero(abits), e.dag.zero(ew), e.dag.zero(ew.div_ceil(8)), false);
            }
            let (wclk, waddr, wd, we, wneg) = {
                let w = &e.mem.mems[m].w[wp];
                (w.clk, w.addr, w.wd, w.we, w.neg)
            };
            (wclk, waddr, e.dag.read(wd, ew), e.dag.read(we, ew.div_ceil(8)), wneg)
        };
        if nw <= 1 {
            let p0 = port(self, 0);
            let copy = self.build_lutram_copy(m, p0, "", &addrs)?;
            return self.drive_lutram_reads(m, &reads, &copy, None);
        }
        // Two write ports: one copy each, plus a per-byte last-writer owner.
        // The second copy, the owner register, and the per-read copy muxes
        // cost more LUTs than the flop version for a shallow memory, so the
        // dual path only runs at depth 16 or deeper, where it pays off; a
        // shallower two-port memory stays in flops. (Ibex pins this: its
        // depth-3 RVFI trace arrays took the dual path and cost 68 packed
        // LUTs and 2 levels of depth; at depth 16 the dual copy is cheaper
        // than the flop read muxes it replaces.)
        let nb = ew.div_ceil(8);
        if depth < 16 {
            return self.retry(m, &format!("{why}; two write ports need depth at least 16 for LUT RAM, it has {depth}"));
        }
        if depth * nb > 1024 {
            return self.retry(m, &format!("{why}; two write ports need a last-writer owner of {} flops", depth * nb));
        }
        let pa = port(self, 0);
        let ca = self.build_lutram_copy(m, pa, "_a", &addrs)?;
        let pb = port(self, 1);
        let cb = self.build_lutram_copy(m, pb, "_b", &addrs)?;
        let owner = self.build_lutram_owner(m, clk, neg)?;
        self.drive_lutram_reads(m, &reads, &ca, Some((&cb, owner)))
    }

    /// The last-writer owner for a two-write-port memory: one flop per
    /// address per byte, 1 when the second port wrote that byte most
    /// recently. Both copies start with the same contents, so the owner
    /// powers up at 0 (the first copy wins).
    fn build_lutram_owner(&mut self, m: usize, clk: N, neg: bool) -> R<u32> {
        let (depth, ew, mname) = {
            let mem = &self.mem.mems[m];
            (mem.depth, mem.ew, self.sigs[mem.sig as usize].name.clone())
        };
        let nb = ew.div_ceil(8);
        let wps: Vec<(N, u32)> = self.mem.mems[m].w.iter().map(|w| (w.addr, w.we)).collect();
        let owner_w = depth * nb;
        let owner = self.hidden_sig(format!("{mname}_owner"), owner_w);
        let owner_n = self.dag.read(owner, owner_w);
        let aw = wps.iter().map(|(a, _)| self.dag.w(*a)).max().unwrap_or(1).max(bits_for_u(depth as u128));
        let mut bits: Vec<N> = Vec::with_capacity(owner_w as usize);
        for a in (0..depth).rev() {
            for b in (0..nb).rev() {
                let mut dbit = self.dag.slice(owner_n, a * nb + b, 1);
                // The second port wins a conflict: test it first.
                for (wp, val) in [(1usize, true), (0usize, false)] {
                    let (waddr, we) = wps[wp];
                    let wen = self.dag.read(we, nb);
                    let wen_b = self.dag.slice(wen, b, 1);
                    let waddr_x = self.dag.zext(waddr, aw);
                    let ka = self.dag.kval(a as u128, aw);
                    let eq = self.dag.eq(waddr_x, ka);
                    let hit = self.dag.and(wen_b, eq);
                    let one = self.dag.bit(val);
                    dbit = self.dag.mux(hit, one, dbit);
                }
                bits.push(dbit);
            }
        }
        let d = self.dag.concat(bits);
        let ri = self.regs.len() as u32;
        self.regs.push(Reg { sig: owner, d, clk, negedge: neg, mask: vec![true; owner_w as usize], arst: None, arst_mask: vec![false; owner_w as usize] });
        for bit in 0..owner_w {
            self.sigs[owner as usize].drv[bit as usize] = Drv::Reg(ri);
        }
        Ok(owner)
    }

    /// Drive the hidden read signals from one LUT RAM copy, or from two
    /// copies through the per-byte owner register.
    fn drive_lutram_reads(&mut self, m: usize, reads: &[(u32, usize)], a: &LutramCopy, b: Option<(&LutramCopy, u32)>) -> R<()> {
        let ew = self.mem.mems[m].ew;
        let depth = self.mem.mems[m].depth;
        let read_val = |e: &mut Elab, c: &LutramCopy, k: usize| -> N {
            let rows: Vec<N> = c.outs[k].iter().map(|&s| e.dag.read(s, ew)).collect();
            if c.nbank > 1 {
                let hb = e.dag.slice(c.ras[k], c.cbits, clog2(c.nbank as u64));
                e.select(&rows, hb)
            } else {
                rows[0]
            }
        };
        let owner_n = b.map(|(_, o)| self.dag.read(o, depth * ew.div_ceil(8)));
        for &(r, k) in reads {
            let v = match (b, owner_n) {
                (Some((cb, _)), Some(owner_n)) => {
                    let va = read_val(self, a, k);
                    let vb = read_val(self, cb, k);
                    let nb = ew.div_ceil(8);
                    let mut parts: Vec<N> = Vec::new();
                    for by in (0..nb).rev() {
                        let w = (ew - by * 8).min(8);
                        let rows: Vec<N> = (0..depth).map(|x| self.dag.slice(owner_n, x * nb + by, 1)).collect();
                        let ob = self.select(&rows, a.ras[k]);
                        let ab = self.dag.slice(va, by * 8, w);
                        let bb = self.dag.slice(vb, by * 8, w);
                        parts.push(self.dag.mux(ob, bb, ab));
                    }
                    self.dag.concat(parts)
                }
                _ => read_val(self, a, k),
            };
            for bit in 0..ew {
                self.sigs[r as usize].drv[bit as usize] = Drv::Comb(v, bit);
            }
        }
        Ok(())
    }

    /// Build one copy of memory `m` as LUT RAM cells, written by `port`
    /// (write clock, write address, write data, byte enables, falling
    /// edge), and return the hidden signals its reads come from. `tag`
    /// distinguishes the copies of a two-write-port memory.
    fn build_lutram_copy(&mut self, m: usize, port: (N, N, N, N, bool), tag: &str, addrs: &[N]) -> R<LutramCopy> {
        let (wclk, waddr, wdn, wen, neg) = port;
        let (depth, ew, msig, partial, lo) = {
            let mem = &self.mem.mems[m];
            (mem.depth, mem.ew, mem.sig, mem.partial, mem.lo)
        };
        let mname = self.sigs[msig as usize].name.clone();
        let free: Vec<usize> = (0..addrs.len()).filter(|&k| addrs[k] != waddr).collect();
        let at_w = (0..addrs.len()).find(|&k| addrs[k] == waddr);
        let (bank, cbits) = match depth {
            0..=32 => (32u32, 5u32),
            33..=64 => (64, 6),
            129..=256 if free.is_empty() => (256, 8),
            _ => (128, 7),
        };
        let nbank = depth.div_ceil(bank);
        let hbits = clog2(nbank as u64);
        let init: Vec<Vec<bool>> = (0..depth)
            .map(|a| {
                let off = self.sigs[msig as usize].ty.offset(lo + a as i64).unwrap() as usize;
                self.sigs[msig as usize].init[off..off + ew as usize].to_vec()
            })
            .collect();
        let bit_at = |b: u32, a: u32, eb: u32| init.get((b * bank + a) as usize).is_some_and(|e| e[eb as usize]);
        let one = self.dag.bit(true);
        // Addresses: cell bits [0, cbits) and bank bits above.
        let full = |e: &mut Elab, a: N| {
            let w = e.dag.w(a);
            if w < cbits + hbits { e.dag.zext(a, cbits + hbits) } else { a }
        };
        let wa = full(self, waddr);
        let ras: Vec<N> = addrs.iter().map(|&a| full(self, a)).collect();
        // Write enable per lane and bank: writes outside the memory do nothing.
        let waw = self.dag.w(waddr);
        let ok = if waw < 32 && (1u64 << waw) <= depth as u64 {
            one
        } else {
            let w2 = waw.max(bits_for_u(depth as u128)) + 1;
            let a = self.dag.zext(waddr, w2);
            let d = self.dag.kval(depth as u128, w2);
            self.dag.ult(a, d)
        };
        let lanes: Vec<(u32, u32)> = if partial { (0..ew.div_ceil(8)).map(|b| (b * 8, (b * 8 + 8).min(ew))).collect() } else { vec![(0, ew)] };
        let mut cells: Vec<(u32, Cell)> = Vec::new(); // (bank, cell)
        for b in 0..nbank {
            let hit = if nbank > 1 {
                let hb = self.dag.slice(wa, cbits, hbits);
                let k = self.dag.kval(b as u128, hbits);
                self.dag.eq(hb, k)
            } else {
                one
            };
            for &(l0, l1) in &lanes {
                let lane_we = self.dag.slice(wen, l0 / 8, 1);
                let x = self.dag.and(lane_we, ok);
                let wen_bl = self.dag.and(x, hit);
                let common = |ins: &mut Vec<(String, N, u32)>| {
                    ins.push(("WCLK".into(), wclk, 0));
                    ins.push(("WE".into(), wen_bl, 0));
                };
                if bank >= 128 || (ew == 1 && free.len() <= 1) {
                    // One bit per cell: X1S, or X1D per free read address.
                    let (sname, dname) = match bank {
                        32 => ("RAM32X1S", "RAM32X1D"),
                        64 => ("RAM64X1S", "RAM64X1D"),
                        128 => ("RAM128X1S", "RAM128X1D"),
                        _ => ("RAM256X1S", "RAM256X1D"),
                    };
                    for eb in l0..l1 {
                        let contents: Vec<bool> = (0..bank).map(|a| bit_at(b, a, eb)).collect();
                        let mut base = vec![("D".to_string(), wdn, eb)];
                        common(&mut base);
                        for i in 0..cbits {
                            base.push((format!("A{i}"), wa, i));
                        }
                        let attrs = vec![("INIT".to_string(), hex(&contents))];
                        if free.is_empty() {
                            let k = at_w.unwrap();
                            cells.push((b, Cell { module: sname, attrs, ins: base, outs: vec![("O".into(), k, eb)] }));
                            continue;
                        }
                        for (i, &k) in free.iter().enumerate() {
                            let mut ins = base.clone();
                            for j in 0..cbits {
                                ins.push((format!("DPRA{j}"), ras[k], j));
                            }
                            let mut outs = vec![("DPO".to_string(), k, eb)];
                            if let (0, Some(kw)) = (i, at_w) {
                                outs.push(("SPO".into(), kw, eb));
                            }
                            cells.push((b, Cell { module: dname, attrs: attrs.clone(), ins, outs }));
                        }
                    }
                    continue;
                }
                // RAM32M / RAM64M: slots of `bpl` bits per LUT; reads at the
                // write address may take port D, others only A-C.
                let bpl = if bank == 32 { 2 } else { 1 };
                let mut fs: Vec<(usize, u32)> = Vec::new();
                let mut ws: Vec<(usize, u32)> = Vec::new();
                for k in 0..addrs.len() {
                    for g in (l0..l1).step_by(bpl as usize) {
                        if Some(k) == at_w { ws.push((k, g)) } else { fs.push((k, g)) }
                    }
                }
                let ncells = fs.len().div_ceil(3).max((fs.len() + ws.len()).div_ceil(4));
                let (mut fs, mut ws) = (fs.into_iter(), ws.into_iter());
                for _ in 0..ncells {
                    let d_slot = ws.next();
                    let mut abc: Vec<(usize, u32)> = fs.by_ref().take(3).collect();
                    while abc.len() < 3 {
                        match ws.next() {
                            Some(s) => abc.push(s),
                            None => break,
                        }
                    }
                    let mut c = Cell { module: if bank == 32 { "RAM32M" } else { "RAM64M" }, attrs: Vec::new(), ins: Vec::new(), outs: Vec::new() };
                    common(&mut c.ins);
                    for (p, slot) in ['A', 'B', 'C', 'D'].into_iter().zip(abc.into_iter().map(Some).chain([None, None, None]).take(3).chain([d_slot])) {
                        // Port D is written even when nothing reads it: it holds the lane's first bits.
                        let (k, g) = match slot {
                            Some(s) => (Some(s.0), s.1),
                            None if p == 'D' => (None, l0),
                            None => continue,
                        };
                        let addr = if p == 'D' { wa } else { ras[k.unwrap()] };
                        for i in 0..cbits {
                            c.ins.push((format!("ADDR{p}{i}"), addr, i));
                        }
                        let mut contents = vec![false; 64];
                        for j in 0..bpl {
                            let eb = (g + j).min(l1 - 1); // an odd last bit fills both halves
                            let pin = if bpl == 1 { format!("DI{p}") } else { format!("DI{p}{j}") };
                            c.ins.push((pin, wdn, eb));
                            if let Some(k) = k.filter(|_| g + j < l1) {
                                c.outs.push((if bpl == 1 { format!("DO{p}") } else { format!("DO{p}{j}") }, k, eb));
                            }
                            for a in 0..bank {
                                contents[(a * bpl + j) as usize] = k.is_some() && bit_at(b, a, eb);
                            }
                        }
                        c.attrs.push((format!("INIT_{p}"), hex(&contents)));
                    }
                    cells.push((b, c));
                }
            }
        }
        // A falling-edge write inverts the cell clock: the svcheck RAM
        // models (and the Xilinx primitive) honour IS_WCLK_INVERTED, and
        // WCLK stays the root clock, so gated-clock folding still applies.
        if neg {
            for (_, c) in &mut cells {
                c.attrs.push(("IS_WCLK_INVERTED".to_string(), "1".to_string()));
            }
        }
        // Outputs: one hidden signal per read address and bank.
        let mut outs: Vec<Vec<u32>> = Vec::new();
        for k in 0..addrs.len() {
            outs.push((0..nbank).map(|b| self.hidden_sig(format!("{mname}_lr{tag}{k}_{b}"), ew)).collect());
        }
        let n0 = self.hard.len();
        for (i, (b, c)) in cells.into_iter().enumerate() {
            let hi = (n0 + i) as u32;
            let name = format!("{mname}_lutram{tag}{i}");
            let mut hout = Vec::new();
            for (pin, k, eb) in c.outs {
                let s = outs[k][b as usize];
                self.sigs[s as usize].drv[eb as usize] = Drv::Hard(hi);
                hout.push((pin, s, eb));
            }
            self.hard.push(Hard { name, module: c.module.into(), attrs: c.attrs, ins: c.ins, outs: hout });
        }
        Ok(LutramCopy { outs, cbits, nbank, ras })
    }
}
