//! FIR Compiler (`fir_compiler` 7.2, PG149) from its `.xci`:
//! Direct-form / transposed polyphase FIR filter with AXI4-Stream data
//! (`s_axis_data_*`, `m_axis_data_*`) and optional `s_axis_reload_*`,
//! `s_axis_config_*`, `aclken`, `aresetn`, `tready` backpressure, and `tlast`.
//! Coefficients come from `C_COEF_FILE` (`.coe`/`.mif`) next to the `.xci`,
//! `C_COEF_VECTOR`, or a symmetric low-pass Hamming window fallback.

use super::Ip;
use std::collections::HashMap;
use std::f64::consts::PI;
use std::fmt::Write;
use std::path::Path;

fn design_hamming_taps(n: usize, scale: i64) -> Vec<i64> {
    let n = n.max(1);
    let fc = 0.25 * 0.5;
    let center = ((n - 1) as f64) * 0.5;
    let mut raw = Vec::with_capacity(n);
    let mut sum = 0.0;
    for i in 0..n {
        let m = (i as f64) - center;
        let sinc = if m.abs() < 1e-12 { 2.0 * fc } else { (2.0 * PI * fc * m).sin() / (PI * m) };
        let win = if n == 1 { 1.0 } else { 0.54 - 0.46 * (2.0 * PI * (i as f64) / ((n - 1) as f64)).cos() };
        let h = sinc * win;
        raw.push(h);
        sum += h;
    }
    let norm = if sum.abs() > 1e-12 { (scale as f64) / sum } else { scale as f64 };
    raw.into_iter().map(|h| (h * norm).round() as i64).collect()
}

fn load_coeffs(p: &HashMap<String, String>, c: &HashMap<String, String>, xci_file: &str, n_taps: usize, cw: u64) -> Vec<i64> {
    if let Some(vec_str) = c.get("CoefficientVector").or_else(|| p.get("C_COEF_VECTOR")) {
        let vals: Vec<i64> = vec_str
            .split([',', ' ', '\n', '\r'])
            .filter(|s| !s.trim().is_empty())
            .filter_map(|s| s.trim().parse::<f64>().ok().map(|v| v.round() as i64))
            .collect();
        if !vals.is_empty() {
            return vals;
        }
    }
    if let Some(cf) = c.get("Coefficient_File").or_else(|| p.get("C_COEF_FILE")) {
        let cf = cf.trim().trim_matches('"');
        if !cf.is_empty() && cf != "no_coe_file_loaded" {
            if let Some(dir) = Path::new(xci_file).parent() {
                let path = dir.join(cf);
                if let Ok(text) = std::fs::read_to_string(&path) {
                    if cf.ends_with(".coe") {
                        let mut radix = 10u32;
                        let mut vals = Vec::new();
                        let mut in_vec = false;
                        for line in text.lines() {
                            let l = line.split(';').next().unwrap_or("").trim();
                            if l.is_empty() {
                                continue;
                            }
                            if let Some((_, r)) = l.split_once("memory_initialization_radix") {
                                radix = r.trim_start_matches(['=', ' ']).trim_end_matches(';').parse().unwrap_or(10);
                            } else if let Some((_, v)) = l.split_once("memory_initialization_vector") {
                                in_vec = true;
                                for tok in v.trim_start_matches(['=', ' ']).split([',', ' ', ';']).filter(|s| !s.is_empty()) {
                                    if let Ok(x) = i64::from_str_radix(tok, radix) {
                                        vals.push(x);
                                    }
                                }
                            } else if in_vec {
                                for tok in l.split([',', ' ', ';']).filter(|s| !s.is_empty()) {
                                    if let Ok(x) = i64::from_str_radix(tok, radix) {
                                        vals.push(x);
                                    }
                                }
                            }
                        }
                        if !vals.is_empty() {
                            return vals;
                        }
                    } else {
                        // .mif binary words
                        let mut vals = Vec::new();
                        for line in text.lines() {
                            let t = line.trim();
                            if !t.is_empty() && t.chars().all(|ch| ch == '0' || ch == '1') {
                                if let Ok(u) = u64::from_str_radix(t, 2) {
                                    let sign_bit = 1u64 << (t.len().saturating_sub(1).min(63));
                                    let signed = if u & sign_bit != 0 && t.len() < 64 {
                                        (u as i64) - ((1i64) << t.len())
                                    } else {
                                        u as i64
                                    };
                                    vals.push(signed);
                                }
                            }
                        }
                        if !vals.is_empty() {
                            return vals;
                        }
                    }
                }
            }
        }
    }
    let scale = (1i64 << (cw.saturating_sub(2).min(15))).max(1);
    design_hamming_taps(n_taps, scale)
}

