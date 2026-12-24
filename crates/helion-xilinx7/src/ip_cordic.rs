//! CORDIC (`cordic` 6.0, PG105) from its `.xci`:
//! Pipelined shift-add CORDIC supporting Circular Rotation/Vectoring (`sin`/`cos`,
//! `rotate`, `atan`, `translate`) and Hyperbolic (`sinh`/`cosh`, `atanh`, `sqrt`)
//! with AXI4-Stream `s_axis_cartesian`, `s_axis_phase`, and `m_axis_dout`.

use super::Ip;
use std::collections::HashMap;
use std::fmt::Write;

pub fn cordic(name: &str, p: &HashMap<String, String>) -> Result<Ip, String> {
    let opt_int = |k: &str, d: i64| p.get(k).and_then(|v| v.trim().parse::<i64>().ok()).unwrap_or(d);
    let on = |k: &str| p.get(k).is_some_and(|v| v.trim() == "1");

    let func = opt_int("C_CORDIC_FUNCTION", 0); // 0=rotate, 1=translate, 2=sincos, 3=atan, 4=sinhcosh, 5=atanh, 6=sqrt
    let iw = opt_int("C_INPUT_WIDTH", 16).clamp(4, 32) as u64;
    let ow = opt_int("C_OUTPUT_WIDTH", iw as i64).clamp(4, 32) as u64;
    let iters = match opt_int("C_ITERATIONS", 0) {
        0 => ow.clamp(4, 24) as usize,
        v => v.clamp(4, 24) as usize,
    };
    let has_aclk = p.get("C_HAS_ACLK").map_or(true, |v| v.trim() == "1");
    let has_aclken = on("C_HAS_ACLKEN");
    let has_aresetn = on("C_HAS_ARESETN");
    let has_cart = p.get("C_HAS_S_AXIS_CARTESIAN").map_or(!matches!(func, 2 | 4), |v| v.trim() == "1");
    let has_phase = p.get("C_HAS_S_AXIS_PHASE").map_or(matches!(func, 0 | 2 | 4), |v| v.trim() == "1");
    let cart_w = opt_int("C_S_AXIS_CARTESIAN_TDATA_WIDTH", (iw as i64) * 2).max(iw as i64) as u64;
    let phs_w = opt_int("C_S_AXIS_PHASE_TDATA_WIDTH", iw as i64).max(iw as i64) as u64;
    let dout_w = opt_int("C_M_AXIS_DOUT_TDATA_WIDTH", (ow as i64) * 2).max(ow as i64) as u64;
    let throttle = opt_int("C_THROTTLE_SCHEME", 4);
    let blocking = throttle != 3 && throttle != 4;
    let has_cart_tlast = on("C_HAS_S_AXIS_CARTESIAN_TLAST");
    let has_phs_tlast = on("C_HAS_S_AXIS_PHASE_TLAST");
    let has_tlast = has_cart_tlast || has_phs_tlast;
    let scale_comp = opt_int("C_SCALE_COMP", 0) != 0;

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

    if has_aclk {
        add_in("input aclk".into(), "aclk");
    }
    if has_aclken {
        add_in("input aclken".into(), "aclken");
    }
    if has_aresetn {
        add_in("input aresetn".into(), "aresetn");
    }
    if has_cart {
        add_in("input s_axis_cartesian_tvalid".into(), "s_axis_cartesian_tvalid");
        if blocking {
            add_out("output s_axis_cartesian_tready".into(), "s_axis_cartesian_tready");
        }
        add_in(format!("input [{}:0] s_axis_cartesian_tdata", cart_w - 1), "s_axis_cartesian_tdata");
        if has_cart_tlast {
            add_in("input s_axis_cartesian_tlast".into(), "s_axis_cartesian_tlast");
        }
    }
    if has_phase {
        add_in("input s_axis_phase_tvalid".into(), "s_axis_phase_tvalid");
        if blocking {
            add_out("output s_axis_phase_tready".into(), "s_axis_phase_tready");
        }
        add_in(format!("input [{}:0] s_axis_phase_tdata", phs_w - 1), "s_axis_phase_tdata");
        if has_phs_tlast {
            add_in("input s_axis_phase_tlast".into(), "s_axis_phase_tlast");
        }
    }
    add_out("output m_axis_dout_tvalid".into(), "m_axis_dout_tvalid");
    if blocking {
        add_in("input m_axis_dout_tready".into(), "m_axis_dout_tready");
    }
    add_out(format!("output [{}:0] m_axis_dout_tdata", dout_w - 1), "m_axis_dout_tdata");
    if has_tlast {
        add_out("output m_axis_dout_tlast".into(), "m_axis_dout_tlast");
    }

    let dw = iw.max(ow) + 4;
    let frac = (iw - 2).clamp(2, 20);
    let scale = (1u64 << frac) as f64;
    let is_hyp = matches!(func, 4 | 5 | 6);
    let is_vec = matches!(func, 1 | 3 | 5 | 6);

    let mut body = String::new();
    let _ = writeln!(body, "  reg signed [{}:0] ang_lut [0:{}];", dw - 1, iters - 1);
    let _ = writeln!(body, "  initial begin");
    for i in 0..iters {
        let ang = if is_hyp {
            let step = i + 1;
            2.0_f64.powi(-(step as i32)).atanh()
        } else {
            2.0_f64.powi(-(i as i32)).atan()
        };
        let q = (ang * scale).round() as i64;
        let _ = writeln!(body, "    ang_lut[{i}] = {dw}'sd{q};");
    }
    let _ = writeln!(body, "  end");

    let half_c = cart_w / 2;
    let x_in = if has_cart {
        if func == 6 {
            format!("s_axis_cartesian_tdata[{}:0] + {}'sd{}", iw - 1, dw, (0.25 * scale).round() as i64)
        } else {
            format!("s_axis_cartesian_tdata[{}:0]", iw - 1)
        }
    } else {
        format!("{dw}'sd{}", (1.0 * scale).round() as i64)
    };
    let y_in = if has_cart && cart_w >= 2 * iw {
        if func == 6 {
            format!("s_axis_cartesian_tdata[{}:0] - {}'sd{}", iw - 1, dw, (0.25 * scale).round() as i64)
        } else {
            format!("s_axis_cartesian_tdata[{}:{}]", half_c + iw - 1, half_c)
        }
    } else if has_cart && func == 6 {
        format!("s_axis_cartesian_tdata[{}:0] - {}'sd{}", iw - 1, dw, (0.25 * scale).round() as i64)
    } else {
        format!("{dw}'sd0")
    };
    let z_in = if has_phase {
        format!("s_axis_phase_tdata[{}:0]", iw - 1)
    } else {
        format!("{dw}'sd0")
    };

    let in_v = match (has_cart, has_phase) {
        (true, true) => "s_axis_cartesian_tvalid & s_axis_phase_tvalid",
        (true, false) => "s_axis_cartesian_tvalid",
        (false, true) => "s_axis_phase_tvalid",
        (false, false) => "1'b1",
    };
    let in_l = if has_cart_tlast {
        "s_axis_cartesian_tlast"
    } else if has_phs_tlast {
        "s_axis_phase_tlast"
    } else {
        "1'b0"
    };

    let en = if has_aclken { "aclken" } else { "1'b1" };
    let pipe_en = if blocking { format!("{en} & (~m_axis_dout_tvalid | m_axis_dout_tready)") } else { en.to_string() };
    if blocking {
        if has_cart {
            let _ = writeln!(body, "  assign s_axis_cartesian_tready = {pipe_en};");
        }
        if has_phase {
            let _ = writeln!(body, "  assign s_axis_phase_tready = {pipe_en};");
        }
    }

    let _ = writeln!(body, "  reg signed [{}:0] xp [0:{iters}];", dw - 1);
    let _ = writeln!(body, "  reg signed [{}:0] yp [0:{iters}];", dw - 1);
    let _ = writeln!(body, "  reg signed [{}:0] zp [0:{iters}];", dw - 1);
    let _ = writeln!(body, "  reg [{iters}:0] vp = 0, lp = 0;");
    let _ = writeln!(body, "  integer s;");
    let rst_cond = if has_aresetn { "!aresetn" } else { "1'b0" };
    let dir_cond = if is_vec { "yp[s] < 0" } else { "zp[s] >= 0" };
    let (x_op_pos, x_op_neg) = if is_hyp { ("+", "-") } else { ("-", "+") };

    let _ = writeln!(
        body,
        "  always @(posedge aclk) if ({rst_cond}) begin\n\
         \x20   vp <= 0; lp <= 0;\n\
         \x20 end else if ({pipe_en}) begin\n\
         \x20   vp[0] <= {in_v}; lp[0] <= {in_l};\n\
         \x20   xp[0] <= {x_in}; yp[0] <= {y_in}; zp[0] <= {z_in};\n\
         \x20   for (s = 0; s < {iters}; s = s + 1) begin\n\
         \x20     vp[s + 1] <= vp[s]; lp[s + 1] <= lp[s];\n\
         \x20     if ({dir_cond}) begin\n\
         \x20       xp[s + 1] <= xp[s] {x_op_pos} (yp[s] >>> {});\n\
         \x20       yp[s + 1] <= yp[s] + (xp[s] >>> {});\n\
         \x20       zp[s + 1] <= zp[s] - ang_lut[s];\n\
         \x20     end else begin\n\
         \x20       xp[s + 1] <= xp[s] {x_op_neg} (yp[s] >>> {});\n\
         \x20       yp[s + 1] <= yp[s] - (xp[s] >>> {});\n\
         \x20       zp[s + 1] <= zp[s] + ang_lut[s];\n\
         \x20     end\n\
         \x20   end\n\
         \x20 end",
        if is_hyp { "s + 1" } else { "s" },
        if is_hyp { "s + 1" } else { "s" },
        if is_hyp { "s + 1" } else { "s" },
        if is_hyp { "s + 1" } else { "s" },
    );

    let _ = writeln!(body, "  assign m_axis_dout_tvalid = vp[{iters}];");
    if has_tlast {
        let _ = writeln!(body, "  assign m_axis_dout_tlast = lp[{iters}];");
    }
    let half_d = dout_w / 2;
    let out_expr = match func {
        3 | 5 => format!("zp[{iters}][{}:0]", ow - 1),
        6 => format!("xp[{iters}][{}:0]", ow - 1),
        1 => {
            let p_x = if half_d > ow { format!("{{{{{} {{xp[{iters}][{}]}}}}, xp[{iters}][{}:0]}}", half_d - ow, ow - 1, ow - 1) } else { format!("xp[{iters}][{}:0]", ow - 1) };
            let p_z = if half_d > ow { format!("{{{{{} {{zp[{iters}][{}]}}}}, zp[{iters}][{}:0]}}", half_d - ow, ow - 1, ow - 1) } else { format!("zp[{iters}][{}:0]", ow - 1) };
            format!("{{{p_z}, {p_x}}}")
        }
        _ => {
            let p_x = if half_d > ow { format!("{{{{{} {{xp[{iters}][{}]}}}}, xp[{iters}][{}:0]}}", half_d - ow, ow - 1, ow - 1) } else { format!("xp[{iters}][{}:0]", ow - 1) };
            let p_y = if half_d > ow { format!("{{{{{} {{yp[{iters}][{}]}}}}, yp[{iters}][{}:0]}}", half_d - ow, ow - 1, ow - 1) } else { format!("yp[{iters}][{}:0]", ow - 1) };
            format!("{{{p_y}, {p_x}}}")
        }
    };
    if matches!(func, 3 | 5 | 6) && dout_w > ow {
        let _ = writeln!(body, "  assign m_axis_dout_tdata = {{{{{}{{1'b0}}}}, {out_expr}}};", dout_w - ow);
    } else {
        let _ = writeln!(body, "  assign m_axis_dout_tdata = {out_expr};");
    }
    let _ = scale_comp;

    Ok(Ip {
        module: name.to_string(),
        sv: format!("module {name} ({});\n{body}endmodule\n", ports.into_inner().join(", ")),
        inputs,
        outputs,
        note: String::new(),
    })
}
