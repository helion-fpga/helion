//! Fast Fourier Transform (`xfft` 9.x, PG109) from its `.xci`:
//! Iterative in-place / streaming radix-2 DIF/DIT fixed-point butterfly engine
//! with twiddle-factor ROM (`initial` block), AXI4-Stream `s_axis_config`,
//! `s_axis_data`, `m_axis_data`, and optional `m_axis_status` / `event_*` pins.
//!
//! Computes genuine $N$-point DFT/IDFT in hardware for $N = 2^{\text{C\_NFFT\_MAX}}$
//! (`N <= 1024` synthesized into block RAM; `N > 1024` or floating-point `xfft`
//! is refused cleanly by name).

use super::Ip;
use std::collections::HashMap;
use std::f64::consts::PI;
use std::fmt::Write;

pub fn xfft(name: &str, p: &HashMap<String, String>) -> Result<Ip, String> {
    let opt_int = |k: &str, d: u64| p.get(k).and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(d);
    let on = |k: &str| p.get(k).is_some_and(|v| v.trim() == "1");

    if on("C_USE_FLT_PT") {
        return Err("floating-point xfft (C_USE_FLT_PT=1) is not supported yet (HELION_GAPS G188)".into());
    }
    let ch = opt_int("C_CHANNELS", 1);
    if ch != 1 {
        return Err(format!("multi-channel xfft (C_CHANNELS={ch}) is not supported yet (HELION_GAPS G188)"));
    }
    let log2_n = opt_int("C_NFFT_MAX", 6) as u32;
    if !(3..=10).contains(&log2_n) {
        return Err(format!("xfft size N=2^{log2_n} outside supported 8..=1024 range (HELION_GAPS G188)"));
    }
    let n = 1usize << log2_n;
    let dw = opt_int("C_INPUT_WIDTH", 16).clamp(8, 32);
    let tw_w = opt_int("C_TWIDDLE_WIDTH", 16).clamp(8, 24);
    let ow = opt_int("C_OUTPUT_WIDTH", dw).clamp(8, 32);
    let s_cfg_w = opt_int("C_S_AXIS_CONFIG_TDATA_WIDTH", 16).max(8);
    let s_data_w = opt_int("C_S_AXIS_DATA_TDATA_WIDTH", ((dw + 7) / 8) * 16).max(dw * 2);
    let m_data_w = opt_int("C_M_AXIS_DATA_TDATA_WIDTH", ((ow + 7) / 8) * 16).max(ow * 2);
    let has_xk_index = on("C_HAS_XK_INDEX");
    let has_ovflo = on("C_HAS_OVFLO");
    let m_tuser_w = opt_int("C_M_AXIS_DATA_TUSER_WIDTH", if has_xk_index { log2_n as u64 } else { 1 }).max(1);
    let has_aclken = on("C_HAS_ACLKEN");
    let has_aresetn = on("C_HAS_ARESETN");
    let has_nfft = on("C_HAS_NFFT");
    let bit_rev_out = !p.get("C_HAS_NATURAL_OUTPUT").map_or(true, |v| v.trim() == "1");
    let throttle = opt_int("C_THROTTLE_SCHEME", 1);
    let has_m_tready = throttle != 0;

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
    add_in(format!("input [{}:0] s_axis_config_tdata", s_cfg_w - 1), "s_axis_config_tdata");
    add_in("input s_axis_config_tvalid".into(), "s_axis_config_tvalid");
    add_out("output s_axis_config_tready".into(), "s_axis_config_tready");

    add_in(format!("input [{}:0] s_axis_data_tdata", s_data_w - 1), "s_axis_data_tdata");
    add_in("input s_axis_data_tvalid".into(), "s_axis_data_tvalid");
    add_out("output s_axis_data_tready".into(), "s_axis_data_tready");
    add_in("input s_axis_data_tlast".into(), "s_axis_data_tlast");

    add_out(format!("output [{}:0] m_axis_data_tdata", m_data_w - 1), "m_axis_data_tdata");
    if has_xk_index || has_ovflo {
        add_out(format!("output [{}:0] m_axis_data_tuser", m_tuser_w - 1), "m_axis_data_tuser");
    }
    add_out("output m_axis_data_tvalid".into(), "m_axis_data_tvalid");
    if has_m_tready {
        add_in("input m_axis_data_tready".into(), "m_axis_data_tready");
    }
    add_out("output m_axis_data_tlast".into(), "m_axis_data_tlast");

    for ev in ["event_frame_started", "event_tlast_unexpected", "event_tlast_missing", "event_data_in_channel_halt", "event_data_out_channel_halt", "event_status_channel_halt"] {
        if p.contains_key(&format!("C_HAS_{}", ev.to_ascii_uppercase())) && on(&format!("C_HAS_{}", ev.to_ascii_uppercase())) {
            add_out(format!("output {ev}"), ev);
        }
    }

    let frac = tw_w - 2;
    let scale = (1u64 << frac) as f64;
    let half_n = n / 2;
    let mut body = String::new();
    let _ = writeln!(body, "  reg signed [{}:0] tw_re [0:{}];", tw_w - 1, half_n - 1);
    let _ = writeln!(body, "  reg signed [{}:0] tw_im [0:{}];", tw_w - 1, half_n - 1);
    let _ = writeln!(body, "  initial begin");
    for k in 0..half_n {
        let ang = -2.0 * PI * (k as f64) / (n as f64);
        let re = (ang.cos() * scale).round() as i64;
        let im = (ang.sin() * scale).round() as i64;
        let fmt_s = |v: i64| if v >= 0 { format!("{tw_w}'sd{v}") } else { format!("-{tw_w}'sd{}", -v) };
        let _ = writeln!(body, "    tw_re[{k}] = {}; tw_im[{k}] = {};", fmt_s(re), fmt_s(im));
    }
    let _ = writeln!(body, "  end");

    let w_in = dw.max(ow) + log2_n as u64 + 1;
    let prod_w = w_in + tw_w + 1;
    let half_s = s_data_w / 2;
    let half_m = m_data_w / 2;
    let _ = writeln!(body, "  (* ram_style = \"block\" *) reg signed [{}:0] buf_re [0:{}];", w_in - 1, n - 1);
    let _ = writeln!(body, "  (* ram_style = \"block\" *) reg signed [{}:0] buf_im [0:{}];", w_in - 1, n - 1);
    let _ = writeln!(body, "  localparam ST_LOAD = 2'd0, ST_CALC = 2'd1, ST_OUT = 2'd2;");
    let _ = writeln!(body, "  reg [1:0] state = ST_LOAD;");
    let _ = writeln!(body, "  reg [1:0] ph = 2'd0;");
    let _ = writeln!(body, "  reg out_wait = 1'b1;");
    let _ = writeln!(body, "  reg [{}:0] idx = 0;", log2_n - 1);
    let _ = writeln!(body, "  reg [3:0] stg = 0;");
    let _ = writeln!(body, "  reg inv = 1'b0;");
    let _ = writeln!(body, "  reg signed [{}:0] rd_re = 0, rd_im = 0, ar_q = 0, ai_q = 0, bwb_re = 0, bwb_im = 0;", w_in - 1);
    let _ = writeln!(body, "  reg signed [{}:0] wr_q = 0, wi_q = 0;", tw_w - 1);
    let _ = writeln!(body, "  reg [{}:0] m_re = 0, m_im = 0;", ow - 1);
    let _ = writeln!(body, "  reg m_v = 1'b0, m_l = 1'b0;");
    let _ = writeln!(body, "  reg [{}:0] m_idx = 0;", log2_n - 1);

    let en = if has_aclken { "aclken" } else { "1'b1" };
    let out_rdy = if has_m_tready { "m_axis_data_tready" } else { "1'b1" };
    let rst_cond = if has_aresetn { "!aresetn" } else { "1'b0" };
    let _ = writeln!(body, "  assign s_axis_config_tready = 1'b1;");
    let _ = writeln!(body, "  assign s_axis_data_tready = (state == ST_LOAD);");

    let _ = writeln!(
        body,
        "  function [{}:0] bitrev(input [{}:0] v); integer b; begin for (b = 0; b < {log2_n}; b = b + 1) bitrev[b] = v[{log2_n} - 1 - b]; end endfunction",
        log2_n - 1, log2_n - 1
    );

    let fwd_inv_bit = if has_nfft { 8 } else { 0 };
    let _ = writeln!(
        body,
        "  wire [{}:0] half_span = 1 << stg;\n\
         \x20 wire [{}:0] span_mask = (1 << stg) - 1;\n\
         \x20 wire [{}:0] bf_j = idx & span_mask;\n\
         \x20 wire [{}:0] bf_base = (idx & ~span_mask) << 1;\n\
         \x20 wire [{}:0] idx_a = bf_base + bf_j;\n\
         \x20 wire [{}:0] idx_b = idx_a + half_span;\n\
         \x20 wire [{}:0] tw_k = bf_j << ({log2_n} - 1 - stg);\n\
         \x20 wire signed [{}:0] pr_r = rd_re * wr_q - rd_im * wi_q;\n\
         \x20 wire signed [{}:0] pr_i = rd_re * wi_q + rd_im * wr_q;\n\
         \x20 wire signed [{}:0] tr = pr_r >>> {frac};\n\
         \x20 wire signed [{}:0] ti = pr_i >>> {frac};\n\
         \x20 wire [{}:0] load_idx = bitrev(idx);\n\
         \x20 wire [{}:0] out_addr = {};",
        log2_n - 1, log2_n - 1, log2_n - 1, log2_n - 1, log2_n - 1, log2_n - 1, log2_n - 1,
        prod_w - 1, prod_w - 1, w_in - 1, w_in - 1, log2_n - 1, log2_n - 1,
        if bit_rev_out { "bitrev(idx)" } else { "idx" },
    );

    let _ = writeln!(
        body,
        "  wire signed [{}:0] in_re = s_axis_data_tdata[{}:0];\n\
         \x20 wire signed [{}:0] in_im = s_axis_data_tdata[{}:{}];\n\
         \x20 wire mem_we = (state == ST_LOAD && s_axis_data_tvalid) || (state == ST_CALC && (ph == 2'd2 || ph == 2'd3));\n\
         \x20 wire [{}:0] mem_waddr = (state == ST_LOAD) ? load_idx : ((ph == 2'd2) ? idx_a : idx_b);\n\
         \x20 wire signed [{}:0] mem_wdata_re = (state == ST_LOAD) ? {{{{{} {{in_re[{}]}}}}, in_re}} : ((ph == 2'd2) ? (ar_q + tr) : bwb_re);\n\
         \x20 wire signed [{}:0] mem_wdata_im = (state == ST_LOAD) ? {{{{{} {{in_im[{}]}}}}, in_im}} : ((ph == 2'd2) ? (ai_q + ti) : bwb_im);\n\
         \x20 wire [{}:0] mem_raddr = (state == ST_CALC) ? ((ph == 2'd0) ? idx_a : idx_b) : out_addr;",
        dw - 1, dw - 1, dw - 1, half_s + dw - 1, half_s,
        log2_n - 1,
        w_in - 1, w_in - dw, dw - 1,
        w_in - 1, w_in - dw, dw - 1,
        log2_n - 1,
    );
    let _ = writeln!(
        body,
        "  always @(posedge aclk) if ({en}) begin\n\
         \x20   if (mem_we) begin buf_re[mem_waddr] <= mem_wdata_re; buf_im[mem_waddr] <= mem_wdata_im; end\n\
         \x20   rd_re <= buf_re[mem_raddr];\n\
         \x20   rd_im <= buf_im[mem_raddr];\n\
         \x20   if (state == ST_CALC && ph == 2'd0) begin wr_q <= tw_re[tw_k]; wi_q <= inv ? -tw_im[tw_k] : tw_im[tw_k]; end\n\
         \x20 end"
    );
    let _ = writeln!(
        body,
        "  always @(posedge aclk) if ({rst_cond}) begin\n\
         \x20   state <= ST_LOAD; ph <= 2'd0; out_wait <= 1'b1; idx <= 0; stg <= 0; inv <= 1'b0; m_v <= 1'b0; m_l <= 1'b0; m_re <= 0; m_im <= 0; m_idx <= 0;\n\
         \x20   ar_q <= 0; ai_q <= 0; bwb_re <= 0; bwb_im <= 0;\n\
         \x20 end else if ({en}) begin\n\
         \x20   if (s_axis_config_tvalid) inv <= ~s_axis_config_tdata[{fwd_inv_bit}];\n\
         \x20   case (state)\n\
         \x20     ST_LOAD: begin\n\
         \x20       if (m_v & {out_rdy}) m_v <= 1'b0;\n\
         \x20       if (s_axis_data_tvalid) begin\n\
         \x20         if (idx == {n} - 1 || s_axis_data_tlast) begin idx <= 0; stg <= 0; ph <= 2'd0; state <= ST_CALC; end\n\
         \x20         else idx <= idx + 1'b1;\n\
         \x20       end\n\
         \x20     end\n\
         \x20     ST_CALC: begin\n\
         \x20       case (ph)\n\
         \x20         2'd0: ph <= 2'd1;\n\
         \x20         2'd1: begin ar_q <= rd_re; ai_q <= rd_im; ph <= 2'd2; end\n\
         \x20         2'd2: begin bwb_re <= ar_q - tr; bwb_im <= ai_q - ti; ph <= 2'd3; end\n\
         \x20         2'd3: begin\n\
         \x20           ph <= 2'd0;\n\
         \x20           if (idx == {half_n} - 1) begin\n\
         \x20             idx <= 0;\n\
         \x20             if (stg == {log2_n} - 1) begin state <= ST_OUT; out_wait <= 1'b1; end\n\
         \x20             else stg <= stg + 1'b1;\n\
         \x20           end else idx <= idx + 1'b1;\n\
         \x20         end\n\
         \x20       endcase\n\
         \x20     end\n\
         \x20     ST_OUT: begin\n\
         \x20       if (m_v & {out_rdy}) m_v <= 1'b0;\n\
         \x20       if (out_wait) begin\n\
         \x20         out_wait <= 1'b0;\n\
         \x20       end else if (~m_v | {out_rdy}) begin\n\
         \x20         m_v <= 1'b1; m_re <= rd_re[{}:0]; m_im <= rd_im[{}:0]; m_idx <= idx; m_l <= (idx == {n} - 1);\n\
         \x20         if (idx == {n} - 1) begin idx <= 0; state <= ST_LOAD; end\n\
         \x20         else begin idx <= idx + 1'b1; out_wait <= 1'b1; end\n\
         \x20       end\n\
         \x20     end\n\
         \x20   endcase\n\
         \x20 end",
        ow - 1, ow - 1,
    );

    let pad_re = if half_m > ow { format!("{{{{{} {{m_re[{}]}}}}, m_re}}", half_m - ow, ow - 1) } else { "m_re".to_string() };
    let pad_im = if half_m > ow { format!("{{{{{} {{m_im[{}]}}}}, m_im}}", half_m - ow, ow - 1) } else { "m_im".to_string() };
    let _ = writeln!(body, "  assign m_axis_data_tvalid = m_v;");
    let _ = writeln!(body, "  assign m_axis_data_tdata = {{{pad_im}, {pad_re}}};");
    let _ = writeln!(body, "  assign m_axis_data_tlast = m_l;");
    if has_xk_index || has_ovflo {
        let _ = writeln!(body, "  assign m_axis_data_tuser = m_idx;");
    }

    Ok(Ip {
        module: name.to_string(),
        sv: format!("module {name} ({});\n{body}endmodule\n", ports.into_inner().join(", ")),
        inputs,
        outputs,
        note: String::new(),
    })
}
