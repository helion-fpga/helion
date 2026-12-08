//! Vivado IP instances (`.xci`) that Helion builds itself (HELION_GAPS G188).
//!
//! An `.xci` holds the IP's name and its solved model parameters (JSON since
//! Vivado 2019, IP-XACT XML before). Helion reads those and writes the module
//! Vivado would have generated. Only the clocking wizard so far.

use std::collections::HashMap;

/// A generated IP module.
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
        let decl = |dir: &str, v: &[String]| v.iter().map(|p| format!("{dir} {}", p.to_ascii_uppercase())).collect::<Vec<_>>();
        let conns: Vec<String> = self.inputs.iter().chain(&self.outputs).map(|p| format!(".{p}({})", p.to_ascii_uppercase())).collect();
        format!("module {up} ({});\n  {} u ({});\nendmodule\n", [decl("input", &self.inputs), decl("output", &self.outputs)].concat().join(", "), self.module, conns.join(", "))
    }
}

/// (IP kind such as `clk_wiz`, instance name, model parameters).
fn read(text: &str) -> Result<(String, String, HashMap<String, String>), String> {
    let mut p = HashMap::new();
    if text.trim_start().starts_with('{') {
        let j: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
        let ip = &j["ip_inst"];
        let kind = ip["component_reference"].as_str().unwrap_or("").split(':').nth(2).unwrap_or("").to_string();
        if let Some(m) = ip["parameters"]["model_parameters"].as_object() {
            for (k, v) in m {
                p.insert(k.clone(), v[0]["value"].as_str().unwrap_or("").to_string());
            }
        }
        return Ok((kind, ip["xci_name"].as_str().unwrap_or("").to_string(), p));
    }
    let after = |tag: &str, end: char| text.split_once(tag).map(|(_, r)| r.split(end).next().unwrap_or("").to_string());
    let kind = text.split_once("<spirit:componentRef").and_then(|(_, r)| r.split_once("spirit:name=\"")).map(|(_, r)| r.split('"').next().unwrap_or("").to_string());
    for part in text.split("MODELPARAM_VALUE.").skip(1) {
        if let (Some(k), Some((_, v))) = (part.split('"').next(), part.split_once('>')) {
            p.insert(k.to_string(), v.split('<').next().unwrap_or("").to_string());
        }
    }
    Ok((kind.unwrap_or_default(), after("<spirit:instanceName>", '<').unwrap_or_default(), p))
}

/// The module for one `.xci`, or why Helion cannot build it.
pub fn from_xci(text: &str, file: &str) -> Result<Ip, String> {
    let (kind, name, p) = read(text).map_err(|e| format!("{file}: {e}"))?;
    match kind.as_str() {
        "clk_wiz" => clk_wiz(&name, &p).map_err(|e| format!("{file}: clocking wizard '{name}': {e}")),
        "ila" => ila(&name, &p).map_err(|e| format!("{file}: logic analyser '{name}': {e}")),
        _ => Err(format!("{file}: IP '{kind}' ('{name}') is not built by Helion yet (HELION_GAPS G188)")),
    }
}

