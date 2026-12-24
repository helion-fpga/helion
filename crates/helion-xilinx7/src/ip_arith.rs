//! Arithmetic IP from its `.xci`: the adder/subtracter (`c_addsub` 12.0,
//! PG120) and the multiplier (`mult_gen` 12.0, PG108), as the operator and
//! a pipeline of `C_LATENCY` registers behind it. Every stage loads on `CE`
//! and clears on `SCLR` (only while `CE` is high when `C_CE_OVERRIDES_SCLR`
//! is 1). Options outside that are refused by name.

use super::Ip;
use std::collections::HashMap;
use std::fmt::Write;

type P = HashMap<String, String>;

fn get<'a>(p: &'a P, k: &str) -> Result<&'a str, String> {
    p.get(k).map(|v| v.trim()).ok_or_else(|| format!("the .xci has no {k}"))
}

fn int(p: &P, k: &str) -> Result<u64, String> {
    get(p, k)?.parse().map_err(|_| format!("{k} is not a number"))
}

fn on(p: &P, k: &str) -> bool {
    p.get(k).is_some_and(|v| v.trim() == "1")
}

fn refuse(p: &P, keys: &[&str]) -> Result<(), String> {
    match keys.iter().find(|k| on(p, k)) {
        Some(k) => Err(format!("option {k} is not supported yet (HELION_GAPS G188)")),
        None => Ok(()),
    }
}

/// `v` (`w` bits, signed when `s`) widened to `n` bits.
fn ext(v: &str, w: u64, s: bool, n: u64) -> String {
    match n.saturating_sub(w) {
        0 => v.to_string(),
        k if s => format!("{{{{{k}{{{v}[{}]}}}}, {v}}}", w - 1),
        k => format!("{{{k}'d0, {v}}}"),
    }
}

/// The B operand: the `B` pin, or with `constant` the wire `Bc` holding
/// `C_B_VALUE` (binary, most significant bit first).
fn operand_b(p: &P, constant: bool, bw: u64, body: &mut String, ports: &mut Vec<String>, inputs: &mut Vec<String>) -> Result<&'static str, String> {
    if !constant {
        ports.push(format!("input [{}:0] B", bw - 1));
        inputs.push("B".into());
        return Ok("B");
    }
    let v = get(p, "C_B_VALUE")?;
    if v.is_empty() || !v.chars().all(|c| c == '0' || c == '1') {
        return Err(format!("C_B_VALUE `{v}` is not binary"));
    }
    let _ = writeln!(body, "  wire [{}:0] Bc = {bw}'b{v};", bw - 1);
    Ok("Bc")
}

/// The ports and body common to both: the clock-enable and clear pins and
/// the pipeline that delays `src` (`w` bits) by `C_LATENCY` cycles into `out`.
fn pipeline(p: &P, body: &mut String, ports: &mut Vec<String>, inputs: &mut Vec<String>, src: &str, w: u64, out: &str) -> Result<(), String> {
    let lat = int(p, "C_LATENCY")?;
    if lat == 0 {
        let _ = writeln!(body, "  assign {out} = {src};");
        return Ok(());
    }
    for (k, pin) in [("C_HAS_CE", "CE"), ("C_HAS_SCLR", "SCLR")] {
        if on(p, k) {
            ports.push(format!("input {pin}"));
            inputs.push(pin.to_string());
        }
    }
    let ce = if on(p, "C_HAS_CE") { "CE" } else { "1'b1" };
    let clr = match (on(p, "C_HAS_SCLR"), on(p, "C_CE_OVERRIDES_SCLR")) {
        (false, _) => "1'b0".to_string(),
        (true, false) => "SCLR".to_string(),
        (true, true) => format!("{ce} & SCLR"),
    };
    let mut prev = src.to_string();
    for k in 1..=lat {
        let _ = writeln!(body, "  reg [{}:0] q{k} = 0;\n  always @(posedge CLK) if ({clr}) q{k} <= 0; else if ({ce}) q{k} <= {prev};", w - 1);
        prev = format!("q{k}");
    }
    let _ = writeln!(body, "  assign {out} = {prev};");
    Ok(())
}

pub fn c_addsub(name: &str, p: &P) -> Result<Ip, String> {
    refuse(p, &["C_HAS_C_IN", "C_HAS_C_OUT", "C_HAS_BYPASS", "C_HAS_SSET", "C_HAS_SINIT"])?;
    let (aw, bw, ow) = (int(p, "C_A_WIDTH")?, int(p, "C_B_WIDTH")?, int(p, "C_OUT_WIDTH")?);
    let (sa, sb) = (int(p, "C_A_TYPE")? == 0, int(p, "C_B_TYPE")? == 0);
    let n = aw.max(bw).max(ow);
    let lat = int(p, "C_LATENCY")?;
    let mut ports = vec![format!("input [{}:0] A", aw - 1)];
    let mut inputs = vec!["A".to_string()];
    let mut body = String::new();
    let b = operand_b(p, on(p, "C_B_CONSTANT"), bw, &mut body, &mut ports, &mut inputs)?;
    if lat > 0 {
        ports.insert(0, "input CLK".into());
        inputs.insert(0, "CLK".into());
    }
    let (a, b) = (ext("A", aw, sa, n), ext(b, bw, sb, n));
    let op = match int(p, "C_ADD_MODE")? {
        0 => format!("{a} + {b}"),
        1 => format!("{a} - {b}"),
        2 => {
            ports.push("input ADD".into());
            inputs.push("ADD".into());
            format!("ADD ? {a} + {b} : {a} - {b}")
        }
        m => return Err(format!("unknown add mode {m}")),
    };
    let _ = writeln!(body, "  wire [{}:0] sum = {op};", n - 1);
    pipeline(p, &mut body, &mut ports, &mut inputs, &format!("sum[{}:0]", ow - 1), ow, "S")?;
    ports.push(format!("output [{}:0] S", ow - 1));
    Ok(Ip { module: name.into(), sv: format!("module {name} ({});\n{body}endmodule\n", ports.join(", ")), inputs, outputs: vec!["S".into()], note: String::new() })
}

