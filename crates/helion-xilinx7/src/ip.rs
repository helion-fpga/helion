//! Vivado IP instances (`.xci`) that Helion builds itself (HELION_GAPS G188).
//!
//! An `.xci` holds the IP's name and its solved model parameters (JSON since
//! Vivado 2019, IP-XACT XML before). Helion reads those and writes the module
//! Vivado would have generated: the clocking wizard, the block memory
//! generator ([`bmg`]), the FIFO generator ([`fifo`]), the floating-point operator ([`float`]), the adder, multiplier and counter ([`arith`]), the
//! block-design constant, concatenation and slice; the logic analyser is
//! left out and the virtual I/O core keeps its initial values.

use std::collections::HashMap;

#[path = "ip_arith.rs"]
mod arith;
#[path = "ip_bmg.rs"]
mod bmg;
#[path = "ip_cordic.rs"]
mod cordic;
#[path = "ip_dds.rs"]
mod dds;
#[path = "ip_dynclk.rs"]
mod dynclk;
#[path = "ip_fft.rs"]
mod fft;
#[path = "ip_fifo.rs"]
mod fifo;
#[path = "ip_fir.rs"]
mod fir;
#[path = "ip_float.rs"]
mod float;

/// A generated IP module.
#[derive(Debug)]
pub struct Ip {
    pub module: String,
    pub sv: String,
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    /// What the build must tell the user about this module, if anything.
    pub note: String,
}

impl Ip {
    /// The module again under upper-case names, for VHDL: it is
    /// case-insensitive and its front end writes instances in upper case.
    /// shortcut: a module whose own name is already upper case gets no
    /// wrapper, so its ports must be upper case too.
    pub fn upper_case_wrapper(&self) -> String {
        let up = self.module.to_ascii_uppercase();
        if up == self.module {
            return String::new();
        }
        // The module's own port list (`input [9:0] addra, ...`) with the names upper-cased, so buses keep their widths.
        let head = self.sv.split_once('(').and_then(|(_, r)| r.split_once(");")).map_or("", |(h, _)| h);
        let decl: Vec<String> = head.split(", ").filter_map(|d| d.rsplit_once(' ')).map(|(t, n)| format!("{t} {}", n.to_ascii_uppercase())).collect();
        let conns: Vec<String> = self.inputs.iter().chain(&self.outputs).map(|p| format!(".{p}({})", p.to_ascii_uppercase())).collect();
        format!("module {up} ({});\n  {} u ({});\nendmodule\n", decl.join(", "), self.module, conns.join(", "))
    }
}

/// The IP kind such as `clk_wiz`, its instance name, its model parameters
/// (`C_...`, what the generated HDL takes) and its component parameters
/// (the user's settings, such as `Coe_File`).
struct Xci {
    kind: String,
    name: String,
    p: HashMap<String, String>,
    c: HashMap<String, String>,
}

fn read(text: &str) -> Result<Xci, String> {
    let (mut p, mut c) = (HashMap::new(), HashMap::new());
    if text.trim_start().starts_with('{') {
        let j: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
        let ip = &j["ip_inst"];
        let kind = ip["component_reference"].as_str().unwrap_or("").split(':').nth(2).unwrap_or("").to_string();
        for (group, map) in [("model_parameters", &mut p), ("component_parameters", &mut c)] {
            if let Some(m) = ip["parameters"][group].as_object() {
                for (k, v) in m {
                    map.insert(k.clone(), v[0]["value"].as_str().unwrap_or("").to_string());
                }
            }
        }
        return Ok(Xci { kind, name: ip["xci_name"].as_str().unwrap_or("").to_string(), p, c });
    }
    let after = |tag: &str, end: char| text.split_once(tag).map(|(_, r)| r.split(end).next().unwrap_or("").to_string());
    let kind = text.split_once("<spirit:componentRef").and_then(|(_, r)| r.split_once("spirit:name=\"")).map(|(_, r)| r.split('"').next().unwrap_or("").to_string());
    for (tag, map) in [("MODELPARAM_VALUE.", &mut p), ("\"PARAM_VALUE.", &mut c)] {
        // Only `...Id="TAG.K">value<`: other elements name the parameter too
        // (`<xilinx:configElementInfo xilinx:referenceId="PARAM_VALUE.K" .../>`).
        for part in text.split(tag).skip(1) {
            if let Some((k, v)) = part.split_once("\">") {
                if !k.contains('"') {
                    map.insert(k.to_string(), unescape(v.split('<').next().unwrap_or("")));
                }
            }
        }
    }
    Ok(Xci { kind: kind.unwrap_or_default(), name: after("<spirit:instanceName>", '<').unwrap_or_default(), p, c })
}

