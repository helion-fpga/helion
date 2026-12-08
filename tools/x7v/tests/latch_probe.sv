// G190: a latch inferred from an unassigned path, with its gate and its data
// changing on different clock edges (phase 0 shuts the gate, phase 1 changes
// the data, phase 2 may open it), so no simulator race decides the result.
module latch_probe (input wire clk, input wire [7:0] sw, input wire [2:0] btn, output wire [7:0] led);
  reg [1:0] ph = 2'd0;
  reg en = 1'b0;
  reg [1:0] sel = 2'd0;
  reg [3:0] a = 4'd0, b = 4'd0;
  reg [3:0] l = 4'd5;
  reg [3:0] r = 4'd0;
  always @(posedge clk) begin
    ph <= (ph == 2'd2) ? 2'd0 : ph + 2'd1;
    case (ph)
      2'd0: en <= 1'b0;
      2'd1: begin a <= sw[3:0]; b <= sw[7:4]; sel <= btn[2:1]; end
      default: en <= btn[0];
    endcase
    r <= l + 4'd1;
  end
  always @(*) begin
    if (en) case (sel)
      2'd0: l = a;
      2'd1: l = b;
      2'd2: l = a ^ b;
    endcase
  end
  assign led = {r, l};
endmodule
