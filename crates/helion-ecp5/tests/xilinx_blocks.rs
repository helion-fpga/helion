//! Guards (G155): a RAMB18E1 builds on ECP5 as a DP16KD holding the same
//! contents, and a DSP48E1 multiply builds as a MULT18X18D with its
//! operands routed. The bitstream is read back with `tests/walk` (its own
//! textcfg and database parsing) and the `.bram_init` image is decoded to
//! words; configurations with no ECP5 equivalent are refused by name.

mod walk;

use std::collections::HashMap;

use helion_backend::Backend;
use helion_ecp5::Ecp5Backend;
use helion_ir::{CellKind, Design, PortDir};
use walk::*;

/// Logical 16-bit word `a` of the test RAM, and its two parity bits.
fn data16(a: usize) -> u64 {
    ((a as u64 * 0x0F1D) ^ 0x5A00) & 0xFFFF
}
fn par2(a: usize) -> u64 {
    (a as u64 * 3) & 3
}

/// `bits` (LSB first) as a hex string, most significant digit first.
fn hex(bits: &[bool]) -> String {
    bits.chunks(4).rev().map(|c| char::from_digit(c.iter().enumerate().map(|(i, &b)| (b as u32) << i).sum(), 16).unwrap()).collect()
}

/// Every driver wire of the placed design's LUTs and pads, by net.
fn drivers(placed: &helion_ecp5::place::PlacedEcp5) -> HashMap<String, W> {
    let dev = helion_ecp5::Device::global().unwrap();
    let mut m = HashMap::new();
    for l in &placed.luts {
        let idx = u32::from(l.site.site.as_bytes()[6] - b'A') * 2 + u32::from(l.half);
        m.insert(l.output.clone(), (l.site.tile_row, l.site.tile_col, format!("F{idx}_SLICE")));
    }
    for io in placed.ios.iter().filter(|i| i.dir == helion_ecp5::pack::IoDir::In) {
        let p = &dev.package_pins("CABGA381").unwrap()[&io.pin];
        m.insert(io.net.clone(), (p.row, p.col, format!("JPADDI{}_PIO", p.pio)));
    }
    m
}