/// XML text: `&amp;` and friends.
fn unescape(v: &str) -> String {
    v.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// The module for one `.xci`, or why Helion cannot build it.
pub fn from_xci(text: &str, file: &str) -> Result<Ip, String> {
    from_xci_for_part(text, file, None)
}

/// Like [`from_xci`], using `part` (e.g. `xc7z020clg484-1`) for speed-grade
/// checks such as `clk_wiz` VCO bounds (`HELION_GAPS G192`).
pub fn from_xci_for_part(text: &str, file: &str, part: Option<&str>) -> Result<Ip, String> {
    let Xci { kind, name, p, c } = read(text).map_err(|e| format!("{file}: {e}"))?;
    from_kind_params(&kind, &name, &p, &c, file, part)
}

pub(crate) fn from_kind_params(
    kind: &str,
    name: &str,
    p: &HashMap<String, String>,
    c: &HashMap<String, String>,
    file: &str,
    part: Option<&str>,
) -> Result<Ip, String> {
    match kind {
        "clk_wiz" => clk_wiz(name, p, part).map_err(|e| format!("{file}: clocking wizard '{name}': {e}")),
        "ila" => ila(name, p).map_err(|e| format!("{file}: logic analyser '{name}': {e}")),
        "blk_mem_gen" => bmg::blk_mem_gen(name, p, c, file).map_err(|e| format!("{file}: block memory '{name}': {e}")),
        "fifo_generator" => fifo::fifo_generator(name, p).map_err(|e| format!("{file}: FIFO '{name}': {e}")),
        "floating_point" => float::floating_point(name, p).map_err(|e| format!("{file}: floating-point operator '{name}': {e}")),
        "c_addsub" => arith::c_addsub(name, p).map_err(|e| format!("{file}: adder '{name}': {e}")),
        "mult_gen" => arith::mult_gen(name, p).map_err(|e| format!("{file}: multiplier '{name}': {e}")),
        "vio" => vio(name, p, c).map_err(|e| format!("{file}: virtual I/O '{name}': {e}")),
        "c_counter_binary" => arith::c_counter_binary(name, p).map_err(|e| format!("{file}: counter '{name}': {e}")),
        "xlconstant" | "xlconcat" | "xlslice" => glue(kind, name, p).map_err(|e| format!("{file}: {kind} '{name}': {e}")),
        "dds_compiler" => dds::dds_compiler(name, p).map_err(|e| format!("{file}: DDS '{name}': {e}")),
        "xfft" => fft::xfft(name, p).map_err(|e| format!("{file}: FFT '{name}': {e}")),
        "fir_compiler" => fir::fir_compiler(name, p, c, file).map_err(|e| format!("{file}: FIR '{name}': {e}")),
        "cordic" => cordic::cordic(name, p).map_err(|e| format!("{file}: CORDIC '{name}': {e}")),
        "axi_dynclk" => dynclk::axi_dynclk(name, p).map_err(|e| format!("{file}: axi_dynclk '{name}': {e}")),
        _ => Err(format!("{file}: IP '{kind}' ('{name}') is not built by Helion yet (HELION_GAPS G188)")),
    }
}

/// Whether a source file is output Vivado generated for the IP `module`
/// (its wrapper `vio_0.v`, or anything in a folder of that name such as
/// `ip/vio_0/synth/` or the core's own `misc/blk_mem_gen_v8_4.vhd`), which
/// the IP built from the `.xci` replaces as Vivado's project flow does.
pub fn generated_for(path: &str, module: &str) -> bool {
    let m = module.to_ascii_lowercase();
    let p = std::path::Path::new(path);
    p.file_stem().is_some_and(|s| s.to_string_lossy().to_ascii_lowercase() == m)
        || p.parent().is_some_and(|d| d.components().any(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase() == m))
}

/// The integrated logic analyser only watches the design, so the design
/// is built without it: an empty module with the analyser's ports.
fn ila(name: &str, p: &HashMap<String, String>) -> Result<Ip, String> {
    if p.get("C_MONITOR_TYPE").is_some_and(|t| t != "Native") {
        return Err("only native probes are supported (HELION_GAPS G188)".into());
    }
    let n: usize = p.get("C_NUM_OF_PROBES").and_then(|v| v.parse().ok()).ok_or("the .xci has no C_NUM_OF_PROBES")?;
    let mut ports = vec!["input clk".to_string()];
    let mut inputs = vec!["clk".to_string()];
    for i in 0..n {
        let w: u32 = p.get(&format!("C_PROBE{i}_WIDTH")).and_then(|v| v.parse().ok()).unwrap_or(1);
        ports.push(format!("input [{}:0] probe{i}", w.max(1) - 1));
        inputs.push(format!("probe{i}"));
    }
    Ok(Ip {
        module: name.to_string(),
        sv: format!("module {name} ({});\nendmodule\n", ports.join(", ")),
        inputs,
        outputs: Vec::new(),
        note: format!("logic analyser '{name}' is left out of the build: Helion has no debug cores yet (HELION_GAPS G186), so its probes connect to nothing"),
    })
}

/// The virtual I/O core is written from a JTAG host, which a Helion build
/// has no core for (HELION_GAPS G186): its outputs keep the initial values
/// Vivado's core powers up with, and its inputs go nowhere.
fn vio(name: &str, p: &HashMap<String, String>, c: &HashMap<String, String>) -> Result<Ip, String> {
    // Older .xci files keep the probe settings only as component parameters.
    let get = |k: &str| c.get(k).or(p.get(k)).map(|v| v.trim()).ok_or(format!("the .xci has no {k}"));
    let num = |k: &str| get(k)?.parse::<u64>().map_err(|_| format!("{k} is not a number"));
    let (mut ports, mut inputs, mut outputs, mut body) = (vec!["input clk".to_string()], vec!["clk".to_string()], Vec::new(), String::new());
    for i in 0..num("C_NUM_PROBE_IN")? {
        ports.push(format!("input [{}:0] probe_in{i}", num(&format!("C_PROBE_IN{i}_WIDTH"))?.max(1) - 1));
        inputs.push(format!("probe_in{i}"));
    }
    for i in 0..num("C_NUM_PROBE_OUT")? {
        let w = num(&format!("C_PROBE_OUT{i}_WIDTH"))?.max(1);
        let v = get(&format!("C_PROBE_OUT{i}_INIT_VAL")).unwrap_or("0x0");
        let hex = v.strip_prefix("0x").or(v.strip_prefix("0X")).unwrap_or(v);
        if hex.is_empty() || !hex.chars().all(|ch| ch.is_ascii_hexdigit()) {
            return Err(format!("C_PROBE_OUT{i}_INIT_VAL `{v}` is not a hex number"));
        }
        ports.push(format!("output [{}:0] probe_out{i}", w - 1));
        body += &format!("  assign probe_out{i} = {w}'h{hex};\n");
        outputs.push(format!("probe_out{i}"));
    }
    Ok(Ip {
        module: name.to_string(),
        sv: format!("module {name} ({});\n{body}endmodule\n", ports.join(", ")),
        inputs,
        outputs,
        note: format!("virtual I/O '{name}' is built without its JTAG host (HELION_GAPS G186): its outputs keep their initial values and its inputs connect to nothing"),
    })
}

/// The block-design glue cores: a constant (`xlconstant` 1.1), a
/// concatenation (`xlconcat` 2.1, `In0` lowest) and a bit range (`xlslice` 1.0).
fn glue(kind: &str, name: &str, p: &HashMap<String, String>) -> Result<Ip, String> {
    let get = |k: &str| p.get(k).map(|v| v.trim()).ok_or(format!("the .xci has no {k}"));
    let num = |k: &str| get(k)?.parse::<u64>().map_err(|_| format!("{k} is not a number"));
    let (mut ports, mut inputs) = (Vec::new(), Vec::new());
    let (out, w, body) = match kind {
        "xlconstant" => {
            let (w, v) = (num("CONST_WIDTH")?.max(1), get("CONST_VAL")?);
            let lit = match v.strip_prefix("0x").or(v.strip_prefix("0X")) {
                Some(h) if !h.is_empty() && h.chars().all(|c| c.is_ascii_hexdigit()) => format!("{w}'h{h}"),
                None if !v.is_empty() && v.chars().all(|c| c.is_ascii_digit()) => format!("{w}'d{v}"),
                _ => return Err(format!("CONST_VAL `{v}` is not a number")),
            };
            ("dout", w, format!("  assign dout = {lit};\n"))
        }
        "xlconcat" => {
            let mut parts = Vec::new();
            for i in 0..num("NUM_PORTS")? {
                ports.push(format!("input [{}:0] In{i}", num(&format!("IN{i}_WIDTH"))?.max(1) - 1));
                inputs.push(format!("In{i}"));
                parts.insert(0, format!("In{i}"));
            }
            ("dout", num("dout_width")?.max(1), format!("  assign dout = {{{}}};\n", parts.join(", ")))
        }
        _ => {
            let (from, to) = (num("DIN_FROM")?, num("DIN_TO")?);
            if from < to {
                return Err("a reversed range (DIN_FROM below DIN_TO) is not supported yet (HELION_GAPS G188)".into());
            }
            ports.push(format!("input [{}:0] Din", num("DIN_WIDTH")?.max(1) - 1));
            inputs.push("Din".into());
            ("Dout", from - to + 1, format!("  assign Dout = Din[{from}:{to}];\n"))
        }
    };
    ports.push(format!("output [{}:0] {out}", w - 1));
    Ok(Ip { module: name.to_string(), sv: format!("module {name} ({});\n{body}endmodule\n", ports.join(", ")), inputs, outputs: vec![out.into()], note: String::new() })
}

fn clk_wiz(name: &str, p: &HashMap<String, String>, part: Option<&str>) -> Result<Ip, String> {
    let get = |k: &str| p.get(k).map(String::as_str).ok_or_else(|| format!("the .xci has no {k}"));
    let num = |k: &str| get(k)?.trim().parse::<f64>().map_err(|_| format!("{k} is not a number"));
    let on = |k: &str| p.get(k).is_some_and(|v| v == "1");
    for k in [
        "C_USE_DYN_RECONFIG", "C_USE_DYN_PHASE_SHIFT", "C_USE_INCLK_SWITCHOVER", "C_USE_SPREAD_SPECTRUM", "C_USE_SAFE_CLOCK_STARTUP",
        "C_USE_CLK_VALID", "C_USE_STATUS", "C_USE_FREEZE", "C_USE_CLKFB_STOPPED", "C_USE_INCLK_STOPPED", "C_USE_CLOCK_SEQUENCING", "C_USE_CLKOUT1_BAR",
        "C_USE_CLKOUT2_BAR", "C_USE_CLKOUT3_BAR", "C_USE_CLKOUT4_BAR",
    ] {
        if on(k) {
            return Err(format!("option {k} is not supported yet (HELION_GAPS G192)"));
        }
    }
    if get("C_PRIM_SOURCE")?.starts_with("Differential") {
        return Err("a differential input clock is not supported yet (HELION_GAPS G192)".into());
    }
    if get("C_FEEDBACK_SOURCE").unwrap_or("FDBK_AUTO") != "FDBK_AUTO" {
        return Err("feedback from outside the wizard (FDBK_ONCHIP / FDBK_OFFCHIP) is not supported yet (HELION_GAPS G192)".into());
    }
    let pll = get("C_PRIMITIVE")? == "PLL";
    let n = num("C_NUM_OUT_CLKS")? as usize;
    let period = num("C_MMCM_CLKIN1_PERIOD")?;
    // The wizard's own solved dividers, fractional ones included (the MMCM's
    // fractional counters are built since G56).
    let (m, d) = (num("C_MMCM_CLKFBOUT_MULT_F")?, num("C_MMCM_DIVCLK_DIVIDE")? as u64);
    if period <= 0.0 || d == 0 {
        return Err("CLKIN1_PERIOD and DIVCLK_DIVIDE must be positive (HELION_GAPS G192)".into());
    }
    let speed = part
        .and_then(|s| s.rsplit_once('-').map(|(_, g)| g.trim()))
        .unwrap_or("1");
    let (vco_min, vco_max) = match (pll, speed) {
        (false, "3") => (600.0, 1600.0),
        (false, "2") => (600.0, 1440.0),
        (false, _) => (600.0, 1200.0),
        (true, "3") => (800.0, 2133.0),
        (true, "2") => (800.0, 1866.0),
        (true, _) => (800.0, 1600.0),
    };
    let vco_mhz = (1000.0 / period) * m / (d as f64);
    if vco_mhz < vco_min - 0.1 || vco_mhz > vco_max + 0.1 {
        return Err(format!(
            "VCO frequency {vco_mhz:.2} MHz outside {vco_min:.0}..={vco_max:.0} MHz for speed grade -{speed} (HELION_GAPS G192)"
        ));
    }
    let o: Vec<f64> = (0..n).map(|i| num(&if i == 0 { "C_MMCM_CLKOUT0_DIVIDE_F".to_string() } else { format!("C_MMCM_CLKOUT{i}_DIVIDE") })).collect::<Result<_, _>>()?;
    if pll && (m.fract() != 0.0 || o[0].fract() != 0.0) {
        return Err(format!("a PLL has no fractional divider (multiplier {m}, output divide {})", o[0]));
    }
    let port = |k: &str| get(k).map(str::to_string);
    let outs: Vec<String> = (1..=n).map(|i| port(&format!("C_CLK_OUT{i}_PORT"))).collect::<Result<_, _>>()?;
    let clk_in = port("C_PRIMARY_PORT")?;
    let (mut ports, mut inputs, mut outputs) = (vec![format!("input {clk_in}")], vec![clk_in.clone()], outs.clone());
    let mut rst = "1'b0".to_string();
    if on("C_USE_RESET") {
        let r = port("C_RESET_PORT")?;
        ports.push(format!("input {r}"));
        inputs.push(r.clone());
        rst = if on("C_RESET_LOW") { format!("~{r}") } else { r };
    }
    let mut pwrdwn = "1'b0".to_string();
    if on("C_USE_POWER_DOWN") {
        let pd = p.get("C_POWER_DOWN_PORT").map(|s| s.trim().to_string()).unwrap_or_else(|| "power_down".into());
        ports.push(format!("input {pd}"));
        inputs.push(pd.clone());
        pwrdwn = pd;
    }
    ports.extend(outs.iter().map(|o| format!("output {o}")));
    let mut locked = String::new();
    if on("C_USE_LOCKED") {
        let l = port("C_LOCKED_PORT")?;
        ports.push(format!("output {l}"));
        locked = format!(", .LOCKED({l})");
        outputs.push(l);
    }
    let mut attrs = format!(".CLKIN1_PERIOD({period:.3}), .DIVCLK_DIVIDE({d}), ");
    attrs += &if pll { format!(".CLKFBOUT_MULT({})", m as u64) } else { format!(".CLKFBOUT_MULT_F({m:.3})") };
    let (mut pins, mut bufs) = (String::new(), String::new());
    for i in 0..n {
        attrs += &match (pll, i) {
            (false, 0) => format!(", .CLKOUT0_DIVIDE_F({:.3})", o[0]),
            _ => format!(", .CLKOUT{i}_DIVIDE({})", o[i] as u64),
        };
        attrs += &format!(", .CLKOUT{i}_PHASE({:.3}), .CLKOUT{i}_DUTY_CYCLE({:.3})", num(&format!("C_MMCM_CLKOUT{i}_PHASE"))?, num(&format!("C_MMCM_CLKOUT{i}_DUTY_CYCLE"))?);
        pins += &format!(", .CLKOUT{i}(o[{i}])");
        bufs += &format!("  BUFG buf{i} (.I(o[{i}]), .O({}));\n", outs[i]);
    }
    // Phase alignment (the wizard's default) puts a BUFG in the feedback loop,
    // so the outputs line up with the input pin; without it the loop is direct.
    let (fbo, fbw, fbbuf) = match on("C_USE_PHASE_ALIGNMENT") {
        true => ("fbo", "fbo, fb", "  BUFG fbbuf (.I(fbo), .O(fb));\n"),
        false => ("fb", "fb", ""),
    };
    let sv = format!(
        "module {name} ({});\n  wire {fbw};\n  wire [{}:0] o;\n  {} #({attrs}) cmt (.CLKIN1({clk_in}), .CLKFBIN(fb), .CLKFBOUT({fbo}), .PWRDWN({pwrdwn}), .RST({rst}){pins}{locked});\n{fbbuf}{bufs}endmodule\n",
        ports.join(", "),
        n - 1,
        if pll { "PLLE2_BASE" } else { "MMCME2_BASE" },
    );
    Ok(Ip { module: name.to_string(), sv, inputs, outputs, note: String::new() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn xci(json: bool, m: &str, o0: &str) -> String {
        let p = [
            ("C_PRIMITIVE", "MMCM"), ("C_PRIM_SOURCE", "Single_ended_clock_capable_pin"), ("C_NUM_OUT_CLKS", "2"), ("C_MMCM_CLKIN1_PERIOD", "10.000"),
            ("C_MMCM_CLKFBOUT_MULT_F", m), ("C_MMCM_DIVCLK_DIVIDE", "1"), ("C_MMCM_CLKOUT0_DIVIDE_F", o0), ("C_MMCM_CLKOUT1_DIVIDE", "73"),
            ("C_MMCM_CLKOUT0_PHASE", "0.000"), ("C_MMCM_CLKOUT0_DUTY_CYCLE", "0.500"), ("C_MMCM_CLKOUT1_PHASE", "90.000"), ("C_MMCM_CLKOUT1_DUTY_CYCLE", "0.500"),
            ("C_CLK_OUT1_PORT", "clk_out1"), ("C_CLK_OUT2_PORT", "clk_vga"), ("C_PRIMARY_PORT", "clk_in1"), ("C_USE_RESET", "1"), ("C_RESET_LOW", "1"),
            ("C_RESET_PORT", "resetn"), ("C_USE_LOCKED", "1"), ("C_LOCKED_PORT", "locked"), ("C_USE_DYN_RECONFIG", "0"),
        ];
        if json {
            let body: Vec<String> = p.iter().map(|(k, v)| format!("\"{k}\": [ {{ \"value\": \"{v}\" }} ]")).collect();
            format!("{{ \"ip_inst\": {{ \"xci_name\": \"clk_wiz_0\", \"component_reference\": \"xilinx.com:ip:clk_wiz:6.0\", \"parameters\": {{ \"model_parameters\": {{ {} }} }} }} }}", body.join(", "))
        } else {
            let body: String = p.iter().map(|(k, v)| format!("<spirit:configurableElementValue spirit:referenceId=\"MODELPARAM_VALUE.{k}\">{v}</spirit:configurableElementValue>")).collect();
            format!("<?xml version=\"1.0\"?><spirit:design><spirit:componentInstance><spirit:instanceName>clk_wiz_0</spirit:instanceName><spirit:componentRef spirit:vendor=\"xilinx.com\" spirit:library=\"ip\" spirit:name=\"clk_wiz\" spirit:version=\"5.4\"/>{body}</spirit:componentInstance></spirit:design>")
        }
    }

    /// Both file formats give the same module, with the wizard's ports and
    /// the stored dividers.
    #[test]
    fn clocking_wizard_is_built_from_either_xci_format() {
        let a = from_xci(&xci(true, "10.000", "40.000"), "a.xci").unwrap();
        let b = from_xci(&xci(false, "10.000", "40.000"), "b.xci").unwrap();
        assert_eq!(a.sv, b.sv);
        assert_eq!(a.module, "clk_wiz_0");
        assert_eq!(a.outputs, ["clk_out1", "clk_vga", "locked"]);
        assert_eq!(
            a.upper_case_wrapper(),
            "module CLK_WIZ_0 (input CLK_IN1, input RESETN, output CLK_OUT1, output CLK_VGA, output LOCKED);\n  clk_wiz_0 u (.clk_in1(CLK_IN1), .resetn(RESETN), .clk_out1(CLK_OUT1), .clk_vga(CLK_VGA), .locked(LOCKED));\nendmodule\n"
        );
        for part in ["module clk_wiz_0 (input clk_in1, input resetn, output clk_out1, output clk_vga, output locked);", "MMCME2_BASE #(", ".CLKFBOUT_MULT_F(10.000)", ".CLKOUT0_DIVIDE_F(40.000)", ".CLKOUT1_DIVIDE(73)", ".CLKOUT1_PHASE(90.000)", ".RST(~resetn)", "BUFG buf1 (.I(o[1]), .O(clk_vga));"] {
            assert!(a.sv.contains(part), "{part} missing in\n{}", a.sv);
        }
    }

    /// G192: Vivado's own dividers are kept, fractional ones too (9.125 /
    /// 36.5 makes 25 MHz from 100 MHz), and phase alignment, the wizard's
    /// default, puts the feedback through a BUFG as Vivado's wizard does.
    #[test]
    fn wizard_keeps_its_dividers_and_feedback_buffer() {
        let ip = from_xci(&xci(true, "9.125", "36.500"), "a.xci").unwrap();
        for part in [".CLKFBOUT_MULT_F(9.125)", ".CLKOUT0_DIVIDE_F(36.500)", ".CLKOUT1_DIVIDE(73)", ".CLKFBIN(fb), .CLKFBOUT(fb)"] {
            assert!(ip.sv.contains(part), "{part} missing in\n{}", ip.sv);
        }
        let aligned = xci(true, "9.125", "36.500").replace("\"C_USE_DYN_RECONFIG\"", "\"C_USE_PHASE_ALIGNMENT\": [ { \"value\": \"1\" } ], \"C_USE_DYN_RECONFIG\"");
        let ip = from_xci(&aligned, "a.xci").unwrap();
        for part in [".CLKFBIN(fb), .CLKFBOUT(fbo)", "BUFG fbbuf (.I(fbo), .O(fb));"] {
            assert!(ip.sv.contains(part), "{part} missing in\n{}", ip.sv);
        }
        let e = from_xci(&xci(true, "9.125", "36.500").replace("\"MMCM\"", "\"PLL\""), "a.xci").err().unwrap();
        assert!(e.contains("PLL has no fractional"), "{e}");
        let e = from_xci(&aligned.replace("\"C_USE_PHASE_ALIGNMENT\"", "\"C_FEEDBACK_SOURCE\": [ { \"value\": \"FDBK_ONCHIP\" } ], \"C_X\""), "a.xci").err().unwrap();
        assert!(e.contains("FDBK_ONCHIP"), "{e}");
    }

    /// Kinds Helion does not build are named; the logic analyser is left out.
    #[test]
    fn unknown_ip_is_named_and_the_logic_analyser_left_out() {
        let e = from_xci(&xci(true, "10.000", "40.000").replace("clk_wiz:6.0", "bogus_ip:9.1"), "v.xci").err().unwrap();
        assert!(e.contains("'bogus_ip'") && e.contains("G188"), "{e}");
        // A logic analyser is an empty module with its ports, and defaults missing C_PROBE0_WIDTH to 1.
        let ila = from_xci("{ \"ip_inst\": { \"xci_name\": \"ila_0\", \"component_reference\": \"xilinx.com:ip:ila:6.2\", \"parameters\": { \"model_parameters\": { \"C_NUM_OF_PROBES\": [ { \"value\": \"2\" } ], \"C_PROBE1_WIDTH\": [ { \"value\": \"11\" } ] } } } }", "i.xci").unwrap();
        assert_eq!(ila.sv, "module ila_0 (input clk, input [0:0] probe0, input [10:0] probe1);\nendmodule\n");
        assert!(ila.note.contains("left out"), "{}", ila.note);
    }

    /// A JSON `.xci` of `kind` with these model and component parameters.
    fn json_xci(kind: &str, name: &str, model: &[(&str, &str)], user: &[(&str, &str)]) -> String {
        let group = |ps: &[(&str, &str)]| ps.iter().map(|(k, v)| format!("\"{k}\": [ {{ \"value\": \"{v}\" }} ]")).collect::<Vec<_>>().join(", ");
        format!(
            "{{ \"ip_inst\": {{ \"xci_name\": \"{name}\", \"component_reference\": \"xilinx.com:ip:{kind}:1.0\", \"parameters\": {{ \"component_parameters\": {{ {} }}, \"model_parameters\": {{ {} }} }} }} }}",
            group(user),
            group(model)
        )
    }

    static HARD_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// The device cells (block RAM, DSP) Helion's synthesis makes of `ip`.
    fn hard_cells(ip: &Ip) -> Vec<String> {
        let _g = HARD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        helion_sv::v2::set_hard(true);
        // As zedbit's v2 flow: word-level `+` and `*` reach carry chains and DSP48s.
        helion_sv::v2::dag::set_carry_arith(true);
        let s = helion_sv::synth_sv_v2(&ip.sv, "ip.sv", Some(&ip.module)).unwrap_or_else(|e| panic!("{e}\n{}", ip.sv));
        s.design
            .cells
            .iter()
            .filter_map(|c| match c.kind {
                helion_ir::CellKind::BlackBox { module } => Some(helion_ir::resolve(module).to_string()),
                _ => None,
            })
            .collect()
    }

    /// Block memory generator settings: a memory of `mt` type, 8 x 1024.
    fn bmg(mt: &'static str, extra: &[(&'static str, &'static str)]) -> Vec<(&'static str, &'static str)> {
        let mut p = vec![
            ("C_INTERFACE_TYPE", "0"), ("C_MEM_TYPE", "1"), ("C_WRITE_WIDTH_A", "8"), ("C_READ_WIDTH_A", "8"), ("C_WRITE_DEPTH_A", "1024"), ("C_READ_DEPTH_A", "1024"),
            ("C_WRITE_WIDTH_B", "8"), ("C_READ_WIDTH_B", "8"), ("C_ADDRA_WIDTH", "10"), ("C_ADDRB_WIDTH", "10"), ("C_HAS_RSTA", "0"), ("C_HAS_RSTB", "0"),
            ("C_HAS_ENA", "0"), ("C_HAS_ENB", "1"), ("C_HAS_REGCEA", "0"), ("C_HAS_REGCEB", "0"), ("C_USE_BYTE_WEA", "0"), ("C_WEA_WIDTH", "1"),
            ("C_HAS_MEM_OUTPUT_REGS_A", "0"), ("C_HAS_MEM_OUTPUT_REGS_B", "0"), ("C_HAS_MUX_OUTPUT_REGS_A", "0"), ("C_HAS_MUX_OUTPUT_REGS_B", "0"),
            ("C_INITA_VAL", "0"), ("C_INITB_VAL", "0"), ("C_WRITE_MODE_A", "READ_FIRST"), ("C_WRITE_MODE_B", "WRITE_FIRST"), ("C_LOAD_INIT_FILE", "0"),
            ("C_INIT_FILE_NAME", "no_coe_file_loaded"), ("C_USE_ECC", "0"), ("C_MUX_PIPELINE_STAGES", "0"),
        ];
        p[1].1 = mt;
        for &(k, v) in extra {
            match p.iter_mut().find(|e| e.0 == k) {
                Some(e) => e.1 = v,
                None => p.push((k, v)),
            }
        }
        p
    }

    /// G188: a simple dual-port block memory (design 87's `blk_mem_gen_conv1`)
    /// and a ROM loaded from its COE file behind an output register (design
    /// 141's `charLib`) are built, each as one RAMB18E1.
    #[test]
    fn block_memory_generator_is_built_as_block_ram() {
        let sdp = from_xci(&json_xci("blk_mem_gen", "bram_sdp", &bmg("1", &[]), &[]), "a.xci").unwrap();
        assert_eq!(sdp.inputs, ["clka", "wea", "addra", "dina", "clkb", "enb", "addrb"]);
        assert_eq!(sdp.outputs, ["doutb"]);
        assert!(sdp.sv.starts_with("module bram_sdp (input clka, input [0:0] wea, input [9:0] addra, input [7:0] dina, input clkb, input enb, input [9:0] addrb, output [7:0] doutb);"), "{}", sdp.sv);
        assert_eq!(hard_cells(&sdp), ["RAMB18E1"], "{}", sdp.sv);
        // The upper-case copy a VHDL design instances keeps the buses' widths.
        assert!(sdp.upper_case_wrapper().starts_with("module BRAM_SDP (input CLKA, input [0:0] WEA, input [9:0] ADDRA, input [7:0] DINA, "), "{}", sdp.upper_case_wrapper());

        let dir = std::env::temp_dir().join(format!("helion_ip_coe_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("ip")).unwrap();
        // A comment line, radix 16, words split over lines; the rest of the depth is 0.
        std::fs::write(dir.join("rom.coe"), "; font\nmemory_initialization_radix=16;\nmemory_initialization_vector=\n12, 3f,\n0 ff;\n").unwrap();
        let rom = bmg("3", &[("C_HAS_ENB", "0"), ("C_HAS_MEM_OUTPUT_REGS_A", "1"), ("C_WRITE_MODE_A", "WRITE_FIRST"), ("C_LOAD_INIT_FILE", "1"), ("C_INIT_FILE_NAME", "rom.mif")]);
        let xci = dir.join("ip").join("rom.xci");
        let rom = from_xci(&json_xci("blk_mem_gen", "rom", &rom, &[("Coe_File", "../rom.coe")]), xci.to_str().unwrap()).unwrap();
        assert_eq!(rom.inputs, ["clka", "addra"]);
        assert_eq!(rom.outputs, ["douta"]);
        for part in ["mem[0] = 8'h12;", "mem[1] = 8'h3f;", "mem[3] = 8'hff;", "r_a <= mem[addra];", "o_a <= r_a;", "assign douta = o_a;"] {
            assert!(rom.sv.contains(part), "{part} missing in\n{}", rom.sv);
        }
        assert!(!rom.sv.contains("mem[2] ="), "{}", rom.sv);
        assert_eq!(hard_cells(&rom), ["RAMB18E1"], "{}", rom.sv);
        // Design 87's true dual-port 8 x 8192, no-change on both ports: block RAM, not flops
        // (four RAMB18E1 where Vivado packs two RAMB36E1: the same 64 Kb).
        let tdp = bmg("2", &[("C_WRITE_DEPTH_A", "8192"), ("C_READ_DEPTH_A", "8192"), ("C_ADDRA_WIDTH", "13"), ("C_ADDRB_WIDTH", "13"), ("C_HAS_ENA", "1"), ("C_WRITE_MODE_A", "NO_CHANGE"), ("C_WRITE_MODE_B", "NO_CHANGE")]);
        let tdp = from_xci(&json_xci("blk_mem_gen", "tdp", &tdp, &[]), "t.xci").unwrap();
        assert_eq!(hard_cells(&tdp), ["RAMB18E1"; 4], "{}", tdp.sv);
        // A contents file that is not there stops the build by name.
        let e = from_xci(&json_xci("blk_mem_gen", "rom", &bmg("3", &[("C_LOAD_INIT_FILE", "1")]), &[("Coe_File", "gone.coe")]), xci.to_str().unwrap()).err().unwrap();
        assert!(e.contains("gone.coe"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// G188: the adder (design 251's 48-bit add/subtract with an `ADD` pin),
    /// the multiplier, the counter and the block-design glue cores are built
    /// with the ports of Vivado's stub; the virtual I/O core drives its
    /// initial values and says so.
    #[test]
    fn arithmetic_glue_and_virtual_io_cores_are_built() {
        let add = [
            ("C_A_WIDTH", "48"), ("C_B_WIDTH", "48"), ("C_OUT_WIDTH", "48"), ("C_A_TYPE", "0"), ("C_B_TYPE", "0"), ("C_LATENCY", "0"), ("C_ADD_MODE", "2"),
            ("C_B_CONSTANT", "0"), ("C_HAS_C_IN", "0"), ("C_HAS_C_OUT", "0"), ("C_HAS_CE", "0"), ("C_HAS_SCLR", "0"), ("C_HAS_BYPASS", "0"),
        ];
        let add = from_xci(&json_xci("c_addsub", "c_addsub_0", &add, &[]), "a.xci").unwrap();
        assert_eq!(add.inputs, ["A", "B", "ADD"]);
        assert!(add.sv.contains("ADD ? A + B : A - B"), "{}", add.sv);
        hard_cells(&add);

        let mul = [
            ("C_A_WIDTH", "24"), ("C_B_WIDTH", "24"), ("C_A_TYPE", "0"), ("C_B_TYPE", "0"), ("C_OUT_HIGH", "47"), ("C_OUT_LOW", "0"), ("C_MULT_TYPE", "1"),
            ("C_LATENCY", "2"), ("C_HAS_CE", "1"), ("C_HAS_SCLR", "0"), ("C_HAS_ZERO_DETECT", "0"), ("C_ROUND_OUTPUT", "0"), ("C_B_VALUE", "10000001"),
        ];
        let mul = from_xci(&json_xci("mult_gen", "mult_gen_0", &mul, &[]), "m.xci").unwrap();
        assert_eq!(mul.inputs, ["CLK", "A", "B", "CE"]);
        assert!(mul.sv.contains("assign P = q2;"), "{}", mul.sv);
        assert!(hard_cells(&mul).iter().any(|c| c == "DSP48E1"), "{}", mul.sv);

        let cnt = [
            ("C_WIDTH", "8"), ("C_HAS_CE", "1"), ("C_HAS_SCLR", "1"), ("C_RESTRICT_COUNT", "0"), ("C_COUNT_BY", "1"), ("C_COUNT_MODE", "2"), ("C_HAS_THRESH0", "0"),
            ("C_HAS_LOAD", "0"), ("C_LATENCY", "1"), ("C_FB_LATENCY", "0"), ("C_AINIT_VAL", "0"), ("C_SINIT_VAL", "0"), ("C_CE_OVERRIDES_SYNC", "0"),
            ("C_HAS_SSET", "0"), ("C_HAS_SINIT", "0"),
        ];
        let cnt = from_xci(&json_xci("c_counter_binary", "cnt", &cnt, &[]), "c.xci").unwrap();
        assert_eq!(cnt.inputs, ["CLK", "CE", "SCLR", "UP"]);
        assert!(cnt.sv.contains("if (SCLR) q <= 0; else if (CE) q <= UP ? q + 1'b1 : q - 1'b1;"), "{}", cnt.sv);
        hard_cells(&cnt);

        let k = from_xci(&json_xci("xlconstant", "k", &[("CONST_WIDTH", "3"), ("CONST_VAL", "0x5")], &[]), "k.xci").unwrap();
        assert_eq!(k.sv, "module k (output [2:0] dout);\n  assign dout = 3'h5;\nendmodule\n");
        let cat = from_xci(&json_xci("xlconcat", "cat", &[("NUM_PORTS", "2"), ("IN0_WIDTH", "1"), ("IN1_WIDTH", "3"), ("IN2_WIDTH", "1"), ("dout_width", "4")], &[]), "j.xci").unwrap();
        assert_eq!(cat.sv, "module cat (input [0:0] In0, input [2:0] In1, output [3:0] dout);\n  assign dout = {In1, In0};\nendmodule\n");
        let sl = from_xci(&json_xci("xlslice", "sl", &[("DIN_WIDTH", "8"), ("DIN_FROM", "7"), ("DIN_TO", "4")], &[]), "s.xci").unwrap();
        assert_eq!(sl.sv, "module sl (input [7:0] Din, output [3:0] Dout);\n  assign Dout = Din[7:4];\nendmodule\n");

        // Design 44's switches: the probe settings are component parameters there.
        let vio = [("C_NUM_PROBE_IN", "0"), ("C_NUM_PROBE_OUT", "2"), ("C_PROBE_OUT0_WIDTH", "1"), ("C_PROBE_OUT1_WIDTH", "7"), ("C_PROBE_OUT1_INIT_VAL", "0x2a")];
        let vio = from_xci(&json_xci("vio", "vio_0", &[], &vio), "v.xci").unwrap();
        assert_eq!(vio.sv, "module vio_0 (input clk, output [0:0] probe_out0, output [6:0] probe_out1);\n  assign probe_out0 = 1'h0;\n  assign probe_out1 = 7'h2a;\nendmodule\n");
        assert!(vio.note.contains("initial values"), "{}", vio.note);
        // Design 228's IP-XACT .xci names each parameter again, valueless, further down.
        let xml = "<spirit:componentRef spirit:vendor=\"xilinx.com\" spirit:library=\"ip\" spirit:name=\"vio\" spirit:version=\"3.0\"/><spirit:instanceName>vio_0</spirit:instanceName>\
            <spirit:configurableElementValue spirit:referenceId=\"PARAM_VALUE.C_NUM_PROBE_IN\">0</spirit:configurableElementValue>\
            <spirit:configurableElementValue spirit:referenceId=\"PARAM_VALUE.C_NUM_PROBE_OUT\">1</spirit:configurableElementValue>\
            <spirit:configurableElementValue spirit:referenceId=\"PARAM_VALUE.C_PROBE_OUT0_WIDTH\">1</spirit:configurableElementValue>\
            <xilinx:configElementInfo xilinx:referenceId=\"PARAM_VALUE.C_NUM_PROBE_IN\" xilinx:valueSource=\"user\"/>\n  <xilinx:x>";
        assert_eq!(from_xci(xml, "v.xci").unwrap().sv, "module vio_0 (input clk, output [0:0] probe_out0);\n  assign probe_out0 = 1'h0;\nendmodule\n");
    }

    /// G188: design 114's `fifo_before_ram`, a common-clock 32 x 32 FIFO
    /// with a synchronous reset, has Vivado's ports and packs into two
    /// 18-bit TDP `RAMB18E1` cells in `mem.rs`; independent clocks, FWFT,
    /// counts, almost flags, and asymmetric widths are also built.
    #[test]
    fn fifo_generator_common_clock_is_built_as_block_ram() {
        let mut p = vec![
            ("C_INTERFACE_TYPE", "0"), ("C_IMPLEMENTATION_TYPE", "0"), ("C_DIN_WIDTH", "32"), ("C_DOUT_WIDTH", "32"), ("C_WR_DEPTH", "32"), ("C_RD_DEPTH", "32"),
            ("C_HAS_SRST", "1"), ("C_HAS_RST", "0"), ("C_USE_DOUT_RST", "1"), ("C_DOUT_RST_VAL", "0"), ("C_FULL_FLAGS_RST_VAL", "0"), ("C_PRELOAD_REGS", "0"),
            ("C_PROG_FULL_TYPE", "0"), ("C_PROG_EMPTY_TYPE", "0"), ("C_EN_SAFETY_CKT", "0"),
        ];
        let f = from_xci(&json_xci("fifo_generator", "fifo_before_ram", &p, &[]), "f.xci").unwrap();
        assert!(f.sv.starts_with("module fifo_before_ram (input clk, input srst, input [31:0] din, input wr_en, input rd_en, output [31:0] dout, output full, output empty);"), "{}", f.sv);
        assert_eq!(f.inputs, ["clk", "srst", "din", "wr_en", "rd_en"]);
        assert_eq!(hard_cells(&f), ["RAMB18E1", "RAMB18E1"], "{}", f.sv);
        // Independent clocks + FWFT + counts + almost flags + asymmetric widths.
        p[1].1 = "2";
        p.extend([
            ("C_PRELOAD_REGS", "1"), ("C_PRELOAD_LATENCY", "0"), ("C_HAS_RST", "1"), ("C_HAS_SRST", "0"),
            ("C_HAS_ALMOST_FULL", "1"), ("C_HAS_ALMOST_EMPTY", "1"), ("C_HAS_WR_DATA_COUNT", "1"), ("C_HAS_RD_DATA_COUNT", "1"),
            ("C_WR_DATA_COUNT_WIDTH", "5"), ("C_RD_DATA_COUNT_WIDTH", "5"),
        ]);
        let f2 = from_xci(&json_xci("fifo_generator", "f2", &p, &[]), "f.xci").unwrap();
        assert!(f2.inputs.contains(&"wr_clk".to_string()) && f2.inputs.contains(&"rd_clk".to_string()), "{}", f2.sv);
        assert!(f2.outputs.contains(&"almost_full".to_string()) && f2.outputs.contains(&"wr_data_count".to_string()), "{}", f2.sv);
        assert!(!hard_cells(&f2).is_empty(), "{}", f2.sv);
        let asym = vec![
            ("C_INTERFACE_TYPE", "0"), ("C_IMPLEMENTATION_TYPE", "0"), ("C_DIN_WIDTH", "32"), ("C_DOUT_WIDTH", "8"), ("C_WR_DEPTH", "16"), ("C_RD_DEPTH", "64"),
            ("C_HAS_SRST", "0"), ("C_HAS_RST", "0"), ("C_PRELOAD_REGS", "0"), ("C_PRELOAD_LATENCY", "1"),
        ];
        let f_asym = from_xci(&json_xci("fifo_generator", "f_asym", &asym, &[]), "fa.xci").unwrap();
        hard_cells(&f_asym);
    }

    /// G188: the HLS single-precision operators (add/sub, mul, div, sqrt,
    /// compare, fix<->float, blocking tready) synthesize cleanly.
    #[test]
    fn floating_point_add_and_multiply_are_built() {
        let p = |op: &'static str| {
            vec![
                (op, "1"), ("C_A_WIDTH", "32"), ("C_A_FRACTION_WIDTH", "24"), ("C_B_WIDTH", "32"), ("C_B_FRACTION_WIDTH", "24"), ("C_RESULT_WIDTH", "32"),
                ("C_RESULT_FRACTION_WIDTH", "24"), ("C_LATENCY", "4"), ("C_THROTTLE_SCHEME", "3"), ("C_HAS_ACLKEN", "1"), ("C_HAS_ARESETN", "0"),
            ]
        };
        let add = from_xci(&json_xci("floating_point", "fadd_ip", &p("C_HAS_ADD"), &[]), "a.xci").unwrap();
        assert_eq!(add.inputs, ["aclk", "aclken", "s_axis_a_tvalid", "s_axis_a_tdata", "s_axis_b_tvalid", "s_axis_b_tdata"]);
        assert_eq!(add.outputs, ["m_axis_result_tvalid", "m_axis_result_tdata"]);
        assert!(add.sv.contains("q4_d <= q3_d;"), "{}", add.sv);
        hard_cells(&add);
        let mul = from_xci(&json_xci("floating_point", "fmul_ip", &p("C_HAS_MULTIPLY"), &[]), "m.xci").unwrap();
        assert!(hard_cells(&mul).iter().any(|c| c == "DSP48E1"), "{}", mul.sv);
        for op in ["C_HAS_DIVIDE", "C_HAS_SQRT", "C_HAS_COMPARE", "C_HAS_FIX_TO_FLT", "C_HAS_FLT_TO_FIX"] {
            let mut spec = p(op);
            spec.push(("C_HAS_ARESETN", "1"));
            spec[8] = ("C_THROTTLE_SCHEME", "1");
            let ip = from_xci(&json_xci("floating_point", "fp_op", &spec, &[]), "op.xci").unwrap();
            assert!(ip.outputs.contains(&"s_axis_a_tready".to_string()), "{op}: {}", ip.sv);
            assert!(ip.inputs.contains(&"m_axis_result_tready".to_string()), "{op}: {}", ip.sv);
            hard_cells(&ip);
        }
    }

    /// G188 & G192: dds_compiler, xfft, fir_compiler, cordic, axi_dynclk, and
    /// clk_wiz speed-grade VCO limits.
    #[test]
    fn dsp_and_dynclk_cores_and_vco_limits_work() {
        let e = from_xci_for_part(&xci(true, "15.000", "40.000"), "v.xci", Some("xc7z020clg484-1")).unwrap_err();
        assert!(e.contains("G192") && e.contains("1500.00"), "{e}");
        from_xci_for_part(&xci(true, "15.000", "40.000"), "v.xci", Some("xc7z020clg484-3")).unwrap();

        let dds = from_xci(&json_xci("dds_compiler", "dds_0", &[("C_ACCUMULATOR_WIDTH", "16"), ("C_PHASE_ANGLE_WIDTH", "6"), ("C_OUTPUT_WIDTH", "12"), ("C_HAS_S_CONFIG", "1"), ("C_HAS_M_PHASE", "1"), ("C_M_DATA_TDATA_WIDTH", "32"), ("C_LATENCY", "2")], &[]), "dds.xci").unwrap();
        hard_cells(&dds);
        let fft = from_xci(&json_xci("xfft", "fft_0", &[("C_NFFT_MAX", "4"), ("C_INPUT_WIDTH", "16"), ("C_TWIDDLE_WIDTH", "16"), ("C_OUTPUT_WIDTH", "16"), ("C_HAS_ARESETN", "1")], &[]), "fft.xci").unwrap();
        hard_cells(&fft);
        let fir = from_xci(&json_xci("fir_compiler", "fir_0", &[("C_NUM_TAPS", "8"), ("C_DATA_WIDTH", "16"), ("C_COEF_WIDTH", "16"), ("C_OUTPUT_WIDTH", "32"), ("C_HAS_ARESETn", "1")], &[]), "fir.xci").unwrap();
        hard_cells(&fir);
        let cor = from_xci(&json_xci("cordic", "cor_0", &[("C_CORDIC_FUNCTION", "2"), ("C_INPUT_WIDTH", "16"), ("C_OUTPUT_WIDTH", "16"), ("C_ITERATIONS", "8")], &[]), "cor.xci").unwrap();
        hard_cells(&cor);
        let dynclk = from_xci(&json_xci("axi_dynclk", "dynclk_0", &[("C_S00_AXI_ADDR_WIDTH", "5"), ("C_S00_AXI_DATA_WIDTH", "32")], &[]), "dyn.xci").unwrap();
        assert!(hard_cells(&dynclk).iter().any(|c| c == "MMCME2_BASE"), "{}", dynclk.sv);
    }

    /// The files Vivado generated for an IP are known by name and folder:
    /// design 85's `ip/vio_0/synth/vio_0.v`, design 173's wrapper and core,
    /// design 78's core beside its `.xci`; the design's own files are not.
    #[test]
    fn generated_ip_files_are_known() {
        for (path, m) in [
            ("r/CRC16.gen/sources_1/ip/vio_0/synth/vio_0.v", "vio_0"),
            ("r/MNIST_FPGA.srcs/sources_1/imports/synth/b1_blk_rom.vhd", "b1_blk_rom"),
            ("r/MNIST_FPGA.gen/sources_1/ip/b1_blk_rom/misc/blk_mem_gen_v8_4.vhd", "b1_blk_rom"),
            ("r/src/OUTPUT_SRAM_MIX_226_64/misc/blk_mem_gen_v8_4.vhd", "output_sram_mix_226_64"),
        ] {
            assert!(generated_for(path, m), "{path}");
        }
        assert!(!generated_for("r/CRC16.srcs/sources_1/new/CRC_TOP.v", "vio_0"));
        assert!(!generated_for("r/ip/blk_mem_gen_10/x.v", "blk_mem_gen_1"));
    }

    /// Writes Helion's module for each `.xci` in `HELION_IP_DUMP` (comma
    /// separated) into the directory `HELION_IP_OUT`, as `<module>.sv`: the
    /// co-simulation against Vivado's own generated IP reads them
    /// (`cosim.sbatch` beside the cluster jobs).
    #[test]
    #[ignore]
    fn dump_modules_for_cosim() {
        let (Ok(list), Ok(out)) = (std::env::var("HELION_IP_DUMP"), std::env::var("HELION_IP_OUT")) else { return };
        for x in list.split(',').filter(|x| !x.is_empty()) {
            match from_xci(&std::fs::read_to_string(x).unwrap(), x) {
                Ok(ip) => std::fs::write(std::path::Path::new(&out).join(format!("{}.sv", ip.module)), &ip.sv).unwrap(),
                Err(e) => eprintln!("dump: {e}"),
            }
        }
    }

    fn sim_for_ip(ip: &Ip) -> helion_sim::Sim {
        let _g = HARD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        helion_sv::v2::set_hard(false);
        let mut d = helion_sv::synth_sv_v2(&ip.sv, "ip_sim.sv", Some(&ip.module))
            .unwrap_or_else(|e| panic!("{e}\n{}", ip.sv))
            .design;
        let out_iobs: Vec<(String, String, helion_ir::Spur)> = d
            .cells
            .iter()
            .filter(|c| matches!(c.kind, helion_ir::CellKind::IobOut))
            .filter_map(|c| {
                Some((
                    c.attrs.get("PORT")?.to_string(),
                    c.attrs.get("BIT")?.to_string(),
                    c.name,
                ))
            })
            .collect();
        let mut out_bits: HashMap<String, Vec<(String, helion_ir::Spur)>> = HashMap::new();
        for (p, b, cname) in out_iobs {
            out_bits.entry(p).or_default().push((b, cname));
        }
        let nets: std::collections::HashSet<String> = d.nets.iter().map(|n| helion_ir::resolve(n.name).to_string()).collect();
        let mut ports = Vec::new();
        let orig_ports = std::mem::take(&mut d.ports);
        for p in orig_ports {
            let nm = helion_ir::resolve(p.name).to_string();
            if p.dir == helion_ir::PortDir::Out {
                if let Some(obs) = out_bits.get(&nm).filter(|v| v.len() > 1) {
                    let pad_pin = helion_ir::intern("PAD");
                    for (b, cname) in obs {
                        for n in &mut d.nets {
                            n.endpoints.retain(|e| !(e.cell == *cname && e.pin == pad_pin));
                        }
                        let bnm = format!("{nm}_{b}");
                        d.connect(&bnm, helion_ir::resolve(*cname), "PAD");
                        ports.push(helion_ir::Port { name: helion_ir::intern(&bnm), dir: p.dir, attrs: p.attrs.clone() });
                    }
                } else {
                    ports.push(p);
                }
            } else {
                let bits: Vec<String> = (0..128).map(|i| format!("{nm}_{i}")).filter(|b| nets.contains(b)).collect();
                if bits.is_empty() {
                    ports.push(p);
                } else {
                    for b in bits {
                        ports.push(helion_ir::Port { name: helion_ir::intern(&b), dir: p.dir, attrs: p.attrs.clone() });
                    }
                }
            }
        }
        d.ports = ports;
        helion_sim::Sim::new(&d)
    }

    #[test]
    fn ip_cores_behavioral_simulation_and_fft_bram() {
        let drive = |sim: &mut helion_sim::Sim, n: &str, w: u32, v: u64| {
            if w == 1 {
                let _ = sim.drive_input(n, (v & 1) == 1);
            } else {
                for i in 0..w {
                    let _ = sim.drive_input(&format!("{n}_{i}"), ((v >> i) & 1) == 1);
                }
            }
        };
        let get = |sim: &helion_sim::Sim, n: &str, w: u32| -> u64 {
            if w == 1 {
                sim.sample(n).unwrap_or(0) & 1
            } else {
                (0..w).fold(0u64, |a, i| a | ((sim.sample(&format!("{n}_{i}")).unwrap_or(0) & 1) << i))
            }
        };
        let tick = |sim: &mut helion_sim::Sim, _clk: &str| {
            sim.step_posedge(10);
        };

        // 1. xfft: N=8 impulse response ([1,0..0] -> [1,1..1]) + N=1024 uses BRAMs (not >50k FFs).
        let fft8 = from_xci(&json_xci("xfft", "fft8", &[("C_NFFT_MAX", "3"), ("C_INPUT_WIDTH", "16"), ("C_OUTPUT_WIDTH", "16"), ("C_TWIDDLE_WIDTH", "16"), ("C_HAS_NATURAL_OUTPUT", "1")], &[]), "f8.xci").unwrap();
        let mut s = sim_for_ip(&fft8);
        drive(&mut s, "m_axis_data_tready", 1, 1);
        drive(&mut s, "s_axis_config_tvalid", 1, 1);
        drive(&mut s, "s_axis_config_tdata", 16, 1);
        for k in 0..8 {
            drive(&mut s, "s_axis_data_tvalid", 1, 1);
            drive(&mut s, "s_axis_data_tlast", 1, u64::from(k == 7));
            drive(&mut s, "s_axis_data_tdata", 32, if k == 0 { 100 } else { 0 });
            tick(&mut s, "aclk");
        }
        drive(&mut s, "s_axis_data_tvalid", 1, 0);
        let mut bins = Vec::new();
        for _ in 0..256 {
            tick(&mut s, "aclk");
            if get(&mut s, "m_axis_data_tvalid", 1) == 1 {
                bins.push((get(&mut s, "m_axis_data_tdata", 32) & 0xFFFF) as i16);
                if get(&mut s, "m_axis_data_tlast", 1) == 1 { break; }
            }
        }
        assert_eq!(bins, vec![100; 8], "N=8 FFT impulse: {bins:?}");

        let fft1k = from_xci(&json_xci("xfft", "fft1k", &[("C_NFFT_MAX", "10"), ("C_INPUT_WIDTH", "16"), ("C_OUTPUT_WIDTH", "16"), ("C_TWIDDLE_WIDTH", "16")], &[]), "f1k.xci").unwrap();
        {
            let _g = HARD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            helion_sv::v2::set_hard(true);
            helion_sv::v2::dag::set_carry_arith(true);
            let res = helion_sv::synth_sv_v2(&fft1k.sv, "fft1k.sv", Some("fft1k")).unwrap();
            assert!(res.ffs < 2000, "N=1024 FFT leaked to {} FFs", res.ffs);
        }
        assert!(hard_cells(&fft1k).iter().any(|c| c.starts_with("RAMB")), "{}", fft1k.sv);

        // 2. cordic: Rotate with negative phase & C_SCALE_COMP=1 preserves sign-extension and unit gain.
        let cord = from_xci(&json_xci("cordic", "c_rot", &[("C_CORDIC_FUNCTION", "2"), ("C_INPUT_WIDTH", "16"), ("C_OUTPUT_WIDTH", "16"), ("C_ITERATIONS", "12"), ("C_SCALE_COMP", "1"), ("C_THROTTLE_SCHEME", "3")], &[]), "c.xci").unwrap();
        let mut s = sim_for_ip(&cord);
        let neg_pi_4 = ((-(std::f64::consts::PI / 4.0) * ((1u64 << 14) as f64)).round() as i16) as u16 as u64;
        drive(&mut s, "s_axis_phase_tvalid", 1, 1);
        drive(&mut s, "s_axis_phase_tdata", 16, neg_pi_4);
        for _ in 0..16 { tick(&mut s, "aclk"); }
        assert_eq!(get(&mut s, "m_axis_dout_tvalid", 1), 1);
        let out = get(&mut s, "m_axis_dout_tdata", 32);
        let cos_v = (out & 0xFFFF) as i16;
        let sin_v = ((out >> 16) & 0xFFFF) as i16;
        assert!((cos_v - 11585).abs() < 40 && (sin_v + 11585).abs() < 40, "cos={cos_v} sin={sin_v}");

        // 3. floating_point: Div back-to-back blocking tready + FltToFix +2^31 overflow saturation.
        let fdiv = from_xci(&json_xci("floating_point", "fdiv", &[("C_HAS_DIVIDE", "1"), ("C_A_WIDTH", "32"), ("C_A_FRACTION_WIDTH", "24"), ("C_B_WIDTH", "32"), ("C_B_FRACTION_WIDTH", "24"), ("C_RESULT_WIDTH", "32"), ("C_RESULT_FRACTION_WIDTH", "24"), ("C_LATENCY", "4"), ("C_THROTTLE_SCHEME", "1"), ("C_HAS_ACLKEN", "0"), ("C_HAS_ARESETN", "0")], &[]), "d.xci").unwrap();
        let mut s = sim_for_ip(&fdiv);
        drive(&mut s, "m_axis_result_tready", 1, 1);
        drive(&mut s, "s_axis_a_tvalid", 1, 1);
        drive(&mut s, "s_axis_b_tvalid", 1, 1);
        drive(&mut s, "s_axis_a_tdata", 32, 0x40C0_0000); // 6.0
        drive(&mut s, "s_axis_b_tdata", 32, 0x4000_0000); // 2.0
        tick(&mut s, "aclk");
        drive(&mut s, "s_axis_a_tdata", 32, 0x4120_0000); // 10.0 held during completion!
        drive(&mut s, "s_axis_b_tdata", 32, 0x4000_0000); // 2.0
        for _ in 0..35 {
            if get(&mut s, "m_axis_result_tvalid", 1) == 1 { break; }
            tick(&mut s, "aclk");
        }
        assert_eq!(get(&mut s, "m_axis_result_tdata", 32), 0x4040_0000); // 3.0
        tick(&mut s, "aclk");
        drive(&mut s, "s_axis_a_tvalid", 1, 0);
        drive(&mut s, "s_axis_b_tvalid", 1, 0);
        let mut op2 = None;
        for _ in 0..40 {
            if get(&mut s, "m_axis_result_tvalid", 1) == 1 {
                op2 = Some(get(&mut s, "m_axis_result_tdata", 32));
                break;
            }
            tick(&mut s, "aclk");
        }
        assert_eq!(op2, Some(0x40A0_0000), "back-to-back Op 2 (10/2=5.0) dropped!");

        let f2i = from_xci(&json_xci("floating_point", "f2i", &[("C_HAS_FLT_TO_FIX", "1"), ("C_A_WIDTH", "32"), ("C_A_FRACTION_WIDTH", "24"), ("C_RESULT_WIDTH", "32"), ("C_RESULT_FRACTION_WIDTH", "0"), ("C_RESULT_SIGNED", "1"), ("C_LATENCY", "1"), ("C_THROTTLE_SCHEME", "3"), ("C_HAS_ACLKEN", "0"), ("C_HAS_ARESETN", "0")], &[]), "f2i.xci").unwrap();
        let mut s = sim_for_ip(&f2i);
        drive(&mut s, "s_axis_a_tvalid", 1, 1);
        drive(&mut s, "s_axis_a_tdata", 32, 0x4F00_0000); // +2^31
        tick(&mut s, "aclk");
        assert_eq!(get(&mut s, "m_axis_result_tdata", 32), 0x7FFF_FFFF);

        // 4. dds_compiler: negative 12-bit sine sign-extends into 16-bit half-word (`0xF...`).
        let dds = from_xci(&json_xci("dds_compiler", "dds", &[("C_ACCUMULATOR_WIDTH", "8"), ("C_PHASE_ANGLE_WIDTH", "6"), ("C_OUTPUT_WIDTH", "12"), ("C_M_DATA_TDATA_WIDTH", "32"), ("C_PHASE_INCREMENT_VALUE", "11000000"), ("C_LATENCY", "1")], &[]), "dds.xci").unwrap();
        let mut s = sim_for_ip(&dds);
        tick(&mut s, "aclk");
        tick(&mut s, "aclk");
        let dout = get(&mut s, "m_axis_data_tdata", 32);
        let sin_hi = (dout >> 16) as u16;
        assert_eq!(sin_hi >> 12, 0xF, "expected negative sign extension: {sin_hi:#06x}");

        // 5. fir_compiler: C_INTERP_RATE=2 + MSB scaling (`C_OUTPUT_WIDTH=16`).
        let fir = from_xci(&json_xci("fir_compiler", "fir", &[("C_DATA_WIDTH", "16"), ("C_COEF_WIDTH", "16"), ("C_OUTPUT_WIDTH", "16"), ("C_NUM_TAPS", "4"), ("C_INTERP_RATE", "2"), ("C_FILTER_TYPE", "1"), ("C_COEF_VECTOR", "16384, 16384, 0, 0"), ("C_M_DATA_HAS_TREADY", "1")], &[]), "fir.xci").unwrap();
        let mut s = sim_for_ip(&fir);
        drive(&mut s, "m_axis_data_tready", 1, 1);
        drive(&mut s, "s_axis_data_tvalid", 1, 1);
        drive(&mut s, "s_axis_data_tdata", 16, 1024);
        tick(&mut s, "aclk");
        let y0 = get(&mut s, "m_axis_data_tdata", 16) as i16;
        tick(&mut s, "aclk");
        let y1 = get(&mut s, "m_axis_data_tdata", 16) as i16;
        assert!(y0 > 200 && y1 > 200, "FIR interp=2 scaled outputs: y0={y0}, y1={y1}");
    }
}
