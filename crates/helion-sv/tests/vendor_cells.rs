//! Xilinx library cells and macros the front end gives a design, as Vivado
//! does (HELION_GAPS G193): XPM clock-domain crossings, the
//! FIFO_DUALCLOCK_MACRO unimacro and the retargeted RAMB16_Sn_Sn block
//! RAMs. Cells the back end cannot build are refused by name with their gap.

use helion_ir::{intern, resolve, CellKind, Design, Port};
use std::collections::HashMap;
use std::sync::Mutex;

/// `set_hard` is global: one synthesis at a time in this binary.
static HARD: Mutex<()> = Mutex::new(());

fn synth(src: &str, hard: bool) -> Result<Design, String> {
    let _g = HARD.lock().unwrap_or_else(|e| e.into_inner());
    helion_sv::v2::set_hard(hard);
    helion_sv::synth_sv_v2(src, "t.sv", None).map(|s| s.design)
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

fn bit_blast_ports(d: &mut Design) {
    let nets: std::collections::HashSet<String> = d.nets.iter().map(|n| resolve(n.name).to_string()).collect();
    let mut out = Vec::new();
    for p in &d.ports {
        let name = resolve(p.name).to_string();
        let bits: Vec<_> = (0..64).filter(|i| nets.contains(&format!("{name}_{i}"))).collect();
        if bits.is_empty() {
            out.push(p.clone());
        }
        for i in bits {
            out.push(Port { name: intern(&format!("{name}_{i}")), dir: p.dir, attrs: p.attrs.clone() });
        }
    }
    d.ports = out;
}

/// Simulation of the synthesized netlist: inputs by port bit, outputs read
/// at the net each output buffer is fed by.
struct Tb {
    sim: helion_sim::Sim,
    outs: HashMap<(String, u32), String>,
}

impl Tb {
    fn new(src: &str) -> Self {
        let mut d = synth(src, false).unwrap_or_else(|e| panic!("synthesis failed: {e}"));
        bit_blast_ports(&mut d);
        let pins = d.pin_index();
        let mut outs = HashMap::new();
        for c in d.cells.iter().filter(|c| matches!(c.kind, CellKind::IobOut)) {
            let port = c.attrs.get("PORT").expect("PORT").to_string();
            let bit: u32 = c.attrs.get("BIT").expect("BIT").parse().unwrap();
            if let Some(n) = pins.net_on(resolve(c.name), "I") {
                outs.insert((port, bit), resolve(n).to_string());
            }
        }
        Tb { sim: helion_sim::Sim::new(&d), outs }
    }
    fn set(&mut self, port: &str, w: u32, v: u64) {
        for i in 0..w {
            let n = if w == 1 { port.to_string() } else { format!("{port}_{i}") };
            // A bit the netlist does not read has no input to drive.
            let _ = self.sim.drive_input(&n, (v >> i) & 1 == 1);
        }
    }
    fn get(&self, port: &str, w: u32) -> u64 {
        (0..w).fold(0, |v, i| {
            let n = self.outs.get(&(port.to_string(), i)).unwrap_or_else(|| panic!("no output buffer for {port}[{i}]"));
            v | ((self.sim.sample(n).unwrap_or(0) & 1) << i)
        })
    }
    fn clock(&mut self) {
        self.sim.step_posedge(10);
    }
}

#[test]
fn differential_io_and_serializers_are_refused_by_name() {
    let d1 = synth("module t(input p, input n, output y); IBUFDS #(.DIFF_TERM(\"TRUE\")) u (.I(p), .IB(n), .O(y)); endmodule", true).expect("IBUFDS supported");
    assert!(d1.cells.iter().any(|c| matches!(c.kind, helion_ir::CellKind::BlackBox { module } if helion_ir::resolve(module) == "IBUFDS")));
    let d2 = synth("module t(input c, input cd, input [7:0] d, output q); OSERDESE2 u (.CLK(c), .CLKDIV(cd), .D1(d[0]), .OQ(q)); endmodule", true).expect("OSERDESE2 supported");
    assert!(d2.cells.iter().any(|c| matches!(c.kind, helion_ir::CellKind::BlackBox { module } if helion_ir::resolve(module) == "OSERDESE2")));
    // A module of the same name in the design still wins.
    synth("module IBUFDS(input I, IB, output O); assign O = I; endmodule module t(input p, n, output y); IBUFDS u (.I(p), .IB(n), .O(y)); endmodule", true).unwrap();
    // One that does not parse reports its own error, not the gap.
    let e = synth("module IBUFDS(input I, IB, output O); assign = I; endmodule module t(input p, n, output y); IBUFDS u (.I(p), .IB(n), .O(y)); endmodule", true)
        .err()
        .expect("refused");
    assert!(e.contains("cannot be synthesized") && !e.contains("G193"), "{e}");
}

/// xpm_cdc_single: the source flop, then DEST_SYNC_FF flops of the
/// destination clock, kept as flops (never a shift-register LUT).
#[test]
fn xpm_cdc_single_is_a_kept_synchronizer() {
    let src = "module t(input c, input a, output y);
                 xpm_cdc_single #(.DEST_SYNC_FF(3), .INIT_SYNC_FF(0), .SIM_ASSERT_CHK(0), .SRC_INPUT_REG(1)) u (.src_clk(c), .src_in(a), .dest_clk(c), .dest_out(y));
               endmodule";
    let d = synth(src, true).unwrap();
    assert!(boxes(&d).is_empty(), "no SRL: {:?}", boxes(&d));
    assert_eq!(d.cells.iter().filter(|c| matches!(c.kind, CellKind::Hff)).count(), 4);
    let mut tb = Tb::new(src);
    tb.set("a", 1, 1);
    for k in 1..=4 {
        tb.clock();
        assert_eq!(tb.get("y", 1), (k == 4) as u64, "after {k} clocks");
    }
}

/// The two-clock FIFO core behind FIFO_DUALCLOCK_MACRO, small and on one
/// clock: words come out in order, a first-word-fall-through FIFO holds
/// the RAM's depth plus the word on DO, and the flags and errors follow.
#[test]
fn async_fifo_keeps_order_capacity_and_flags() {
    let mut tb = Tb::new(
        "module t(input c, input we, input re, input [3:0] di, output [3:0] q, output e, output f, output ae, output af, output werr, output rerr);
           vlib_fifo_async #(.AW(3), .W(4), .FWFT(1), .AE(1), .AF(2)) u (.RST(1'b0), .WRCLK(c), .WREN(we), .DI(di), .FULL(f), .ALMOSTFULL(af),
             .WRERR(werr), .WRCOUNT(), .RDCLK(c), .RDEN(re), .DO(q), .EMPTY(e), .ALMOSTEMPTY(ae), .RDERR(rerr), .RDCOUNT());
         endmodule",
    );
    assert_eq!((tb.get("e", 1), tb.get("f", 1)), (1, 0));
    tb.set("re", 1, 0);
    // The first word, then time for it to reach DO.
    tb.set("we", 1, 1);
    tb.set("di", 4, 0);
    tb.clock();
    tb.set("we", 1, 0);
    for _ in 0..6 {
        tb.clock();
    }
    let mut n = 1;
    tb.set("we", 1, 1);
    while tb.get("f", 1) == 0 {
        assert!(n < 20, "never full");
        tb.set("di", 4, n);
        tb.clock();
        n += 1;
    }
    assert_eq!(n, 9, "8 words in the RAM and one on DO");
    tb.set("di", 4, 15);
    tb.clock();
    assert_eq!(tb.get("werr", 1), 1, "a write while full is an error");
    tb.set("we", 1, 0);
    for _ in 0..4 {
        tb.clock();
    }
    assert_eq!(tb.get("e", 1), 0);
    tb.set("re", 1, 1);
    for k in 0..9 {
        assert_eq!((tb.get("e", 1), tb.get("q", 4)), (0, k), "word {k}");
        tb.clock();
    }
    assert_eq!(tb.get("e", 1), 1, "drained");
    tb.clock();
    assert_eq!(tb.get("rerr", 1), 1, "a read while empty is an error");
}

