//! Vivado UG901 hardware resource inference for `helion-sv`:
//! - `(* use_dsp = "yes|no|simd|logic" *)` with `MREG`/`PREG` pipelining and `PCOUT`->`PCIN` cascade
//! - `(* ram_style = "block|distributed|registers|ultra" *)` and `(* rom_style = "block|distributed" *)`
//!   with asymmetric aspect ratios and byte-write enables
//! - `(* shreg_extract = "yes|no" *)` and `(* srl_style = "register|srl|srl_reg|reg_srl|reg_srl_reg|block" *)`
//!   `SRL16E`/`SRLC32E` dynamic and static shift registers
//! - `(* fsm_encoding = "one_hot|gray|sequential|johnson|auto|none" *)` with
//!   `(* fsm_safe_state = "reset_state|default_state|power_on_state|auto_safe_state" *)`

use std::collections::{BTreeMap, HashMap, HashSet};

use bumpalo::Bump;
use helion_ir::{resolve, CellKind, Design};

use crate::{
    addr_match_expr, bit_name, care_mask, clog2_u, emit_carry4_add_buses,
    emit_carry4_sub_buses, emit_small_lut, extract_arith_operand_nets,
    lut6_from_i012, normalize_mul_operands, rexpr_post_order, sig_depth, sig_width,
    simple_word_enable, str_param_hash, unpacked_word_q, word_ce_mux, Aig, Expr, RExpr,
    RIPPLE_ADD_MAX, Rtl, Signal, Tok,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UseDspMode {
    Yes,
    No,
    Simd,
    Logic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RamStyleMode {
    Block,
    Distributed,
    Registers,
    Ultra,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RomStyleMode {
    Block,
    Distributed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SrlStyleMode {
    Register,
    Srl,
    SrlReg,
    RegSrl,
    RegSrlReg,
    Block,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FsmEncodingMode {
    OneHot,
    Gray,
    Sequential,
    Johnson,
    Auto,
    None,
}

impl FsmEncodingMode {
    pub(crate) fn as_attr_str(self) -> &'static str {
        match self {
            Self::OneHot => "ONE_HOT",
            Self::Gray => "GRAY",
            Self::Sequential => "SEQUENTIAL",
            Self::Johnson => "JOHNSON",
            Self::Auto => "AUTO",
            Self::None => "NONE",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FsmSafeStateMode {
    ResetState,
    DefaultState,
    PowerOnState,
    AutoSafeState,
}

impl FsmSafeStateMode {
    pub(crate) fn as_attr_str(self) -> &'static str {
        match self {
            Self::ResetState => "RESET_STATE",
            Self::DefaultState => "DEFAULT_STATE",
            Self::PowerOnState => "POWER_ON_STATE",
            Self::AutoSafeState => "AUTO_SAFE_STATE",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct SignalUg901Attrs {
    pub(crate) use_dsp: Option<UseDspMode>,
    pub(crate) ram_style: Option<RamStyleMode>,
    pub(crate) rom_style: Option<RomStyleMode>,
    pub(crate) shreg_extract: Option<bool>,
    pub(crate) srl_style: Option<SrlStyleMode>,
    pub(crate) fsm_encoding: Option<FsmEncodingMode>,
    pub(crate) fsm_safe_state: Option<FsmSafeStateMode>,
}

impl SignalUg901Attrs {
    fn is_empty(&self) -> bool {
        self.use_dsp.is_none()
            && self.ram_style.is_none()
            && self.rom_style.is_none()
            && self.shreg_extract.is_none()
            && self.srl_style.is_none()
            && self.fsm_encoding.is_none()
            && self.fsm_safe_state.is_none()
    }

    fn merge_from(&mut self, other: &Self) {
        if other.use_dsp.is_some() {
            self.use_dsp = other.use_dsp;
        }
        if other.ram_style.is_some() {
            self.ram_style = other.ram_style;
        }
        if other.rom_style.is_some() {
            self.rom_style = other.rom_style;
        }
        if other.shreg_extract.is_some() {
            self.shreg_extract = other.shreg_extract;
        }
        if other.srl_style.is_some() {
            self.srl_style = other.srl_style;
        }
        if other.fsm_encoding.is_some() {
            self.fsm_encoding = other.fsm_encoding;
        }
        if other.fsm_safe_state.is_some() {
            self.fsm_safe_state = other.fsm_safe_state;
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Ug901ModuleAttrs {
    pub(crate) module_defaults: SignalUg901Attrs,
    pub(crate) per_signal: HashMap<String, SignalUg901Attrs>,
    pub(crate) enum_types: HashMap<String, Vec<(String, u128)>>,
    pub(crate) signal_types: HashMap<String, String>,
}

impl Ug901ModuleAttrs {
    pub(crate) fn effective_for(&self, sig: &str) -> SignalUg901Attrs {
        let mut out = self.module_defaults.clone();
        if let Some(ty) = self.signal_types.get(sig) {
            if let Some(ta) = self.per_signal.get(ty) {
                out.merge_from(ta);
            }
        }
        if let Some(sa) = self.per_signal.get(sig) {
            out.merge_from(sa);
        }
        out
    }
}

fn resolve_param_str(raw: &str, params: &[(String, u128)]) -> String {
    if let Some((_, val)) = params.iter().find(|(k, _)| k == raw) {
        for cand in [
            "yes",
            "no",
            "true",
            "false",
            "simd",
            "logic",
            "block",
            "distributed",
            "registers",
            "ultra",
            "register",
            "srl",
            "srl_reg",
            "reg_srl",
            "reg_srl_reg",
            "one_hot",
            "onehot",
            "gray",
            "sequential",
            "binary",
            "johnson",
            "auto",
            "none",
            "reset_state",
            "default_state",
            "power_on_state",
            "auto_safe_state",
        ] {
            if *val == str_param_hash(cand) {
                return cand.to_string();
            }
        }
    }
    raw.to_ascii_lowercase()
}

fn apply_kv_to_attrs(attrs: &mut SignalUg901Attrs, key: &str, val: &str) {
    let k = key.to_ascii_lowercase();
    let v = val.trim().to_ascii_lowercase();
    match k.as_str() {
        "use_dsp" | "use_dsp48" => {
            attrs.use_dsp = match v.as_str() {
                "yes" | "true" | "1" => Some(UseDspMode::Yes),
                "no" | "false" | "0" => Some(UseDspMode::No),
                "simd" | "two24" | "four12" => Some(UseDspMode::Simd),
                "logic" => Some(UseDspMode::Logic),
                _ => attrs.use_dsp,
            };
        }
        "ram_style" | "syn_ramstyle" => {
            attrs.ram_style = match v.as_str() {
                "block" | "block_ram" => Some(RamStyleMode::Block),
                "distributed" | "lutram" | "pipe_distributed" | "select_ram" => {
                    Some(RamStyleMode::Distributed)
                }
                "registers" | "reg" | "flip_flops" => Some(RamStyleMode::Registers),
                "ultra" | "uram" | "ultra_ram" => Some(RamStyleMode::Ultra),
                _ => attrs.ram_style,
            };
        }
        "rom_style" => {
            attrs.rom_style = match v.as_str() {
                "block" | "block_rom" => Some(RomStyleMode::Block),
                "distributed" | "lutrom" => Some(RomStyleMode::Distributed),
                _ => attrs.rom_style,
            };
        }
        "shreg_extract" => {
            attrs.shreg_extract = match v.as_str() {
                "yes" | "true" | "1" => Some(true),
                "no" | "false" | "0" => Some(false),
                _ => attrs.shreg_extract,
            };
        }
        "srl_style" => {
            attrs.srl_style = match v.as_str() {
                "register" | "registers" | "reg" => Some(SrlStyleMode::Register),
                "srl" => Some(SrlStyleMode::Srl),
                "srl_reg" => Some(SrlStyleMode::SrlReg),
                "reg_srl" => Some(SrlStyleMode::RegSrl),
                "reg_srl_reg" => Some(SrlStyleMode::RegSrlReg),
                "block" => Some(SrlStyleMode::Block),
                _ => attrs.srl_style,
            };
        }
        "fsm_encoding" | "syn_encoding" => {
            attrs.fsm_encoding = match v.as_str() {
                "one_hot" | "onehot" | "one-hot" => Some(FsmEncodingMode::OneHot),
                "gray" | "grey" => Some(FsmEncodingMode::Gray),
                "sequential" | "binary" => Some(FsmEncodingMode::Sequential),
                "johnson" => Some(FsmEncodingMode::Johnson),
                "auto" => Some(FsmEncodingMode::Auto),
                "none" | "user" => Some(FsmEncodingMode::None),
                _ => attrs.fsm_encoding,
            };
        }
        "fsm_safe_state" => {
            attrs.fsm_safe_state = match v.as_str() {
                "reset_state" | "yes" | "true" | "1" => Some(FsmSafeStateMode::ResetState),
                "default_state" => Some(FsmSafeStateMode::DefaultState),
                "power_on_state" => Some(FsmSafeStateMode::PowerOnState),
                "auto_safe_state" | "auto" => Some(FsmSafeStateMode::AutoSafeState),
                _ => attrs.fsm_safe_state,
            };
        }
        _ => {}
    }
}

fn parse_attr_block_at(toks: &[Tok], start: usize, params: &[(String, u128)]) -> Option<(Vec<(String, String)>, usize)> {
    if !matches!(toks.get(start), Some(Tok::Sym('(')))
        || !matches!(toks.get(start + 1), Some(Tok::Sym('*')))
    {
        return None;
    }
    let mut i = start + 2;
    let mut out = Vec::new();
    while i < toks.len() {
        if matches!(toks.get(i), Some(Tok::Sym('*')))
            && matches!(toks.get(i + 1), Some(Tok::Sym(')')))
        {
            return Some((out, i + 2));
        }
        let key = match toks.get(i) {
            Some(Tok::Ident(s) | Tok::Kw(s)) => {
                i += 1;
                (*s).to_string()
            }
            _ => {
                i += 1;
                continue;
            }
        };
        let val = if matches!(toks.get(i), Some(Tok::Sym('='))) {
            i += 1;
            match toks.get(i) {
                Some(Tok::Str(s)) => {
                    i += 1;
                    (*s).to_string()
                }
                Some(Tok::Ident(s) | Tok::Kw(s)) => {
                    i += 1;
                    resolve_param_str(s, params)
                }
                Some(Tok::Number(n, _)) => {
                    i += 1;
                    n.to_string()
                }
                _ => "1".to_string(),
            }
        } else {
            "1".to_string()
        };
        out.push((key, val));
        if matches!(toks.get(i), Some(Tok::Sym(','))) {
            i += 1;
        }
    }
    None
}

fn skip_bracket_group(toks: &[Tok], mut i: usize) -> usize {
    if !matches!(toks.get(i), Some(Tok::Sym('['))) {
        return i;
    }
    let mut d = 1i32;
    i += 1;
    while i < toks.len() && d > 0 {
        match toks.get(i) {
            Some(Tok::Sym('[')) => d += 1,
            Some(Tok::Sym(']')) => d -= 1,
            _ => {}
        }
        i += 1;
    }
    i
}

/// Extract UG901 attributes, enum state definitions, and signal types from `rtl.toks`.
pub(crate) fn extract_ug901_attrs(rtl: &Rtl) -> Ug901ModuleAttrs {
    let mut res = Ug901ModuleAttrs::default();
    let toks = &rtl.toks;
    let mut i = 0usize;
    let mut pending = SignalUg901Attrs::default();
    let mut before_module = true;

    while i < toks.len() {
        if let Some((kvs, next_i)) = parse_attr_block_at(toks, i, &rtl.params) {
            for (k, v) in kvs {
                apply_kv_to_attrs(&mut pending, &k, &v);
            }
            i = next_i;
            continue;
        }

        match toks.get(i) {
            Some(Tok::Kw(k)) if *k == "module" => {
                if !pending.is_empty() {
                    res.module_defaults.merge_from(&pending);
                    pending = SignalUg901Attrs::default();
                }
                before_module = false;
                i += 1;
                // Advance past module header `;` while also scanning port attributes inside `(...)`.
                while i < toks.len() {
                    if let Some((kvs, next_i)) = parse_attr_block_at(toks, i, &rtl.params) {
                        for (pk, pv) in kvs {
                            apply_kv_to_attrs(&mut pending, &pk, &pv);
                        }
                        i = next_i;
                        continue;
                    }
                    if matches!(toks.get(i), Some(Tok::Kw(pk)) if matches!(*pk, "input" | "output" | "inout")) {
                        i += 1;
                        while i < toks.len() {
                            if matches!(
                                toks.get(i),
                                Some(Tok::Kw(q))
                                    if matches!(*q, "wire" | "reg" | "logic" | "signed" | "unsigned" | "var" | "bit")
                            ) {
                                i += 1;
                                continue;
                            }
                            if matches!(toks.get(i), Some(Tok::Sym('['))) {
                                i = skip_bracket_group(toks, i);
                                continue;
                            }
                            break;
                        }
                        if let Some(Tok::Ident(pname)) = toks.get(i) {
                            if !pending.is_empty() {
                                res.per_signal
                                    .entry((*pname).to_string())
                                    .or_default()
                                    .merge_from(&pending);
                            }
                        }
                        pending = SignalUg901Attrs::default();
                    }
                    if matches!(toks.get(i), Some(Tok::Sym(';'))) {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                pending = SignalUg901Attrs::default();
            }
            Some(Tok::Kw(k)) if *k == "typedef" => {
                i += 1;
                if matches!(toks.get(i), Some(Tok::Kw(ek)) if *ek == "enum") {
                    i += 1;
                    while i < toks.len() && !matches!(toks.get(i), Some(Tok::Sym('{'))) {
                        i += 1;
                    }
                    if matches!(toks.get(i), Some(Tok::Sym('{'))) {
                        i += 1;
                        let mut members = Vec::new();
                        let mut next_val = 0u128;
                        while i < toks.len() && !matches!(toks.get(i), Some(Tok::Sym('}'))) {
                            if let Some(Tok::Ident(mname)) = toks.get(i) {
                                let mname_s = (*mname).to_string();
                                i += 1;
                                let val = if matches!(toks.get(i), Some(Tok::Sym('='))) {
                                    i += 1;
                                    match toks.get(i) {
                                        Some(Tok::Number(v, _)) => {
                                            i += 1;
                                            *v
                                        }
                                        _ => next_val,
                                    }
                                } else {
                                    next_val
                                };
                                members.push((mname_s, val));
                                next_val = val.wrapping_add(1);
                            } else {
                                i += 1;
                            }
                        }
                        if matches!(toks.get(i), Some(Tok::Sym('}'))) {
                            i += 1;
                        }
                        if let Some(Tok::Ident(tname)) = toks.get(i) {
                            let tname_s = (*tname).to_string();
                            res.enum_types.insert(tname_s.clone(), members);
                            if !pending.is_empty() {
                                res.per_signal
                                    .entry(tname_s)
                                    .or_default()
                                    .merge_from(&pending);
                            }
                            i += 1;
                        }
                    }
                }
                pending = SignalUg901Attrs::default();
            }
            Some(Tok::Kw(k))
                if matches!(
                    *k,
                    "logic" | "wire" | "reg" | "bit" | "input" | "output" | "inout"
                ) =>
            {
                let is_port_kw = matches!(*k, "input" | "output" | "inout");
                let mut has_reg_or_logic = matches!(*k, "logic" | "wire" | "reg" | "bit");
                i += 1;
                while i < toks.len() {
                    if let Some(Tok::Kw(q)) = toks.get(i) {
                        if matches!(*q, "logic" | "wire" | "reg" | "bit") {
                            has_reg_or_logic = true;
                            i += 1;
                            continue;
                        }
                        if matches!(*q, "signed" | "unsigned" | "var") {
                            i += 1;
                            continue;
                        }
                    }
                    if matches!(toks.get(i), Some(Tok::Sym('['))) {
                        i = skip_bracket_group(toks, i);
                        continue;
                    }
                    break;
                }
                // Keep `ram_style` off plain `input` ports (per `ram_style_pending_does_not_stick_past_input_port`).
                let mut decl_attrs = pending.clone();
                if is_port_kw && !has_reg_or_logic {
                    decl_attrs.ram_style = None;
                }
                while let Some(Tok::Ident(sname)) = toks.get(i) {
                    if !decl_attrs.is_empty() && !(is_port_kw && *k == "input") {
                        res.per_signal
                            .entry((*sname).to_string())
                            .or_default()
                            .merge_from(&decl_attrs);
                    }
                    i += 1;
                    while matches!(toks.get(i), Some(Tok::Sym('['))) {
                        i = skip_bracket_group(toks, i);
                    }
                    if matches!(toks.get(i), Some(Tok::Sym('='))) {
                        i += 1;
                        let mut d = 0i32;
                        while i < toks.len() {
                            match toks.get(i) {
                                Some(Tok::Sym('(' | '[' | '{')) => d += 1,
                                Some(Tok::Sym(')' | ']' | '}')) => d = (d - 1).max(0),
                                Some(Tok::Sym(',' | ';')) if d == 0 => break,
                                _ => {}
                            }
                            i += 1;
                        }
                    }
                    if matches!(toks.get(i), Some(Tok::Sym(','))) {
                        i += 1;
                    } else {
                        break;
                    }
                }
                pending = SignalUg901Attrs::default();
            }
            Some(Tok::Kw(k)) if *k == "assign" => {
                i += 1;
                if let Some(Tok::Ident(lhs)) = toks.get(i) {
                    if !pending.is_empty() {
                        res.per_signal
                            .entry((*lhs).to_string())
                            .or_default()
                            .merge_from(&pending);
                    }
                }
                pending = SignalUg901Attrs::default();
            }
            Some(Tok::Kw(k))
                if matches!(*k, "always" | "always_ff" | "always_comb" | "always_latch") =>
            {
                // Attributes on an `always` block apply only to LHS signals assigned inside
                // that `always` block (and never `ram_style` on an empty block).
                let mut blk_attrs = pending.clone();
                blk_attrs.ram_style = None;
                pending = SignalUg901Attrs::default();
                i += 1;
                // Skip sensitivity `@(...)` or `@*`.
                if matches!(toks.get(i), Some(Tok::Sym('@'))) {
                    i += 1;
                    if matches!(toks.get(i), Some(Tok::Sym('*'))) {
                        i += 1;
                    } else if matches!(toks.get(i), Some(Tok::Sym('('))) {
                        let mut d = 1i32;
                        i += 1;
                        while i < toks.len() && d > 0 {
                            match toks.get(i) {
                                Some(Tok::Sym('(')) => d += 1,
                                Some(Tok::Sym(')')) => d -= 1,
                                _ => {}
                            }
                            i += 1;
                        }
                    }
                }
                if !blk_attrs.is_empty() {
                    let body_start = i;
                    let body_end = if matches!(toks.get(i), Some(Tok::Kw(bk)) if *bk == "begin") {
                        let mut d = 1i32;
                        let mut j = i + 1;
                        while j < toks.len() && d > 0 {
                            match toks.get(j) {
                                Some(Tok::Kw(kw)) if *kw == "begin" => d += 1,
                                Some(Tok::Kw(kw)) if *kw == "end" => d -= 1,
                                _ => {}
                            }
                            j += 1;
                        }
                        j
                    } else {
                        let mut j = i;
                        while j < toks.len() && !matches!(toks.get(j), Some(Tok::Sym(';'))) {
                            j += 1;
                        }
                        (j + 1).min(toks.len())
                    };
                    for idx in body_start..body_end {
                        if matches!(toks.get(idx), Some(Tok::Le) | Some(Tok::Sym('='))) {
                            // Walk back before optional `[...]` to find LHS ident.
                            let mut back = idx;
                            while back > body_start && matches!(toks.get(back - 1), Some(Tok::Sym(']'))) {
                                let mut d = 1i32;
                                back -= 1;
                                while back > body_start && d > 0 {
                                    back -= 1;
                                    match toks.get(back) {
                                        Some(Tok::Sym(']')) => d += 1,
                                        Some(Tok::Sym('[')) => d -= 1,
                                        _ => {}
                                    }
                                }
                            }
                            if back > body_start {
                                if let Some(Tok::Ident(lhs_id)) = toks.get(back - 1) {
                                    res.per_signal
                                        .entry((*lhs_id).to_string())
                                        .or_default()
                                        .merge_from(&blk_attrs);
                                }
                            }
                        }
                    }
                }
            }
            Some(Tok::Ident(first_id)) if !before_module => {
                // Typedef-typed declaration: `state_t state_q, state_d;`
                let ty_name = (*first_id).to_string();
                if res.enum_types.contains_key(&ty_name)
                    && matches!(toks.get(i + 1), Some(Tok::Ident(_)))
                {
                    i += 1;
                    while let Some(Tok::Ident(sname)) = toks.get(i) {
                        res.signal_types
                            .insert((*sname).to_string(), ty_name.clone());
                        if !pending.is_empty() {
                            res.per_signal
                                .entry((*sname).to_string())
                                .or_default()
                                .merge_from(&pending);
                        }
                        i += 1;
                        if matches!(toks.get(i), Some(Tok::Sym(','))) {
                            i += 1;
                        } else {
                            break;
                        }
                    }
                    pending = SignalUg901Attrs::default();
                    continue;
                }
                pending = SignalUg901Attrs::default();
                i += 1;
            }
            _ => {
                if !pending.is_empty() && !before_module {
                    pending = SignalUg901Attrs::default();
                }
                i += 1;
            }
        }
    }
    res
}

// ============================================================================
// Domain 4: FSM Encoding (`one_hot|gray|sequential|johnson|auto|none`) & Safe-State
// ============================================================================

fn johnson_code(idx: usize, width: usize) -> u128 {
    let w = width.max(1).min(64);
    let period = 2 * w;
    let k = idx % period;
    if k == 0 {
        0
    } else if k <= w {
        (1u128 << k) - 1
    } else {
        let shift = k - w;
        let full = (1u128 << w) - 1;
        let low = (1u128 << shift) - 1;
        full & !low
    }
}

fn collect_state_consts_from_rexpr(e: &RExpr<'_>, target_sig: &str, out: &mut Vec<u128>) {
    match e {
        RExpr::Eq(a, b) | RExpr::Ne(a, b) => match (*a, *b) {
            (RExpr::Ident(s), RExpr::Const { val, .. })
            | (RExpr::Const { val, .. }, RExpr::Ident(s))
                if *s == target_sig =>
            {
                if !out.contains(val) {
                    out.push(*val);
                }
            }
            _ => {
                collect_state_consts_from_rexpr(a, target_sig, out);
                collect_state_consts_from_rexpr(b, target_sig, out);
            }
        },
        RExpr::Mux(c, t, f) => {
            collect_state_consts_from_rexpr(c, target_sig, out);
            collect_state_consts_from_rexpr(t, target_sig, out);
            collect_state_consts_from_rexpr(f, target_sig, out);
        }
        RExpr::And(a, b)
        | RExpr::Or(a, b)
        | RExpr::Xor(a, b)
        | RExpr::Add(a, b)
        | RExpr::Sub(a, b)
        | RExpr::Mul(a, b)
        | RExpr::Shl(a, b)
        | RExpr::Shr(a, b)
        | RExpr::Ashr(a, b)
        | RExpr::Lt(a, b) => {
            collect_state_consts_from_rexpr(a, target_sig, out);
            collect_state_consts_from_rexpr(b, target_sig, out);
        }
        RExpr::Not(x) | RExpr::RedAnd(x) | RExpr::RedOr(x) | RExpr::RedXor(x) => {
            collect_state_consts_from_rexpr(x, target_sig, out);
        }
        RExpr::Concat(parts) => {
            for p in parts {
                collect_state_consts_from_rexpr(p, target_sig, out);
            }
        }
        _ => {}
    }
}

fn collect_leaf_consts(e: &RExpr<'_>, out: &mut Vec<u128>) {
    match e {
        RExpr::Const { val, .. } => {
            if !out.contains(val) {
                out.push(*val);
            }
        }
        RExpr::Mux(_, t, f) => {
            collect_leaf_consts(t, out);
            collect_leaf_consts(f, out);
        }
        _ => {}
    }
}

fn remap_fsm_rhs<'a>(
    e: &RExpr<'a>,
    code_map: &HashMap<u128, u128>,
    new_w: usize,
    state_sigs: &HashSet<String>,
    arena: &'a Bump,
) -> RExpr<'a> {
    match e {
        RExpr::Const { val, .. } => {
            let mapped = code_map.get(val).copied().unwrap_or(*val);
            RExpr::Const {
                val: mapped,
                width: new_w,
                care: care_mask(new_w),
            }
        }
        RExpr::Mux(c, t, f) => {
            let nc = remap_fsm_cond(c, code_map, new_w, state_sigs, arena);
            let nt = remap_fsm_rhs(t, code_map, new_w, state_sigs, arena);
            let nf = remap_fsm_rhs(f, code_map, new_w, state_sigs, arena);
            RExpr::Mux(arena.alloc(nc), arena.alloc(nt), arena.alloc(nf))
        }
        other => remap_fsm_cond(other, code_map, new_w, state_sigs, arena),
    }
}

fn remap_fsm_cond<'a>(
    e: &RExpr<'a>,
    code_map: &HashMap<u128, u128>,
    new_w: usize,
    state_sigs: &HashSet<String>,
    arena: &'a Bump,
) -> RExpr<'a> {
    match e {
        RExpr::Eq(a, b) => match (*a, *b) {
            (RExpr::Ident(s), RExpr::Const { val, .. }) if state_sigs.contains(*s) => {
                let mapped = code_map.get(val).copied().unwrap_or(*val);
                RExpr::Eq(
                    arena.alloc(RExpr::Ident(s)),
                    arena.alloc(RExpr::Const {
                        val: mapped,
                        width: new_w,
                        care: care_mask(new_w),
                    }),
                )
            }
            (RExpr::Const { val, .. }, RExpr::Ident(s)) if state_sigs.contains(*s) => {
                let mapped = code_map.get(val).copied().unwrap_or(*val);
                RExpr::Eq(
                    arena.alloc(RExpr::Const {
                        val: mapped,
                        width: new_w,
                        care: care_mask(new_w),
                    }),
                    arena.alloc(RExpr::Ident(s)),
                )
            }
            _ => RExpr::Eq(
                arena.alloc(remap_fsm_cond(a, code_map, new_w, state_sigs, arena)),
                arena.alloc(remap_fsm_cond(b, code_map, new_w, state_sigs, arena)),
            ),
        },
        RExpr::Ne(a, b) => match (*a, *b) {
            (RExpr::Ident(s), RExpr::Const { val, .. }) if state_sigs.contains(*s) => {
                let mapped = code_map.get(val).copied().unwrap_or(*val);
                RExpr::Ne(
                    arena.alloc(RExpr::Ident(s)),
                    arena.alloc(RExpr::Const {
                        val: mapped,
                        width: new_w,
                        care: care_mask(new_w),
                    }),
                )
            }
            (RExpr::Const { val, .. }, RExpr::Ident(s)) if state_sigs.contains(*s) => {
                let mapped = code_map.get(val).copied().unwrap_or(*val);
                RExpr::Ne(
                    arena.alloc(RExpr::Const {
                        val: mapped,
                        width: new_w,
                        care: care_mask(new_w),
                    }),
                    arena.alloc(RExpr::Ident(s)),
                )
            }
            _ => RExpr::Ne(
                arena.alloc(remap_fsm_cond(a, code_map, new_w, state_sigs, arena)),
                arena.alloc(remap_fsm_cond(b, code_map, new_w, state_sigs, arena)),
            ),
        },
        RExpr::Mux(c, t, f) => RExpr::Mux(
            arena.alloc(remap_fsm_cond(c, code_map, new_w, state_sigs, arena)),
            arena.alloc(remap_fsm_cond(t, code_map, new_w, state_sigs, arena)),
            arena.alloc(remap_fsm_cond(f, code_map, new_w, state_sigs, arena)),
        ),
        RExpr::And(a, b) => RExpr::And(
            arena.alloc(remap_fsm_cond(a, code_map, new_w, state_sigs, arena)),
            arena.alloc(remap_fsm_cond(b, code_map, new_w, state_sigs, arena)),
        ),
        RExpr::Or(a, b) => RExpr::Or(
            arena.alloc(remap_fsm_cond(a, code_map, new_w, state_sigs, arena)),
            arena.alloc(remap_fsm_cond(b, code_map, new_w, state_sigs, arena)),
        ),
        RExpr::Xor(a, b) => RExpr::Xor(
            arena.alloc(remap_fsm_cond(a, code_map, new_w, state_sigs, arena)),
            arena.alloc(remap_fsm_cond(b, code_map, new_w, state_sigs, arena)),
        ),
        RExpr::Not(x) => RExpr::Not(arena.alloc(remap_fsm_cond(
            x,
            code_map,
            new_w,
            state_sigs,
            arena,
        ))),
        other => other.clone(),
    }
}

fn build_valid_state_expr<'a>(
    state_sig: &'a str,
    valid_codes: &[u128],
    width: usize,
    arena: &'a Bump,
) -> RExpr<'a> {
    let mut acc: Option<RExpr<'a>> = None;
    for &code in valid_codes {
        let eq = RExpr::Eq(
            arena.alloc(RExpr::Ident(state_sig)),
            arena.alloc(RExpr::Const {
                val: code,
                width,
                care: care_mask(width),
            }),
        );
        acc = Some(match acc {
            None => eq,
            Some(prev) => RExpr::Or(arena.alloc(prev), arena.alloc(eq)),
        });
    }
    acc.unwrap_or(RExpr::Const {
        val: 1,
        width: 1,
        care: 1,
    })
}

fn inject_safe_state_mux<'a>(
    rhs: &RExpr<'a>,
    state_sig: &'a str,
    valid_codes: &[u128],
    safe_code: u128,
    width: usize,
    arena: &'a Bump,
) -> RExpr<'a> {
    let valid_cond = build_valid_state_expr(state_sig, valid_codes, width, arena);
    let safe_const = RExpr::Const {
        val: safe_code,
        width,
        care: care_mask(width),
    };
    // If the outer node is `if (rst) state <= RESET else next_body`, wrap `next_body`.
    if let RExpr::Mux(c, t, f) = rhs {
        if matches!(*t, RExpr::Const { .. }) && !matches!(*f, RExpr::Const { .. }) {
            let safe_f = RExpr::Mux(
                arena.alloc(valid_cond),
                arena.alloc((*f).clone()),
                arena.alloc(safe_const),
            );
            return RExpr::Mux(c, t, arena.alloc(safe_f));
        }
        if matches!(*f, RExpr::Const { .. }) && !matches!(*t, RExpr::Const { .. }) {
            let safe_t = RExpr::Mux(
                arena.alloc(valid_cond),
                arena.alloc((*t).clone()),
                arena.alloc(safe_const),
            );
            return RExpr::Mux(c, arena.alloc(safe_t), f);
        }
    }
    RExpr::Mux(
        arena.alloc(valid_cond),
        arena.alloc(rhs.clone()),
        arena.alloc(safe_const),
    )
}

pub(crate) fn apply_ug901_fsm_pass<'a>(
    rtl: &mut Rtl<'a>,
    d: &mut Design,
    ug: &Ug901ModuleAttrs,
    arena: &'a Bump,
) -> Vec<(String, Option<FsmEncodingMode>, Option<FsmSafeStateMode>)> {
    let mut modified_fsms = Vec::new();
    let nba_signals: Vec<&'a str> = rtl
        .nbas
        .iter()
        .filter(|(lhs, bit, _)| matches!(bit, None | Some(0)) && sig_depth(rtl, lhs) == 0)
        .map(|(lhs, _, _)| *lhs)
        .collect();

    for state_sig in nba_signals {
        let eff = ug.effective_for(state_sig);
        if eff.fsm_encoding.is_none() && eff.fsm_safe_state.is_none() {
            continue;
        }
        if modified_fsms
            .iter()
            .any(|(s, _, _): &(String, _, _)| s == state_sig)
        {
            continue;
        }

        // Collect original state values.
        let mut orig_states: Vec<u128> = Vec::new();
        if let Some(ty) = ug.signal_types.get(state_sig) {
            if let Some(members) = ug.enum_types.get(ty) {
                for (_, val) in members {
                    if !orig_states.contains(val) {
                        orig_states.push(*val);
                    }
                }
            }
        }
        for (_, _, rhs) in rtl.nbas.iter().chain(rtl.assigns.iter()) {
            collect_state_consts_from_rexpr(rhs, state_sig, &mut orig_states);
        }
        for (lhs, _, rhs) in &rtl.nbas {
            if *lhs == state_sig {
                collect_leaf_consts(rhs, &mut orig_states);
            }
        }
        // Check if `state_sig` is driven by a companion combinational `next_state` signal.
        let mut companion_next: Option<&'a str> = None;
        for (lhs, _, rhs) in &rtl.nbas {
            if *lhs == state_sig {
                match rhs {
                    RExpr::Ident(ns) if *ns != state_sig => companion_next = Some(*ns),
                    RExpr::Mux(_, t, f) => match (*t, *f) {
                        (RExpr::Const { .. }, RExpr::Ident(ns)) if *ns != state_sig => {
                            companion_next = Some(*ns);
                        }
                        (RExpr::Ident(ns), RExpr::Const { .. }) if *ns != state_sig => {
                            companion_next = Some(*ns);
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
        }
        if let Some(ns) = companion_next {
            for (lhs, _, rhs) in &rtl.assigns {
                if *lhs == ns {
                    collect_leaf_consts(rhs, &mut orig_states);
                }
            }
        }
        if orig_states.len() < 2 {
            continue;
        }
        orig_states.sort_unstable();
        orig_states.dedup();
        let n_states = orig_states.len();
        let orig_w = sig_width(rtl, state_sig).max(1);
        let enc_mode = eff.fsm_encoding.unwrap_or(FsmEncodingMode::Sequential);
        let effective_enc = match enc_mode {
            FsmEncodingMode::Auto => {
                if n_states >= 5 {
                    FsmEncodingMode::OneHot
                } else {
                    FsmEncodingMode::Gray
                }
            }
            other => other,
        };
        let new_w = match effective_enc {
            FsmEncodingMode::OneHot => n_states.max(2),
            FsmEncodingMode::Johnson => ((n_states + 1) / 2).max(orig_w).max(2),
            FsmEncodingMode::Gray | FsmEncodingMode::Sequential => {
                (clog2_u(n_states as u128) as usize).max(orig_w).max(1)
            }
            FsmEncodingMode::None | FsmEncodingMode::Auto => orig_w,
        };

        let mut code_map: HashMap<u128, u128> = HashMap::new();
        let mut valid_codes: Vec<u128> = Vec::with_capacity(n_states);
        for (idx, &orig_val) in orig_states.iter().enumerate() {
            let new_code = match effective_enc {
                FsmEncodingMode::OneHot => 1u128 << idx,
                FsmEncodingMode::Gray => (idx ^ (idx >> 1)) as u128,
                FsmEncodingMode::Sequential => idx as u128,
                FsmEncodingMode::Johnson => johnson_code(idx, new_w),
                FsmEncodingMode::None | FsmEncodingMode::Auto => orig_val,
            };
            code_map.insert(orig_val, new_code);
            valid_codes.push(new_code);
        }

        let mut state_group: HashSet<String> = HashSet::new();
        state_group.insert(state_sig.to_string());
        if let Some(ns) = companion_next {
            state_group.insert(ns.to_string());
        }

        // Update signal and port widths for `state_sig` (and `companion_next`).
        for sig in rtl.signals.iter_mut() {
            if state_group.contains(sig.name) {
                sig.width = new_w;
            }
        }
        for (pname, _, pw) in rtl.ports.iter_mut() {
            if state_group.contains(*pname) {
                *pw = new_w;
            }
        }

        // Collapse any `normalize_nbas`-split `(state_sig, Some(i), ...)` entries back to
        // a single whole-word `(state_sig, None, remapped_rhs)` so `synth_rtl_inner`
        // emits `new_w` flip-flops (e.g. N flip-flops for one-hot).
        let mut state_rhs_0: Option<RExpr<'a>> = None;
        for (lhs, bit, rhs) in &rtl.nbas {
            if *lhs == state_sig && matches!(bit, None | Some(0)) {
                state_rhs_0 = Some(rhs.clone());
                break;
            }
        }
        let safe_code = valid_codes.first().copied().unwrap_or(0);
        if let Some(raw_s_rhs) = state_rhs_0 {
            let mut new_s_rhs = remap_fsm_rhs(&raw_s_rhs, &code_map, new_w, &state_group, arena);
            if eff.fsm_safe_state.is_some() && companion_next.is_none() {
                new_s_rhs = inject_safe_state_mux(
                    &new_s_rhs,
                    state_sig,
                    &valid_codes,
                    safe_code,
                    new_w,
                    arena,
                );
            }
            let mut replaced = false;
            rtl.nbas.retain_mut(|(lhs, bit, rhs)| {
                if *lhs == state_sig {
                    if !replaced {
                        *bit = None;
                        *rhs = new_s_rhs.clone();
                        replaced = true;
                        true
                    } else {
                        false
                    }
                } else {
                    *rhs = remap_fsm_cond(rhs, &code_map, new_w, &state_group, arena);
                    true
                }
            });
        }
        for (lhs, _, rhs) in rtl.assigns.iter_mut() {
            if state_group.contains(*lhs) {
                *rhs = remap_fsm_rhs(rhs, &code_map, new_w, &state_group, arena);
            } else {
                *rhs = remap_fsm_cond(rhs, &code_map, new_w, &state_group, arena);
            }
        }

        if let Some(safe_mode) = eff.fsm_safe_state {
            if let Some(ns) = companion_next {
                for (lhs, bit, rhs) in rtl.assigns.iter_mut() {
                    if *lhs == ns && matches!(bit, None | Some(0)) {
                        *rhs = inject_safe_state_mux(
                            rhs,
                            state_sig,
                            &valid_codes,
                            safe_code,
                            new_w,
                            arena,
                        );
                    }
                }
            }
            d.attrs.set("FSM_SAFE_STATE", safe_mode.as_attr_str());
        }

        if let Some(enc) = eff.fsm_encoding {
            d.attrs.set("FSM_ENCODING", enc.as_attr_str());
        }
        modified_fsms.push((state_sig.to_string(), eff.fsm_encoding, eff.fsm_safe_state));
    }
    modified_fsms
}

pub(crate) fn tag_fsm_state_cells(
    d: &mut Design,
    fsms: &[(String, Option<FsmEncodingMode>, Option<FsmSafeStateMode>)],
) {
    if fsms.is_empty() {
        return;
    }
    let pins = d.pin_index();
    let mut cell_tags: Vec<(String, Option<&'static str>, Option<&'static str>)> = Vec::new();
    for cell in &d.cells {
        if !matches!(cell.kind, CellKind::Hff) {
            continue;
        }
        let cname = resolve(cell.name);
        let Some(qnet) = pins.net_on(cname, "Q") else {
            continue;
        };
        let qstr = resolve(qnet);
        for (state_sig, enc, safe) in fsms {
            if qstr == state_sig
                || qstr
                    .strip_prefix(state_sig.as_str())
                    .is_some_and(|rest| rest.starts_with('_'))
            {
                cell_tags.push((
                    cname.to_string(),
                    enc.map(|e| e.as_attr_str()),
                    safe.map(|s| s.as_attr_str()),
                ));
            }
        }
    }
    for (cname, enc, safe) in cell_tags {
        if let Some(e) = enc {
            let _ = d.set_cell_attr(&cname, "FSM_ENCODING", e);
        }
        if let Some(s) = safe {
            let _ = d.set_cell_attr(&cname, "FSM_SAFE_STATE", s);
        }
    }
}

// ============================================================================
// Domain 1: DSP48E1 Inference (`use_dsp = "yes|no|simd|logic"`, MREG/PREG, PCOUT->PCIN)
// ============================================================================

fn lut6_madd_inits() -> (u64, u64) {
    let mut sum_init = 0u64;
    let mut cout_init = 0u64;
    for addr in 0..64u64 {
        let i0 = (addr & 1) != 0;
        let i1 = ((addr >> 1) & 1) != 0;
        let i2 = ((addr >> 2) & 1) != 0;
        let i3 = ((addr >> 3) & 1) != 0;
        let p = i0 && i1;
        let s = p ^ i2 ^ i3;
        let c = (p && i2) || (p && i3) || (i2 && i3);
        if s {
            sum_init |= 1u64 << addr;
        }
        if c {
            cout_init |= 1u64 << addr;
        }
    }
    (sum_init, cout_init)
}

/// Emit a hardware array multiplier of 4-input LUT6 cells when `use_dsp = "no" | "logic"`.
fn emit_lut_array_multiplier(
    d: &mut Design,
    a_sig: &str,
    wa: usize,
    b_sig: &str,
    wb: usize,
    lhs: &str,
    out_w: usize,
    clk_opt: Option<&str>,
) {
    const AND2_INIT: u64 = 0x8888_8888_8888_8888;
    let (sum_init, cout_init) = lut6_madd_inits();
    let wa = wa.max(1).min(16);
    let wb = wb.max(1).min(16);
    let out_w = out_w.max(1).min(32);

    let mut row_sums: Vec<String> = Vec::with_capacity(wa + 1);
    let mut prod_nets: Vec<String> = Vec::with_capacity(out_w);

    // Row 0: partial products a[i] & b[0]
    let b0 = bit_name(b_sig, wb, 0);
    for i in 0..wa {
        let ai = bit_name(a_sig, wa, i);
        let snet = if i == 0 && clk_opt.is_none() {
            bit_name(lhs, out_w, 0)
        } else {
            format!("u_lmul_{lhs}_r0_{i}")
        };
        let cell = format!("u_lmul_pp_{lhs}_0_{i}");
        d.add_cell(&cell, CellKind::Lut6 { init: AND2_INIT });
        let _ = d.dont_touch(&cell);
        d.connect(&ai, &cell, "I0");
        d.connect(&b0, &cell, "I1");
        d.connect(&snet, &cell, "O");
        row_sums.push(snet);
    }
    prod_nets.push(row_sums[0].clone());

    // Rows 1..wb
    for j in 1..wb {
        let bj = bit_name(b_sig, wb, j);
        let mut next_row: Vec<String> = Vec::with_capacity(wa + 1);
        let mut cin_net: Option<String> = None;
        for i in 0..wa {
            let ai = bit_name(a_sig, wa, i);
            let sin_opt = row_sums.get(i + 1).cloned();
            let is_out_bit = i == 0 && prod_nets.len() < out_w;
            let snet = if is_out_bit && clk_opt.is_none() {
                bit_name(lhs, out_w, prod_nets.len())
            } else {
                format!("u_lmul_{lhs}_s_{j}_{i}")
            };
            let scell = format!("u_lmul_sum_{lhs}_{j}_{i}");
            d.add_cell(&scell, CellKind::Lut6 { init: sum_init });
            let _ = d.dont_touch(&scell);
            d.connect(&ai, &scell, "I0");
            d.connect(&bj, &scell, "I1");
            if let Some(sin) = &sin_opt {
                d.connect(sin, &scell, "I2");
            }
            if let Some(cin) = &cin_net {
                d.connect(cin, &scell, "I3");
            }
            d.connect(&snet, &scell, "O");
            next_row.push(snet.clone());
            if is_out_bit {
                prod_nets.push(snet);
            }

            let cnet = format!("u_lmul_{lhs}_c_{j}_{i}");
            let ccell = format!("u_lmul_cout_{lhs}_{j}_{i}");
            d.add_cell(&ccell, CellKind::Lut6 { init: cout_init });
            let _ = d.dont_touch(&ccell);
            d.connect(&ai, &ccell, "I0");
            d.connect(&bj, &ccell, "I1");
            if let Some(sin) = &sin_opt {
                d.connect(sin, &ccell, "I2");
            }
            if let Some(cin) = &cin_net {
                d.connect(cin, &ccell, "I3");
            }
            d.connect(&cnet, &ccell, "O");
            cin_net = Some(cnet);
        }
        if let Some(last_c) = cin_net {
            next_row.push(last_c);
        }
        row_sums = next_row;
    }
    for k in 1..row_sums.len() {
        if prod_nets.len() >= out_w {
            break;
        }
        let bit_idx = prod_nets.len();
        let src = &row_sums[k];
        if clk_opt.is_none() {
            let dst = bit_name(lhs, out_w, bit_idx);
            let bcell = format!("u_lmul_out_{lhs}_{bit_idx}");
            d.add_cell(&bcell, CellKind::Lut6 { init: 0xAAAA_AAAA_AAAA_AAAA });
            let _ = d.dont_touch(&bcell);
            d.connect(src, &bcell, "I0");
            d.connect(&dst, &bcell, "O");
            prod_nets.push(dst);
        } else {
            prod_nets.push(src.clone());
        }
    }
    if let Some(clk) = clk_opt {
        for (k, pnet) in prod_nets.iter().take(out_w).enumerate() {
            let qnet = bit_name(lhs, out_w, k);
            let ff = format!("u_lmul_ff_{lhs}_{k}");
            d.add_cell(&ff, CellKind::Hff);
            d.connect(clk, &ff, "CLK");
            d.connect(pnet, &ff, "D");
            d.connect(&qnet, &ff, "Q");
        }
    }
}

fn peel_sync_reset_or_en<'a, 'e>(rhs: &'e RExpr<'a>, lhs: &str) -> &'e RExpr<'a> {
    let mut cur = rhs;
    while let RExpr::Mux(_, t, f) = cur {
        if matches!(*t, RExpr::Const { val: 0, .. }) {
            cur = f;
        } else if matches!(*f, RExpr::Const { val: 0, .. }) {
            cur = t;
        } else if matches!(*f, RExpr::Ident(s) if *s == lhs) {
            cur = t;
        } else if matches!(*t, RExpr::Ident(s) if *s == lhs) {
            cur = f;
        } else {
            break;
        }
    }
    cur
}

fn extract_mul_pair<'a>(e: &RExpr<'a>) -> Option<(&'a str, &'a str)> {
    match e {
        RExpr::Mul(a, b) => {
            let an = match *a {
                RExpr::Ident(s) | RExpr::Range(s, _, _) => s,
                _ => return None,
            };
            let bn = match *b {
                RExpr::Ident(s) | RExpr::Range(s, _, _) => s,
                _ => return None,
            };
            Some((an, bn))
        }
        _ => None,
    }
}

fn extract_add_sub_operands<'a>(e: &RExpr<'a>) -> Option<(&'a str, &'a str, Option<&'a str>, bool)> {
    match e {
        RExpr::Add(l, r) => {
            if let RExpr::Add(ll, lr) = *l {
                if let (RExpr::Ident(a), RExpr::Ident(b), RExpr::Ident(c)) = (*ll, *lr, *r) {
                    return Some((a, b, Some(c), false));
                }
            }
            let a = match *l {
                RExpr::Ident(s) | RExpr::Range(s, _, _) => s,
                _ => return None,
            };
            let b = match *r {
                RExpr::Ident(s) | RExpr::Range(s, _, _) => s,
                _ => return None,
            };
            Some((a, b, None, false))
        }
        RExpr::Sub(l, r) => {
            let a = match *l {
                RExpr::Ident(s) | RExpr::Range(s, _, _) => s,
                _ => return None,
            };
            let b = match *r {
                RExpr::Ident(s) | RExpr::Range(s, _, _) => s,
                _ => return None,
            };
            Some((a, b, None, true))
        }
        _ => None,
    }
}

/// G126: Vivado DSP inference threshold (UG902 v2020.1 Table 15, p.170).
/// "Multiplications which are >= 10 bits are implemented on a DSP48 macro
/// cell. Multiplication lower than this limit are implemented using LUTs."
/// A multiply is at least 10 bits when its wider operand is at least 10
/// bits, so DSP iff max(wa, wb) >= 10 and both operands below 10 go to LUTs.
const VIVADO_DSP_MIN_BITS: usize = 10;

/// Coverage: the single DSP-or-LUT decision (UG902 v2020.1 Table 15, p.170).
/// "Multiplications which are >= 10 bits are implemented on a DSP48 macro
/// cell. Multiplication lower than this limit are implemented using LUTs."
/// A multiply is at least 10 bits when its wider ELABORATED operand is at
/// least 10 bits, so DSP iff max(wa, wb) >= 10 and both operands below 10
/// go to LUTs. Every lowering site consults this one function: the
/// whole-RHS matcher below, the embedded-multiply splice, and the
/// flatten-cap exemption in lib.rs (through `whole_mul_form_eligible`).
/// The widths are elaborated widths, not source widths: a slice a[7:0] of
/// a 16-bit signal is 8 bits, a constant is its declared width, a concat
/// is the sum of its part widths.
fn mul_uses_dsp(wa: usize, wb: usize) -> bool {
    wa.max(wb) >= VIVADO_DSP_MIN_BITS
}

/// Elaborated width of a multiply operand: the width Vivado decides on.
/// Ident is the signal width; Range is the span; Bit is 1; Const is the
/// declared width; Concat is the sum of the part widths. None when a width
/// cannot be determined (unknown signal, out-of-range select).
fn mul_operand_width(e: &RExpr<'_>, wmap: &HashMap<&str, usize>) -> Option<usize> {
    match e {
        RExpr::Ident(s) => wmap.get(s).copied().filter(|w| *w > 0),
        RExpr::Range(s, lo, hi) => {
            let sw = wmap.get(s).copied()?;
            if *hi < *lo || *hi >= sw {
                return None;
            }
            Some(hi - lo + 1)
        }
        RExpr::Bit(s, i) => {
            let sw = wmap.get(s).copied()?;
            if *i >= sw {
                return None;
            }
            Some(1)
        }
        RExpr::Const { width, .. } => Some((*width).max(1)),
        RExpr::Concat(parts) => {
            let mut total = 0usize;
            for p in parts {
                total = total.checked_add(mul_operand_width(p, wmap)?)?;
            }
            if total == 0 || total > 32 {
                return None;
            }
            Some(total)
        }
        _ => None,
    }
}

/// True when every signal leaf of a multiply operand is a flat (depth 0)
/// signal, so `mul_operand_bits` cannot fail after the matcher accepted
/// the form. A depth>0 leaf is an unpacked-array word, which the LUT
/// lowering cannot wire by bit name.
fn mul_operand_flat(e: &RExpr<'_>, rtl: &Rtl) -> bool {
    match e {
        RExpr::Ident(s) | RExpr::Range(s, _, _) | RExpr::Bit(s, _) => {
            sig_depth(rtl, s) == 0
        }
        RExpr::Const { .. } => true,
        RExpr::Concat(parts) => parts.iter().all(|p| mul_operand_flat(p, rtl)),
        _ => false,
    }
}

/// The bit nets of a multiply operand, LSB first, materializing constant
/// operands as Lut6 const cells (one per bit). Concat parts are resolved
/// one by one and concatenated LSB-first (parts are MSB first, so the
/// last part holds bit 0). None when the operand cannot be resolved to
/// bit nets; the matcher guarantees this cannot happen for an accepted
/// form, so a None here is a hard stop, not a silent fallback.
fn mul_operand_bits(
    d: &mut Design,
    rtl: &Rtl,
    e: &RExpr<'_>,
    wmap: &HashMap<&str, usize>,
    prefix: &str,
) -> Option<Vec<String>> {
    match e {
        RExpr::Concat(parts) => {
            let mut bits: Vec<String> = Vec::new();
            for (k, p) in parts.iter().enumerate().rev() {
                let pw = mul_operand_width(p, wmap)?;
                let part_prefix = format!("{prefix}_p{k}");
                let part_bits = mul_operand_bits(d, rtl, p, wmap, &part_prefix)?;
                if part_bits.len() != pw {
                    return None;
                }
                bits.extend(part_bits);
            }
            Some(bits)
        }
        _ => {
            let w = mul_operand_width(e, wmap)?;
            extract_arith_operand_nets(d, rtl, prefix, e, w)
        }
    }
}

/// Signal-name bit nets, LSB first, for a whole-vector signal.
fn sig_bits(name: &str, width: usize) -> Vec<String> {
    let w = width.max(1);
    (0..w).map(|i| bit_name(name, w, i)).collect()
}

/// A whole-RHS multiply form the DSP machinery can lower exactly: bare
/// `a*b`, `a*b+c`, `a*b-c`, or `a0*b0+a1*b1`. The multiply operands are
/// arbitrary expressions (slice, bit, constant, concat); the addend `c`
/// of a MAC or sub must be a plain signal (or a slice starting at bit 0)
/// so the Carry4 add/sub emitters can wire it by name. Other `c` forms
/// fall back to the splice (the multiply itself still lowers) or the DSP
/// path. The width checks keep the LUT lowering exact without signedness
/// info: the low out_w bits of a product need only the low out_w bits of
/// the operands, and the LUT path computes the same unsigned product the
/// DSP sim model computes, so signedness is irrelevant here.
enum WholeMulForm<'a> {
    Bare {
        a: &'a RExpr<'a>,
        b: &'a RExpr<'a>,
        wa: usize,
        wb: usize,
        /// True when both multiply operands are plain DSP operands (a
        /// plain signal, or a range that covers the whole signal). A
        /// partial range, a constant, or a concat wires the wrong bits
        /// through the DSP emitter, so the form must lower to LUTs.
        ops_plain: bool,
    },
    Mac {
        a: &'a RExpr<'a>,
        b: &'a RExpr<'a>,
        wa: usize,
        wb: usize,
        c: &'a str,
        wc: usize,
        /// True when the addend is a plain signal, not a range. A range
        /// addend must not reach the DSP emitter: it connects the whole
        /// signal to the C pin instead of the slice (G128).
        c_plain: bool,
        /// True when both multiply operands are plain DSP operands (see
        /// `Bare`).
        ops_plain: bool,
    },
    Sub {
        a: &'a RExpr<'a>,
        b: &'a RExpr<'a>,
        wa: usize,
        wb: usize,
        c: &'a str,
        wc: usize,
    },
    SumProd {
        a0: &'a RExpr<'a>,
        b0: &'a RExpr<'a>,
        wa0: usize,
        wb0: usize,
        a1: &'a RExpr<'a>,
        b1: &'a RExpr<'a>,
        wa1: usize,
        wb1: usize,
        /// True when all four multiply operands are plain DSP operands
        /// (see `Bare`). A non-plain operand would be mis-wired by the
        /// cascaded-DSP step too, so the form must lower to LUTs.
        ops_plain: bool,
    },
    /// A data mux over a whole-RHS multiply form: `sel ? <form> : 0`
    /// (`taken` true) or `sel ? 0 : <form>` (`taken` false). The DSP
    /// emitter cannot wire the mux (it would drop the select), so this
    /// form is always inexact for DSP purposes and lowers to LUTs: the
    /// form to a temp bus, then a per-bit AND with the select (which
    /// is `sel ? bit : 0`, or `!sel ? bit : 0` when `taken` is false).
    /// The gate (`is_mac_rhs`) refuses Mux roots, so a wide form never
    /// reaches a DSP that would drop the select; the LUT emitter is
    /// exact for it. Without this arm the matcher returns None, the
    /// module caps on the mux-wrapped MAC itself, and the cap path
    /// drops the assignment instead of lowering it (G128 residual).
    Mux {
        sel: &'a RExpr<'a>,
        taken: bool,
        inner: Box<WholeMulForm<'a>>,
    },
}

impl<'a> WholeMulForm<'a> {
    /// True when any product in the form belongs on a DSP.
    fn uses_dsp(&self) -> bool {
        match self {
            WholeMulForm::Bare { wa, wb, .. } => mul_uses_dsp(*wa, *wb),
            WholeMulForm::Mac { wa, wb, .. } | WholeMulForm::Sub { wa, wb, .. } => {
                mul_uses_dsp(*wa, *wb)
            }
            WholeMulForm::SumProd {
                wa0, wb0, wa1, wb1, ..
            } => mul_uses_dsp(*wa0, *wb0) || mul_uses_dsp(*wa1, *wb1),
            WholeMulForm::Mux { inner, .. } => inner.uses_dsp(),
        }
    }

    /// True when the DSP emitter cannot wire this form exactly, so the
    /// form must lower to LUTs even when it is wide enough for a DSP
    /// (G128). `emit_mac27` wires one product plus one addend with
    /// ALUMODE add and connects operand *signal names*: it has no
    /// subtract, and a range operand wires the whole signal instead of
    /// the slice. The LUT emitter (`emit_whole_mul_form`) reads the
    /// actual operand bits, so it is exact for all of these. A plain
    /// SumProd is NOT inexact: the DSP pass cascades two DSPs for it
    /// (step 4), so it must stay on the DSP path in the main flow.
    fn dsp_inexact(&self) -> bool {
        match self {
            WholeMulForm::Bare { ops_plain, .. } => !*ops_plain,
            WholeMulForm::Mac {
                ops_plain, c_plain, ..
            } => !*ops_plain || !*c_plain,
            WholeMulForm::Sub { .. } => true,
            WholeMulForm::SumProd { ops_plain, .. } => !*ops_plain,
            // The DSP emitter cannot wire the mux at all (it would drop
            // the select), so a mux-wrapped form is always inexact for
            // DSP purposes and lowers to LUTs, whatever the inner form.
            WholeMulForm::Mux { .. } => true,
        }
    }
}

/// True when a multiply operand is one the DSP emitter wires exactly: a
/// plain signal, a range that covers the whole signal, or a single bit
/// of a 1-bit signal. A partial range, a constant, or a concat is not:
/// the emitter connects the operand's signal name (or nothing, for a
/// constant), so the wrong bits reach the DSP pins (G128). The LUT
/// emitter reads the actual operand bits, so it is exact for all of
/// these.
fn operand_dsp_plain(e: &RExpr<'_>, wmap: &HashMap<&str, usize>) -> bool {
    match e {
        RExpr::Ident(_) => true,
        RExpr::Range(s, lo, hi) => {
            *lo == 0 && wmap.get(s).copied().unwrap_or(0) == hi - lo + 1
        }
        RExpr::Bit(s, _) => wmap.get(s).copied().unwrap_or(0) == 1,
        _ => false,
    }
}

/// Match a whole-RHS multiply form. No size decision here: the caller
/// applies `mul_uses_dsp` (step 1 absorbs only when it is false for every
/// product; the flatten-cap exemption accepts any size, since a wide form
/// still lowers exactly through the DSP steps). Returns None for anything
/// else: mux-wrapped multiplies (handled by the splice), a `c` the
/// add/sub emitters cannot wire by name, an output wider than the product
/// (or `c`), and operands wider than the 16-bit array-multiplier limit.
fn match_whole_mul_form<'a>(
    rhs: &'a RExpr<'a>,
    rtl: &Rtl<'a>,
    wmap: &HashMap<&'a str, usize>,
    out_w: usize,
) -> Option<WholeMulForm<'a>> {
    fn c_signal<'a>(
        e: &'a RExpr<'a>,
        wmap: &HashMap<&'a str, usize>,
    ) -> Option<(&'a str, usize)> {
        match e {
            RExpr::Ident(s) => {
                let w = wmap.get(s).copied()?;
                if w > 0 {
                    Some((*s, w))
                } else {
                    None
                }
            }
            RExpr::Range(s, lo, hi) => {
                if *lo != 0 {
                    return None;
                }
                let sw = wmap.get(s).copied()?;
                if *hi >= sw {
                    return None;
                }
                Some((*s, hi - lo + 1))
            }
            _ => None,
        }
    }
    fn mul_widths<'a>(
        e: &'a RExpr<'a>,
        rtl: &Rtl<'a>,
        wmap: &HashMap<&'a str, usize>,
    ) -> Option<(&'a RExpr<'a>, &'a RExpr<'a>, usize, usize)> {
        if let RExpr::Mul(x, y) = e {
            if !mul_operand_flat(x, rtl) || !mul_operand_flat(y, rtl) {
                return None;
            }
            let wa = mul_operand_width(x, wmap)?;
            let wb = mul_operand_width(y, wmap)?;
            if wa == 0 || wb == 0 || wa > 16 || wb > 16 {
                return None;
            }
            Some((x, y, wa, wb))
        } else {
            None
        }
    }
    if out_w == 0 {
        return None;
    }
    match rhs {
        RExpr::Mul(..) => {
            let (a, b, wa, wb) = mul_widths(rhs, rtl, wmap)?;
            if out_w > wa + wb {
                return None;
            }
            Some(WholeMulForm::Bare {
                a,
                b,
                wa,
                wb,
                ops_plain: operand_dsp_plain(a, wmap) && operand_dsp_plain(b, wmap),
            })
        }
        RExpr::Add(l, r) => {
            if let (Some((a0, b0, wa0, wb0)), Some((a1, b1, wa1, wb1))) = (
                mul_widths(l, rtl, wmap),
                mul_widths(r, rtl, wmap),
            ) {
                if out_w > wa0 + wb0 || out_w > wa1 + wb1 {
                    return None;
                }
                return Some(WholeMulForm::SumProd {
                    a0,
                    b0,
                    wa0,
                    wb0,
                    a1,
                    b1,
                    wa1,
                    wb1,
                    ops_plain: operand_dsp_plain(a0, wmap)
                        && operand_dsp_plain(b0, wmap)
                        && operand_dsp_plain(a1, wmap)
                        && operand_dsp_plain(b1, wmap),
                });
            }
            let (m, c_e) = if matches!(*l, RExpr::Mul(..)) {
                (l, r)
            } else if matches!(*r, RExpr::Mul(..)) {
                (r, l)
            } else {
                return None;
            };
            let (a, b, wa, wb) = mul_widths(m, rtl, wmap)?;
            let (c, wc) = c_signal(c_e, wmap)?;
            if out_w > wa + wb || out_w > wc {
                return None;
            }
            Some(WholeMulForm::Mac {
                a,
                b,
                wa,
                wb,
                c,
                wc,
                c_plain: matches!(c_e, RExpr::Ident(_)),
                ops_plain: operand_dsp_plain(a, wmap) && operand_dsp_plain(b, wmap),
            })
        }
        RExpr::Sub(l, r) => {
            let (a, b, wa, wb) = mul_widths(l, rtl, wmap)?;
            let (c, wc) = c_signal(r, wmap)?;
            if out_w > wa + wb || out_w > wc {
                return None;
            }
            Some(WholeMulForm::Sub { a, b, wa, wb, c, wc })
        }
        // G128 residual: a data mux over a whole-RHS multiply form,
        // `sel ? <form> : 0` (or the swapped `sel ? 0 : <form>`). One
        // arm must be Const 0 and the other a whole-mul form; the
        // select must be a 1-bit signal the emitter can wire by name.
        // Without this arm the module caps on the mux-wrapped MAC
        // itself and the cap path drops the assignment instead of
        // lowering it.
        RExpr::Mux(sel, taken, untaken) => {
            let is_zero = |e: &RExpr<'_>| {
                matches!(e, RExpr::Const { val, .. } if *val == 0)
            };
            let (form_e, taken) = if is_zero(untaken) {
                (taken, true)
            } else if is_zero(taken) {
                (untaken, false)
            } else {
                return None;
            };
            let sel_net = mux_sel_net(sel, wmap);
            if sel_net.is_none() {
                return None;
            }
            let inner = match_whole_mul_form(form_e, rtl, wmap, out_w);
            let inner = inner?;
            Some(WholeMulForm::Mux {
                sel,
                taken,
                inner: Box::new(inner),
            })
        }
        _ => None,
    }
}

/// The net name for a 1-bit mux select the emitter can wire by name:
/// a 1-bit signal, or one bit of a wider signal. Anything else (a
/// computed select, a wide signal used as a boolean) is not a Mux form.
fn mux_sel_net(e: &RExpr<'_>, wmap: &HashMap<&str, usize>) -> Option<String> {
    match e {
        RExpr::Ident(s) => {
            if wmap.get(s).copied().unwrap_or(0) == 1 {
                Some(s.to_string())
            } else {
                None
            }
        }
        RExpr::Bit(s, i) => {
            let w = wmap.get(s).copied().unwrap_or(0);
            if *i < w {
                Some(bit_name(s, w, *i))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Emit a matched whole-RHS form as LUTs. `tag` is a unique prefix for
/// constant-operand cells (one prefix per lowered form). The matcher
/// guarantees every operand resolves to bit nets, so the false arms are
/// unreachable defense in depth; a false return leaves the assignment on
/// the DSP path.
fn emit_whole_mul_form(
    d: &mut Design,
    rtl: &Rtl,
    form: &WholeMulForm,
    wmap: &HashMap<&str, usize>,
    lhs: &str,
    out_w: usize,
    clk_opt: Option<&str>,
    tag: &str,
) -> bool {
    match form {
        WholeMulForm::Bare { a, b, .. } => {
            let Some(a_bits) = mul_operand_bits(d, rtl, a, wmap, &format!("{tag}_0"))
            else {
                return false;
            };
            let Some(b_bits) = mul_operand_bits(d, rtl, b, wmap, &format!("{tag}_1"))
            else {
                return false;
            };
            emit_carry4_array_multiplier(d, &a_bits, &b_bits, lhs, out_w, clk_opt);
            true
        }
        WholeMulForm::Mac { a, b, c, wc, .. } => {
            let Some(a_bits) = mul_operand_bits(d, rtl, a, wmap, &format!("{tag}_0"))
            else {
                return false;
            };
            let Some(b_bits) = mul_operand_bits(d, rtl, b, wmap, &format!("{tag}_1"))
            else {
                return false;
            };
            emit_small_mul_lut(d, &a_bits, &b_bits, Some((c, *wc)), lhs, out_w, clk_opt)
        }
        WholeMulForm::Sub { a, b, c, wc, .. } => {
            let Some(a_bits) = mul_operand_bits(d, rtl, a, wmap, &format!("{tag}_0"))
            else {
                return false;
            };
            let Some(b_bits) = mul_operand_bits(d, rtl, b, wmap, &format!("{tag}_1"))
            else {
                return false;
            };
            emit_small_sub_lut(d, &a_bits, &b_bits, c, *wc, lhs, out_w, clk_opt)
        }
        WholeMulForm::SumProd {
            a0, b0, a1, b1, ..
        } => {
            let Some(a0_bits) = mul_operand_bits(d, rtl, a0, wmap, &format!("{tag}_00"))
            else {
                return false;
            };
            let Some(b0_bits) = mul_operand_bits(d, rtl, b0, wmap, &format!("{tag}_01"))
            else {
                return false;
            };
            let Some(a1_bits) = mul_operand_bits(d, rtl, a1, wmap, &format!("{tag}_10"))
            else {
                return false;
            };
            let Some(b1_bits) = mul_operand_bits(d, rtl, b1, wmap, &format!("{tag}_11"))
            else {
                return false;
            };
            // Second product into temp nets, then the first product as a
            // MAC over the temp, using the same Carry4 machinery. A
            // clocked sum registers the sum once, like the DSP PREG.
            let tmp = format!("u_sop_{lhs}");
            emit_carry4_array_multiplier(d, &a1_bits, &b1_bits, &tmp, out_w, None);
            emit_small_mul_lut(
                d,
                &a0_bits,
                &b0_bits,
                Some((&tmp, out_w)),
                lhs,
                out_w,
                clk_opt,
            )
        }
        // G128 residual: a data mux over a whole-RHS multiply form. The
        // inner form goes to a temp bus (combinational, never
        // registered: the register, if any, is on the mux output below),
        // then each bit is ANDed with the select (`sel ? bit : 0`, or
        // `!sel ? bit : 0` when the form is the untaken arm). A clocked
        // (NBA) mux registers the mux output once, like the DSP PREG.
        WholeMulForm::Mux { sel, taken, inner } => {
            let Some(sel_net) = mux_sel_net(sel, wmap) else {
                return false;
            };
            let tmp = format!("u_mux_{lhs}");
            if !emit_whole_mul_form(d, rtl, inner, wmap, &tmp, out_w, None, tag) {
                return false;
            }
            // `sel ? bit : 0` is a 2-input AND; `sel ? 0 : bit` is
            // `!sel & bit` (init 0x4444...).
            let init: u64 = if *taken {
                0x8888_8888_8888_8888
            } else {
                0x4444_4444_4444_4444
            };
            for k in 0..out_w {
                let tnet = bit_name(&tmp, out_w, k);
                let cell = format!("u_mux_{lhs}_{k}");
                d.add_cell(&cell, CellKind::Lut6 { init });
                let _ = d.dont_touch(&cell);
                d.connect(&sel_net, &cell, "I0");
                d.connect(&tnet, &cell, "I1");
                match clk_opt {
                    None => {
                        d.connect(&bit_name(lhs, out_w, k), &cell, "O");
                    }
                    Some(clk) => {
                        let mnet = format!("u_muxm_{lhs}_{k}");
                        d.connect(&mnet, &cell, "O");
                        let ff = format!("u_mux_ff_{lhs}_{k}");
                        d.add_cell(&ff, CellKind::Hff);
                        d.connect(clk, &ff, "CLK");
                        d.connect(&mnet, &ff, "D");
                        d.connect(&bit_name(lhs, out_w, k), &ff, "Q");
                    }
                }
            }
            true
        }
    }
}

/// Signal-width map for a module, shared by the DSP pass, the splice,
/// and the flatten-cap exemption.
pub(crate) fn mul_wmap<'a>(rtl: &Rtl<'a>) -> HashMap<&'a str, usize> {
    let mut wmap: HashMap<&'a str, usize> = HashMap::new();
    for s in &rtl.signals {
        wmap.insert(s.name, s.width.max(1));
    }
    for (pn, _, pw) in &rtl.ports {
        wmap.entry(*pn).or_insert((*pw).max(1));
    }
    wmap
}

/// True when a combinational assign RHS is a whole-RHS multiply form the
/// DSP machinery lowers exactly, so `flatten_leftover_signal` must not
/// cap the module on it. Any size qualifies: a wide form still lowers
/// exactly through the DSP steps. Explicit `use_dsp = "no"` / `"logic"`
/// does not qualify, because that path only lowers a bare multiply.
pub(crate) fn whole_mul_form_eligible(
    rhs: &RExpr<'_>,
    rtl: &Rtl<'_>,
    wmap: &HashMap<&str, usize>,
    ug: &Ug901ModuleAttrs,
    lhs: &str,
    out_w: usize,
) -> bool {
    if matches!(
        ug.effective_for(lhs).use_dsp,
        Some(UseDspMode::No | UseDspMode::Logic)
    ) {
        return false;
    }
    let m = match_whole_mul_form(rhs, rtl, wmap, out_w);
    m.is_some()
}

/// Try to lower one NBA/assign RHS as a small whole-RHS multiply form in
/// a capped module, where the DSP pass never runs. Returns true when the
/// form was lowered to LUTs; false (wide form, explicit `use_dsp`, or no
/// match) means the caller keeps its existing cap-path behaviour. `tag`
/// is a unique prefix for constant-operand cells.
pub(crate) fn lower_small_whole_mul(
    d: &mut Design,
    rtl: &Rtl<'_>,
    wmap: &HashMap<&str, usize>,
    lhs: &str,
    rhs: &RExpr<'_>,
    ug: &Ug901ModuleAttrs,
    clk_opt: Option<&str>,
    tag: &str,
) -> bool {
    if !ug.effective_for(lhs).use_dsp.is_none() {
        return false;
    }
    let Some(&out_w) = wmap.get(lhs) else {
        return false;
    };
    let Some(form) = match_whole_mul_form(rhs, rtl, wmap, out_w) else {
        return false;
    };
    if form.uses_dsp() && !form.dsp_inexact() {
        return false;
    }
    emit_whole_mul_form(d, rtl, &form, wmap, lhs, out_w, clk_opt, tag)
}

/// G127: popcount / Hamming weight as a LUT compressor tree.
///
/// A popcount form is a pure Add tree whose leaves are all 1-bit terms
/// (bit selects, 1-bit idents, NOT/XOR/AND/OR of 1-bit terms, 0/1
/// constants, and zero-extended 1-bit concats such as `{5'b00000, a[i]}`).
/// Any sum of 1-bit terms is a population count, so the tree
/// is lowered as a Wallace tree of LUT6 full/half adders instead of the
/// serial carry-adder chain the generic lowering builds: a full adder is
/// two LUT6 (XOR3 for the sum, MAJ3 for the carry) and a half adder is
/// two LUT6 (XOR2, AND2), so popcount32 costs 26 full adders plus 5 half
/// adders, 62 LUTs and 0 Carry4, against Vivado's 53 LUTs (1.17x, inside
/// the 1.2x stop condition).
/// Compound leaves (the XOR of a Hamming form) fold into the first-level
/// full-adder LUTs by truth-table composition, so no separate XOR LUTs
/// are emitted. Returns the leaf terms in leaf order, or None when the
/// RHS is not a popcount form (a wider leaf, a Sub/Mul mixed in, or
/// fewer than 3 leaves: a 1- or 2-bit sum is cheaper as a plain add).
pub(crate) fn match_popcount_form<'a>(
    rhs: &'a RExpr<'a>,
    rtl: &Rtl<'a>,
    wmap: &HashMap<&'a str, usize>,
) -> Option<Vec<&'a RExpr<'a>>> {
    // A 1-bit term: Bit, a width-1 Range, a width-1 Ident, a 0/1 Const,
    // or Not/Xor/And/Or built only from 1-bit terms. Also a Concat
    // whose value is provably 0 or 1: every part above the LSB is a
    // zero constant and the LSB part is a 1-bit term of width 1 (the
    // VHDL explicit-sum popcount form is `{5'b00000, a[i]}`).
    fn is_one_bit_term(e: &RExpr<'_>, rtl: &Rtl<'_>, wmap: &HashMap<&str, usize>) -> bool {
        let mut stack: Vec<&RExpr<'_>> = vec![e];
        while let Some(n) = stack.pop() {
            match n {
                RExpr::Bit(_, _) => {}
                RExpr::Range(_, lo, hi) => {
                    if hi - lo + 1 != 1 {
                        return false;
                    }
                }
                RExpr::Ident(s) => {
                    if wmap.get(s).copied().unwrap_or_else(|| sig_width(rtl, s)) != 1 {
                        return false;
                    }
                }
                RExpr::Const { val, width, .. } => {
                    if *width != 1 || *val > 1 {
                        return false;
                    }
                }
                RExpr::Not(x) => stack.push(x),
                RExpr::Xor(a, b) | RExpr::And(a, b) | RExpr::Or(a, b) => {
                    stack.push(b);
                    stack.push(a);
                }
                RExpr::Concat(parts) => {
                    let Some((last, rest)) = parts.split_last() else {
                        return false;
                    };
                    for p in rest {
                        if !matches!(p, RExpr::Const { val: 0, .. }) {
                            return false;
                        }
                    }
                    match last {
                        RExpr::Bit(_, _) => {}
                        RExpr::Range(_, lo, hi) => {
                            if hi - lo + 1 != 1 {
                                return false;
                            }
                        }
                        RExpr::Ident(s) => {
                            if wmap.get(s).copied().unwrap_or_else(|| sig_width(rtl, s)) != 1 {
                                return false;
                            }
                        }
                        RExpr::Const { val, width, .. } => {
                            if *width != 1 || *val > 1 {
                                return false;
                            }
                        }
                        RExpr::Not(x) => stack.push(x),
                        RExpr::Xor(a, b) | RExpr::And(a, b) | RExpr::Or(a, b) => {
                            stack.push(b);
                            stack.push(a);
                        }
                        _ => return false,
                    }
                }
                _ => return false,
            }
        }
        true
    }
    let mut leaves: Vec<&'a RExpr<'a>> = Vec::new();
    let mut stack: Vec<&'a RExpr<'a>> = vec![rhs];
    while let Some(n) = stack.pop() {
        match n {
            RExpr::Add(a, b) => {
                stack.push(b);
                stack.push(a);
            }
            leaf => {
                if !is_one_bit_term(leaf, rtl, wmap) {
                    return None;
                }
                leaves.push(leaf);
            }
        }
    }
    if leaves.len() < 3 {
        return None;
    }
    Some(leaves)
}

/// G127: the flatten-cap exemption for popcount forms, mirroring
/// `whole_mul_form_eligible`: a module whose only nested arith is a
/// popcount sum must not be dropped by the cap before the popcount pass
/// runs. No `use_dsp` gate applies: popcount never uses a DSP.
pub(crate) fn popcount_form_eligible(
    rhs: &RExpr<'_>,
    rtl: &Rtl<'_>,
    wmap: &HashMap<&str, usize>,
) -> bool {
    match_popcount_form(rhs, rtl, wmap).is_some()
}

/// Try to lower one NBA/assign RHS as a popcount LUT tree in a capped
/// module, where the popcount pass never runs. Returns true when the form
/// was lowered; false means the caller keeps its existing cap-path
/// behaviour. Mirrors `lower_small_whole_mul`.
pub(crate) fn lower_popcount(
    d: &mut Design,
    rtl: &Rtl<'_>,
    wmap: &HashMap<&str, usize>,
    lhs: &str,
    rhs: &RExpr<'_>,
    clk_opt: Option<&str>,
    tag: &str,
) -> bool {
    let Some(&out_w) = wmap.get(lhs) else {
        return false;
    };
    let Some(leaves) = match_popcount_form(rhs, rtl, wmap) else {
        return false;
    };
    emit_popcount_lut_tree(d, rtl, &leaves, lhs, out_w, clk_opt, tag)
}

/// A Boolean value as a LUT6 truth table over at most 6 input nets.
/// `init` holds the 2^m table for the m inputs (input j is address bit
/// j); the emitter replicates it across the unused LUT inputs.
#[derive(Clone, Debug)]
struct LutVal {
    init: u64,
    inputs: Vec<String>,
}

impl LutVal {
    fn net(name: &str) -> Self {
        LutVal {
            init: 0b10,
            inputs: vec![name.to_string()],
        }
    }
    fn const_val(v: bool) -> Self {
        LutVal {
            init: if v { u64::MAX } else { 0 },
            inputs: Vec::new(),
        }
    }
    /// Evaluate this value under an assignment of its inputs.
    fn eval(&self, assign: &[bool]) -> bool {
        let mut addr = 0usize;
        for (j, v) in assign.iter().enumerate() {
            if *v {
                addr |= 1 << j;
            }
        }
        (self.init >> addr) & 1 == 1
    }
}

/// Compose a k-input Boolean function `g` (given as its 2^k table) over
/// LutVals. Returns None when the union of inputs exceeds 6, in which
/// case the caller must materialize an input to a net first.
fn compose_lutvals(g_init: u64, vals: &[LutVal]) -> Option<LutVal> {
    let mut union: Vec<String> = Vec::new();
    for v in vals {
        for inp in &v.inputs {
            if !union.contains(inp) {
                union.push(inp.clone());
            }
        }
    }
    if union.len() > 6 {
        return None;
    }
    let m = union.len();
    let mut table = 0u64;
    for addr in 0..(1usize << m) {
        let assign: Vec<bool> = (0..m).map(|j| (addr >> j) & 1 == 1).collect();
        let mut g_addr = 0usize;
        for (k, v) in vals.iter().enumerate() {
            let sub: Vec<bool> = v
                .inputs
                .iter()
                .map(|inp| {
                    let j = union.iter().position(|u| u == inp).unwrap();
                    assign[j]
                })
                .collect();
            if v.eval(&sub) {
                g_addr |= 1 << k;
            }
        }
        if (g_init >> g_addr) & 1 == 1 {
            table |= 1 << addr;
        }
    }
    Some(LutVal {
        init: table,
        inputs: union,
    })
}

/// One compressor step in the planned tree. The sum goes to the step's
/// weight, the carry to the weight above it.
struct PcStep {
    sum_in: LutVal,
    carry_in: LutVal,
    sum_net: String,
    carry_net: String,
}

/// Plan the Wallace reduction of `leaves` (all weight 0) to one value
/// per weight. Returns the steps in emission order plus, per output
/// weight, the net holding the final value there. Reduction is greedy
/// per round, lowest weight first: triples become full adders, pairs
/// become half adders only when no carry can arrive from the weight
/// below in a later round (otherwise the pair waits for the carry and
/// becomes a full adder, which is one LUT cheaper than two half
/// adders).
fn plan_popcount_tree(leaves: Vec<LutVal>, tag: &str) -> (Vec<PcStep>, Vec<String>) {
    let mut cols: Vec<Vec<LutVal>> = vec![leaves];
    let mut steps: Vec<PcStep> = Vec::new();
    let mut seq = 0usize;
    loop {
        // Extend columns so a carry into a new top weight has a home.
        if cols.len() < 33 {
            cols.resize(33, Vec::new());
        }
        let any_over = cols.iter().any(|c| c.len() > 1);
        if !any_over {
            break;
        }
        // One round: reduce every column, lowest weight first, so a
        // carry produced below is visible when the column above is
        // decided in the same round.
        let mut round_carry_below = false;
        for w in 0..cols.len() {
            let mut produced_carry = false;
            while cols[w].len() >= 3 {
                let z = cols[w].pop().unwrap();
                let y = cols[w].pop().unwrap();
                let x = cols[w].pop().unwrap();
                seq += 1;
                let sum_net = format!("n_pc_{tag}_s{w}_{seq}");
                let carry_net = format!("n_pc_{tag}_c{w}_{seq}");
                // Three inputs of at most 2 distinct nets each (leaves
                // are materialized to at most 2 inputs before planning,
                // compressor outputs are plain nets), so the union never
                // exceeds one LUT6. A failure here is a bug, not a form
                // to silently miscompile.
                let sum_in = compose_lutvals(0x96, &[x.clone(), y.clone(), z.clone()])
                    .expect("G127: popcount full-adder inputs exceed one LUT6");
                let carry_in = compose_lutvals(0xE8, &[x, y, z])
                    .expect("G127: popcount full-adder inputs exceed one LUT6");
                steps.push(PcStep {
                    sum_in,
                    carry_in,
                    sum_net: sum_net.clone(),
                    carry_net: carry_net.clone(),
                });
                cols[w].push(LutVal::net(&sum_net));
                if w + 1 >= cols.len() {
                    cols.push(Vec::new());
                }
                cols[w + 1].push(LutVal::net(&carry_net));
                produced_carry = true;
            }
            if cols[w].len() == 2 {
                // Half-adder the pair only when no carry can arrive from
                // below in a later round. A carry arrives exactly when
                // the column below still holds 2 bits (it will be
                // reduced next round) or produced one this round.
                let below_pending = round_carry_below || (w > 0 && cols[w - 1].len() >= 2);
                if !below_pending {
                    let y = cols[w].pop().unwrap();
                    let x = cols[w].pop().unwrap();
                    seq += 1;
                    let sum_net = format!("n_pc_{tag}_s{w}_{seq}");
                    let carry_net = format!("n_pc_{tag}_c{w}_{seq}");
                    let sum_in = compose_lutvals(0x6, &[x.clone(), y.clone()])
                        .expect("G127: popcount half-adder inputs exceed one LUT6");
                    let carry_in = compose_lutvals(0x8, &[x, y])
                        .expect("G127: popcount half-adder inputs exceed one LUT6");
                    steps.push(PcStep {
                        sum_in,
                        carry_in,
                        sum_net: sum_net.clone(),
                        carry_net: carry_net.clone(),
                    });
                    cols[w].push(LutVal::net(&sum_net));
                    if w + 1 >= cols.len() {
                        cols.push(Vec::new());
                    }
                    cols[w + 1].push(LutVal::net(&carry_net));
                    produced_carry = true;
                }
            }
            round_carry_below = produced_carry;
        }
    }
    let mut finals: Vec<String> = Vec::new();
    for col in &cols {
        if let Some(v) = col.first() {
            // A final value is a plain net (leaves and compressor
            // outputs are all materialized to nets).
            finals.push(v.inputs.first().cloned().unwrap_or_default());
        } else {
            finals.push(String::new());
        }
    }
    // Trim trailing empty weights; the caller only reads 0..out_w.
    while finals.last().map(|s| s.is_empty()).unwrap_or(false) {
        finals.pop();
    }
    (steps, finals)
}

/// Materialize one LutVal as a LUT6 cell driving `out`. The table is
/// replicated across the unused inputs, so unconnected LUT inputs are
/// don't-cares.
fn emit_lutval(d: &mut Design, cell: &str, out: &str, v: &LutVal) {
    let m = v.inputs.len();
    let mask = if m >= 6 {
        u64::MAX
    } else {
        (1u64 << (1usize << m)) - 1
    };
    let table = v.init & mask;
    let mut init = 0u64;
    for addr in 0..64usize {
        if (table >> (addr & ((1usize << m) - 1))) & 1 == 1 {
            init |= 1 << addr;
        }
    }
    d.add_cell(cell, CellKind::Lut6 { init });
    let _ = d.dont_touch(cell);
    for (j, inp) in v.inputs.iter().enumerate() {
        d.connect(inp, cell, &format!("I{j}"));
    }
    d.connect(out, cell, "O");
}

/// Turn one popcount leaf term into a LutVal: a plain net for bit
/// selects and 1-bit idents, a composed table for NOT/XOR/AND/OR of
/// 1-bit terms, a constant for 0/1. Returns None for a term the matcher
/// should have rejected.
fn popcount_leaf_val(rtl: &Rtl<'_>, e: &RExpr<'_>) -> Option<LutVal> {
    match e {
        RExpr::Bit(name, b) => Some(LutVal::net(&bit_name(name, sig_width(rtl, name), *b))),
        RExpr::Range(name, lo, hi) => {
            if hi - lo + 1 != 1 {
                return None;
            }
            Some(LutVal::net(&bit_name(name, sig_width(rtl, name), *lo)))
        }
        RExpr::Ident(s) => Some(LutVal::net(s)),
        RExpr::Const { val, width, .. } => {
            if *width == 1 && *val <= 1 {
                Some(LutVal::const_val(*val == 1))
            } else {
                None
            }
        }
        RExpr::Not(x) => {
            let inner = popcount_leaf_val(rtl, x)?;
            compose_lutvals(0x1, &[inner])
        }
        RExpr::Xor(a, b) => {
            let va = popcount_leaf_val(rtl, a)?;
            let vb = popcount_leaf_val(rtl, b)?;
            compose_lutvals(0x6, &[va, vb])
        }
        RExpr::And(a, b) => {
            let va = popcount_leaf_val(rtl, a)?;
            let vb = popcount_leaf_val(rtl, b)?;
            compose_lutvals(0x8, &[va, vb])
        }
        RExpr::Or(a, b) => {
            let va = popcount_leaf_val(rtl, a)?;
            let vb = popcount_leaf_val(rtl, b)?;
            compose_lutvals(0xE, &[va, vb])
        }
        // A zero-extended 1-bit term: the matcher already verified every
        // part above the LSB is a zero constant, so the value is the LSB
        // part's value.
        RExpr::Concat(parts) => {
            let last = parts.last()?;
            popcount_leaf_val(rtl, last)
        }
        _ => None,
    }
}

/// G127: emit a popcount form as a LUT compressor tree. `leaves` are the
/// 1-bit terms from `match_popcount_form`, `out_w` the LHS width. When
/// `clk_opt` is set the tree outputs are registered into HFFs driving
/// `lhs` (NBA case); otherwise the final compressor LUTs drive the
/// `lhs` bit nets directly (assign case). Returns false when a leaf
/// could not be materialized, in which case the caller must leave the
/// assignment on its existing path.
fn emit_popcount_lut_tree(
    d: &mut Design,
    rtl: &Rtl<'_>,
    leaves: &[&RExpr<'_>],
    lhs: &str,
    out_w: usize,
    clk_opt: Option<&str>,
    tag: &str,
) -> bool {
    let out_w = out_w.clamp(1, 32);
    let mut leaf_vals: Vec<LutVal> = Vec::with_capacity(leaves.len());
    for (k, leaf) in leaves.iter().enumerate() {
        let Some(v) = popcount_leaf_val(rtl, leaf) else {
            return false;
        };
        // A nested compound leaf (XOR of XORs) can span more than 2
        // nets; materialize it to a net first so every compressor input
        // spans at most 2 nets and three of them always fit one LUT6.
        if v.inputs.len() > 2 {
            let net = format!("n_pc_{tag}_leaf{k}");
            emit_lutval(d, &format!("u_pc_{tag}_leaf{k}"), &net, &v);
            leaf_vals.push(LutVal::net(&net));
        } else {
            leaf_vals.push(v);
        }
    }
    let (steps, finals) = plan_popcount_tree(leaf_vals, tag);
    // The final value at each output weight is the O of one compressor
    // LUT (or, rarely, a leaf net): that LUT drives the lhs bit net
    // directly in the combinational case, or an HFF in the clocked case.
    let mut final_step: HashMap<String, usize> = HashMap::new();
    for (i, net) in finals.iter().enumerate().take(out_w) {
        if !net.is_empty() {
            final_step.insert(net.clone(), i);
        }
    }
    for (si, step) in steps.iter().enumerate() {
        let sum_out = match final_step.get(&step.sum_net) {
            Some(&w) if clk_opt.is_none() => bit_name(lhs, out_w, w),
            _ => step.sum_net.clone(),
        };
        let carry_out = match final_step.get(&step.carry_net) {
            Some(&w) if clk_opt.is_none() => bit_name(lhs, out_w, w),
            _ => step.carry_net.clone(),
        };
        emit_lutval(
            d,
            &format!("u_pc_{tag}_sum{si}"),
            &sum_out,
            &step.sum_in,
        );
        emit_lutval(
            d,
            &format!("u_pc_{tag}_cry{si}"),
            &carry_out,
            &step.carry_in,
        );
    }
    if let Some(clk) = clk_opt {
        for w in 0..out_w {
            let Some(net) = finals.get(w).filter(|n| !n.is_empty()) else {
                continue;
            };
            let qnet = bit_name(lhs, out_w, w);
            if *net == qnet {
                continue;
            }
            let ff = format!("u_pc_{tag}_ff{w}");
            d.add_cell(&ff, CellKind::Hff);
            d.connect(clk, &ff, "CLK");
            d.connect(net, &ff, "D");
            d.connect(&qnet, &ff, "Q");
        }
    } else {
        // A final value that is a leaf net (no compressor produced it)
        // still needs a driver: a BUF LUT. This does not happen for a
        // matched popcount (every weight is reduced), but stay total.
        for w in 0..out_w {
            let Some(net) = finals.get(w).filter(|n| !n.is_empty()) else {
                continue;
            };
            let qnet = bit_name(lhs, out_w, w);
            if *net == qnet {
                continue;
            }
            let produced = steps
                .iter()
                .any(|s| s.sum_net == *net || s.carry_net == *net);
            if !produced {
                emit_lutval(
                    d,
                    &format!("u_pc_{tag}_buf{w}"),
                    &qnet,
                    &LutVal::net(net),
                );
            }
        }
    }
    true
}

/// G127: the single popcount decision point. Scans the module's assigns
/// and NBAs for whole-RHS popcount forms, emits each as a LUT
/// compressor tree, and removes the consumed entries so no later stage
/// re-lowers them. Returns the number of forms lowered.
pub(crate) fn apply_popcount_lut_pass<'a>(
    rtl: &mut Rtl<'a>,
    d: &mut Design,
    clk: &str,
) -> usize {
    let wmap = mul_wmap(rtl);
    let mut lowered = 0usize;
    let mut tag = 0usize;
    let assigns = std::mem::take(&mut rtl.assigns);
    let mut keep_assigns = Vec::new();
    for (lhs, bit, rhs) in assigns {
        if bit.is_none() && sig_depth(rtl, lhs) == 0 {
            let out_w = wmap.get(lhs).copied().unwrap_or(1);
            if let Some(leaves) = match_popcount_form(&rhs, rtl, &wmap) {
                tag += 1;
                let t = format!("a{tag}");
                if emit_popcount_lut_tree(d, rtl, &leaves, lhs, out_w, None, &t) {
                    lowered += 1;
                    continue;
                }
            }
        }
        keep_assigns.push((lhs, bit, rhs));
    }
    rtl.assigns = keep_assigns;
    let nbas = std::mem::take(&mut rtl.nbas);
    let mut keep_nbas = Vec::new();
    for (lhs, bit, rhs) in nbas {
        if bit.is_none() && sig_depth(rtl, lhs) == 0 {
            let out_w = wmap.get(lhs).copied().unwrap_or(1);
            if let Some(leaves) = match_popcount_form(&rhs, rtl, &wmap) {
                tag += 1;
                let t = format!("n{tag}");
                if emit_popcount_lut_tree(d, rtl, &leaves, lhs, out_w, Some(clk), &t) {
                    lowered += 1;
                    continue;
                }
            }
        }
        keep_nbas.push((lhs, bit, rhs));
    }
    rtl.nbas = keep_nbas;
    lowered
}

/// G126: Carry4-based array multiplier for small unsigned products, the low
/// `out_w` bits of `a * b` (requires `out_w <= wa + wb`). The operands are
/// bit nets, LSB first, so slices, constants, and concats lower without a
/// temp signal: row 0 is one AND LUT per partial-product bit; each later
/// row adds its partial-product row into the running sum with one S LUT
/// per bit (the AND folded into the carry-chain S input,
/// `S = sum ^ (a & b)`) and Carry4 cells for the carry. Cost is one LUT
/// per partial-product bit: an 8x8 multiply is 64 LUTs plus 14 Carry4
/// cells, matching Vivado's 61-71 LUTs for an 8x8 LUT multiplier, where
/// the LUT6-only array multiplier needs 128 LUTs. When `clk_opt` is set,
/// the product bits are registered into HFFs driving `lhs` (NBA case);
/// otherwise the product bits drive `lhs` directly (assign case).
fn emit_carry4_array_multiplier(
    d: &mut Design,
    a_bits: &[String],
    b_bits: &[String],
    lhs: &str,
    out_w: usize,
    clk_opt: Option<&str>,
) {
    const AND2_INIT: u64 = 0x8888_8888_8888_8888;
    let wa = a_bits.len().max(1).min(16);
    let wb = b_bits.len().max(1).min(16);
    if a_bits.is_empty() || b_bits.is_empty() {
        return;
    }
    let out_w = out_w.max(1).min(32);
    let s_init = lut6_from_i012(|s, a, b| s ^ (a & b));
    let last_row = wb.min(out_w).saturating_sub(1);
    let mut prod_nets: Vec<String> = Vec::with_capacity(out_w);
    // row_sums[t] is the running-sum net at column (j - 1) + t before row j
    // is processed (row 0 builds it; later rows rebuild it each iteration).
    let mut row_sums: Vec<String> = Vec::with_capacity(wa + 1);
    for j in 0..wb {
        let nbits = wa.min(out_w.saturating_sub(j));
        if nbits == 0 {
            break;
        }
        let is_last = j == last_row;
        if j == 0 {
            let b0 = b_bits[0].clone();
            for i in 0..nbits {
                let ai = a_bits[i].clone();
                let snet = if clk_opt.is_none() && (i == 0 || is_last) {
                    bit_name(lhs, out_w, i)
                } else {
                    format!("u_cmul_{lhs}_r0_{i}")
                };
                let cell = format!("u_cmul_pp_{lhs}_0_{i}");
                d.add_cell(&cell, CellKind::Lut6 { init: AND2_INIT });
                let _ = d.dont_touch(&cell);
                d.connect(&ai, &cell, "I0");
                d.connect(&b0, &cell, "I1");
                d.connect(&snet, &cell, "O");
                row_sums.push(snet.clone());
                if i == 0 {
                    prod_nets.push(snet);
                }
            }
            continue;
        }
        // Rows 1..wb: add the partial-product row into the running sum.
        let bj = b_bits[j].clone();
        // S LUTs: S[t] = row_sums[t+1] ^ (a[t] & b[j]).
        let mut s_nets: Vec<String> = Vec::with_capacity(nbits);
        for t in 0..nbits {
            let ai = a_bits[t].clone();
            let snet = format!("n_cmul_{lhs}_s{j}_{t}");
            let scell = format!("u_cmul_sum_{lhs}_{j}_{t}");
            d.add_cell(&scell, CellKind::Lut6 { init: s_init });
            let _ = d.dont_touch(&scell);
            if let Some(acc) = row_sums.get(t + 1) {
                d.connect(acc, &scell, "I0");
            }
            d.connect(&ai, &scell, "I1");
            d.connect(&bj, &scell, "I2");
            d.connect(&snet, &scell, "O");
            s_nets.push(snet);
        }
        // Carry-out of this row, if its column is still inside the output.
        let cout_opt: Option<String> = if j + nbits < out_w {
            Some(if clk_opt.is_none() && is_last {
                bit_name(lhs, out_w, j + nbits)
            } else {
                format!("n_cmul_{lhs}_cout{j}")
            })
        } else {
            None
        };
        // Carry4 chain over the nbits sum bits.
        let mut next_row: Vec<String> = Vec::with_capacity(nbits + 1);
        let mut carry_in: Option<String> = None;
        let n_chunks = (nbits + 3) / 4;
        for chunk in 0..n_chunks {
            let base = chunk * 4;
            let cell = format!("u_cmul_c4_{lhs}_{j}_{chunk}");
            d.add_cell(&cell, CellKind::Carry4);
            if let Some(ci_net) = &carry_in {
                d.connect(ci_net, &cell, "CI");
            }
            for i in 0..4 {
                let t = base + i;
                if t >= nbits {
                    break;
                }
                let col = j + t;
                if let Some(acc) = row_sums.get(t + 1) {
                    d.connect(acc, &cell, &format!("DI{i}"));
                }
                d.connect(&s_nets[t], &cell, &format!("S{i}"));
                let onet = if clk_opt.is_none() && (t == 0 || is_last) {
                    bit_name(lhs, out_w, col)
                } else {
                    format!("n_cmul_{lhs}_o{j}_{t}")
                };
                d.connect(&onet, &cell, &format!("O{i}"));
                next_row.push(onet.clone());
                if t == 0 {
                    prod_nets.push(onet);
                }
            }
            if chunk + 1 == n_chunks {
                // Last chunk: the carry-out is CO of the last used slot.
                if let Some(cout) = &cout_opt {
                    let co_pin = format!("CO{}", (nbits - 1) % 4);
                    d.connect(cout, &cell, &co_pin);
                }
            } else {
                let co_net = format!("n_cmul_{lhs}_co{j}_{chunk}");
                d.connect(&co_net, &cell, "CO3");
                carry_in = Some(co_net);
            }
        }
        if let Some(cout) = cout_opt {
            next_row.push(cout);
        }
        row_sums = next_row;
    }
    // Tail (registered case only): the remaining running-sum bits are the
    // high product bits. In the combinational case they were connected
    // directly to `lhs` by the last row.
    if clk_opt.is_some() {
        for (t, net) in row_sums.iter().enumerate().skip(1) {
            let col = last_row + t;
            if col < out_w {
                prod_nets.push(net.clone());
            }
        }
    }
    if let Some(clk) = clk_opt {
        for (k, pnet) in prod_nets.iter().take(out_w).enumerate() {
            let qnet = bit_name(lhs, out_w, k);
            let ff = format!("u_cmul_ff_{lhs}_{k}");
            d.add_cell(&ff, CellKind::Hff);
            d.connect(clk, &ff, "CLK");
            d.connect(pnet, &ff, "D");
            d.connect(&qnet, &ff, "Q");
        }
    }
}

/// G126: emit a small multiply (or multiply-accumulate) as LUTs.
/// Bare multiply: a Carry4 array multiplier. Multiply-accumulate: the
/// product into temp nets, then a Carry4 add of `c`. A clocked (NBA) MAC
/// registers the sum once, so it stays a single register stage like the
/// DSP PREG it replaces. Returns false if the add could not be emitted,
/// in which case the caller must leave the assignment on the DSP path.
fn emit_small_mul_lut(
    d: &mut Design,
    a_bits: &[String],
    b_bits: &[String],
    c_opt: Option<(&str, usize)>,
    lhs: &str,
    out_w: usize,
    clk_opt: Option<&str>,
) -> bool {
    match c_opt {
        None => {
            emit_carry4_array_multiplier(d, a_bits, b_bits, lhs, out_w, clk_opt);
            true
        }
        Some((c, wc)) => {
            let tmp_prod = format!("u_macl_{lhs}");
            emit_carry4_array_multiplier(d, a_bits, b_bits, &tmp_prod, out_w, None);
            match clk_opt {
                None => emit_carry4_add_buses(d, lhs, out_w, &tmp_prod, out_w, c, wc),
                Some(clk) => {
                    let tmp_sum = format!("u_macs_{lhs}");
                    if !emit_carry4_add_buses(d, &tmp_sum, out_w, &tmp_prod, out_w, c, wc) {
                        return false;
                    }
                    for k in 0..out_w {
                        let ff = format!("u_macl_ff_{lhs}_{k}");
                        d.add_cell(&ff, CellKind::Hff);
                        d.connect(clk, &ff, "CLK");
                        d.connect(&bit_name(&tmp_sum, out_w, k), &ff, "D");
                        d.connect(&bit_name(lhs, out_w, k), &ff, "Q");
                    }
                    true
                }
            }
        }
    }
}

/// Coverage: emit a small multiply-subtract (`a * b - c`) as LUTs, the
/// mirror of `emit_small_mul_lut`: the product into temp nets, then a
/// Carry4 subtract of `c` (S = XNOR, CYINIT = 1). A clocked (NBA) sub
/// registers the difference once, like the DSP PREG it replaces.
/// Returns false if the subtract could not be emitted, in which case the
/// caller must leave the assignment on the DSP path.
fn emit_small_sub_lut(
    d: &mut Design,
    a_bits: &[String],
    b_bits: &[String],
    c: &str,
    wc: usize,
    lhs: &str,
    out_w: usize,
    clk_opt: Option<&str>,
) -> bool {
    let tmp_prod = format!("u_macl_{lhs}");
    emit_carry4_array_multiplier(d, a_bits, b_bits, &tmp_prod, out_w, None);
    match clk_opt {
        None => emit_carry4_sub_buses(d, lhs, out_w, &tmp_prod, out_w, c, wc),
        Some(clk) => {
            let tmp_diff = format!("u_macs_{lhs}");
            if !emit_carry4_sub_buses(d, &tmp_diff, out_w, &tmp_prod, out_w, c, wc) {
                return false;
            }
            for k in 0..out_w {
                let ff = format!("u_macl_ff_{lhs}_{k}");
                d.add_cell(&ff, CellKind::Hff);
                d.connect(clk, &ff, "CLK");
                d.connect(&bit_name(&tmp_diff, out_w, k), &ff, "D");
                d.connect(&bit_name(lhs, out_w, k), &ff, "Q");
            }
            true
        }
    }
}

/// Per-module state for the step-1c splice: one shared temp per unique
/// multiply (`mul_cache`) and per unique embedded add (`add_cache`),
/// with a counter each for temp naming. Bundled so the splice helpers
/// stay under clippy's argument limit.
struct SpliceState<'a> {
    arena: &'a Bump,
    mul_cache: HashMap<String, (&'a str, usize)>,
    mul_counter: usize,
    add_cache: HashMap<String, (&'a str, usize)>,
    add_counter: usize,
}

impl<'a> SpliceState<'a> {
    fn new(arena: &'a Bump) -> Self {
        Self {
            arena,
            mul_cache: HashMap::new(),
            mul_counter: 0,
            add_cache: HashMap::new(),
            add_counter: 0,
        }
    }
}

/// Try to lower one multiply node to a shared temp product. Returns the
/// temp signal name on success, None when the multiply stays for the DSP
/// steps (wide operands, unresolvable widths, non-flat operands, or a
/// bit-resolution failure, which the checks above make unreachable).
fn try_splice_mul<'a>(
    a: &RExpr<'a>,
    b: &RExpr<'a>,
    d: &mut Design,
    rtl: &mut Rtl<'a>,
    wmap: &mut HashMap<&'a str, usize>,
    state: &mut SpliceState<'a>,
) -> Option<&'a str> {
    if !mul_operand_flat(a, rtl) || !mul_operand_flat(b, rtl) {
        return None;
    }
    let wa = mul_operand_width(a, wmap)?;
    let wb = mul_operand_width(b, wmap)?;
    if wa == 0 || wb == 0 || wa > 16 || wb > 16 {
        return None;
    }
    if mul_uses_dsp(wa, wb) {
        return None;
    }
    let key = format!("{a:?}|{b:?}");
    if let Some(&(temp, _)) = state.mul_cache.get(&key) {
        return Some(temp);
    }
    let n = state.mul_counter + 1;
    let a_bits = mul_operand_bits(d, rtl, a, wmap, &format!("mul_u{n}_a"))?;
    let b_bits = mul_operand_bits(d, rtl, b, wmap, &format!("mul_u{n}_b"))?;
    state.mul_counter = n;
    let temp: &'a str = state.arena.alloc_str(&format!("u_mul_{n}"));
    let prod_w = wa + wb;
    emit_carry4_array_multiplier(d, &a_bits, &b_bits, temp, prod_w, None);
    rtl.signals.push(Signal {
        name: temp,
        width: prod_w,
        depth: 0,
        keep: false,
        mark_debug: false,
        force_bram: false,
    });
    wmap.insert(temp, prod_w);
    state.mul_cache.insert(key, (temp, prod_w));
    Some(temp)
}

/// G128: try to lower one embedded whole-vector add to a shared temp sum.
/// Mirrors `try_splice_mul`: the enable-wrapped MAC flattens to one NBA
/// per bit of `c`, each containing the same `Add(c, Mul(a, b))`; after the
/// multiply is spliced the Add is left behind and the NBA loop bit-blasts
/// it (172 LUTs for 16 bits) because no Carry4 helper ever sees it. A
/// temp sum emitted once via `emit_carry4_add_buses` lets the per-bit
/// NBAs mux the sum bits instead. Returns the temp signal name on
/// success, None when the add stays for the generic lowering (non-bus
/// operands, a width the ripple cannot cover, or a temp whose high bits
/// the ripple would leave undriven).
fn try_splice_add<'a>(
    a: &RExpr<'a>,
    b: &RExpr<'a>,
    d: &mut Design,
    rtl: &mut Rtl<'a>,
    wmap: &mut HashMap<&'a str, usize>,
    state: &mut SpliceState<'a>,
    out_w: usize,
) -> Option<&'a str> {
    // Only plain buses: Ident, or a low-anchored Range whose bits are the
    // signal's low bits. A Const operand is a different lowering (const
    // add); a Bit operand is 1 bit wide and never worth a ripple.
    fn bus_operand<'a>(
        e: &RExpr<'a>,
        rtl: &Rtl,
        wmap: &HashMap<&'a str, usize>,
    ) -> Option<(&'a str, usize)> {
        match e {
            RExpr::Ident(s) => {
                if sig_depth(rtl, s) != 0 {
                    return None;
                }
                let w = wmap.get(s).copied()?;
                if w == 0 {
                    None
                } else {
                    Some((*s, w))
                }
            }
            RExpr::Range(s, lo, hi) => {
                if *lo != 0 || sig_depth(rtl, s) != 0 {
                    return None;
                }
                let sw = wmap.get(s).copied()?;
                if *hi >= sw {
                    return None;
                }
                Some((*s, hi - lo + 1))
            }
            _ => None,
        }
    }
    let (mut a_name, mut wa) = bus_operand(a, rtl, wmap)?;
    let (mut b_name, mut wb) = bus_operand(b, rtl, wmap)?;
    if wa == 0 || wb == 0 || wa > RIPPLE_ADD_MAX || wb > RIPPLE_ADD_MAX || out_w == 0 {
        return None;
    }
    // The ripple drives exactly the low `out_w` sum bits. When both
    // operands are narrower than the result, the high sum bits (the
    // carry-out and the zeros above it) would have no driver, so leave
    // the add for the generic path.
    if wa.max(wb) < out_w {
        return None;
    }
    // Addition commutes: canonicalize the cache key by operand so the
    // same add written in either order shares one temp.
    let ka = format!("{a:?}");
    let kb = format!("{b:?}");
    let (first, second) = if ka <= kb { (ka, kb) } else { (kb, ka) };
    let key = format!("add|{first}|{second}|{out_w}");
    if let Some(&(temp, _)) = state.add_cache.get(&key) {
        return Some(temp);
    }
    // `emit_carry4_add_buses` only wires the second operand's bits where
    // the first has a bit, so put the wider bus first.
    if wa < wb {
        std::mem::swap(&mut a_name, &mut b_name);
        std::mem::swap(&mut wa, &mut wb);
    }
    let n = state.add_counter + 1;
    let temp: &'a str = state.arena.alloc_str(&format!("u_add_{n}"));
    if !emit_carry4_add_buses(d, temp, out_w, a_name, wa, b_name, wb) {
        return None;
    }
    state.add_counter = n;
    rtl.signals.push(Signal {
        name: temp,
        width: out_w,
        depth: 0,
        keep: false,
        mark_debug: false,
        force_bram: false,
    });
    wmap.insert(temp, out_w);
    state.add_cache.insert(key, (temp, out_w));
    Some(temp)
}

