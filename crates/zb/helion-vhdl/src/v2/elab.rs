//! Elaboration: types, scopes, declarations, hierarchy and nets.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use super::ast::*;
use super::dag::*;

pub type R<X> = Result<X, String>;

pub const INT_MIN: i64 = -(1 << 31);
pub const INT_MAX: i64 = (1 << 31) - 1;

#[derive(Clone, Debug, PartialEq)]
pub enum ArrKind {
    Slv,
    Unsigned,
    Signed,
    BitVec,
    User(String),
}

#[derive(Debug)]
pub struct EnumDef {
    pub name: String,
    /// Identifier literals lowercased; character literals as `'c'`.
    pub lits: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IdxRange {
    pub left: i64,
    pub right: i64,
    pub down: bool,
}

impl IdxRange {
    pub fn len(&self) -> u32 {
        let n = if self.down {
            self.left - self.right + 1
        } else {
            self.right - self.left + 1
        };
        n.max(0) as u32
    }
    pub fn lo(&self) -> i64 {
        self.left.min(self.right)
    }
    pub fn hi(&self) -> i64 {
        self.left.max(self.right)
    }
    pub fn contains(&self, i: i64) -> bool {
        self.len() > 0 && i >= self.lo() && i <= self.hi()
    }
    /// Position counted from the rightmost element (the LSB end).
    pub fn pos(&self, i: i64) -> Option<u32> {
        if !self.contains(i) {
            return None;
        }
        Some(if self.down {
            (i - self.right) as u32
        } else {
            (self.right - i) as u32
        })
    }
    /// Indices from left to right.
    pub fn iter(&self) -> Vec<i64> {
        let n = self.len() as i64;
        (0..n)
            .map(|k| {
                if self.down {
                    self.left - k
                } else {
                    self.left + k
                }
            })
            .collect()
    }
    pub fn canonical(n: u32) -> IdxRange {
        IdxRange {
            left: n as i64 - 1,
            right: 0,
            down: true,
        }
    }
}

#[derive(Debug)]
pub struct ArrTy {
    pub kind: ArrKind,
    pub elem: Ty,
    pub idx: Option<IdxRange>,
    /// Index subtype (integer range or an enumeration).
    pub idx_ty: Ty,
}

#[derive(Debug)]
pub struct RecTy {
    pub name: String,
    pub fields: Vec<(String, Ty)>,
}

#[derive(Clone, Debug)]
pub enum Ty {
    Logic,
    Bit,
    Bool,
    Char,
    Int { lo: i64, hi: i64 },
    Real,
    Time,
    Str,
    Enum(Rc<EnumDef>),
    Arr(Rc<ArrTy>),
    Rec(Rc<RecTy>),
}

pub fn bits_signed(v: i64) -> u32 {
    // bits needed for v in two's complement
    if v >= 0 {
        bits_for_u(v as u128) + 1
    } else {
        bits_for_u((-(v + 1)) as u128) + 1
    }
}

pub fn int_w(lo: i64, hi: i64) -> u32 {
    if lo >= 0 {
        bits_for_u(hi as u128).max(1)
    } else {
        bits_signed(lo).max(bits_signed(hi))
    }
}

pub fn clog2(n: u64) -> u32 {
    if n <= 1 {
        0
    } else {
        64 - (n - 1).leading_zeros()
    }
}

impl Ty {
    pub fn width(&self) -> R<u32> {
        Ok(match self {
            Ty::Logic | Ty::Bit | Ty::Bool => 1,
            Ty::Int { lo, hi } => int_w(*lo, *hi),
            Ty::Enum(e) => clog2(e.lits.len() as u64).max(1),
            Ty::Arr(a) => {
                let Some(idx) = a.idx else {
                    return Err(format!(
                        "unconstrained array type {} has no width here",
                        self.name()
                    ));
                };
                idx.len() * a.elem.width()?
            }
            Ty::Rec(r) => {
                let mut w = 0;
                for (_, t) in &r.fields {
                    w += t.width()?;
                }
                w
            }
            Ty::Real | Ty::Time | Ty::Str | Ty::Char => {
                return Err(format!("type {} is not synthesizable", self.name()));
            }
        })
    }
    pub fn name(&self) -> String {
        match self {
            Ty::Logic => "std_logic".into(),
            Ty::Bit => "bit".into(),
            Ty::Bool => "boolean".into(),
            Ty::Char => "character".into(),
            Ty::Int { lo, hi } => format!("integer range {lo} to {hi}"),
            Ty::Real => "real".into(),
            Ty::Time => "time".into(),
            Ty::Str => "string".into(),
            Ty::Enum(e) => e.name.clone(),
            Ty::Arr(a) => {
                let k = match &a.kind {
                    ArrKind::Slv => "std_logic_vector".to_string(),
                    ArrKind::Unsigned => "unsigned".into(),
                    ArrKind::Signed => "signed".into(),
                    ArrKind::BitVec => "bit_vector".into(),
                    ArrKind::User(n) => n.clone(),
                };
                match a.idx {
                    Some(r) => format!(
                        "{k}({} {} {})",
                        r.left,
                        if r.down { "downto" } else { "to" },
                        r.right
                    ),
                    None => k,
                }
            }
            Ty::Rec(r) => r.name.clone(),
        }
    }
    pub fn arr(&self) -> Option<&Rc<ArrTy>> {
        match self {
            Ty::Arr(a) => Some(a),
            _ => None,
        }
    }
    pub fn is_bit(&self) -> bool {
        matches!(self, Ty::Logic | Ty::Bit)
    }
    /// One-dimensional array of std_logic/bit.
    pub fn is_vec(&self) -> bool {
        matches!(self, Ty::Arr(a) if a.elem.is_bit())
    }
    pub fn is_int(&self) -> bool {
        matches!(self, Ty::Int { .. })
    }
    pub fn with_idx(&self, idx: IdxRange) -> Ty {
        match self {
            Ty::Arr(a) => Ty::Arr(Rc::new(ArrTy {
                kind: a.kind.clone(),
                elem: a.elem.clone(),
                idx: Some(idx),
                idx_ty: a.idx_ty.clone(),
            })),
            t => t.clone(),
        }
    }
    pub fn same_base(&self, o: &Ty) -> bool {
        match (self, o) {
            (Ty::Logic, Ty::Logic)
            | (Ty::Bit, Ty::Bit)
            | (Ty::Bool, Ty::Bool)
            | (Ty::Real, Ty::Real)
            | (Ty::Str, Ty::Str)
            | (Ty::Char, Ty::Char)
            | (Ty::Time, Ty::Time) => true,
            (Ty::Int { .. }, Ty::Int { .. }) => true,
            (Ty::Enum(a), Ty::Enum(b)) => Rc::ptr_eq(a, b) || a.name == b.name,
            (Ty::Arr(a), Ty::Arr(b)) => {
                a.kind == b.kind
                    && (a.kind != ArrKind::User(String::new()) || a.elem.same_base(&b.elem))
            }
            (Ty::Rec(a), Ty::Rec(b)) => Rc::ptr_eq(a, b) || a.name == b.name,
            _ => false,
        }
    }
    pub fn default_bits(&self) -> R<Vec<bool>> {
        Ok(match self {
            Ty::Int { lo, hi } => {
                let w = int_w(*lo, *hi);
                from_u128(*lo as i128 as u128, w)
            }
            Ty::Arr(a) => {
                let n = a.idx.map(|r| r.len()).unwrap_or(0);
                let e = a.elem.default_bits()?;
                let mut v = Vec::new();
                for _ in 0..n {
                    v.extend(e.iter().copied());
                }
                v
            }
            Ty::Rec(r) => {
                let mut v = Vec::new();
                for (_, t) in r.fields.iter().rev() {
                    v.extend(t.default_bits()?);
                }
                v
            }
            t => vec![false; t.width()? as usize],
        })
    }
}

#[derive(Clone, Debug)]
pub enum Val {
    B { ty: Ty, n: N },
    R(f64),
    S(String),
    T,
}

impl Val {
    pub fn ty(&self) -> Ty {
        match self {
            Val::B { ty, .. } => ty.clone(),
            Val::R(_) => Ty::Real,
            Val::S(_) => Ty::Str,
            Val::T => Ty::Time,
        }
    }
}

#[derive(Clone, Debug)]
pub struct SigRef {
    pub net: u32,
    pub off: u32,
    pub ty: Ty,
}

pub struct SubDef {
    pub sp: Subprog,
    pub depth: usize,
}

#[derive(Clone)]
pub enum Sym {
    Sig(SigRef),
    Var(u32, Ty),
    Val(Val),
    Ty(Ty),
    Lits(Vec<(Ty, u32)>),
    Subs(Vec<Rc<SubDef>>),
    Comp(Rc<(Vec<IfDecl>, Vec<IfDecl>)>),
    Pkg,
    Unsupported(String),
    /// `std.textio` file opened for reading (index into `Elab::tio_files`).
    File(u32),
    /// `std.textio` `line` variable (index into `Elab::tio_lines`).
    Line(u32),
}

#[derive(Clone, Debug)]
pub enum DrvSrc {
    Comb(N),
    Reg(u32),
}

#[derive(Clone, Debug)]
pub struct Drv {
    pub lo: u32,
    pub w: u32,
    pub src: DrvSrc,
    pub line: Line,
}

#[derive(Clone, Debug)]
pub struct Net {
    pub name: String,
    pub w: u32,
    pub init: Vec<bool>,
    pub drivers: Vec<Drv>,
}

#[derive(Clone, Debug)]
pub struct Arst {
    pub sig: N,
    pub active_high: bool,
    pub val: N,
}

#[derive(Clone, Debug)]
pub struct Reg {
    pub name: String,
    pub w: u32,
    pub clk: N,
    pub neg: bool,
    pub d: N,
    pub init: Vec<bool>,
    pub arst: Option<Arst>,
    /// A latch, not a flop: `clk` is the gate, and the value follows `d`
    /// while it is 1.
    pub latch: bool,
}

#[derive(Clone, Debug)]
pub struct TopPort {
    pub name: String,
    pub dir: Mode,
    pub net: u32,
    /// SV declared range (None for scalars).
    pub range: Option<(i64, i64)>,
}

/// Execution context of a process or subprogram call.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PxKind {
    Comb,
    Clocked,
    Static,
}

/// Constant nodes that exactly one variable slot owns, so a write to one
/// element can update them in place (a ROM filled element by element in a
/// loop stays linear). Cloning a state gives up ownership on both sides.
#[derive(Debug, Default)]
pub struct Fresh(pub std::cell::RefCell<std::collections::HashSet<N>>);

impl Clone for Fresh {
    fn clone(&self) -> Self {
        self.0.borrow_mut().clear();
        Fresh::default()
    }
}

#[derive(Clone, Debug)]
pub struct St {
    pub fresh: Fresh,
    pub vars: Vec<N>,
    pub pend: BTreeMap<u32, N>,
    /// Memory writes of this run, in order: (net, index, data, enable).
    pub memw: Vec<(u32, N, N, N, u32)>,
    pub ret: N,
    pub retv: Option<N>,
    pub brk: N,
    pub cont: N,
}

pub struct Px {
    pub kind: PxKind,
    pub st: St,
    pub var_tys: Vec<Ty>,
    pub var_names: Vec<String>,
    /// Register net of each process variable (clocked processes).
    pub var_nets: Vec<Option<u32>>,
    pub driven: HashMap<u32, Vec<bool>>,
    pub loops: Vec<Option<String>>,
    pub line: Line,
    pub label: String,
}

