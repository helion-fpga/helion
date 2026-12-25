//! Language semantics of the v2 front end, checked without outside tools:
//! each design is synthesized and its netlist is evaluated against the
//! function the SystemVerilog standard defines, over every input value (or
//! many random ones) and, for sequential designs, cycle by cycle.
//!
//! `tools/svcheck` does the same against a reference simulator for whole
//! designs; these tests pin the individual rules.

use helion_ir::{resolve, CellKind, Design, PortDir};
use std::collections::HashMap;

struct Sim {
    luts: Vec<(u64, [Option<String>; 6], String)>,
    ffs: Vec<(String, String)>,
    /// (gate, D, Q) of each latch: Q follows D while the gate is 1.
    latches: Vec<(String, String, String)>,
    outs: Vec<(String, u32, String)>,
    val: HashMap<String, bool>,
}

impl Sim {
    fn new(d: &Design) -> Self {
        let pins = d.pin_index();
        let net = |cell: &str, pin: &str| pins.net_on(cell, pin).map(|n| resolve(n).to_string());
        let mut s = Sim { luts: vec![], ffs: vec![], latches: vec![], outs: vec![], val: HashMap::new() };
        for c in &d.cells {
            let name = resolve(c.name);
            match c.kind {
                CellKind::Lut6 { init } => {
                    let ins: [Option<String>; 6] = std::array::from_fn(|i| net(name, &format!("I{i}")));
                    s.luts.push((init, ins, net(name, "O").expect("LUT output")));
                }
                CellKind::Hff if c.attrs.get("LATCH").is_some() => {
                    s.latches.push((net(name, "CLK").expect("gate"), net(name, "D").expect("D"), net(name, "Q").expect("Q")))
                }
                CellKind::Hff => s.ffs.push((net(name, "D").expect("D"), net(name, "Q").expect("Q"))),
                CellKind::IobOut => {
                    let port = c.attrs.get("PORT").expect("PORT").to_string();
                    let bit: u32 = c.attrs.get("BIT").expect("BIT").parse().unwrap();
                    s.outs.push((port, bit, net(name, "I").expect("pad source")));
                }
                _ => panic!("unexpected cell kind in {name}"),
            }
        }
        s
    }
    fn set(&mut self, port: &str, w: u32, v: u64) {
        for i in 0..w {
            let name = if w == 1 { port.to_string() } else { format!("{port}_{i}") };
            self.val.insert(name, (v >> i) & 1 == 1);
        }
    }
    fn settle(&mut self) {
        for _ in 0..1000 {
            let mut changed = false;
            for (init, ins, o) in &self.luts {
                let mut a = 0u64;
                for (i, n) in ins.iter().enumerate() {
                    if n.as_ref().map(|n| self.val.get(n).copied().unwrap_or(false)).unwrap_or(false) {
                        a |= 1 << i;
                    }
                }
                let v = (init >> a) & 1 == 1;
                if self.val.insert(o.clone(), v) != Some(v) {
                    changed = true;
                }
            }
            if changed {
                continue;
            }
            // The LUTs are stable: only now does an open latch pass its input.
            for (g, d, q) in &self.latches {
                let v = self.val.get(d).copied().unwrap_or(false);
                if self.val.get(g).copied().unwrap_or(false) && self.val.insert(q.clone(), v) != Some(v) {
                    changed = true;
                }
            }
            if !changed {
                return;
            }
        }
        panic!("netlist does not settle");
    }
    fn clock(&mut self) {
        let next: Vec<(String, bool)> = self.ffs.iter().map(|(d, q)| (q.clone(), self.val.get(d).copied().unwrap_or(false))).collect();
        for (q, v) in next {
            self.val.insert(q, v);
        }
    }
    fn get(&self, port: &str) -> u64 {
        let mut v = 0;
        for (p, bit, net) in &self.outs {
            if p == port && self.val.get(net).copied().unwrap_or(false) {
                v |= 1 << bit;
            }
        }
        v
    }
}

fn synth(src: &str) -> (Design, Vec<String>) {
    let s = helion_sv::synth_sv_v2(src, "t.sv", None).unwrap_or_else(|e| panic!("synthesis failed: {e}"));
    (s.design, s.warnings)
}

fn widths(d: &Design, src: &str) -> Vec<(String, u32)> {
    // Input widths from the header text: `input [signed] [N:0] name`.
    let mut out = Vec::new();
    for p in d.ports.iter().filter(|p| p.dir == PortDir::In) {
        let name = resolve(p.name).to_string();
        let w = src
            .split(|c| c == ',' || c == '(' || c == ')')
            .find(|seg| seg.split_whitespace().last() == Some(name.as_str()) && seg.contains("input"))
            .and_then(|seg| seg.split('[').nth(1).and_then(|r| r.split(':').next()).and_then(|n| n.trim().parse::<u32>().ok()))
            .map(|hi| hi + 1)
            .unwrap_or(1);
        out.push((name, w));
    }
    out
}

