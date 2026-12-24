//! Floating-point operator (`floating_point` 7.1, PG060) from its `.xci`:
//! add, subtract (or both, chosen by the operation channel) and multiply,
//! any exponent and fraction width, in the core's non-blocking AXI4-Stream
//! form (no `tready`; the result is valid `C_LATENCY` clocks after both
//! operands are, gated by `aclken`). Arithmetic as the core does it:
//! round to nearest even, subnormal inputs read as zero and subnormal
//! results flushed to zero, overflow to infinity, a NaN for an invalid
//! operation or a NaN operand. Other operations and options are refused.
//!
//! shortcut: the operator is one combinational block with the latency as
//! registers behind it, not the core's balanced pipeline, so a high
//! latency does not buy a faster clock; spread it when timing needs that.

use super::Ip;
use std::collections::HashMap;

pub fn floating_point(name: &str, p: &HashMap<String, String>) -> Result<Ip, String> {
    let get = |k: &str| p.get(k).map(|v| v.trim()).ok_or_else(|| format!("the .xci has no {k}"));
    let int = |k: &str| get(k)?.parse::<u64>().map_err(|_| format!("{k} is not a number"));
    let on = |k: &str| p.get(k).is_some_and(|v| v.trim() == "1");
    let (add, sub, mul) = (on("C_HAS_ADD"), on("C_HAS_SUBTRACT"), on("C_HAS_MULTIPLY"));
    if !(add || sub || mul) || (mul && (add || sub)) {
        let what = p.iter().filter(|(k, v)| k.starts_with("C_HAS_") && v.trim() == "1").map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(", ");
        return Err(format!("only add, subtract and multiply are supported yet, not {what} (HELION_GAPS G188)"));
    }
    for k in ["C_HAS_ARESETN", "C_HAS_RESULT_TREADY", "C_HAS_UNDERFLOW", "C_HAS_OVERFLOW", "C_HAS_INVALID_OP", "C_HAS_A_TUSER", "C_HAS_A_TLAST", "C_HAS_B_TUSER", "C_HAS_B_TLAST", "C_HAS_OPERATION_TUSER", "C_HAS_OPERATION_TLAST"] {
        if on(k) {
            return Err(format!("option {k} is not supported yet (HELION_GAPS G188)"));
        }
    }
    if int("C_THROTTLE_SCHEME")? != 3 {
        return Err("only the non-blocking interface (no tready) is supported yet (HELION_GAPS G188)".into());
    }
    let (w, f) = (int("C_A_WIDTH")?, int("C_A_FRACTION_WIDTH")?);
    if int("C_B_WIDTH")? != w || int("C_RESULT_WIDTH")? != w || int("C_B_FRACTION_WIDTH")? != f || int("C_RESULT_FRACTION_WIDTH")? != f {
        return Err("operands and result of different precisions are not supported yet (HELION_GAPS G188)".into());
    }
    if f < 4 || f >= w {
        return Err(format!("a {w}-bit number with a {f}-bit fraction is not one the core takes"));
    }
    let (e, m) = (w - f, f - 1); // exponent bits; stored fraction bits
    let lat = int("C_LATENCY")?;
    let ce = on("C_HAS_ACLKEN");
    let both = add && sub;
    let mut ports = vec!["input aclk".to_string()];
    let mut inputs = vec!["aclk".to_string()];
    let mut pin = |decl: String, n: &str| {
        ports.push(decl);
        inputs.push(n.to_string());
    };
    if ce {
        pin("input aclken".into(), "aclken");
    }
    for s in ["a", "b"] {
        pin(format!("input s_axis_{s}_tvalid"), &format!("s_axis_{s}_tvalid"));
        pin(format!("input [{}:0] s_axis_{s}_tdata", w - 1), &format!("s_axis_{s}_tdata"));
    }
    if both {
        pin("input s_axis_operation_tvalid".into(), "s_axis_operation_tvalid");
        pin("input [7:0] s_axis_operation_tdata".into(), "s_axis_operation_tdata");
    }
    ports.push("output m_axis_result_tvalid".into());
    ports.push(format!("output [{}:0] m_axis_result_tdata", w - 1));
    let valid = if both { "s_axis_a_tvalid & s_axis_b_tvalid & s_axis_operation_tvalid" } else { "s_axis_a_tvalid & s_axis_b_tvalid" };
    let ones = format!("{{{e}{{1'b1}}}}");
    let nan = format!("{{1'b0, {ones}, 1'b1, {}'d0}}", m - 1);
    // Operand fields: sign, exponent, fraction with the hidden bit (0 for zero and subnormal), NaN, infinity.
    let mut body = format!(
        "  wire [{w1}:0] a = s_axis_a_tdata, b = s_axis_b_tdata;
  wire [{e1}:0] ea = a[{w2}:{m}], eb = b[{w2}:{m}];
  wire az = ea == 0, bz = eb == 0;
  wire ai = &ea & ~|a[{m1}:0], bi = &eb & ~|b[{m1}:0];
  wire an = &ea & |a[{m1}:0], bn = &eb & |b[{m1}:0];
  wire [{m}:0] ma = az ? {m1p}'d0 : {{1'b1, a[{m1}:0]}}, mb = bz ? {m1p}'d0 : {{1'b1, b[{m1}:0]}};
  reg [{w1}:0] r;
  reg signed [{e1p}:0] x;
  reg [{m1p}:0] mr;
  reg g, st;
  integer i;
