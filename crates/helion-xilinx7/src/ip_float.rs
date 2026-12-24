//! Floating-point operator (`floating_point` 7.1, PG060) from its `.xci`:
//! - Operations: add, subtract (or both via `s_axis_operation_tdata`), multiply,
//!   divide, square root, compare, fixed-to-float, float-to-fixed, float-to-float
//! - Any IEEE-like `(width, fraction_width)` precision
//! - Non-blocking (`C_THROTTLE_SCHEME = 3`) and blocking (`tready` backpressure
//!   with independent channel skid registers) AXI4-Stream interfaces
//! - Optional `aclken` and `aresetn`
//! - IEEE-754 round-to-nearest-even, subnormals flushed to zero, infinity/NaN handling

use super::Ip;
use std::collections::HashMap;
use std::fmt::Write;

#[derive(Clone, Copy, PartialEq, Eq)]
enum OpKind {
    AddSub { add: bool, sub: bool },
    Mul,
    Div,
    Sqrt,
    Compare,
    FixToFlt,
    FltToFix,
    FltToFlt,
}

pub fn floating_point(name: &str, p: &HashMap<String, String>) -> Result<Ip, String> {
    let get = |k: &str| p.get(k).map(|v| v.trim()).ok_or_else(|| format!("the .xci has no {k}"));
    let int = |k: &str| get(k)?.parse::<u64>().map_err(|_| format!("{k} is not a number"));
    let opt_int = |k: &str, d: u64| p.get(k).and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(d);
    let on = |k: &str| p.get(k).is_some_and(|v| v.trim() == "1");

    for k in [
        "C_HAS_UNDERFLOW",
        "C_HAS_OVERFLOW",
        "C_HAS_INVALID_OP",
        "C_HAS_DIVIDE_BY_ZERO",
        "C_HAS_A_TUSER",
        "C_HAS_A_TLAST",
        "C_HAS_B_TUSER",
        "C_HAS_B_TLAST",
        "C_HAS_OPERATION_TUSER",
        "C_HAS_OPERATION_TLAST",
    ] {
        if on(k) {
            return Err(format!("option {k} is not supported yet (HELION_GAPS G188)"));
        }
    }

    let add = on("C_HAS_ADD");
    let sub = on("C_HAS_SUBTRACT");
    let mul = on("C_HAS_MULTIPLY");
    let div = on("C_HAS_DIVIDE");
    let sqrt = on("C_HAS_SQRT");
    let cmp = on("C_HAS_COMPARE");
    let fix2flt = on("C_HAS_FIX_TO_FLT");
    let flt2fix = on("C_HAS_FLT_TO_FIX");
    let flt2flt = on("C_HAS_FLT_TO_FLT");

    let active_groups = (add || sub) as u8 + mul as u8 + div as u8 + sqrt as u8 + cmp as u8 + fix2flt as u8 + flt2fix as u8 + flt2flt as u8;
    if active_groups != 1 {
        let what = p
            .iter()
            .filter(|(k, v)| k.starts_with("C_HAS_") && v.trim() == "1")
            .map(|(k, _)| k.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!("unsupported combination of operations: {what} (HELION_GAPS G188)"));
    }

    let op = if add || sub {
        OpKind::AddSub { add, sub }
    } else if mul {
        OpKind::Mul
    } else if div {
        OpKind::Div
    } else if sqrt {
        OpKind::Sqrt
    } else if cmp {
        OpKind::Compare
    } else if fix2flt {
        OpKind::FixToFlt
    } else if flt2fix {
        OpKind::FltToFix
    } else {
        OpKind::FltToFlt
    };

    let two_ops = matches!(op, OpKind::AddSub { .. } | OpKind::Mul | OpKind::Div | OpKind::Compare);
    let has_op_chan = match op {
        OpKind::AddSub { add: true, sub: true } => true,
        OpKind::Compare => opt_int("C_COMPARE_OPERATION", 8) == 0,
        _ => false,
    };

    let aw = int("C_A_WIDTH")?;
    let af = int("C_A_FRACTION_WIDTH")?;
    let bw = opt_int("C_B_WIDTH", aw);
    let bf = opt_int("C_B_FRACTION_WIDTH", af);
    let rw = int("C_RESULT_WIDTH")?;
    let rf = int("C_RESULT_FRACTION_WIDTH")?;

    if two_ops && (bw != aw || bf != af) {
        return Err("operands of different precisions are not supported yet (HELION_GAPS G188)".into());
    }
    if matches!(op, OpKind::AddSub { .. } | OpKind::Mul | OpKind::Div) && (rw != aw || rf != af) {
        return Err("operands and result of different precisions are not supported yet (HELION_GAPS G188)".into());
    }
    let check_flt = |w: u64, f: u64| -> Result<(), String> {
        if f < 4 || f >= w {
            return Err(format!("a {w}-bit float with a {f}-bit fraction is not valid"));
        }
        Ok(())
    };
    match op {
        OpKind::FixToFlt => {
            if aw < 2 {
                return Err(format!("C_A_WIDTH={aw} too narrow for fix_to_flt"));
            }
            check_flt(rw, rf)?;
        }
        OpKind::FltToFix => {
            check_flt(aw, af)?;
            if rw < 2 {
                return Err(format!("C_RESULT_WIDTH={rw} too narrow for flt_to_fix"));
            }
        }
        OpKind::Compare => check_flt(aw, af)?,
        OpKind::FltToFlt => {
            check_flt(aw, af)?;
            check_flt(rw, rf)?;
        }
        _ => check_flt(aw, af)?,
    }

    let lat = int("C_LATENCY")?;
    let ce = on("C_HAS_ACLKEN");
    let aresetn = on("C_HAS_ARESETN");
    let blocking = int("C_THROTTLE_SCHEME")? != 3 || on("C_HAS_RESULT_TREADY");

    let out_w = if op == OpKind::Compare { 8 } else { rw };

    let ports = std::cell::RefCell::new(vec!["input aclk".to_string()]);
    let mut inputs = vec!["aclk".to_string()];
    let mut outputs = Vec::new();
    let mut add_in = |decl: String, n: &str| {
        ports.borrow_mut().push(decl);
        inputs.push(n.to_string());
    };
    let mut add_out = |decl: String, n: &str| {
        ports.borrow_mut().push(decl);
        outputs.push(n.to_string());
    };
    if ce {
        add_in("input aclken".into(), "aclken");
    }
    if aresetn {
        add_in("input aresetn".into(), "aresetn");
    }

    let mut chans = vec![("a", aw)];
    if two_ops {
        chans.push(("b", bw));
    }
    if has_op_chan {
        chans.push(("operation", 8));
    }
    for (ch, w) in &chans {
        add_in(format!("input s_axis_{ch}_tvalid"), &format!("s_axis_{ch}_tvalid"));
        if blocking {
            add_out(format!("output s_axis_{ch}_tready"), &format!("s_axis_{ch}_tready"));
        }
        add_in(format!("input [{}:0] s_axis_{ch}_tdata", w - 1), &format!("s_axis_{ch}_tdata"));
    }
    add_out("output m_axis_result_tvalid".into(), "m_axis_result_tvalid");
    if blocking {
        add_in("input m_axis_result_tready".into(), "m_axis_result_tready");
    }
    add_out(format!("output [{}:0] m_axis_result_tdata", out_w - 1), "m_axis_result_tdata");

    let mut body = String::new();
    let is_fsm = blocking && matches!(op, OpKind::Div | OpKind::Sqrt);
    if is_fsm {
        let _ = writeln!(body, "  reg fsm_busy = 1'b0, fsm_v = 1'b0;");
    }

    // Channel staging (direct wires in non-blocking, skid-buffered in blocking).
    if blocking {
        let mut avail = Vec::new();
        for (ch, w) in &chans {
            let _ = writeln!(body, "  reg {ch}_held = 1'b0;");
            let _ = writeln!(body, "  reg [{}:0] {ch}_hold = 0;", w - 1);
            let _ = writeln!(body, "  wire {ch}_v = {ch}_held | s_axis_{ch}_tvalid;");
            let _ = writeln!(body, "  wire [{}:0] {ch}_d = {ch}_held ? {ch}_hold : s_axis_{ch}_tdata;", w - 1);
            avail.push(format!("{ch}_v"));
        }
        let en = if ce { "aclken" } else { "1'b1" };
        let busy_g = if is_fsm { " & ~fsm_busy" } else { "" };
        let _ = writeln!(body, "  wire pipe_en = {en} & (~m_axis_result_tvalid | m_axis_result_tready){busy_g};");
        let _ = writeln!(body, "  wire in_fire = {} & pipe_en;", avail.join(" & "));
        for (ch, _) in &chans {
            let _ = writeln!(body, "  assign s_axis_{ch}_tready = {en} & ~{ch}_held;");
            let rst_stmt = if aresetn { "if (!aresetn) begin {ch}_held <= 1'b0; end else " } else { "" }.replace("{ch}", ch);
            let _ = writeln!(
                body,
                "  always @(posedge aclk) {rst_stmt}if ({en}) begin\n\
                 \x20   if (in_fire) {ch}_held <= 1'b0;\n\
                 \x20   else if (s_axis_{ch}_tvalid & s_axis_{ch}_tready) begin {ch}_held <= 1'b1; {ch}_hold <= s_axis_{ch}_tdata; end\n\
                 \x20 end"
            );
        }
    } else {
        for (ch, w) in &chans {
            let _ = writeln!(body, "  wire {ch}_v = s_axis_{ch}_tvalid;");
            let _ = writeln!(body, "  wire [{}:0] {ch}_d = s_axis_{ch}_tdata;", w - 1);
        }
    }

    let valid_in: String = chans.iter().map(|(c, _)| format!("{c}_v")).collect::<Vec<_>>().join(" & ");

    // Combinational IEEE-754 operation computing `reg [out_w-1:0] r`.
    let _ = writeln!(body, "  reg [{}:0] r;", out_w - 1);

    match op {
        OpKind::AddSub { sub, .. } => {
            let (e, m) = (aw - af, af - 1);
            let ones = format!("{{{e}{{1'b1}}}}");
            let nan = format!("{{1'b0, {ones}, 1'b1, {}'d0}}", m - 1);
            let op_bit = if has_op_chan { "operation_d[0]" } else if sub { "1'b1" } else { "1'b0" };
            let _ = writeln!(
                body,
                "  wire [{w1}:0] a = a_d, b = b_d;\n\
                 \x20 wire [{e1}:0] ea = a[{w2}:{m}], eb = b[{w2}:{m}];\n\
                 \x20 wire az = ea == 0, bz = eb == 0;\n\
                 \x20 wire ai = &ea & ~|a[{m1}:0], bi = &eb & ~|b[{m1}:0];\n\
                 \x20 wire an = &ea & |a[{m1}:0], bn = &eb & |b[{m1}:0];\n\
                 \x20 wire [{m}:0] ma = az ? {m1p}'d0 : {{1'b1, a[{m1}:0]}}, mb = bz ? {m1p}'d0 : {{1'b1, b[{m1}:0]}};\n\
                 \x20 wire sa = a[{w1}], sb = b[{w1}] ^ {op_bit};\n\
                 \x20 wire swap = {{eb, mb}} > {{ea, ma}};\n\
                 \x20 wire s1 = swap ? sb : sa, s2 = swap ? sa : sb;\n\
                 \x20 wire [{e1}:0] e1 = swap ? eb : ea, e2 = swap ? ea : eb;\n\
                 \x20 wire [{m}:0] m1 = swap ? mb : ma, m2 = swap ? ma : mb;\n\
                 \x20 wire [{e1}:0] d = e1 - e2;\n\
                 \x20 reg signed [{e1p}:0] x;\n\
                 \x20 reg [{m1p}:0] mr;\n\
                 \x20 reg g, st;\n\
                 \x20 reg [{m3}:0] xb;\n\
                 \x20 reg [{m4}:0] s;\n\
                 \x20 integer i;\n\
                 \x20 reg [5:0] lzc;\n\
                 \x20 always @* begin\n\
                 \x20   if (d >= {m4}) begin xb = 0; st = |m2; end\n\
                 \x20   else begin\n\
                 \x20     xb = {{m2, 3'b000}} >> d;\n\
                 \x20     st = |({{m2, 3'b000}} & (({m4}'d1 << d) - {m4}'d1));\n\
                 \x20   end\n\
                 \x20   xb[0] = xb[0] | st;\n\
                 \x20   s = s1 == s2 ? {{1'b0, m1, 3'b000}} + xb : {{1'b0, m1, 3'b000}} - xb;\n\
                 \x20   x = $signed({{2'b00, e1}});\n\
                 \x20   lzc = 0;\n\
                 \x20   for (i = 0; i <= {m3}; i = i + 1) if (s[i]) lzc = {m3} - i;\n\
                 \x20   if (s[{m4}]) begin s = {{1'b0, s[{m4}:2], s[1] | s[0]}}; x = x + 1; end\n\
                 \x20   else if (s != 0) begin s = s << lzc; x = x - $signed({{1'b0, lzc}}); end\n\
                 \x20   mr = {{1'b0, s[{m3}:3]}}; g = s[2]; st = s[1] | s[0];\n\
                 \x20   mr = mr + (g & (st | mr[0]));\n\
                 \x20   if (mr[{m1p}]) begin mr = mr >> 1; x = x + 1; end\n\
                 \x20   if (an | bn | (ai & bi & (sa != sb))) r = {nan};\n\
                 \x20   else if (ai) r = {{sa, {ones}, {m}'d0}};\n\
                 \x20   else if (bi) r = {{sb, {ones}, {m}'d0}};\n\
                 \x20   else if (s == 0) r = {{s1 & s2, {w1}'d0}};\n\
                 \x20   else if (x <= 0) r = {{s1, {w1}'d0}};\n\
                 \x20   else if (x >= {emax}) r = {{s1, {ones}, {m}'d0}};\n\
                 \x20   else r = {{s1, x[{e1}:0], mr[{m1}:0]}};\n\
                 \x20 end",
                w1 = aw - 1, w2 = aw - 2, e1 = e - 1, e1p = e + 1,
                m1 = m - 1, m1p = m + 1, m3 = m + 3, m4 = m + 4,
                emax = (1u64 << e) - 1,
            );
        }
        OpKind::Mul => {
            let (e, m) = (aw - af, af - 1);
            let ones = format!("{{{e}{{1'b1}}}}");
            let nan = format!("{{1'b0, {ones}, 1'b1, {}'d0}}", m - 1);
            let bias = (1u64 << (e - 1)) - 1;
            let _ = writeln!(
                body,
                "  wire [{w1}:0] a = a_d, b = b_d;\n\
                 \x20 wire [{e1}:0] ea = a[{w2}:{m}], eb = b[{w2}:{m}];\n\
                 \x20 wire az = ea == 0, bz = eb == 0;\n\
                 \x20 wire ai = &ea & ~|a[{m1}:0], bi = &eb & ~|b[{m1}:0];\n\
                 \x20 wire an = &ea & |a[{m1}:0], bn = &eb & |b[{m1}:0];\n\
                 \x20 wire [{m}:0] ma = az ? {m1p}'d0 : {{1'b1, a[{m1}:0]}}, mb = bz ? {m1p}'d0 : {{1'b1, b[{m1}:0]}};\n\
                 \x20 wire sr = a[{w1}] ^ b[{w1}];\n\
                 \x20 reg [{p1}:0] pr;\n\
                 \x20 reg signed [{e1p}:0] x;\n\
                 \x20 reg [{m1p}:0] mr;\n\
                 \x20 reg g, st;\n\
                 \x20 always @* begin\n\
                 \x20   pr = ma * mb;\n\
                 \x20   x = $signed({{2'b00, ea}}) + $signed({{2'b00, eb}}) - {bias};\n\
                 \x20   if (pr[{p1}]) begin mr = {{1'b0, pr[{p1}:{m1p}]}}; g = pr[{m}]; st = |pr[{m1}:0]; x = x + 1; end\n\
                 \x20   else begin mr = {{1'b0, pr[{p2}:{m}]}}; g = pr[{m1}]; st = |pr[{m2}:0]; end\n\
                 \x20   mr = mr + (g & (st | mr[0]));\n\
                 \x20   if (mr[{m1p}]) begin mr = mr >> 1; x = x + 1; end\n\
                 \x20   if (an | bn | (ai & bz) | (bi & az)) r = {nan};\n\
                 \x20   else if (ai | bi) r = {{sr, {ones}, {m}'d0}};\n\
                 \x20   else if (az | bz | x <= 0) r = {{sr, {w1}'d0}};\n\
                 \x20   else if (x >= {emax}) r = {{sr, {ones}, {m}'d0}};\n\
                 \x20   else r = {{sr, x[{e1}:0], mr[{m1}:0]}};\n\
                 \x20 end",
                w1 = aw - 1, w2 = aw - 2, e1 = e - 1, e1p = e + 1,
                m1 = m - 1, m2 = m - 2, m1p = m + 1, p1 = 2 * m + 1, p2 = 2 * m,
                emax = (1u64 << e) - 1,
            );
        }
        OpKind::Div if blocking => {
            // Iterative restoring divider (1 bit/cycle under blocking tready backpressure).
            let (e, m) = (aw - af, af - 1);
            let ones = format!("{{{e}{{1'b1}}}}");
            let nan = format!("{{1'b0, {ones}, 1'b1, {}'d0}}", m - 1);
            let bias = (1u64 << (e - 1)) - 1;
            let qbits = m + 3;
            let en_s = if ce { "aclken" } else { "1'b1" };
            let _ = writeln!(
                body,
                "  wire [{w1}:0] a = a_d, b = b_d;\n\
                 \x20 wire [{e1}:0] ea = a[{w2}:{m}], eb = b[{w2}:{m}];\n\
                 \x20 wire az = ea == 0, bz = eb == 0;\n\
                 \x20 wire ai = &ea & ~|a[{m1}:0], bi = &eb & ~|b[{m1}:0];\n\
                 \x20 wire an = &ea & |a[{m1}:0], bn = &eb & |b[{m1}:0];\n\
                 \x20 wire [{m}:0] ma = az ? {m1p}'d0 : {{1'b1, a[{m1}:0]}}, mb = bz ? {m1p}'d0 : {{1'b1, b[{m1}:0]}};\n\
                 \x20 wire sr0 = a[{w1}] ^ b[{w1}];\n\
                 \x20 wire [1:0] sp0 = (an | bn | (ai & bi) | (az & bz)) ? 2'd3 : (ai | bz) ? 2'd2 : (az | bi) ? 2'd1 : 2'd0;\n\
                 \x20 wire signed [{e1p}:0] x0 = $signed({{2'b00, ea}}) - $signed({{2'b00, eb}}) + {bias};\n\
                 \x20 reg f_sr = 0; reg [1:0] f_sp = 0;\n\
                 \x20 reg [5:0] f_cnt = 0; reg [{m2p}:0] f_rem = 0; reg [{qb1}:0] f_qm = 0; reg [{m}:0] f_mb = 0; reg signed [{e1p}:0] f_x = 0;\n\
                 \x20 wire [{m2p}:0] f_sub = f_rem - {{2'b00, f_mb}};\n\
                 \x20 wire f_ge = f_rem >= {{2'b00, f_mb}};\n\
                 \x20 always @(posedge aclk) {}if ({en_s}) begin\n\
                 \x20   if (fsm_v && m_axis_result_tready) fsm_v <= 1'b0;\n\
                 \x20   if (!fsm_busy && in_fire) begin\n\
                 \x20     fsm_busy <= 1'b1; f_cnt <= {qb1}; f_rem <= {{2'b00, ma}}; f_qm <= 0; f_mb <= mb; f_x <= x0; f_sr <= sr0; f_sp <= sp0;\n\
                 \x20   end else if (fsm_busy) begin\n\
                 \x20     f_rem <= (f_ge ? f_sub : f_rem) << 1;\n\
                 \x20     f_qm <= {{f_qm[{qb2}:0], f_ge}};\n\
                 \x20     if (f_cnt == 0) begin fsm_busy <= 1'b0; fsm_v <= 1'b1; end else f_cnt <= f_cnt - 1;\n\
                 \x20   end\n\
                 \x20 end\n\
                 \x20 reg signed [{e1p}:0] fx; reg [{qb1}:0] fqm; reg [{m1p}:0] fmr; reg fg, fst;\n\
                 \x20 always @* begin\n\
                 \x20   fx = f_x; fqm = f_qm;\n\
                 \x20   if (!fqm[{qb1}]) begin fqm = fqm << 1; fx = fx - 1; end\n\
                 \x20   fmr = {{1'b0, fqm[{qb1}:2]}}; fg = fqm[1]; fst = fqm[0] | (f_rem != 0);\n\
                 \x20   fmr = fmr + (fg & (fst | fmr[0]));\n\
                 \x20   if (fmr[{m1p}]) begin fmr = fmr >> 1; fx = fx + 1; end\n\
                 \x20   if (f_sp == 2'd3) r = {nan};\n\
                 \x20   else if (f_sp == 2'd2) r = {{f_sr, {ones}, {m}'d0}};\n\
                 \x20   else if (f_sp == 2'd1 || fx <= 0) r = {{f_sr, {w1}'d0}};\n\
                 \x20   else if (fx >= {emax}) r = {{f_sr, {ones}, {m}'d0}};\n\
                 \x20   else r = {{f_sr, fx[{e1}:0], fmr[{m1}:0]}};\n\
                 \x20 end\n\
                 \x20 wire div_v{nst} = fsm_v;",
                if aresetn { "if (!aresetn) begin fsm_busy <= 1'b0; fsm_v <= 1'b0; end else " } else { "" },
                w1 = aw - 1, w2 = aw - 2, e1 = e - 1, e1p = e + 1,
                m1 = m - 1, m1p = m + 1, m2p = m + 2, qb1 = qbits - 1, qb2 = qbits - 2,
                emax = (1u64 << e) - 1, nst = lat.clamp(1, qbits),
            );
        }
        OpKind::Div => {
            let (e, m) = (aw - af, af - 1);
            let ones = format!("{{{e}{{1'b1}}}}");
            let nan = format!("{{1'b0, {ones}, 1'b1, {}'d0}}", m - 1);
            let bias = (1u64 << (e - 1)) - 1;
            let qbits = m + 3;
            let en_s = if blocking { "pipe_en" } else if ce { "aclken" } else { "1'b1" };
            let in_v = if blocking { "in_fire" } else { valid_in.as_str() };
            let nst = lat.clamp(1, qbits);
            let rst_chk = if aresetn { "if (!aresetn) " } else { "" };
            let _ = writeln!(
                body,
                "  wire [{w1}:0] a = a_d, b = b_d;\n\
                 \x20 wire [{e1}:0] ea = a[{w2}:{m}], eb = b[{w2}:{m}];\n\
                 \x20 wire az = ea == 0, bz = eb == 0;\n\
                 \x20 wire ai = &ea & ~|a[{m1}:0], bi = &eb & ~|b[{m1}:0];\n\
                 \x20 wire an = &ea & |a[{m1}:0], bn = &eb & |b[{m1}:0];\n\
                 \x20 wire [{m}:0] ma = az ? {m1p}'d0 : {{1'b1, a[{m1}:0]}}, mb = bz ? {m1p}'d0 : {{1'b1, b[{m1}:0]}};\n\
                 \x20 wire sr0 = a[{w1}] ^ b[{w1}];\n\
                 \x20 wire [1:0] sp0 = (an | bn | (ai & bi) | (az & bz)) ? 2'd3 : (ai | bz) ? 2'd2 : (az | bi) ? 2'd1 : 2'd0;\n\
                 \x20 wire signed [{e1p}:0] x0 = $signed({{2'b00, ea}}) - $signed({{2'b00, eb}}) + {bias};\n\
                 \x20 reg div_v0;\n\
                 \x20 reg [{m2p}:0] div_rem0;\n\
                 \x20 reg [{qb1}:0] div_qm0;\n\
                 \x20 reg [{m}:0] div_mb0;\n\
                 \x20 reg signed [{e1p}:0] div_x0;\n\
                 \x20 reg div_sr0;\n\
                 \x20 reg [1:0] div_sp0;\n\
                 \x20 always @* begin div_v0 = {in_v}; div_rem0 = {{2'b00, ma}}; div_qm0 = 0; div_mb0 = mb; div_x0 = x0; div_sr0 = sr0; div_sp0 = sp0; end",
                w1 = aw - 1, w2 = aw - 2, e1 = e - 1, e1p = e + 1,
                m1 = m - 1, m1p = m + 1, m2p = m + 2, qb1 = qbits - 1,
            );
            for s in 0..nst {
                let lo = qbits - ((s + 1) * qbits) / nst;
                let hi = qbits - (s * qbits) / nst;
                let sp = s + 1;
                let _ = writeln!(body, "  reg [{m2p}:0] c_rem{s}; reg [{qb1}:0] c_qm{s};", m2p = m + 2, qb1 = qbits - 1);
                let _ = writeln!(body, "  always @* begin");
                let _ = writeln!(body, "    c_rem{s} = div_rem{s}; c_qm{s} = div_qm{s};");
                for bit_idx in (lo..hi).rev() {
                    let _ = writeln!(
                        body,
                        "    if (c_rem{s} >= {{2'b00, div_mb{s}}}) begin c_rem{s} = c_rem{s} - {{2'b00, div_mb{s}}}; c_qm{s}[{bit_idx}] = 1'b1; end\n\
                         \x20   c_rem{s} = c_rem{s} << 1;"
                    );
                }
                let _ = writeln!(
                    body,
                    "  end\n\
                     \x20 reg div_v{sp} = 1'b0; reg [{m2p}:0] div_rem{sp} = 0; reg [{qb1}:0] div_qm{sp} = 0;\n\
                     \x20 reg [{m}:0] div_mb{sp} = 0; reg signed [{e1p}:0] div_x{sp} = 0; reg div_sr{sp} = 0; reg [1:0] div_sp{sp} = 0;\n\
                     \x20 always @(posedge aclk) {}if ({en_s}) begin\n\
                     \x20   div_v{sp} <= div_v{s}; div_rem{sp} <= c_rem{s}; div_qm{sp} <= c_qm{s};\n\
                     \x20   div_mb{sp} <= div_mb{s}; div_x{sp} <= div_x{s}; div_sr{sp} <= div_sr{s}; div_sp{sp} <= div_sp{s};\n\
                     \x20 end",
                    if aresetn { format!("if (!aresetn) div_v{sp} <= 1'b0; else ") } else { String::new() },
                    m2p = m + 2, qb1 = qbits - 1, e1p = e + 1,
                );
            }
            let _ = writeln!(
                body,
                "  reg signed [{e1p}:0] fx;\n\
                 \x20 reg [{qb1}:0] fqm;\n\
                 \x20 reg [{m1p}:0] fmr;\n\
                 \x20 reg fg, fst;\n\
                 \x20 always @* begin\n\
                 \x20   fx = div_x{nst}; fqm = div_qm{nst};\n\
                 \x20   if (!fqm[{qb1}]) begin fqm = fqm << 1; fx = fx - 1; end\n\
                 \x20   fmr = {{1'b0, fqm[{qb1}:2]}}; fg = fqm[1]; fst = fqm[0] | (div_rem{nst} != 0);\n\
                 \x20   fmr = fmr + (fg & (fst | fmr[0]));\n\
                 \x20   if (fmr[{m1p}]) begin fmr = fmr >> 1; fx = fx + 1; end\n\
                 \x20   if (div_sp{nst} == 2'd3) r = {nan};\n\
                 \x20   else if (div_sp{nst} == 2'd2) r = {{div_sr{nst}, {ones}, {m}'d0}};\n\
                 \x20   else if (div_sp{nst} == 2'd1 || fx <= 0) r = {{div_sr{nst}, {w1}'d0}};\n\
                 \x20   else if (fx >= {emax}) r = {{div_sr{nst}, {ones}, {m}'d0}};\n\
                 \x20   else r = {{div_sr{nst}, fx[{e1}:0], fmr[{m1}:0]}};\n\
                 \x20 end",
                w1 = aw - 1, e1 = e - 1, e1p = e + 1, m1 = m - 1, m1p = m + 1, qb1 = qbits - 1, emax = (1u64 << e) - 1,
            );
            let _ = rst_chk;
        }
        OpKind::Sqrt if blocking => {
            // Iterative digit-by-digit square root (1 bit/cycle under blocking tready).
            let (e, m) = (aw - af, af - 1);
            let ones = format!("{{{e}{{1'b1}}}}");
            let nan = format!("{{1'b0, {ones}, 1'b1, {}'d0}}", m - 1);
            let bias = (1u64 << (e - 1)) - 1;
            let qbits = m + 3;
            let rad_w = 2 * qbits + 2;
            let en_s = if ce { "aclken" } else { "1'b1" };
            let _ = writeln!(
                body,
                "  wire [{w1}:0] a = a_d;\n\
                 \x20 wire [{e1}:0] ea = a[{w2}:{m}];\n\
                 \x20 wire sa = a[{w1}], az = ea == 0;\n\
                 \x20 wire ai = &ea & ~|a[{m1}:0], an = &ea & |a[{m1}:0];\n\
                 \x20 wire [{m}:0] ma = az ? {m1p}'d0 : {{1'b1, a[{m1}:0]}};\n\
                 \x20 wire signed [{e1p}:0] e_unb = $signed({{2'b00, ea}}) - {bias};\n\
                 \x20 wire [1:0] sp0 = (an | (sa & ~az)) ? 2'd3 : az ? 2'd1 : ai ? 2'd2 : 2'd0;\n\
                 \x20 wire [{rw1}:0] rad_init = e_unb[0] ? ({{1'b0, ma}} << ({qb1} * 2 + 1 - {m})) : ({{2'b00, ma}} << ({qb1} * 2 - {m}));\n\
                 \x20 reg f_sa = 0; reg [1:0] f_sp = 0; reg [5:0] f_cnt = 0;\n\
                 \x20 reg [{rw1}:0] f_rad = 0, f_rem = 0; reg [{qb1}:0] f_qm = 0; reg signed [{e1p}:0] f_x = 0;\n\
                 \x20 wire [{rw1}:0] f_rem_nxt = {{f_rem[{rw3}:0], f_rad[{rw1}:{rw2}]}};\n\
                 \x20 wire [{rw1}:0] f_cand = {{f_qm[{qb3}:0], 2'b01}};\n\
                 \x20 wire f_ge = f_rem_nxt >= f_cand;\n\
                 \x20 always @(posedge aclk) {}if ({en_s}) begin\n\
                 \x20   if (fsm_v && m_axis_result_tready) fsm_v <= 1'b0;\n\
                 \x20   if (!fsm_busy && in_fire) begin\n\
                 \x20     fsm_busy <= 1'b1; f_cnt <= {qb1}; f_rad <= rad_init; f_rem <= 0; f_qm <= 0;\n\
                 \x20     f_x <= (e_unb >>> 1) + {bias}; f_sa <= sa; f_sp <= sp0;\n\
                 \x20   end else if (fsm_busy) begin\n\
                 \x20     f_rem <= f_ge ? (f_rem_nxt - f_cand) : f_rem_nxt;\n\
                 \x20     f_qm <= {{f_qm[{qb2}:0], f_ge}};\n\
                 \x20     f_rad <= f_rad << 2;\n\
                 \x20     if (f_cnt == 0) begin fsm_busy <= 1'b0; fsm_v <= 1'b1; end else f_cnt <= f_cnt - 1;\n\
                 \x20   end\n\
                 \x20 end\n\
                 \x20 reg signed [{e1p}:0] sx; reg [{m1p}:0] smr; reg sg, sst;\n\
                 \x20 always @* begin\n\
                 \x20   sx = f_x;\n\
                 \x20   smr = {{1'b0, f_qm[{qb1}:2]}}; sg = f_qm[1]; sst = f_qm[0] | (f_rem != 0);\n\
                 \x20   smr = smr + (sg & (sst | smr[0]));\n\
                 \x20   if (smr[{m1p}]) begin smr = smr >> 1; sx = sx + 1; end\n\
                 \x20   if (f_sp == 2'd3) r = {nan};\n\
                 \x20   else if (f_sp == 2'd1) r = {{f_sa, {w1}'d0}};\n\
                 \x20   else if (f_sp == 2'd2) r = {{1'b0, {ones}, {m}'d0}};\n\
                 \x20   else r = {{1'b0, sx[{e1}:0], smr[{m1}:0]}};\n\
                 \x20 end\n\
                 \x20 wire sq_v{nst} = fsm_v;",
                if aresetn { "if (!aresetn) begin fsm_busy <= 1'b0; fsm_v <= 1'b0; end else " } else { "" },
                w1 = aw - 1, w2 = aw - 2, e1 = e - 1, e1p = e + 1,
                m1 = m - 1, m1p = m + 1, qb1 = qbits - 1, qb2 = qbits - 2, qb3 = qbits - 3,
                rw1 = rad_w - 1, rw2 = rad_w - 2, rw3 = rad_w - 3, nst = lat.clamp(1, qbits),
            );
        }
        OpKind::Sqrt => {
            let (e, m) = (aw - af, af - 1);
            let ones = format!("{{{e}{{1'b1}}}}");
            let nan = format!("{{1'b0, {ones}, 1'b1, {}'d0}}", m - 1);
            let bias = (1u64 << (e - 1)) - 1;
            let qbits = m + 3;
            let rad_w = 2 * qbits + 2;
            let en_s = if blocking { "pipe_en" } else if ce { "aclken" } else { "1'b1" };
            let in_v = if blocking { "in_fire" } else { valid_in.as_str() };
            let nst = lat.clamp(1, qbits);
            let _ = writeln!(
                body,
                "  wire [{w1}:0] a = a_d;\n\
                 \x20 wire [{e1}:0] ea = a[{w2}:{m}];\n\
                 \x20 wire sa = a[{w1}], az = ea == 0;\n\
                 \x20 wire ai = &ea & ~|a[{m1}:0], an = &ea & |a[{m1}:0];\n\
                 \x20 wire [{m}:0] ma = az ? {m1p}'d0 : {{1'b1, a[{m1}:0]}};\n\
                 \x20 wire signed [{e1p}:0] e_unb = $signed({{2'b00, ea}}) - {bias};\n\
                 \x20 wire [1:0] sp0 = (an | (sa & ~az)) ? 2'd3 : az ? 2'd1 : ai ? 2'd2 : 2'd0;\n\
                 \x20 wire [{rw1}:0] rad_init = e_unb[0] ? ({{1'b0, ma}} << ({qb1} * 2 + 1 - {m})) : ({{2'b00, ma}} << ({qb1} * 2 - {m}));\n\
                 \x20 reg sq_v0; reg [{rw1}:0] sq_rad0, sq_rem0; reg [{qb1}:0] sq_qm0;\n\
                 \x20 reg signed [{e1p}:0] sq_x0; reg sq_sa0; reg [1:0] sq_sp0;\n\
                 \x20 always @* begin sq_v0 = {in_v}; sq_rad0 = rad_init; sq_rem0 = 0; sq_qm0 = 0; sq_x0 = (e_unb >>> 1) + {bias}; sq_sa0 = sa; sq_sp0 = sp0; end",
                w1 = aw - 1, w2 = aw - 2, e1 = e - 1, e1p = e + 1,
                m1 = m - 1, m1p = m + 1, qb1 = qbits - 1, rw1 = rad_w - 1,
            );
            for s in 0..nst {
                let lo = qbits - ((s + 1) * qbits) / nst;
                let hi = qbits - (s * qbits) / nst;
                let sp = s + 1;
                let _ = writeln!(body, "  reg [{rw1}:0] cs_rem{s}, cs_cand{s}; reg [{qb1}:0] cs_qm{s};", rw1 = rad_w - 1, qb1 = qbits - 1);
                let _ = writeln!(body, "  always @* begin");
                let _ = writeln!(body, "    cs_rem{s} = sq_rem{s}; cs_qm{s} = sq_qm{s};");
                for bit_idx in (lo..hi).rev() {
                    let b_hi = 2 * bit_idx + 1;
                    let b_lo = 2 * bit_idx;
                    let _ = writeln!(
                        body,
                        "    cs_rem{s} = {{cs_rem{s}[{rw3}:0], sq_rad{s}[{b_hi}:{b_lo}]}};\n\
                         \x20   cs_cand{s} = {{cs_qm{s}[{qb3}:0], 2'b01}};\n\
                         \x20   cs_qm{s} = cs_qm{s} << 1;\n\
                         \x20   if (cs_rem{s} >= cs_cand{s}) begin cs_rem{s} = cs_rem{s} - cs_cand{s}; cs_qm{s}[0] = 1'b1; end",
                        rw3 = rad_w - 3, qb3 = qbits - 3,
                    );
                }
                let _ = writeln!(
                    body,
                    "  end\n\
                     \x20 reg sq_v{sp} = 1'b0; reg [{rw1}:0] sq_rad{sp} = 0, sq_rem{sp} = 0; reg [{qb1}:0] sq_qm{sp} = 0;\n\
                     \x20 reg signed [{e1p}:0] sq_x{sp} = 0; reg sq_sa{sp} = 0; reg [1:0] sq_sp{sp} = 0;\n\
                     \x20 always @(posedge aclk) {}if ({en_s}) begin\n\
                     \x20   sq_v{sp} <= sq_v{s}; sq_rad{sp} <= sq_rad{s}; sq_rem{sp} <= cs_rem{s}; sq_qm{sp} <= cs_qm{s};\n\
                     \x20   sq_x{sp} <= sq_x{s}; sq_sa{sp} <= sq_sa{s}; sq_sp{sp} <= sq_sp{s};\n\
                     \x20 end",
                    if aresetn { format!("if (!aresetn) sq_v{sp} <= 1'b0; else ") } else { String::new() },
                    rw1 = rad_w - 1, qb1 = qbits - 1, e1p = e + 1,
                );
            }
            let _ = writeln!(
                body,
                "  reg signed [{e1p}:0] sx;\n\
                 \x20 reg [{m1p}:0] smr;\n\
                 \x20 reg sg, sst;\n\
                 \x20 always @* begin\n\
                 \x20   sx = sq_x{nst};\n\
                 \x20   smr = {{1'b0, sq_qm{nst}[{qb1}:2]}}; sg = sq_qm{nst}[1]; sst = sq_qm{nst}[0] | (sq_rem{nst} != 0);\n\
                 \x20   smr = smr + (sg & (sst | smr[0]));\n\
                 \x20   if (smr[{m1p}]) begin smr = smr >> 1; sx = sx + 1; end\n\
                 \x20   if (sq_sp{nst} == 2'd3) r = {nan};\n\
                 \x20   else if (sq_sp{nst} == 2'd1) r = {{sq_sa{nst}, {w1}'d0}};\n\
                 \x20   else if (sq_sp{nst} == 2'd2) r = {{1'b0, {ones}, {m}'d0}};\n\
                 \x20   else r = {{1'b0, sx[{e1}:0], smr[{m1}:0]}};\n\
                 \x20 end",
                w1 = aw - 1, e1 = e - 1, e1p = e + 1, m1 = m - 1, m1p = m + 1, qb1 = qbits - 1,
            );
        }
        OpKind::Compare => {
            let (e, m) = (aw - af, af - 1);
            let cmp_op = opt_int("C_COMPARE_OPERATION", 8);
            let _ = writeln!(
                body,
                "  wire [{w1}:0] a = a_d, b = b_d;\n\
                 \x20 wire [{e1}:0] ea = a[{w2}:{m}], eb = b[{w2}:{m}];\n\
                 \x20 wire az = ea == 0, bz = eb == 0;\n\
                 \x20 wire an = &ea & |a[{m1}:0], bn = &eb & |b[{m1}:0];\n\
                 \x20 wire unord = an | bn;\n\
                 \x20 wire [{w2}:0] amag = az ? {w1}'d0 : a[{w2}:0], bmag = bz ? {w1}'d0 : b[{w2}:0];\n\
                 \x20 wire eq = ~unord & ((az & bz) | (a == b));\n\
                 \x20 wire lt = ~unord & ~eq & ((a[{w1}] != b[{w1}]) ? a[{w1}] : (a[{w1}] ? (amag > bmag) : (amag < bmag)));\n\
                 \x20 wire gt = ~unord & ~eq & ~lt;\n\
                 \x20 wire ne = ~unord & ~eq;\n\
                 \x20 wire le = lt | eq;\n\
                 \x20 wire ge = gt | eq;\n\
                 \x20 always @* begin\n\
                 \x20   r = 8'd0;\n\
                 \x20   case ({cmp_expr})\n\
                 \x20     6'd4:  r[0] = unord;\n\
                 \x20     6'd12: r[0] = lt;\n\
                 \x20     6'd20: r[0] = eq;\n\
                 \x20     6'd28: r[0] = le;\n\
                 \x20     6'd36: r[0] = gt;\n\
                 \x20     6'd44: r[0] = ne;\n\
                 \x20     6'd52: r[0] = ge;\n\
                 \x20     default: r[3:0] = {{unord, gt, lt, eq}};\n\
                 \x20   endcase\n\
                 \x20 end",
                w1 = aw - 1, w2 = aw - 2, e1 = e - 1, m1 = m - 1,
                cmp_expr = if has_op_chan {
                    "operation_d[5:0]".to_string()
                } else {
                    match cmp_op {
                        1 => "6'd12",
                        2 => "6'd20",
                        3 => "6'd28",
                        4 => "6'd36",
                        5 => "6'd44",
                        6 => "6'd52",
                        8 => "6'd4",
                        _ => "6'd0",
                    }.to_string()
                },
            );
        }
        OpKind::FixToFlt => {
            let (e, m) = (rw - rf, rf - 1);
            let ones = format!("{{{e}{{1'b1}}}}");
            let bias = (1u64 << (e - 1)) - 1;
            let signed_in = p.get("C_A_SIGNED").map_or(true, |v| v.trim() != "0");
            let mw = aw.max(m + 4);
            let _ = writeln!(
                body,
                "  wire sr = {};\n\
                 \x20 wire [{aw1}:0] mag = sr ? (~a_d + 1'b1) : a_d;\n\
                 \x20 reg [{mw1}:0] sh;\n\
                 \x20 reg signed [{e1p}:0] x;\n\
                 \x20 reg [{m1p}:0] mr;\n\
                 \x20 reg g, st;\n\
                 \x20 integer i, msb;\n\
                 \x20 always @* begin\n\
                 \x20   if (mag == 0) r = {rw}'d0;\n\
                 \x20   else begin\n\
                 \x20     msb = 0;\n\
                 \x20     for (i = 0; i < {aw}; i = i + 1) if (mag[i]) msb = i;\n\
                 \x20     x = $signed(msb) - $signed({af}) + {bias};\n\
                 \x20     if (msb > {m}) begin\n\
                 \x20       sh = mag >> (msb - {m});\n\
                 \x20       mr = {{1'b0, sh[{m}:0]}};\n\
                 \x20       g = (mag >> (msb - {m} - 1)) & 1'b1;\n\
                 \x20       st = |(mag & (({aw}'d1 << (msb - {m} - 1)) - {aw}'d1));\n\
                 \x20       mr = mr + (g & (st | mr[0]));\n\
                 \x20       if (mr[{m1p}]) begin mr = mr >> 1; x = x + 1; end\n\
                 \x20     end else begin\n\
                 \x20       mr = {{1'b0, mag << ({m} - msb)}};\n\
                 \x20     end\n\
                 \x20     if (x <= 0) r = {{sr, {rw1}'d0}};\n\
                 \x20     else if (x >= {emax}) r = {{sr, {ones}, {m}'d0}};\n\
                 \x20     else r = {{sr, x[{e1}:0], mr[{m1}:0]}};\n\
                 \x20   end\n\
                 \x20 end",
                if signed_in { format!("a_d[{}]", aw - 1) } else { "1'b0".into() },
                aw1 = aw - 1, mw1 = mw - 1, e1 = e - 1, e1p = e + 1,
                m1 = m - 1, m1p = m + 1, rw1 = rw - 1,
                emax = (1u64 << e) - 1,
            );
        }
        OpKind::FltToFix => {
            let (e, m) = (aw - af, af - 1);
            let bias = (1u64 << (e - 1)) - 1;
            let signed_out = p.get("C_RESULT_SIGNED").map_or(true, |v| v.trim() != "0");
            let rw1 = rw - 1;
            let max_pos = if signed_out { format!("{{1'b0, {{{rw1}{{1'b1}}}}}}") } else { format!("{{{rw}{{1'b1}}}}") };
            let min_neg = if signed_out { format!("{{1'b1, {rw1}'d0}}") } else { format!("{rw}'d0") };
            let _ = writeln!(
                body,
                "  wire [{w1}:0] a = a_d;\n\
                 \x20 wire sa = a[{w1}];\n\
                 \x20 wire [{e1}:0] ea = a[{w2}:{m}];\n\
                 \x20 wire az = ea == 0, an_or_i = &ea;\n\
                 \x20 wire [{m}:0] ma = az ? {m1p}'d0 : {{1'b1, a[{m1}:0]}};\n\
                 \x20 wire signed [{e1p}:0] sh_amt = $signed({{2'b00, ea}}) - {bias} + {rf} - {m};\n\
                 \x20 reg [{rw}:0] mag;\n\
                 \x20 reg g, st, ovf;\n\
                 \x20 integer i, rsh;\n\
                 \x20 always @* begin\n\
                 \x20   ovf = an_or_i;\n\
                 \x20   mag = 0; g = 0; st = 0; rsh = 0;\n\
                 \x20   if (!az && !an_or_i) begin\n\
                 \x20     if (sh_amt >= 0) begin\n\
                 \x20       if (sh_amt >= {rw}) ovf = 1'b1;\n\
                 \x20       else begin\n\
                 \x20         mag = ma << sh_amt;\n\
                 \x20         if ((ma >> ({rw} - sh_amt)) != 0) ovf = 1'b1;\n\
                 \x20       end\n\
                 \x20     end else begin\n\
                 \x20       rsh = -sh_amt;\n\
                 \x20       if (rsh <= {m}) begin\n\
                 \x20         mag = ma >> rsh;\n\
                 \x20         g = (rsh > 0) ? ((ma >> (rsh - 1)) & 1'b1) : 1'b0;\n\
                 \x20         st = (rsh > 1) ? |(ma & (({m1p}'d1 << (rsh - 1)) - {m1p}'d1)) : 1'b0;\n\
                 \x20       end else if (rsh == {m1p}) begin\n\
                 \x20         g = ma[{m}];\n\
                 \x20         st = |ma[{m1}:0];\n\
                 \x20       end else st = |ma;\n\
                 \x20       mag = mag + (g & (st | mag[0]));\n\
                 \x20     end\n\
                 \x20   end\n\
                 \x20   if ({signed_b}) begin\n\
                 \x20     if (!sa && |mag[{rw}:{rw1}]) ovf = 1'b1;\n\
                 \x20     else if (sa && (mag[{rw}] || (mag[{rw1}] && {low_mag_nz}))) ovf = 1'b1;\n\
                 \x20   end else if (mag[{rw}]) ovf = 1'b1;\n\
                 \x20   if (ovf) r = sa ? {min_neg} : {max_pos};\n\
                 \x20   else if (sa && !{signed_b}) r = {rw}'d0;\n\
                 \x20   else r = sa ? (~mag[{rw1}:0] + 1'b1) : mag[{rw1}:0];\n\
                 \x20 end",
                w1 = aw - 1, w2 = aw - 2, e1 = e - 1, e1p = e + 1,
                m1 = m - 1, m1p = m + 1, rw1 = rw - 1,
                low_mag_nz = if rw > 1 { format!("|mag[{}:0]", rw - 2) } else { "1'b0".into() },
                signed_b = if signed_out { "1'b1" } else { "1'b0" },
            );
        }
        OpKind::FltToFlt => {
            let (ea_w, ma_w) = (aw - af, af - 1);
            let (er_w, mr_w) = (rw - rf, rf - 1);
            let bias_a = (1u64 << (ea_w - 1)) - 1;
            let bias_r = (1u64 << (er_w - 1)) - 1;
            let ones_r = format!("{{{er_w}{{1'b1}}}}");
            let nan_r = format!("{{1'b0, {ones_r}, 1'b1, {}'d0}}", mr_w - 1);
            let emax_r = (1u64 << er_w) - 1;
            let ew_max = ea_w.max(er_w) + 2;
            let widen_pad = if mr_w > ma_w { format!(", {}'d0", mr_w - ma_w) } else { String::new() };
            let _ = writeln!(
                body,
                "  wire [{aw1}:0] a = a_d;\n\
                 \x20 wire sa = a[{aw1}];\n\
                 \x20 wire [{ea1}:0] ea = a[{aw2}:{ma_w}];\n\
                 \x20 wire az = ea == 0, ai = &ea & ~|a[{ma1}:0], an = &ea & |a[{ma1}:0];\n\
                 \x20 reg signed [{ew1}:0] x;\n\
                 \x20 reg [{mr1p}:0] mr;\n\
                 \x20 reg g, st;\n\
                 \x20 always @* begin\n\
                 \x20   x = $signed({{2'b00, ea}}) - {bias_a} + {bias_r};\n\
                 \x20   if ({mr_w} >= {ma_w}) begin\n\
                 \x20     mr = {{1'b0, 1'b1, a[{ma1}:0]{widen_pad}}};\n\
                 \x20   end else begin\n\
                 \x20     mr = {{1'b0, 1'b1, a[{ma1}:{diff}]}};\n\
                 \x20     g = a[{diff1}];\n\
                 \x20     st = {st_expr};\n\
                 \x20     mr = mr + (g & (st | mr[0]));\n\
                 \x20     if (mr[{mr1p}]) begin mr = mr >> 1; x = x + 1; end\n\
                 \x20   end\n\
                 \x20   if (an) r = {nan_r};\n\
                 \x20   else if (ai) r = {{sa, {ones_r}, {mr_w}'d0}};\n\
                 \x20   else if (az | x <= 0) r = {{sa, {rw1}'d0}};\n\
                 \x20   else if (x >= {emax_r}) r = {{sa, {ones_r}, {mr_w}'d0}};\n\
                 \x20   else r = {{sa, x[{er1}:0], mr[{mr1}:0]}};\n\
                 \x20 end",
                aw1 = aw - 1, aw2 = aw - 2, ea1 = ea_w - 1, ma1 = ma_w - 1,
                er1 = er_w - 1, mr1 = mr_w - 1, mr1p = mr_w + 1, rw1 = rw - 1,
                ew1 = ew_max - 1,
                diff = ma_w.saturating_sub(mr_w),
                diff1 = ma_w.saturating_sub(mr_w).saturating_sub(1),
                st_expr = if ma_w > mr_w + 1 { format!("|a[{}:0]", ma_w - mr_w - 2) } else { "1'b0".into() },
            );
        }
    }

    // Output pipeline of C_LATENCY stages (Div/Sqrt consume `nst` stages internally).
    let en_expr = if blocking {
        "pipe_en".to_string()
    } else if ce {
        "aclken".to_string()
    } else {
        "1'b1".to_string()
    };
    let in_valid = if blocking { "in_fire" } else { valid_in.as_str() };
    let is_fsm = blocking && matches!(op, OpKind::Div | OpKind::Sqrt);
    let qbits_op = (af - 1) + 3;
    let internal_stages = match op {
        OpKind::Div | OpKind::Sqrt => lat.clamp(1, qbits_op),
        _ => 0,
    };
    let mut prev_v = match op {
        OpKind::Div => format!("div_v{internal_stages}"),
        OpKind::Sqrt => format!("sq_v{internal_stages}"),
        _ => in_valid.to_string(),
    };
    let mut prev_d = "r".to_string();
    let rem_lat = if is_fsm { 0 } else { lat.saturating_sub(internal_stages) };
    for k in 1..=rem_lat {
        let _ = writeln!(body, "  reg q{k}_v = 1'b0;");
        let _ = writeln!(body, "  reg [{}:0] q{k}_d = 0;", out_w - 1);
        let rst_part = if aresetn { "if (!aresetn) q{k}_v <= 1'b0; else " } else { "" }.replace("{k}", &k.to_string());
        let _ = writeln!(body, "  always @(posedge aclk) {rst_part}if ({en_expr}) begin q{k}_v <= {prev_v}; q{k}_d <= {prev_d}; end");
        prev_v = format!("q{k}_v");
        prev_d = format!("q{k}_d");
    }
    let _ = writeln!(body, "  assign m_axis_result_tvalid = {prev_v};");
    let _ = writeln!(body, "  assign m_axis_result_tdata = {prev_d};");

    Ok(Ip {
        module: name.to_string(),
        sv: format!("module {name} ({});\n{body}endmodule\n", ports.into_inner().join(", ")),
        inputs,
        outputs,
        note: String::new(),
    })
}