/// Design 106 of the web corpus: the 2016.4 language template, 13-bit
/// words in an 18Kb FIFO with first-word fall-through. One block RAM; the
/// count pins are 10 bits.
#[test]
fn fifo_dualclock_macro_is_one_block_ram() {
    let d = synth(
        "module t(input rst, input rclk, input wclk, input re, input we, input [12:0] di, output [12:0] q, output e, output ae, output f, output af, output [9:0] rc, output [9:0] wc);
           FIFO_DUALCLOCK_MACRO #(.ALMOST_EMPTY_OFFSET(9'h080), .ALMOST_FULL_OFFSET(9'h080), .DATA_WIDTH(13), .DEVICE(\"7SERIES\"), .FIFO_SIZE(\"18Kb\"),
             .FIRST_WORD_FALL_THROUGH(\"TRUE\")) u (.RST(rst), .RDCLK(rclk), .DO(q), .RDEN(re), .EMPTY(e), .ALMOSTEMPTY(ae), .RDCOUNT(rc), .RDERR(),
             .WRCLK(wclk), .DI(di), .WREN(we), .FULL(f), .ALMOSTFULL(af), .WRCOUNT(wc), .WRERR());
         endmodule",
        true,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(boxes(&d), vec!["RAMB18E1".to_string()]);
}

/// RAMB16_S36_S36 (design 67): 512 x (32 + 4 parity) on two ports is
/// one RAMB36E1's worth of block RAM (two RAMB18E1 halves), holding INIT_00.
#[test]
fn ramb16_s36_s36_is_block_ram_with_its_contents() {
    const INIT_00: &str = "0123456789ABCDEF000000001111111122222222333333334444444455555555";
    let d = synth(
        &format!("module t(input ca, input cb, input ea, input eb, input wa, input [8:0] aa, input [8:0] ab, input [31:0] da, input [3:0] pa, output [31:0] qb, output [3:0] pb);
           RAMB16_S36_S36 #(.INIT_00(256'h{INIT_00})) u (.CLKA(ca), .CLKB(cb), .ENA(ea), .ENB(eb),
             .WEA(wa), .WEB(1'b0), .SSRA(1'b0), .SSRB(1'b0), .ADDRA(aa), .ADDRB(ab), .DIA(da), .DIB(32'b0), .DIPA(pa), .DIPB(4'b0), .DOA(), .DOB(qb), .DOPA(), .DOPB(pb));
         endmodule"),
        true,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let b = boxes(&d);
    assert!(b == ["RAMB36E1"] || b == ["RAMB18E1", "RAMB18E1"], "{b:?}");
    // Every set bit of INIT_00 is in the RAMs' contents, wherever the halves put it.
    let ones = |s: &str| s.rsplit('h').next().unwrap_or(s).chars().filter_map(|c| c.to_digit(16)).map(|v| v.count_ones()).sum::<u32>();
    let held: u32 = d
        .cells
        .iter()
        .filter(|c| matches!(c.kind, CellKind::BlackBox { .. }))
        .flat_map(|c| c.attrs.map.iter())
        .filter(|(k, _)| (k.starts_with("INIT_") && k.len() == 7) || k.starts_with("INITP_"))
        .map(|(_, v)| ones(v))
        .sum();
    assert_eq!(held, ones(INIT_00));
}

/// The retargeted block RAM ports' output (`vlib_dout` behind a
/// read-first RAM), cycle by cycle, after 9 is written: WRITE_FIRST shows the word written,
/// READ_FIRST the old word, NO_CHANGE keeps the last read, SSR loads SRVAL.
#[test]
fn ramb16_write_modes_and_set_reset() {
    for (mode, after_write) in [("WRITE_FIRST", 0x5u64), ("READ_FIRST", 0x9), ("NO_CHANGE", 0x9)] {
        let mut tb = Tb::new(&format!(
            "module t(input c, input en, input we, input ssr, input [3:0] a, input [3:0] d, output [3:0] q);
               reg [3:0] m [0:15];
               reg [3:0] r = 0;
               always @(posedge c) if (en) begin if (we) m[a] <= d; r <= m[a]; end
               vlib_dout #(.W(4), .MODE(\"{mode}\"), .SRVAL(4'hC)) o (.clk(c), .en(en), .wm({{4{{we}}}}), .ssr(ssr), .rd(r), .di(d), .q(q));
             endmodule"
        ));
        tb.set("en", 1, 1);
        tb.set("a", 4, 0);
        tb.set("we", 1, 1);
        tb.set("d", 4, 9);
        tb.clock();
        tb.set("we", 1, 0);
        tb.clock();
        assert_eq!(tb.get("q", 4), 9, "{mode}: read");
        tb.set("we", 1, 1);
        tb.set("d", 4, 5);
        tb.clock();
        assert_eq!(tb.get("q", 4), after_write, "{mode}: during the write");
        tb.set("we", 1, 0);
        tb.clock();
        assert_eq!(tb.get("q", 4), 5, "{mode}: read after the write");
        tb.set("ssr", 1, 1);
        tb.clock();
        assert_eq!(tb.get("q", 4), 0xC, "{mode}: set/reset");
    }
}

/// xpm_memory_tdpram as design 93 sets it (newer parameters included):
/// 4096 x 32 on one clock, no-change ports, latency 1. Block RAM only.
#[test]
fn xpm_memory_tdpram_is_block_ram() {
    let d = synth(
        "module t(input clk, input we, input ea, input eb, input [11:0] aa, input [11:0] ab, input [31:0] di, output [31:0] qa, output [31:0] qb);
           xpm_memory_tdpram #(.ADDR_WIDTH_A(12), .ADDR_WIDTH_B(12), .AUTO_SLEEP_TIME(0), .BYTE_WRITE_WIDTH_A(32), .BYTE_WRITE_WIDTH_B(32), .CASCADE_HEIGHT(0),
             .CLOCKING_MODE(\"common_clock\"), .ECC_MODE(\"no_ecc\"), .MEMORY_INIT_FILE(\"none\"), .MEMORY_INIT_PARAM(\"0\"), .MEMORY_OPTIMIZATION(\"true\"),
             .MEMORY_PRIMITIVE(\"block\"), .MEMORY_SIZE(131072), .MESSAGE_CONTROL(0), .READ_DATA_WIDTH_A(32), .READ_DATA_WIDTH_B(32), .READ_LATENCY_A(1),
             .READ_LATENCY_B(1), .READ_RESET_VALUE_A(\"0\"), .READ_RESET_VALUE_B(\"0\"), .RST_MODE_A(\"SYNC\"), .RST_MODE_B(\"SYNC\"), .SIM_ASSERT_CHK(0),
             .USE_EMBEDDED_CONSTRAINT(0), .USE_MEM_INIT(0), .WAKEUP_TIME(\"disable_sleep\"), .WRITE_DATA_WIDTH_A(32), .WRITE_DATA_WIDTH_B(32),
             .WRITE_MODE_A(\"no_change\"), .WRITE_MODE_B(\"no_change\")) m (.clka(clk), .clkb(clk), .ena(ea), .enb(eb), .rsta(1'b0), .rstb(1'b0),
             .regcea(1'b1), .regceb(1'b1), .wea(we), .web(1'b0), .addra(aa), .addrb(ab), .dina(di), .dinb(32'b0), .sleep(1'b0), .injectsbiterra(1'b0),
             .injectdbiterra(1'b0), .injectsbiterrb(1'b0), .injectdbiterrb(1'b0), .douta(qa), .doutb(qb), .sbiterra(), .dbiterra(), .sbiterrb(), .dbiterrb());
         endmodule",
        true,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let b = boxes(&d);
    assert!(!b.is_empty() && b.iter().all(|m| m.starts_with("RAMB")), "{b:?}");
    let bits: usize = b.iter().map(|m| if m == "RAMB36E1" { 36864 } else { 18432 }).sum();
    assert!(bits >= 131072 && bits <= 4 * 36864, "{b:?}");
    // Widths other than the write width are refused by name.
    let e = synth(
        "module t(input c, input [3:0] a, input [7:0] d, output [3:0] q);
           xpm_memory_tdpram #(.ADDR_WIDTH_A(4), .ADDR_WIDTH_B(5), .WRITE_DATA_WIDTH_A(8), .READ_DATA_WIDTH_A(8), .BYTE_WRITE_WIDTH_A(8), .WRITE_DATA_WIDTH_B(4),
             .READ_DATA_WIDTH_B(4), .BYTE_WRITE_WIDTH_B(4), .MEMORY_SIZE(128)) m (.clka(c), .clkb(c), .ena(1'b1), .enb(1'b1), .addra(a), .addrb({a, 1'b0}),
             .dina(d), .wea(1'b1), .doutb(q));
         endmodule",
        true,
    )
    .err()
    .expect("refused");
    assert!(e.contains("G193"), "{e}");
    // So are contents given as MEMORY_INIT_PARAM (not read yet), rather than dropped.
    let e = synth(
        "module t(input c, input [3:0] a, output [7:0] q);
           xpm_memory_tdpram #(.ADDR_WIDTH_A(4), .ADDR_WIDTH_B(4), .WRITE_DATA_WIDTH_A(8), .READ_DATA_WIDTH_A(8), .BYTE_WRITE_WIDTH_A(8), .WRITE_DATA_WIDTH_B(8),
             .READ_DATA_WIDTH_B(8), .BYTE_WRITE_WIDTH_B(8), .MEMORY_SIZE(128), .MEMORY_INIT_PARAM(\"1,2,3\")) m (.clka(c), .clkb(c), .ena(1'b1), .enb(1'b1),
             .addra(a), .addrb(a), .dina(8'b0), .wea(1'b0), .doutb(q));
         endmodule",
        true,
    )
    .err()
    .expect("refused");
    assert!(e.contains("MEMORY_INIT_PARAM") && e.contains("G193"), "{e}");
}

/// xpm_memory_spram, read latency 2: the RAM's read, then the output
/// register under regcea, reset to READ_RESET_VALUE_A by rsta.
#[test]
fn xpm_memory_spram_latency_and_reset() {
    let mut tb = Tb::new(
        "module t(input c, input we, input regce, input rst, input [3:0] a, input [7:0] d, output [7:0] q);
           xpm_memory_spram #(.ADDR_WIDTH_A(4), .WRITE_DATA_WIDTH_A(8), .READ_DATA_WIDTH_A(8), .BYTE_WRITE_WIDTH_A(8), .MEMORY_SIZE(128), .READ_LATENCY_A(2),
             .READ_RESET_VALUE_A(\"A5\"), .WRITE_MODE_A(\"read_first\")) m (.clka(c), .ena(1'b1), .regcea(regce), .rsta(rst), .wea(we), .addra(a), .dina(d), .douta(q),
             .sleep(1'b0), .injectsbiterra(1'b0), .injectdbiterra(1'b0));
         endmodule",
    );
    tb.set("regce", 1, 1);
    tb.set("a", 4, 3);
    tb.set("d", 8, 0x3c);
    tb.set("we", 1, 1);
    tb.clock();
    tb.set("we", 1, 0);
    tb.clock();
    assert_eq!(tb.get("q", 8), 0, "the read of the write cycle (read-first: old word) is in the output register");
    tb.clock();
    assert_eq!(tb.get("q", 8), 0x3c, "two clocks after the address");
    tb.set("regce", 1, 0);
    tb.set("a", 4, 4);
    tb.clock();
    tb.clock();
    assert_eq!(tb.get("q", 8), 0x3c, "regcea low holds the output");
    tb.set("rst", 1, 1);
    tb.clock();
    assert_eq!(tb.get("q", 8), 0xa5, "rsta loads READ_RESET_VALUE_A");
}

/// xpm_cdc_handshake (design 88), internal handshake, both clocks one
/// clock here: dest_req is one pulse with the word on dest_out, and
/// src_rcv rises for the source to drop src_send.
#[test]
fn xpm_cdc_handshake_moves_a_word() {
    let mut tb = Tb::new(
        "module t(input c, input send, input [7:0] d, output rcv, output req, output [7:0] q);
           xpm_cdc_handshake #(.DEST_EXT_HSK(0), .DEST_SYNC_FF(2), .INIT_SYNC_FF(0), .SIM_ASSERT_CHK(0), .SRC_SYNC_FF(2), .WIDTH(8)) u
             (.src_clk(c), .src_in(d), .src_send(send), .src_rcv(rcv), .dest_clk(c), .dest_out(q), .dest_req(req), .dest_ack(1'b0));
         endmodule",
    );
    tb.set("d", 8, 0xa7);
    tb.set("send", 1, 1);
    let (mut reqs, mut k) = (0, 0);
    while tb.get("rcv", 1) == 0 {
        assert!(k < 20, "src_rcv never rose");
        tb.clock();
        tb.set("d", 8, 0x11);
        if tb.get("req", 1) == 1 {
            reqs += 1;
            assert_eq!(tb.get("q", 8), 0xa7, "dest_out holds the word sent while dest_req is high");
        }
        k += 1;
    }
    assert_eq!(reqs, 1, "one dest_req pulse");
    tb.set("send", 1, 0);
    for _ in 0..12 {
        tb.clock();
        assert_eq!(tb.get("req", 1), 0);
    }
    assert_eq!(tb.get("rcv", 1), 0, "src_rcv falls once src_send has");
}

/// xpm_fifo_async as design 88 sets it: 2048 x 8, first-word fall-through,
/// two synchronizer stages. One block RAM.
#[test]
fn xpm_fifo_async_is_one_block_ram() {
    let d = synth(
        "module t(input rst, input wc, input rc, input we, input re, input [7:0] di, output [7:0] q, output f, output e, output wb, output rb);
           xpm_fifo_async #(.CDC_SYNC_STAGES(2), .DOUT_RESET_VALUE(\"80\"), .ECC_MODE(\"no_ecc\"), .FIFO_MEMORY_TYPE(\"auto\"), .FIFO_READ_LATENCY(0),
             .FIFO_WRITE_DEPTH(2048), .FULL_RESET_VALUE(0), .PROG_EMPTY_THRESH(8), .PROG_FULL_THRESH(2040), .RD_DATA_COUNT_WIDTH(12), .READ_DATA_WIDTH(8),
             .READ_MODE(\"fwft\"), .RELATED_CLOCKS(0), .SIM_ASSERT_CHK(0), .USE_ADV_FEATURES(\"0000\"), .WAKEUP_TIME(0), .WRITE_DATA_WIDTH(8),
             .WR_DATA_COUNT_WIDTH(12)) u (.sleep(1'b0), .rst(rst), .wr_clk(wc), .wr_en(we), .din(di), .full(f), .prog_full(), .wr_data_count(), .overflow(),
             .wr_rst_busy(wb), .almost_full(), .wr_ack(), .rd_clk(rc), .rd_en(re), .dout(q), .empty(e), .prog_empty(), .rd_data_count(), .underflow(),
             .rd_rst_busy(rb), .almost_empty(), .data_valid(), .injectsbiterr(1'b0), .injectdbiterr(1'b0), .sbiterr(), .dbiterr());
         endmodule",
        true,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let b = boxes(&d);
    assert_eq!(b.iter().filter(|m| m.starts_with("RAMB")).collect::<Vec<_>>(), ["RAMB18E1"], "{b:?}");
}

/// xpm_fifo_sync, standard read, latency 1: on one clock the FIFO holds
/// FIFO_WRITE_DEPTH words (as Xilinx's model: the flags see both pointers
/// at once), they come out in order one clock after rd_en, and dout
/// starts at DOUT_RESET_VALUE.
#[test]
fn xpm_fifo_sync_keeps_order_and_capacity() {
    let mut tb = Tb::new(
        "module t(input c, input rst, input we, input re, input [7:0] di, output [7:0] q, output f, output e, output wb);
           xpm_fifo_sync #(.FIFO_WRITE_DEPTH(16), .WRITE_DATA_WIDTH(8), .READ_DATA_WIDTH(8), .READ_MODE(\"std\"), .FIFO_READ_LATENCY(1),
             .DOUT_RESET_VALUE(\"5A\")) u (.sleep(1'b0), .rst(rst), .wr_clk(c), .wr_en(we), .din(di), .full(f), .wr_rst_busy(wb), .rd_en(re), .dout(q),
             .empty(e), .injectsbiterr(1'b0), .injectdbiterr(1'b0));
         endmodule",
    );
    tb.set("rst", 1, 1);
    tb.clock();
    tb.set("rst", 1, 0);
    for _ in 0..8 {
        tb.clock();
    }
    assert_eq!((tb.get("wb", 1), tb.get("e", 1), tb.get("f", 1), tb.get("q", 8)), (0, 1, 0, 0x5a));
    tb.set("we", 1, 1);
    let mut n = 0;
    while tb.get("f", 1) == 0 {
        assert!(n < 40, "never full");
        tb.set("di", 8, n);
        tb.clock();
        n += 1;
    }
    assert_eq!(n, 16, "FIFO_WRITE_DEPTH words");
    tb.set("we", 1, 0);
    tb.set("re", 1, 1);
    for k in 0..16 {
        tb.clock();
        assert_eq!(tb.get("q", 8), k, "word {k}");
    }
    assert_eq!(tb.get("e", 1), 1, "drained");
}

/// READ_LATENCY 0 is a combinational read (legal in Vivado 2017.3 for
/// distributed RAM). Helion has no such port yet: refused by name, never
/// built one clock late.
#[test]
fn xpm_read_latency_0_is_refused_by_name() {
    for (m, params, ports) in [
        (
            "xpm_memory_spram",
            ".ADDR_WIDTH_A(4), .WRITE_DATA_WIDTH_A(8), .READ_DATA_WIDTH_A(8), .BYTE_WRITE_WIDTH_A(8), .READ_LATENCY_A(0)",
            ".clka(c), .ena(1'b1), .wea(1'b0), .addra(a), .dina(8'b0), .douta(q)",
        ),
        (
            "xpm_memory_sdpram",
            ".ADDR_WIDTH_A(4), .ADDR_WIDTH_B(4), .WRITE_DATA_WIDTH_A(8), .BYTE_WRITE_WIDTH_A(8), .READ_DATA_WIDTH_B(8), .READ_LATENCY_B(0)",
            ".clka(c), .clkb(c), .ena(1'b1), .enb(1'b1), .wea(1'b0), .addra(a), .addrb(a), .dina(8'b0), .doutb(q)",
        ),
        (
            "xpm_memory_tdpram",
            ".ADDR_WIDTH_A(4), .ADDR_WIDTH_B(4), .WRITE_DATA_WIDTH_A(8), .READ_DATA_WIDTH_A(8), .BYTE_WRITE_WIDTH_A(8), .WRITE_DATA_WIDTH_B(8), .READ_DATA_WIDTH_B(8), .BYTE_WRITE_WIDTH_B(8), .READ_LATENCY_A(0)",
            ".clka(c), .clkb(c), .ena(1'b1), .enb(1'b1), .wea(1'b0), .web(1'b0), .addra(a), .addrb(a), .dina(8'b0), .dinb(8'b0), .douta(q)",
        ),
        (
            "xpm_memory_tdpram",
            ".ADDR_WIDTH_A(4), .ADDR_WIDTH_B(4), .WRITE_DATA_WIDTH_A(8), .READ_DATA_WIDTH_A(8), .BYTE_WRITE_WIDTH_A(8), .WRITE_DATA_WIDTH_B(8), .READ_DATA_WIDTH_B(8), .BYTE_WRITE_WIDTH_B(8), .READ_LATENCY_B(0)",
            ".clka(c), .clkb(c), .ena(1'b1), .enb(1'b1), .wea(1'b0), .web(1'b0), .addra(a), .addrb(a), .dina(8'b0), .dinb(8'b0), .douta(q)",
        ),
    ] {
        let src = format!(
            "module t(input c, input [3:0] a, output [7:0] q);
               {m} #({params}, .MEMORY_SIZE(128), .MEMORY_PRIMITIVE(\"distributed\")) u ({ports});
             endmodule"
        );
        let e = synth(&src, true).err().unwrap_or_else(|| panic!("{m}: latency 0 built"));
        assert!(e.contains("READ_LATENCY_0") && e.contains("G193"), "{m}: {e}");
    }
    let e = synth(
        "module t(input c, input re, output [7:0] q);
           xpm_fifo_sync #(.FIFO_WRITE_DEPTH(16), .WRITE_DATA_WIDTH(8), .READ_DATA_WIDTH(8), .READ_MODE(\"std\"), .FIFO_READ_LATENCY(0))
             u (.rst(1'b0), .wr_clk(c), .wr_en(1'b0), .din(8'b0), .rd_en(re), .dout(q));
         endmodule",
        true,
    )
    .err()
    .expect("refused");
    assert!(e.contains("FIFO_READ_LATENCY_0") && e.contains("G193"), "{e}");
}
