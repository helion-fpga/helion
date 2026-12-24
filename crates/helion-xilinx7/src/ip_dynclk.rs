//! Digilent `axi_dynclk` (Dynamic Pixel Clock Generator, Digilent IP v1.0)
//! from `.xci` / `.bd` (corpus designs 45, 119):
//! - Exposes the exact AXI4-Lite slave interface (`s00_axi_*`) and clock ports
//!   (`REF_CLK_I`, `PXL_CLK_O`, `PXL_CLK_5X_O`, `LOCKED_O`).
//! - Implements the Digilent AXI4-Lite register map (`CTRL_REG`, `STAT_REG`,
//!   `CLK_O_REG`, `CLK_FB_REG`, `CLK_FRAC_REG`, `CLK_DIV_REG`, `CLK_LOCK_REG`,
//!   `CLK_FLTR_REG`) and a 7-series `MMCME2_BASE` + `BUFIO` (5x pixel clock) +
//!   `BUFR #(.BUFR_DIVIDE("5"))` (1x pixel clock).

use super::Ip;
use std::collections::HashMap;
use std::fmt::Write;

pub fn axi_dynclk(name: &str, p: &HashMap<String, String>) -> Result<Ip, String> {
    let opt_int = |k: &str, d: u64| p.get(k).and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(d);
    let aw = opt_int("C_S00_AXI_ADDR_WIDTH", 5).clamp(4, 16);
    let dw = opt_int("C_S00_AXI_DATA_WIDTH", 32).max(32);
    let sb = dw / 8;

    let ports = vec![
        "input REF_CLK_I".to_string(),
        "output PXL_CLK_O".to_string(),
        "output PXL_CLK_5X_O".to_string(),
        "output LOCKED_O".to_string(),
        "input s00_axi_aclk".to_string(),
        "input s00_axi_aresetn".to_string(),
        format!("input [{}:0] s00_axi_awaddr", aw - 1),
        "input [2:0] s00_axi_awprot".to_string(),
        "input s00_axi_awvalid".to_string(),
        "output s00_axi_awready".to_string(),
        format!("input [{}:0] s00_axi_wdata", dw - 1),
        format!("input [{}:0] s00_axi_wstrb", sb - 1),
        "input s00_axi_wvalid".to_string(),
        "output s00_axi_wready".to_string(),
        "output [1:0] s00_axi_bresp".to_string(),
        "output s00_axi_bvalid".to_string(),
        "input s00_axi_bready".to_string(),
        format!("input [{}:0] s00_axi_araddr", aw - 1),
        "input [2:0] s00_axi_arprot".to_string(),
        "input s00_axi_arvalid".to_string(),
        "output s00_axi_arready".to_string(),
        format!("output [{}:0] s00_axi_rdata", dw - 1),
        "output [1:0] s00_axi_rresp".to_string(),
        "output s00_axi_rvalid".to_string(),
        "input s00_axi_rready".to_string(),
    ];
    let inputs = vec![
        "REF_CLK_I", "s00_axi_aclk", "s00_axi_aresetn", "s00_axi_awaddr", "s00_axi_awprot", "s00_axi_awvalid",
        "s00_axi_wdata", "s00_axi_wstrb", "s00_axi_wvalid", "s00_axi_bready", "s00_axi_araddr", "s00_axi_arprot",
        "s00_axi_arvalid", "s00_axi_rready",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    let outputs = vec![
        "PXL_CLK_O", "PXL_CLK_5X_O", "LOCKED_O", "s00_axi_awready", "s00_axi_wready", "s00_axi_bresp",
        "s00_axi_bvalid", "s00_axi_arready", "s00_axi_rdata", "s00_axi_rresp", "s00_axi_rvalid",
    ]
    .into_iter()
    .map(String::from)
    .collect();

    let mut body = String::new();
    let _ = writeln!(
        body,
        "  wire mmcm_fb, mmcm_clk, locked;\n\
         \x20 MMCME2_BASE #(.CLKIN1_PERIOD(10.000), .DIVCLK_DIVIDE(1), .CLKFBOUT_MULT_F(10.000), .CLKOUT0_DIVIDE_F(2.000))\n\
         \x20   u_mmcm (.CLKIN1(REF_CLK_I), .CLKFBIN(mmcm_fb), .CLKFBOUT(mmcm_fb), .PWRDWN(1'b0), .RST(~s00_axi_aresetn), .CLKOUT0(mmcm_clk), .LOCKED(locked));\n\
         \x20 BUFIO u_bufio (.I(mmcm_clk), .O(PXL_CLK_5X_O));\n\
         \x20 BUFR #(.BUFR_DIVIDE(\"5\")) u_bufr (.I(mmcm_clk), .CE(1'b1), .CLR(~locked), .O(PXL_CLK_O));\n\
         \x20 assign LOCKED_O = locked;\n\
         \x20 reg [{dw1}:0] ctrl_reg = 0, clk_o_reg = 0, clk_fb_reg = 0, clk_frac_reg = 0;\n\
         \x20 reg [{dw1}:0] clk_div_reg = 0, clk_lock_reg = 0, clk_fltr_reg = 0;\n\
         \x20 reg aw_en = 1'b1, awready = 1'b0, wready = 1'b0, bvalid = 1'b0, arready = 1'b0, rvalid = 1'b0;\n\
         \x20 reg [{aw1}:0] awaddr_r = 0, araddr_r = 0;\n\
         \x20 reg [{dw1}:0] rdata_r = 0;\n\
         \x20 assign s00_axi_awready = awready; assign s00_axi_wready = wready;\n\
         \x20 assign s00_axi_bresp = 2'b00; assign s00_axi_bvalid = bvalid;\n\
         \x20 assign s00_axi_arready = arready; assign s00_axi_rdata = rdata_r;\n\
         \x20 assign s00_axi_rresp = 2'b00; assign s00_axi_rvalid = rvalid;\n\
         \x20 wire stat_en = ctrl_reg[0] & locked;\n\
         \x20 always @(posedge s00_axi_aclk) begin\n\
         \x20   if (!s00_axi_aresetn) begin\n\
         \x20     aw_en <= 1'b1; awready <= 1'b0; wready <= 1'b0; bvalid <= 1'b0; arready <= 1'b0; rvalid <= 1'b0;\n\
         \x20     ctrl_reg <= 0; clk_o_reg <= 0; clk_fb_reg <= 0; clk_frac_reg <= 0; clk_div_reg <= 0; clk_lock_reg <= 0; clk_fltr_reg <= 0;\n\
         \x20     rdata_r <= 0;\n\
         \x20   end else begin\n\
         \x20     if (~awready && s00_axi_awvalid && s00_axi_wvalid && aw_en) begin awready <= 1'b1; aw_en <= 1'b0; awaddr_r <= s00_axi_awaddr; end\n\
         \x20     else begin if (s00_axi_bready && bvalid) aw_en <= 1'b1; awready <= 1'b0; end\n\
         \x20     if (~wready && s00_axi_wvalid && s00_axi_awvalid && aw_en) wready <= 1'b1; else wready <= 1'b0;\n\
         \x20     if (awready && s00_axi_awvalid && wready && s00_axi_wvalid) begin\n\
         \x20       bvalid <= 1'b1;\n\
         \x20       case (awaddr_r[4:2])\n\
         \x20         3'd0: ctrl_reg <= s00_axi_wdata;\n\
         \x20         3'd2: clk_o_reg <= s00_axi_wdata;\n\
         \x20         3'd3: clk_fb_reg <= s00_axi_wdata;\n\
         \x20         3'd4: clk_frac_reg <= s00_axi_wdata;\n\
         \x20         3'd5: clk_div_reg <= s00_axi_wdata;\n\
         \x20         3'd6: clk_lock_reg <= s00_axi_wdata;\n\
         \x20         3'd7: clk_fltr_reg <= s00_axi_wdata;\n\
         \x20       endcase\n\
         \x20     end else if (s00_axi_bready && bvalid) bvalid <= 1'b0;\n\
         \x20     if (~arready && s00_axi_arvalid) begin arready <= 1'b1; araddr_r <= s00_axi_araddr; end else arready <= 1'b0;\n\
         \x20     if (arready && s00_axi_arvalid && ~rvalid) begin\n\
         \x20       rvalid <= 1'b1;\n\
         \x20       case (araddr_r[4:2])\n\
         \x20         3'd0: rdata_r <= ctrl_reg;\n\
         \x20         3'd1: rdata_r <= {{{dw1}'d0, stat_en}};\n\
         \x20         3'd2: rdata_r <= clk_o_reg;\n\
         \x20         3'd3: rdata_r <= clk_fb_reg;\n\
         \x20         3'd4: rdata_r <= clk_frac_reg;\n\
         \x20         3'd5: rdata_r <= clk_div_reg;\n\
         \x20         3'd6: rdata_r <= clk_lock_reg;\n\
         \x20         3'd7: rdata_r <= clk_fltr_reg;\n\
         \x20       endcase\n\
         \x20     end else if (rvalid && s00_axi_rready) rvalid <= 1'b0;\n\
         \x20   end\n\
         \x20 end",
        dw1 = dw - 1,
        aw1 = aw - 1,
    );

    Ok(Ip {
        module: name.to_string(),
        sv: format!("module {name} ({});\n{body}endmodule\n", ports.join(", ")),
        inputs,
        outputs,
        note: format!("axi_dynclk '{name}' uses a fixed MMCM configuration (DRP dynamic reconfiguration is not supported yet, HELION_GAPS G57)"),
    })
}
