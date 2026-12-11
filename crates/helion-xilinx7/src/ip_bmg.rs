//! Block memory generator (`blk_mem_gen` 8.x, native interface) from its
//! `.xci`: a behavioural memory in the forms Helion's block RAM inference
//! takes (`helion_sv::v2::mem`), with the generator's own port timing as its
//! simulation model `blk_mem_gen_v8_4.v` (Vivado 2017.3) has it:
//!
//! * writes need the port enable; a write-first port reads the data it
//!   writes, read-first the old word, no-change holds its output while any
//!   byte is written;
//! * the read latch, then up to two output registers (primitive and core),
//!   loading on `regce` if the core has the pin, else on the port enable;
//! * reset loads `C_INITx_VAL` into the last stage (the latch, when there is
//!   no output register), gated by `regce` when the priority is `CE`;
//! * contents from the COE file the `.xci` names (or the `.mif` Vivado wrote
//!   beside it), the rest `C_DEFAULT_DATA` or 0.

use super::Ip;
use std::collections::HashMap;
use std::fmt::Write;
use std::path::Path;

pub fn blk_mem_gen(name: &str, p: &HashMap<String, String>, c: &HashMap<String, String>, file: &str) -> Result<Ip, String> {
    let get = |k: &str| p.get(k).map(|v| v.trim()).ok_or_else(|| format!("the .xci has no {k}"));
    let int = |k: &str| get(k)?.parse::<u64>().map_err(|_| format!("{k} is not a number"));
    let on = |k: &str| p.get(k).is_some_and(|v| v.trim() == "1");
    if int("C_INTERFACE_TYPE")? != 0 {
        return Err("only the native interface is supported, not AXI4 (HELION_GAPS G188)".into());
    }
    for k in [
        "C_USE_ECC", "C_USE_SOFTECC", "C_EN_ECC_PIPE", "C_HAS_INJECTERR", "C_EN_SLEEP_PIN", "C_EN_DEEPSLEEP_PIN", "C_EN_SHUTDOWN_PIN", "C_EN_SAFETY_CKT",
        "C_USE_URAM", "C_EN_RDADDRA_CHG", "C_EN_RDADDRB_CHG",
    ] {
        if on(k) {
            return Err(format!("option {k} is not supported yet (HELION_GAPS G188)"));
        }
    }
    if int("C_MUX_PIPELINE_STAGES").unwrap_or(0) != 0 {
        return Err("mux pipeline stages are not supported yet (HELION_GAPS G188)".into());
    }
    let mt = int("C_MEM_TYPE")?;
    if mt > 4 {
        return Err(format!("unknown memory type {mt}"));
    }
    let w = int("C_WRITE_WIDTH_A")?;
    let depth = int("C_WRITE_DEPTH_A")?;
    for (k, v) in [("C_READ_WIDTH_A", w), ("C_WRITE_WIDTH_B", w), ("C_READ_WIDTH_B", w), ("C_READ_DEPTH_A", depth)] {
        if int(k).is_ok_and(|x| x != v) {
            return Err("ports of different widths are not supported yet (HELION_GAPS G188)".into());
        }
    }
    if w == 0 || depth == 0 {
        return Err("the memory has no width or no depth".into());
    }
    let init = contents(p, c, file, w, depth)?;

    let mut ports: Vec<String> = Vec::new();
    let (mut inputs, mut outputs) = (Vec::new(), Vec::new());
    let mut body = String::new();
    // Data, address and write-enable pins are vectors even when one bit wide, as in Vivado's stub.
    let mut port = |dir: &str, width: u64, n: String, list: &mut Vec<String>| {
        let bus = ["we", "addr", "din", "dout"].iter().any(|b| n.starts_with(b));
        ports.push(if bus { format!("{dir} [{}:0] {n}", width - 1) } else { format!("{dir} {n}") });
        list.push(n);
    };
    for (s, up) in [("a", "A"), ("b", "B")] {
        let b = s == "b";
        if b && !matches!(mt, 1 | 2 | 4) {
            continue;
        }
        let write = if b { mt == 2 } else { mt <= 2 };
        let read = if b { true } else { mt != 1 };
        let (has_rst, has_en, has_ce) = (on(&format!("C_HAS_RST{up}")), on(&format!("C_HAS_EN{up}")), on(&format!("C_HAS_REGCE{up}")));
        let lanes = if write && on(&format!("C_USE_BYTE_WE{up}")) { int(&format!("C_WE{up}_WIDTH"))? } else { 1 };
        if w % lanes != 0 {
            return Err(format!("{lanes} byte enables do not divide the width {w}"));
        }
        let aw = int(&format!("C_ADDR{up}_WIDTH"))?;
        port("input", 1, format!("clk{s}"), &mut inputs);
        if has_rst {
            port("input", 1, format!("rst{s}"), &mut inputs);
        }
        if has_en {
            port("input", 1, format!("en{s}"), &mut inputs);
        }
        if has_ce {
            port("input", 1, format!("regce{s}"), &mut inputs);
        }
        if write {
            port("input", lanes, format!("we{s}"), &mut inputs);
        }
        port("input", aw, format!("addr{s}"), &mut inputs);
        if write {
            port("input", w, format!("din{s}"), &mut inputs);
        }
        if read {
            port("output", w, format!("dout{s}"), &mut outputs);
        }
        let en = if has_en { format!("en{s}") } else { "1'b1".into() };
        let stages = int(&format!("C_HAS_MEM_OUTPUT_REGS_{up}"))? + int(&format!("C_HAS_MUX_OUTPUT_REGS_{up}"))?;
        let iv = hex_bits(get(&format!("C_INIT{up}_VAL")).unwrap_or("0"), w);
        let rst = if has_rst { format!("rst{s}") } else { "1'b0".into() };
        // The latch resets only when it is the last stage or C_RSTRAM says so.
        let rst_latch = if stages == 0 || on(&format!("C_RSTRAM_{up}")) { rst.clone() } else { "1'b0".into() };
        let lw = w / lanes;
        let mode = get(&format!("C_WRITE_MODE_{up}")).unwrap_or("WRITE_FIRST");
        let _ = writeln!(body, "  wire en_{s} = {en};");
        if write {
            let _ = write!(body, "  always @(posedge clk{s}) if (en_{s}) begin");
            for l in 0..lanes {
                let _ = if lanes == 1 {
                    write!(body, " if (we{s}[0]) mem[addr{s}] <= din{s};")
                } else {
                    write!(body, " if (we{s}[{l}]) mem[addr{s}][{} +: {lw}] <= din{s}[{} +: {lw}];", l * lw, l * lw)
                };
            }
            let _ = writeln!(body, " end");
        }
        if !read {
            continue;
        }
        // The read latch: a registered read of the word before the edge, in
        // the forms Helion's block RAM inference takes (plain, or with a
        // synchronous reset: the RAM's RSTRAM).
        let load = if rst_latch == "1'b0" { format!("r_{s} <= mem[addr{s}];") } else { format!("if ({rst_latch}) r_{s} <= {iv}; else r_{s} <= mem[addr{s}];") };
        let _ = writeln!(body, "  reg [{}:0] r_{s} = {iv};\n  always @(posedge clk{s}) if (en_{s}) begin {load} end", w - 1);
        // shortcut: write-first and no-change are built as flops and LUTs
        // behind a read-first RAM (a bypass of the written lanes, a hold of
        // the last word read) that Vivado does not spend: Helion's inference
        // takes write-first only on a one-port RAM with no enable and has no
        // no-change mode. Upgrade when that inference grows.
        let latch = match (write, mode) {
            (true, "WRITE_FIRST") => {
                let _ = writeln!(
                    body,
                    "  reg [{}:0] wf_{s} = 0; reg [{}:0] wd_{s} = 0;\n  always @(posedge clk{s}) if (en_{s}) begin wf_{s} <= {rst_latch} ? {lanes}'d0 : we{s}; wd_{s} <= din{s}; end",
                    lanes - 1,
                    w - 1
                );
                let lane: Vec<String> = (0..lanes).rev().map(|l| format!("(wf_{s}[{l}] ? wd_{s}[{} +: {lw}] : r_{s}[{} +: {lw}])", l * lw, l * lw)).collect();
                let _ = writeln!(body, "  wire [{}:0] l_{s} = {{{}}};", w - 1, lane.join(", "));
                format!("l_{s}")
            }
            (true, "NO_CHANGE") => {
                let _ = writeln!(
                    body,
                    "  reg nc_{s} = 1'b0; reg [{}:0] h_{s} = {iv};\n  wire [{}:0] l_{s} = nc_{s} ? h_{s} : r_{s};\n  always @(posedge clk{s}) if (en_{s}) begin nc_{s} <= ~{rst_latch} & (|we{s}); h_{s} <= l_{s}; end",
                    w - 1,
                    w - 1
                );
                format!("l_{s}")
            }
            _ => format!("r_{s}"),
        };
        if stages == 0 {
            let _ = writeln!(body, "  assign dout{s} = {latch};");
            continue;
        }
        let ce = if has_ce { format!("regce{s}") } else { format!("en_{s}") };
        let mut src = latch;
        if stages == 2 {
            let _ = writeln!(body, "  reg [{}:0] p_{s} = {iv};\n  always @(posedge clk{s}) if (en_{s}) p_{s} <= {src};", w - 1);
            src = format!("p_{s}");
        }
        let gate = if get(&format!("C_RST_PRIORITY_{up}")).unwrap_or("CE") == "CE" { format!("{ce} & {rst}") } else { rst.clone() };
        let _ = writeln!(
            body,
            "  reg [{}:0] o_{s} = {iv};\n  always @(posedge clk{s}) if ({gate}) o_{s} <= {iv}; else if ({ce}) o_{s} <= {src};\n  assign dout{s} = o_{s};",
            w - 1
        );
    }
    let mut sv = format!("module {name} ({});\n  reg [{}:0] mem [0:{}];\n", ports.join(", "), w - 1, depth - 1);
    if init.iter().any(|v| v.iter().any(|&x| x != 0)) {
        sv += "  initial begin\n";
        for (i, v) in init.iter().enumerate() {
            if v.iter().any(|&x| x != 0) {
                let _ = writeln!(sv, "    mem[{i}] = {w}'h{};", to_hex(v));
            }
        }
        sv += "  end\n";
    }
    sv += &body;
    sv += "endmodule\n";
    Ok(Ip { module: name.to_string(), sv, inputs, outputs, note: String::new() })
}