/// The binary counter (`c_counter_binary` 12.0, PG121): `Q` steps by one
/// each enabled clock, up, down, or by the `UP` pin; `SCLR` clears it (only
/// with `CE` high when `C_CE_OVERRIDES_SYNC` is 1).
pub fn c_counter_binary(name: &str, p: &P) -> Result<Ip, String> {
    refuse(p, &["C_RESTRICT_COUNT", "C_HAS_THRESH0", "C_HAS_LOAD", "C_HAS_SSET", "C_HAS_SINIT"])?;
    for (k, v) in [("C_LATENCY", 1), ("C_FB_LATENCY", 0), ("C_COUNT_BY", 1), ("C_AINIT_VAL", 0), ("C_SINIT_VAL", 0)] {
        if int(p, k)? != v {
            return Err(format!("{k} other than {v} is not supported yet (HELION_GAPS G188)"));
        }
    }
    let w = int(p, "C_WIDTH")?;
    let mut ports = vec!["input CLK".to_string()];
    let mut inputs = vec!["CLK".to_string()];
    for (k, pin) in [("C_HAS_CE", "CE"), ("C_HAS_SCLR", "SCLR")] {
        if on(p, k) {
            ports.push(format!("input {pin}"));
            inputs.push(pin.to_string());
        }
    }
    let step = match int(p, "C_COUNT_MODE")? {
        0 => "q + 1'b1",
        1 => "q - 1'b1",
        2 => {
            ports.push("input UP".into());
            inputs.push("UP".into());
            "UP ? q + 1'b1 : q - 1'b1"
        }
        m => return Err(format!("unknown count mode {m}")),
    };
    let ce = if on(p, "C_HAS_CE") { "CE" } else { "1'b1" };
    let clr = match (on(p, "C_HAS_SCLR"), on(p, "C_CE_OVERRIDES_SYNC")) {
        (false, _) => "1'b0".to_string(),
        (true, false) => "SCLR".to_string(),
        (true, true) => format!("{ce} & SCLR"),
    };
    ports.push(format!("output [{}:0] Q", w - 1));
    let body = format!("  reg [{}:0] q = 0;\n  always @(posedge CLK) if ({clr}) q <= 0; else if ({ce}) q <= {step};\n  assign Q = q;\n", w - 1);
    Ok(Ip { module: name.into(), sv: format!("module {name} ({});\n{body}endmodule\n", ports.join(", ")), inputs, outputs: vec!["Q".into()], note: String::new() })
}

pub fn mult_gen(name: &str, p: &P) -> Result<Ip, String> {
    refuse(p, &["C_HAS_ZERO_DETECT", "C_ROUND_OUTPUT"])?;
    let (aw, bw) = (int(p, "C_A_WIDTH")?, int(p, "C_B_WIDTH")?);
    let (sa, sb) = (int(p, "C_A_TYPE")? == 0, int(p, "C_B_TYPE")? == 0);
    let (hi, lo) = (int(p, "C_OUT_HIGH")?, int(p, "C_OUT_LOW")?);
    if lo > hi {
        return Err("C_OUT_LOW is above C_OUT_HIGH".into());
    }
    let lat = int(p, "C_LATENCY")?;
    let mut ports = vec![format!("input [{}:0] A", aw - 1)];
    let mut inputs = vec!["A".to_string()];
    let mut body = String::new();
    // C_MULT_TYPE 2 is the constant-coefficient multiplier: no B pin.
    let b = operand_b(p, int(p, "C_MULT_TYPE")? == 2, bw, &mut body, &mut ports, &mut inputs)?;
    if lat > 0 {
        ports.insert(0, "input CLK".into());
        inputs.insert(0, "CLK".into());
    }
    // A signed by unsigned product is signed: the unsigned side gets a 0 on top.
    let s = sa || sb;
    let (xa, xb) = (aw + (s && !sa) as u64, bw + (s && !sb) as u64);
    let (a, b) = (ext("A", aw, sa, xa), ext(b, bw, sb, xb));
    let pw = xa + xb;
    let n = pw.max(hi + 1);
    let _ = match s {
        true => writeln!(body, "  wire signed [{}:0] a_s = {a};\n  wire signed [{}:0] b_s = {b};\n  wire signed [{}:0] prod = a_s * b_s;", xa - 1, xb - 1, pw - 1),
        false => writeln!(body, "  wire [{}:0] prod = {a} * {b};", pw - 1),
    };
    let _ = writeln!(body, "  wire [{}:0] full = {};", n - 1, ext("prod", pw, s, n));
    let w = hi - lo + 1;
    pipeline(p, &mut body, &mut ports, &mut inputs, &format!("full[{hi}:{lo}]"), w, "P")?;
    ports.push(format!("output [{}:0] P", w - 1));
    Ok(Ip { module: name.into(), sv: format!("module {name} ({});\n{body}endmodule\n", ports.join(", ")), inputs, outputs: vec!["P".into()], note: String::new() })
}