pub struct Elab {
    pub dag: Dag,
    pub nets: Vec<Net>,
    pub regs: Vec<Reg>,
    pub global: HashMap<String, Sym>,
    pub scopes: Vec<HashMap<String, Sym>>,
    pub entities: HashMap<String, (Rc<Entity>, Rc<Vec<String>>)>,
    pub archs: HashMap<String, Vec<(Rc<Arch>, Rc<Vec<String>>)>>,
    pub uses: Rc<Vec<String>>,
    pub px: Vec<Px>,
    pub inst_depth: u32,
    pub call_depth: u32,
    pub top_ports: Vec<TopPort>,
    pub top_name: String,
    pub prefix: String,
    /// Declared return type of each active function call.
    pub ret_tys: Vec<Ty>,
    /// Constrained type of the first value returned by each active call.
    pub ret_vtys: Vec<Option<Ty>>,
    /// The string a function being run has returned, if it returns one.
    pub ret_strs: Vec<Option<String>>,
    /// (VHDL name, SV name) for top-level names that are SV keywords.
    pub renames: Vec<(String, String)>,
    /// Warnings ("line N: ..."), for [`super::take_warnings`].
    pub warnings: Vec<String>,
    /// Top-level inout ports (G172), by pad net: the nets that collect the
    /// driven data and the output enable. Reads of the port see the pad
    /// net, which nothing drives; assignments land on the two others, and
    /// emit turns them into `assign pad = oe ? data : 'z`.
    pub inout: HashMap<u32, (u32, u32)>,
    /// Device primitives instantiated in the VHDL, passed to SV as instances.
    pub prims: Vec<PrimInst>,
    /// `std.textio` state, used while elaborating ROM initializers:
    /// (file name, its lines, next line) and the text left in each `line`.
    pub tio_files: Vec<(String, Vec<String>, usize)>,
    pub tio_lines: Vec<String>,
    /// Signal arrays that must stay registers (see `translate_full`).
    pub mem_deny: std::collections::HashSet<String>,
    /// Element width and index direction of each net written as a memory.
    pub mem_shape: HashMap<u32, (u32, bool)>,
    pub mem_ports: Vec<MemPort>,
    /// Nets declared as `shared variable`.
    pub shared: std::collections::HashSet<u32>,
    /// Values for the top entity's generics, by name (G189).
    pub top_generics: Vec<(String, TopGeneric)>,
    /// `attribute A of l : label is v;`: (scope prefix + label, A, v).
    pub label_attrs: Vec<(String, String, Expr)>,
}

/// A generic value given from outside VHDL: a Verilog instance's parameter.
#[derive(Clone, Debug, PartialEq)]
pub enum TopGeneric {
    Int(i128),
    /// A sized literal, most significant bit first.
    Bits(String),
    Str(String),
    Real(f64),
}

impl TopGeneric {
    /// The VHDL literal of this value for a generic of type `t`.
    fn to_expr(&self, t: &Ty, line: Line) -> Expr {
        let int = |b: &str| b.chars().fold(0i128, |a, c| (a << 1) | (c == '1') as i128);
        let bits = |v: i128, w: usize| (0..w).rev().map(|i| if i < 127 && (v >> i) & 1 == 1 { '1' } else { '0' }).collect::<String>();
        match (self, t) {
            (TopGeneric::Str(s), _) => Expr::Str(s.clone()),
            (TopGeneric::Real(r), _) => Expr::Real(*r),
            (TopGeneric::Int(v), Ty::Bool) => Expr::Name(Box::new(Name::Id(if *v != 0 { "true" } else { "false" }.into(), line))),
            (TopGeneric::Bits(b), Ty::Bool) => Expr::Name(Box::new(Name::Id(if b.contains('1') { "true" } else { "false" }.into(), line))),
            (TopGeneric::Int(v), Ty::Logic | Ty::Bit) => Expr::Char(if v & 1 == 1 { '1' } else { '0' }),
            (TopGeneric::Bits(b), Ty::Logic | Ty::Bit) => Expr::Char(if b.ends_with('1') { '1' } else { '0' }),
            (TopGeneric::Int(v), Ty::Arr(_)) => Expr::BitStr(bits(*v, t.width().unwrap_or(32) as usize)),
            (TopGeneric::Bits(b), Ty::Arr(_)) => Expr::BitStr(match t.width().map(|w| w as usize) {
                Ok(w) if b.len() >= w => b[b.len() - w..].to_string(),
                Ok(w) => format!("{}{b}", "0".repeat(w - b.len())),
                Err(_) => b.clone(),
            }),
            (TopGeneric::Bits(b), _) => Expr::Int(int(b)),
            (TopGeneric::Int(v), Ty::Real) => Expr::Real(*v as f64),
            (TopGeneric::Int(v), _) => Expr::Int(*v),
        }
    }
}

/// One write port of a memory net: on `clk`'s edge (falling when `neg`),
/// when `en`, element `idx` takes `data`.
#[derive(Clone, Debug)]
pub struct MemPort {
    pub net: u32,
    pub clk: N,
    pub neg: bool,
    pub idx: N,
    pub data: N,
    pub en: N,
    /// First bit of the element `data` goes to: a byte lane when `data`
    /// is narrower than the element.
    pub lo: u32,
}

/// A device primitive instance (ODDR, PLLE2_BASE, ...): emitted as an SV
/// instance the v2 front end lowers. Each output drives a net nothing else
/// drives, which emit never folds away.
#[derive(Clone, Debug)]
pub struct PrimInst {
    pub label: String,
    pub module: String,
    /// (generic, SV literal).
    pub generics: Vec<(String, String)>,
    /// (port, net).
    pub ins: Vec<(String, u32)>,
    pub outs: Vec<(String, u32)>,
    /// (port, top-level inout pad net, first bit, width): the pad itself.
    pub pads: Vec<(String, u32, u32, u32)>,
}

/// A module of the design's Verilog sources (G189), spelled as there.
#[derive(Clone, Debug)]
pub struct VerilogModule {
    pub name: String,
    pub params: Vec<String>,
    /// In header order.
    pub ports: Vec<(String, Mode)>,
}

thread_local! {
    static VERILOG: std::cell::RefCell<Vec<VerilogModule>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The Verilog modules VHDL may instantiate in the next translations on
/// this thread.
pub fn set_verilog_modules(m: Vec<VerilogModule>) {
    VERILOG.with(|v| *v.borrow_mut() = m);
}

/// The Verilog module a VHDL name binds to: the same spelling first, then
/// any case, as VHDL names have none.
fn verilog_module(name: &str) -> Option<VerilogModule> {
    VERILOG.with(|v| {
        let v = v.borrow();
        v.iter().find(|m| m.name == name).or_else(|| v.iter().find(|m| m.name.eq_ignore_ascii_case(name))).cloned()
    })
}

/// The ports of a pass-through instance, as the module spells them.
struct Pins {
    ports: Vec<(String, Mode)>,
    /// Every port is listed, so positional association works; otherwise
    /// an unlisted port is an input named in upper case (UNISIM).
    listed: bool,
    /// The module's parameters; `None`: generics are named in upper case.
    params: Option<Vec<String>>,
    /// Generic names in declaration order, for positional association.
    gorder: Vec<String>,
}

impl Pins {
    fn port(&self, f: &str) -> Option<(String, Mode)> {
        self.ports.iter().find(|p| p.0.eq_ignore_ascii_case(f)).cloned().or_else(|| (!self.listed).then(|| (f.to_ascii_uppercase(), Mode::In)))
    }
    fn param(&self, g: &str) -> Option<String> {
        match &self.params {
            Some(ps) => ps.iter().find(|p| p.eq_ignore_ascii_case(g)).cloned(),
            None => Some(g.to_ascii_uppercase()),
        }
    }
}

/// Output ports of the device primitives the VHDL front end passes through
/// (UG953); every other port is an input. `None`: not passed through.
fn prim_outputs(module: &str) -> Option<&'static [&'static str]> {
    const PLL: &[&str] = &["CLKFBOUT", "CLKOUT0", "CLKOUT1", "CLKOUT2", "CLKOUT3", "CLKOUT4", "CLKOUT5", "LOCKED", "DO", "DRDY"];
    const MMCM: &[&str] = &[
        "CLKFBOUT", "CLKFBOUTB", "CLKOUT0", "CLKOUT0B", "CLKOUT1", "CLKOUT1B", "CLKOUT2", "CLKOUT2B", "CLKOUT3", "CLKOUT3B",
        "CLKOUT4", "CLKOUT5", "CLKOUT6", "LOCKED", "DO", "DRDY", "PSDONE", "CLKINSTOPPED", "CLKFBSTOPPED",
    ];
    Some(match module {
        "ODDR" => &["Q"],
        "IDDR" => &["Q1", "Q2"],
        "BUFG" | "BUFGCE" => &["O"],
        // Plain cells helion_sv models itself (its `UNISIM` list).
        "IBUF" | "IBUFG" | "OBUF" | "BUFH" | "INV" | "MUXF7" | "MUXF8" | "MUXCY" | "XORCY" | "LUT1" | "LUT2" | "LUT3" | "LUT4" | "LUT5" | "LUT6" => &["O"],
        "FDRE" | "FDSE" | "FDCE" | "FDPE" | "SRL16E" => &["Q"],
        "SRLC32E" => &["Q", "Q31"],
        "IOBUF" | "IOBUFDS" | "BUFIO" | "BUFR" | "BUFMR" | "BUFMRCE" | "BUFHCE" | "BUFGMUX" | "BUFGCTRL" | "IBUFDS" | "IBUFGDS" | "OBUFT" => &["O"],
        "OBUFDS" | "OBUFTDS" => &["O", "OB"],
        "FD" | "FDE" | "FDR" | "FDS" | "FDC" | "FDP" | "SRL16" => &["Q"],
        "SRLC16E" => &["Q", "Q15"],
        "IDELAYCTRL" => &["RDY"],
        "IDELAYE2" => &["CNTVALUEOUT", "DATAOUT"],
        "OSERDESE2" => &["OFB", "OQ", "SHIFTOUT1", "SHIFTOUT2", "TBYTEOUT", "TFB", "TQ"],
        "ISERDESE2" => &["O", "Q1", "Q2", "Q3", "Q4", "Q5", "Q6", "Q7", "Q8", "SHIFTOUT1", "SHIFTOUT2"],
        "RAMB18E1" => &["DOADO", "DOBDO", "DOPADOP", "DOPBDOP"],
        "RAMB36E1" => &["DOADO", "DOBDO", "DOPADOP", "DOPBDOP", "CASCADEOUTA", "CASCADEOUTB", "DBITERR", "ECCPARITY", "RDADDRECC", "SBITERR"],
        "DSP48E1" => &["ACOUT", "BCOUT", "CARRYCASCOUT", "CARRYOUT", "MULTSIGNOUT", "OVERFLOW", "P", "PATTERNBDETECT", "PATTERNDETECT", "PCOUT", "UNDERFLOW"],
        "DNA_PORT" => &["DOUT"],
        "STARTUPE2" => &["CFGCLK", "CFGMCLK", "EOS", "PREQ"],
        "BSCANE2" => &["CAPTURE", "DRCK", "RESET", "RUNTEST", "SEL", "SHIFT", "TCK", "TDI", "TMS", "UPDATE"],
        "ICAPE2" => &["O"],
        "FRAME_ECCE2" => &["CRCERROR", "ECCERROR", "ECCERRORSINGLE", "FAR", "SYNBIT", "SYNDROME", "SYNDROMEVALID", "SYNWORD"],
        "USR_ACCESSE2" => &["CFGCLK", "DATA", "DATAVALID"],
        "CAPTUREE2" => &[],
        "GND" => &["G"],
        "VCC" => &["P"],
        "PLLE2_BASE" | "PLLE2_ADV" => PLL,
        "MMCME2_BASE" | "MMCME2_ADV" => MMCM,
        _ => return GENERATED.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(m, _)| *m == module).map(|(_, o)| *o),
    })
}

