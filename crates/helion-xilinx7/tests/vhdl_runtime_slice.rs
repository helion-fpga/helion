//! G206: a slice whose bounds are not static but differ by a constant,
//! `x(i + W - 1 downto i)` (Vitis HLS `partset`/`partselect`, web corpus
//! design 2), written and read. It was refused: "slice bounds must be
//! static". The netlist is simulated against the arithmetic it stands for.

use helion_xilinx7::xdc_flow;

const SRC: &str = "library ieee; use ieee.std_logic_1164.all; use ieee.numeric_std.all;
entity top is port (sel : in std_logic_vector(2 downto 0); din : in std_logic_vector(7 downto 0);
                    value : in std_logic_vector(1 downto 0);
                    dout : out std_logic_vector(7 downto 0); rd : out std_logic_vector(1 downto 0)); end;
architecture behav of top is
  signal din_tmp : std_logic_vector(9 downto 0);
  signal wide : std_logic_vector(9 downto 0);
begin
  wide <= \"00\" & din;
  process (din, sel, value) is
  begin
    din_tmp <= \"00\" & din;
    if to_integer(unsigned(sel)) >= din'low and to_integer(unsigned(sel)) <= din'high then
      din_tmp(to_integer(unsigned(sel)) + 2 - 1 downto to_integer(unsigned(sel))) <= value;
    end if;
  end process;
  dout <= din_tmp(7 downto 0);
  rd <= wide(to_integer(unsigned(sel)) + 1 downto to_integer(unsigned(sel)));
end;
";

#[test]
fn a_runtime_slice_of_static_length_is_written_and_read() {
    let p = std::env::temp_dir().join(format!("helion_rt_slice_{}.vhd", std::process::id()));
    std::fs::write(&p, SRC).unwrap();
    let r = xdc_flow::synth(p.to_str().unwrap(), Some("top"), "v2", &mut |_| {});
    let _ = std::fs::remove_file(&p);
    let mut d = r.expect("runtime slice synthesizes").0;
    // Port bits are nets `name_i`: make each one a port for the simulator.
    let nets: std::collections::HashSet<String> = d.nets.iter().map(|n| helion_ir::resolve(n.name).to_string()).collect();
    let mut ports = Vec::new();
    for p in &d.ports {
        let name = helion_ir::resolve(p.name).to_string();
        let bits: Vec<String> = (0..16).map(|i| format!("{name}_{i}")).filter(|b| nets.contains(b)).collect();
        if bits.is_empty() {
            ports.push(p.clone());
        }
        for b in bits {
            ports.push(helion_ir::Port { name: helion_ir::intern(&b), dir: p.dir, attrs: p.attrs.clone() });
        }
    }
    d.ports = ports;
    let mut sim = helion_sim::Sim::new(&d);
    for din in [0x00u64, 0xff, 0xa5, 0x3c] {
        for value in 0..4u64 {
            for sel in 0..8u64 {
                let mut drive = |n: &str, v: u64, w: u32| {
                    for i in 0..w {
                        sim.drive_input(&format!("{n}_{i}"), (v >> i) & 1 == 1).unwrap();
                    }
                };
                drive("sel", sel, 3);
                drive("din", din, 8);
                drive("value", value, 2);
                let get = |sim: &mut helion_sim::Sim, n: &str, w: u32| (0..w).fold(0u64, |a, i| a | ((sim.sample(&format!("{n}_{i}")).unwrap_or(0) & 1) << i));
                let want = (din & !(3 << sel) | value << sel) & 0xff;
                assert_eq!(get(&mut sim, "dout", 8), want, "dout: din={din:#x} value={value} sel={sel}");
                assert_eq!(get(&mut sim, "rd", 2), (din >> sel) & 3, "rd: din={din:#x} sel={sel}");
            }
        }
    }
}
