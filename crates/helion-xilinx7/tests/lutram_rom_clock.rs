//! A ROM too many-ported for block RAM lands in LUT RAM with its write
//! clock tied off. That tie must not become a clock of its own: the
//! ZedBoard plasma demo's SINE ROM (six reads) made `cc3_s9_bufg`, a
//! clock with no period, and timing refused the build.

use helion_xilinx7::{pack, xdc_flow};

#[test]
fn rom_in_lut_ram_takes_the_logic_clock() {
    let src = "module rom6(input clk, input [7:0] a, output logic [7:0] led);
  reg [8:0] m [0:255];
  initial for (int i = 0; i < 256; i++) m[i] = (i * 37) & 9'h1ff;
  logic [7:0] r1, r2, r3, r4, r11;
  logic [8:0] q1, q2, q3, q4, q5, q6;
  wire [8:0] t5 = m[r11];
  wire [7:0] c = r11 + 8'd64;
  wire [8:0] t6 = m[c];
  always_ff @(posedge clk) begin
    r1 <= a; r2 <= a + 1; r3 <= a ^ 8'h55; r4 <= ~a; r11 <= r1 + r2;
    q1 <= m[r1]; q2 <= m[r2]; q3 <= m[r3]; q4 <= m[r4]; q5 <= t5; q6 <= t6;
    led <= q1[7:0] ^ q2[7:0] ^ q3[8:1] ^ q4[7:0] ^ q5[7:0] ^ q6[8:1];
  end
endmodule
";
    let p = std::env::temp_dir().join(format!("helion_rom6_{}.sv", std::process::id()));
    std::fs::write(&p, src).unwrap();
    let (d, _, _) = xdc_flow::synth(p.to_str().unwrap(), Some("rom6"), "v2", &mut |_| {}).expect("synth");
    let _ = std::fs::remove_file(&p);
    let packed = pack::pack(&d).expect("pack");
    assert!(!packed.lutrams.is_empty(), "the six-read ROM is LUT RAM");
    assert_eq!(packed.bufgs.len(), 1, "one clock: {:?}", packed.bufgs.iter().map(|b| &b.in_net).collect::<Vec<_>>());
    let clk = &packed.bufgs[0].out_net;
    assert!(packed.lutrams.iter().all(|r| &r.clk == clk), "every LUT RAM clocks from {clk}");
}