/// Modules generated outside the VHDL sources (IP built from an `.xci`):
/// (module name, its output ports), in upper case as instances are written.
static GENERATED: std::sync::Mutex<Vec<(&'static str, &'static [&'static str])>> = std::sync::Mutex::new(Vec::new());

/// Announce a generated module so VHDL can instantiate it. The names live
/// for the process: one build announces a handful.
pub fn register_module(name: &str, outputs: &[String]) {
    let outs: Vec<&'static str> = outputs.iter().map(|o| &*o.to_ascii_uppercase().leak()).collect();
    GENERATED.lock().unwrap_or_else(|e| e.into_inner()).push((name.to_ascii_uppercase().leak(), outs.leak()));
}

pub fn err<X>(line: Line, msg: impl AsRef<str>) -> R<X> {
    Err(format!("line {line}: {}", msg.as_ref()))
}

impl Elab {
    /// The error that makes `translate_full` retry with `net` kept as registers.
    pub fn not_a_memory(&self, net: u32) -> String {
        format!("\u{1}{}\u{1}", self.nets[net as usize].name)
    }

    pub fn new() -> Self {
        let mut e = Elab {
            dag: Dag::default(),
            nets: Vec::new(),
            regs: Vec::new(),
            global: HashMap::new(),
            scopes: Vec::new(),
            entities: HashMap::new(),
            archs: HashMap::new(),
            uses: Rc::new(Vec::new()),
            px: Vec::new(),
            inst_depth: 0,
            call_depth: 0,
            top_ports: Vec::new(),
            top_name: String::new(),
            prefix: String::new(),
            ret_tys: Vec::new(),
            ret_vtys: Vec::new(),
            ret_strs: Vec::new(),
            renames: Vec::new(),
            warnings: Vec::new(),
            inout: HashMap::new(),
            prims: Vec::new(),
            tio_files: Vec::new(),
            tio_lines: Vec::new(),
            mem_deny: Default::default(),
            mem_shape: HashMap::new(),
            mem_ports: Vec::new(),
            shared: Default::default(),
            top_generics: Vec::new(),
            label_attrs: Vec::new(),
        };
        e.std_env();
        e
    }

    fn std_env(&mut self) {
        let g = &mut self.global;
        let natural = Ty::Int { lo: 0, hi: INT_MAX };
        let mk_arr = |kind: ArrKind, elem: Ty, idx_ty: Ty| {
            Ty::Arr(Rc::new(ArrTy {
                kind,
                elem,
                idx: None,
                idx_ty,
            }))
        };
        for n in ["std_ulogic", "std_logic", "x01", "x01z", "ux01", "ux01z"] {
            g.insert(n.into(), Sym::Ty(Ty::Logic));
        }
        g.insert("bit".into(), Sym::Ty(Ty::Bit));
        g.insert("boolean".into(), Sym::Ty(Ty::Bool));
        g.insert("character".into(), Sym::Ty(Ty::Char));
        g.insert(
            "integer".into(),
            Sym::Ty(Ty::Int {
                lo: INT_MIN,
                hi: INT_MAX,
            }),
        );
        g.insert("natural".into(), Sym::Ty(natural.clone()));
        g.insert("positive".into(), Sym::Ty(Ty::Int { lo: 1, hi: INT_MAX }));
        g.insert("real".into(), Sym::Ty(Ty::Real));
        g.insert("time".into(), Sym::Ty(Ty::Time));
        g.insert("delay_length".into(), Sym::Ty(Ty::Time));
        g.insert("string".into(), Sym::Ty(Ty::Str));
        for n in ["std_logic_vector", "std_ulogic_vector"] {
            g.insert(
                n.into(),
                Sym::Ty(mk_arr(ArrKind::Slv, Ty::Logic, natural.clone())),
            );
        }
        for n in ["unsigned", "unresolved_unsigned", "u_unsigned"] {
            g.insert(
                n.into(),
                Sym::Ty(mk_arr(ArrKind::Unsigned, Ty::Logic, natural.clone())),
            );
        }
        for n in ["signed", "unresolved_signed", "u_signed"] {
            g.insert(
                n.into(),
                Sym::Ty(mk_arr(ArrKind::Signed, Ty::Logic, natural.clone())),
            );
        }
        g.insert(
            "bit_vector".into(),
            Sym::Ty(mk_arr(ArrKind::BitVec, Ty::Bit, natural.clone())),
        );
        g.insert(
            "boolean_vector".into(),
            Sym::Ty(mk_arr(
                ArrKind::User("boolean_vector".into()),
                Ty::Bool,
                natural.clone(),
            )),
        );
        g.insert(
            "integer_vector".into(),
            Sym::Ty(mk_arr(
                ArrKind::User("integer_vector".into()),
                Ty::Int {
                    lo: INT_MIN,
                    hi: INT_MAX,
                },
                natural.clone(),
            )),
        );
        g.insert("true".into(), Sym::Lits(vec![(Ty::Bool, 1)]));
        g.insert("false".into(), Sym::Lits(vec![(Ty::Bool, 0)]));
        let sev = Rc::new(EnumDef {
            name: "severity_level".into(),
            lits: vec![
                "note".into(),
                "warning".into(),
                "error".into(),
                "failure".into(),
            ],
        });
        g.insert("severity_level".into(), Sym::Ty(Ty::Enum(sev.clone())));
        for (i, l) in sev.lits.iter().enumerate() {
            g.insert(
                l.clone(),
                Sym::Lits(vec![(Ty::Enum(sev.clone()), i as u32)]),
            );
        }
        for p in [
            "work",
            "ieee",
            "std",
            "std_logic_1164",
            "numeric_std",
            "numeric_std_unsigned",
            "numeric_bit",
            "std_logic_arith",
            "std_logic_unsigned",
            "std_logic_signed",
            "std_logic_misc",
            "math_real",
            "standard",
            "textio",
            "std_logic_textio",
            "env",
            "fixed_pkg",
            "float_pkg",
            "unisim",
            "vcomponents",
            "unimacro",
        ] {
            g.insert(p.into(), Sym::Pkg);
        }
    }

    pub fn lookup(&self, name: &str) -> Option<&Sym> {
        for s in self.scopes.iter().rev() {
            if let Some(x) = s.get(name) {
                return Some(x);
            }
        }
        self.global.get(name)
    }

    pub fn declare(&mut self, name: &str, sym: Sym) {
        let tab = match self.scopes.last_mut() {
            Some(t) => t,
            None => &mut self.global,
        };
        match (&sym, tab.get_mut(name)) {
            (Sym::Lits(new), Some(Sym::Lits(old))) => old.extend(new.iter().cloned()),
            (Sym::Subs(new), Some(Sym::Subs(old))) => {
                for n in new {
                    // A body replaces a matching declaration.
                    if n.sp.body.is_some() {
                        if let Some(k) = old.iter().position(|o| {
                            o.sp.body.is_none()
                                && o.sp.params.iter().map(|p| p.names.len()).sum::<usize>()
                                    == n.sp.params.iter().map(|p| p.names.len()).sum::<usize>()
                        }) {
                            old[k] = n.clone();
                            continue;
                        }
                    }
                    old.push(n.clone());
                }
            }
            _ => {
                tab.insert(name.to_string(), sym);
            }
        }
    }

    pub fn uses_pkg(&self, p: &str) -> bool {
        self.uses.iter().any(|u| u.ends_with(p))
    }

    // ------------------------------------------------------------------
    // Nets

    pub fn new_net(&mut self, name: String, w: u32, init: Vec<bool>) -> u32 {
        assert_eq!(init.len() as u32, w);
        self.nets.push(Net {
            name,
            w,
            init,
            drivers: Vec::new(),
        });
        (self.nets.len() - 1) as u32
    }

    pub fn read_sig(&mut self, s: &SigRef) -> R<Val> {
        let w = s.ty.width()?;
        let nw = self.nets[s.net as usize].w;
        let r = self.dag.read(s.net, nw);
        let n = self.dag.slice(r, s.off, w);
        Ok(Val::B {
            ty: s.ty.clone(),
            n,
        })
    }

    pub fn add_driver(&mut self, net: u32, lo: u32, w: u32, src: DrvSrc, line: Line) {
        if w == 0 {
            return;
        }
        self.nets[net as usize]
            .drivers
            .push(Drv { lo, w, src, line });
    }

    // ------------------------------------------------------------------
    // Static evaluation helpers

    pub fn static_int(&mut self, e: &Expr, line: Line) -> R<i64> {
        let v = self.eval_static(e, None, line)?;
        self.val_to_int(&v)
            .ok_or_else(|| format!("line {line}: expected a static integer expression"))
    }

    pub fn val_to_int(&self, v: &Val) -> Option<i64> {
        match v {
            Val::B {
                ty: Ty::Int { lo, .. },
                n,
            } => {
                let bits = self.dag.as_const(*n)?;
                Some(decode_int(bits, *lo < 0))
            }
            Val::B {
                ty: Ty::Enum(_) | Ty::Bool | Ty::Logic | Ty::Bit,
                n,
            } => {
                let bits = self.dag.as_const(*n)?;
                Some(decode_int(bits, false))
            }
            Val::R(r) => Some(r.round() as i64),
            _ => None,
        }
    }

    pub fn int_val(&mut self, v: i64) -> Val {
        let w = int_w(v, v);
        let n = self.dag.kval(v as i128 as u128, w);
        Val::B {
            ty: Ty::Int { lo: v, hi: v },
            n,
        }
    }

    /// Evaluate an expression that must be static (outside a process).
    pub fn eval_static(&mut self, e: &Expr, want: Option<&Ty>, line: Line) -> R<Val> {
        let pushed = self.px.is_empty();
        if pushed {
            self.push_px(PxKind::Static, line, "static".into());
        }
        let r = self.eval(e, want, line);
        if pushed {
            self.px.pop();
        }
        r
    }

    pub fn push_px(&mut self, kind: PxKind, line: Line, label: String) {
        let z = self.dag.bit(false);
        self.px.push(Px {
            kind,
            st: St {
                fresh: Fresh::default(),
                vars: Vec::new(),
                pend: BTreeMap::new(),
                memw: Vec::new(),
                ret: z,
                retv: None,
                brk: z,
                cont: z,
            },
            var_tys: Vec::new(),
            var_names: Vec::new(),
            var_nets: Vec::new(),
            driven: HashMap::new(),
            loops: Vec::new(),
            line,
            label,
        });
    }

    // ------------------------------------------------------------------
    // Types

    pub fn eval_range(&mut self, r: &Range, line: Line) -> R<(IdxRange, Ty)> {
        match r {
            Range::Dir(a, down, b) => {
                let av = self.eval_static(a, None, line)?;
                let bv = self.eval_static(b, Some(&av.ty()), line)?;
                let ty = match av.ty() {
                    Ty::Enum(e) => Ty::Enum(e),
                    _ => Ty::Int {
                        lo: INT_MIN,
                        hi: INT_MAX,
                    },
                };
                let l = self
                    .val_to_int(&av)
                    .ok_or_else(|| format!("line {line}: range bound is not static"))?;
                let rr = self
                    .val_to_int(&bv)
                    .ok_or_else(|| format!("line {line}: range bound is not static"))?;
                Ok((
                    IdxRange {
                        left: l,
                        right: rr,
                        down: *down,
                    },
                    ty,
                ))
            }
            Range::Name(n) => {
                if let Name::Attr(p, a, dim_arg) = &**n {
                    if a == "range" || a == "reverse_range" {
                        let mut t = self.prefix_ty(p, line)?;
                        if let Some(dim_e) = dim_arg {
                            let dv = self.eval_static(dim_e, None, line)?;
                            let dim = self
                                .val_to_int(&dv)
                                .ok_or_else(|| format!("line {line}: '{a} dimension is not static"))?;
                            if dim < 1 {
                                return err(line, format!("'{a} dimension {dim} must be >= 1"));
                            }
                            for _ in 1..dim {
                                t = match t {
                                    Ty::Arr(at) => at.elem.clone(),
                                    _ => return err(line, format!("'{a}({dim}) on non-array type {}", t.name())),
                                };
                            }
                        }
                        let (r, it) = match &t {
                            Ty::Arr(at) => (
                                at.idx.ok_or_else(|| {
                                    format!("line {line}: 'range of an unconstrained array")
                                })?,
                                at.idx_ty.clone(),
                            ),
                            Ty::Int { lo, hi } => (
                                IdxRange {
                                    left: *lo,
                                    right: *hi,
                                    down: false,
                                },
                                t.clone(),
                            ),
                            Ty::Enum(e) => (
                                IdxRange {
                                    left: 0,
                                    right: e.lits.len() as i64 - 1,
                                    down: false,
                                },
                                t.clone(),
                            ),
                            _ => return err(line, format!("'range of {}", t.name())),
                        };
                        let r = if a == "reverse_range" {
                            IdxRange {
                                left: r.right,
                                right: r.left,
                                down: !r.down,
                            }
                        } else {
                            r
                        };
                        return Ok((r, it));
                    }
                }
                // A (sub)type name used as a range.
                let t = self.resolve_mark(n, line)?;
                self.type_range(&t, line)
            }
        }
    }

    pub fn type_range(&self, t: &Ty, line: Line) -> R<(IdxRange, Ty)> {
        match t {
            Ty::Int { lo, hi } => Ok((
                IdxRange {
                    left: *lo,
                    right: *hi,
                    down: false,
                },
                t.clone(),
            )),
            Ty::Enum(e) => Ok((
                IdxRange {
                    left: 0,
                    right: e.lits.len() as i64 - 1,
                    down: false,
                },
                t.clone(),
            )),
            Ty::Bool | Ty::Bit => Ok((
                IdxRange {
                    left: 0,
                    right: 1,
                    down: false,
                },
                t.clone(),
            )),
            _ => err(line, format!("{} is not a discrete type", t.name())),
        }
    }

    pub fn eval_disc_range(&mut self, d: &DiscRange, line: Line) -> R<(IdxRange, Ty)> {
        match d {
            DiscRange::Range(r) => self.eval_range(r, line),
            DiscRange::Sub(si) => {
                let t = self.resolve_subind(si)?;
                self.type_range(&t, line)
            }
        }
    }

    pub fn resolve_mark(&mut self, n: &Name, line: Line) -> R<Ty> {
        match n {
            Name::Id(x, _) => match self.lookup(x) {
                Some(Sym::Ty(t)) => Ok(t.clone()),
                Some(Sym::Unsupported(w)) => {
                    err(line, format!("`{x}` uses an unsupported construct: {w}"))
                }
                Some(_) => err(line, format!("`{x}` is not a type")),
                None => err(line, format!("unknown type `{x}`")),
            },
            Name::Sel(p, f) => {
                // lib.pkg.type
                let _ = p;
                match self.global.get(f.as_str()).cloned() {
                    Some(Sym::Ty(t)) => Ok(t),
                    _ => self.resolve_mark(&Name::Id(f.clone(), line), line),
                }
            }
            Name::Attr(p, a, _) if a == "subtype" || a == "base" => self.prefix_ty(p, line),
            Name::Attr(p, a, _) if a == "element" => {
                let t = self.prefix_ty(p, line)?;
                match t {
                    Ty::Arr(a) => Ok(a.elem.clone()),
                    _ => err(line, "'element of a non-array"),
                }
            }
            _ => err(line, "expected a type mark"),
        }
    }

    pub fn resolve_subind(&mut self, si: &SubInd) -> R<Ty> {
        let line = si.line;
        let base = self.resolve_mark(&si.mark, line)?;
        let Some(c) = &si.cons else { return Ok(base) };
        match c {
            Constraint::Range(r) => {
                let (ir, _) = self.eval_range(r, line)?;
                match base {
                    Ty::Int { .. } => Ok(Ty::Int {
                        lo: ir.lo(),
                        hi: ir.hi(),
                    }),
                    Ty::Real => Ok(Ty::Real),
                    Ty::Enum(e) => Ok(Ty::Enum(e)),
                    t => err(line, format!("range constraint on {}", t.name())),
                }
            }
            Constraint::Index(dims, elems) => {
                let Ty::Arr(a) = &base else {
                    return err(
                        line,
                        format!("index constraint on non-array type {}", base.name()),
                    );
                };
                if dims.len() != 1 {
                    return err(line, "multi-dimensional arrays are not supported");
                }
                let idx = match &dims[0] {
                    Some(d) => Some(self.eval_disc_range(d, line)?.0),
                    None => a.idx,
                };
                let mut elem = a.elem.clone();
                if let Some(ec) = elems.first() {
                    if let (Some(Some(d)), Ty::Arr(ea)) = (ec.first(), &elem) {
                        let r = self.eval_disc_range(d, line)?.0;
                        elem = Ty::Arr(Rc::new(ArrTy {
                            kind: ea.kind.clone(),
                            elem: ea.elem.clone(),
                            idx: Some(r),
                            idx_ty: ea.idx_ty.clone(),
                        }));
                    }
                }
                Ok(Ty::Arr(Rc::new(ArrTy {
                    kind: a.kind.clone(),
                    elem,
                    idx,
                    idx_ty: a.idx_ty.clone(),
                })))
            }
        }
    }

    fn type_def(&mut self, name: &str, def: &TypeDef, line: Line) -> R<Ty> {
        match def {
            TypeDef::Enum(lits) => {
                let names: Vec<String> = lits
                    .iter()
                    .map(|l| match l {
                        EnumLit::Id(s) => s.clone(),
                        EnumLit::Char(c) => format!("'{c}'"),
                    })
                    .collect();
                let ed = Rc::new(EnumDef {
                    name: name.to_string(),
                    lits: names.clone(),
                });
                for (i, l) in names.iter().enumerate() {
                    self.declare(l, Sym::Lits(vec![(Ty::Enum(ed.clone()), i as u32)]));
                }
                Ok(Ty::Enum(ed))
            }
            TypeDef::Int(r) => {
                let (ir, _) = self.eval_range(r, line)?;
                Ok(Ty::Int {
                    lo: ir.lo(),
                    hi: ir.hi(),
                })
            }
            TypeDef::Real(_) => Ok(Ty::Real),
            TypeDef::Array { idx, elem } => {
                // Two or more index ranges make an array of arrays, built
                // from the last dimension out: `x(i, j)` is `x(i)(j)` and a
                // nested aggregate fills it.
                let mut ty = self.resolve_subind(elem)?;
                for (k, ix) in idx.iter().enumerate().rev() {
                    let (ir, it) = match ix {
                        IdxDef::Unbounded(m) => {
                            let t = self.resolve_mark(m, line)?;
                            (None, t)
                        }
                        IdxDef::Cons(d) => {
                            let (r, t) = self.eval_disc_range(d, line)?;
                            (Some(r), t)
                        }
                    };
                    let kind = ArrKind::User(if k == 0 { name.to_string() } else { format!("{name}'{k}") });
                    ty = Ty::Arr(Rc::new(ArrTy { kind, elem: ty, idx: ir, idx_ty: it }));
                }
                Ok(ty)
            }
            TypeDef::Record(fields) => {
                let mut fs = Vec::new();
                for (names, si) in fields {
                    let t = self.resolve_subind(si)?;
                    for n in names {
                        fs.push((n.clone(), t.clone()));
                    }
                }
                Ok(Ty::Rec(Rc::new(RecTy {
                    name: name.to_string(),
                    fields: fs,
                })))
            }
            TypeDef::Unsupported(w) => Err(w.clone()),
        }
    }

    /// Give an unconstrained declared type the index range of a value.
    pub fn constrain_from(&self, decl: &Ty, v: &Val, line: Line) -> R<Ty> {
        match (decl, v.ty()) {
            (Ty::Arr(a), Ty::Arr(b)) if a.idx.is_none() => {
                let vr = b
                    .idx
                    .ok_or_else(|| format!("line {line}: cannot infer array bounds"))?;
                // Constant of an unconstrained type: VHDL takes the index
                // subtype's left bound and direction for literal aggregates;
                // for named values it keeps the value's range.
                Ok(Ty::Arr(Rc::new(ArrTy {
                    kind: a.kind.clone(),
                    elem: a.elem.clone(),
                    idx: Some(vr),
                    idx_ty: a.idx_ty.clone(),
                })))
            }
            _ => Ok(decl.clone()),
        }
    }

    // ------------------------------------------------------------------
    // Declarations

    pub fn elab_decls(&mut self, decls: &[Decl]) -> R<()> {
        for d in decls {
            self.elab_decl(d)?;
        }
        Ok(())
    }

    pub fn elab_decl(&mut self, d: &Decl) -> R<()> {
        match d {
            Decl::Signal {
                names,
                ty,
                init,
                line,
            } => {
                let t = self.resolve_subind(ty)?;
                let t = if let (Ty::Arr(a), Some(e)) = (&t, init) {
                    if a.idx.is_none() {
                        let v = self.eval_static(e, Some(&t), *line)?;
                        self.constrain_from(&t, &v, *line)?
                    } else {
                        t
                    }
                } else {
                    t
                };
                let w = t.width().map_err(|e| format!("line {line}: {e}"))?;
                let init_bits = match init {
                    Some(e) => match self.eval_static(e, Some(&t), *line) {
                        Ok(v) => {
                            let v = self.convert(v, &t, *line)?;
                            match &v {
                                Val::B { n, .. } => match self.dag.as_const(*n) {
                                    Some(b) => b.to_vec(),
                                    None => t.default_bits()?,
                                },
                                _ => return err(*line, "bad signal initial value"),
                            }
                        }
                        Err(er) if er.contains("not static") || er.contains("signal") || er.contains("in a static") => {
                            t.default_bits()?
                        }
                        Err(er) => return Err(er),
                    },
                    None => t.default_bits()?,
                };
                for (n, _) in names {
                    let net = self.new_net(format!("{}{n}", self.prefix), w, init_bits.clone());
                    self.declare(
                        n,
                        Sym::Sig(SigRef {
                            net,
                            off: 0,
                            ty: t.clone(),
                        }),
                    );
                }
            }
            Decl::Constant {
                names,
                ty,
                val,
                line,
            } => {
                let t = self.resolve_subind(ty)?;
                match val {
                    Some(e) => {
                        let v = self.eval_static(e, Some(&t), *line)?;
                        let t2 = self.constrain_from(&t, &v, *line)?;
                        let v = self.convert(v, &t2, *line)?;
                        for (n, _) in names {
                            self.declare(n, Sym::Val(v.clone()));
                        }
                    }
                    None => {
                        for (n, _) in names {
                            self.declare(
                                n,
                                Sym::Unsupported(format!(
                                    "deferred constant {n} without a value in the package body"
                                )),
                            );
                        }
                    }
                }
            }
            Decl::Variable {
                names,
                ty,
                init,
                shared,
                line,
            } => {
                if *shared {
                    // A shared variable is a net that `:=` writes; it is
                    // accepted only as a memory (what HLS RAM templates are).
                    self.elab_decl(&Decl::Signal { names: names.clone(), ty: ty.clone(), init: init.clone(), line: line.clone() })?;
                    for (n, _) in names {
                        if let Some(Sym::Sig(s)) = self.lookup(n).cloned() {
                            self.shared.insert(s.net);
                        }
                    }
                    return Ok(());
                }
                if self.px.is_empty() {
                    return err(*line, "variable declared outside a process or subprogram");
                }
                if matches!(&ty.mark, Name::Id(m, _) if m == "line") && self.lookup("line").is_none() {
                    for (n, _) in names {
                        self.tio_lines.push(String::new());
                        self.declare(n, Sym::Line(self.tio_lines.len() as u32 - 1));
                    }
                    return Ok(());
                }
                let t = self.resolve_subind(ty)?;
                let t = if let (Ty::Arr(a), Some(e)) = (&t, init) {
                    if a.idx.is_none() {
                        let v = self.eval(e, Some(&t), *line)?;
                        self.constrain_from(&t, &v, *line)?
                    } else {
                        t
                    }
                } else {
                    t
                };
                let w = t.width().map_err(|e| format!("line {line}: {e}"))?;
                for (n, _) in names {
                    let init_n = match init {
                        Some(e) => {
                            let v = self.eval(e, Some(&t), *line)?;
                            let v = self.convert(v, &t, *line)?;
                            match v {
                                Val::B { n, .. } => n,
                                _ => return err(*line, "bad variable initial value"),
                            }
                        }
                        None => {
                            let b = t.default_bits()?;
                            self.dag.konst(b)
                        }
                    };
                    let slot = self.new_var(n, &t, w, init_n, *line)?;
                    self.declare(n, Sym::Var(slot, t.clone()));
                }
            }
            Decl::Type { name, def, line } => match self.type_def(name, def, *line) {
                Ok(t) => self.declare(name, Sym::Ty(t)),
                Err(w) => self.declare(name, Sym::Unsupported(w)),
            },
            Decl::Subtype { name, ind, .. } => {
                let t = self.resolve_subind(ind)?;
                self.declare(name, Sym::Ty(t));
            }
            Decl::Component {
                name,
                generics,
                ports,
                ..
            } => {
                self.declare(name, Sym::Comp(Rc::new((generics.clone(), ports.clone()))));
            }
            Decl::Subprog(sp) => {
                let depth = self.scopes.len();
                self.declare(
                    &sp.name,
                    Sym::Subs(vec![Rc::new(SubDef {
                        sp: sp.clone(),
                        depth,
                    })]),
                );
            }
            Decl::Alias {
                name,
                ty,
                target,
                line,
            } => {
                let sym = self.alias_target(target, *line)?;
                let sym = match (sym, ty) {
                    (Sym::Sig(mut s), Some(si)) => {
                        let t = self.resolve_subind(si)?;
                        let t = if let (Ty::Arr(a), Ty::Arr(b)) = (&t, &s.ty) {
                            if a.idx.is_none() {
                                t.with_idx(b.idx.unwrap_or(IdxRange::canonical(0)))
                            } else {
                                t
                            }
                        } else {
                            t
                        };
                        if t.width()? != s.ty.width()? {
                            return err(
                                *line,
                                format!("alias {name}: subtype width differs from the object"),
                            );
                        }
                        s.ty = t;
                        Sym::Sig(s)
                    }
                    (s, _) => s,
                };
                self.declare(name, sym);
            }
            Decl::LabelAttr { attr, labels, value, .. } => {
                for l in labels {
                    self.label_attrs.push((format!("{}{l}", self.prefix), attr.clone(), value.clone()));
                }
            }
            Decl::Ignored { .. } => {}
            Decl::File { name, path, line } => {
                let Val::S(file) = self.eval_static(path, Some(&Ty::Str), *line)? else {
                    return err(*line, "file name is not a string");
                };
                let text = super::read_text_file(&file).map_err(|e| {
                    format!("line {line}: cannot open `{file}` for reading ({e}; looked in the working directory and next to the sources)")
                })?;
                let lines = text.lines().map(str::to_string).collect();
                self.tio_files.push((file, lines, 0));
                self.declare(name, Sym::File(self.tio_files.len() as u32 - 1));
            }
            Decl::Unsupported { name, what, .. } => {
                if let Some(n) = name {
                    self.declare(n, Sym::Unsupported(what.clone()));
                }
            }
        }
        Ok(())
    }

    fn alias_target(&mut self, target: &Name, line: Line) -> R<Sym> {
        // Static name of a signal: resolve to a SigRef.
        if let Ok(l) = self.lval(&Expr::Name(Box::new(target.clone())), line) {
            if let super::expr::LBase::Net(net) = l.base {
                if let super::expr::Off::Static(off) = l.off {
                    return Ok(Sym::Sig(SigRef { net, off, ty: l.ty }));
                }
            }
        }
        let v = self.eval(&Expr::Name(Box::new(target.clone())), None, line)?;
        Ok(Sym::Val(v))
    }

    pub fn new_var(&mut self, name: &str, t: &Ty, w: u32, init: N, line: Line) -> R<u32> {
        let kind = self.px.last().map(|p| p.kind).unwrap_or(PxKind::Static);
        let label = self.px.last().map(|p| p.label.clone()).unwrap_or_default();
        let slot = self.px.last().unwrap().st.vars.len() as u32;
        let mut vnet = None;
        let start = match kind {
            // Process variables keep their value between activations: a
            // register in a clocked process (removed if never read before
            // written), a latch (error if observed) in a combinational one.
            PxKind::Clocked if self.call_depth == 0 => {
                let init_bits =
                    self.dag.as_const(init).map(|b| b.to_vec()).ok_or_else(|| {
                        format!("line {line}: variable initial value is not static")
                    })?;
                let net = self.new_net(format!("{label}.{name}"), w, init_bits);
                vnet = Some(net);
                self.dag.read(net, w)
            }
            PxKind::Comb if self.call_depth == 0 => self.dag.vhold(slot, w),
            _ => init,
        };
        let px = self.px.last_mut().unwrap();
        px.var_nets.push(vnet);
        px.st.vars.push(start);
        px.var_tys.push(t.clone());
        px.var_names.push(name.to_string());
        Ok(slot)
    }

    // ------------------------------------------------------------------
    // Design hierarchy

    pub fn load(&mut self, units: Vec<DesignUnit>) -> R<()> {
        // Packages first (in order), then index entities/architectures.
        for du in &units {
            self.uses = Rc::new(du.uses.clone());
            match &du.unit {
                Unit::Package { name, decls } | Unit::PackageBody { name, decls } => {
                    self.global.insert(name.clone(), Sym::Pkg);
                    self.elab_decls(decls)?;
                }
                _ => {}
            }
        }
        let mut last_uses: Rc<Vec<String>> = Rc::new(Vec::new());
        for du in units {
            let uses = Rc::new(du.uses.clone());
            match du.unit {
                Unit::Entity(e) => {
                    last_uses = uses.clone();
                    self.entities.insert(e.name.clone(), (Rc::new(e), uses));
                }
                Unit::Arch(a) => {
                    // Architectures inherit their entity's context clause.
                    let mut u: Vec<String> = self
                        .entities
                        .get(&a.entity)
                        .map(|(_, u)| (**u).clone())
                        .unwrap_or_else(|| (*last_uses).clone());
                    u.extend(uses.iter().cloned());
                    self.archs
                        .entry(a.entity.clone())
                        .or_default()
                        .push((Rc::new(a), Rc::new(u)));
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub fn pick_top(&self, top: Option<&str>) -> R<String> {
        if let Some(t) = top {
            let t = t.to_ascii_lowercase();
            if !self.entities.contains_key(&t) {
                return Err(format!("top entity `{t}` not found"));
            }
            return Ok(t);
        }
        let mut used: HashSet<String> = HashSet::new();
        fn walk(c: &[Conc], used: &mut HashSet<String>) {
            for s in c {
                match s {
                    Conc::Inst { unit, .. } => {
                        match unit {
                            InstUnit::Entity { name, .. }
                            | InstUnit::Comp(name)
                            | InstUnit::Config(name) => used.insert(name.clone()),
                        };
                    }
                    Conc::ForGen { body, .. } | Conc::Block { body, .. } => walk(body, used),
                    Conc::IfGen { arms, els, .. } => {
                        for (_, _, b) in arms {
                            walk(b, used);
                        }
                        if let Some((_, b)) = els {
                            walk(b, used);
                        }
                    }
                    Conc::CaseGen { arms, .. } => {
                        for (_, _, b) in arms {
                            walk(b, used);
                        }
                    }
                    _ => {}
                }
            }
        }
        for v in self.archs.values() {
            for (a, _) in v {
                walk(&a.body, &mut used);
            }
        }
        let mut roots: Vec<(u32, String)> = self
            .entities
            .iter()
            .filter(|(n, _)| !used.contains(*n) && self.archs.contains_key(*n))
            .map(|(n, (e, _))| (e.line, n.clone()))
            .collect();
        roots.sort();
        match roots.last() {
            Some((_, n)) => Ok(n.clone()),
            None => Err("no top-level entity with an architecture".into()),
        }
    }

    pub fn elab_top(&mut self, top: &str) -> R<()> {
        let (ent, euses) = self
            .entities
            .get(top)
            .cloned()
            .ok_or_else(|| format!("entity `{top}` not found"))?;
        let (arch, auses) = self
            .archs
            .get(top)
            .and_then(|v| v.last().cloned())
            .ok_or_else(|| format!("entity `{top}` has no architecture"))?;
        let _ = euses;
        self.top_name = ent.orig.clone();
        self.uses = auses;
        self.scopes.push(HashMap::new());
        for g in &ent.generics {
            let t = self.resolve_subind(&g.ty)?;
            for (n, _) in &g.names {
                // A value from a Verilog instance (G189) replaces the default.
                let given = self.top_generics.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.to_expr(&t, g.line));
                let Some(d) = given.as_ref().or(g.default.as_ref()) else {
                    return err(
                        g.line,
                        format!("top-level generic `{n}` has no default value"),
                    );
                };
                let v = self.eval_static(d, Some(&t), g.line)?;
                let t2 = self.constrain_from(&t, &v, g.line)?;
                let v = self.convert(v, &t2, g.line)?;
                self.declare(n, Sym::Val(v));
            }
        }
        for p in &ent.ports {
            let t = self.resolve_subind(&p.ty)?;
            if matches!(&t, Ty::Arr(a) if a.idx.is_none()) {
                return err(p.line, "top-level port with an unconstrained type");
            }
            let w = t.width().map_err(|e| format!("line {}: {e}", p.line))?;
            for (n, orig) in &p.names {
                let init = match (&p.default, p.mode) {
                    (Some(d), Mode::Out | Mode::Buffer) => {
                        let v = self.eval_static(d, Some(&t), p.line)?;
                        let v = self.convert(v, &t, p.line)?;
                        match v {
                            Val::B { n, .. } => self
                                .dag
                                .as_const(n)
                                .map(|b| b.to_vec())
                                .unwrap_or(t.default_bits()?),
                            _ => t.default_bits()?,
                        }
                    }
                    _ => t.default_bits()?,
                };
                let net = self.new_net(orig.clone(), w, init);
                if p.mode == Mode::InOut {
                    let d = self.new_net(format!("{orig}__drv"), w, vec![false; w as usize]);
                    let oe = self.new_net(format!("{orig}__oe"), 1, vec![false]);
                    self.inout.insert(net, (d, oe));
                }
                let range = match &t {
                    Ty::Arr(a) if a.elem.is_bit() => a.idx.map(|r| (r.left, r.right)),
                    Ty::Logic | Ty::Bit | Ty::Bool => None,
                    _ => Some(((w as i64) - 1, 0)),
                };
                self.top_ports.push(TopPort {
                    name: orig.clone(),
                    dir: p.mode,
                    net,
                    range,
                });
                self.declare(
                    n,
                    Sym::Sig(SigRef {
                        net,
                        off: 0,
                        ty: t.clone(),
                    }),
                );
            }
        }
        self.prefix = String::new();
        self.elab_decls(&ent.decls)?;
        self.elab_decls(&arch.decls)?;
        self.elab_concs(&arch.body)?;
        self.scopes.pop();
        Ok(())
    }

    pub fn elab_concs(&mut self, body: &[Conc]) -> R<()> {
        for c in body {
            self.elab_conc(c)?;
        }
        Ok(())
    }

    fn elab_conc(&mut self, c: &Conc) -> R<()> {
        match c {
            Conc::Process {
                label,
                sens,
                decls,
                body,
                line,
            } => {
                let lbl = label.clone().unwrap_or_else(|| format!("proc_l{line}"));
                self.elab_process(&lbl, sens, decls, body, *line)
            }
            Conc::CondAsg { target, arms, line } => {
                let body = vec![Seq::SigAsg {
                    target: target.clone(),
                    rhs: arms.clone(),
                    line: *line,
                }];
                self.elab_process(&format!("asg_l{line}"), &Sens::All, &[], &body, *line)
            }
            Conc::SelAsg {
                sel,
                target,
                arms,
                line,
            } => {
                let body = vec![Seq::SelAsg {
                    sel: sel.clone(),
                    target: target.clone(),
                    var: false,
                    arms: arms.clone(),
                    line: *line,
                }];
                self.elab_process(&format!("sel_l{line}"), &Sens::All, &[], &body, *line)
            }
            Conc::Inst {
                label,
                unit,
                gmap,
                pmap,
                line,
            } => self.elab_inst(label, unit, gmap, pmap, *line),
            Conc::ForGen {
                label,
                var,
                range,
                decls,
                body,
                line,
            } => {
                let (r, it) = self.eval_disc_range(range, *line)?;
                for i in r.iter() {
                    let saved = self.prefix.clone();
                    self.prefix = format!("{saved}{label}({i}).");
                    self.scopes.push(HashMap::new());
                    let v = match &it {
                        Ty::Enum(_) => {
                            let w = it.width()?;
                            let n = self.dag.kval(i as u128, w);
                            Val::B { ty: it.clone(), n }
                        }
                        _ => self.int_val(i),
                    };
                    self.declare(var, Sym::Val(v));
                    let r = self.elab_decls(decls).and_then(|_| self.elab_concs(body));
                    self.scopes.pop();
                    self.prefix = saved;
                    r?;
                }
                Ok(())
            }
            Conc::IfGen {
                label,
                arms,
                els,
                line,
            } => {
                for (cond, decls, body) in arms {
                    let v = self.eval_static(cond, Some(&Ty::Bool), *line)?;
                    let b = self.val_to_int(&v).ok_or_else(|| {
                        format!("line {line}: if-generate condition is not static")
                    })?;
                    if b != 0 {
                        return self.gen_scope(label, decls, body);
                    }
                }
                if let Some((decls, body)) = els {
                    return self.gen_scope(label, decls, body);
                }
                Ok(())
            }
            Conc::CaseGen {
                label,
                sel,
                arms,
                line,
            } => {
                let sv = self.eval_static(sel, None, *line)?;
                let st = sv.ty();
                for (choices, decls, body) in arms {
                    let mut hit = false;
                    for ch in choices {
                        match ch {
                            Choice::Others => hit = true,
                            Choice::Expr(e) => {
                                let cv = self.eval_static(e, Some(&st), *line)?;
                                let eq =
                                    self.compare(super::ast::BinOp::Eq, sv.clone(), cv, *line)?;
                                if self.val_to_int(&eq) == Some(1) {
                                    hit = true;
                                }
                            }
                            Choice::Range(r) => {
                                let (ir, _) = self.eval_range(r, *line)?;
                                if let Some(x) = self.val_to_int(&sv) {
                                    if ir.contains(x) {
                                        hit = true;
                                    }
                                }
                            }
                        }
                    }
                    if hit {
                        return self.gen_scope(label, decls, body);
                    }
                }
                Ok(())
            }
            Conc::Block {
                label, decls, body, ..
            } => self.gen_scope(label, decls, body),
            Conc::Call { line, .. } => err(*line, "concurrent procedure calls are not supported"),
            Conc::Ignored => Ok(()),
        }
    }

    fn gen_scope(&mut self, label: &str, decls: &[Decl], body: &[Conc]) -> R<()> {
        let saved = self.prefix.clone();
        self.prefix = format!("{saved}{label}.");
        self.scopes.push(HashMap::new());
        let r = self.elab_decls(decls).and_then(|_| self.elab_concs(body));
        self.scopes.pop();
        self.prefix = saved;
        r
    }

    fn elab_inst(
        &mut self,
        label: &str,
        unit: &InstUnit,
        gmap: &[Assoc],
        pmap: &[Assoc],
        line: Line,
    ) -> R<()> {
        let (ename, aname, comp) = match unit {
            InstUnit::Entity { name, arch } => (name.clone(), arch.clone(), None),
            InstUnit::Comp(name) => {
                let comp = match self.lookup(name) {
                    Some(Sym::Comp(c)) => Some(c.clone()),
                    _ => None,
                };
                (name.clone(), None, comp)
            }
            InstUnit::Config(name) => {
                return err(
                    line,
                    format!("configuration instance `{name}` is not supported"),
                );
            }
        };
        let Some((ent, _)) = self.entities.get(&ename).cloned() else {
            // No entity: a Verilog module, a device primitive or a declared
            // component becomes a module instance in the SystemVerilog, which
            // resolves it (or names it as not defined).
            let up = ename.to_ascii_uppercase();
            let comp_names = |l: &[IfDecl]| -> Vec<String> { l.iter().flat_map(|g| g.names.iter().map(|n| n.0.clone())).collect() };
            let gorder = comp.as_ref().map(|c| comp_names(&c.0)).unwrap_or_default();
            if let Some(m) = verilog_module(&ename) {
                // Positional association follows the component declaration.
                let mut ports = Vec::new();
                for f in comp.as_ref().map(|c| comp_names(&c.1)).unwrap_or_default() {
                    match m.ports.iter().find(|p| p.0.eq_ignore_ascii_case(&f)) {
                        Some(p) => ports.push(p.clone()),
                        None => return err(line, format!("component `{ename}` has port `{f}`, which Verilog module `{}` does not", m.name)),
                    }
                }
                let rest: Vec<(String, Mode)> = m.ports.iter().filter(|p| !ports.contains(p)).cloned().collect();
                ports.extend(rest);
                // A generic the instance leaves out takes the component's
                // default, not the module's (Vivado 2017.3, probe job 27479).
                let mut gmap = gmap.to_vec();
                if let Some(c) = &comp {
                    let given: Vec<String> = gmap.iter().enumerate().filter_map(|(k, a)| match &a.formal {
                        Some(Name::Id(g, _)) => Some(g.to_ascii_lowercase()),
                        _ => gorder.get(k).cloned(),
                    }).collect();
                    for g in &c.0 {
                        for (n, _) in &g.names {
                            // shortcut: a default the parent scope cannot evaluate (one naming another generic) is left to the module
                            let has = m.params.iter().any(|p| p.eq_ignore_ascii_case(n));
                            if let (Some(d), false, true) = (&g.default, given.contains(n), has) {
                                if self.sv_generic_val(d, line).is_ok() {
                                    gmap.push(Assoc { formal: Some(Name::Id(n.clone(), line)), actual: d.clone() });
                                }
                            }
                        }
                    }
                }
                let gorder = if comp.is_some() { gorder } else { m.params.clone() };
                let pins = Pins { ports, listed: true, params: Some(m.params.clone()), gorder };
                return self.prim_inst(label, &m.name, &pins, &gmap, pmap, comp.as_deref(), line);
            }
            if let Some(outs) = prim_outputs(&up) {
                let pads: &[&str] = match up.as_str() {
                    "IOBUF" => &["IO"],
                    "IOBUFDS" => &["IO", "IOB"],
                    _ => &[],
                };
                let ports = outs.iter().map(|o| (o.to_string(), Mode::Out)).chain(pads.iter().map(|o| (o.to_string(), Mode::InOut))).collect();
                let pins = Pins { ports, listed: false, params: None, gorder };
                return self.prim_inst(label, &up, &pins, gmap, pmap, comp.as_deref(), line);
            }
            if let Some(c) = &comp {
                let ports = c.1.iter().flat_map(|g| g.names.iter().map(move |n| (n.0.to_ascii_uppercase(), g.mode))).collect();
                let pins = Pins { ports, listed: true, params: None, gorder };
                return self.prim_inst(label, &up, &pins, gmap, pmap, Some(c.as_ref()), line);
            }
            if is_vendor_primitive(&ename) {
                return err(
                    line,
                    format!(
                        "instance `{label}` of vendor primitive `{ename}`: declare its component (or use one Helion knows the ports of)"
                    ),
                );
            }
            return err(
                line,
                format!("instance `{label}`: no entity `{ename}` in the design sources"),
            );
        };
        let arch = match &aname {
            Some(a) => self
                .archs
                .get(&ename)
                .and_then(|v| v.iter().rev().find(|(x, _)| &x.name == a).cloned())
                .ok_or_else(|| {
                    format!("line {line}: entity `{ename}` has no architecture `{a}`")
                })?,
            None => self
                .archs
                .get(&ename)
                .and_then(|v| v.last().cloned())
                .ok_or_else(|| format!("line {line}: entity `{ename}` has no architecture"))?,
        };
        if self.inst_depth > 64 {
            return err(
                line,
                "instance hierarchy deeper than 64 (recursive instantiation?)",
            );
        }
        // Formal lists: positional association follows the component
        // declaration when instantiating a component.
        let gformals: Vec<String> = match &comp {
            Some(c) => {
                c.0.iter()
                    .flat_map(|g| g.names.iter().map(|n| n.0.clone()))
                    .collect()
            }
            None => ent
                .generics
                .iter()
                .flat_map(|g| g.names.iter().map(|n| n.0.clone()))
                .collect(),
        };
        let pformals: Vec<String> = match &comp {
            Some(c) => {
                c.1.iter()
                    .flat_map(|g| g.names.iter().map(|n| n.0.clone()))
                    .collect()
            }
            None => ent
                .ports
                .iter()
                .flat_map(|g| g.names.iter().map(|n| n.0.clone()))
                .collect(),
        };
        // Generic actuals (static, evaluated in the parent scope).
        let mut gvals: HashMap<String, (Expr, bool)> = HashMap::new();
        for (k, a) in gmap.iter().enumerate() {
            let f = match &a.formal {
                Some(Name::Id(f, _)) => f.clone(),
                Some(_) => return err(line, "unsupported generic formal"),
                None => gformals
                    .get(k)
                    .cloned()
                    .ok_or_else(|| format!("line {line}: too many generic actuals"))?,
            };
            gvals.insert(f, (a.actual.clone(), true));
        }
        // Component default generics apply when the instance omits them.
        if let Some(c) = &comp {
            for g in &c.0 {
                for (n, _) in &g.names {
                    if !gvals.contains_key(n) {
                        if let Some(d) = &g.default {
                            gvals.insert(n.clone(), (d.clone(), true));
                        }
                    }
                }
            }
        }
        let mut gstatic: HashMap<String, Val> = HashMap::new();
        let mut glits: HashMap<String, Expr> = HashMap::new();
        for g in &ent.generics {
            for (n, _) in &g.names {
                if let Some((e, _)) = gvals.get(n) {
                    if matches!(e, Expr::Open) {
                        continue;
                    }
                    // A literal string or character takes the generic's type,
                    // known in the child scope (`"0"` for a `string`).
                    if matches!(e, Expr::Str(_) | Expr::Char(_)) {
                        glits.insert(n.clone(), e.clone());
                        continue;
                    }
                    // Type of the generic is resolved in the child scope;
                    // evaluate the actual without a target type first.
                    let v = self.eval_static(e, None, line)?;
                    gstatic.insert(n.clone(), v);
                }
            }
        }
        // Port actuals: value (inputs) or lvalue (outputs), from the parent scope.
        let mut pacts: HashMap<String, Vec<(Option<Name>, Expr)>> = HashMap::new();
        for (k, a) in pmap.iter().enumerate() {
            match &a.formal {
                Some(f) => {
                    let base = formal_base(f)
                        .ok_or_else(|| format!("line {line}: unsupported port formal"))?;
                    let sub = if matches!(f, Name::Id(..)) {
                        None
                    } else {
                        Some(f.clone())
                    };
                    pacts.entry(base).or_default().push((sub, a.actual.clone()));
                }
                None => {
                    let f = pformals
                        .get(k)
                        .cloned()
                        .ok_or_else(|| format!("line {line}: too many port actuals"))?;
                    pacts.entry(f).or_default().push((None, a.actual.clone()));
                }
            }
        }
        let child_prefix = format!("{}{label}.", self.prefix);
        // Pre-evaluate input actuals and output lvalues in the parent scope.
        enum Act {
            In(Option<Name>, Val),
            /// `(others => '0')`: its width is the port's, known in the entity.
            Fill(Expr),
            Out(Option<Name>, super::expr::LVal),
            /// The pad net of a top-level inout port, passed down whole.
            InOut(u32),
            Open,
        }
        let mut acts: HashMap<String, Vec<Act>> = HashMap::new();
        for p in &ent.ports {
            for (n, orig) in &p.names {
                let Some(list) = pacts.get(n) else { continue };
                let mut v = Vec::new();
                for (sub, e) in list {
                    if matches!(e, Expr::Open) {
                        v.push(Act::Open);
                        continue;
                    }
                    match p.mode {
                        Mode::In => {
                            if let Expr::Agg(el) = e {
                                if matches!(&el[..], [x] if matches!(x.choices[..], [Choice::Others]) && matches!(x.val, Expr::Char(_))) {
                                    v.push(Act::Fill(e.clone()));
                                    continue;
                                }
                            }
                            let val = self
                                .eval_static(e, None, line)
                                .map_err(|er| format!("{er} (port `{orig}` of `{label}`)"))?;
                            v.push(Act::In(sub.clone(), val));
                        }
                        Mode::Out | Mode::Buffer => {
                            let lv = self.lval(e, line).map_err(|er| format!("{er} (output port `{orig}` of `{label}` must connect to a signal)"))?;
                            if !matches!(lv.base, super::expr::LBase::Net(_)) {
                                return err(
                                    line,
                                    format!(
                                        "output port `{orig}` of `{label}` must connect to a signal"
                                    ),
                                );
                            }
                            v.push(Act::Out(sub.clone(), lv));
                        }
                        Mode::InOut => {
                            // shortcut: an inout formal binds only to a whole top-level inout
                            // port (or a parent's inout formal); internal tri-state buses need
                            // resolution, which the flat netlist has no way to express.
                            let lv = self.lval(e, line)?;
                            let pad = match (&lv.base, &lv.off, sub) {
                                (super::expr::LBase::Net(n), super::expr::Off::Static(0), None)
                                    if self.inout.contains_key(n)
                                        && lv.ty.width()? == self.nets[*n as usize].w =>
                                {
                                    *n
                                }
                                _ => {
                                    return err(
                                        line,
                                        format!(
                                            "inout port `{orig}` of `{label}` must connect to a whole top-level inout port"
                                        ),
                                    );
                                }
                            };
                            v.push(Act::InOut(pad));
                        }
                        _ => {
                            return err(
                                line,
                                format!(
                                    "port `{orig}` of `{label}`: linkage ports are not supported"
                                ),
                            );
                        }
                    }
                }
                acts.insert(n.clone(), v);
            }
        }
        // Enter the child.
        let saved_scopes = std::mem::take(&mut self.scopes);
        let saved_prefix = std::mem::replace(&mut self.prefix, child_prefix.clone());
        let saved_uses = std::mem::replace(&mut self.uses, arch.1.clone());
        let saved_px = std::mem::take(&mut self.px);
        self.inst_depth += 1;
        let r = (|| -> R<()> {
            self.scopes.push(HashMap::new());
            for g in &ent.generics {
                let t = self.resolve_subind(&g.ty)?;
                for (n, _) in &g.names {
                    let v = match gstatic.get(n) {
                        Some(v) => v.clone(),
                        None => match glits.get(n).or(g.default.as_ref()) {
                            Some(d) => self.eval_static(d, Some(&t), g.line)?,
                            None => {
                                return err(
                                    line,
                                    format!("instance `{label}`: generic `{n}` has no value"),
                                );
                            }
                        },
                    };
                    let t2 = self.constrain_from(&t, &v, g.line)?;
                    let v = self.convert(v, &t2, g.line)?;
                    self.declare(n, Sym::Val(v));
                }
            }
            for p in &ent.ports {
                let t0 = self.resolve_subind(&p.ty)?;
                for (n, orig) in &p.names {
                    let list = acts.remove(n).unwrap_or_default();
                    // Unconstrained port: take the range from a whole actual.
                    let t = match (&t0, list.first()) {
                        (Ty::Arr(a), Some(Act::In(None, v))) if a.idx.is_none() => {
                            self.constrain_from(&t0, v, line)?
                        }
                        (Ty::Arr(a), Some(Act::Out(None, lv))) if a.idx.is_none() => self
                            .constrain_from(
                                &t0,
                                &Val::B {
                                    ty: lv.ty.clone(),
                                    n: 0,
                                },
                                line,
                            )?,
                        _ => t0.clone(),
                    };
                    if matches!(&t, Ty::Arr(a) if a.idx.is_none()) {
                        return err(
                            line,
                            format!(
                                "port `{orig}` of `{label}`: cannot infer the bounds of an unconstrained port"
                            ),
                        );
                    }
                    let w = t.width().map_err(|e| format!("line {}: {e}", p.line))?;
                    if p.mode == Mode::InOut {
                        // The formal is the top-level pad itself (see Act::InOut).
                        let Some(Act::InOut(pad)) = list.first() else {
                            return err(line, format!("inout port `{orig}` of `{label}` is not connected"));
                        };
                        if self.nets[*pad as usize].w != w {
                            return err(line, format!("port `{orig}` of `{label}`: width {w} connected to a {}-bit port", self.nets[*pad as usize].w));
                        }
                        let sref = SigRef { net: *pad, off: 0, ty: t.clone() };
                        self.declare(n, Sym::Sig(sref));
                        continue;
                    }
                    let init = t.default_bits()?;
                    let net = self.new_net(format!("{child_prefix}{n}"), w, init);
                    let sref = SigRef {
                        net,
                        off: 0,
                        ty: t.clone(),
                    };
                    match p.mode {
                        Mode::In => {
                            if list.is_empty() || list.iter().all(|a| matches!(a, Act::Open)) {
                                // Unconnected input: default expression or zero.
                                let v = match &p.default {
                                    Some(d) => {
                                        let v = self.eval_static(d, Some(&t), p.line)?;
                                        self.convert(v, &t, p.line)?
                                    }
                                    None => {
                                        let z = self.dag.konst(t.default_bits()?);
                                        Val::B {
                                            ty: t.clone(),
                                            n: z,
                                        }
                                    }
                                };
                                if let Val::B { n: vn, .. } = v {
                                    self.add_driver(net, 0, w, DrvSrc::Comb(vn), line);
                                }
                            } else {
                                for a in list {
                                    if let Act::Fill(e) = a {
                                        let v = self.eval_static(&e, Some(&t), line)?;
                                        if let Val::B { n: vn, .. } = self.convert(v, &t, line)? {
                                            self.add_driver(net, 0, w, DrvSrc::Comb(vn), line);
                                        }
                                        continue;
                                    }
                                    let Act::In(sub, v) = a else { continue };
                                    match sub {
                                        None => {
                                            let v = self.convert(v, &t, line).map_err(|e| {
                                                format!("{e} (port `{orig}` of `{label}`)")
                                            })?;
                                            if let Val::B { n: vn, .. } = v {
                                                self.add_driver(net, 0, w, DrvSrc::Comb(vn), line);
                                            }
                                        }
                                        Some(f) => {
                                            // Partial association: formal is a slice/element of the port.
                                            self.scopes.push(HashMap::from([(
                                                n.clone(),
                                                Sym::Sig(sref.clone()),
                                            )]));
                                            let lv =
                                                self.lval(&Expr::Name(Box::new(f.clone())), line);
                                            self.scopes.pop();
                                            let lv = lv?;
                                            let super::expr::Off::Static(off) = lv.off else {
                                                return err(line, "dynamic formal");
                                            };
                                            let v = self.convert(v, &lv.ty, line)?;
                                            if let Val::B { n: vn, .. } = v {
                                                let lw = lv.ty.width()?;
                                                self.add_driver(
                                                    net,
                                                    off,
                                                    lw,
                                                    DrvSrc::Comb(vn),
                                                    line,
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        _ => {
                            for a in list {
                                let Act::Out(sub, lv) = a else { continue };
                                let super::expr::LBase::Net(pnet) = lv.base else {
                                    unreachable!()
                                };
                                let super::expr::Off::Static(poff) = lv.off else {
                                    return err(
                                        line,
                                        format!(
                                            "output port `{orig}` of `{label}` connects to a dynamically indexed signal"
                                        ),
                                    );
                                };
                                let (coff, cty) = match &sub {
                                    None => (0, t.clone()),
                                    Some(f) => {
                                        self.scopes.push(HashMap::from([(
                                            n.clone(),
                                            Sym::Sig(sref.clone()),
                                        )]));
                                        let l2 = self.lval(&Expr::Name(Box::new(f.clone())), line);
                                        self.scopes.pop();
                                        let l2 = l2?;
                                        let super::expr::Off::Static(o) = l2.off else {
                                            return err(line, "dynamic formal");
                                        };
                                        (o, l2.ty)
                                    }
                                };
                                let cw = cty.width()?;
                                let pw = lv.ty.width()?;
                                if cw != pw {
                                    return err(
                                        line,
                                        format!(
                                            "port `{orig}` of `{label}`: width {cw} connected to a {pw}-bit signal"
                                        ),
                                    );
                                }
                                let rd = self.dag.read(net, w);
                                let s = self.dag.slice(rd, coff, cw);
                                self.add_driver(pnet, poff, pw, DrvSrc::Comb(s), line);
                            }
                        }
                    }
                    self.declare(n, Sym::Sig(sref));
                }
            }
            self.elab_decls(&ent.decls)?;
            self.elab_decls(&arch.0.decls)?;
            self.elab_concs(&arch.0.body)?;
            Ok(())
        })();
        self.inst_depth -= 1;
        self.scopes = saved_scopes;
        self.prefix = saved_prefix;
        self.uses = saved_uses;
        self.px = saved_px;
        r
    }
}

fn formal_base(f: &Name) -> Option<String> {
    match f {
        Name::Id(s, _) => Some(s.clone()),
        Name::Call(p, _) | Name::Slice(p, _) | Name::Sel(p, _) => formal_base(p),
        _ => None,
    }
}

pub fn decode_int(bits: &[bool], signed: bool) -> i64 {
    let mut v: i128 = 0;
    for (i, &b) in bits.iter().enumerate().take(64) {
        if b {
            v |= 1 << i;
        }
    }
    if signed && !bits.is_empty() && bits[bits.len() - 1] && bits.len() < 128 {
        v -= 1i128 << bits.len();
    }
    v as i64
}

/// A generic's value as an SV literal.
fn sv_generic(e: &Expr, line: Line) -> R<String> {
    Ok(match e {
        Expr::Str(s) => format!("\"{s}\""),
        Expr::Int(i) => i.to_string(),
        Expr::Real(r) => format!("{r:?}"),
        Expr::Char(c @ ('0' | '1')) => format!("1'b{c}"),
        Expr::BitStr(b) if b.chars().all(|c| c == '0' || c == '1') => format!("{}'b{b}", b.len()),
        Expr::Name(n) if matches!(&**n, Name::Id(x, _) if x == "true" || x == "false") => {
            let Name::Id(x, _) = &**n else { unreachable!() };
            format!("\"{}\"", x.to_ascii_uppercase())
        }
        Expr::Un(UnOp::Neg, x) => format!("-{}", sv_generic(x, line)?),
        _ => return err(line, "primitive generic: only literal values are supported"),
    })
}

impl Elab {
    /// A generic's value as an SV literal: a literal as written, anything
    /// else evaluated (a parent's generic, `W - 1`).
    fn sv_generic_val(&mut self, e: &Expr, line: Line) -> R<String> {
        if let Ok(s) = sv_generic(e, line) {
            return Ok(s);
        }
        let v = self.eval_static(e, None, line)?;
        Ok(match &v {
            Val::S(s) => format!("\"{s}\""),
            Val::R(r) => format!("{r:?}"),
            Val::B { ty: Ty::Int { .. } | Ty::Bool, .. } => self.val_to_int(&v).ok_or_else(|| format!("line {line}: generic value is not static"))?.to_string(),
            Val::B { n, .. } => super::emit::lit(self.dag.as_const(*n).ok_or_else(|| format!("line {line}: generic value is not static"))?),
            Val::T => return err(line, "a time generic is not supported on a module instance"),
        })
    }

    fn prim_inst(
        &mut self,
        label: &str,
        module: &str,
        pins: &Pins,
        gmap: &[Assoc],
        pmap: &[Assoc],
        comp: Option<&(Vec<IfDecl>, Vec<IfDecl>)>,
        line: Line,
    ) -> R<()> {
        // `gen(1).u` is `gen_1__u`: a generate index is no SystemVerilog name.
        let mut p = PrimInst { label: format!("{}{label}", self.prefix).replace(|c: char| !(c.is_ascii_alphanumeric() || c == '_'), "_"), module: module.to_string(), generics: Vec::new(), ins: Vec::new(), outs: Vec::new(), pads: Vec::new() };
        for (k, a) in gmap.iter().enumerate() {
            let g = match (&a.formal, pins.gorder.get(k)) {
                (Some(Name::Id(g, _)), _) | (None, Some(g)) => g.clone(),
                _ => return err(line, format!("instance `{label}` of `{module}`: generics must be associated by name")),
            };
            if matches!(a.actual, Expr::Open) {
                continue;
            }
            let Some(g2) = pins.param(&g) else {
                return err(line, format!("instance `{label}`: module `{module}` has no parameter `{g}`"));
            };
            let v = self.sv_generic_val(&a.actual, line)?;
            p.generics.push((g2, v));
        }
        // `attribute INIT of u : label is "FFFF";` is the cell's INIT, a hex
        // string (proc_sys_reset's power-on SRL16).
        let full = format!("{}{label}", self.prefix);
        for (l, attr, v) in self.label_attrs.clone() {
            let Some(g) = pins.param(&attr).filter(|_| l.eq_ignore_ascii_case(&full) && attr.starts_with("init")) else { continue };
            if p.generics.iter().any(|(k, _)| k.eq_ignore_ascii_case(&g)) {
                continue;
            }
            let val = match &v {
                Expr::Str(s) if !s.is_empty() && s.chars().all(|c| c.is_ascii_hexdigit()) => format!("{}'h{s}", s.len() * 4),
                _ => self.sv_generic_val(&v, line)?,
            };
            p.generics.push((g, val));
        }
        // `p(31 downto 0) => x`: VHDL associates every element of a formal,
        // so a port named in one piece is the whole port (block-design
        // wrappers); one named in several pieces is refused by name.
        let split_formal = |n: &Option<Name>| -> Option<(String, Option<Name>)> {
            match n {
                Some(Name::Id(f, _)) => Some((f.clone(), None)),
                Some(sub @ (Name::Slice(b, _) | Name::Call(b, _))) => {
                    b.simple().map(|s| (s.to_string(), Some(sub.clone())))
                }
                _ => None,
            }
        };
        let mut grouped: Vec<(String, Mode, Vec<(Option<Name>, Expr)>)> = Vec::new();
        for (k, a) in pmap.iter().enumerate() {
            let (f, sub) = match (&a.formal, pins.listed) {
                (Some(_), _) => match split_formal(&a.formal) {
                    Some(x) => x,
                    None => {
                        return err(
                            line,
                            format!("instance `{label}` of `{module}`: unsupported port formal"),
                        );
                    }
                },
                (None, true) if k < pins.ports.len() => (pins.ports[k].0.clone(), None),
                _ => {
                    return err(
                        line,
                        format!("instance `{label}` of `{module}`: ports must be associated by name"),
                    );
                }
            };
            let Some((port, mode)) = pins.port(&f) else {
                return err(line, format!("instance `{label}`: module `{module}` has no port `{f}`"));
            };
            if let Some(entry) = grouped.iter_mut().find(|e| e.0 == port) {
                entry.2.push((sub, a.actual.clone()));
            } else {
                grouped.push((port, mode, vec![(sub, a.actual.clone())]));
            }
        }
        // Resolve declared component port types (evaluating any component generics
        // into a temporary scope) so sliced/indexed formal associations handle
        // descending, ascending, and non-zero-based ranges accurately.
        let mut comp_port_tys: HashMap<String, Ty> = HashMap::new();
        let fallback_comp = if comp.is_none() {
            match self.lookup(&module.to_ascii_lowercase()) {
                Some(Sym::Comp(c)) => Some(c.clone()),
                _ => self
                    .entities
                    .get(&module.to_ascii_lowercase())
                    .map(|(e, _)| std::rc::Rc::new((e.generics.clone(), e.ports.clone()))),
            }
        } else {
            None
        };
        if let Some((c_gens, c_ports)) = comp.or(fallback_comp.as_deref()) {
            let mut gen_vals: HashMap<String, Val> = HashMap::new();
            for (k, a) in gmap.iter().enumerate() {
                let g = match (&a.formal, pins.gorder.get(k)) {
                    (Some(Name::Id(g, _)), _) | (None, Some(g)) => g.clone(),
                    _ => continue,
                };
                if !matches!(a.actual, Expr::Open) {
                    if let Ok(v) = self.eval_static(&a.actual, None, line) {
                        gen_vals.insert(g, v);
                    }
                }
            }
            self.scopes.push(HashMap::new());
            for decl in c_gens {
                if let Ok(gt) = self.resolve_subind(&decl.ty) {
                    for (gn, _) in &decl.names {
                        if let Some(v) = gen_vals.get(gn).cloned().or_else(|| {
                            decl.default
                                .as_ref()
                                .and_then(|d| self.eval_static(d, Some(&gt), decl.line).ok())
                        }) {
                            let v = self.constrain_from(&gt, &v, decl.line).and_then(|t2| self.convert(v.clone(), &t2, decl.line)).unwrap_or(v);
                            self.declare(gn, Sym::Val(v));
                        }
                    }
                }
            }
            for decl in c_ports {
                if let Ok(pt) = self.resolve_subind(&decl.ty) {
                    for (pn, _) in &decl.names {
                        comp_port_tys.insert(pn.to_ascii_uppercase(), pt.clone());
                    }
                }
            }
            self.scopes.pop();
        }
        for (port, mode, assocs) in grouped {
            if assocs.len() == 1 && assocs[0].0.is_none() {
                let actual = &assocs[0].1;
                if matches!(actual, Expr::Open) {
                    continue;
                }
                let name = format!("{}{label}.{port}", self.prefix);
                if mode == Mode::InOut {
                    // The pad of a top-level inout port, whole or in part.
                    let lv = self.lval(actual, line)?;
                    let (super::expr::LBase::Net(pnet), super::expr::Off::Static(poff)) = (&lv.base, &lv.off) else {
                        return err(line, format!("inout `{port}` of `{label}` must connect to a top-level inout port"));
                    };
                    if !self.inout.contains_key(pnet) {
                        return err(line, format!("inout `{port}` of `{label}` must connect to a top-level inout port"));
                    }
                    let w = lv.ty.width()?;
                    p.pads.push((port, *pnet, *poff, w));
                } else if matches!(mode, Mode::Out | Mode::Buffer) {
                    let lv = self.lval(actual, line)?;
                    let (super::expr::LBase::Net(pnet), super::expr::Off::Static(poff)) = (&lv.base, &lv.off) else {
                        return err(line, format!("output `{port}` of `{label}` must connect to a statically named signal"));
                    };
                    let w = lv.ty.width()?;
                    let net = self.new_net(name, w, vec![false; w as usize]);
                    let rd = self.dag.read(net, w);
                    self.add_driver(*pnet, *poff, w, DrvSrc::Comb(rd), line);
                    p.outs.push((port, net));
                } else {
                    let want = matches!(actual, Expr::Char(_)).then_some(Ty::Logic);
                    let v = self.eval_static(actual, want.as_ref(), line).map_err(|e| format!("{e} (port `{port}` of `{label}`)"))?;
                    let Val::B { n, .. } = v else {
                        return err(line, format!("input `{port}` of `{label}` is not a bit value"));
                    };
                    let w = self.dag.w(n);
                    let net = self.new_net(name, w, vec![false; w as usize]);
                    self.add_driver(net, 0, w, DrvSrc::Comb(n), line);
                    p.ins.push((port, net));
                }
                continue;
            }
            // Sliced/indexed/multi-piece formal port association.
            let pty = comp_port_tys.get(&port.to_ascii_uppercase()).cloned();
            let mut pieces: Vec<(u32, u32, Expr)> = Vec::new();
            for (sub, actual) in assocs {
                let Some(sub) = sub else {
                    return err(
                        line,
                        format!("instance `{label}` of `{module}`: cannot mix whole and partial association on port `{port}`"),
                    );
                };
                let (off, pw) = match &sub {
                    Name::Slice(_, r) => {
                        let (sr, _) = self.eval_range(r, line)?;
                        let pw = sr.len();
                        let off = match &pty {
                            Some(Ty::Arr(ar)) if ar.idx.is_some() => {
                                let par = ar.idx.unwrap();
                                let ew = ar.elem.width()?;
                                let pl = par.pos(sr.left).ok_or_else(|| {
                                    format!("line {line}: slice bound {} outside port `{port}`", sr.left)
                                })?;
                                let pr = par.pos(sr.right).ok_or_else(|| {
                                    format!("line {line}: slice bound {} outside port `{port}`", sr.right)
                                })?;
                                pl.min(pr) * ew
                            }
                            _ => u32::try_from(sr.left.min(sr.right))
                                .map_err(|_| format!("line {line}: negative index on port `{port}`"))?,
                        };
                        (off, pw)
                    }
                    Name::Call(_, args) => {
                        if args.len() != 1 || args[0].formal.is_some() {
                            return err(line, format!("instance `{label}`: unsupported port slice on `{port}`"));
                        }
                        let iv = self.eval_static(&args[0].actual, None, line)?;
                        let idx = self
                            .val_to_int(&iv)
                            .ok_or_else(|| format!("line {line}: port `{port}` index is not static"))?;
                        match &pty {
                            Some(Ty::Arr(ar)) if ar.idx.is_some() => {
                                let par = ar.idx.unwrap();
                                let ew = ar.elem.width()?;
                                let pos = par.pos(idx).ok_or_else(|| {
                                    format!("line {line}: index {idx} outside port `{port}`")
                                })?;
                                (pos * ew, ew)
                            }
                            _ => (
                                u32::try_from(idx)
                                    .map_err(|_| format!("line {line}: negative index {idx} on port `{port}`"))?,
                                1,
                            ),
                        }
                    }
                    _ => return err(line, format!("instance `{label}`: unsupported port formal on `{port}`")),
                };
                pieces.push((off, pw, actual));
            }
            let max_end = pieces.iter().map(|(o, w, _)| o + w).max().unwrap_or(0);
            let total_w = match &pty {
                Some(t) => t.width()?.max(max_end),
                None => max_end,
            };
            let name = format!("{}{label}.{port}", self.prefix);
            if mode == Mode::InOut {
                let non_open: Vec<_> = pieces.into_iter().filter(|(_, _, a)| !matches!(a, Expr::Open)).collect();
                if non_open.len() != 1 {
                    return err(line, format!("inout `{port}` of `{label}` cannot be split across multiple pads"));
                }
                let (_, pw, actual) = &non_open[0];
                let lv = self.lval(actual, line)?;
                let (super::expr::LBase::Net(pnet), super::expr::Off::Static(poff)) = (&lv.base, &lv.off) else {
                    return err(line, format!("inout `{port}` of `{label}` must connect to a top-level inout port"));
                };
                if !self.inout.contains_key(pnet) {
                    return err(line, format!("inout `{port}` of `{label}` must connect to a top-level inout port"));
                }
                let w = lv.ty.width()?;
                if w != *pw {
                    return err(line, format!("inout `{port}` of `{label}`: width mismatch ({pw} vs {w})"));
                }
                p.pads.push((port, *pnet, *poff, w));
            } else if matches!(mode, Mode::Out | Mode::Buffer) {
                let net = self.new_net(name, total_w, vec![false; total_w as usize]);
                p.outs.push((port.clone(), net));
                let rd = self.dag.read(net, total_w);
                for (off, pw, actual) in pieces {
                    if matches!(actual, Expr::Open) {
                        continue;
                    }
                    let lv = self.lval(&actual, line)?;
                    let (super::expr::LBase::Net(pnet), super::expr::Off::Static(poff)) = (&lv.base, &lv.off) else {
                        return err(line, format!("output `{port}` of `{label}` must connect to a statically named signal"));
                    };
                    let aw = lv.ty.width()?;
                    if aw != pw {
                        return err(line, format!("output `{port}` of `{label}`: width mismatch ({pw} vs {aw})"));
                    }
                    let s = self.dag.slice(rd, off, pw);
                    self.add_driver(*pnet, *poff, pw, DrvSrc::Comb(s), line);
                }
            } else {
                let net = self.new_net(name, total_w, vec![false; total_w as usize]);
                let mut covered = vec![false; total_w as usize];
                for (off, pw, actual) in pieces {
                    if matches!(actual, Expr::Open) {
                        continue;
                    }
                    let want = if pw == 1 && matches!(actual, Expr::Char(_)) {
                        Some(Ty::Logic)
                    } else if matches!(actual, Expr::Agg(_) | Expr::Str(_) | Expr::BitStr(_)) {
                        Some(Ty::Arr(Rc::new(ArrTy {
                            kind: ArrKind::Slv,
                            elem: Ty::Logic,
                            idx: Some(IdxRange::canonical(pw)),
                            idx_ty: Ty::Int { lo: 0, hi: i32::MAX as i64 },
                        })))
                    } else {
                        None
                    };
                    let v = self
                        .eval_static(&actual, want.as_ref(), line)
                        .map_err(|e| format!("{e} (port `{port}` of `{label}`)"))?;
                    let Val::B { n, .. } = v else {
                        return err(line, format!("input `{port}` of `{label}` is not a bit value"));
                    };
                    let aw = self.dag.w(n);
                    if aw != pw {
                        return err(line, format!("input `{port}` of `{label}`: width mismatch ({pw} vs {aw})"));
                    }
                    self.add_driver(net, off, pw, DrvSrc::Comb(n), line);
                    for b in off..(off + pw) {
                        if (b as usize) < covered.len() {
                            covered[b as usize] = true;
                        }
                    }
                }
                for (b, &cov) in covered.iter().enumerate() {
                    if !cov {
                        let z = self.dag.konst(vec![false]);
                        self.add_driver(net, b as u32, 1, DrvSrc::Comb(z), line);
                    }
                }
                p.ins.push((port, net));
            }
        }
        self.prims.push(p);
        Ok(())
    }
}

fn is_vendor_primitive(n: &str) -> bool {
    let n = n.to_ascii_uppercase();
    n.starts_with("IBUF")
        || n.starts_with("OBUF")
        || n.starts_with("IOBUF")
        || n.starts_with("BUFG")
        || n.starts_with("BUFIO")
        || n.starts_with("BUFR")
        || n.starts_with("BUFH")
        || n.starts_with("BUFMR")
        || n.starts_with("MMCM")
        || n.starts_with("PLLE")
        || n.starts_with("FD")
        || n.starts_with("LUT")
        || n.starts_with("RAMB")
        || n.starts_with("DSP48")
        || n.starts_with("IDDR")
        || n.starts_with("ODDR")
        || n.starts_with("ISERDES")
        || n.starts_with("OSERDES")
        || n.starts_with("SRL")
        || n.starts_with("CARRY")
        || n == "DNA_PORT"
        || n.starts_with("STARTUP")
        || n.starts_with("BSCAN")
        || n.starts_with("ICAP")
        || n.starts_with("FRAME_ECC")
        || n.starts_with("USR_ACCESS")
        || n.starts_with("CAPTURE")
        || n == "XADC"
        || n.starts_with("PCIE_2_1")
        || n.starts_with("GTP")
}