pub fn fir_compiler(name: &str, p: &HashMap<String, String>, c: &HashMap<String, String>, file: &str) -> Result<Ip, String> {
    let opt_int = |k: &str, d: u64| p.get(k).and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(d);
    let on = |k: &str| p.get(k).is_some_and(|v| v.trim() == "1");

    let n_ch = opt_int("C_NUM_CHANNELS", 1);
    if n_ch != 1 {
        return Err(format!("multi-channel FIR (C_NUM_CHANNELS={n_ch}) is not supported yet (HELION_GAPS G188)"));
    }

    let dw = opt_int("C_DATA_WIDTH", 16).clamp(2, 32);
    let cw = opt_int("C_COEF_WIDTH", 16).clamp(2, 32);
    let ow = opt_int("C_OUTPUT_WIDTH", dw + cw + 4).clamp(2, 64);
    let s_tdata_w = opt_int("C_S_DATA_TDATA_WIDTH", ((dw + 7) / 8) * 8).max(dw);
    let m_tdata_w = opt_int("C_M_DATA_TDATA_WIDTH", ((ow + 7) / 8) * 8).max(ow);
    let n_taps = opt_int("C_NUM_TAPS", 15).clamp(1, 256) as usize;
    let interp = opt_int("C_INTERP_RATE", 1).max(1);
    let decim = opt_int("C_DECIM_RATE", 1).max(1);
    let filter_type = opt_int("C_FILTER_TYPE", 0); // 0=single, 1=interp, 2=decim, 3=hilbert, 4=interpolated, 5=halfband
    if interp > 1 && decim > 1 {
        return Err(format!("fractional-rate FIR (C_INTERP_RATE={interp}, C_DECIM_RATE={decim}) is not supported yet (HELION_GAPS G188)"));
    }
    if interp > 16 {
        return Err(format!("FIR interpolation rate C_INTERP_RATE={interp} > 16 is not supported yet (HELION_GAPS G188)"));
    }
    let reload = on("C_COEF_RELOAD");
    let reload_w = opt_int("C_RELOAD_TDATA_WIDTH", ((cw + 7) / 8) * 8).max(cw);
    let has_cfg = on("C_HAS_CONFIG_CHANNEL");
    let cfg_w = opt_int("C_CONFIG_TDATA_WIDTH", 8).max(1);
    let has_aclken = on("C_HAS_ACLKEN");
    let has_aresetn = on("C_HAS_ARESETn") || on("C_HAS_ARESETN");
    let data_tlast = opt_int("C_DATA_HAS_TLAST", 0);
    let has_s_tlast = data_tlast != 0;
    let has_m_tlast = data_tlast != 0;
    let has_m_tready = on("C_M_DATA_HAS_TREADY");
    let signed_data = opt_int("C_DATA_PATH_SIGN", 0) == 0;
    let signed_coef = opt_int("C_COEF_PATH_SIGN", 0) == 0;

    let mut coeffs = load_coeffs(p, c, file, n_taps, cw);
    coeffs.resize(n_taps, 0);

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
    if has_aclken {
        add_in("input aclken".into(), "aclken");
    }
    if has_aresetn {
        add_in("input aresetn".into(), "aresetn");
    }
    add_in("input s_axis_data_tvalid".into(), "s_axis_data_tvalid");
    add_out("output s_axis_data_tready".into(), "s_axis_data_tready");
    add_in(format!("input [{}:0] s_axis_data_tdata", s_tdata_w - 1), "s_axis_data_tdata");
    if has_s_tlast {
        add_in("input s_axis_data_tlast".into(), "s_axis_data_tlast");
    }
    if has_cfg {
        add_in("input s_axis_config_tvalid".into(), "s_axis_config_tvalid");
        add_out("output s_axis_config_tready".into(), "s_axis_config_tready");
        add_in(format!("input [{}:0] s_axis_config_tdata", cfg_w - 1), "s_axis_config_tdata");
    }
    if reload {
        add_in("input s_axis_reload_tvalid".into(), "s_axis_reload_tvalid");
        add_out("output s_axis_reload_tready".into(), "s_axis_reload_tready");
        add_in(format!("input [{}:0] s_axis_reload_tdata", reload_w - 1), "s_axis_reload_tdata");
        add_in("input s_axis_reload_tlast".into(), "s_axis_reload_tlast");
    }
    add_out("output m_axis_data_tvalid".into(), "m_axis_data_tvalid");
    if has_m_tready {
        add_in("input m_axis_data_tready".into(), "m_axis_data_tready");
    }
    add_out(format!("output [{}:0] m_axis_data_tdata", m_tdata_w - 1), "m_axis_data_tdata");
    if has_m_tlast {
        add_out("output m_axis_data_tlast".into(), "m_axis_data_tlast");
    }

    let mut body = String::new();
    let csig = if signed_coef { "signed " } else { "" };
    let dsig = if signed_data { "signed " } else { "" };
    let mask_cw = if cw >= 64 { u64::MAX } else { (1u64 << cw) - 1 };
    let coef_lit = |val: i64| -> String {
        if signed_coef {
            format!("$signed({cw}'h{:x})", (val as u64) & mask_cw)
        } else {
            format!("{cw}'h{:x}", (val as u64) & mask_cw)
        }
    };
    if reload {
        let _ = writeln!(body, "  reg {csig}[{}:0] coeffs [0:{}];", cw - 1, n_taps - 1);
        let _ = writeln!(body, "  initial begin");
        for (i, &val) in coeffs.iter().enumerate() {
            let _ = writeln!(body, "    coeffs[{i}] = {cw}'h{:x};", (val as u64) & mask_cw);
        }
        let _ = writeln!(body, "  end");
    }

    let prod_w = dw + cw;
    let sum_abs: u64 = if reload {
        (n_taps as u64) * (1u64 << cw.saturating_sub(1).min(30))
    } else if interp > 1 {
        (0..interp as usize)
            .map(|ph| (ph..n_taps).step_by(interp as usize).map(|i| coeffs[i].unsigned_abs()).sum::<u64>())
            .max()
            .unwrap_or(1)
            .max(1)
    } else {
        coeffs.iter().map(|&v| v.unsigned_abs()).sum::<u64>().max(1)
    };
    let coef_bits = (64 - sum_abs.leading_zeros() as u64 + u64::from(signed_coef)).max(1).min(cw + 8);
    let eff_full_w = dw + coef_bits;
    let acc_w = ow.max(prod_w + 8).max(eff_full_w);
    let out_shift = eff_full_w.saturating_sub(ow);
    let rmode = opt_int("C_OUTPUT_ROUNDING_MODE", 1); // 0=full, 1=truncate, >=2=round
    let round_bias = if out_shift > 0 && rmode >= 2 {
        format!(" + ({acc_w}'d1 << {})", out_shift - 1)
    } else {
        String::new()
    };
    let acc_scaled = if out_shift > 0 {
        format!("((acc{round_bias}) >>> {out_shift})[{}:0]", ow - 1)
    } else {
        format!("acc[{}:0]", ow - 1)
    };

    let n_phases = if interp > 1 { (n_taps + interp as usize - 1) / (interp as usize) } else { n_taps };
    let _ = writeln!(body, "  reg {dsig}[{}:0] delay_line [0:{}];", dw - 1, n_phases - 1);
    let _ = writeln!(body, "  integer k;");
    let _ = writeln!(body, "  initial begin");
    let _ = writeln!(body, "    for (k = 0; k < {n_phases}; k = k + 1) delay_line[k] = 0;");
    let _ = writeln!(body, "  end");
    let aw_taps = (n_taps + 1).next_power_of_two().trailing_zeros().max(1);
    let _ = writeln!(body, "  reg [{}:0] reload_idx = 0;", aw_taps - 1);
    let en = if has_aclken { "aclken" } else { "1'b1" };
    let out_rdy = if has_m_tready { "m_axis_data_tready" } else { "1'b1" };
    let _ = writeln!(body, "  reg m_v = 1'b0, m_l = 1'b0;");
    let _ = writeln!(body, "  reg {dsig}[{}:0] m_d = 0;", ow - 1);
    if interp > 1 {
        let _ = writeln!(body, "  reg [3:0] interp_ph = 0; reg {dsig}[{}:0] hold_din = 0; reg hold_last = 1'b0;", dw - 1);
        let _ = writeln!(body, "  wire pipe_en = {en} & (~m_v | {out_rdy});");
        let _ = writeln!(body, "  assign s_axis_data_tready = pipe_en & (interp_ph == 0);");
    } else {
        let _ = writeln!(body, "  wire pipe_en = {en} & (~m_v | {out_rdy});");
        let _ = writeln!(body, "  assign s_axis_data_tready = pipe_en;");
    }
    if has_cfg {
        let _ = writeln!(body, "  assign s_axis_config_tready = 1'b1;");
    }
    if reload {
        let _ = writeln!(body, "  assign s_axis_reload_tready = 1'b1;");
    }

    let _ = writeln!(body, "  reg {dsig}[{}:0] acc;", acc_w - 1);
    let _ = writeln!(body, "  wire {dsig}[{}:0] din_s = s_axis_data_tdata[{}:0];", dw - 1, dw - 1);
    if !reload {
        let _ = writeln!(body, "  always @* begin");
        if interp > 1 {
            let _ = writeln!(body, "    acc = 0;");
            let _ = writeln!(body, "    case (interp_ph)");
            for ph in 0..interp as usize {
                let mut terms = Vec::new();
                for k in 0..n_phases {
                    let ti = k * (interp as usize) + ph;
                    if ti < n_taps && coeffs[ti] != 0 {
                        let data = if k == 0 { "(interp_ph == 0 ? din_s : hold_din)".to_string() } else { format!("delay_line[{}]", k - 1) };
                        terms.push(format!("({data} * {})", coef_lit(coeffs[ti])));
                    }
                }
                let expr = if terms.is_empty() { format!("{acc_w}'d0") } else { terms.join(" + ") };
                let _ = writeln!(body, "      4'd{ph}: acc = {expr};");
            }
            let _ = writeln!(body, "      default: acc = 0;");
            let _ = writeln!(body, "    endcase");
        } else {
            let mut terms = Vec::new();
            for k in 0..n_taps {
                if coeffs[k] != 0 {
                    let data = if k == 0 { "din_s".to_string() } else { format!("delay_line[{}]", k - 1) };
                    terms.push(format!("({data} * {})", coef_lit(coeffs[k])));
                }
            }
            let expr = if terms.is_empty() { format!("{acc_w}'d0") } else { terms.join(" + ") };
            let _ = writeln!(body, "    acc = {expr};");
        }
        let _ = writeln!(body, "  end");
    } else if interp > 1 {
        let _ = writeln!(body, "  always @* begin");
        let _ = writeln!(body, "    acc = (interp_ph == 0 ? din_s : hold_din) * coeffs[interp_ph];");
        let _ = writeln!(
            body,
            "    for (k = 1; k < {n_phases}; k = k + 1) if (k * {interp} + interp_ph < {n_taps}) acc = acc + delay_line[k - 1] * coeffs[k * {interp} + interp_ph];"
        );
        let _ = writeln!(body, "  end");
    } else {
        let _ = writeln!(body, "  always @* begin");
        let _ = writeln!(body, "    acc = din_s * coeffs[0];");
        let _ = writeln!(body, "    for (k = 1; k < {n_taps}; k = k + 1) acc = acc + delay_line[k - 1] * coeffs[k];");
        let _ = writeln!(body, "  end");
    }

    let rst_cond = if has_aresetn { "!aresetn" } else { "1'b0" };
    if reload {
        let _ = writeln!(
            body,
            "  always @(posedge aclk) if ({rst_cond}) reload_idx <= 0;\n\
             \x20   else if ({en} & s_axis_reload_tvalid) begin\n\
             \x20     coeffs[reload_idx] <= s_axis_reload_tdata[{}:0];\n\
             \x20     reload_idx <= (s_axis_reload_tlast || reload_idx == {n_taps} - 1) ? 0 : reload_idx + 1'b1;\n\
             \x20   end",
            cw - 1
        );
    }

    let decim_cnt = if filter_type == 2 && decim > 1 { decim } else { 1 };
    if decim_cnt > 1 {
        let _ = writeln!(body, "  reg [7:0] dec_cnt = 0;");
    }
    let _ = writeln!(body, "  always @(posedge aclk) if ({rst_cond}) begin");
    let _ = writeln!(body, "    m_v <= 1'b0; m_l <= 1'b0; m_d <= 0;");
    let _ = writeln!(body, "    for (k = 0; k < {n_phases}; k = k + 1) delay_line[k] <= 0;");
    if decim_cnt > 1 {
        let _ = writeln!(body, "    dec_cnt <= 0;");
    }
    if interp > 1 {
        let _ = writeln!(body, "    interp_ph <= 0; hold_din <= 0; hold_last <= 1'b0;");
    }
    let _ = writeln!(body, "  end else if ({en}) begin");
    if interp > 1 {
        let _ = writeln!(body, "    if (interp_ph != 0) begin");
        let _ = writeln!(body, "      if (~m_v | {out_rdy}) begin");
        let _ = writeln!(body, "        m_v <= 1'b1; m_d <= {acc_scaled}; m_l <= (interp_ph == {interp} - 1) ? hold_last : 1'b0;");
        let _ = writeln!(body, "        if (interp_ph == {interp} - 1) begin");
        let _ = writeln!(body, "          interp_ph <= 0;");
        let _ = writeln!(body, "          delay_line[0] <= hold_din;");
        let _ = writeln!(body, "          for (k = 1; k < {n_phases}; k = k + 1) delay_line[k] <= delay_line[k - 1];");
        let _ = writeln!(body, "        end else interp_ph <= interp_ph + 1'b1;");
        let _ = writeln!(body, "      end");
        let _ = writeln!(body, "    end else if (s_axis_data_tvalid & s_axis_data_tready) begin");
        let _ = writeln!(body, "      hold_din <= din_s; hold_last <= {};", if has_s_tlast { "s_axis_data_tlast" } else { "1'b0" });
        let _ = writeln!(body, "      m_v <= 1'b1; m_d <= {acc_scaled}; m_l <= 1'b0; interp_ph <= 4'd1;");
        let _ = writeln!(body, "    end else if ({out_rdy}) m_v <= 1'b0;");
    } else {
        let _ = writeln!(body, "    if (s_axis_data_tvalid & s_axis_data_tready) begin");
        let _ = writeln!(body, "      delay_line[0] <= din_s;");
        let _ = writeln!(body, "      for (k = 1; k < {n_phases}; k = k + 1) delay_line[k] <= delay_line[k - 1];");
        if decim_cnt > 1 {
            let _ = writeln!(body, "      if (dec_cnt == {}) begin", decim_cnt - 1);
            let _ = writeln!(body, "        dec_cnt <= 0; m_v <= 1'b1; m_d <= {acc_scaled}; m_l <= {};", if has_s_tlast { "s_axis_data_tlast" } else { "1'b0" });
            let _ = writeln!(body, "      end else begin dec_cnt <= dec_cnt + 1'b1; if ({out_rdy}) m_v <= 1'b0; end");
        } else {
            let _ = writeln!(body, "      m_v <= 1'b1; m_d <= {acc_scaled}; m_l <= {};", if has_s_tlast { "s_axis_data_tlast" } else { "1'b0" });
        }
        let _ = writeln!(body, "    end else if ({out_rdy}) m_v <= 1'b0;");
    }
    let _ = writeln!(body, "  end");

    let _ = writeln!(body, "  assign m_axis_data_tvalid = m_v;");
    if m_tdata_w > ow {
        let _ = writeln!(body, "  assign m_axis_data_tdata = {{{{{}{{m_d[{}]}}}}, m_d}};", m_tdata_w - ow, ow - 1);
    } else {
        let _ = writeln!(body, "  assign m_axis_data_tdata = m_d;");
    }
    if has_m_tlast {
        let _ = writeln!(body, "  assign m_axis_data_tlast = m_l;");
    }

    Ok(Ip {
        module: name.to_string(),
        sv: format!("module {name} ({});\n{body}endmodule\n", ports.into_inner().join(", ")),
        inputs,
        outputs,
        note: String::new(),
    })
}
