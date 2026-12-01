// CMT control pins driven by logic (HELION_GAPS.md G57): an MMCM whose RST is
// the BTNC button, and a PLL with its feedback through a BUFG whose RST and
// PWRDWN come from a power-on timeline (logic, not tied). Vivado's own
// builds of these cases (tools/x7v/tests/cmt_sweep_gen.py sweep_ctl) set the
// pins' ZINV bits clear and leave the compensation word as for internal
// feedback on the PLL; tools/x7v/tests/cmt_ctl.py builds this design with
// zedbit and co-simulates the bitstream against this RTL.
//
// LEDs: LD0 MMCM locked, LD1 PLL locked, LD2..LD4 a counter on the MMCM's
// 50 MHz clock, LD5..LD7 a counter on the PLL's 40 MHz clock.
// Build: zedbit examples/zedboard_cmt_ctl.sv examples/zedboard_cmt_ctl.xdc out.bit zedboard_cmt_ctl
module zedboard_cmt_ctl (
    input  logic       clk,
    input  logic       rst,
    output logic [7:0] led
);
    logic cb;
    BUFG u_bin (.I(clk), .O(cb));

    // Power-on timeline on the input clock: the PLL is reset for 512 cycles
    // starting at 1024, then powered down for 512 starting at 2560.
    logic [11:0] t = '0;
    always_ff @(posedge cb) if (t != 12'hFFF) t <= t + 1'b1;
    logic pll_rst = 1'b0, pll_pd = 1'b0;
    always_ff @(posedge cb) begin
        pll_rst <= t[11:9] == 3'd2;
        pll_pd  <= t[11:9] == 3'd5;
    end

    logic m_fb, m_o0, m_lk, m_clk;
    MMCME2_ADV #(.BANDWIDTH("OPTIMIZED"), .CLKIN1_PERIOD(10.0), .DIVCLK_DIVIDE(1), .CLKFBOUT_MULT_F(10.0),
                 .CLKOUT0_DIVIDE_F(20.0))
        u_mmcm (.CLKIN1(cb), .CLKIN2(1'b0), .CLKINSEL(1'b1), .CLKFBIN(m_fb), .CLKFBOUT(m_fb), .CLKOUT0(m_o0),
                .LOCKED(m_lk), .RST(rst), .PWRDWN(1'b0), .DADDR(7'd0), .DCLK(1'b0), .DEN(1'b0), .DI(16'd0),
                .DWE(1'b0), .PSCLK(1'b0), .PSEN(1'b0), .PSINCDEC(1'b0));
    BUFG u_mclk (.I(m_o0), .O(m_clk));

    logic p_fb, p_fbg, p_o0, p_lk, p_clk;
    PLLE2_ADV #(.BANDWIDTH("OPTIMIZED"), .CLKIN1_PERIOD(10.0), .DIVCLK_DIVIDE(1), .CLKFBOUT_MULT(10),
                .CLKOUT0_DIVIDE(25))
        u_pll (.CLKIN1(cb), .CLKIN2(1'b0), .CLKINSEL(1'b1), .CLKFBIN(p_fbg), .CLKFBOUT(p_fb), .CLKOUT0(p_o0),
               .LOCKED(p_lk), .RST(pll_rst), .PWRDWN(pll_pd), .DADDR(7'd0), .DCLK(1'b0), .DEN(1'b0), .DI(16'd0),
               .DWE(1'b0));
    BUFG u_pfb (.I(p_fb), .O(p_fbg));
    BUFG u_pclk (.I(p_o0), .O(p_clk));

    logic [2:0] mc = '0, pc = '0;
    always_ff @(posedge m_clk) mc <= mc + 1'b1;
    always_ff @(posedge p_clk) pc <= pc + 1'b1;
    assign led = {pc, mc, p_lk, m_lk};
endmodule
