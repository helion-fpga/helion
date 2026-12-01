// A design that genuinely congests while fitting on 130 pins: a 512-bit LFSR
// drives 200 accumulators, every accumulator bit folds into a registered
// checksum, and only the checksum is exposed. Nothing can be trimmed (every
// acc bit reaches q) and the LFSR has fanout 200 over a small area.
module hotspot (
    input  wire         clk,
    input  wire         rst,
    output wire [7:0]   q
);
    reg  [511:0] lfsr;
    reg  [31:0]  acc [0:199];
    integer i;

    always @(posedge clk) begin
        if (rst) lfsr <= 512'h1;
        else     lfsr <= {lfsr[510:0], lfsr[511] ^ lfsr[63] ^ lfsr[0]};
    end

    always @(posedge clk) begin
        for (i = 0; i < 200; i = i + 1)
            acc[i] <= acc[i] + lfsr[i*2 +: 8] + lfsr[((i*3) % 490) +: 12];
    end

    genvar g;
    wire [199:0] bits;
    generate for (g = 0; g < 200; g = g + 1) begin : o
        assign bits[g] = ^acc[g];
    end endgenerate

    reg [7:0] qr;
    always @(posedge clk) begin
        qr <= {^bits[199:175], ^bits[174:150], ^bits[149:125], ^bits[124:100],
               ^bits[99:75],  ^bits[74:50],   ^bits[49:25],   ^bits[24:0]};
    end
    assign q = qr;
endmodule
