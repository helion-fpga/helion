//! The congested design of `helion-targets/tests/family_congestion.rs`
//! for the iCE40 flow alone: the same generator, synthesized by the same
//! front end (`helion_sv::synth_sv`), pinned and padded the way
//! `helion_targets::implement_view` does it.

use helion_ir::{intern, resolve, CellKind, Design, PortDir};

/// As `family_congestion::congested_sv`.
pub fn congested_sv(n: usize) -> String {
    let mut s = format!("module congest (input wire clk, input wire rst, output wire q);\n    reg [{}:0] r;\n    always @(posedge clk) begin\n        if (rst) r <= {{{n}{{1'b1}}}};\n        else begin\n", n - 1);
    for i in 0..n {
        let t: Vec<String> = [37usize, 101, 53, 211, 13].iter().zip([1usize, 7, 3, 5, 11]).map(|(m, a)| format!("r[{}]", (i * m + a) % n)).collect();
        s.push_str(&format!("            r[{i}] <= {} ^ {} ^ {} ^ ({} & {});\n", t[0], t[1], t[2], t[3], t[4]));
    }
    s.push_str("        end\n    end\n    assign q = r[0];\nendmodule\n");
    s
}

/// As `helion_targets::insert_io_buffers` for this design's three ports.
fn pads(d: &mut Design) {
    let ports: Vec<(String, PortDir)> = d.ports.iter().map(|p| (resolve(p.name).to_string(), p.dir)).collect();
    for (port, dir) in ports {
        let Some(ni) = d.nets.iter().position(|n| resolve(n.name) == port) else { continue };
        if d.nets[ni].endpoints.iter().any(|e| resolve(e.pin) == "PAD") {
            continue;
        }
        let inner = format!("{port}$pad");
        d.nets[ni].name = intern(&inner);
        d.rebuild_indexes();
        let cell = format!("{port}$io");
        if dir == PortDir::Out {
            d.add_cell(&cell, CellKind::IobOut);
            d.connect(&inner, &cell, "I");
        } else if port == "clk" {
            d.add_cell(&cell, CellKind::IobIn);
            d.connect("clk$raw", &cell, "O");
            d.add_cell("clk$gb", CellKind::ClockBuf);
            d.connect("clk$raw", "clk$gb", "I");
            d.connect(&inner, "clk$gb", "O");
        } else {
            d.add_cell(&cell, CellKind::IobIn);
            d.connect(&inner, &cell, "O");
        }
        d.connect(&port, &cell, "PAD");
    }
}

/// The congested design, synthesized and pinned like the targets test.
pub fn congested_design(n: usize) -> Design {
    let mut d = helion_sv::synth_sv(&congested_sv(n), "congest.sv").expect("synthesis");
    for p in d.ports.iter_mut() {
        let pin = match resolve(p.name) {
            "clk" => "J3",
            "rst" => "B4",
            _ => "B5",
        };
        p.attrs.set("LOC", pin);
    }
    pads(&mut d);
    d
}