/// Coverage: rebuild an RHS with every small multiply replaced by an
/// Ident of a shared temp product. The temp is emitted once per unique
/// multiply (keyed by the rebuilt operands) and registered as a signal
/// of the full product width, so later steps and the bit-blast see it as
/// an ordinary bus. Wide multiplies stay in place for the DSP steps.
/// IndexPart and WordAt subtrees are opaque (address math is not a DSP
/// multiply); Call args are left as written (calls are inlined by now).
/// G128: in an NBA, a non-root whole-vector Add is likewise replaced by
/// an Ident of a shared temp sum emitted via `emit_carry4_add_buses`
/// (`splice_adds`, `out_w` is the NBA lhs width). The root Add keeps its
/// existing lowering here (whole-RHS forms are absorbed in step 1, plain
/// root adds in assigns have the ripple paths); a root Add in a whole-bus
/// NBA is routed through the same temp sum by the loop below, since the
/// NBA loop has no ripple path. G128 second cause: assigns get the same
/// non-root treatment, so an add in a mux arm routes through Carry4
/// while a root add keeps its ripple path. Iterative post-order rebuild,
/// like `normalize_mul_operands`.
fn splice_small_muls<'a, 'e>(
    e: &'e RExpr<'a>,
    d: &mut Design,
    rtl: &mut Rtl<'a>,
    wmap: &mut HashMap<&'a str, usize>,
    state: &mut SpliceState<'a>,
    splice_adds: bool,
    out_w: usize,
) -> RExpr<'a>
where
    'a: 'e,
{
    let post: Vec<&'e RExpr<'a>> = rexpr_post_order(e);
    let mut memo: HashMap<*const RExpr<'a>, &'a RExpr<'a>> =
        HashMap::with_capacity(post.len() + 1);
    let kid = |memo: &HashMap<*const RExpr<'a>, &'a RExpr<'a>>, p: *const RExpr<'a>| -> &'a RExpr<'a> {
        memo[&p]
    };
    for n in post {
        let rebuilt: RExpr<'a> = match n {
            RExpr::Mul(a, b) => {
                let ra = (*kid(&memo, *a as *const RExpr<'a>)).clone();
                let rb = (*kid(&memo, *b as *const RExpr<'a>)).clone();
                match try_splice_mul(&ra, &rb, d, rtl, wmap, state) {
                    Some(temp) => RExpr::Ident(temp),
                    None => RExpr::Mul(state.arena.alloc(ra), state.arena.alloc(rb)),
                }
            }
            RExpr::Not(x) => RExpr::Not(kid(&memo, *x as *const _)),
            RExpr::And(a, b) => RExpr::And(kid(&memo, *a as *const _), kid(&memo, *b as *const _)),
            RExpr::Or(a, b) => RExpr::Or(kid(&memo, *a as *const _), kid(&memo, *b as *const _)),
            RExpr::Xor(a, b) => RExpr::Xor(kid(&memo, *a as *const _), kid(&memo, *b as *const _)),
            RExpr::Mux(c, t, f) => RExpr::Mux(
                kid(&memo, *c as *const _),
                kid(&memo, *t as *const _),
                kid(&memo, *f as *const _),
            ),
            RExpr::Eq(a, b) => RExpr::Eq(kid(&memo, *a as *const _), kid(&memo, *b as *const _)),
            RExpr::Ne(a, b) => RExpr::Ne(kid(&memo, *a as *const _), kid(&memo, *b as *const _)),
            RExpr::Lt(a, b) => RExpr::Lt(kid(&memo, *a as *const _), kid(&memo, *b as *const _)),
            RExpr::Add(a, b) => {
                let ra = (*kid(&memo, *a as *const RExpr<'a>)).clone();
                let rb = (*kid(&memo, *b as *const RExpr<'a>)).clone();
                let spliced = if splice_adds && !std::ptr::eq(n, e) {
                    try_splice_add(&ra, &rb, d, rtl, wmap, state, out_w)
                } else {
                    None
                };
                match spliced {
                    Some(temp) => RExpr::Ident(temp),
                    None => RExpr::Add(state.arena.alloc(ra), state.arena.alloc(rb)),
                }
            }
            RExpr::Sub(a, b) => RExpr::Sub(kid(&memo, *a as *const _), kid(&memo, *b as *const _)),
            RExpr::Shr(a, b) => RExpr::Shr(kid(&memo, *a as *const _), kid(&memo, *b as *const _)),
            RExpr::Ashr(a, b) => {
                RExpr::Ashr(kid(&memo, *a as *const _), kid(&memo, *b as *const _))
            }
            RExpr::Shl(a, b) => RExpr::Shl(kid(&memo, *a as *const _), kid(&memo, *b as *const _)),
            RExpr::Concat(parts) => RExpr::Concat(
                parts
                    .iter()
                    .map(|p| (*kid(&memo, p as *const RExpr<'a>)).clone())
                    .collect(),
            ),
            RExpr::RedXor(x) => RExpr::RedXor(kid(&memo, *x as *const _)),
            RExpr::RedAnd(x) => RExpr::RedAnd(kid(&memo, *x as *const _)),
            RExpr::RedOr(x) => RExpr::RedOr(kid(&memo, *x as *const _)),
            RExpr::IndexPart { .. } | RExpr::WordAt { .. } | RExpr::Call { .. } => (*n).clone(),
            other => (*other).clone(),
        };
        memo.insert(n as *const RExpr<'a>, state.arena.alloc(rebuilt));
    }
    (*memo.get(&(e as *const RExpr<'a>)).copied().unwrap_or(e)).clone()
}

/// G128 third cause: true when a root-Add operand is a multiply register
/// that step 3 folds into a DSP48E1 accumulate. Only a whole Ident can
/// be such a register; a Range of one is not a step-3 form.
fn add_operand_is_mul_reg(e: &RExpr<'_>, mul_reg_lhs: &HashSet<&str>) -> bool {
    match e {
        RExpr::Ident(s) => mul_reg_lhs.contains(s),
        _ => false,
    }
}

pub(crate) fn apply_ug901_dsp_pass<'a>(
    rtl: &mut Rtl<'a>,
    d: &mut Design,
    clk: &str,
    ug: &Ug901ModuleAttrs,
    arena: &'a Bump,
    n_mac: &mut usize,
) {
    // 1. Handle `use_dsp = "no"` and `use_dsp = "logic"`: emit a LUT6 array multiplier
    //    directly into `d` so `Dsp48e1` is inhibited without tripping `wide_cone`.
    let mut wmap = mul_wmap(rtl);
    let mut mul_tag = 0usize;
    let mut no_dsp_nbas: HashSet<&'a str> = HashSet::new();
    for (lhs, bit, rhs) in &rtl.nbas {
        if !matches!(bit, None | Some(0)) {
            continue;
        }
        let mode = ug.effective_for(lhs).use_dsp;
        if matches!(mode, Some(UseDspMode::No | UseDspMode::Logic)) {
            let core = peel_sync_reset_or_en(rhs, lhs);
            let norm = normalize_mul_operands(core, arena);
            if let Some((a, b)) = extract_mul_pair(&norm) {
                let wa = wmap.get(a).copied().unwrap_or(4);
                let wb = wmap.get(b).copied().unwrap_or(4);
                let out_w = wmap.get(lhs).copied().unwrap_or(wa + wb);
                emit_lut_array_multiplier(d, a, wa, b, wb, lhs, out_w, Some(clk));
                let tag = if mode == Some(UseDspMode::Logic) {
                    "LOGIC"
                } else {
                    "NO"
                };
                d.attrs.set("USE_DSP", tag);
                no_dsp_nbas.insert(*lhs);
            }
        }
        // Coverage (G126 generalized): small whole-RHS multiply forms with
        // no explicit `use_dsp` go to LUTs (Vivado DSP threshold), not to
        // a DSP block. The single decision is `mul_uses_dsp`, consulted
        // here through `WholeMulForm::uses_dsp`. G128: a form the DSP
        // emitter cannot wire exactly (a subtract, or a range operand)
        // goes to LUTs at any width, because the DSP path would drop
        // or mis-wire part of it.
        if mode.is_none() && bit.is_none() {
            if let Some(&out_w) = wmap.get(lhs) {
                if let Some(form) = match_whole_mul_form(rhs, rtl, &wmap, out_w) {
                    if !form.uses_dsp() || form.dsp_inexact() {
                        mul_tag += 1;
                        let tag = format!("m{mul_tag}");
                        if emit_whole_mul_form(d, rtl, &form, &wmap, lhs, out_w, Some(clk), &tag) {
                            no_dsp_nbas.insert(*lhs);
                        }
                    }
                }
            }
        }
    }
    if !no_dsp_nbas.is_empty() {
        rtl.nbas.retain(|(lhs, _, _)| !no_dsp_nbas.contains(lhs));
    }
    let mut no_dsp_assigns: HashSet<&'a str> = HashSet::new();
    for (lhs, bit, rhs) in &rtl.assigns {
        if bit.is_some() {
            continue;
        }
        let mode = ug.effective_for(lhs).use_dsp;
        if matches!(mode, Some(UseDspMode::No | UseDspMode::Logic)) {
            let norm = normalize_mul_operands(rhs, arena);
            if let Some((a, b)) = extract_mul_pair(&norm) {
                let wa = wmap.get(a).copied().unwrap_or(4);
                let wb = wmap.get(b).copied().unwrap_or(4);
                let out_w = wmap.get(lhs).copied().unwrap_or(wa + wb);
                emit_lut_array_multiplier(d, a, wa, b, wb, lhs, out_w, None);
                let tag = if mode == Some(UseDspMode::Logic) {
                    "LOGIC"
                } else {
                    "NO"
                };
                d.attrs.set("USE_DSP", tag);
                no_dsp_assigns.insert(*lhs);
            }
        }
        // Coverage (G126 generalized): small whole-RHS multiply forms with
        // no explicit `use_dsp` go to LUTs (Vivado DSP threshold). G128:
        // a form the DSP emitter cannot wire exactly (a subtract, or a
        // range operand) goes to LUTs at any width, because the DSP path
        // would drop or mis-wire part of it.
        if mode.is_none() {
            if let Some(&out_w) = wmap.get(lhs) {
                if let Some(form) = match_whole_mul_form(rhs, rtl, &wmap, out_w) {
                    if !form.uses_dsp() || form.dsp_inexact() {
                        mul_tag += 1;
                        let tag = format!("m{mul_tag}");
                        if emit_whole_mul_form(d, rtl, &form, &wmap, lhs, out_w, None, &tag) {
                            no_dsp_assigns.insert(*lhs);
                        }
                    }
                }
            }
        }
    }
    if !no_dsp_assigns.is_empty() {
        rtl.assigns
            .retain(|(lhs, _, _)| !no_dsp_assigns.contains(lhs));
    }

    // G128 third cause: multiply registers that step 3 folds into a
    // DSP48E1 accumulate (MREG/PREG). A root Add with such an operand
    // must keep its existing lowering: splicing it would strand the DSP
    // fold and pay a Carry4 add instead. Computed here, after step 1
    // absorption, with the same detection step 3 uses (a bare multiply
    // pair as the peeled core); it is a superset of step 3's set, since
    // step 1c can only remove mul cores by splicing, never add one.
    let mul_reg_lhs: HashSet<&'a str> = rtl
        .nbas
        .iter()
        .filter(|(lhs, bit, rhs)| {
            bit.is_none()
                && !matches!(
                    ug.effective_for(lhs).use_dsp,
                    Some(UseDspMode::No | UseDspMode::Logic)
                )
                && extract_mul_pair(peel_sync_reset_or_en(rhs, lhs)).is_some()
        })
        .map(|(lhs, _, _)| *lhs)
        .collect();

    // 1c. Coverage: splice small multiplies embedded in a larger RHS (a
    // mux arm, a wider Add tree, a per-bit NBA from if/else flattening)
    // to a shared temp product, leaving the rest of the expression to
    // lower normally. Runs after whole-RHS absorption so an exact form
    // keeps its Carry4 add/sub fast path, and before steps 2-5 so they
    // see the rewritten RHSs. Each unique multiply is emitted once per
    // module and shared: the enable-wrapped MAC flattens to one NBA per
    // bit of `c`, all containing the same Mul, and one temp product
    // serves all of them.
    // G128: the same splice also routes an embedded whole-vector Add in
    // an NBA through a shared Carry4 temp sum, so the per-bit NBAs mux
    // the sum bits instead of bit-blasting the add. G128 second cause:
    // assigns get the same treatment for non-root Adds (an add in a mux
    // arm, `assign out = sel ? (x + y) : z`); a root Add still keeps its
    // existing lowering (whole-RHS forms are absorbed in step 1, plain
    // root adds have the ripple paths), because the splice skips the
    // root node. G128 third cause: a root Add in a whole-bus NBA gets
    // the same temp sum in the loop below (NBAs have no ripple path, so
    // the root Add would bit-blast), unless an operand is a multiply
    // register that step 3 folds into a DSP48E1 accumulate.
    {
        let mut state = SpliceState::new(arena);
        for idx in 0..rtl.nbas.len() {
            if !ug.effective_for(rtl.nbas[idx].0).use_dsp.is_none() {
                continue;
            }
            let rhs = std::mem::replace(
                &mut rtl.nbas[idx].2,
                RExpr::Const {
                    val: 0,
                    width: 1,
                    care: u128::MAX,
                },
            );
            let out_w = wmap.get(rtl.nbas[idx].0).copied().unwrap_or(0);
            let whole_bus = rtl.nbas[idx].1.is_none();
            let new_rhs = splice_small_muls(
                &rhs, d, rtl, &mut wmap, &mut state, true, out_w,
            );
            // G128 third cause: a root Add in a whole-bus NBA has no
            // ripple path (unlike assigns, where packed_add_pair routes
            // it through Carry4), so it bit-blasts in the NBA loop.
            // Route it through the same shared Carry4 temp sum, unless
            // an operand is a multiply register that step 3 folds into
            // a DSP48E1 accumulate. Per-bit NBAs keep the existing
            // lowering: a full temp sum for one bit would cost more
            // than the bit-blast.
            let new_rhs = if whole_bus {
                match new_rhs {
                    RExpr::Add(a, b)
                        if !add_operand_is_mul_reg(a, &mul_reg_lhs)
                            && !add_operand_is_mul_reg(b, &mul_reg_lhs) =>
                    {
                        match try_splice_add(a, b, d, rtl, &mut wmap, &mut state, out_w) {
                            Some(temp) => RExpr::Ident(temp),
                            None => RExpr::Add(a, b),
                        }
                    }
                    other => other,
                }
            } else {
                new_rhs
            };
            rtl.nbas[idx].2 = new_rhs;
        }
        for idx in 0..rtl.assigns.len() {
            if !ug.effective_for(rtl.assigns[idx].0).use_dsp.is_none() {
                continue;
            }
            let rhs = std::mem::replace(
                &mut rtl.assigns[idx].2,
                RExpr::Const {
                    val: 0,
                    width: 1,
                    care: u128::MAX,
                },
            );
            let out_w = wmap.get(rtl.assigns[idx].0).copied().unwrap_or(0);
            let new_rhs = splice_small_muls(
                &rhs, d, rtl, &mut wmap, &mut state, true, out_w,
            );
            rtl.assigns[idx].2 = new_rhs;
        }
    }

    // 2. Detect simple input pipeline registers (`a_reg <= a_in`) for AREG/BREG absorption.
    let mut simple_reg_src: HashMap<&'a str, &'a str> = HashMap::new();
    for (lhs, bit, rhs) in &rtl.nbas {
        if bit.is_none() {
            let core = peel_sync_reset_or_en(rhs, lhs);
            if let RExpr::Ident(src) = core {
                if *src != *lhs {
                    simple_reg_src.insert(*lhs, *src);
                }
            }
        }
    }

    // 3. Detect `MREG` (`m_reg <= a * b`) feeding `PREG` (`p_reg <= m_reg` / `p_reg <= m_reg + c`
    //    / `p_reg <= p_reg + m_reg`) and fold them into a single pipelined `Dsp48e1` (`MREG=1, PREG=1`).
    let mut mul_regs: HashMap<&'a str, (&'a str, &'a str)> = HashMap::new();
    for (lhs, bit, rhs) in &rtl.nbas {
        if bit.is_none() && !matches!(ug.effective_for(lhs).use_dsp, Some(UseDspMode::No | UseDspMode::Logic)) {
            let core = peel_sync_reset_or_en(rhs, lhs);
            if let Some((a, b)) = extract_mul_pair(core) {
                mul_regs.insert(*lhs, (a, b));
            }
        }
    }

    let mut absorbed_nbas: HashSet<&'a str> = HashSet::new();
    let mut dsp_by_out: HashMap<String, String> = HashMap::new();

    for (lhs, bit, rhs) in &rtl.nbas {
        if bit.is_some() || mul_regs.contains_key(lhs) {
            continue;
        }
        if matches!(
            ug.effective_for(lhs).use_dsp,
            Some(UseDspMode::No | UseDspMode::Logic)
        ) {
            continue;
        }
        let core = peel_sync_reset_or_en(rhs, lhs);
        let matched: Option<(&'a str, &'a str, Option<&'a str>, bool)> = match core {
            RExpr::Ident(m) if mul_regs.contains_key(m) => {
                let (a, b) = mul_regs[m];
                absorbed_nbas.insert(*m);
                Some((a, b, None, false))
            }
            RExpr::Add(l, r) => match (*l, *r) {
                (RExpr::Ident(m), RExpr::Ident(c)) if mul_regs.contains_key(m) => {
                    let (a, b) = mul_regs[m];
                    absorbed_nbas.insert(*m);
                    Some((a, b, Some(*c), *c == *lhs))
                }
                (RExpr::Ident(c), RExpr::Ident(m)) if mul_regs.contains_key(m) => {
                    let (a, b) = mul_regs[m];
                    absorbed_nbas.insert(*m);
                    Some((a, b, Some(*c), *c == *lhs))
                }
                _ => None,
            },
            _ => None,
        };
        if let Some((raw_a, raw_b, c_opt, is_accum)) = matched {
            let (a_net, areg) = if let Some(&src) = simple_reg_src.get(raw_a) {
                absorbed_nbas.insert(raw_a);
                (src, "1")
            } else {
                (raw_a, "0")
            };
            let (b_net, breg) = if let Some(&src) = simple_reg_src.get(raw_b) {
                absorbed_nbas.insert(raw_b);
                (src, "1")
            } else {
                (raw_b, "0")
            };
            let cell = format!("u_mac{}", *n_mac);
            *n_mac += 1;
            let opmode = if is_accum { 0b0100101 } else { 0b0000101 };
            d.add_cell(
                &cell,
                CellKind::Dsp48e1 {
                    opmode,
                    alumode: 0b0000,
                },
            );
            d.connect(clk, &cell, "CLK");
            d.connect(a_net, &cell, "A");
            d.connect(b_net, &cell, "B");
            if let Some(c_net) = c_opt {
                if !is_accum {
                    d.connect(c_net, &cell, "C");
                }
            }
            d.connect(*lhs, &cell, "P");
            let _ = d.set_cell_attr(&cell, "MREG", "1");
            let _ = d.set_cell_attr(&cell, "PREG", "1");
            let _ = d.set_cell_attr(&cell, "AREG", areg);
            let _ = d.set_cell_attr(&cell, "BREG", breg);
            let _ = d.set_cell_attr(&cell, "USE_DSP", "YES");
            d.attrs.set("DSP_MREG", "1");
            d.attrs.set("DSP_PREG", "1");
            absorbed_nbas.insert(*lhs);
            dsp_by_out.insert((*lhs).to_string(), cell);
        }
    }

    // 4. Detect single-expression sum-of-products `(a0 * b0) + (a1 * b1)` (in NBAs or assigns)
    //    and emit a cascaded DSP pair connected via `PCOUT` -> `PCIN` (`opmode = 0b0010101`).
    let mut absorbed_assigns: HashSet<&'a str> = HashSet::new();
    for (lhs, bit, rhs) in &rtl.nbas {
        if bit.is_some() || absorbed_nbas.contains(lhs) {
            continue;
        }
        if matches!(
            ug.effective_for(lhs).use_dsp,
            Some(UseDspMode::No | UseDspMode::Logic)
        ) {
            continue;
        }
        let core = peel_sync_reset_or_en(rhs, lhs);
        if let RExpr::Add(l, r) = core {
            if let (Some((a0, b0)), Some((a1, b1))) = (extract_mul_pair(l), extract_mul_pair(r)) {
                let dsp0 = format!("u_mac{}", *n_mac);
                *n_mac += 1;
                let dsp1 = format!("u_mac{}", *n_mac);
                *n_mac += 1;
                let pcout_net = format!("{dsp0}_PCOUT");
                d.add_cell(
                    &dsp0,
                    CellKind::Dsp48e1 {
                        opmode: 0b0000101,
                        alumode: 0b0000,
                    },
                );
                d.connect(clk, &dsp0, "CLK");
                d.connect(a0, &dsp0, "A");
                d.connect(b0, &dsp0, "B");
                d.connect(&pcout_net, &dsp0, "PCOUT");
                d.connect(&pcout_net, &dsp0, "P");
                let _ = d.set_cell_attr(&dsp0, "MREG", "0");
                let _ = d.set_cell_attr(&dsp0, "PREG", "0");

                d.add_cell(
                    &dsp1,
                    CellKind::Dsp48e1 {
                        opmode: 0b0010101,
                        alumode: 0b0000,
                    },
                );
                d.connect(clk, &dsp1, "CLK");
                d.connect(a1, &dsp1, "A");
                d.connect(b1, &dsp1, "B");
                d.connect(&pcout_net, &dsp1, "PCIN");
                d.connect(*lhs, &dsp1, "P");
                let _ = d.set_cell_attr(&dsp1, "MREG", "0");
                let _ = d.set_cell_attr(&dsp1, "PREG", "1");
                let _ = d.set_cell_attr(&dsp1, "PCOUT_CASCADE", "1");
                d.attrs.set("DSP_CASCADE", "1");
                absorbed_nbas.insert(*lhs);
                dsp_by_out.insert((*lhs).to_string(), dsp1);
            }
        }
    }
    for (lhs, bit, rhs) in &rtl.assigns {
        if bit.is_some() || absorbed_assigns.contains(lhs) {
            continue;
        }
        if matches!(
            ug.effective_for(lhs).use_dsp,
            Some(UseDspMode::No | UseDspMode::Logic)
        ) {
            continue;
        }
        if let RExpr::Add(l, r) = rhs {
            if let (Some((a0, b0)), Some((a1, b1))) = (extract_mul_pair(l), extract_mul_pair(r)) {
                let dsp0 = format!("u_mac{}", *n_mac);
                *n_mac += 1;
                let dsp1 = format!("u_mac{}", *n_mac);
                *n_mac += 1;
                let pcout_net = format!("{dsp0}_PCOUT");
                d.add_cell(
                    &dsp0,
                    CellKind::Dsp48e1 {
                        opmode: 0b0000101,
                        alumode: 0b0000,
                    },
                );
                d.connect(a0, &dsp0, "A");
                d.connect(b0, &dsp0, "B");
                d.connect(&pcout_net, &dsp0, "PCOUT");
                d.connect(&pcout_net, &dsp0, "P");
                let _ = d.set_cell_attr(&dsp0, "MREG", "0");
                let _ = d.set_cell_attr(&dsp0, "PREG", "0");

                d.add_cell(
                    &dsp1,
                    CellKind::Dsp48e1 {
                        opmode: 0b0010101,
                        alumode: 0b0000,
                    },
                );
                d.connect(a1, &dsp1, "A");
                d.connect(b1, &dsp1, "B");
                d.connect(&pcout_net, &dsp1, "PCIN");
                d.connect(*lhs, &dsp1, "P");
                let _ = d.set_cell_attr(&dsp1, "MREG", "0");
                let _ = d.set_cell_attr(&dsp1, "PREG", "0");
                let _ = d.set_cell_attr(&dsp1, "PCOUT_CASCADE", "1");
                d.attrs.set("DSP_CASCADE", "1");
                absorbed_assigns.insert(*lhs);
                dsp_by_out.insert((*lhs).to_string(), dsp1);
            }
        }
    }

    // 5. Handle `use_dsp = "simd"` and `use_dsp = "yes"` on standalone add/sub/accum
    //    (expressions without `Mul` that were explicitly marked `use_dsp = "yes|simd"`).
    for (lhs, bit, rhs) in &rtl.nbas {
        if bit.is_some() || absorbed_nbas.contains(lhs) {
            continue;
        }
        let mode = ug.effective_for(lhs).use_dsp;
        if !matches!(mode, Some(UseDspMode::Yes | UseDspMode::Simd)) {
            continue;
        }
        let core = peel_sync_reset_or_en(rhs, lhs);
        if let Some((a, b, c_opt, is_sub)) = extract_add_sub_operands(core) {
            let cell = format!("u_mac{}", *n_mac);
            *n_mac += 1;
            let alumode = if is_sub { 0b0011 } else { 0b0000 };
            d.add_cell(
                &cell,
                CellKind::Dsp48e1 {
                    opmode: 0b0110011,
                    alumode,
                },
            );
            d.connect(clk, &cell, "CLK");
            d.connect(a, &cell, "A");
            d.connect(b, &cell, "C");
            if let Some(c) = c_opt {
                d.connect(c, &cell, "B");
            }
            d.connect(*lhs, &cell, "P");
            let _ = d.set_cell_attr(&cell, "USE_MULT", "NONE");
            let _ = d.set_cell_attr(&cell, "MREG", "0");
            let _ = d.set_cell_attr(&cell, "PREG", "1");
            if mode == Some(UseDspMode::Simd) {
                let w = sig_width(rtl, lhs);
                let simd_mode = if w <= 12 { "FOUR12" } else { "TWO24" };
                let _ = d.set_cell_attr(&cell, "USE_SIMD", simd_mode);
                let _ = d.set_cell_attr(&cell, "USE_DSP", "SIMD");
                d.attrs.set("USE_SIMD", simd_mode);
            } else {
                let _ = d.set_cell_attr(&cell, "USE_DSP", "YES");
                d.attrs.set("USE_DSP", "YES");
            }
            absorbed_nbas.insert(*lhs);
            dsp_by_out.insert((*lhs).to_string(), cell);
        }
    }
    for (lhs, bit, rhs) in &rtl.assigns {
        if bit.is_some() || absorbed_assigns.contains(lhs) {
            continue;
        }
        let mode = ug.effective_for(lhs).use_dsp;
        if !matches!(mode, Some(UseDspMode::Yes | UseDspMode::Simd)) {
            continue;
        }
        if let Some((a, b, c_opt, is_sub)) = extract_add_sub_operands(rhs) {
            let cell = format!("u_mac{}", *n_mac);
            *n_mac += 1;
            let alumode = if is_sub { 0b0011 } else { 0b0000 };
            d.add_cell(
                &cell,
                CellKind::Dsp48e1 {
                    opmode: 0b0110011,
                    alumode,
                },
            );
            d.connect(a, &cell, "A");
            d.connect(b, &cell, "C");
            if let Some(c) = c_opt {
                d.connect(c, &cell, "B");
            }
            d.connect(*lhs, &cell, "P");
            let _ = d.set_cell_attr(&cell, "USE_MULT", "NONE");
            let _ = d.set_cell_attr(&cell, "MREG", "0");
            let _ = d.set_cell_attr(&cell, "PREG", "0");
            if mode == Some(UseDspMode::Simd) {
                let w = sig_width(rtl, lhs);
                let simd_mode = if w <= 12 { "FOUR12" } else { "TWO24" };
                let _ = d.set_cell_attr(&cell, "USE_SIMD", simd_mode);
                let _ = d.set_cell_attr(&cell, "USE_DSP", "SIMD");
                d.attrs.set("USE_SIMD", simd_mode);
            } else {
                let _ = d.set_cell_attr(&cell, "USE_DSP", "YES");
                d.attrs.set("USE_DSP", "YES");
            }
            absorbed_assigns.insert(*lhs);
            dsp_by_out.insert((*lhs).to_string(), cell);
        }
    }

    rtl.nbas.retain(|(lhs, _, _)| !absorbed_nbas.contains(lhs));
    rtl.assigns
        .retain(|(lhs, _, _)| !absorbed_assigns.contains(lhs));
}

/// Post-pass on emitted `Dsp48e1` cells: wire `PCOUT` -> `PCIN` when one DSP's `C` input
/// is driven by another DSP's `P` output, and populate `MREG`/`PREG`/`CLK` on clocked DSPs.
pub(crate) fn finalize_ug901_dsp_cascades(d: &mut Design, rtl: &Rtl, clk: &str) {
    let nba_lhs: HashSet<&str> = rtl.nbas.iter().map(|(l, _, _)| *l).collect();
    let pins = d.pin_index();

    // Map net -> DSP cell that drives it via `P`.
    let mut p_driver_of_net: HashMap<String, String> = HashMap::new();
    let mut dsp_cells: Vec<String> = Vec::new();
    for cell in &d.cells {
        if matches!(cell.kind, CellKind::Dsp48e1 { .. }) {
            let cname = resolve(cell.name).to_string();
            if let Some(pnet) = pins.net_on(&cname, "P") {
                p_driver_of_net.insert(resolve(pnet).to_string(), cname.clone());
            }
            dsp_cells.push(cname);
        }
    }

    for cname in &dsp_cells {
        // Attach PREG/MREG defaults if not already set.
        let p_net = pins.net_on(cname, "P").map(|s| resolve(s).to_string());
        let is_clocked = p_net.as_deref().is_some_and(|n| nba_lhs.contains(n));
        let has_preg = d
            .cells
            .iter()
            .find(|c| resolve(c.name) == cname)
            .and_then(|c| c.attrs.get("PREG"))
            .is_some();
        if !has_preg {
            if is_clocked {
                d.connect(clk, cname, "CLK");
                let _ = d.set_cell_attr(cname, "PREG", "1");
                let _ = d.set_cell_attr(cname, "MREG", "0");
            } else {
                let _ = d.set_cell_attr(cname, "PREG", "0");
                let _ = d.set_cell_attr(cname, "MREG", "0");
            }
        }
        // Check if this DSP's `C` pin is driven by an upstream DSP's `P` output.
        if let Some(cnet) = pins.net_on(cname, "C") {
            let cnet_str = resolve(cnet).to_string();
            if let Some(up_dsp) = p_driver_of_net.get(&cnet_str) {
                if up_dsp != cname {
                    let pcout_net = format!("{up_dsp}_PCOUT");
                    d.connect(&pcout_net, up_dsp, "PCOUT");
                    d.connect(&pcout_net, cname, "PCIN");
                    if let Some(cell_mut) = d.cells.iter_mut().find(|c| resolve(c.name) == cname) {
                        if let CellKind::Dsp48e1 { opmode, .. } = &mut cell_mut.kind {
                            *opmode = 0b0010101; // Z = PCIN, X:Y = M
                        }
                    }
                    let _ = d.set_cell_attr(cname, "PCOUT_CASCADE", "1");
                    d.attrs.set("DSP_CASCADE", "1");
                }
            }
        }
    }
}

// ============================================================================
// Domain 3: `shreg_extract` & `srl_style` (`SRL16E` / `SRLC32E`) Inference
// ============================================================================

struct DetectedSrl<'a> {
    sr_name: &'a str,
    din_name: &'a str,
    depth: usize,
    width: usize,
    ce_expr: Option<RExpr<'a>>,
    out_lhs: Option<&'a str>,
    tap_addr: Option<&'a str>,
    tap_const: Option<usize>,
    is_unpacked: bool,
}

fn detect_1d_srl<'a>(rtl: &Rtl<'a>, sr_name: &'a str, arena: &'a Bump) -> Option<DetectedSrl<'a>> {
    let depth = sig_width(rtl, sr_name);
    if depth < 2 || sig_depth(rtl, sr_name) > 0 {
        return None;
    }
    let (_, bit, rhs) = rtl
        .nbas
        .iter()
        .find(|(lhs, b, _)| *lhs == sr_name && matches!(b, None | Some(0)))?;
    // Hold arm: whole vector for a full-width NBA, or `sr[0]` when the front
    // end has split the shift into per-bit NBAs (bit 0 row).
    let is_hold = |e: &RExpr<'_>| match (e, bit) {
        (RExpr::Ident(s), None) => *s == sr_name,
        (RExpr::Bit(s, 0), Some(0)) => *s == sr_name,
        _ => false,
    };
    let (ce_expr, core) = match rhs {
        RExpr::Mux(c, t, f) => {
            if is_hold(f) {
                (Some((**c).clone()), *t)
            } else if is_hold(t) {
                (
                    Some(RExpr::Not(arena.alloc((**c).clone()))),
                    *f,
                )
            } else {
                // Has reset mux -> not a pure resetless SRL unless explicitly forced.
                return None;
            }
        }
        other => (None, other),
    };
    let RExpr::Concat(parts) = core else {
        return None;
    };
    if parts.len() != 2 {
        return None;
    }
    let din_name = match (&parts[0], &parts[1]) {
        // `{sr[DEPTH-2:0], din}`
        (RExpr::Range(s, 0, hi), RExpr::Ident(din)) if *s == sr_name && *hi + 2 == depth => *din,
        // `{din, sr[DEPTH-1:1]}`
        (RExpr::Ident(din), RExpr::Range(s, 1, hi)) if *s == sr_name && *hi + 1 == depth => *din,
        _ => return None,
    };

    // Find tap read in `rtl.assigns` or `rtl.nbas`: `dout = sr[addr]` or `dout = sr[DEPTH-1]`.
    let mut out_lhs = None;
    let mut tap_addr = None;
    let mut tap_const = None;
    for (lhs, b, arhs) in rtl.assigns.iter().chain(rtl.nbas.iter()) {
        if *lhs == sr_name || b.is_some() {
            continue;
        }
        match arhs {
            RExpr::IndexPart {
                name,
                base,
                width: 1,
                ..
            } if *name == sr_name => {
                if let RExpr::Ident(addr_id) = **base {
                    out_lhs = Some(*lhs);
                    tap_addr = Some(addr_id);
                    break;
                }
            }
            RExpr::Bit(name, idx) if *name == sr_name => {
                out_lhs = Some(*lhs);
                tap_const = Some(*idx);
                break;
            }
            _ => {}
        }
    }

    Some(DetectedSrl {
        sr_name,
        din_name,
        depth,
        width: 1,
        ce_expr,
        out_lhs,
        tap_addr,
        tap_const,
        is_unpacked: false,
    })
}

fn detect_unpacked_srl<'a>(rtl: &Rtl<'a>, sr_name: &'a str) -> Option<DetectedSrl<'a>> {
    let depth = sig_depth(rtl, sr_name);
    let width = sig_width(rtl, sr_name).max(1);
    if depth < 2 {
        return None;
    }
    let mut din_name: Option<&'a str> = None;
    let mut ce_expr: Option<RExpr<'a>> = None;
    let mut shift_count = 0usize;
    for (lhs, bit, rhs) in &rtl.nbas {
        if *lhs != sr_name {
            continue;
        }
        let Some(word) = *bit else {
            return None;
        };
        let (ce_opt, core) = match rhs {
            RExpr::Mux(c, t, f) => match *f {
                RExpr::Ident(s) | RExpr::Bit(s, _) if *s == sr_name => (Some((**c).clone()), *t),
                _ => return None,
            },
            other => (None, other),
        };
        if ce_opt.is_some() {
            ce_expr = ce_opt;
        }
        if word == 0 {
            if let RExpr::Ident(d) = core {
                din_name = Some(*d);
            } else {
                return None;
            }
        } else if let RExpr::Bit(s, prev) = core {
            if *s == sr_name && *prev + 1 == word {
                shift_count += 1;
            } else {
                return None;
            }
        } else {
            return None;
        }
    }
    let din_name = din_name?;
    if shift_count == 0 {
        return None;
    }

    let mut out_lhs = None;
    let mut tap_addr = None;
    let mut tap_const = None;
    for (lhs, b, arhs) in rtl.assigns.iter().chain(rtl.nbas.iter()) {
        if *lhs == sr_name || b.is_some() {
            continue;
        }
        match arhs {
            RExpr::IndexPart { name, base, .. } if *name == sr_name => {
                if let RExpr::Ident(addr_id) = **base {
                    out_lhs = Some(*lhs);
                    tap_addr = Some(addr_id);
                    break;
                }
            }
            RExpr::Bit(name, idx) if *name == sr_name => {
                out_lhs = Some(*lhs);
                tap_const = Some(*idx);
                break;
            }
            _ => {}
        }
    }

    Some(DetectedSrl {
        sr_name,
        din_name,
        depth,
        width,
        ce_expr,
        out_lhs,
        tap_addr,
        tap_const,
        is_unpacked: true,
    })
}

pub(crate) fn apply_ug901_srl_pass<'a>(
    rtl: &mut Rtl<'a>,
    d: &mut Design,
    clk: &str,
    ug: &Ug901ModuleAttrs,
    arena: &'a Bump,
    lowered_unpacked: &mut HashSet<String>,
    n_bram: &mut usize,
) {
    let cand_names: Vec<&'a str> = rtl.signals.iter().map(|s| s.name).collect();
    let mut removed_signals: HashSet<&'a str> = HashSet::new();
    let mut removed_out_assigns: HashSet<&'a str> = HashSet::new();

    for sr_name in cand_names {
        let eff = ug.effective_for(sr_name);
        let det = detect_1d_srl(rtl, sr_name, arena).or_else(|| detect_unpacked_srl(rtl, sr_name));
        let Some(srl) = det else {
            continue;
        };

        // Only intercept when UG901 `shreg_extract` or `srl_style` is specified, OR when
        // it is an unpacked dynamic-tap shift register (`dout = sr[addr]`).
        let has_explicit_attr = eff.shreg_extract.is_some() || eff.srl_style.is_some();
        let is_dynamic_unpacked = srl.is_unpacked && srl.tap_addr.is_some();
        if !has_explicit_attr && !is_dynamic_unpacked {
            continue;
        }

        // Case 1: `shreg_extract = "no"` or `srl_style = "register"` -> force HFF chain.
        if eff.shreg_extract == Some(false) || eff.srl_style == Some(SrlStyleMode::Register) {
            d.attrs.set("SHREG_EXTRACT", "NO");
            if eff.srl_style == Some(SrlStyleMode::Register) {
                d.attrs.set("SRL_STYLE", "REGISTER");
            }
            if srl.is_unpacked {
                let ce_e = srl
                    .ce_expr
                    .as_ref()
                    .and_then(|er| simple_word_enable(er, rtl, arena));
                for bit in 0..srl.width {
                    for stage in 0..srl.depth {
                        let qn = unpacked_word_q(srl.sr_name, stage, srl.width, bit);
                        let prev = if stage == 0 {
                            bit_name(srl.din_name, srl.width, bit)
                        } else {
                            unpacked_word_q(srl.sr_name, stage - 1, srl.width, bit)
                        };
                        let dnet = if let Some(ce) = &ce_e {
                            let mux_e = word_ce_mux(
                                ce.clone(),
                                Expr::Var(arena.alloc_str(&prev)),
                                Expr::Var(arena.alloc_str(&qn)),
                                arena,
                            );
                            let lcell = format!("u_shreg_ce_{}_{stage}_{bit}", srl.sr_name);
                            let mnet = format!("{qn}_d");
                            let _ = emit_small_lut(d, &lcell, &mnet, &mux_e);
                            mnet
                        } else {
                            prev
                        };
                        let ff = format!("u_shreg_ff_{}_{stage}_{bit}", srl.sr_name);
                        d.add_cell(&ff, CellKind::Hff);
                        d.connect(clk, &ff, "CLK");
                        d.connect(&dnet, &ff, "D");
                        d.connect(&qn, &ff, "Q");
                        let _ = d.set_cell_attr(&ff, "SHREG_EXTRACT", "NO");
                    }
                }
                if let (Some(out_lhs), Some(addr_id)) = (srl.out_lhs, srl.tap_addr) {
                    let addr_w = sig_width(rtl, addr_id).max(1);
                    for bit in 0..srl.width {
                        let mut acc: Option<Expr> = None;
                        for stage in 0..srl.depth.min(16) {
                            let m = addr_match_expr(addr_id, addr_w, stage, None, arena);
                            let qn = unpacked_word_q(srl.sr_name, stage, srl.width, bit);
                            let term =
                                Expr::And(arena.alloc(m), arena.alloc(Expr::Var(arena.alloc_str(&qn))));
                            acc = Some(match acc {
                                None => term,
                                Some(p) => Expr::Or(arena.alloc(p), arena.alloc(term)),
                            });
                        }
                        if let Some(mux_e) = acc {
                            let out_net = bit_name(out_lhs, srl.width, bit);
                            let lcell = format!("u_shreg_mux_{}_{bit}", srl.sr_name);
                            let _ = emit_small_lut(d, &lcell, &out_net, &mux_e);
                        }
                    }
                    removed_out_assigns.insert(out_lhs);
                }
                lowered_unpacked.insert(srl.sr_name.to_string());
                removed_signals.insert(srl.sr_name);
            }
            continue;
        }

        // Case 2: `srl_style = "block"` -> emit `Bram18e1` circular shift buffer.
        if eff.srl_style == Some(SrlStyleMode::Block) {
            let cell = format!("u_bram{}", *n_bram);
            *n_bram += 1;
            let bw = clamp_bram_width(srl.width);
            d.add_cell(
                &cell,
                CellKind::Bram18e1 {
                    read_width_a: bw,
                    read_width_b: bw,
                    write_width_a: bw,
                    write_width_b: bw,
                },
            );
            d.connect(clk, &cell, "CLKARDCLK");
            d.connect(srl.din_name, &cell, "DIADI");
            if let Some(addr_id) = srl.tap_addr {
                d.connect(addr_id, &cell, "ADDRARDADDR");
            }
            let out_net = srl.out_lhs.unwrap_or(srl.sr_name);
            d.connect(out_net, &cell, "DOADO");
            let _ = d.set_cell_attr(&cell, "SRL_STYLE", "BLOCK");
            d.attrs.set("SRL_STYLE", "BLOCK");
            lowered_unpacked.insert(srl.sr_name.to_string());
            removed_signals.insert(srl.sr_name);
            if let Some(o) = srl.out_lhs {
                removed_out_assigns.insert(o);
            }
            continue;
        }

        // Case 3: Extract `SRL16E` (depth <= 16) or `SRLC32E` (depth > 16, cascading via Q31->D).
        let style = eff.srl_style.unwrap_or(SrlStyleMode::Srl);
        let use_head_reg = matches!(style, SrlStyleMode::RegSrl | SrlStyleMode::RegSrlReg);
        let use_tail_reg = matches!(style, SrlStyleMode::SrlReg | SrlStyleMode::RegSrlReg);
        let style_str = match style {
            SrlStyleMode::Srl => "SRL",
            SrlStyleMode::SrlReg => "SRL_REG",
            SrlStyleMode::RegSrl => "REG_SRL",
            SrlStyleMode::RegSrlReg => "REG_SRL_REG",
            SrlStyleMode::Register => "REGISTER",
            SrlStyleMode::Block => "BLOCK",
        };
        let eff_depth = srl
            .depth
            .saturating_sub(usize::from(use_head_reg))
            .saturating_sub(usize::from(use_tail_reg))
            .max(1);
        let srl_prim = if eff_depth <= 16 { "SRL16E" } else { "SRLC32E" };
        let n_cascade = ((eff_depth + 31) / 32).max(1);
        let ce_net = srl.ce_expr.as_ref().and_then(|e| match e {
            RExpr::Ident(s) => Some((*s).to_string()),
            _ => None,
        });
        // A dynamic tap across a cascade needs each stage's addressable `Q`
        // plus an output mux on the address bits above A4. One LUT6 covers up
        // to 4 stages (4 data + 2 select inputs); deeper chains stay as flops.
        let tap_mux = srl.tap_addr.is_some() && n_cascade > 1;
        if tap_mux && n_cascade > 4 {
            continue;
        }

        for bit in 0..srl.width {
            let raw_din = bit_name(srl.din_name, srl.width, bit);
            let srl_din = if use_head_reg {
                let hff = format!("u_srl_head_ff_{}_{bit}", srl.sr_name);
                let hq = format!("{}_{bit}_head_q", srl.sr_name);
                d.add_cell(&hff, CellKind::Hff);
                d.connect(clk, &hff, "CLK");
                d.connect(&raw_din, &hff, "D");
                d.connect(&hq, &hff, "Q");
                if let Some(ce) = &ce_net {
                    d.connect(ce, &hff, "CE");
                }
                let _ = d.set_cell_attr(&hff, "SRL_STYLE", style_str);
                hq
            } else {
                raw_din
            };

            let final_out = if let Some(out_lhs) = srl.out_lhs {
                bit_name(out_lhs, srl.width, bit)
            } else if srl.is_unpacked {
                unpacked_word_q(srl.sr_name, srl.depth - 1, srl.width, bit)
            } else {
                bit_name(srl.sr_name, srl.depth, srl.depth - 1)
            };
            let srl_q = if use_tail_reg {
                format!("{}_{bit}_srl_q", srl.sr_name)
            } else {
                final_out.clone()
            };

            let mut stage_in = srl_din;
            let mut stage_qs: Vec<String> = Vec::with_capacity(n_cascade);
            for c_idx in 0..n_cascade {
                let cname = if n_cascade == 1 {
                    format!(
                        "u_{}_{}_{bit}",
                        srl_prim.to_ascii_lowercase(),
                        srl.sr_name
                    )
                } else {
                    format!(
                        "u_srlc32e_{}_{bit}_c{c_idx}",
                        srl.sr_name
                    )
                };
                let last = c_idx + 1 == n_cascade;
                // `Q31` (last bit of this stage) feeds the next stage's `D`.
                let q31_net = format!("{}_{bit}_q31_{c_idx}", srl.sr_name);
                // `Q` is the addressable tap of this stage.
                let q_net = if tap_mux {
                    format!("{}_{bit}_q_{c_idx}", srl.sr_name)
                } else if last {
                    srl_q.clone()
                } else {
                    q31_net.clone()
                };
                d.add_cell(&cname, CellKind::Lut6 { init: 0xAAAA_AAAA_AAAA_AAAA });
                let _ = d.dont_touch(&cname);
                d.connect(clk, &cname, "CLK");
                d.connect(&stage_in, &cname, "D");
                d.connect(&stage_in, &cname, "I0");
                d.connect(&q_net, &cname, "Q");
                d.connect(&q_net, &cname, "O");
                if !last {
                    d.connect(&q31_net, &cname, "Q31");
                }
                stage_qs.push(q_net);
                if let Some(ce) = &ce_net {
                    d.connect(ce, &cname, "CE");
                }
                if let Some(addr_id) = srl.tap_addr {
                    let aw = sig_width(rtl, addr_id).max(1);
                    let max_a = if srl_prim == "SRL16E" { 4 } else { 5 };
                    for a_i in 0..aw.min(max_a) {
                        let anet = bit_name(addr_id, aw, a_i);
                        d.connect(&anet, &cname, &format!("A{a_i}"));
                        d.connect(&anet, &cname, &format!("I{}", a_i + 1));
                    }
                } else if let Some(tap_idx) = srl.tap_const {
                    let _ = d.set_cell_attr(&cname, "TAP_INDEX", tap_idx.to_string());
                }
                let _ = d.set_cell_attr(&cname, "SRL_TYPE", srl_prim);
                let _ = d.set_cell_attr(&cname, "BEL_TYPE", srl_prim);
                let _ = d.set_cell_attr(&cname, "SHREG_EXTRACT", "YES");
                let _ = d.set_cell_attr(&cname, "SRL_STYLE", style_str);
                let _ = d.set_cell_attr(&cname, "DEPTH", eff_depth.to_string());
                stage_in = q31_net;
            }

            if tap_mux {
                // srl_q = stage_qs[addr[high:5]] (addr bits 5.. on I4, I5).
                let addr_id = srl.tap_addr.unwrap_or_default();
                let aw = sig_width(rtl, addr_id).max(1);
                let mcell = format!("u_srl_tapmux_{}_{bit}", srl.sr_name);
                let mut init = 0u64;
                for idx in 0..64u64 {
                    let sel = ((idx >> 4) & 3) as usize;
                    if sel < n_cascade && (idx >> sel) & 1 == 1 {
                        init |= 1 << idx;
                    }
                }
                d.add_cell(&mcell, CellKind::Lut6 { init });
                for (i, q) in stage_qs.iter().enumerate() {
                    d.connect(q, &mcell, &format!("I{i}"));
                }
                for (k, a_i) in (5..aw.min(7)).enumerate() {
                    d.connect(&bit_name(addr_id, aw, a_i), &mcell, &format!("I{}", 4 + k));
                }
                d.connect(&srl_q, &mcell, "O");
            }

            if use_tail_reg {
                let tff = format!("u_srl_tail_ff_{}_{bit}", srl.sr_name);
                d.add_cell(&tff, CellKind::Hff);
                d.connect(clk, &tff, "CLK");
                d.connect(&srl_q, &tff, "D");
                d.connect(&final_out, &tff, "Q");
                if let Some(ce) = &ce_net {
                    d.connect(ce, &tff, "CE");
                }
                let _ = d.set_cell_attr(&tff, "SRL_STYLE", style_str);
            }
        }

        d.attrs.set("SHREG_EXTRACT", "YES");
        d.attrs.set("SRL_STYLE", style_str);
        d.attrs.set("SRL_TYPE", srl_prim);
        lowered_unpacked.insert(srl.sr_name.to_string());
        removed_signals.insert(srl.sr_name);
        if let Some(o) = srl.out_lhs {
            removed_out_assigns.insert(o);
        }
    }

    if !removed_signals.is_empty() {
        rtl.nbas
            .retain(|(lhs, _, _)| !removed_signals.contains(lhs) && !removed_out_assigns.contains(lhs));
    }
    if !removed_out_assigns.is_empty() {
        rtl.assigns
            .retain(|(lhs, _, _)| !removed_out_assigns.contains(lhs));
    }
}

// ============================================================================
// Domain 2: `ram_style` / `rom_style`, Asymmetric Aspect Ratios & Byte-Write Enables
// ============================================================================

pub(crate) fn clamp_bram_width(width: usize) -> u8 {
    if width <= 1 {
        1
    } else if width <= 2 {
        2
    } else if width <= 4 {
        4
    } else if width <= 9 {
        9
    } else if width <= 18 {
        18
    } else if width <= 36 {
        36
    } else {
        72
    }
}

fn count_mem_reads_in_rexpr(e: &RExpr<'_>, mem: &str) -> usize {
    match e {
        RExpr::IndexPart { name, .. } | RExpr::Bit(name, _) if *name == mem => 1,
        RExpr::Concat(parts) => parts.iter().map(|p| count_mem_reads_in_rexpr(p, mem)).sum(),
        RExpr::Mux(c, t, f) => {
            count_mem_reads_in_rexpr(c, mem)
                .max(count_mem_reads_in_rexpr(t, mem))
                .max(count_mem_reads_in_rexpr(f, mem))
        }
        _ => 0,
    }
}

fn extract_rom_table_from_mux(
    e: &RExpr<'_>,
    addr_out: &mut Option<String>,
    table: &mut BTreeMap<usize, u128>,
) -> bool {
    match e {
        RExpr::Const { val, .. } => {
            table.entry(0).or_insert(*val);
            true
        }
        RExpr::Mux(c, t, f) => {
            if let RExpr::Eq(l, r) = *c {
                let matched = match (*l, *r) {
                    (RExpr::Ident(a), RExpr::Const { val, .. })
                    | (RExpr::Const { val, .. }, RExpr::Ident(a)) => Some((*a, *val as usize)),
                    _ => None,
                };
                if let (Some((a_name, idx)), RExpr::Const { val: tval, .. }) = (matched, *t) {
                    if addr_out.is_none() {
                        *addr_out = Some(a_name.to_string());
                    }
                    table.insert(idx, *tval);
                    return extract_rom_table_from_mux(f, addr_out, table);
                }
            }
            false
        }
        _ => false,
    }
}

fn find_read_port_for_mem<'a>(rtl: &Rtl<'a>, mem: &str) -> (Option<String>, Option<&'a str>, usize) {
    let base_w = sig_width(rtl, mem).max(1);
    for (lhs, bit, rhs) in rtl.nbas.iter().chain(rtl.assigns.iter()) {
        if *lhs == mem || bit.is_some() {
            continue;
        }
        let n_reads = count_mem_reads_in_rexpr(rhs, mem);
        if n_reads > 0 {
            let lhs_w = sig_width(rtl, lhs).max(base_w * n_reads);
            let raddr = find_first_mem_index_ident(rhs, mem);
            return (raddr, Some(*lhs), lhs_w);
        }
    }
    (None, None, base_w)
}

fn find_first_mem_index_ident(e: &RExpr<'_>, mem: &str) -> Option<String> {
    match e {
        RExpr::IndexPart { name, base, .. } if *name == mem => match *base {
            RExpr::Ident(a) => Some((*a).to_string()),
            RExpr::Concat(parts) => parts.iter().find_map(|p| match p {
                RExpr::Ident(a) => Some((*a).to_string()),
                _ => None,
            }),
            _ => None,
        },
        RExpr::Concat(parts) => parts.iter().find_map(|p| find_first_mem_index_ident(p, mem)),
        RExpr::Mux(c, t, f) => find_first_mem_index_ident(c, mem)
            .or_else(|| find_first_mem_index_ident(t, mem))
            .or_else(|| find_first_mem_index_ident(f, mem)),
        _ => None,
    }
}

pub(crate) fn apply_ug901_ram_rom_pass<'a>(
    rtl: &mut Rtl<'a>,
    d: &mut Design,
    clk: &str,
    ug: &Ug901ModuleAttrs,
    arena: &'a Bump,
    lowered_unpacked: &mut HashSet<String>,
    n_bram: &mut usize,
) {
    // 1. Check for synchronous case-based ROMs with `rom_style = "block" | "distributed"` or `ram_style`.
    let mut rom_removed_nbas: HashSet<&'a str> = HashSet::new();
    for (lhs, bit, rhs) in &rtl.nbas {
        if !matches!(bit, None | Some(0)) || sig_depth(rtl, lhs) > 0 {
            continue;
        }
        let eff = ug.effective_for(lhs);
        if eff.rom_style.is_none() && eff.ram_style.is_none() {
            continue;
        }
        let core = peel_sync_reset_or_en(rhs, lhs);
        let mut addr_name = None;
        let mut table = BTreeMap::new();
        if extract_rom_table_from_mux(core, &mut addr_name, &mut table) && table.len() >= 2 {
            if eff.rom_style == Some(RomStyleMode::Distributed)
                || eff.ram_style == Some(RamStyleMode::Distributed)
            {
                d.attrs.set("ROM_STYLE", "DISTRIBUTED");
                continue;
            }
            if eff.rom_style == Some(RomStyleMode::Block)
                || eff.ram_style == Some(RamStyleMode::Block)
            {
                let cell = format!("u_bram{}", *n_bram);
                *n_bram += 1;
                let w = sig_width(rtl, lhs).max(1);
                let bw = clamp_bram_width(w);
                let depth = table.keys().max().copied().unwrap_or(0) + 1;
                let mut words = vec![0u64; depth.max(1).min(1024)];
                for (k, v) in &table {
                    if *k < words.len() {
                        words[*k] = *v as u64;
                    }
                }
                let hex = words
                    .iter()
                    .map(|x| format!("{x:x}"))
                    .collect::<Vec<_>>()
                    .join(",");
                d.add_cell(
                    &cell,
                    CellKind::Bram18e1 {
                        read_width_a: bw,
                        read_width_b: bw,
                        write_width_a: bw,
                        write_width_b: bw,
                    },
                );
                d.connect(clk, &cell, "CLKARDCLK");
                if let Some(a) = &addr_name {
                    d.connect(a, &cell, "ADDRARDADDR");
                }
                d.connect(*lhs, &cell, "DOADO");
                let _ = d.set_cell_attr(&cell, "INIT", hex);
                let _ = d.set_cell_attr(&cell, "ROM_STYLE", "BLOCK");
                d.attrs.set("ROM_STYLE", "BLOCK");
                rom_removed_nbas.insert(*lhs);
            }
        }
    }
    if !rom_removed_nbas.is_empty() {
        rtl.nbas.retain(|(lhs, _, _)| !rom_removed_nbas.contains(lhs));
    }

    // 2. Process unpacked memories (`depth > 0`) according to `ram_style` / `rom_style`,
    //    byte-write enables, and asymmetric aspect ratios.
    let mem_sigs: Vec<Signal<'a>> = rtl
        .signals
        .iter()
        .filter(|s| s.depth > 0 && !lowered_unpacked.contains(s.name))
        .cloned()
        .collect();

    for sig in mem_sigs {
        let mem = sig.name;
        let eff = ug.effective_for(mem);
        let depth = sig.depth.max(1);
        let base_w = sig.width.max(1);

        // 2a. `ram_style = "distributed"` or `rom_style = "distributed"` -> LUTRAM / LUTROM (no Bram18e1).
        if eff.ram_style == Some(RamStyleMode::Distributed)
            || eff.rom_style == Some(RomStyleMode::Distributed)
        {
            if eff.rom_style == Some(RomStyleMode::Distributed) {
                d.attrs.set("ROM_STYLE", "DISTRIBUTED");
            } else {
                d.attrs.set("RAM_STYLE", "DISTRIBUTED");
            }
            let (raddr_opt, dout_opt, _) = find_read_port_for_mem(rtl, mem);
            let out_sig = dout_opt.unwrap_or(mem);
            let raddr = raddr_opt.unwrap_or_else(|| "addr".to_string());
            let addr_w = sig_width(rtl, &raddr).max(1);
            let init_map = rtl.mem_inits.get(mem);

            for bit in 0..base_w.min(32) {
                let mut acc: Option<Expr> = None;
                for word in 0..depth.min(16) {
                    let m = addr_match_expr(&raddr, addr_w, word, None, arena);
                    let src_e = if let Some(im) = init_map {
                        let v = im.get(&word).copied().unwrap_or(0);
                        Expr::Const((v >> bit) & 1 == 1)
                    } else {
                        let qn = unpacked_word_q(mem, word, base_w, bit);
                        Expr::Var(arena.alloc_str(&qn))
                    };
                    let term = Expr::And(arena.alloc(m), arena.alloc(src_e));
                    acc = Some(match acc {
                        None => term,
                        Some(p) => Expr::Or(arena.alloc(p), arena.alloc(term)),
                    });
                }
                if let Some(mux_e) = acc {
                    let out_net = bit_name(out_sig, base_w, bit);
                    let lcell = format!("u_lutram_{mem}_{bit}");
                    if !emit_small_lut(d, &lcell, &out_net, &mux_e) {
                        let aig = Aig::from_expr(&mux_e);
                        let init = aig.flowmap_lut6();
                        d.add_cell(&lcell, CellKind::Lut6 { init });
                        d.connect(&out_net, &lcell, "O");
                        for (pin, pi) in aig.pis.iter().take(6).enumerate() {
                            d.connect(pi, &lcell, &format!("I{pin}"));
                        }
                    }
                    let _ = d.set_cell_attr(&lcell, "RAM_STYLE", "DISTRIBUTED");
                }
            }
            lowered_unpacked.insert(mem.to_string());
            if let Some(dout) = dout_opt {
                rtl.nbas.retain(|(l, _, _)| *l != dout && *l != mem);
                rtl.assigns.retain(|(l, _, _)| *l != dout);
            } else {
                rtl.nbas.retain(|(l, _, _)| *l != mem);
            }
            continue;
        }

        // 2b. `ram_style = "registers"` -> synthesize HFFs per word/bit + LUT read mux (no Bram18e1).
        if eff.ram_style == Some(RamStyleMode::Registers) {
            d.attrs.set("RAM_STYLE", "REGISTERS");
            let (raddr_opt, dout_opt, _) = find_read_port_for_mem(rtl, mem);
            let out_sig = dout_opt.unwrap_or(mem);
            let raddr = raddr_opt.unwrap_or_else(|| "addr".to_string());
            let addr_w = sig_width(rtl, &raddr).max(1);

            for word in 0..depth.min(32) {
                for bit in 0..base_w.min(32) {
                    let qn = unpacked_word_q(mem, word, base_w, bit);
                    let ff = format!("u_reg_ram_{mem}_w{word}_{bit}");
                    d.add_cell(&ff, CellKind::Hff);
                    d.connect(clk, &ff, "CLK");
                    d.connect(&qn, &ff, "D");
                    d.connect(&qn, &ff, "Q");
                    let _ = d.set_cell_attr(&ff, "RAM_STYLE", "REGISTERS");
                }
            }
            for bit in 0..base_w.min(32) {
                let mut acc: Option<Expr> = None;
                for word in 0..depth.min(16) {
                    let m = addr_match_expr(&raddr, addr_w, word, None, arena);
                    let qn = unpacked_word_q(mem, word, base_w, bit);
                    let term = Expr::And(arena.alloc(m), arena.alloc(Expr::Var(arena.alloc_str(&qn))));
                    acc = Some(match acc {
                        None => term,
                        Some(p) => Expr::Or(arena.alloc(p), arena.alloc(term)),
                    });
                }
                if let Some(mux_e) = acc {
                    let out_net = bit_name(out_sig, base_w, bit);
                    let lcell = format!("u_reg_ram_mux_{mem}_{bit}");
                    let _ = emit_small_lut(d, &lcell, &out_net, &mux_e);
                }
            }
            lowered_unpacked.insert(mem.to_string());
            if let Some(dout) = dout_opt {
                rtl.nbas.retain(|(l, _, _)| *l != dout && *l != mem);
                rtl.assigns.retain(|(l, _, _)| *l != dout);
            } else {
                rtl.nbas.retain(|(l, _, _)| *l != mem);
            }
            continue;
        }

        // 2c. Inspect writes to `mem` for byte-write enables (`bit = Some(lane_lo)`) and multi-writes.
        let mut waddr_net: Option<String> = None;
        let mut wdata_net: Option<String> = None;
        let mut byte_we_nets: Vec<String> = Vec::new();
        let mut write_lanes = 0usize;
        let mut lane_width = base_w;

        for (lhs, bit, rhs) in &rtl.nbas {
            if *lhs != mem {
                continue;
            }
            let (we_opt, payload) = match rhs {
                RExpr::Mux(c, t, _) => (Some(*c), *t),
                other => (None, other),
            };
            if let RExpr::WordAt { addr, data } = payload {
                write_lanes += 1;
                if waddr_net.is_none() {
                    waddr_net = match *addr {
                        RExpr::Ident(a) => Some((*a).to_string()),
                        RExpr::Concat(parts) => parts.iter().find_map(|p| match p {
                            RExpr::Ident(a) => Some((*a).to_string()),
                            _ => None,
                        }),
                        _ => None,
                    };
                }
                match *data {
                    RExpr::Ident(dn) => {
                        if wdata_net.is_none() {
                            wdata_net = Some((*dn).to_string());
                        }
                        lane_width = sig_width(rtl, dn).max(1);
                    }
                    RExpr::Range(dn, lo, hi) => {
                        if wdata_net.is_none() {
                            wdata_net = Some((*dn).to_string());
                        }
                        lane_width = hi.saturating_sub(*lo).saturating_add(1).max(1);
                    }
                    RExpr::IndexPart {
                        name: dn, width, ..
                    } => {
                        if wdata_net.is_none() {
                            wdata_net = Some((*dn).to_string());
                        }
                        lane_width = (*width).max(1);
                    }
                    _ => {}
                }
                if let Some(we_e) = we_opt {
                    let we_name = match we_e {
                        RExpr::Ident(w) => Some((*w).to_string()),
                        RExpr::Bit(w, idx) => Some(format!("{w}_{idx}")),
                        _ => None,
                    };
                    if let Some(wn) = we_name {
                        if !byte_we_nets.contains(&wn) {
                            byte_we_nets.push(wn);
                        }
                    }
                } else if bit.is_some() {
                    byte_we_nets.push(format!("{mem}_we_{}", bit.unwrap_or(0)));
                }
            }
        }

        let (raddr_opt, dout_opt, read_port_w) = find_read_port_for_mem(rtl, mem);
        let write_total_w = if write_lanes > 1 {
            write_lanes * lane_width
        } else {
            base_w
        };
        // A BRAM read is registered: only a clocked (NBA) read port may make
        // an asymmetric Bram18e1. A comb `assign` read stays fabric.
        let read_is_sync = dout_opt.map_or(false, |o| rtl.nbas.iter().any(|(l, _, _)| *l == o));
        let is_asymmetric = read_is_sync && read_port_w != write_total_w;
        let has_byte_we = byte_we_nets.len() > 1 || (write_lanes > 1);
        let is_ultra = eff.ram_style == Some(RamStyleMode::Ultra);
        let is_block = eff.ram_style == Some(RamStyleMode::Block)
            || eff.rom_style == Some(RomStyleMode::Block)
            || sig.force_bram;

        if is_ultra || is_block || has_byte_we || is_asymmetric {
            let cell = format!("u_bram{}", *n_bram);
            *n_bram += 1;
            let r_bw = clamp_bram_width(read_port_w);
            let w_bw = clamp_bram_width(write_total_w);
            d.add_cell(
                &cell,
                CellKind::Bram18e1 {
                    read_width_a: r_bw,
                    read_width_b: r_bw,
                    write_width_a: w_bw,
                    write_width_b: w_bw,
                },
            );
            d.connect(clk, &cell, "CLKARDCLK");
            if let Some(wa) = &waddr_net {
                d.connect(wa, &cell, "ADDRARDADDR");
            } else if let Some(ra) = &raddr_opt {
                d.connect(ra, &cell, "ADDRARDADDR");
            }
            if let Some(ra) = &raddr_opt {
                d.connect(ra, &cell, "ADDRBWRADDR");
            }
            if let Some(wd) = &wdata_net {
                d.connect(wd, &cell, "DIADI");
            }
            let dout_net = dout_opt
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("{mem}_dout"));
            d.connect(&dout_net, &cell, "DOADO");

            for (lane_i, we_net) in byte_we_nets.iter().enumerate() {
                if lane_i < 2 {
                    d.connect(we_net, &cell, &format!("WEA[{lane_i}]"));
                }
                if lane_i < 4 {
                    d.connect(we_net, &cell, &format!("WEBWE[{lane_i}]"));
                }
            }
            if has_byte_we {
                let _ = d.set_cell_attr(&cell, "BYTE_WRITE_WIDTH", lane_width.to_string());
                let _ = d.set_cell_attr(&cell, "WE_WIDTH", byte_we_nets.len().max(write_lanes).to_string());
                d.attrs.set("BYTE_WRITE_ENABLE", "1");
            }
            if is_asymmetric {
                let _ = d.set_cell_attr(&cell, "READ_WIDTH_A", r_bw.to_string());
                let _ = d.set_cell_attr(&cell, "WRITE_WIDTH_A", w_bw.to_string());
                d.attrs.set("ASYMMETRIC_BRAM", "1");
            }
            if is_ultra {
                let _ = d.set_cell_attr(&cell, "RAM_STYLE", "ULTRA");
                d.attrs.set("RAM_STYLE", "ULTRA");
            } else if eff.rom_style == Some(RomStyleMode::Block) {
                let _ = d.set_cell_attr(&cell, "ROM_STYLE", "BLOCK");
                d.attrs.set("ROM_STYLE", "BLOCK");
            } else {
                let _ = d.set_cell_attr(&cell, "RAM_STYLE", "BLOCK");
                d.attrs.set("RAM_STYLE", "BLOCK");
            }

            let mut words = vec![0u64; depth.max(1).min(1024)];
            if let Some(init) = rtl.mem_inits.get(mem) {
                for (addr, val) in init {
                    if *addr < words.len() {
                        words[*addr] = *val as u64;
                    }
                }
            }
            let hex = words
                .iter()
                .map(|w| format!("{w:x}"))
                .collect::<Vec<_>>()
                .join(",");
            let _ = d.set_cell_attr(&cell, "INIT", hex);

            lowered_unpacked.insert(mem.to_string());
            rtl.nbas.retain(|(l, _, _)| *l != mem);
            if let Some(dout) = dout_opt {
                rtl.nbas.retain(|(l, _, _)| *l != dout);
                rtl.assigns.retain(|(l, _, _)| *l != dout);
            }
        }
    }
}
