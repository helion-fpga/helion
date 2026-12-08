// A buffered clock that is also read as data: gated onto a pad through a LUT.
module clk_as_data(input clk, input en, input d, output xclk, output reg q, output reg [3:0] n);
  wire c;
  BUFG u_bufg (.I(clk), .O(c));
  assign xclk = en ? c : 1'b0;
  always @(posedge c) begin
    q <= d;
    n <= n + 4'd1;
  end
endmodule
