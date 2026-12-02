//! Hard blocks from the v2 front end (`helion_sv::v2::set_hard`): memories
//! become RAMB18E1 / RAMB36E1 cells and device primitives pass through.
//! Behaviour is checked against the RTL by `tools/svcheck` (corpus
//! `tools/svcheck/tests_hard`); these tests pin the netlist shape.

use helion_ir::{resolve, CellKind, Design};

fn synth(src: &str) -> (Design, Vec<String>) {
    helion_sv::v2::set_hard(true);
    let s = helion_sv::synth_sv_v2(src, "t.sv", None).unwrap();
    (s.design, s.warnings)
}

fn boxes(d: &Design) -> Vec<(String, String)> {
    d.cells
        .iter()
        .filter_map(|c| match c.kind {
            CellKind::BlackBox { module } => Some((resolve(c.name).to_string(), resolve(module).to_string())),
            _ => None,
        })
        .collect()
}

fn attr<'a>(d: &'a Design, cell: &str, k: &str) -> Option<&'a str> {
    d.cells.iter().find(|c| resolve(c.name) == cell)?.attrs.get(k)
}

fn net(d: &Design, cell: &str, pin: &str) -> Option<String> {
    d.pin_index().net_on(cell, pin).map(|n| resolve(n).to_string())
}

#[test]
fn single_port_ram_is_one_ramb18() {
    let (d, _) = synth(
        "module sp (input clk, input we, input [9:0] a, input [7:0] di, output reg [7:0] q);
           reg [7:0] mem [0:1023];
           always @(posedge clk) begin if (we) mem[a] <= di; q <= mem[a]; end
         endmodule",
    );
    assert_eq!(boxes(&d), vec![("mem_bram0".to_string(), "RAMB18E1".to_string())]);
    assert!(!d.cells.iter().any(|c| matches!(c.kind, CellKind::Hff)), "no flops: the RAM's output latch is q");
    assert_eq!(attr(&d, "mem_bram0", "READ_WIDTH_A"), Some("9"));
    assert_eq!(attr(&d, "mem_bram0", "WRITE_MODE_A"), Some("READ_FIRST"));
    // 1K x 9: word address on pins 3..12, the data straight from the ports.
    assert_eq!(net(&d, "mem_bram0", "ADDRARDADDR3").as_deref(), Some("a_0"));
    assert_eq!(net(&d, "mem_bram0", "ADDRARDADDR12").as_deref(), Some("a_9"));
    assert_eq!(net(&d, "mem_bram0", "DIADI7").as_deref(), Some("di_7"));
    assert_eq!(net(&d, "mem_bram0", "WEA0").as_deref(), Some("we"));
    assert_eq!(net(&d, "mem_bram0", "CLKARDCLK").as_deref(), Some("clk"));
    assert!(net(&d, "mem_bram0", "DOADO0").is_some());
}