/// Integer multiplier, input divider and output divides giving exactly the
/// output frequencies of `m8 / 8`, `d` and `o8[i] / 8`, with the VCO in the
/// part's range: Helion's MMCM takes no fractional divider (G14), and the
/// wizard's contract is the frequencies, not the dividers.
fn integer_dividers(m8: u64, d: u64, o8: &[u64], fin_mhz: f64, vco: (f64, f64)) -> Option<(u64, u64, Vec<u64>)> {
    let mut best: Option<(f64, u64, u64, Vec<u64>)> = None;
    for dn in 1..=106u64 {
        // UG472: the phase detector needs at least 10 MHz.
        if (fin_mhz / dn as f64) < 10.0 {
            break;
        }
        for mn in 2..=64u64 {
            let f = fin_mhz * mn as f64 / dn as f64;
            if f < vco.0 || f > vco.1 {
                continue;
            }
            // mn / (dn * on) == m8 / (d * o8)
            let outs: Option<Vec<u64>> = o8.iter().map(|&o| ((mn * d * o) % (m8 * dn) == 0).then(|| mn * d * o / (m8 * dn)).filter(|on| (1..=128).contains(on))).collect();
            if let Some(outs) = outs {
                if best.as_ref().is_none_or(|b| f > b.0) {
                    best = Some((f, mn, dn, outs));
                }
            }
        }
    }
    best.map(|(_, m, d, o)| (m, d, o))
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
        let w: u32 = p.get(&format!("C_PROBE{i}_WIDTH")).and_then(|v| v.parse().ok()).ok_or(format!("the .xci has no C_PROBE{i}_WIDTH"))?;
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

fn clk_wiz(name: &str, p: &HashMap<String, String>) -> Result<Ip, String> {
    let get = |k: &str| p.get(k).map(String::as_str).ok_or_else(|| format!("the .xci has no {k}"));
    let num = |k: &str| get(k)?.trim().parse::<f64>().map_err(|_| format!("{k} is not a number"));
    let on = |k: &str| p.get(k).is_some_and(|v| v == "1");
    for k in [
        "C_USE_DYN_RECONFIG", "C_USE_DYN_PHASE_SHIFT", "C_USE_INCLK_SWITCHOVER", "C_USE_SPREAD_SPECTRUM", "C_USE_SAFE_CLOCK_STARTUP", "C_USE_POWER_DOWN",
        "C_USE_CLK_VALID", "C_USE_STATUS", "C_USE_FREEZE", "C_USE_CLKFB_STOPPED", "C_USE_INCLK_STOPPED", "C_USE_CLOCK_SEQUENCING", "C_USE_CLKOUT1_BAR",
        "C_USE_CLKOUT2_BAR", "C_USE_CLKOUT3_BAR", "C_USE_CLKOUT4_BAR",
    ] {
        if on(k) {
            return Err(format!("option {k} is not supported yet (HELION_GAPS G188)"));
        }
    }
    if get("C_PRIM_SOURCE")?.starts_with("Differential") {
        return Err("a differential input clock is not supported yet (HELION_GAPS G188)".into());
    }
    let pll = get("C_PRIMITIVE")? == "PLL";
    let n = num("C_NUM_OUT_CLKS")? as usize;
    let period = num("C_MMCM_CLKIN1_PERIOD")?;
    let (mut m, mut d) = (num("C_MMCM_CLKFBOUT_MULT_F")?, num("C_MMCM_DIVCLK_DIVIDE")? as u64);
    let mut o: Vec<f64> = (0..n).map(|i| num(&if i == 0 { "C_MMCM_CLKOUT0_DIVIDE_F".to_string() } else { format!("C_MMCM_CLKOUT{i}_DIVIDE") })).collect::<Result<_, _>>()?;
    if m.fract() != 0.0 || o[0].fract() != 0.0 {
        let o8: Vec<u64> = o.iter().map(|x| (x * 8.0).round() as u64).collect();
        // xc7z020 speed grade -1 (DS187): MMCM 600-1200 MHz, PLL 800-1600 MHz.
        let vco = if pll { (800.0, 1600.0) } else { (600.0, 1200.0) };
        let Some((mi, di, oi)) = integer_dividers((m * 8.0).round() as u64, d, &o8, 1000.0 / period, vco) else {
            return Err(format!("multiplier {m} and output divide {} need a fractional divider, which Helion does not build yet (HELION_GAPS G14)", o[0]));
        };
        (m, d, o) = (mi as f64, di, oi.into_iter().map(|x| x as f64).collect());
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
    // shortcut: the feedback is wired straight back (no BUFG in the loop), so
    // the outputs are not phase-aligned to the input pin as the wizard's
    // default is. Upgrade when a design depends on that alignment.
    let sv = format!(
        "module {name} ({});\n  wire fb;\n  wire [{}:0] o;\n  {} #({attrs}) cmt (.CLKIN1({clk_in}), .CLKFBIN(fb), .CLKFBOUT(fb), .PWRDWN(1'b0), .RST({rst}){pins}{locked});\n{bufs}endmodule\n",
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

    /// Vivado's 9.125 / 36.5 (100 MHz to 25 MHz) becomes integer dividers
    /// with the same output frequencies; a ratio no integers reach is
    /// refused, never rounded.
    #[test]
    fn fractional_dividers_become_integers_of_the_same_frequency() {
        // Output 1 divides by 73: 100 * 9.125 / 73 = 12.5 MHz.
        let ip = from_xci(&xci(true, "9.125", "36.500"), "a.xci").unwrap();
        let grab = |k: &str| ip.sv.split_once(k).unwrap().1.split(')').next().unwrap().parse::<f64>().unwrap();
        let (m, d, o0, o1) = (grab(".CLKFBOUT_MULT_F("), grab(".DIVCLK_DIVIDE("), grab(".CLKOUT0_DIVIDE_F("), grab(".CLKOUT1_DIVIDE("));
        assert!([m, d, o0, o1].iter().all(|x| x.fract() == 0.0), "{}", ip.sv);
        assert_eq!(100.0 * m / d / o0, 25.0);
        assert_eq!(100.0 * m / d / o1, 12.5);
        assert!((600.0..=1200.0).contains(&(100.0 * m / d)), "VCO out of range: {}", ip.sv);
        // 100 * 9.125 / 1.125 = 811.1 MHz: no integer divide of an in-range VCO.
        let e = from_xci(&xci(true, "9.125", "1.125"), "a.xci").err().unwrap();
        assert!(e.contains("fractional"), "{e}");
        let e = from_xci(&xci(true, "10.000", "40.000").replace("clk_wiz:6.0", "vio:3.0"), "v.xci").err().unwrap();
        assert!(e.contains("'vio'") && e.contains("G188"), "{e}");
        // A logic analyser is an empty module with its ports, and says so.
        let ila = from_xci("{ \"ip_inst\": { \"xci_name\": \"ila_0\", \"component_reference\": \"xilinx.com:ip:ila:6.2\", \"parameters\": { \"model_parameters\": { \"C_NUM_OF_PROBES\": [ { \"value\": \"2\" } ], \"C_PROBE0_WIDTH\": [ { \"value\": \"1\" } ], \"C_PROBE1_WIDTH\": [ { \"value\": \"11\" } ] } } } }", "i.xci").unwrap();
        assert_eq!(ila.sv, "module ila_0 (input clk, input [0:0] probe0, input [10:0] probe1);\nendmodule\n");
        assert!(ila.note.contains("left out"), "{}", ila.note);
    }
}