/// Check a combinational design against `f(inputs) -> outputs` over all
/// input values (inputs total at most 16 bits).
fn comb(src: &str, f: impl Fn(&HashMap<String, u64>) -> Vec<(&'static str, u64)>) {
    let (d, _) = synth(src);
    let ins = widths(&d, src);
    let total: u32 = ins.iter().map(|i| i.1).sum();
    assert!(total <= 16, "too many input bits for exhaustive check");
    let mut sim = Sim::new(&d);
    for x in 0..(1u64 << total) {
        let mut vals = HashMap::new();
        let mut sh = 0;
        for (name, w) in &ins {
            let v = (x >> sh) & ((1 << w) - 1);
            sh += w;
            sim.set(name, *w, v);
            vals.insert(name.clone(), v);
        }
        sim.settle();
        for (port, want) in f(&vals) {
            assert_eq!(sim.get(port), want, "{port} for inputs {vals:?}");
        }
    }
}

fn sx(v: u64, w: u32) -> i64 {
    ((v << (64 - w)) as i64) >> (64 - w)
}

#[test]
fn addition_is_sized_by_its_context() {
    // The sum is 5 bits wide because the target is: the carry is kept.
    comb("module t(input [3:0] a, input [3:0] b, output [4:0] s, output [3:0] n); assign s = a + b; assign n = a + b; endmodule", |v| {
        vec![("s", v["a"] + v["b"]), ("n", (v["a"] + v["b"]) & 15)]
    });
}

#[test]
fn comparison_operands_are_self_determined() {
    // (a + b) is 4 bits inside the comparison: the carry is lost there.
    comb("module t(input [3:0] a, input [3:0] b, output y, output z); assign y = (a + b) == 4'd0; assign z = (a + b + 5'd0) == 5'd16; endmodule", |v| {
        vec![("y", (((v["a"] + v["b"]) & 15) == 0) as u64), ("z", ((v["a"] + v["b"]) == 16) as u64)]
    });
}

#[test]
fn signedness_needs_every_operand_signed() {
    comb(
        "module t(input signed [3:0] a, input signed [3:0] b, input [3:0] u, output lt, output mix, output [7:0] ext, output [7:0] uext, output [3:0] sra, output [3:0] srl);
           assign lt = a < b;
           assign mix = a < u;          // unsigned comparison: u is unsigned
           assign ext = a;              // sign-extended
           assign uext = a + u;         // zero-extended: one operand is unsigned
           assign sra = a >>> 1;
           assign srl = u >>> 1;
         endmodule",
        |v| {
            let (a, b, u) = (v["a"], v["b"], v["u"]);
            vec![
                ("lt", (sx(a, 4) < sx(b, 4)) as u64),
                ("mix", (a < u) as u64),
                ("ext", (sx(a, 4) as u64) & 0xff),
                ("uext", (a + u) & 0xff),
                ("sra", ((sx(a, 4) >> 1) as u64) & 15),
                ("srl", u >> 1),
            ]
        },
    );
}

#[test]
fn casts_and_system_functions() {
    comb(
        "module t(input [3:0] a, input [3:0] b, output [7:0] s, output [7:0] w, output lt, output [2:0] ones, output oh);
           assign s = $signed(a) * $signed(b);
           assign w = 8'(a) << 4;
           assign lt = signed'(a) < signed'(b);
           assign ones = $countones(a);
           assign oh = $onehot(b);
         endmodule",
        |v| {
            let (a, b) = (v["a"], v["b"]);
            vec![
                ("s", ((sx(a, 4) * sx(b, 4)) as u64) & 0xff),
                ("w", (a << 4) & 0xff),
                ("lt", (sx(a, 4) < sx(b, 4)) as u64),
                ("ones", a.count_ones() as u64),
                ("oh", (b.count_ones() == 1) as u64),
            ]
        },
    );
}

#[test]
fn division_and_modulo() {
    comb(
        "module t(input [4:0] a, input [2:0] b, input signed [3:0] p, input signed [2:0] q, output [4:0] d, output [4:0] m, output signed [3:0] sd, output signed [3:0] sm);
           assign d = a / b; assign m = a % b; assign sd = p / q; assign sm = p % q;
         endmodule",
        |v| {
            let (a, b, p, q) = (v["a"], v["b"], sx(v["p"], 4), sx(v["q"], 3));
            let mut out = vec![];
            if b != 0 {
                out.push(("d", a / b));
                out.push(("m", a % b));
            }
            if q != 0 {
                out.push(("sd", (p.wrapping_div(q) as u64) & 15));
                out.push(("sm", (p.wrapping_rem(q) as u64) & 15));
            }
            out
        },
    );
}

#[test]
fn shifts_selects_and_concatenation() {
    comb(
        "module t(input [7:0] a, input [2:0] n, output [7:0] l, output [7:0] r, output b, output [3:0] up, output [3:0] dn, output [15:0] rep);
           assign l = a << n; assign r = a >> n; assign b = a[n];
           assign up = a[n +: 4]; assign dn = a[n -: 4];
           assign rep = {2{a[3:0], ~a[7:4]}};
         endmodule",
        |v| {
            let (a, n) = (v["a"], v["n"]);
            let part = |lo: i64| -> u64 { (0..4).map(|i| if lo + i >= 0 && lo + i < 8 { ((a >> (lo + i)) & 1) << i } else { 0 }).sum() };
            let unit = ((a & 15) << 4) | (!(a >> 4) & 15);
            let mut out = vec![("l", (a << n) & 0xff), ("r", a >> n), ("b", (a >> n) & 1), ("rep", (unit << 8) | unit)];
            if n <= 4 {
                out.push(("up", part(n as i64)));
            }
            if n >= 3 {
                out.push(("dn", part(n as i64 - 3)));
            }
            out
        },
    );
}

#[test]
fn case_variants_and_priority() {
    comb(
        "module t(input [3:0] a, input [1:0] s, output reg [1:0] z, output reg [3:0] m, output reg p);
           always @* begin
             casez (a)
               4'b1???: z = 2'd3;
               4'b01??: z = 2'd2;
               4'b001?: z = 2'd1;
               default: z = 2'd0;
             endcase
           end
           always_comb begin
             m = 4'd0;
             unique case (s)
               2'd0: m = a;
               2'd1: m = ~a;
               2'd2: m = {a[0], a[3:1]};
               2'd3: m = a + 4'd1;
             endcase
           end
           always_comb begin
             p = 1'b0;
             case (1'b1)
               a[0]: p = s[0];
               a[1]: p = s[1];
               a[2]: p = 1'b1;
             endcase
           end
         endmodule",
        |v| {
            let (a, s) = (v["a"], v["s"]);
            let z = if a & 8 != 0 { 3 } else if a & 4 != 0 { 2 } else if a & 2 != 0 { 1 } else { 0 };
            let m = match s {
                0 => a,
                1 => !a & 15,
                2 => ((a & 1) << 3) | (a >> 1),
                _ => (a + 1) & 15,
            };
            let p = if a & 1 != 0 { s & 1 } else if a & 2 != 0 { (s >> 1) & 1 } else if a & 4 != 0 { 1 } else { 0 };
            vec![("z", z), ("m", m), ("p", p)]
        },
    );
}

#[test]
fn loops_functions_and_early_return() {
    comb(
        "module t(input [7:0] a, output [3:0] first, output [3:0] cnt, output [7:0] rev);
           function automatic logic [3:0] lowest(input logic [7:0] x);
             for (int i = 0; i < 8; i++) if (x[i]) return 4'(i);
             return 4'd15;
           endfunction
           function automatic logic [3:0] count(input logic [7:0] x);
             logic [3:0] n;
             n = 0;
             for (int i = 0; i < 8; i++) begin
               if (!x[i]) continue;
               n++;
             end
             return n;
           endfunction
           logic [7:0] r;
           always_comb for (int i = 0; i < 8; i++) r[i] = a[7 - i];
           assign first = lowest(a);
           assign cnt = count(a);
           assign rev = r;
         endmodule",
        |v| {
            let a = v["a"];
            vec![
                ("first", if a == 0 { 15 } else { a.trailing_zeros() as u64 }),
                ("cnt", a.count_ones() as u64),
                ("rev", (a as u8).reverse_bits() as u64),
            ]
        },
    );
}

#[test]
fn structs_enums_packages_and_parameters() {
    comb(
        "package p;
           typedef enum logic [1:0] {ADD, SUB, AND_, XOR_} op_t;
           typedef struct packed { op_t op; logic [3:0] x; logic [3:0] y; } req_t;
           localparam int W = 4;
           function automatic logic [W-1:0] run(req_t r);
             unique case (r.op)
               ADD: return r.x + r.y;
               SUB: return r.x - r.y;
               AND_: return r.x & r.y;
               default: return r.x ^ r.y;
             endcase
           endfunction
         endpackage
         module child #(parameter int N = 2, parameter logic [3:0] K = 4'h5) (input logic [N-1:0] d, output logic [N-1:0] q);
           assign q = d ^ N'(K);
         endmodule
         module t import p::*; (input [9:0] bits, output [3:0] y, output [3:0] f, output [2:0] g);
           req_t r;
           assign r = bits;
           assign y = run(r);
           child #(.N(4), .K(4'hA)) u4 (.d(r.x), .q(f));
           child #(.N(3)) u3 (.d(r.y[2:0]), .q(g));
         endmodule",
        |v| {
            let b = v["bits"];
            let (op, x, y) = (b >> 8, (b >> 4) & 15, b & 15);
            let r = match op {
                0 => (x + y) & 15,
                1 => x.wrapping_sub(y) & 15,
                2 => x & y,
                _ => x ^ y,
            };
            vec![("y", r), ("f", x ^ 0xA), ("g", (y & 7) ^ 5)]
        },
    );
}

#[test]
fn arrays_generate_and_hierarchical_names() {
    comb(
        "module leaf(input [1:0] a, output [1:0] y); logic [1:0] t; assign t = a + 2'd1; assign y = t; endmodule
         module t(input [7:0] a, input [1:0] s, output [1:0] pick, output [1:0] deep, output [7:0] all);
           logic [3:0][1:0] words;
           logic [1:0] outs [4];
           assign words = a;
           for (genvar i = 0; i < 4; i++) begin : g
             leaf u (.a(words[i]), .y(outs[i]));
           end
           assign pick = outs[s];
           assign deep = g[2].u.t;
           assign all = {outs[3], outs[2], outs[1], outs[0]};
         endmodule",
        |v| {
            let (a, s) = (v["a"], v["s"]);
            let w = |i: u64| ((a >> (2 * i)) & 3) + 1 & 3;
            vec![("pick", w(s)), ("deep", w(2)), ("all", w(0) | (w(1) << 2) | (w(2) << 4) | (w(3) << 6))]
        },
    );
}

#[test]
fn registers_hold_enable_reset_and_initial_values() {
    let src = "module t(input clk, input rst, input en, input [3:0] d, output [3:0] q, output [3:0] c, output one);
                 logic [3:0] r, cnt;
                 logic init1 = 1'b1;
                 always_ff @(posedge clk) begin
                   if (rst) r <= 4'h9;
                   else if (en) r <= d;
                 end
                 always_ff @(posedge clk) cnt <= cnt + 4'd3;
                 always_ff @(posedge clk) if (en) init1 <= d[0];
                 assign q = r; assign c = cnt; assign one = init1;
               endmodule";
    let (d, _) = synth(src);
    let mut sim = Sim::new(&d);
    let (mut r, mut cnt, mut one) = (0u64, 0u64, 1u64);
    let mut x = 0x1234_5678_9abc_def1u64;
    for cycle in 0..400 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let (rst, en, dv) = (((x >> 5) & 15 == 0) as u64, (x >> 9) & 1, (x >> 12) & 15);
        sim.set("rst", 1, rst);
        sim.set("en", 1, en);
        sim.set("d", 4, dv);
        sim.settle();
        assert_eq!((sim.get("q"), sim.get("c"), sim.get("one")), (r, cnt, one), "cycle {cycle}");
        sim.clock();
        if rst == 1 {
            r = 9;
        } else if en == 1 {
            r = dv;
        }
        cnt = (cnt + 3) & 15;
        if en == 1 {
            one = dv & 1;
        }
    }
}

#[test]
fn memory_with_variable_index_and_blocking_temporaries() {
    let src = "module t(input clk, input we, input [1:0] wa, input [1:0] ra, input [3:0] wd, output [3:0] rd, output [4:0] acc);
                 logic [3:0] mem [0:3];
                 logic [4:0] sum;
                 always_ff @(posedge clk) begin
                   logic [4:0] tmp;
                   tmp = {1'b0, wd} + 5'd1;
                   if (we) mem[wa] <= wd;
                   sum <= sum + tmp;
                 end
                 assign rd = mem[ra]; assign acc = sum;
               endmodule";
    let (d, _) = synth(src);
    let mut sim = Sim::new(&d);
    let mut mem = [0u64; 4];
    let mut sum = 0u64;
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    for cycle in 0..400 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let (we, wa, ra, wd) = (x & 1, (x >> 1) & 3, (x >> 3) & 3, (x >> 5) & 15);
        sim.set("we", 1, we);
        sim.set("wa", 2, wa);
        sim.set("ra", 2, ra);
        sim.set("wd", 4, wd);
        sim.settle();
        assert_eq!((sim.get("rd"), sim.get("acc")), (mem[ra as usize], sum), "cycle {cycle}");
        sim.clock();
        if we == 1 {
            mem[wa as usize] = wd;
        }
        sum = (sum + wd + 1) & 31;
    }
}

#[test]
fn what_cannot_be_built_is_an_error_with_a_line() {
    let cases = [
        // A latch is built with a warning (G190); the old value inside an expression is not one.
        ("module t(input a, input en, output reg [1:0] q);\n always_comb begin\n  if (en) q = {a, a};\n  q = q + 2'd1;\n end\nendmodule", "latch"),
        ("module t(input a, output y);\n assign y = a;\n assign y = ~a;\nendmodule", "more than one driver"),
        // Combinational loops (G203) are built as kept LUTs (tested in v2_loops.rs) and checked at DRC/bitstream time.
        ("module t(input [3:0] a, output y);\n assign y = a[undefined_name];\nendmodule", "not declared"),
        ("module t(input a, output y);\n missing u (.x(a), .y(y));\nendmodule", "not defined"),
        ("module t(input [3:0] n, output reg [3:0] y);\n always_comb begin y = 0; for (int i = 0; i < n; i++) y = y + 1; end\nendmodule", "not constant"),
    ];
    for (src, want) in cases {
        let e = match helion_sv::synth_sv_v2(src, "t.sv", None) {
            Ok(_) => panic!("accepted: {src}"),
            Err(e) => e,
        };
        assert!(e.contains(want), "expected '{want}' in: {e}");
    }
    // Line numbers survive the preprocessor.
    let e = helion_sv::synth_sv_v2("`define W 4\nmodule t(input [`W-1:0] a, output y);\n\n assign y = nope;\nendmodule", "t.sv", None).err().expect("an undeclared name is an error");
    assert!(e.contains("line 4"), "{e}");
}

#[test]
fn macros_conditionals_and_predefined_synthesis() {
    comb(
        "`define OP(x, y) ((x) ^ (y))
         `ifdef SYNTHESIS
           `define K 4'h6
         `else
           `define K 4'h0
         `endif
         module t(input [3:0] a, input [3:0] b, output [3:0] y);
           assign y = `OP(a,
                          b) + `K;
         endmodule",
        |v| vec![("y", ((v["a"] ^ v["b"]) + 6) & 15)],
    );
}

/// One register assigned with `=` on some paths and `<=` on others in a
/// clocked block (Analog Devices' axi_dacfifo resets with `<=` and shifts
/// with `=`; Vivado builds it). A `<=` lands after every `=` of the time
/// step, so a path takes its `<=` value if one ran, else its last `=`.
#[test]
fn blocking_and_nonblocking_on_one_register() {
    let (d, _) = synth(
        "module m (input clk, rst, en, input [3:0] d, output [3:0] q, s, p);
           reg [3:0] sh, cnt, part;
           always @(posedge clk) begin
             if (rst) begin sh <= 4'd0; cnt <= 4'd9; part <= 4'd0; end
             else begin
               sh = {sh[2:0], d[0]};
               if (en) begin cnt = cnt + 4'd1; cnt = cnt + d; end
               part = d; part[0] <= en;
             end
           end
           assign q = sh; assign s = cnt; assign p = part;
         endmodule",
    );
    let mut sim = Sim::new(&d);
    let (mut sh, mut cnt, mut part) = (0u64, 0u64, 0u64);
    let mut x = 0x2545_f491_4f6c_dd1du64;
    for cycle in 0..400 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let (rst, en, dv) = (((x >> 5) & 7 == 0) as u64, (x >> 9) & 1, (x >> 12) & 15);
        sim.set("rst", 1, rst);
        sim.set("en", 1, en);
        sim.set("d", 4, dv);
        sim.settle();
        assert_eq!((sim.get("q"), sim.get("s"), sim.get("p")), (sh, cnt, part), "cycle {cycle}");
        sim.clock();
        if rst == 1 {
            (sh, cnt, part) = (0, 9, 0);
        } else {
            sh = ((sh << 1) | (dv & 1)) & 15;
            if en == 1 {
                cnt = (cnt + 1 + dv) & 15;
            }
            part = (dv & 14) | en;
        }
    }
    // G191 orders verified against Vivado 2017.3:
    // a: `q <= q + 1; q = 5;` -> `q_reg <= q + 1` (NBA overwrites blocking write at step end).
    {
        let (d, _) = synth("module m (input clk, output reg [3:0] q); always @(posedge clk) begin q <= q + 4'd1; q = 4'd5; end endmodule");
        let mut sim = Sim::new(&d);
        for expected in 0..10u64 {
            sim.settle();
            assert_eq!(sim.get("q"), expected & 15);
            sim.clock();
        }
    }
    // b: `t = q; q = 5; q <= t;` -> `t` reads old `q`, `q` holds its value across the NBA.
    {
        let (d, _) = synth("module m (input clk, input en, input [3:0] d_in, output reg [3:0] q); reg [3:0] t; always @(posedge clk) begin if (en) q <= d_in; else begin t = q; q = 4'd5; q <= t; end end endmodule");
        let mut sim = Sim::new(&d);
        sim.set("en", 1, 1);
        sim.set("d_in", 4, 11);
        sim.settle();
        sim.clock();
        sim.set("en", 1, 0);
        for _ in 0..5 {
            sim.settle();
            assert_eq!(sim.get("q"), 11);
            sim.clock();
        }
    }
    // c: `q <= q + 1; if (en) q = 5;` -> `q_reg <= q + 1` (NBA executes on every path, overrides `q = 5`).
    {
        let (d, _) = synth("module m (input clk, en, output reg [3:0] q); always @(posedge clk) begin q <= q + 4'd1; if (en) q = 4'd5; end endmodule");
        let mut sim = Sim::new(&d);
        for cycle in 0..12u64 {
            sim.set("en", 1, (cycle & 1) as u64);
            sim.settle();
            assert_eq!(sim.get("q"), cycle & 15);
            sim.clock();
        }
    }
    // d: `always @(*) if (sel) y = a; else y <= b;` -> combinational `sel ? a : b`.
    comb(
        "module m (input sel, input [3:0] a, input [3:0] b, output reg [3:0] y); always @(*) if (sel) y = a; else y <= b; endmodule",
        |v| vec![("y", if v["sel"] != 0 { v["a"] } else { v["b"] })],
    );
    // Conditional NBA after blocking write (`q = v; if (rst) q <= 0;`).
    {
        let (d, _) = synth("module m (input clk, rst, input [3:0] v, output reg [3:0] q); always @(posedge clk) begin q = v; if (rst) q <= 4'd0; end endmodule");
        let mut sim = Sim::new(&d);
        sim.set("rst", 1, 0);
        sim.set("v", 4, 9);
        sim.settle();
        sim.clock();
        sim.settle();
        assert_eq!(sim.get("q"), 9);
        sim.set("rst", 1, 1);
        sim.set("v", 4, 7);
        sim.settle();
        sim.clock();
        sim.settle();
        assert_eq!(sim.get("q"), 0);
    }
    // Nested `if` in `always @(*)` mixing `=` and `<=` on all paths: combinational, no spurious latch.
    {
        let src = "module m (input c1, input c2, input [3:0] a, input [3:0] b, input [3:0] c, output reg [3:0] y); always @(*) if (c1) begin if (c2) y = a; else y <= b; end else y = c; endmodule";
        let (d, warnings) = synth(src);
        assert!(warnings.is_empty(), "spurious latch warning on fully assigned nested if: {warnings:?}");
        assert!(d.cells.iter().all(|cell| !matches!(cell.kind, CellKind::Hff)), "unexpected Hff/latch in {src}");
        comb(src, |v| vec![("y", if v["c1"] != 0 { if v["c2"] != 0 { v["a"] } else { v["b"] } } else { v["c"] })]);
    }
    // `always_latch` mixing blocking and non-blocking bit-slice writes (`q[3:2] = a; q[1:0] <= b;`).
    {
        let (d, warnings) = synth("module m (input en, input [1:0] a, input [1:0] b, output reg [3:0] q); always_latch if (en) begin q[3:2] = a; q[1:0] <= b; end endmodule");
        assert!(warnings.is_empty(), "unexpected warning: {warnings:?}");
        let mut sim = Sim::new(&d);
        assert_eq!(sim.latches.len(), 4, "expected 4 latch bits");
        sim.set("en", 1, 1);
        sim.set("a", 2, 2);
        sim.set("b", 2, 1);
        sim.settle();
        assert_eq!(sim.get("q"), 0b1001);
        sim.set("en", 1, 0);
        sim.set("a", 2, 0);
        sim.set("b", 2, 3);
        sim.settle();
        assert_eq!(sim.get("q"), 0b1001);
    }
}

/// G190: a combinational block that leaves a signal unassigned on some path
/// is a latch (Vivado builds one and warns); 400 steps against a model.
#[test]
fn an_unassigned_path_in_a_combinational_block_is_a_latch() {
    let (d, warnings) = synth(
        "module m (input clk, en, input [1:0] sel, input [3:0] a, b, output [3:0] q, w, output reg [3:0] r, p, output reg [1:0] y);
           reg [3:0] l, k;
           // Part of a signal held, and each bit with its own gate.
           always @(*) begin p[3:2] = a[3:2]; if (en) p[1:0] = b[1:0]; end
           always @(*) case (sel) 2'd0: y[0] = a[0]; 2'd1: y[1] = b[0]; default: ; endcase
           always @(*) begin
             if (en) case (sel)
               2'd0: l = a;
               2'd1: l = b;
               2'd2: l = a ^ b;
             endcase
           end
           always_latch begin
             if (sel[0]) k = a; else if (sel[1]) k = b;
           end
           assign q = l; assign w = k;
           always @(posedge clk) r <= l + 4'd1;
         endmodule",
    );
    assert!(warnings.iter().any(|w| w.contains("'l'") && w.contains("it is a latch")), "{warnings:?}");
    assert!(!warnings.iter().any(|w| w.contains("'k'")), "always_latch asks for one: {warnings:?}");
    assert_eq!(d.cells.iter().filter(|c| c.attrs.get("LATCH").is_some()).count(), 12);
    let mut sim = Sim::new(&d);
    let (mut l, mut k, mut r, mut p, mut y) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    for step in 0..400 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let (en, sel, a, b) = ((x >> 3) & 1, (x >> 7) & 3, (x >> 11) & 15, (x >> 17) & 15);
        sim.set("en", 1, en);
        sim.set("sel", 2, sel);
        sim.set("a", 4, a);
        sim.set("b", 4, b);
        sim.settle();
        if en == 1 && sel != 3 {
            l = [a, b, a ^ b][sel as usize];
        }
        match sel {
            1 | 3 => k = a,
            2 => k = b,
            _ => {}
        }
        p = (a & 12) | if en == 1 { b & 3 } else { p & 3 };
        match sel {
            0 => y = (y & 2) | (a & 1),
            1 => y = (y & 1) | ((b & 1) << 1),
            _ => {}
        }
        assert_eq!((sim.get("q"), sim.get("w"), sim.get("r"), sim.get("p"), sim.get("y")), (l, k, r, p, y), "step {step}");
        sim.clock();
        r = (l + 1) & 15;
    }
    // The old value inside an expression is refused, not guessed.
    let src = "module m (input en, input [3:0] a, output reg [3:0] l); always @(*) begin if (en) l = a; l = l + 4'd1; end endmodule";
    let e = helion_sv::synth_sv_v2(src, "t.sv", None).err().expect("must be refused");
    assert!(e.contains("that would be a latch"), "{e}");
    // A latched variable read later in its block is the latch's output (the reader is not a latch).
    let (d, _) = synth("module m (input en, input [3:0] a, output reg [3:0] t, u); always @(*) begin if (en) t = a; u = ~t; end endmodule");
    assert_eq!(d.cells.iter().filter(|c| c.attrs.get("LATCH").is_some()).count(), 4);
}

/// `output reg q` and then `reg q;` in the body: Vivado warns and reads one
/// signal (corpus: a clock divider whose output otherwise read 0).
#[test]
fn a_port_declared_again_in_the_body_is_the_same_signal() {
    let (d, warnings) = synth(
        "module m (input clk, input d, output reg q, output wire w);
           reg q; wire w;
           always @(posedge clk) q <= d;
           assign w = ~q;
         endmodule",
    );
    assert!(warnings.iter().any(|w| w.contains("'q' is declared again")), "{warnings:?}");
    let mut sim = Sim::new(&d);
    for v in [1, 0, 1, 1, 0] {
        sim.set("d", 1, v);
        sim.settle();
        sim.clock();
        sim.settle();
        assert_eq!((sim.get("q"), sim.get("w")), (v, 1 - v));
    }
}

/// A signal with two drivers, one of them a flop that is only ever reset:
/// Vivado ties the signal to the constant and ignores the other driver
/// (Synth 8-5559). Three web corpus designs are written this way. Two
/// drivers that both change are an error only where the signal is read:
/// Vivado removes an unread register first (two more corpus designs).
#[test]
fn a_constant_second_driver_wins_as_in_vivado() {
    let (d, warnings) = synth(
        "module m (input clk, input rst_n, input rst, input a, output reg n, output reg [1:0] c, output y);
           always @(posedge clk, negedge rst_n) if (!rst_n) n <= 1'b0;
           always @(a) n = a;
           always @(posedge clk) c <= c + 2'd1;
           always @(negedge clk) if (rst) c <= 2'd0;
           reg t = 1'b1;
           always @(posedge n) t <= ~t;
           assign y = n | c[0] | c[1] | ~t;
         endmodule",
    );
    assert!(!d.cells.iter().any(|c| matches!(c.kind, CellKind::Hff)), "a flop clocked by the tied-off signal never loads");
    assert!(warnings.iter().any(|w| w.contains("'n' has more than one driver") && w.contains("constant 0")), "{warnings:?}");
    assert!(warnings.iter().any(|w| w.contains("'c' has more than one driver")), "{warnings:?}");
    let mut sim = Sim::new(&d);
    for v in [1, 0, 1, 1] {
        sim.set("rst_n", 1, 1);
        sim.set("a", 1, v);
        sim.settle();
        sim.clock();
        sim.settle();
        assert_eq!((sim.get("n"), sim.get("c"), sim.get("y")), (0, 0, 0));
    }
    let e = helion_sv::synth_sv_v2(
        "module m (input clk, input a, input b, output reg q);
           always @(posedge clk) q <= a;
           always @(posedge clk) if (b) q <= ~q;
         endmodule",
        "t.sv",
        None,
    )
    .err()
    .expect("two drivers that both change");
    assert!(e.contains("line 3: 'q' has more than one driver"), "{e}");
    let (d, _) = synth(
        "module m (input clk, input a, input b, output y);
           reg q;
           always @(posedge clk) q <= a;
           always @(posedge clk) if (b) q <= ~q;
           assign y = a & b;
         endmodule",
    );
    assert!(!d.cells.iter().any(|c| matches!(c.kind, CellKind::Hff)), "the unread register is gone");
    // A write that can never happen is not a driver (HLS memories).
    let (d, warnings) = synth(
        "module m (input clk, input we, input [1:0] wa, input [1:0] ra, input [3:0] di, output [3:0] y);
           reg [3:0] mem [0:2];
           always_ff @(posedge clk) begin if (1'b0) mem[ra][0 +: 4] <= 4'h0; end
           always_ff @(posedge clk) begin if (we) mem[wa][0 +: 4] <= di; end
           assign y = mem[ra];
         endmodule",
    );
    assert!(!warnings.iter().any(|w| w.contains("more than one driver")), "{warnings:?}");
    let mut sim = Sim::new(&d);
    for (a, v) in [(0, 5), (1, 9), (2, 3)] {
        sim.set("we", 1, 1);
        sim.set("wa", 2, a);
        sim.set("di", 4, v);
        sim.settle();
        sim.clock();
        sim.set("ra", 2, a);
        sim.settle();
        assert_eq!(sim.get("y"), v);
    }
    // Two blocks that load the same value are one register.
    let (d, _) = synth(
        "module m (input clk, input rst_n, input en, output reg v);
           always @(posedge clk) if (~rst_n) v <= 0; else if (en == 1) v <= ~v;
           always @(posedge clk) begin
             if (~rst_n) v <= 0;
             else if (en == 1) begin if (v == 1) v <= 0; else v <= 1; end
           end
         endmodule",
    );
    assert_eq!(d.cells.iter().filter(|c| matches!(c.kind, CellKind::Hff)).count(), 1);
    // Two blocks that both write a small memory are its two write ports.
    let (d, _) = synth(
        "module m (input clk, input we, input [1:0] wa, input [3:0] di, input we2, input [1:0] wa2, input [3:0] di2, input [1:0] ra, output [3:0] y);
           reg [3:0] mem [0:2];
           always_ff @(posedge clk) begin if (we) mem[wa][0 +: 2] <= di[1:0]; if (we) mem[wa][2 +: 2] <= di[3:2]; end
           always_ff @(posedge clk) begin if (we2) mem[wa2] <= di2; end
           assign y = mem[ra];
           // Wide enough that merging once per bit would never finish.
           reg [31:0] big [0:7];
           always_ff @(posedge clk) if (we) big[wa] <= {8{di}};
           always_ff @(posedge clk) if (we2) big[wa2] <= {8{di2}};
           wire [31:0] bq = big[ra];
         endmodule",
    );
    let mut sim = Sim::new(&d);
    let mut model = [0u64; 3];
    for (we, wa, di, we2, wa2, di2) in [(1, 0, 5, 0, 0, 0), (0, 0, 0, 1, 1, 9), (1, 2, 3, 1, 0, 6), (1, 1, 7, 1, 1, 12), (0, 2, 1, 0, 2, 2)] {
        for (n, w, v) in [("we", 1, we), ("wa", 2, wa), ("di", 4, di), ("we2", 1, we2), ("wa2", 2, wa2), ("di2", 4, di2)] {
            sim.set(n, w, v);
        }
        sim.settle();
        sim.clock();
        if we == 1 {
            model[wa as usize] = di;
        }
        if we2 == 1 {
            model[wa2 as usize] = di2;
        }
        for a in 0..3 {
            sim.set("ra", 2, a);
            sim.settle();
            assert_eq!(sim.get("y"), model[a as usize], "word {a}");
        }
    }
}

/// `foreach` runs over each named index of an array, and of a vector below it.
#[test]
fn foreach_loops_over_each_index() {
    comb(
        "module t(input [7:0] a, output [3:0] ones, output [7:0] sw);
           logic [1:0] m [1:4];
           logic [3:0] n;
           always_comb begin
             foreach (m[i]) m[i] = a[2*(i-1) +: 2];
             n = 0;
             foreach (m[i, j]) n += m[i][j];
           end
           assign ones = n;
           assign sw = {m[1], m[2], m[3], m[4]};
         endmodule",
        |v| {
            let a = v["a"];
            vec![("ones", a.count_ones() as u64), ("sw", ((a & 3) << 6) | ((a >> 2 & 3) << 4) | ((a >> 4 & 3) << 2) | (a >> 6 & 3))]
        },
    );
}

/// What Vivado builds and Helion refused: real parameters (kept as numbers,
/// rounded where an integer is read), an `always` with no event control
/// (combinational, with a warning), and `$random` (reads 0, with a warning).
#[test]
fn real_parameters_always_without_event_control_and_random() {
    let src = "module s #(parameter P = 1) (output [7:0] y);
                 assign y = $rtoi(P * 2.0);
               endmodule
               module t(input [1:0] m, input a, input b, output reg v, output [31:0] n, output [7:0] k, h, r7, y, output [31:0] r);
                 always begin
                   casez (m) 2'b00: v = a; 2'b01: v = b; 2'b1?: v = m[0]; endcase
                 end
                 localparam CLOCK_PERIOD = 10;
                 localparam CYC = $rtoi($floor(1000000000/CLOCK_PERIOD));
                 localparam real F = 1200.0 / 50.0;
                 localparam G = F / 4.0 + 0.5;
                 localparam integer R = G;
                 assign n = CYC;
                 assign k = F;
                 assign h = $rtoi(G * 3.0);
                 assign r7 = R + 7 / 2;
                 assign r = {$random} % 32'hFFFFFFFF;
                 s #(.P(2.25)) u (.y(y));
               endmodule";
    comb(src, |v| {
        let (m, a, b) = (v["m"], v["a"], v["b"]);
        let want = match m {
            0 => a,
            1 => b,
            _ => m & 1,
        };
        // G is 6.5: cut to 19 by $rtoi(19.5), rounded to 7 as an integer; 7 / 2 stays integer division.
        vec![("v", want), ("n", 100_000_000), ("k", 24), ("h", 19), ("r7", 10), ("y", 4), ("r", 0)]
    });
    let s = helion_sv::synth_sv_v2(src, "t.sv", Some("t")).expect("synth");
    assert!(s.warnings.iter().any(|w| w.contains("no event control")), "{:?}", s.warnings);
    assert!(s.warnings.iter().any(|w| w.contains("'$random'")), "{:?}", s.warnings);
    let e = helion_sv::synth_sv_v2("module t(output y); real x; assign y = 1'b0; endmodule", "t.sv", None).err().expect("a real signal");
    assert!(e.contains("a real number can only be a parameter"), "{e}");
}

/// The unisim I/O buffers take Vivado's electrical parameters.
#[test]
fn io_buffers_take_vivados_parameters() {
    comb(
        "module t(input a, input t, output y);
           wire o;
           IBUF #(.IBUF_LOW_PWR(\"TRUE\"), .IOSTANDARD(\"DEFAULT\")) u (.O(o), .I(a));
           OBUF #(.DRIVE(8), .IOSTANDARD(\"DEFAULT\"), .SLEW(\"FAST\")) v (.O(y), .I(o ^ t));
         endmodule",
        |v| vec![("y", v["a"] ^ v["t"])],
    );
}

/// Tri-state gate primitives, with the drive strength and delay Vivado
/// ignores: the same hardware as the conditional assignment.
#[test]
fn tri_state_gate_primitives() {
    let shape = |body: &str| {
        let (d, _) = synth(&format!("module t(input a, input en, inout y, inout w); {body} endmodule"));
        let mut cells: Vec<String> = d.cells.iter().map(|c| format!("{:?}", c.kind)).collect();
        cells.sort();
        cells
    };
    let gates = shape("bufif1 (pull1, strong0) #1 g1 (y, a, en); notif0 g2 (w, a, en);");
    assert_eq!(gates, shape("assign y = en ? a : 1'bz; assign w = en ? 1'bz : ~a;"));
    assert!(!gates.is_empty());
}

/// Several tristate drivers of one inout wire are a bus, as in Vivado:
/// the enabled one drives. A driver that is never high-Z beside another
/// is still two drivers.
#[test]
fn several_tristate_drivers_of_one_wire_are_a_bus() {
    let shape = |body: &str| {
        let mut cells: Vec<String> = synth(&format!("module t(input a, b, ea, eb, inout y); {body} endmodule")).0.cells.iter().map(|c| format!("{:?}", c.kind)).collect();
        cells.sort();
        cells
    };
    assert_eq!(shape("assign y = ea ? a : 1'bz; assign y = eb ? b : 1'bz;"), shape("assign y = (ea | eb) ? (ea ? a : b) : 1'bz;"));
    let e = helion_sv::synth_sv_v2("module t(input a, b, ea, inout y); assign y = ea ? a : 1'bz; assign y = b; endmodule", "t.sv", None).err().expect("two drivers");
    assert!(e.contains("more than one driver"), "{e}");
}

/// A PULLUP, PULLDOWN or KEEPER primitive puts its pull on the port it
/// hangs on (the pad gets it); on a net inside the design it does nothing.
#[test]
fn pull_resistor_primitives_mark_their_port() {
    let (d, warnings) = synth(
        "module t(input a, input b, input c, output y);
           wire n = a & b;
           PULLUP p (.O(a));
           PULLDOWN q (b);
           KEEPER k (.O(n));
           assign y = n ^ c;
         endmodule",
    );
    let pull = |n: &str| d.ports.iter().find(|p| resolve(p.name) == n).and_then(|p| p.attrs.get("PULLTYPE"));
    assert_eq!((pull("a"), pull("b"), pull("c"), pull("y")), (Some("PULLUP"), Some("PULLDOWN"), None, None));
    assert!(warnings.iter().any(|w| w.contains("KEEPER on 'n' has no effect")), "{warnings:?}");
}

/// A `casez` whose labels cover every value with their don't-care digits
/// assigns on every path: plain logic, no latch (Vivado builds one LUT).
/// One that leaves a value out is still a latch.
#[test]
fn a_casez_that_covers_every_value_is_not_a_latch() {
    let src = "module t(input [1:0] m, input a, input b, output reg v);
                 always @(*) casez (m) 2'b00: v = a; 2'b01: v = b; 2'b1?: v = m[0]; endcase
               endmodule";
    let (d, warnings) = synth(src);
    assert!(!warnings.iter().any(|w| w.contains("latch")), "{warnings:?}");
    assert!(!d.cells.iter().any(|c| matches!(c.kind, CellKind::Hff)));
    comb(src, |v| {
        vec![("v", match v["m"] {
            0 => v["a"],
            1 => v["b"],
            m => m & 1,
        })]
    });
    let (_, warnings) = synth(
        "module t(input [1:0] m, input a, input b, output reg v);
           always @(*) casez (m) 2'b00: v = a; 2'b1?: v = b; endcase
         endmodule",
    );
    assert!(warnings.iter().any(|w| w.contains("'v'") && w.contains("it is a latch")), "{warnings:?}");
}