#[test]
fn contents_from_initial_loop_and_readmemh() {
    let dir = std::env::temp_dir().join(format!("helion_v2_hard_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let hex = dir.join("rom.hex");
    std::fs::write(&hex, "// comment\n12 34\n@4 ab\n").unwrap();
    let (d, _) = synth(&format!(
        "module r (input clk, input [10:0] a, output [7:0] q, output [7:0] p);
           logic [7:0] rom [0:2047];
           logic [7:0] ram [0:2047];
           logic [10:0] a_q;
           initial $readmemh(\"{}\", rom);
           initial for (int i = 0; i < 2048; i++) ram[i] = 8'(i + 1);
           always_ff @(posedge clk) a_q <= a;
           assign q = rom[a_q];
           assign p = ram[a_q];
         endmodule",
        hex.display()
    ));
    let b = boxes(&d);
    assert_eq!(b.len(), 2, "{b:?}");
    // rom: bytes 0x12, 0x34 at 0 and 1, 0xab at 4; INIT_00 is LSB first.
    let r0 = attr(&d, "rom_bram0", "INIT_00").unwrap();
    assert!(r0.starts_with("256'h") && r0.ends_with("000000AB00003412"), "{r0}");
    // ram[i] = i + 1: first word 0x01, then 0x02 ...
    assert!(attr(&d, "ram_bram0", "INIT_00").unwrap().ends_with("0807060504030201"));
    // The output latch powers up showing element 0, as the RTL does.
    assert_eq!(attr(&d, "rom_bram0", "INIT_A"), Some("18'h00012"));
    assert_eq!(attr(&d, "rom_bram0", "WRITE_MODE_A"), Some("READ_FIRST"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn deep_memory_splits_into_rows_with_a_select_register() {
    let (d, _) = synth(
        "module deep (input clk, input en, input we, input [15:0] wa, input [15:0] ra, input [3:0] wd, output logic [3:0] q);
           logic [3:0] mem [0:65535];
           always_ff @(posedge clk) begin if (we) mem[wa] <= wd; if (en) q <= mem[ra]; end
         endmodule",
    );
    // 16 rows of RAMB18 rather than 8 of RAMB36: equal cost, and the router
    // does not wire RAMB36E1 yet (G11). Checked on the board flow: a 64K x 4
    // memory with the row bits changing every cycle co-simulates clean.
    let b = boxes(&d);
    assert_eq!(b.len(), 16);
    assert!(b.iter().all(|x| x.1 == "RAMB18E1"));
    let ffs = d.cells.iter().filter(|c| matches!(c.kind, CellKind::Hff)).count();
    assert_eq!(ffs, 2, "the row select register");
}

#[test]
fn asynchronous_read_is_lut_ram() {
    let (d, _) = synth(
        "module a (input clk, input we, input [6:0] x, input [15:0] di, output [15:0] q);
           logic [15:0] mem [0:127];
           always_ff @(posedge clk) if (we) mem[x] <= di;
           assign q = mem[x];
         endmodule",
    );
    let b = boxes(&d);
    assert_eq!(b.len(), 16, "{b:?}");
    assert!(b.iter().all(|(_, m)| m == "RAM128X1S"), "{b:?}");
    assert!(!d.cells.iter().any(|c| matches!(c.kind, CellKind::Hff)));
}

/// G1 guard: a 2-read, 1-write register file is RAM32M (ports A-C read
/// anywhere), with its contents, and no flops.
#[test]
fn register_file_is_ram32m() {
    let (d, _) = synth(
        "module rf (input clk, input we, input [4:0] wa, ra1, ra2, input [7:0] wd, output [7:0] rd1, rd2);
           logic [7:0] r [0:31];
           initial for (int i = 0; i < 32; i++) r[i] = 8'(i * 37 + 5);
           always_ff @(posedge clk) if (we) r[wa] <= wd;
           assign rd1 = r[ra1];
           assign rd2 = r[ra2];
         endmodule",
    );
    let b = boxes(&d);
    assert_eq!(b.iter().filter(|(_, m)| m == "RAM32M").count(), 3, "16 read bits / 6 per RAM32M: {b:?}");
    assert!(!d.cells.iter().any(|c| matches!(c.kind, CellKind::Hff)));
    // Port A of the first cell holds bits 1:0 of rd1: entry a at INIT_A[2a+1:2a].
    let init: u64 = (0..32).map(|a| ((a * 37 + 5) as u64 & 3) << (2 * a)).sum();
    assert_eq!(attr(&d, &b[0].0, "INIT_A"), Some(format!("64'h{init:016X}").as_str()));
    assert_eq!(net(&d, &b[0].0, "ADDRD0").as_deref(), Some("wa_0"));
}

/// G1 guard: the cell kind follows depth and ports, as Vivado picks it.
#[test]
fn lut_ram_cell_by_depth() {
    let one = |depth: u32, ports: &str, reads: &str| {
        let a = 32 - (depth - 1).leading_zeros();
        let (d, _) = synth(&format!(
            "module m (input clk, input we, input [{h}:0] wa, ra, input di, output qw, qr);
               logic mem [0:{top}];
               initial for (int i = 0; i < {depth}; i++) mem[i] = 1'(i >> 2);
               always_ff @(posedge clk) if (we) mem[wa] <= di;
               assign qw = mem[wa];
               assign qr = {reads};
             endmodule",
            h = a - 1,
            top = depth - 1
        ));
        let b = boxes(&d);
        assert_eq!(b.iter().map(|x| x.1.as_str()).collect::<Vec<_>>(), [ports], "depth {depth}");
        b
    };
    let b = one(64, "RAM64X1S", "mem[wa]");
    let init: u64 = (0..64).map(|i| ((i >> 2) as u64 & 1) << i).sum();
    let d = synth("module m(input clk, input we, input [5:0] wa, input di, output q); logic mem [0:63]; initial for (int i = 0; i < 64; i++) mem[i] = 1'(i >> 2); always_ff @(posedge clk) if (we) mem[wa] <= di; assign q = mem[wa]; endmodule").0;
    assert_eq!(attr(&d, &b[0].0, "INIT"), Some(format!("64'h{init:016X}").as_str()));
    one(128, "RAM128X1D", "mem[ra]");
    one(256, "RAM256X1S", "mem[wa]");
}

/// G66 guard: a falling-edge write builds as LUT RAM with IS_WCLK_INVERTED,
/// on the root clock (the svcheck RAM models honour the parameter).
#[test]
fn g66_falling_edge_write_is_lut_ram() {
    let (d, _) = synth(
        "module lutram_negedge32x8 (input clk, input we, input [4:0] wa, input [7:0] wd, input [4:0] ra, output [7:0] rd);
           logic [7:0] mem [0:31];
           initial for (int i = 0; i < 32; i++) mem[i] = 8'(i * 37 + 5);
           always_ff @(negedge clk) if (we) mem[wa] <= wd;
           assign rd = mem[ra];
         endmodule",
    );
    let b = boxes(&d);
    assert_eq!(b.iter().filter(|(_, m)| m == "RAM32M").count(), 2, "32x8 register file is two RAM32M cells, got {b:?}");
    assert!(!d.cells.iter().any(|c| matches!(c.kind, CellKind::Hff)));
    for (cell, _) in b.iter().filter(|(_, m)| m == "RAM32M") {
        assert_eq!(attr(&d, cell, "IS_WCLK_INVERTED"), Some("1"), "falling-edge LUT RAM inverts WCLK, got {b:?}");
        assert_eq!(net(&d, cell, "WCLK").as_deref(), Some("clk"), "WCLK stays the root clock");
    }
}

/// G66 guard: two write ports build as LUT RAM, not flops. Each port gets
/// its own copy of the RAM (RAM32M); a per-byte last-writer owner register
/// picks, per read byte, the copy written most recently, so the second port
/// wins a same-address conflict and the ports merge byte-wise on a shared
/// address. This replaces `two_write_ports_stay_in_flops`: the old flop
/// behaviour was the gap.
#[test]
fn g66_two_write_ports_are_lut_ram() {
    let (d, _) = synth(
        "module lutram_2wr32x16 (input clk, input we1, input we2, input [4:0] a1, input [4:0] a2, input [4:0] ra, input [7:0] d1, input [7:0] d2, output [15:0] rd);
           logic [15:0] mem [0:31];
           initial for (int i = 0; i < 32; i++) mem[i] = 16'(i * 257 + 11);
           always_ff @(posedge clk) begin
             if (we1) mem[a1][7:0] <= d1;
             if (we2) mem[a2][15:8] <= d2;
           end
           assign rd = mem[ra];
         endmodule",
    );
    let b = boxes(&d);
    assert_eq!(b.iter().filter(|(_, m)| m == "RAM32M").count(), 8, "two 32x16 copies are eight RAM32M cells, got {b:?}");
    let ffs = d.cells.iter().filter(|c| matches!(c.kind, CellKind::Hff)).count();
    assert_eq!(ffs, 64, "the per-byte owner is 32 addresses x 2 bytes of flops, got {ffs}");
}

/// G66 guard: a shallow two-write-port memory stays in flops. The dual
/// LUT RAM construction (two copies plus a per-byte owner register plus a
/// per-read copy mux) costs more LUTs than flops below depth 16, so the
/// dual path only runs at depth 16 or deeper. Ibex pins the real case: its
/// depth-3 RVFI trace arrays took the dual path and cost 68 packed LUTs
/// and 2 levels of depth.
#[test]
fn g66_shallow_two_write_ports_stay_in_flops() {
    let (d, _) = synth(
        "module lutram_2wr4x16 (input clk, input we1, input we2, input [1:0] a1, input [1:0] a2, input [1:0] ra, input [7:0] d1, input [7:0] d2, output [15:0] rd);
           logic [15:0] mem [0:3];
           initial for (int i = 0; i < 4; i++) mem[i] = 16'(i * 257 + 11);
           always_ff @(posedge clk) begin
             if (we1) mem[a1][7:0] <= d1;
             if (we2) mem[a2][15:8] <= d2;
           end
           assign rd = mem[ra];
         endmodule",
    );
    let b = boxes(&d);
    assert!(b.is_empty(), "a depth-4 two-port memory stays in flops, got {b:?}");
    assert!(d.cells.iter().any(|c| matches!(c.kind, CellKind::Hff)), "the memory bits are flops");
}

/// G66 guard: a variable byte part-select write builds as LUT RAM. The
/// written byte is chosen by sel at run time; the inference expands the
/// slide into one write-enable per byte lane, so the write lands in the
/// selected lane only.
#[test]
fn g66_variable_part_select_write_is_lut_ram() {
    let (d, _) = synth(
        "module lutram_partselect32x16 (input clk, input we, input sel, input [4:0] a, input [4:0] ra, input [7:0] d, output [15:0] rd);
           logic [15:0] mem [0:31];
           initial for (int i = 0; i < 32; i++) mem[i] = 16'(i * 257 + 11);
           always_ff @(posedge clk) if (we) mem[a][sel * 8 +: 8] <= d;
           assign rd = mem[ra];
         endmodule",
    );
    let b = boxes(&d);
    assert_eq!(b.iter().filter(|(_, m)| m == "RAM32M").count(), 4, "32x16 register file is four RAM32M cells, got {b:?}");
    assert!(!d.cells.iter().any(|c| matches!(c.kind, CellKind::Hff)));
}

/// G66 guard: a memory under 64 bits builds as LUT RAM, not flops. A 16 x 1
/// memory is one RAM32X1S; the unused INIT bits read 0.
#[test]
fn g66_small_memory_is_lut_ram() {
    let (d, _) = synth(
        "module lutram_small16x1 (input clk, input we, input [3:0] a, input d, output q);
           logic mem [0:15];
           initial for (int i = 0; i < 16; i++) mem[i] = 1'((i * 5 + 1) >> 2);
           always_ff @(posedge clk) if (we) mem[a] <= d;
           assign q = mem[a];
         endmodule",
    );
    assert_eq!(boxes(&d), vec![("mem_lutram0".to_string(), "RAM32X1S".to_string())]);
    assert!(!d.cells.iter().any(|c| matches!(c.kind, CellKind::Hff)));
}

/// G66 robustness guard: a small memory with no write port at all (a ROM)
/// builds as LUT RAM with its write enable tied off, instead of panicking
/// on the empty write-port list in `build_lutram`.
#[test]
fn g66_rom_without_write_port_is_lut_ram() {
    let (d, _) = synth(
        "module rom16x8 (input [3:0] a, output [7:0] q);
           logic [7:0] rom [0:15];
           initial for (int i = 0; i < 16; i++) rom[i] = 8'(i * 37 + 5);
           assign q = rom[a];
         endmodule",
    );
    let b = boxes(&d);
    assert_eq!(b.iter().filter(|(_, m)| m == "RAM32M").count(), 2, "16x8 ROM is two RAM32M cells, got {b:?}");
    assert!(!d.cells.iter().any(|c| matches!(c.kind, CellKind::Hff)));
}

/// G1 guard: PicoRV32's register file is 11 RAM32M, not ~1,000 flops
/// (Vivado 2017.3: 829 LUTs + 48 LUT RAM, 488 flops).
#[test]
fn picorv32_register_file_is_lut_ram() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let files = ["examples/zedboard_pico_soc.sv", "third_party/picorv32/picorv32.v"];
    let sources: Vec<(String, String)> = files.iter().map(|f| (f.to_string(), std::fs::read_to_string(root.join(f)).expect(f))).collect();
    helion_sv::v2::set_hard(true);
    helion_sv::v2::dag::set_carry_arith(true);
    let s = helion_sv::v2::synth(&sources, Some("zedboard_pico_soc"), &[], vec![]).expect("pico");
    let rams = boxes(&s.design).iter().filter(|(_, m)| m == "RAM32M").count();
    assert_eq!(rams, 11);
    assert!(s.ffs <= 600, "{} flops", s.ffs);
    assert!(s.luts + 4 * rams <= 1600, "{} LUTs + {} LUT RAM LUTs", s.luts, 4 * rams);
}

#[test]
fn primitive_instances_pass_through() {
    let (d, _) = synth(
        "module m (input clk, input [29:0] a, input [17:0] b, output [47:0] p, output o);
           DSP48E1 #(.AREG(1), .OPMODE_REG(0), .USE_MULT(\"MULTIPLY\"), .MASK(48'h3fffffffffff))
             u_dsp (.CLK(clk), .A(a), .B(b), .OPMODE(7'b0000101), .ALUMODE(4'b0), .P(p), .CEA2(1'b1));
           MMCME2_BASE #(.CLKFBOUT_MULT_F(10.0), .CLKIN1_PERIOD(10.000), .CLKOUT0_DIVIDE_F(5.5), .CLKOUT1_PHASE(-90.0))
             u_mmcm (.CLKIN1(clk), .CLKFBIN(fb), .CLKFBOUT(fb), .CLKOUT0(o), .RST(1'b0), .PWRDWN(1'b0));
           wire fb;
         endmodule",
    );
    let b = boxes(&d);
    assert!(b.contains(&("u_dsp".into(), "DSP48E1".into())) && b.contains(&("u_mmcm".into(), "MMCME2_BASE".into())), "{b:?}");
    assert_eq!(attr(&d, "u_dsp", "AREG"), Some("1"));
    assert_eq!(attr(&d, "u_dsp", "USE_MULT"), Some("MULTIPLY"));
    assert_eq!(attr(&d, "u_dsp", "MASK"), Some("48'h3FFFFFFFFFFF"));
    assert_eq!(attr(&d, "u_mmcm", "CLKFBOUT_MULT_F"), Some("10.0"));
    assert_eq!(attr(&d, "u_mmcm", "CLKIN1_PERIOD"), Some("10.000"));
    assert_eq!(attr(&d, "u_mmcm", "CLKOUT1_PHASE"), Some("-90.0"));
    assert_eq!(net(&d, "u_dsp", "A29").as_deref(), Some("a_29"));
    assert_eq!(net(&d, "u_dsp", "B0").as_deref(), Some("b_0"));
    assert_eq!(net(&d, "u_dsp", "P47").as_deref(), Some("p_47"));
    assert_eq!(net(&d, "u_mmcm", "CLKFBIN"), net(&d, "u_mmcm", "CLKFBOUT"));
    assert_eq!(net(&d, "u_mmcm", "CLKOUT0").as_deref(), Some("o"));
}

#[test]
fn registered_primitive_passes_through() {
    let src = "module z (output [1:0] q);
           wire c; wire [3:0] f;
           ZPRIM u_z (.FCLK(f), .ACLK(c), .Q(q));
           assign c = f[0];
         endmodule";
    helion_sv::v2::set_hard(true);
    let err = helion_sv::synth_sv_v2(src, "t.sv", None).err().unwrap_or_default();
    assert!(err.contains("ZPRIM"), "an unknown module is an error until registered: {err}");
    helion_sv::v2::mem::register_prim("ZPRIM", &[("ACLK".into(), true, 1), ("TIE".into(), true, 2), ("FCLK".into(), false, 4), ("Q".into(), false, 2)]);
    let (d, _) = synth(src);
    assert_eq!(boxes(&d), vec![("u_z".to_string(), "ZPRIM".to_string())]);
    assert_eq!(net(&d, "u_z", "FCLK0"), net(&d, "u_z", "ACLK"));
    assert_eq!(net(&d, "u_z", "Q1").as_deref(), Some("q_1"));
    assert!(net(&d, "u_z", "TIE0").is_none(), "an unconnected input gets no pin");
    let bad = helion_sv::synth_sv_v2("module y; ZPRIM u (.NOPE(1'b0)); endmodule", "t.sv", None).err().unwrap_or_default();
    assert!(bad.contains("has no port 'NOPE'"), "{bad}");
}

// G130: a hard cell clocked by a gated clock. The Ibex FPGA register file
// puts its LUT RAM on the core clock behind prim_generic_clock_gating
// (latch transparent while clk is low, gated clock = latch & clk). Before
// the fix the lowerer built hard-cell inputs as data roots, followed the
// AND into the latch Read, and failed with "a latch is only supported as a
// clock gate". The fix resolves a hard cell's clock pin through clock_shape
// to the root clock and folds the gate enable into the cell's enable pins
// (LUT RAM WE, BRAM EN), so the cell acts only on edges the RTL gates on.
// The fold reads the latch DATA (the enable level), not the latch output:
// it is exact for a synchronous enable (stable while clk is high, as in
// Ibex) and does not capture an enable that toggles while clk is high.

fn g130_lut_and_inputs(d: &Design, driver: &str) -> (u64, Vec<String>) {
    // The Lut6 driving `driver`, with its INIT and its input nets.
    let mut found = None;
    for n in &d.nets {
        if resolve(n.name) != driver {
            continue;
        }
        for e in &n.endpoints {
            if e.pin != helion_ir::intern("O") {
                continue;
            }
            let cell = d.cells.iter().find(|c| c.name == e.cell).unwrap();
            let CellKind::Lut6 { init } = cell.kind else { continue };
            let mut ins = Vec::new();
            for n2 in &d.nets {
                for e2 in &n2.endpoints {
                    if e2.cell == e.cell && resolve(e2.pin).starts_with('I') {
                        ins.push(resolve(n2.name).to_string());
                    }
                }
            }
            found = Some((init, ins));
        }
    }
    found.unwrap_or_else(|| panic!("no Lut6 drives {driver}"))
}

#[test]
fn g130_gated_clock_lutram_we_is_folded() {
    let (d, _) = synth(
        "module gated_lutram (input clk, input en, input we, input [4:0] wa, input [7:0] wd, input [4:0] ra, output [7:0] rd);
           logic en_q;
           logic gclk;
           always_latch if (!clk) en_q <= en;
           assign gclk = en_q & clk;
           logic [7:0] rf [0:31];
           always_ff @(posedge gclk) if (we) rf[wa] <= wd;
           assign rd = rf[ra];
         endmodule",
    );
    let rams = boxes(&d).into_iter().filter(|(_, m)| m == "RAM32M").collect::<Vec<_>>();
    assert_eq!(rams.len(), 2, "32x8 register file is two RAM32M cells, got {rams:?}");
    for (cell, _) in &rams {
        assert_eq!(net(&d, cell, "WCLK").as_deref(), Some("clk"), "LUT RAM clock is the root clock, not the gated net");
        let we = net(&d, cell, "WE").expect("LUT RAM has a WE pin");
        assert_ne!(we, "we", "WE must be the folded enable, not the plain write enable");
        let (init, mut ins) = g130_lut_and_inputs(&d, &we);
        // 0x8888... is the AND of I0 and I1, independent of I2..I5.
        assert_eq!(init, 0x8888_8888_8888_8888, "WE is we AND the gate enable, got init {init:#x}");
        ins.sort();
        assert_eq!(ins, vec!["en".to_string(), "we".to_string()], "WE folds we with the gate data, got {ins:?}");
    }
    assert!(
        !d.nets.iter().any(|n| resolve(n.name).contains("en_q")),
        "the latch output must not survive as a data net"
    );
}

#[test]
fn g130_gated_clock_bram_en_is_folded() {
    let (d, _) = synth(
        "module gated_bram (input clk, input en, input we, input [9:0] a, input [7:0] di, output reg [7:0] q);
           logic en_q;
           logic gclk;
           always_latch if (!clk) en_q <= en;
           assign gclk = en_q & clk;
           reg [7:0] mem [0:1023];
           always @(posedge gclk) begin if (we) mem[a] <= di; q <= mem[a]; end
         endmodule",
    );
    assert_eq!(boxes(&d), vec![("mem_bram0".to_string(), "RAMB18E1".to_string())]);
    assert_eq!(net(&d, "mem_bram0", "CLKARDCLK").as_deref(), Some("clk"), "BRAM clock is the root clock");
    // ENARDEN is the port master enable: folding the gate into it gates
    // both the read and the write on edges the RTL gates off, so WEA stays
    // the plain write enable.
    assert_eq!(net(&d, "mem_bram0", "ENARDEN").as_deref(), Some("en"), "BRAM port enable is the gate enable");
    assert_eq!(net(&d, "mem_bram0", "WEA0").as_deref(), Some("we"), "WEA is gated by ENARDEN, not folded");
}

// G130: a whole-memory write must not panic the memory inference. The
// RV32B ALU writes its bit-count partial array whole in always_comb
// (`bitcnt_partial = '{default: '0};` in ibex_alu); the lvalue has no
// element step, and mem_write indexed lv.steps[0] on the empty list.
// The memory is declined (built from flops/LUTs) and the logic keeps its
// values, checked here with helion-sim.

fn g130_bit_blast_ports(d: &mut Design) {
    use helion_ir::{intern, Port};
    let nets: std::collections::HashSet<String> = d.nets.iter().map(|n| resolve(n.name).to_string()).collect();
    let mut out = Vec::new();
    for p in &d.ports {
        let name = resolve(p.name).to_string();
        let mut any_bit = false;
        for i in 0..64 {
            if nets.contains(&format!("{name}_{i}")) {
                any_bit = true;
                out.push(Port { name: intern(&format!("{name}_{i}")), dir: p.dir, attrs: p.attrs.clone() });
            }
        }
        if !any_bit {
            out.push(p.clone());
        }
    }
    d.ports = out;
}

#[test]
fn g130_whole_memory_write_falls_back_to_flops() {
    let (mut d, _) = synth(
        "module whole_mem (input [5:0] din, output [5:0] dout);
           logic [5:0] partial [32];
           logic [5:0] acc;
           always_comb begin
             partial = '{default: '0};
             partial[0] = din;
             partial[1] = partial[0] + 6'd1;
             acc = partial[1];
           end
           assign dout = acc;
         endmodule",
    );
    assert_eq!(boxes(&d).len(), 0, "a whole-memory write is not a RAM, no BlackBox cell");
    g130_bit_blast_ports(&mut d);
    let mut sim = helion_sim::Sim::new(&d);
    for din in [0u64, 1, 5, 62, 63] {
        for i in 0..6 {
            sim.drive_input(&format!("din_{i}"), (din >> i) & 1 == 1).unwrap();
        }
        let mut got = 0u64;
        for i in 0..6 {
            if sim.sample(&format!("dout_{i}")).unwrap_or(0) & 1 == 1 {
                got |= 1 << i;
            }
        }
        assert_eq!(got, (din + 1) & 63, "whole-memory write: din={din} must give dout={}", (din + 1) & 63);
    }
}

/// G12 guard: a 2048x9 memory uses the RAMB18E1 9-bit mode (one cell, the
/// ninth bit on the parity pins), not a RAMB36 or two RAMB18s.
#[test]
fn bram_parity_uses_nine_bit_mode() {
    let (d, _) = synth(
        "module bram_parity (input clk, input we, input [10:0] a, input [8:0] di, output reg [8:0] q);
           logic [8:0] mem [0:2047];
           initial for (int i = 0; i < 2048; i++) mem[i] = 9'(i * 37 + 5);
           always @(posedge clk) begin if (we) mem[a] <= di; q <= mem[a]; end
         endmodule",
    );
    assert_eq!(boxes(&d), vec![("mem_bram0".to_string(), "RAMB18E1".to_string())]);
    assert!(!d.cells.iter().any(|c| matches!(c.kind, CellKind::Hff)), "no flops: the RAM's output latch is q");
    assert_eq!(attr(&d, "mem_bram0", "READ_WIDTH_A"), Some("9"));
    assert_eq!(attr(&d, "mem_bram0", "WRITE_WIDTH_A"), Some("9"));
    assert_eq!(net(&d, "mem_bram0", "DIPADIP0").as_deref(), Some("di_8"), "the ninth write bit rides the parity pin");
    assert_eq!(net(&d, "mem_bram0", "DIADI7").as_deref(), Some("di_7"));
    assert!(net(&d, "mem_bram0", "DOPADOP0").is_some(), "the ninth read bit comes off the parity pin");
    assert_eq!(net(&d, "mem_bram0", "WEA0").as_deref(), Some("we"));
    assert_eq!(net(&d, "mem_bram0", "WEA1").as_deref(), Some("we"), "the parity enable follows the byte enable");
    // Contents: mem[i] = i * 37 + 5, low byte in INIT_00, bit 8 in INITP_00.
    let hex256 = |w: [u64; 4]| format!("256'h{:016X}{:016X}{:016X}{:016X}", w[3], w[2], w[1], w[0]);
    let mut init = [0u64; 4];
    for a in 0..32 {
        init[a / 8] |= (((a * 37 + 5) & 0xFF) as u64) << ((a % 8) * 8);
    }
    assert_eq!(attr(&d, "mem_bram0", "INIT_00"), Some(hex256(init).as_str()));
    let mut initp = [0u64; 4];
    for a in 0..256 {
        initp[a / 64] |= (((a * 37 + 5) >> 8 & 1) as u64) << (a % 64);
    }
    assert_eq!(attr(&d, "mem_bram0", "INITP_00"), Some(hex256(initp).as_str()));
}

/// G12 guard: a read register followed by a second register stage uses the
/// block RAM's output register (DOx_REG) instead of an external flop.
#[test]
fn bram_doreg_uses_output_register() {
    let (d, _) = synth(
        "module bram_doreg (input clk, input we, input re, input [9:0] a, input [7:0] di, output reg [7:0] q);
           logic [7:0] mem [0:1023];
           logic [7:0] q1;
           always @(posedge clk) begin if (we) mem[a] <= di; if (re) q1 <= mem[a]; end
           always @(posedge clk) if (re) q <= q1;
         endmodule",
    );
    assert_eq!(boxes(&d), vec![("mem_bram0".to_string(), "RAMB18E1".to_string())]);
    assert!(!d.cells.iter().any(|c| matches!(c.kind, CellKind::Hff)), "no flops: q1 is the RAM latch, q is its output register");
    // The read is the second port (the write takes A): its output register
    // is DOB_REG, enabled by the second stage.
    assert_eq!(attr(&d, "mem_bram0", "DOA_REG"), Some("0"));
    assert_eq!(attr(&d, "mem_bram0", "DOB_REG"), Some("1"));
    assert_eq!(net(&d, "mem_bram0", "ENBWREN").as_deref(), Some("re"), "the array read is enabled by the first stage");
    assert_eq!(net(&d, "mem_bram0", "REGCEB").as_deref(), Some("re"), "the output register is enabled by the second stage");
    assert_eq!(net(&d, "mem_bram0", "CLKBWRCLK").as_deref(), Some("clk"));
    assert!(net(&d, "mem_bram0", "DOBDO0").is_some());
}

/// G12 guard (stretch): a gated clock with DOx_REG = 1 folds the gate
/// into the output register's enable, not just EN. The output register
/// clocks on the root clock, so REGCEB must be the second-stage enable AND
/// the gate, or the cell would load on edges the RTL gates off.
#[test]
fn bram_doreg_gated_clock_folds_into_regce() {
    let (d, _) = synth(
        "module gated_doreg (input clk, input en, input we, input re, input [9:0] a, input [7:0] di, output reg [7:0] q);
           logic en_q;
           logic gclk;
           always_latch if (!clk) en_q <= en;
           assign gclk = en_q & clk;
           logic [7:0] mem [0:1023];
           logic [7:0] q1;
           always @(posedge gclk) begin if (we) mem[a] <= di; if (re) q1 <= mem[a]; end
           always @(posedge gclk) if (re) q <= q1;
         endmodule",
    );
    assert_eq!(boxes(&d), vec![("mem_bram0".to_string(), "RAMB18E1".to_string())]);
    assert!(!d.cells.iter().any(|c| matches!(c.kind, CellKind::Hff)), "no flops: the pipe still folds into the output register");
    assert_eq!(attr(&d, "mem_bram0", "DOB_REG"), Some("1"));
    assert_eq!(net(&d, "mem_bram0", "CLKBWRCLK").as_deref(), Some("clk"), "the cell clock is the root clock, not the gated net");
    let regce = net(&d, "mem_bram0", "REGCEB").expect("the output register has an enable pin");
    assert_ne!(regce, "re", "REGCEB must be the folded enable, not the plain second-stage enable");
    let (init, mut ins) = g130_lut_and_inputs(&d, &regce);
    // 0x8888... is the AND of I0 and I1, independent of I2..I5.
    assert_eq!(init, 0x8888_8888_8888_8888, "REGCEB is re AND the gate enable, got init {init:#x}");
    ins.sort();
    assert_eq!(ins, vec!["en".to_string(), "re".to_string()], "REGCEB folds re with the gate data, got {ins:?}");
}

/// G12 guard: a synchronous reset on the read register uses the block RAM's
/// output-latch reset (RSTRAM, SRVAL_A) instead of falling back to LUT RAM.
#[test]
fn bram_rstram_uses_output_latch_reset() {
    let (d, _) = synth(
        "module bram_rstram (input clk, input rst, input we, input [9:0] a, input [7:0] di, output reg [7:0] q);
           logic [7:0] mem [0:1023];
           always @(posedge clk) begin
             if (we) mem[a] <= di;
             if (rst) q <= 8'd0; else q <= mem[a];
           end
         endmodule",
    );
    assert_eq!(boxes(&d), vec![("mem_bram0".to_string(), "RAMB18E1".to_string())]);
    assert!(!d.cells.iter().any(|c| matches!(c.kind, CellKind::Hff)), "no flops: the RAM's output latch is q");
    assert_eq!(net(&d, "mem_bram0", "RSTRAMARSTRAM").as_deref(), Some("rst"));
    assert_eq!(attr(&d, "mem_bram0", "SRVAL_A"), Some("18'h00000"));
    assert_eq!(attr(&d, "mem_bram0", "READ_WIDTH_A"), Some("9"));
    assert_eq!(net(&d, "mem_bram0", "ENARDEN").as_deref(), Some("const1"), "the reset acts even when the read holds");
    // An asynchronous reset cannot use the synchronous RSTRAM pin: the
    // memory must not come back as a RAMB with RSTRAM wired to the reset.
    // (The block leads with `if (rst)`: the elaborator tells the clock
    // from the asynchronous controls by the leading `if`.)
    let (d2, _) = synth(
        "module bram_arst (input clk, input rst, input we, input [9:0] a, input [7:0] di, output reg [7:0] q);
           logic [7:0] mem [0:1023];
           always @(posedge clk or posedge rst) begin
             if (rst) q <= 8'd0;
             else begin
               if (we) mem[a] <= di;
               q <= mem[a];
             end
           end
         endmodule",
    );
    assert!(
        !boxes(&d2).iter().any(|(n, m)| m == "RAMB18E1" && net(&d2, n, "RSTRAMARSTRAM").as_deref() == Some("rst")),
        "an async reset must not ride the synchronous RSTRAM pin: {:?}",
        boxes(&d2)
    );
}

/// G12 guard: a 72-bit simple-dual-port memory is one RAMB36E1 in SDP mode
/// (read on A, write on B), not five RAMB18s.
#[test]
fn bram_sdp72_is_one_ramb36() {
    let (d, _) = synth(
        "module bram_sdp72 (input clk, input we, input re, input [8:0] wa, input [8:0] ra, input [71:0] wd, output logic [71:0] q);
           logic [71:0] mem [0:511];
           always_ff @(posedge clk) if (we) mem[wa] <= wd;
           always_ff @(posedge clk) if (re) q <= mem[ra];
         endmodule",
    );
    assert_eq!(boxes(&d), vec![("mem_bram0".to_string(), "RAMB36E1".to_string())]);
    assert!(!d.cells.iter().any(|c| matches!(c.kind, CellKind::Hff)), "no flops: the RAM's output latch is q");
    assert_eq!(attr(&d, "mem_bram0", "RAM_MODE"), Some("SDP"));
    assert_eq!(attr(&d, "mem_bram0", "READ_WIDTH_A"), Some("72"));
    assert_eq!(attr(&d, "mem_bram0", "WRITE_WIDTH_B"), Some("72"));
    assert_eq!(attr(&d, "mem_bram0", "READ_WIDTH_B"), Some("0"));
    assert_eq!(attr(&d, "mem_bram0", "WRITE_WIDTH_A"), Some("0"));
    // The 72-bit word rides both ports' data pins: low half on A, high on B.
    assert_eq!(net(&d, "mem_bram0", "DIADI0").as_deref(), Some("wd_0"));
    assert_eq!(net(&d, "mem_bram0", "DIBDI0").as_deref(), Some("wd_32"));
    assert_eq!(net(&d, "mem_bram0", "DIPADIP0").as_deref(), Some("wd_64"));
    assert_eq!(net(&d, "mem_bram0", "DIPBDIP0").as_deref(), Some("wd_68"));
    assert!(net(&d, "mem_bram0", "DOADO0").is_some());
    assert!(net(&d, "mem_bram0", "DOBDO0").is_some());
    assert!(net(&d, "mem_bram0", "DOPADOP0").is_some());
    assert!(net(&d, "mem_bram0", "DOPBDOP0").is_some());
    assert_eq!(net(&d, "mem_bram0", "WEBWE0").as_deref(), Some("we"));
    assert_eq!(net(&d, "mem_bram0", "WEBWE7").as_deref(), Some("we"));
    assert_eq!(net(&d, "mem_bram0", "ENBWREN").as_deref(), Some("const1"));
    assert_eq!(net(&d, "mem_bram0", "ENARDEN").as_deref(), Some("re"));
}