#[test]
fn ramb18e1_builds_as_a_dp16kd_with_the_same_contents() {
    let mut d = Design::new("ramb");
    for (p, loc) in [("x0", "A9"), ("x1", "A10"), ("x2", "B12"), ("ck", "B11")] {
        pad(&mut d, p, loc, PortDir::In);
    }
    for (p, loc) in [("q0", "A12"), ("q1", "B13"), ("q2", "A14")] {
        pad(&mut d, p, loc, PortDir::Out);
    }
    let x = ["x0_i", "x1_i", "x2_i"];
    let init = |k: u64| (k + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    lut(&mut d, "u_one", &[], u64::MAX, "const1");
    lut(&mut d, "u_zero", &[], 0, "const0");
    lut(&mut d, "u_we", &x, init(99), "we");
    d.add_cell("u_ram", CellKind::Bram18e1 { read_width_a: 18, read_width_b: 4, write_width_a: 18, write_width_b: 4 });
    for (k, v) in [("RAM_MODE", "TDP"), ("WRITE_MODE_A", "READ_FIRST"), ("WRITE_MODE_B", "WRITE_FIRST"), ("DOA_REG", "1"), ("DOB_REG", "0")] {
        d.set_cell_attr("u_ram", k, v).unwrap();
    }
    // INIT_00: sixteen 16-bit words; INIT_01 continues; INITP_00: two
    // parity bits per 18-bit word.
    let mut data = vec![false; 512];
    let mut parity = vec![false; 256];
    for a in 0..32 {
        for b in 0..16 {
            data[a * 16 + b] = data16(a) >> b & 1 == 1;
        }
        for b in 0..2 {
            parity[a * 2 + b] = par2(a) >> b & 1 == 1;
        }
    }
    d.set_cell_attr("u_ram", "INIT_00", hex(&data[..256])).unwrap();
    d.set_cell_attr("u_ram", "INIT_01", format!("256'h{}", hex(&data[256..]))).unwrap();
    d.set_cell_attr("u_ram", "INITP_00", hex(&parity)).unwrap();
    // Port A: 18 bits, registered output.
    for (net, pin) in [("ck_i", "CLKARDCLK"), ("const1", "ENARDEN"), ("const1", "REGCEAREGCE"), ("const0", "RSTRAMARSTRAM"), ("const0", "RSTREGARSTREG"), ("we", "WEA0"), ("we", "WEA1")] {
        d.connect(net, "u_ram", pin);
    }
    for k in 0..14u64 {
        if k < 4 {
            d.connect("const1", "u_ram", &format!("ADDRARDADDR{k}"));
        } else {
            lut(&mut d, &format!("u_aa{k}"), &x, init(k), &format!("aa{k}"));
            d.connect(&format!("aa{k}"), "u_ram", &format!("ADDRARDADDR{k}"));
        }
    }
    for k in 0..18u64 {
        let pin = if k < 16 { format!("DIADI{k}") } else { format!("DIPADIP{}", k - 16) };
        lut(&mut d, &format!("u_di{k}"), &x, init(20 + k), &format!("di{k}"));
        d.connect(&format!("di{k}"), "u_ram", &pin);
        let pin = if k < 16 { format!("DOADO{k}") } else { format!("DOPADOP{}", k - 16) };
        d.connect(&format!("doa{k}"), "u_ram", &pin);
    }
    // Port B: 4 bits, read only.
    for (net, pin) in [("ck_i", "CLKBWRCLK"), ("const1", "ENBWREN"), ("const0", "WEBWE0"), ("const0", "WEBWE1"), ("const0", "RSTRAMB")] {
        d.connect(net, "u_ram", pin);
    }
    for k in 0..14u64 {
        if k < 2 {
            d.connect("const1", "u_ram", &format!("ADDRBWRADDR{k}"));
        } else {
            lut(&mut d, &format!("u_ab{k}"), &x, init(50 + k), &format!("ab{k}"));
            d.connect(&format!("ab{k}"), "u_ram", &format!("ADDRBWRADDR{k}"));
        }
    }
    for k in 0..4 {
        d.connect(&format!("dob{k}"), "u_ram", &format!("DOBDO{k}"));
    }
    let xor6 = 0x6996_9669_9669_6996u64;
    lut(&mut d, "u_q0", &["doa0", "doa8", "doa9", "doa16", "doa17", "doa3"], xor6, "q0_o");
    lut(&mut d, "u_q1", &["doa4", "doa5", "doa6", "doa7", "doa10", "doa15"], xor6, "q1_o");
    lut(&mut d, "u_q2", &["dob0", "dob1", "dob2", "dob3"], xor6, "q2_o");

    let b = Ecp5Backend::open("LFE5U-85F").unwrap();
    let placed = b.place(&b.pack(&d).unwrap()).unwrap();
    let cfg = b.bitstream(&b.route(&placed).unwrap()).unwrap().textcfg;
    let ebr = &placed.ebrs[0];
    let site = &ebr.site.site;
    for e in [
        "DP16KD.DATA_WIDTH_A 18",
        "DP16KD.DATA_WIDTH_B 4",
        "DP16KD.WRITEMODE_A READBEFOREWRITE",
        "DP16KD.WRITEMODE_B WRITETHROUGH",
        "REGMODE_A OUTREG",
        "REGMODE_B NOREG",
        "RESETMODE SYNC",
    ] {
        assert!(cfg.contains(&format!("enum: {site}.{e}\n")), "no {site}.{e}");
    }

    // The image the bitstream carries, read back as 9-bit words.
    let img: Vec<u32> = cfg
        .split(".bram_init ")
        .nth(1)
        .expect("a .bram_init section")
        .lines()
        .skip(1)
        .take_while(|l| !l.is_empty() && !l.starts_with('.'))
        .flat_map(|l| l.split_whitespace().map(|w| u32::from_str_radix(w, 16).unwrap()))
        .collect();
    assert_eq!(img.len(), 2048);
    // Port A (x18): address a is image words 2a (DIA0..8: data byte 0 and
    // its parity) and 2a+1 (DIA9..17).
    for a in 0..32 {
        let word18 = u64::from(img[2 * a]) | u64::from(img[2 * a + 1]) << 9;
        let want = (data16(a) & 0xFF) | (par2(a) & 1) << 8 | (data16(a) >> 8) << 9 | (par2(a) >> 1) << 17;
        assert_eq!(word18, want, "port A word {a}");
    }
    // Port B (x4): nibble n of the data, eight data bits a word.
    for n in 0..128 {
        let got = (img[n / 2] >> (4 * (n % 2))) & 0xF;
        let want = (data16(n / 4) >> (4 * (n % 4))) & 0xF;
        assert_eq!(u64::from(got), want, "port B nibble {n}");
    }
    assert!(img[64..].iter().all(|&w| w == 0), "nothing beyond the INIT given");

    // Every DP16KD input pin the mapping connected walks back to its driver.
    let db = Db::new();
    let arcs = db.arcs_of(&cfg);
    let drv = drivers(&placed);
    let mut n = 0;
    for (pin, net) in ebr.pins.iter().filter(|(p, _)| !p.starts_with("DO")) {
        let w = (ebr.site.tile_row, ebr.site.bel_col as u32, format!("J{pin}_EBR"));
        let src = db.sources(&arcs, &w);
        assert!(src.contains(&drv[net]), "{pin} (net {net}) reaches {src:?}, not {:?}", drv[net]);
        n += 1;
    }
    eprintln!("xilinx_blocks: RAMB18E1 as DP16KD x18/x4, 64 words decode back, {n} input pins walk to their drivers");
    assert!(n >= 10 + 18 + 12 + 8, "{n}");
}

#[test]
fn dsp48e1_multiply_builds_as_a_mult18x18d_with_its_operands_routed() {
    let mut d = Design::new("dsp");
    for (p, loc) in [("x0", "A9"), ("x1", "A10"), ("x2", "B12"), ("ck", "B11")] {
        pad(&mut d, p, loc, PortDir::In);
    }
    for (p, loc) in [("q0", "A12"), ("q1", "B13"), ("q2", "A14")] {
        pad(&mut d, p, loc, PortDir::Out);
    }
    let x = ["x0_i", "x1_i", "x2_i"];
    let init = |k: u64| (k + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    d.add_cell("u_dsp", CellKind::Dsp48e1 { opmode: 0b000_0101, alumode: 0 });
    for (k, v) in [("AREG", "0"), ("BREG", "0"), ("MREG", "0"), ("PREG", "1")] {
        d.set_cell_attr("u_dsp", k, v).unwrap();
    }
    for k in 0..9u64 {
        lut(&mut d, &format!("u_a{k}"), &x, init(k), &format!("a{k}"));
        d.connect(&format!("a{k}"), "u_dsp", &format!("A{k}"));
        lut(&mut d, &format!("u_b{k}"), &x, init(30 + k), &format!("b{k}"));
        d.connect(&format!("b{k}"), "u_dsp", &format!("B{k}"));
    }
    d.connect("ck_i", "u_dsp", "CLK");
    for k in [0, 1, 2, 3, 17, 47] {
        d.connect(&format!("p{k}"), "u_dsp", &format!("P{k}"));
    }
    let xor6 = 0x6996_9669_9669_6996u64;
    lut(&mut d, "u_q0", &["p0", "p1", "p2", "p3"], xor6, "q0_o");
    lut(&mut d, "u_q1", &["p17"], xor6, "q1_o");
    lut(&mut d, "u_q2", &["p47"], xor6, "q2_o");

    let b = Ecp5Backend::open("LFE5U-85F").unwrap();
    let placed = b.place(&b.pack(&d).unwrap()).unwrap();
    let cfg = b.bitstream(&b.route(&placed).unwrap()).unwrap().textcfg;
    let dsp = &placed.dsps[0];
    assert!(cfg.contains(&format!("enum: {}.MODE MULT18X18D\n", dsp.site.site)));
    assert!(cfg.contains(&format!("enum: {}.REG_OUTPUT_CLK CLK0\n", dsp.site.site)), "PREG=1 is the output register");
    assert!(cfg.contains(&format!("enum: {}.REG_INPUTA_CLK NONE\n", dsp.site.site)));

    let db = Db::new();
    let arcs = db.arcs_of(&cfg);
    let drv = drivers(&placed);
    let at = |pin: &str| (dsp.site.tile_row, dsp.site.bel_col as u32, format!("J{pin}_MULT18"));
    // Operands, clock and signs walk back to their drivers.
    let mut n = 0;
    for (pin, net) in dsp.pins.iter().filter(|(p, _)| !p.starts_with('P')) {
        let src = db.sources(&arcs, &at(pin));
        assert!(src.contains(&drv[net]), "{pin} (net {net}) reaches {src:?}, not {:?}", drv[net]);
        n += 1;
    }
    assert_eq!(n, 9 + 9 + 2 + 2, "A0..8, B0..8, CLK0 and CE0 (the output register), SIGNEDA, SIGNEDB: {:?}", dsp.pins);
    let signs: Vec<&str> = ["SIGNEDA", "SIGNEDB"].iter().map(|s| dsp.pins.iter().find(|(p, _)| p == s).unwrap().1.as_str()).collect();
    assert_eq!(signs, ["$const$0", "$const$1"], "A unsigned (nothing above bit 17), B signed");
    // The product reaches its loads; P47 is P35's sign through a LUT.
    let lut_in = |name: &str| {
        let l = placed.luts.iter().find(|l| l.name.starts_with(name)).unwrap();
        let idx = u32::from(l.site.site.as_bytes()[6] - b'A') * 2 + u32::from(l.half);
        (l.site.tile_row, l.site.tile_col, format!("A{idx}"), l.inputs[0].clone())
    };
    let (r, c, w, net) = lut_in("u_q1");
    assert_eq!(net.as_deref(), Some("p17"));
    assert!(db.sources(&arcs, &(r, c, w)).contains(&at("P17")));
    let (r, c, w, net) = lut_in("u_dsp$sx");
    assert_eq!(net.as_deref(), Some("u_dsp$p35"));
    assert!(db.sources(&arcs, &(r, c, w)).contains(&at("P35")), "the sign-extension LUT reads P35");
    eprintln!("xilinx_blocks: DSP48E1 P = A*B as MULT18X18D, {n} input pins walk to their drivers, P17 and P35 reach their loads");
}

#[test]
fn xilinx_blocks_map_byte_we_sdp_and_blackbox_to_ecp5() {
    let b = Ecp5Backend::open("LFE5U-85F").unwrap();

    // 1. Byte-WE (WEA0 / WEA1 distinct nets): DP16KD ADA0=we0, ADA1=we1, WEA=we0|we1
    let mut d = Design::new("be");
    d.add_cell(
        "u_ram",
        CellKind::Bram18e1 {
            read_width_a: 18,
            read_width_b: 18,
            write_width_a: 18,
            write_width_b: 18,
        },
    );
    d.connect("we0", "u_ram", "WEA0");
    d.connect("we1", "u_ram", "WEA1");
    let p = b.pack(&d).expect("byte-WE DP16KD");
    assert_eq!(p.rams.len(), 1);
    assert_eq!(p.rams[0].mode, "DP16KD");
    assert!(p.rams[0].pins.iter().any(|(pin, n)| pin == "ADA0" && n == "we0"));
    assert!(p.rams[0].pins.iter().any(|(pin, n)| pin == "ADA1" && n == "we1"));
    assert!(p.luts.iter().any(|l| l.init == 0xEEEE));

    // 2. 36-bit SDP (RAM_MODE=SDP): PDPW16KD width 36 with full ADDRBWRADDR5..13 -> ADA5..13
    let mut d = Design::new("sdp");
    d.add_cell(
        "u_ram",
        CellKind::Bram18e1 {
            read_width_a: 36,
            read_width_b: 0,
            write_width_a: 0,
            write_width_b: 36,
        },
    );
    d.set_cell_attr("u_ram", "RAM_MODE", "SDP").unwrap();
    for k in 5..14 {
        d.connect(&format!("ra{k}"), "u_ram", &format!("ADDRARDADDR{k}"));
        d.connect(&format!("wa{k}"), "u_ram", &format!("ADDRBWRADDR{k}"));
    }
    d.connect("di0", "u_ram", "DIADI0");
    d.connect("do0", "u_ram", "DOADO0");
    let p = b.pack(&d).expect("36-bit SDP maps to PDPW16KD");
    assert_eq!(p.rams.len(), 1);
    assert_eq!(p.rams[0].mode, "PDPW16KD");
    assert_eq!(p.rams[0].data_width_a, 36);
    for k in 5..14 {
        assert!(
            p.rams[0].pins.iter().any(|(pin, n)| pin == &format!("ADA{k}") && n == &format!("wa{k}")),
            "missing ADA{k}=wa{k} in {:?}",
            p.rams[0].pins
        );
        assert!(
            p.rams[0].pins.iter().any(|(pin, n)| pin == &format!("ADB{k}") && n == &format!("ra{k}")),
            "missing ADB{k}=ra{k} in {:?}",
            p.rams[0].pins
        );
    }

    // 3. Black-box RAMB18E1 & 18x18 plain-multiply DSP48E1 pack cleanly
    let mut d = Design::new("bb");
    d.add_cell("u_bb_ram", CellKind::BlackBox { module: helion_ir::intern("RAMB18E1") });
    d.set_cell_attr("u_bb_ram", "READ_WIDTH_A", "9").unwrap();
    d.set_cell_attr("u_bb_ram", "WRITE_WIDTH_A", "9").unwrap();
    d.connect("clk", "u_bb_ram", "CLKARDCLK");
    d.connect("a3", "u_bb_ram", "ADDRARDADDR3");
    d.add_cell("u_bb_dsp", CellKind::BlackBox { module: helion_ir::intern("DSP48E1") });
    d.set_cell_attr("u_bb_dsp", "OPMODE", "0b0000101").unwrap();
    d.connect("a0", "u_bb_dsp", "A0");
    d.connect("b0", "u_bb_dsp", "B0");
    d.connect("p0", "u_bb_dsp", "P0");
    let p = b.pack(&d).expect("black-box RAMB18E1 and plain DSP48E1 map");
    assert_eq!(p.rams.len(), 1);
    assert_eq!(p.dsps.len(), 1);
}

#[test]
fn xilinx_blocks_without_an_ecp5_equivalent_are_refused_by_name() {
    let b = Ecp5Backend::open("LFE5U-85F").unwrap();
    let err = |d: &Design| b.pack(d).err().expect("refused");
    let mut d = Design::new("c");
    d.add_cell("u_dsp", CellKind::Dsp48e1 { opmode: 0b011_0101, alumode: 0 });
    d.connect("a", "u_dsp", "A0");
    let e = err(&d);
    assert!(e.contains("u_dsp") && e.contains("OPMODE 0110101"), "{e}");

    let mut d = Design::new("wide_dsp");
    d.add_cell("u_wide", CellKind::Dsp48e1 { opmode: 0b000_0101, alumode: 0 });
    d.connect("a0", "u_wide", "A0");
    d.connect("a20", "u_wide", "A20");
    d.connect("b0", "u_wide", "B0");
    let e = err(&d);
    assert!(e.contains("u_wide") && e.contains("wide A operand"), "{e}");

    let mut d = Design::new("dp");
    d.add_cell("u_dsp", CellKind::Dsp48e1 { opmode: 0b000_0101, alumode: 0 });
    d.set_cell_attr("u_dsp", "USE_DPORT", "TRUE").unwrap();
    d.connect("a", "u_dsp", "A0");
    let e = err(&d);
    assert!(e.contains("u_dsp") && e.contains("USE_DPORT"), "{e}");

    let mut d = Design::new("asym");
    d.add_cell(
        "u_ram",
        CellKind::Bram18e1 {
            read_width_a: 18,
            read_width_b: 9,
            write_width_a: 9,
            write_width_b: 9,
        },
    );
    d.connect("a5", "u_ram", "ADDRARDADDR5");
    let e = err(&d);
    assert!(e.contains("u_ram") && e.contains("reading 18 bits and writing 9"), "{e}");
}

#[test]
fn xilinx_blocks_byte_we_sdp_and_blackbox_dsp_emit_valid_ecp5_textcfg() {
    let b = Ecp5Backend::open("LFE5U-85F").unwrap();
    let mut d = Design::new("xil_ecp5_e2e");

    for net in ["a0", "b0", "we0", "we1", "di0"] {
        d.add_cell(&format!("u_src_{net}"), CellKind::Lut6 { init: 0 });
        d.connect(net, &format!("u_src_{net}"), "O");
    }
    for k in 5..14 {
        let ra = format!("ra{k}");
        let wa = format!("wa{k}");
        d.add_cell(&format!("u_src_{ra}"), CellKind::Lut6 { init: 0 });
        d.connect(&ra, &format!("u_src_{ra}"), "O");
        d.add_cell(&format!("u_src_{wa}"), CellKind::Lut6 { init: 0 });
        d.connect(&wa, &format!("u_src_{wa}"), "O");
    }

    // 1. Plain 18x18 BlackBox DSP48E1 -> MULT18X18D
    d.add_cell("u_dsp", CellKind::BlackBox { module: helion_ir::intern("DSP48E1") });
    d.set_cell_attr("u_dsp", "OPMODE", "7'b0000101").unwrap();
    d.connect("a0", "u_dsp", "A0");
    d.connect("b0", "u_dsp", "B0");
    d.connect("p0", "u_dsp", "P0");
    d.add_cell("u_sink_p", CellKind::Lut6 { init: 0xAAAA_AAAA_AAAA_AAAA });
    d.connect("p0", "u_sink_p", "I0");
    d.connect("p_out", "u_sink_p", "O");

    // 2. Byte-WE 18-bit DP16KD
    d.add_cell(
        "u_ram_be",
        CellKind::Bram18e1 {
            read_width_a: 18,
            read_width_b: 18,
            write_width_a: 18,
            write_width_b: 18,
        },
    );
    d.connect("we0", "u_ram_be", "WEA0");
    d.connect("we1", "u_ram_be", "WEA1");
    d.connect("ra5", "u_ram_be", "ADDRARDADDR5");
    d.connect("di0", "u_ram_be", "DIADI0");
    d.connect("do_be0", "u_ram_be", "DOADO0");

    // 3. 36-bit SDP BRAM18E1 (PDPW16KD) with all address lines 5..13 connected & routed
    d.add_cell(
        "u_ram_sdp",
        CellKind::Bram18e1 {
            read_width_a: 36,
            read_width_b: 0,
            write_width_a: 0,
            write_width_b: 36,
        },
    );
    d.set_cell_attr("u_ram_sdp", "RAM_MODE", "SDP").unwrap();
    for k in 5..14 {
        d.connect(&format!("ra{k}"), "u_ram_sdp", &format!("ADDRARDADDR{k}"));
        d.connect(&format!("wa{k}"), "u_ram_sdp", &format!("ADDRBWRADDR{k}"));
    }
    d.connect("di0", "u_ram_sdp", "DIADI0");
    d.connect("do_sdp0", "u_ram_sdp", "DOADO0");

    let packed = b.pack(&d).expect("pack succeeds");
    assert_eq!(packed.dsps.len(), 1);
    assert_eq!(packed.rams.len(), 2);

    let placed = b.place(&packed).expect("place succeeds");
    let routed = b.route(&placed).expect("route succeeds");
    let bs = b.bitstream(&routed).expect("bitstream succeeds");
    let cfg = bs.textcfg;

    let sdp_ebr = placed.ebrs.iter().find(|e| e.name == "u_ram_sdp").expect("placed sdp ebr");
    for k in 5..14 {
        assert!(
            sdp_ebr.pins.iter().any(|(pin, n)| pin == &format!("ADA{k}") && n == &format!("wa{k}")),
            "placed sdp missing ADA{k}=wa{k}"
        );
        assert!(
            sdp_ebr.pins.iter().any(|(pin, n)| pin == &format!("ADB{k}") && n == &format!("ra{k}")),
            "placed sdp missing ADB{k}=ra{k}"
        );
        let wa_routed = routed.nets.iter().find(|n| n.name == format!("wa{k}")).expect("wa routed");
        assert!(
            wa_routed.sinks.iter().any(|s| s.load == format!("u_ram_sdp.ADA{k}")),
            "missing routed sink u_ram_sdp.ADA{k}"
        );
        let ra_routed = routed.nets.iter().find(|n| n.name == format!("ra{k}")).expect("ra routed");
        assert!(
            ra_routed.sinks.iter().any(|s| s.load == format!("u_ram_sdp.ADB{k}")),
            "missing routed sink u_ram_sdp.ADB{k}"
        );
    }

    assert!(cfg.contains("MULT18"), "textcfg missing MULT18:\n{cfg}");
    assert!(cfg.contains("DP16KD"), "textcfg missing DP16KD:\n{cfg}");
    assert!(cfg.contains("PDPW16KD") || cfg.contains("DATA_WIDTH_R.36"), "textcfg missing 36-bit SDP:\n{cfg}");

    // Optional external cross-check when `ecppack` + `ecpunpack` are installed.
    let find_bin = |name: &str| -> Option<std::path::PathBuf> {
        std::env::var_os("PATH")
            .into_iter()
            .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
            .map(|d| d.join(name))
            .find(|p| p.is_file())
    };
    if let (Some(ecppack), Some(ecpunpack)) = (find_bin("ecppack"), find_bin("ecpunpack")) {
        let dir = std::env::temp_dir().join("helion_ecp5_xil_guard");
        let _ = std::fs::create_dir_all(&dir);
        let cfg_p = dir.join("design.config");
        let bit_p = dir.join("design.bit");
        let unpack_p = dir.join("unpacked.config");
        std::fs::write(&cfg_p, &cfg).unwrap();
        let st = std::process::Command::new(ecppack)
            .args([cfg_p.to_str().unwrap(), bit_p.to_str().unwrap()])
            .status()
            .unwrap();
        assert!(st.success(), "ecppack failed on emitted textcfg");
        let st2 = std::process::Command::new(ecpunpack)
            .args([bit_p.to_str().unwrap(), unpack_p.to_str().unwrap()])
            .status()
            .unwrap();
        assert!(st2.success(), "ecpunpack failed");
        let _ = std::fs::remove_dir_all(&dir);
    } else {
        eprintln!("SKIP ecppack/ecpunpack cross-check: binaries not installed on PATH");
    }
}
