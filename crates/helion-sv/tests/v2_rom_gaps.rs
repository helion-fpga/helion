//! Guards for the ROM gaps found on a two-layer image classifier
//! (HELION_GAPS G95, G97, G98, G11): ROM contents must reach the netlist,
//! big pattern initializers must stay fast, and ROM shapes must stay on
//! primitives the back end can route. Also the scalar form G84: an
//! undriven signal with an initial value reads that constant instead of 0.

use helion_ir::{resolve, CellKind, Design};

fn synth(src: &str) -> Result<(Design, Vec<String>), String> {
    helion_sv::v2::set_hard(true);
    helion_sv::synth_sv_v2(src, "t.sv", None).map(|s| (s.design, s.warnings))
}

fn boxes(d: &Design) -> Vec<String> {
    d.cells
        .iter()
        .filter_map(|c| match c.kind {
            CellKind::BlackBox { module } => Some(resolve(module).to_string()),
            _ => None,
        })
        .collect()
}

fn tmp(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("helion_rom_gaps_{tag}_{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// G95: `$readmemh(FILE_NAME, mem)` with a string parameter loads the file.
#[test]
fn g95_readmemh_takes_a_string_parameter() {
    let dir = tmp("g95");
    let f = dir.join("w.mem");
    std::fs::write(&f, (0..2048).map(|i| format!("{:02x}\n", (i * 7) & 255)).collect::<String>()).unwrap();
    let (d, _) = synth(&format!(
        "module r #(parameter FILE_NAME = \"{}\") (input clk, input [10:0] a, output logic [7:0] q);
           logic [7:0] rom [0:2047];
           initial $readmemh(FILE_NAME, rom);
           always_ff @(posedge clk) q <= rom[a];
         endmodule",
        f.display()
    ))
    .unwrap();
    let init = d.cells.iter().find(|c| resolve(c.name) == "rom_bram0").and_then(|c| c.attrs.get("INIT_00")).unwrap().to_string();
    // bytes 0x00, 0x07, 0x0e, 0x15 ... LSB first
    assert!(init.ends_with("312A231C150E0700"), "{init}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// G95/G194: a `$readmem` file that is missing builds, as in Vivado, with a
/// warning that names the file and the memory left empty (it must never be
/// silent); a file with bad contents is still an error.
#[test]
fn g95_missing_readmem_file_warns_and_bad_contents_stop() {
    let rom = |file: &str| {
        format!(
            "module r (input clk, input [10:0] a, output logic [7:0] q);
               logic [7:0] rom [0:2047];
               initial $readmemh(\"{file}\", rom);
               always_ff @(posedge clk) q <= rom[a];
             endmodule"
        )
    };
    let (_, w) = synth(&rom("/nonexistent/helion_no_such.mem")).expect("a missing $readmemh file must build");
    assert!(w.iter().any(|x| x.contains("helion_no_such.mem") && x.contains("'rom'") && x.contains("ALL ZERO")), "{w:?}");
    let dir = tmp("badmem");
    let f = dir.join("bad.mem");
    std::fs::write(&f, "00 0g 01\n").unwrap();
    let e = synth(&rom(&f.display().to_string())).err().expect("bad $readmemh contents must stop the build");
    assert!(e.contains("$readmem"), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// G98: a 10 x 32 ROM (too small for block RAM) keeps its `$readmemh`
/// contents instead of reading 0.
#[test]
fn g98_small_readmemh_rom_keeps_its_contents() {
    let dir = tmp("g98");
    let f = dir.join("b2.mem");
    std::fs::write(&f, (0..10).map(|i| format!("{:08x}\n", 0x1000_0001u32 * (i + 1))).collect::<String>()).unwrap();
    let (d, w) = synth(&format!(
        "module r (input clk, input [3:0] a, output logic [31:0] q);\n           logic [31:0] b2_mem [0:9];\n           initial $readmemh(\"{}\", b2_mem);\n           always_ff @(posedge clk) q <= b2_mem[a];\n         endmodule",
        f.display()
    ))
    .unwrap();
    assert!(!w.iter().any(|x| x.contains("never driven")), "{w:?}");
    let luts = d.cells.iter().filter(|c| matches!(c.kind, CellKind::Lut6 { .. })).count();
    assert!(luts > 0, "the ROM is logic, not constant 0");
    let _ = std::fs::remove_dir_all(&dir);
}

/// G84: an initialized, undriven scalar reads its initial value:
/// `logic [6:0] bx = 7'd60;` reads 60, not 0.
#[test]
fn g84_initialized_undriven_scalar_reads_its_initial_value() {
    let (d, w) = synth(
        "module t(output logic [6:0] y);\n           logic [6:0] bx = 7'd60;\n           assign y = bx;\n         endmodule",
    )
    .unwrap();
    assert!(!w.iter().any(|x| x.contains("never driven")), "{w:?}");
    // Each output bit lands on the constant net for its bit of 60 (0b0111100).
    let pins = d.pin_index();
    let mut seen = 0;
    for c in &d.cells {
        if !matches!(c.kind, CellKind::IobOut) {
            continue;
        }
        let port = c.attrs.get("PORT").expect("PORT").to_string();
        if port != "y" {
            continue;
        }
        let bit: u32 = c.attrs.get("BIT").expect("BIT").parse().unwrap();
        let net = pins
            .net_on(resolve(c.name), "I")
            .map(|n| resolve(n).to_string())
            .expect("pad source");
        let want = if (60 >> bit) & 1 == 1 { "const1" } else { "const0" };
        assert_eq!(net, want, "y[{bit}] reads the wrong constant");
        seen += 1;
    }
    assert_eq!(seen, 7, "expected 7 output bits");
}

/// G97: a 50,176-entry `'{...}` initializer (what the VHDL front end emits
/// for a weight ROM) elaborates in linear time. Merging constants
/// pairwise took 9 s and 3 GB at 16,384 entries.
#[test]
fn g97_big_pattern_initializer_is_fast() {
    let items: Vec<String> = (0..50176).map(|i| format!("8'h{:02x}", (i * 7) & 255)).collect();
    let src = format!(
        "module r (input clk, input [15:0] a, output logic [7:0] q);
           logic [7:0] rom [0:50175] = '{{{}}};
           always_ff @(posedge clk) if (a < 50176) q <= rom[a];
         endmodule",
        items.join(", ")
    );
    let t = std::time::Instant::now();
    let (d, _) = synth(&src).unwrap();
    assert!(t.elapsed().as_secs() < 20, "took {:?}", t.elapsed());
    assert_eq!(boxes(&d).iter().filter(|m| *m == "RAMB18E1").count(), 25);
}

/// A ROM read whose address goes through a wire (`assign a10 = a_q[9:0]`)
/// is block RAM, like one read through the register itself.
#[test]
fn rom_read_through_a_wire_address_is_block_ram() {
    let items: Vec<String> = (0..640).map(|i| format!("8'h{:02x}", (i * 5) & 255)).collect();
    let (d, w) = synth(&format!(
        "module r (input clk, input inc, output logic [7:0] q);
           logic [15:0] a = 0;
           logic [7:0] rom [0:639] = '{{{}}};
           wire [9:0] a10 = a[9:0];
           wire [7:0] t = rom[a10];
           always_ff @(posedge clk) a <= inc ? a + 1 : a;
           always_ff @(posedge clk) q <= (a10 < 640) ? t : q;
         endmodule",
        items.join(", ")
    ))
    .unwrap();
    assert_eq!(boxes(&d), vec!["RAMB18E1".to_string()], "{w:?}");
}

/// G11: a 64 x 32 ROM costs the same as two RAMB18
/// or one RAMB36; it must take the RAMB18s, since the router does not wire
/// RAMB36E1 yet.
#[test]
fn g11_tie_between_ramb18_and_ramb36_takes_ramb18() {
    let items: Vec<String> = (0..64).map(|i| format!("32'h{:08x}", 0x0101_0101u32.wrapping_mul(i + 1))).collect();
    let (d, _) = synth(&format!(
        "module r (input clk, input [5:0] a, output logic [31:0] q);
           logic [31:0] rom [0:63] = '{{{}}};
           always_ff @(posedge clk) q <= rom[a];
         endmodule",
        items.join(", ")
    ))
    .unwrap();
    assert_eq!(boxes(&d), vec!["RAMB18E1".to_string(), "RAMB18E1".to_string()]);
}

/// Web corpus (G188): sources Vivado reads without complaint. A comment in
/// Latin-1 or GBK is not UTF-8; a header and a `$readmemh` file live in a
/// directory the project lists (`HELION_INCDIRS`, Vivado's `include_dirs`).
#[test]
fn corpus_sources_read_as_vivado_reads_them() {
    let dir = tmp("corpus");
    let inc = dir.join("headers");
    std::fs::create_dir_all(&inc).unwrap();
    std::fs::write(inc.join("w.vh"), "`define W 8\n").unwrap();
    std::fs::write(inc.join("there.mem"), (0..16).map(|i| format!("{:02x}\n", i * 3 + 1)).collect::<String>()).unwrap();
    let top = dir.join("t.v");
    let mut src = b"// caf\xe9 \xd6\xd0\xce\xc4\n".to_vec();
    src.extend_from_slice(
        b"`include \"w.vh\"\nmodule t(input clk, input [3:0] a, output reg [`W-1:0] q);\n  reg [`W-1:0] rom [0:15];\n  initial $readmemh(\"there.mem\", rom);\n  always @(posedge clk) q <= rom[a];\nendmodule\n",
    );
    std::fs::write(&top, src).unwrap();
    helion_sv::v2::set_hard(true);
    let text = helion_sv::read_source(&top).unwrap();
    let s = helion_sv::v2::synth(&[(top.display().to_string(), text)], Some("t"), &[], vec![inc.clone()]).unwrap();
    assert!(s.design.cells.iter().any(|c| matches!(c.kind, CellKind::Lut6 { .. })), "the ROM holds the file's contents, not zeros");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Web corpus: one `integer i` drives the `for` loops of a clocked and a
/// combinational block (9 of 303 designs). Vivado builds that; a signal
/// two blocks really assign is still refused.
#[test]
fn a_loop_integer_shared_by_two_blocks_is_not_two_drivers() {
    let src = |extra: &str| {
        format!(
            "module m (input clk, input [7:0] d, output reg [7:0] q, output reg [3:0] n);
               integer i;
               always @(posedge clk) for (i = 0; i < 8; i = i + 1) q[i] <= d[7 - i];
               always @* begin
                 n = 0;
                 for (i = 0; i < 8; i = i + 1) n = n + d[i];
                 {extra}
               end
             endmodule"
        )
    };
    synth(&src("")).expect("a shared loop integer must build");
    let e = synth(&src("q = d;")).err().expect("two blocks assigning q must be refused");
    assert!(e.contains("more than one driver"), "{e}");
}

/// Web corpus: a name that appears only in port connections is an implicit
/// 1-bit wire in Verilog (Vivado warns and builds). Here it carries bit 0
/// from one instance to the next.
#[test]
fn a_name_first_met_in_a_port_connection_is_a_one_bit_wire() {
    let (d, w) = synth(
        "module src (input [3:0] a, output [3:0] y); assign y = a; endmodule
         module dst (input [3:0] a, output [3:0] y); assign y = a; endmodule
         module m (input [3:0] a, output [3:0] y);
           src s (.a(a), .y(link));
           dst t (.a(link), .y(y));
         endmodule",
    )
    .expect("an implicit net must build");
    assert!(w.iter().any(|x| x.contains("'link' is not declared")), "{w:?}");
    // y[0] follows a[0]; y[3:1] read the 1-bit wire zero-extended.
    assert!(d.ports.iter().any(|p| resolve(p.name) == "y_0" || resolve(p.name) == "y"), "{:?}", d.ports.iter().map(|p| resolve(p.name)).collect::<Vec<_>>());
}

/// Web corpus: `assign x = ...` with `x` never declared is a 1-bit wire too,
/// and a parameter may be used above the line that declares it.
#[test]
fn an_assign_target_is_an_implicit_wire_and_a_parameter_may_come_late() {
    let (_, w) = synth(
        "module m (input clk, a, b, output reg [1:0] y);
           reg [1:0] state = IDLE;
           parameter IDLE = 2'b10;
           assign both = a & b;
           always @(posedge clk) begin state <= both ? IDLE : state + 2'd1; y <= state; end
         endmodule",
    )
    .expect("an implicit assign target and a late parameter must build");
    assert!(w.iter().any(|x| x.contains("'both' is not declared")), "{w:?}");
    // A name that is declared nowhere is still an error.
    assert!(synth("module m (output [1:0] y); reg [1:0] s = NOPE; assign y = s; endmodule").is_err());
}

/// Web corpus (HLS AXI-lite adapters, through the VHDL translator): an
/// 8 x 32 RAM with byte enables written from two processes. It is far
/// under the block RAM size rule, but two write ports exist nowhere else,
/// and as flops the two processes would be two drivers. Vivado builds a
/// true dual-port block RAM.
#[test]
fn a_small_ram_with_two_write_ports_is_block_ram() {
    let lanes = |we: &str, a: &str, d: &str| (0..4).map(|i| format!("if ({we}[{i}]) mem[{a}][{} +: 8] <= {d}[{} +: 8];", i * 8, i * 8)).collect::<String>();
    let (d, _) = synth(&format!(
        "module m (input clk, input [3:0] we0, we1, input [2:0] a0, a1, input [31:0] d0, d1, output reg [31:0] q0, q1);
           reg [31:0] mem [0:7];
           always_ff @(posedge clk) begin {} end
           always_ff @(posedge clk) begin {} end
           always_ff @(posedge clk) q0 <= mem[a0];
           always_ff @(posedge clk) q1 <= mem[a1];
         endmodule",
        lanes("we0", "a0", "d0"),
        lanes("we1", "a1", "d1")
    ))
    .expect("a two-write-port RAM must build");
    assert!(!boxes(&d).is_empty(), "no block RAM cell: {:?}", d.cells.iter().map(|c| &c.kind).collect::<Vec<_>>());
    // The HLS form: each port has a chip enable that gates its read and,
    // through a wire, its writes. The read still shares the write's port.
    let port = |k: u8| {
        let w: String = (0..4).map(|i| format!("if (w{k}[{i}]) mem[a{k}][{} +: 8] <= d{k}[{} +: 8];", i * 8, i * 8)).collect();
        format!("wire [3:0] w{k} = {{4{{ce{k}}}}} & we{k}; always_ff @(posedge clk) begin {w} end always_ff @(posedge clk) q{k} <= ce{k} ? mem[a{k}] : q{k};")
    };
    let (d, _) = synth(&format!(
        "module m (input clk, ce0, ce1, input [3:0] we0, we1, input [2:0] a0, a1, input [31:0] d0, d1, output reg [31:0] q0, q1);
           reg [31:0] mem [0:7]; {} {}
         endmodule",
        port(0),
        port(1)
    ))
    .expect("the HLS two-port RAM must build");
    assert!(!boxes(&d).is_empty(), "no block RAM cell for the HLS form");
    // The enable is an OR with an AND term and the write needs both halves
    // of that term (the HLS AXI-lite adapter): the write still implies it.
    let (d, _) = synth(
        "module m (input clk, rd, wr, v, r, input [3:0] s, input [2:0] ra, wa, input [31:0] d0, output reg [31:0] q);
           reg [31:0] mem [0:7];
           wire [2:0] a = rd ? ra : wa;
           wire ce = rd | (wr & v);
           wire [3:0] be = (wr & (v & r)) ? s : 4'd0;
           always_ff @(posedge clk) begin
             if (be[0]) mem[a][0 +: 8] <= d0[0 +: 8];
             if (be[1]) mem[a][8 +: 8] <= d0[8 +: 8];
             if (be[2]) mem[a][16 +: 8] <= d0[16 +: 8];
             if (be[3]) mem[a][24 +: 8] <= d0[24 +: 8];
           end
           always_ff @(posedge clk) q <= ce ? mem[a] : q;
           reg [31:0] p; always_ff @(posedge clk) begin if (s[0] & r) mem[ra ^ wa] <= d0; p <= mem[ra ^ wa]; end
         endmodule",
    )
    .expect("a write that needs both halves of an enable term must share the port");
    assert!(!boxes(&d).is_empty(), "no block RAM cell when the enable has an AND term");
    // A write that can happen while the read is off cannot share its port:
    // three ports, no block RAM. The two processes are the two write ports
    // of a memory built from flops.
    let (d, _) = synth(
        "module m (input clk, ce, input [3:0] we0, we1, input [2:0] a0, a1, input [31:0] d0, d1, output reg [31:0] q0, q1);
           reg [31:0] mem [0:7];
           always_ff @(posedge clk) if (we0[0]) mem[a0] <= d0;
           always_ff @(posedge clk) if (we1[0]) mem[a1] <= d1;
           always_ff @(posedge clk) q0 <= ce ? mem[a0] : q0;
           always_ff @(posedge clk) q1 <= ce ? mem[a1] : q1;
         endmodule",
    )
    .expect("two write ports in flops");
    assert!(boxes(&d).is_empty(), "an ungated write must not ride a gated read's port");
}

/// Web corpus (an HLS FIFO through the VHDL translator, 50,000 flops in
/// one design): the read register loads the memory through named wires,
/// `wire t = mem[a]; wire u = en ? t : q; q <= reset ? 0 : u`. That is the
/// block RAM's output register with its enable and reset, as when written
/// in one statement.
#[test]
fn a_registered_read_through_wires_is_block_ram() {
    let (d, _) = synth(
        "module m (input clk, reset, we, rden, input [9:0] waddr, raddr, input [31:0] din, output [31:0] dout);
           reg [31:0] mem [0:1022];
           reg [31:0] q = 0;
           reg [9:0] ar = 0;
           wire [31:0] u;
           wire [31:0] t = mem[ar];
           assign u = rden ? t : q;
           assign dout = q;
           always_ff @(posedge clk) q <= reset ? 32'h0 : u;
           always_ff @(posedge clk) ar <= raddr;
           always_ff @(posedge clk) if (we) mem[waddr] <= din;
         endmodule",
    )
    .expect("the FIFO memory must build");
    assert!(!boxes(&d).is_empty(), "no block RAM cell: {:?}", d.cells.iter().map(|c| &c.kind).collect::<Vec<_>>());
    assert!(d.cells.iter().filter(|c| matches!(c.kind, CellKind::Hff)).count() <= 10, "only the address register is flops");
}

/// A memory written in one module and read in another through array ports
/// is one array, so it is a RAM (Vivado builds it so); in flops it was
/// 4,096 of them.
#[test]
fn a_memory_passed_through_array_ports_is_a_ram() {
    let (d, _) = synth(
        "module wr (input clk, we, input [7:0] a, input [15:0] d, output reg [15:0] data_out [0:255]);
           always @(posedge clk) if (we) data_out[a] <= d;
         endmodule
         module rd (input clk, input [7:0] a, input wire [15:0] data_in [0:255], output reg [15:0] q);
           always @(posedge clk) q <= data_in[a];
         endmodule
         module m (input clk, we, input [7:0] wa, ra, input [15:0] din, output [15:0] dout);
           wire [15:0] mem [0:255];
           wr w (.clk(clk), .we(we), .a(wa), .d(din), .data_out(mem));
           rd r (.clk(clk), .a(ra), .data_in(mem), .q(dout));
         endmodule",
    )
    .expect("builds");
    assert!(!boxes(&d).is_empty(), "no block RAM cell");
    assert!(d.cells.iter().filter(|c| matches!(c.kind, CellKind::Hff)).count() <= 16, "the memory is not in flops");
}

/// An array written in one module and read at every index at once in its
/// parent is a set of registers (Vivado keeps flops): as a LUT RAM it is
/// one copy of the RAM per element read.
#[test]
fn an_array_read_at_every_index_at_once_stays_in_registers() {
    let (d, _) = synth(
        "module wr (input clk, we, input [6:0] a, input [7:0] d, output reg [7:0] data_out [0:127]);
           always @(posedge clk) if (we) data_out[a] <= d;
         endmodule
         module m (input clk, we, input [6:0] wa, input [7:0] din, output [1023:0] flat);
           wire [7:0] mem [0:127];
           wr w (.clk(clk), .we(we), .a(wa), .d(din), .data_out(mem));
           genvar g;
           generate for (g = 0; g < 128; g = g + 1) begin : f assign flat[8*g +: 8] = mem[g]; end endgenerate
         endmodule",
    )
    .expect("builds");
    assert!(boxes(&d).is_empty(), "built as RAM cells: {:?}", boxes(&d).len());
    assert_eq!(d.cells.iter().filter(|c| matches!(c.kind, CellKind::Hff)).count(), 1024);
}