/// A value as little-endian 64-bit words of `w` bits.
type Word = Vec<u64>;

fn to_hex(v: &Word) -> String {
    let mut s: String = v.iter().rev().map(|x| format!("{x:016x}")).collect();
    while s.len() > 1 && s.starts_with('0') {
        s.remove(0);
    }
    s
}

/// `{w}'h...` for a hex string from the `.xci` (`C_INITA_VAL`, `C_DEFAULT_DATA`).
fn hex_bits(h: &str, w: u64) -> String {
    format!("{w}'h{}", to_hex(&parse_word(h, 16, w).unwrap_or_else(|| vec![0; w.div_ceil(64) as usize])))
}

/// One number in `radix`, cut to `w` bits; `None` if it is not one.
fn parse_word(t: &str, radix: u32, w: u64) -> Option<Word> {
    let t = t.trim();
    if t.is_empty() {
        return None;
    }
    let mut v: Word = vec![0; w.div_ceil(64) as usize];
    for ch in t.chars() {
        let d = ch.to_digit(radix)? as u64;
        // v = v * radix + d over the words
        let mut carry = d as u128;
        for x in v.iter_mut() {
            let y = (*x as u128) * radix as u128 + carry;
            *x = y as u64;
            carry = y >> 64;
        }
    }
    if w % 64 != 0 {
        let last = v.len() - 1;
        v[last] &= (1u64 << (w % 64)) - 1;
    }
    Some(v)
}