",
        w1 = w - 1,
        e1 = e - 1,
        w2 = w - 2,
        m1 = m - 1,
        m1p = m + 1,
        e1p = e + 1,
    );
    let round = format!(
        "    mr = mr + (g & (st | mr[0]));
    if (mr[{m1p}]) begin mr = mr >> 1; x = x + 1; end
",
        m1p = m + 1
    );
    if mul {
        body += &format!(
            "  reg [{p1}:0] pr;
  wire sr = a[{w1}] ^ b[{w1}];
  always @* begin
    pr = ma * mb;
    x = $signed({{2'b00, ea}}) + $signed({{2'b00, eb}}) - {bias};
    if (pr[{p1}]) begin mr = {{1'b0, pr[{p1}:{m1p}]}}; g = pr[{m}]; st = |pr[{m1}:0]; x = x + 1; end
    else begin mr = {{1'b0, pr[{p2}:{m}]}}; g = pr[{m1}]; st = |pr[{m2}:0]; end
{round}    if (an | bn | (ai & bz) | (bi & az)) r = {nan};
    else if (ai | bi) r = {{sr, {ones}, {m}'d0}};
    else if (az | bz | x <= 0) r = {{sr, {w1}'d0}};
    else if (x >= {emax}) r = {{sr, {ones}, {m}'d0}};
    else r = {{sr, x[{e1}:0], mr[{m1}:0]}};
  end
",
            p1 = 2 * m + 1,
            p2 = 2 * m,
            w1 = w - 1,
            bias = (1u64 << (e - 1)) - 1,
            m1p = m + 1,
            m1 = m - 1,
            m2 = m - 2,
            e1 = e - 1,
            emax = (1u64 << e) - 1,
        );
    } else {
        let op = if both { "s_axis_operation_tdata[0]" } else if sub { "1'b1" } else { "1'b0" };
        // Aligned to the larger operand with guard, round and sticky bits.
        body += &format!(
            "  wire sa = a[{w1}], sb = b[{w1}] ^ {op};
  wire swap = {{eb, mb}} > {{ea, ma}};
  wire s1 = swap ? sb : sa, s2 = swap ? sa : sb;
  wire [{e1}:0] e1 = swap ? eb : ea, e2 = swap ? ea : eb;
  wire [{m}:0] m1 = swap ? mb : ma, m2 = swap ? ma : mb;
  wire [{e1}:0] d = e1 - e2;
  reg [{m3}:0] xb;
  reg [{m4}:0] s;
  always @* begin
    xb = {{m2, 3'b000}};
    st = 1'b0;
    for (i = 0; i < {m4}; i = i + 1) if (i < d) begin st = st | xb[0]; xb = xb >> 1; end
    xb[0] = xb[0] | st;
    s = s1 == s2 ? {{1'b0, m1, 3'b000}} + xb : {{1'b0, m1, 3'b000}} - xb;
    x = $signed({{2'b00, e1}});
    if (s[{m4}]) begin s = {{1'b0, s[{m4}:2], s[1] | s[0]}}; x = x + 1; end
    else for (i = 0; i < {m4}; i = i + 1) if (!s[{m3}] && s != 0) begin s = s << 1; x = x - 1; end
    mr = {{1'b0, s[{m3}:3]}};
    g = s[2];
    st = s[1] | s[0];
{round}    if (an | bn | (ai & bi & (sa != sb))) r = {nan};
    else if (ai) r = {{sa, {ones}, {m}'d0}};
    else if (bi) r = {{sb, {ones}, {m}'d0}};
    else if (s == 0) r = {{s1 & s2, {w1}'d0}};
    else if (x <= 0) r = {{s1, {w1}'d0}};
    else if (x >= {emax}) r = {{s1, {ones}, {m}'d0}};
    else r = {{s1, x[{e1}:0], mr[{m1}:0]}};
  end
",
            w1 = w - 1,
            e1 = e - 1,
            m3 = m + 3,
            m4 = m + 4,
            m1 = m - 1,
            emax = (1u64 << e) - 1,
        );
    }
    let en = if ce { "aclken" } else { "1'b1" };
    let mut prev = format!("{{{valid}, r}}");
    for k in 1..=lat {
        body += &format!("  reg [{w}:0] q{k} = 0;\n  always @(posedge aclk) if ({en}) q{k} <= {prev};\n");
        prev = format!("q{k}");
    }
    body += &format!("  assign {{m_axis_result_tvalid, m_axis_result_tdata}} = {prev};\n");
    Ok(Ip { module: name.to_string(), sv: format!("module {name} ({});\n{body}endmodule\n", ports.join(", ")), inputs, outputs: vec!["m_axis_result_tvalid".into(), "m_axis_result_tdata".into()], note: String::new() })
}
