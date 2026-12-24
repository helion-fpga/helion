//! FIFO generator (`fifo_generator` 13.x, PG057) from its `.xci`:
//! - Common-clock (`0`: block RAM, `1`: distributed RAM) and independent-clock
//!   (`2`: block RAM, `3`: distributed RAM) with Gray-code pointer CDC (`ASYNC_REG`)
//! - Standard read (1-cycle latency) and First-Word-Fall-Through (FWFT)
//! - Asymmetric read/write widths (power-of-two ratio, MSB-first per PG057)
//! - Synchronous (`srst`) and asynchronous/synchronous (`rst`) resets
//! - `almost_full`, `almost_empty`, `prog_full`, `prog_empty`, `valid`, `wr_ack`,
//!   `overflow`, `underflow`, `data_count`, `wr_data_count`, `rd_data_count`

use super::Ip;
use std::collections::HashMap;
use std::fmt::Write;

pub fn fifo_generator(name: &str, p: &HashMap<String, String>) -> Result<Ip, String> {
    let get = |k: &str| p.get(k).map(|v| v.trim()).ok_or_else(|| format!("the .xci has no {k}"));
    let int = |k: &str| get(k)?.parse::<u64>().map_err(|_| format!("{k} is not a number"));
    let on = |k: &str| p.get(k).is_some_and(|v| v.trim() == "1");
    let opt_int = |k: &str, d: u64| p.get(k).and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(d);

    if int("C_INTERFACE_TYPE")? != 0 {
        return Err("only the native interface is supported, not AXI (HELION_GAPS G188)".into());
    }
    let impl_ty = int("C_IMPLEMENTATION_TYPE")?;
    let indep = match impl_ty {
        0 | 1 => false,
        2 | 3 => true,
        _ => return Err("only block RAM and distributed RAM FIFOs are supported, not the built-in FIFO48E1 (HELION_GAPS G188)".into()),
    };
    for k in [
        "C_USE_ECC",
        "C_HAS_MASTER_CE",
        "C_HAS_SLAVE_CE",
        "C_HAS_INT_CLK",
        "C_HAS_BACKUP",
        "C_HAS_MEMINIT_FILE",
    ] {
        if on(k) {
            return Err(format!("option {k} is not supported yet (HELION_GAPS G188)"));
        }
    }

    let wr_w = int("C_DIN_WIDTH")?;
    let rd_w = int("C_DOUT_WIDTH")?;
    let wr_d = int("C_WR_DEPTH")?;
    let rd_d = int("C_RD_DEPTH")?;
    if wr_w == 0 || rd_w == 0 || wr_d < 2 || rd_d < 2 || !wr_d.is_power_of_two() || !rd_d.is_power_of_two() {
        return Err(format!("a FIFO {wr_w}x{wr_d} -> {rd_w}x{rd_d} is not one the generator makes"));
    }
    if wr_w * wr_d != rd_w * rd_d {
        return Err(format!("asymmetric FIFO capacity mismatch: {wr_w}*{wr_d} != {rd_w}*{rd_d}"));
    }

    let fwft = on("C_PRELOAD_REGS") || opt_int("C_PRELOAD_LATENCY", 1) == 0;
    let has_srst = !indep && on("C_HAS_SRST");
    let has_rst = on("C_HAS_RST");
    let use_dout_rst = on("C_USE_DOUT_RST");
    let rst_hex = p.get("C_DOUT_RST_VAL").map(|v| v.trim()).unwrap_or("0");
    let rst_val = format!("{rd_w}'h{rst_hex}");
    let full_rst = if on("C_FULL_FLAGS_RST_VAL") { "1'b1" } else { "1'b0" };
    let has_af = on("C_HAS_ALMOST_FULL");
    let has_ae = on("C_HAS_ALMOST_EMPTY");
    let has_valid = on("C_HAS_VALID");
    let has_wr_ack = on("C_HAS_WR_ACK");
    let has_ovf = on("C_HAS_OVERFLOW");
    let has_udf = on("C_HAS_UNDERFLOW");
    let has_dc = !indep && on("C_HAS_DATA_COUNT");
    let has_wdc = indep && on("C_HAS_WR_DATA_COUNT");
    let has_rdc = indep && on("C_HAS_RD_DATA_COUNT");
    let pf_ty = opt_int("C_PROG_FULL_TYPE", 0);
    let pe_ty = opt_int("C_PROG_EMPTY_TYPE", 0);
    let pf_assert = opt_int("C_PROG_FULL_THRESH_ASSERT_VAL", wr_d.saturating_sub(2));
    let pf_negate = opt_int("C_PROG_FULL_THRESH_NEGATE_VAL", pf_assert);
    let pe_assert = opt_int("C_PROG_EMPTY_THRESH_ASSERT_VAL", 2);
    let pe_negate = opt_int("C_PROG_EMPTY_THRESH_NEGATE_VAL", pe_assert);
    let dc_w = opt_int("C_DATA_COUNT_WIDTH", wr_d.trailing_zeros() as u64).max(1);
    let wdc_w = opt_int("C_WR_DATA_COUNT_WIDTH", wr_d.trailing_zeros() as u64).max(1);
    let rdc_w = opt_int("C_RD_DATA_COUNT_WIDTH", rd_d.trailing_zeros() as u64).max(1);
    let has_wr_rst_busy = on("C_HAS_WR_RST_BUSY");
    let has_rd_rst_busy = on("C_HAS_RD_RST_BUSY");

    let ports = std::cell::RefCell::new(Vec::<String>::new());
    let mut inputs = Vec::new();
    let mut outputs = Vec::new();
    let mut add_in = |decl: String, n: &str| {
        ports.borrow_mut().push(decl);
        inputs.push(n.to_string());
    };
    let mut add_out = |decl: String, n: &str| {
        ports.borrow_mut().push(decl);
        outputs.push(n.to_string());
    };

    if indep {
        add_in("input wr_clk".into(), "wr_clk");
        add_in("input rd_clk".into(), "rd_clk");
    } else {
        add_in("input clk".into(), "clk");
    }
    if has_rst {
        add_in("input rst".into(), "rst");
    } else if has_srst {
        add_in("input srst".into(), "srst");
    }
    add_in(format!("input [{}:0] din", wr_w - 1), "din");
    add_in("input wr_en".into(), "wr_en");
    add_in("input rd_en".into(), "rd_en");
    if pf_ty == 3 {
        add_in(format!("input [{}:0] prog_full_thresh", wr_d.trailing_zeros() - 1), "prog_full_thresh");
    } else if pf_ty == 4 {
        let aw = wr_d.trailing_zeros() - 1;
        add_in(format!("input [{aw}:0] prog_full_thresh_assert"), "prog_full_thresh_assert");
        add_in(format!("input [{aw}:0] prog_full_thresh_negate"), "prog_full_thresh_negate");
    }
    if pe_ty == 3 {
        add_in(format!("input [{}:0] prog_empty_thresh", rd_d.trailing_zeros() - 1), "prog_empty_thresh");
    } else if pe_ty == 4 {
        let aw = rd_d.trailing_zeros() - 1;
        add_in(format!("input [{aw}:0] prog_empty_thresh_assert"), "prog_empty_thresh_assert");
        add_in(format!("input [{aw}:0] prog_empty_thresh_negate"), "prog_empty_thresh_negate");
    }

    add_out(format!("output [{}:0] dout", rd_w - 1), "dout");
    add_out("output full".into(), "full");
    if has_af {
        add_out("output almost_full".into(), "almost_full");
    }
    if has_wr_ack {
        add_out("output wr_ack".into(), "wr_ack");
    }
    if has_ovf {
        add_out("output overflow".into(), "overflow");
    }
    add_out("output empty".into(), "empty");
    if has_ae {
        add_out("output almost_empty".into(), "almost_empty");
    }
    if has_valid {
        add_out("output valid".into(), "valid");
    }
    if has_udf {
        add_out("output underflow".into(), "underflow");
    }
    if has_dc {
        add_out(format!("output [{}:0] data_count", dc_w - 1), "data_count");
    }
    if has_wdc {
        add_out(format!("output [{}:0] wr_data_count", wdc_w - 1), "wr_data_count");
    }
    if has_rdc {
        add_out(format!("output [{}:0] rd_data_count", rdc_w - 1), "rd_data_count");
    }
    if pf_ty != 0 {
        add_out("output prog_full".into(), "prog_full");
    }
    if pe_ty != 0 {
        add_out("output prog_empty".into(), "prog_empty");
    }
    if has_wr_rst_busy {
        add_out("output wr_rst_busy".into(), "wr_rst_busy");
    }
    if has_rd_rst_busy {
        add_out("output rd_rst_busy".into(), "rd_rst_busy");
    }

    let narrow_w = wr_w.min(rd_w);
    let narrow_d = wr_d.max(rd_d);
    let na = narrow_d.trailing_zeros();
    let wa = wr_d.trailing_zeros();
    let ra = rd_d.trailing_zeros();
    let wr_ratio = (wr_w / narrow_w) as usize;
    let rd_ratio = (rd_w / narrow_w) as usize;

    let mut body = String::new();
    let _ = writeln!(body, "  reg [{}:0] mem [0:{}];", narrow_w - 1, narrow_d - 1);

    let emit_mem_write = |body: &mut String, clk: &str, wp_expr: &str| {
        if wr_ratio == 1 {
            let _ = writeln!(body, "  always @(posedge {clk}) if (we) mem[{wp_expr}] <= din;");
        } else {
            let sh = wr_ratio.trailing_zeros();
            let _ = writeln!(body, "  always @(posedge {clk}) if (we) begin");
            for k in 0..wr_ratio {
                let hi = (wr_ratio - k) * narrow_w as usize - 1;
                let lo = (wr_ratio - 1 - k) * narrow_w as usize;
                let _ = writeln!(body, "    mem[{{{wp_expr}, {sh}'d{k}}}] <= din[{hi}:{lo}];");
            }
            let _ = writeln!(body, "  end");
        }
    };

    let mem_read_expr = |rp_expr: &str| -> String {
        if rd_ratio == 1 {
            format!("mem[{rp_expr}]")
        } else {
            let sh = rd_ratio.trailing_zeros();
            let parts: Vec<String> = (0..rd_ratio).map(|k| format!("mem[{{{rp_expr}, {sh}'d{k}}}]")).collect();
            format!("{{{}}}", parts.join(", "))
        }
    };

    let pf_logic = |used_expr: &str, cur_pf: &str| -> String {
        match pf_ty {
            1 => format!("({used_expr} >= {pf_assert})"),
            2 => format!("({cur_pf} ? ({used_expr} >= {pf_negate}) : ({used_expr} >= {pf_assert}))"),
            3 => format!("({used_expr} >= prog_full_thresh)"),
            4 => format!("({cur_pf} ? ({used_expr} >= prog_full_thresh_negate) : ({used_expr} >= prog_full_thresh_assert))"),
            _ => "1'b0".into(),
        }
    };
    let pe_logic = |used_expr: &str, cur_pe: &str| -> String {
        match pe_ty {
            1 => format!("({used_expr} <= {pe_assert})"),
            2 => format!("({cur_pe} ? ({used_expr} <= {pe_negate}) : ({used_expr} <= {pe_assert}))"),
            3 => format!("({used_expr} <= prog_empty_thresh)"),
            4 => format!("({cur_pe} ? ({used_expr} <= prog_empty_thresh_negate) : ({used_expr} <= prog_empty_thresh_assert))"),
            _ => "1'b0".into(),
        }
    };

    if !indep {
        // Common-clock FIFO (symmetric or asymmetric, standard or FWFT).
        let r = if has_rst { "rst" } else if has_srst { "srst" } else { "1'b0" };
        let _ = writeln!(body, "  reg [{}:0] wp = 0, rp = 0;", wa - 1);
        if ra != wa {
            let _ = writeln!(body, "  reg [{}:0] rpw = 0;", ra - 1);
        }
        let rp_var = if ra != wa { "rpw" } else { "rp" };
        // Occupancy in narrow words (0..=narrow_d).
        let _ = writeln!(body, "  reg [{na}:0] n = 0;");
        let _ = writeln!(body, "  reg e = 1'b1, f = 1'b0, af = 1'b0, ae = 1'b1;");
        let _ = writeln!(body, "  reg pf_r = 1'b0, pe_r = 1'b1;");
        let _ = writeln!(body, "  reg wr_ack_r = 1'b0, ovf_r = 1'b0, udf_r = 1'b0, val_r = 1'b0;");
        let _ = writeln!(body, "  reg [{}:0] q = {rst_val};", rd_w - 1);
        let _ = writeln!(body, "  wire we = wr_en & ~f & ~{r};");
        let _ = writeln!(body, "  wire re = rd_en & ~e & ~{r};");
        let _ = writeln!(
            body,
            "  wire [{na}:0] n1 = n + (we ? {na}'d{wr_ratio} : {na}'d0) - (re ? {na}'d{rd_ratio} : {na}'d0);"
        );
        emit_mem_write(&mut body, "clk", "wp");

        let rdata = mem_read_expr(rp_var);
        if !fwft {
            match (has_srst || has_rst) && use_dout_rst {
                true => {
                    let _ = writeln!(body, "  always @(posedge clk) if (re | {r}) begin if ({r}) q <= {rst_val}; else q <= {rdata}; end");
                }
                false => {
                    let _ = writeln!(body, "  always @(posedge clk) if (re) q <= {rdata};");
                }
            }
            let _ = writeln!(
                body,
                "  always @(posedge clk) if ({r}) begin\n\
                 \x20   wp <= 0; {rp_var} <= 0; n <= 0; e <= 1'b1; f <= {full_rst}; af <= {full_rst}; ae <= 1'b1; pf_r <= 1'b0; pe_r <= 1'b1;\n\
                 \x20   wr_ack_r <= 1'b0; ovf_r <= 1'b0; udf_r <= 1'b0; val_r <= 1'b0;\n\
                 \x20 end else begin\n\
                 \x20   if (we) wp <= wp + 1'b1;\n\
                 \x20   if (re) {rp_var} <= {rp_var} + 1'b1;\n\
                 \x20   n <= n1;\n\
                 \x20   e <= n1 < {rd_ratio};\n\
                 \x20   f <= (n1 + {wr_ratio}) > {narrow_d};\n\
                 \x20   af <= (n1 + {wr_ratio} * 2) > {narrow_d};\n\
                 \x20   ae <= n1 < ({rd_ratio} * 2);\n\
                 \x20   pf_r <= {};\n\
                 \x20   pe_r <= {};\n\
                 \x20   wr_ack_r <= we; ovf_r <= wr_en & f; udf_r <= rd_en & e; val_r <= re;\n\
                 \x20 end",
                pf_logic(&format!("(n1 >> {})", wr_ratio.trailing_zeros()), "pf_r"),
                pe_logic(&format!("(n1 >> {})", rd_ratio.trailing_zeros()), "pe_r"),
            );
            let _ = writeln!(body, "  assign dout = q;");
            if has_valid {
                let _ = writeln!(body, "  assign valid = val_r;");
            }
        } else {
            // FWFT common clock: pre-load one output register (`q`) whenever empty
            // or consuming `q` while the RAM has at least `rd_ratio` narrow words.
            let _ = writeln!(body, "  reg [{na}:0] ram_n = 0;");
            let _ = writeln!(body, "  wire load = (ram_n >= {rd_ratio}) & (e | rd_en) & ~{r};");
            let _ = writeln!(
                body,
                "  wire [{na}:0] ram_n1 = ram_n + (we ? {na}'d{wr_ratio} : {na}'d0) - (load ? {na}'d{rd_ratio} : {na}'d0);"
            );
            let _ = writeln!(body, "  wire held = load | (~e & ~rd_en);");
            let _ = writeln!(body, "  wire [{na}:0] tot1 = ram_n1 + (held ? {na}'d{rd_ratio} : {na}'d0);");
            if (has_srst || has_rst) && use_dout_rst {
                let _ = writeln!(body, "  always @(posedge clk) if (load | {r}) begin if ({r}) q <= {rst_val}; else q <= {rdata}; end");
            } else {
                let _ = writeln!(body, "  always @(posedge clk) if (load) q <= {rdata};");
            }
            let _ = writeln!(
                body,
                "  always @(posedge clk) if ({r}) begin\n\
                 \x20   wp <= 0; {rp_var} <= 0; n <= 0; ram_n <= 0; e <= 1'b1; f <= {full_rst}; af <= {full_rst}; ae <= 1'b1; pf_r <= 1'b0; pe_r <= 1'b1;\n\
                 \x20   wr_ack_r <= 1'b0; ovf_r <= 1'b0; udf_r <= 1'b0;\n\
                 \x20 end else begin\n\
                 \x20   if (we) wp <= wp + 1'b1;\n\
                 \x20   if (load) {rp_var} <= {rp_var} + 1'b1;\n\
                 \x20   ram_n <= ram_n1; n <= tot1;\n\
                 \x20   e <= ~held;\n\
                 \x20   f <= (ram_n1 + {wr_ratio}) > {narrow_d};\n\
                 \x20   af <= (ram_n1 + {wr_ratio} * 2) > {narrow_d};\n\
                 \x20   ae <= tot1 < ({rd_ratio} * 2);\n\
                 \x20   pf_r <= {};\n\
                 \x20   pe_r <= {};\n\
                 \x20   wr_ack_r <= we; ovf_r <= wr_en & f; udf_r <= rd_en & e;\n\
                 \x20 end",
                pf_logic(&format!("(ram_n1 >> {})", wr_ratio.trailing_zeros()), "pf_r"),
                pe_logic(&format!("(tot1 >> {})", rd_ratio.trailing_zeros()), "pe_r"),
            );
            let _ = writeln!(body, "  assign dout = q;");
            if has_valid {
                let _ = writeln!(body, "  assign valid = ~e;");
            }
        }
        let _ = writeln!(body, "  assign full = f;");
        let _ = writeln!(body, "  assign empty = e;");
        if has_af {
            let _ = writeln!(body, "  assign almost_full = af;");
        }
        if has_ae {
            let _ = writeln!(body, "  assign almost_empty = ae;");
        }
        if has_wr_ack {
            let _ = writeln!(body, "  assign wr_ack = wr_ack_r;");
        }
        if has_ovf {
            let _ = writeln!(body, "  assign overflow = ovf_r;");
        }
        if has_udf {
            let _ = writeln!(body, "  assign underflow = udf_r;");
        }
        if has_dc {
            let wr_sh = wr_ratio.trailing_zeros();
            let _ = writeln!(body, "  wire [{na}:0] dc_w = n >> {wr_sh};");
            if (dc_w as u32) <= wa + 1 {
                let _ = writeln!(body, "  assign data_count = dc_w[{wa}:{}];", wa + 1 - dc_w as u32);
            } else {
                let _ = writeln!(body, "  assign data_count = {{{}'d0, dc_w[{wa}:0]}};", dc_w as u32 - (wa + 1));
            }
        }
        if pf_ty != 0 {
            let _ = writeln!(body, "  assign prog_full = pf_r;");
        }
        if pe_ty != 0 {
            let _ = writeln!(body, "  assign prog_empty = pe_r;");
        }
    } else {
        // Independent-clocks FIFO with Gray-code CDC (supporting asymmetric widths and FWFT).
        let wp_w = wa + 1; // Gray-coded write pointer width in write words
        let rp_w = ra + 1; // Gray-coded read pointer width in read words
        let sync_stages = 2usize;
        let rs_stages = sync_stages + usize::from(fwft);
        let rst_sens = if has_rst { "posedge wr_clk or posedge rst" } else { "posedge wr_clk" };
        let rrst_sens = if has_rst { "posedge rd_clk or posedge rst" } else { "posedge rd_clk" };
        let rst_cond = if has_rst { "rst" } else { "1'b0" };

        let _ = writeln!(body, "  reg [{}:0] wbin = 0, wgray = 0;", wp_w - 1);
        let _ = writeln!(body, "  reg [{}:0] rbin = 0, rgray = 0;", rp_w - 1);
        let _ = writeln!(body, "  (* ASYNC_REG = \"TRUE\" *) reg [{}:0] rgray_s = 0;", rp_w as usize * sync_stages - 1);
        let _ = writeln!(body, "  (* ASYNC_REG = \"TRUE\" *) reg [{}:0] wgray_s = 0;", wp_w as usize * rs_stages - 1);
        let _ = writeln!(body, "  reg f = 1'b0, af = 1'b0, pf_r = 1'b0, wr_ack_r = 1'b0, ovf_r = 1'b0;");
        let _ = writeln!(body, "  reg e = 1'b1, ae = 1'b1, pe_r = 1'b1, val_r = 1'b0, udf_r = 1'b0;");
        let _ = writeln!(body, "  reg [{}:0] q = {rst_val};", rd_w - 1);
        if has_rst && use_dout_rst {
            let _ = writeln!(body, "  reg rst_d = 1'b0;");
        }
        let _ = writeln!(
            body,
            "  function [{}:0] g2b_w(input [{}:0] g); integer k; begin g2b_w[{w1}] = g[{w1}]; for (k = {w2}; k >= 0; k = k - 1) g2b_w[k] = g2b_w[k+1] ^ g[k]; end endfunction",
            wp_w - 1, wp_w - 1, w1 = wp_w - 1, w2 = wp_w - 2
        );
        if rp_w != wp_w {
            let _ = writeln!(
                body,
                "  function [{}:0] g2b_r(input [{}:0] g); integer k; begin g2b_r[{r1}] = g[{r1}]; for (k = {r2}; k >= 0; k = k - 1) g2b_r[k] = g2b_r[k+1] ^ g[k]; end endfunction",
                rp_w - 1, rp_w - 1, r1 = rp_w - 1, r2 = rp_w - 2
            );
        }
        let g2b_r = if rp_w != wp_w { "g2b_r" } else { "g2b_w" };

        // Write clock domain
        let wr_sh = wr_ratio.trailing_zeros();
        let rd_sh = rd_ratio.trailing_zeros();
        let _ = writeln!(body, "  wire [{}:0] rbin_sync = {g2b_r}(rgray_s[{}:{}]);", rp_w - 1, rp_w as usize * sync_stages - 1, rp_w as usize * (sync_stages - 1));
        let _ = writeln!(body, "  wire [{na}:0] rbin_w_n = {{{r}, {rd_sh}'d0}};", r = if rd_sh > 0 { format!("rbin_sync[{}:0]", rp_w - 1) } else { "rbin_sync".into() });
        // Above line handles rbin_sync scaled to narrow words (wait: if rd_sh == 0, just rbin_sync).
        // Let's rewrite cleanly without extra concat when rd_sh == 0:
        body.truncate(body.rfind("  wire [").unwrap());
        if rd_sh == 0 {
            let _ = writeln!(body, "  wire [{na}:0] rbin_w_n = rbin_sync;");
        } else {
            let _ = writeln!(body, "  wire [{na}:0] rbin_w_n = {{rbin_sync, {rd_sh}'d0}};");
        }
        let _ = writeln!(body, "  wire we = wr_en & ~f;");
        let _ = writeln!(body, "  wire [{}:0] wbin_n = wbin + we;", wp_w - 1);
        let wbin_n_narrow = if wr_sh == 0 { "wbin_n".to_string() } else { format!("{{wbin_n, {wr_sh}'d0}}") };
        let _ = writeln!(body, "  wire [{na}:0] wused_n = {wbin_n_narrow} - rbin_w_n;");
        let _ = writeln!(body, "  wire [{}:0] wused = wused_n >> {wr_sh};", wp_w - 1);
        emit_mem_write(&mut body, "wr_clk", &format!("wbin[{}:0]", wa - 1));
        let _ = writeln!(
            body,
            "  always @({rst_sens}) if ({rst_cond}) begin\n\
             \x20   wbin <= 0; wgray <= 0; rgray_s <= 0; f <= {full_rst}; af <= {full_rst}; pf_r <= 1'b0; wr_ack_r <= 1'b0; ovf_r <= 1'b0;\n\
             \x20 end else begin\n\
             \x20   wbin <= wbin_n; wgray <= wbin_n ^ (wbin_n >> 1); rgray_s <= {{rgray_s, rgray}};\n\
             \x20   f <= (wused_n + {wr_ratio}) > {narrow_d};\n\
             \x20   af <= (wused_n + {wr_ratio} * 2) > {narrow_d};\n\
             \x20   pf_r <= {};\n\
             \x20   wr_ack_r <= we; ovf_r <= wr_en & f;\n\
             \x20 end",
            pf_logic("wused", "pf_r"),
        );

        // Read clock domain
        let _ = writeln!(body, "  reg [{}:0] wbin_r = 0;", wp_w - 1);
        let wbin_r_narrow = if wr_sh == 0 { "wbin_r".to_string() } else { format!("{{wbin_r, {wr_sh}'d0}}") };
        let rbin_narrow = if rd_sh == 0 { "rbin".to_string() } else { format!("{{rbin, {rd_sh}'d0}}") };
        let _ = writeln!(body, "  wire [{na}:0] ram_avail_n = {wbin_r_narrow} - {rbin_narrow};");
        if !fwft {
            let _ = writeln!(body, "  wire re = rd_en & ~e;");
            let _ = writeln!(body, "  wire [{}:0] rbin_n = rbin + re;", rp_w - 1);
            let rbin_n_narrow = if rd_sh == 0 { "rbin_n".to_string() } else { format!("{{rbin_n, {rd_sh}'d0}}") };
            let _ = writeln!(body, "  wire [{na}:0] rused_n = {wbin_r_narrow} - {rbin_n_narrow};");
            let _ = writeln!(body, "  wire [{}:0] rused = rused_n >> {rd_sh};", rp_w - 1);
            let rdata = mem_read_expr(&format!("rbin[{}:0]", ra - 1));
            let _ = writeln!(body, "  always @(posedge rd_clk) if (re) q <= {rdata};");
            let _ = writeln!(
                body,
                "  always @({rrst_sens}) if ({rst_cond}) begin\n\
                 \x20   rbin <= 0; rgray <= 0; wgray_s <= 0; wbin_r <= 0; e <= 1'b1; ae <= 1'b1; pe_r <= 1'b1; val_r <= 1'b0; udf_r <= 1'b0;{rst_d_set}\n\
                 \x20 end else begin\n\
                 \x20   rbin <= rbin_n; rgray <= rbin_n ^ (rbin_n >> 1);\n\
                 \x20   wgray_s <= {{wgray_s, wgray}}; wbin_r <= g2b_w(wgray_s[{}:{}]);\n\
                 \x20   e <= rused_n < {rd_ratio}; ae <= rused_n < ({rd_ratio} * 2);\n\
                 \x20   pe_r <= {}; val_r <= re; udf_r <= rd_en & e;{rst_d_clr}\n\
                 \x20 end",
                wp_w as usize * rs_stages - 1,
                wp_w as usize * (rs_stages - 1),
                pe_logic("rused", "pe_r"),
                rst_d_set = if has_rst && use_dout_rst { " rst_d <= 1'b1;" } else { "" },
                rst_d_clr = if has_rst && use_dout_rst { " if (re) rst_d <= 1'b0;" } else { "" },
            );
            if has_valid {
                let _ = writeln!(body, "  assign valid = val_r;");
            }
        } else {
            let _ = writeln!(body, "  wire load = (ram_avail_n >= {rd_ratio}) & (e | rd_en);");
            let _ = writeln!(body, "  wire [{}:0] rbin_n = rbin + load;", rp_w - 1);
            let rbin_n_narrow = if rd_sh == 0 { "rbin_n".to_string() } else { format!("{{rbin_n, {rd_sh}'d0}}") };
            let _ = writeln!(body, "  wire held = load | (~e & ~rd_en);");
            let _ = writeln!(body, "  wire [{na}:0] rused_n = ({wbin_r_narrow} - {rbin_n_narrow}) + (held ? {na}'d{rd_ratio} : {na}'d0);");
            let _ = writeln!(body, "  wire [{}:0] rused = rused_n >> {rd_sh};", rp_w - 1);
            let rdata = mem_read_expr(&format!("rbin[{}:0]", ra - 1));
            let _ = writeln!(body, "  always @(posedge rd_clk) if (load) q <= {rdata};");
            let _ = writeln!(
                body,
                "  always @({rrst_sens}) if ({rst_cond}) begin\n\
                 \x20   rbin <= 0; rgray <= 0; wgray_s <= 0; wbin_r <= 0; e <= 1'b1; ae <= 1'b1; pe_r <= 1'b1; udf_r <= 1'b0;{rst_d_set}\n\
                 \x20 end else begin\n\
                 \x20   rbin <= rbin_n; rgray <= rbin_n ^ (rbin_n >> 1);\n\
                 \x20   wgray_s <= {{wgray_s, wgray}}; wbin_r <= g2b_w(wgray_s[{}:{}]);\n\
                 \x20   e <= ~held; ae <= rused_n < ({rd_ratio} * 2);\n\
                 \x20   pe_r <= {}; udf_r <= rd_en & e;{rst_d_clr}\n\
                 \x20 end",
                wp_w as usize * rs_stages - 1,
                wp_w as usize * (rs_stages - 1),
                pe_logic("rused", "pe_r"),
                rst_d_set = if has_rst && use_dout_rst { " rst_d <= 1'b1;" } else { "" },
                rst_d_clr = if has_rst && use_dout_rst { " if (load) rst_d <= 1'b0;" } else { "" },
            );
            if has_valid {
                let _ = writeln!(body, "  assign valid = ~e;");
            }
        }
        if has_rst && use_dout_rst {
            let _ = writeln!(body, "  assign dout = rst_d ? {rst_val} : q;");
        } else {
            let _ = writeln!(body, "  assign dout = q;");
        }
        let _ = writeln!(body, "  assign full = f;");
        let _ = writeln!(body, "  assign empty = e;");
        if has_af {
            let _ = writeln!(body, "  assign almost_full = af;");
        }
        if has_ae {
            let _ = writeln!(body, "  assign almost_empty = ae;");
        }
        if has_wr_ack {
            let _ = writeln!(body, "  assign wr_ack = wr_ack_r;");
        }
        if has_ovf {
            let _ = writeln!(body, "  assign overflow = ovf_r;");
        }
        if has_udf {
            let _ = writeln!(body, "  assign underflow = udf_r;");
        }
        if has_wdc {
            if (wdc_w as u32) <= wp_w {
                let _ = writeln!(body, "  assign wr_data_count = wused[{}:{}];", wp_w - 1, wp_w - wdc_w as u32);
            } else {
                let _ = writeln!(body, "  assign wr_data_count = {{{}'d0, wused}};", wdc_w as u32 - wp_w);
            }
        }
        if has_rdc {
            if (rdc_w as u32) <= rp_w {
                let _ = writeln!(body, "  assign rd_data_count = rused[{}:{}];", rp_w - 1, rp_w - rdc_w as u32);
            } else {
                let _ = writeln!(body, "  assign rd_data_count = {{{}'d0, rused}};", rdc_w as u32 - rp_w);
            }
        }
        if pf_ty != 0 {
            let _ = writeln!(body, "  assign prog_full = pf_r;");
        }
        if pe_ty != 0 {
            let _ = writeln!(body, "  assign prog_empty = pe_r;");
        }
    }
    if has_wr_rst_busy {
        let _ = writeln!(body, "  assign wr_rst_busy = 1'b0;");
    }
    if has_rd_rst_busy {
        let _ = writeln!(body, "  assign rd_rst_busy = 1'b0;");
    }

    Ok(Ip {
        module: name.to_string(),
        sv: format!("module {name} ({});\n{body}endmodule\n", ports.into_inner().join(", ")),
        inputs,
        outputs,
        note: String::new(),
    })
}