/// The memory's initial words: the COE file the `.xci` names (relative to
/// the `.xci`), else the `.mif` Vivado generated beside it; words past the
/// file's end take the default data (or 0).
fn contents(p: &HashMap<String, String>, c: &HashMap<String, String>, file: &str, w: u64, depth: u64) -> Result<Vec<Word>, String> {
    let zero: Word = vec![0; w.div_ceil(64) as usize];
    let fill = match p.get("C_USE_DEFAULT_DATA").is_some_and(|v| v.trim() == "1") {
        true => parse_word(p.get("C_DEFAULT_DATA").map(String::as_str).unwrap_or("0"), 16, w).unwrap_or(zero.clone()),
        false => zero.clone(),
    };
    let mut words = Vec::new();
    if p.get("C_LOAD_INIT_FILE").is_some_and(|v| v.trim() == "1") {
        let dir = Path::new(file).parent().unwrap_or(Path::new("."));
        let coe = c.get("Coe_File").map(|s| s.trim()).filter(|s| !s.is_empty() && *s != "no_coe_file_loaded");
        let mif = p.get("C_INIT_FILE_NAME").map(|s| s.trim()).filter(|s| !s.is_empty() && *s != "no_coe_file_loaded");
        if let Some(text) = coe.and_then(|f| std::fs::read_to_string(dir.join(f.replace('\\', "/"))).ok()) {
            words = parse_coe(&text, w).map_err(|e| format!("{}: {e}", coe.unwrap_or("")))?;
        } else if let Some(text) = mif.and_then(|f| std::fs::read_to_string(dir.join(f)).ok()) {
            words = text.lines().filter(|l| !l.trim().is_empty()).map(|l| parse_word(l, 2, w).ok_or(format!("{}: `{l}` is not a binary word", mif.unwrap_or("")))).collect::<Result<_, _>>()?;
        } else {
            return Err(format!("its contents file was not found: {} (nor {} beside the .xci)", coe.unwrap_or("(none named)"), mif.unwrap_or("a .mif")));
        }
        if words.len() as u64 > depth {
            return Err(format!("its contents file has {} words for a depth of {depth}", words.len()));
        }
    }
    words.resize(depth as usize, fill);
    Ok(words)
}

/// A COE file: `memory_initialization_radix = R; memory_initialization_vector = v, v, ...;`.
fn parse_coe(text: &str, w: u64) -> Result<Vec<Word>, String> {
    let body: String = text.lines().map(|l| format!("{}\n", strip_comment(l))).collect();
    let mut radix = 10;
    let mut words = Vec::new();
    for stmt in body.split(';') {
        let Some((k, v)) = stmt.split_once('=') else { continue };
        match k.trim().to_ascii_lowercase().as_str() {
            "memory_initialization_radix" => radix = v.trim().parse().map_err(|_| format!("bad radix `{}`", v.trim()))?,
            "memory_initialization_vector" => {
                for t in v.split(|ch: char| ch == ',' || ch.is_whitespace()).filter(|t| !t.is_empty()) {
                    words.push(parse_word(t, radix, w).ok_or(format!("`{t}` is not a radix-{radix} number"))?);
                }
            }
            _ => {}
        }
    }
    Ok(words)
}

/// COE comments run from `;` at the start of a line to its end.
fn strip_comment(l: &str) -> &str {
    if l.trim_start().starts_with(';') {
        ""
    } else {
        l
    }
}
