//! Guards for the VHDL ROM gaps found on a two-layer image classifier
//! (HELION_GAPS G96, G97, G99): a ROM filled by an impure function reading
//! a file with `std.textio`, at the sizes that design uses, translates fast
//! into a SystemVerilog memory holding the file's contents.

use helion_zb_front::vhdl_to_sv;

const ROM: &str = r#"
library ieee;
use ieee.std_logic_1164.all;
use ieee.numeric_std.all;
use std.textio.all;
use ieee.std_logic_textio.all;

entity rom_sync is
  generic (FILE_NAME : string; DEPTH : positive; WIDTH : positive);
  port (clk : in std_logic; addr : in unsigned;
        q : out std_logic_vector(WIDTH-1 downto 0) := (others => '0'));
end entity;

architecture rtl of rom_sync is
  type mem_t is array (0 to DEPTH-1) of std_logic_vector(WIDTH-1 downto 0);
  impure function load return mem_t is
    file f     : text open read_mode is FILE_NAME;
    variable l : line;
    variable b : bit_vector(WIDTH-1 downto 0);
    variable m : mem_t;
  begin
    for a in mem_t'range loop
      assert not endfile(f) report FILE_NAME & " is short" severity failure;
      readline(f, l);
      if WIDTH mod 4 = 0 then
        hread(l, m(a));
      else
        read(l, b);
        m(a) := to_stdlogicvector(b);
      end if;
    end loop;
    return m;
  end function;
  signal mem : mem_t := load;
begin
  process (clk) begin
    if rising_edge(clk) then
      if to_integer(addr) < DEPTH then q <= mem(to_integer(addr)); end if;
    end if;
  end process;
end architecture;
"#;

fn top(file: &str, depth: usize, width: usize, abits: usize) -> String {
    format!(
        "{ROM}
library ieee;
use ieee.std_logic_1164.all;
use ieee.numeric_std.all;
entity t is
  port (clk : in std_logic; a : in unsigned({}-1 downto 0); q : out std_logic_vector({width}-1 downto 0));
end entity;
architecture rtl of t is
begin
  u : entity work.rom_sync generic map (FILE_NAME => \"{file}\", DEPTH => {depth}, WIDTH => {width})
    port map (clk => clk, addr => a, q => q);
end architecture;
",
        abits
    )
}

/// The entries of the one `reg ... hv_mN [0:D-1] = '{...}` memory.
fn rom_entries(sv: &str) -> Vec<u64> {
    let l = sv.lines().find(|l| l.trim_start().starts_with("reg") && l.contains("hv_m")).expect("a ROM memory");
    let body = &l[l.find("'{").unwrap() + 2..l.rfind('}').unwrap()];
    body.split(", ")
        .map(|x| {
            let (_, v) = x.split_once('\'').unwrap();
            let radix = if v.starts_with('h') { 16 } else { 2 };
            u64::from_str_radix(&v[1..], radix).unwrap()
        })
        .collect()
}

fn write(tag: &str, text: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!("helion_vhdl_rom_{tag}_{}.mem", std::process::id()));
    std::fs::write(&p, text).unwrap();
    p
}

/// G96 + G97: 50,176 x 8 by `hread`, a 784 x 64 weight layer's shape.
#[test]
fn hread_rom_of_50176_bytes_is_a_memory_with_the_file_contents() {
    let vals: Vec<u64> = (0..50176u64).map(|i| (i * 37 + 11) & 255).collect();
    let f = write("w1", &vals.iter().map(|v| format!("{v:02x}\n")).collect::<String>());
    let t = std::time::Instant::now();
    let (sv, _) = vhdl_to_sv(&top(&f.display().to_string(), 50176, 8, 16), Some("t")).unwrap();
    assert!(t.elapsed().as_secs() < 20, "took {:?}", t.elapsed());
    assert!(sv.contains("[0:50175]"), "a 50,176-entry memory");
    assert_eq!(rom_entries(&sv), vals);
    let _ = std::fs::remove_file(&f);
}

/// G207: a relative file name is found next to the sources, not only in
/// the working directory (an IDE started from Finder runs in `/`).
#[test]
fn relative_rom_file_is_found_next_to_the_sources() {
    let vals: Vec<u64> = (0..1024u64).map(|i| (i * 3 + 1) & 255).collect();
    let f = write("rel", &vals.iter().map(|v| format!("{v:02x}\n")).collect::<String>());
    let name = f.file_name().unwrap().to_str().unwrap().to_string();
    let src = top(&name, 1024, 8, 10);
    assert!(vhdl_to_sv(&src, Some("t")).unwrap_err().contains("next to the sources"), "not found without a source folder");
    helion_zb_front::set_vhdl_file_dirs(vec![f.parent().unwrap().to_path_buf()]);
    let sv = vhdl_to_sv(&src, Some("t")).map(|r| r.0);
    helion_zb_front::set_vhdl_file_dirs(Vec::new());
    assert_eq!(rom_entries(&sv.unwrap()), vals);
    let _ = std::fs::remove_file(&f);
}

/// G96 + G97: 200,704 x 1 by `read` into a bit_vector (the 256 images),
/// more iterations than the old loop limit of 65,536.
#[test]
fn binary_read_rom_of_200704_bits_is_a_memory_with_the_file_contents() {
    let vals: Vec<u64> = (0..200704u64).map(|i| (i * 2654435761 >> 7) & 1).collect();
    let f = write("img", &vals.iter().map(|v| format!("{v}\n")).collect::<String>());
    let t = std::time::Instant::now();
    let (sv, _) = vhdl_to_sv(&top(&f.display().to_string(), 200704, 1, 18), Some("t")).unwrap();
    assert!(t.elapsed().as_secs() < 30, "took {:?}", t.elapsed());
    assert_eq!(rom_entries(&sv), vals);
    let _ = std::fs::remove_file(&f);
}

/// G96: a short file fails loudly instead of loading zeros.
#[test]
fn short_rom_file_is_an_error() {
    let f = write("short", "01\n02\n");
    let e = vhdl_to_sv(&top(&f.display().to_string(), 256, 8, 8), Some("t")).unwrap_err();
    assert!(e.contains("past the end"), "{e}");
    let _ = std::fs::remove_file(&f);
}

/// G99: a 64-entry array read by a runtime index is a balanced mux tree
/// (6 levels of 2:1 muxes), not a 64-deep priority chain (33 LUT levels on
/// a 64-entry hidden-layer read).
#[test]
fn small_array_read_is_a_mux_tree() {
    let src = r#"
library ieee;
use ieee.std_logic_1164.all;
use ieee.numeric_std.all;
entity h is
  port (clk : in std_logic; we, clr : in std_logic; wa, ra : in unsigned(5 downto 0);
        d : in signed(15 downto 0); q : out signed(15 downto 0));
end entity;
architecture rtl of h is
  type hidden_t is array (0 to 63) of signed(15 downto 0);
  signal hidden : hidden_t := (others => (others => '0'));
begin
  process (clk) begin
    if rising_edge(clk) then
      if we = '1' then hidden(to_integer(wa)) <= d; end if;
      -- Cleared whole, so it is registers, not a memory (see vhdl_ram.rs).
      if clr = '1' then hidden <= (others => (others => '0')); end if;
      q <= hidden(to_integer(ra));
    end if;
  end process;
end architecture;
"#;
    let (sv, _) = vhdl_to_sv(src, Some("h")).unwrap();
    // The read compares no 6-bit constant with the address: it selects on
    // its bits.
    let compares = sv.lines().filter(|l| l.contains("== ra") || l.contains("ra ==")).count();
    assert_eq!(compares, 0, "{sv}");
    let selects = sv.lines().filter(|l| l.contains("= ra[")).count();
    assert!(selects >= 6, "one select per address bit:\n{sv}");
}

/// A constant array read at more than two addresses (the plasma demo's
/// SINE, six reads) is a mux tree per read, not an SV memory: block RAM
/// has two ports, and as LUT RAM every address fanned out to every copy.
/// Read at one address it stays a memory.
#[test]
fn rom_read_at_three_addresses_is_mux_trees() {
    let src = |reads: &str| {
        format!(
            "library ieee; use ieee.std_logic_1164.all; use ieee.numeric_std.all;
entity s is port (clk : in std_logic; a, b, c : in unsigned(7 downto 0); q : out std_logic_vector(8 downto 0)); end;
architecture rtl of s is
  type rom_t is array (0 to 255) of unsigned(8 downto 0);
  function init return rom_t is variable m : rom_t; begin
    for i in rom_t'range loop m(i) := to_unsigned((i * 37) mod 512, 9); end loop; return m; end function;
  constant SINE : rom_t := init;
  signal x, y, z : unsigned(8 downto 0) := (others => '0');
begin
  process (clk) begin if rising_edge(clk) then {reads} end if; end process;
  q <= std_logic_vector(x xor y xor z);
end;"
        )
    };
    let (sv, _) = vhdl_to_sv(&src("x <= SINE(to_integer(a)); y <= SINE(to_integer(b)); z <= SINE(to_integer(c));"), Some("s")).unwrap();
    assert!(!sv.contains("[0:255]"), "three reads: mux trees, no memory\n{sv}");
    let (sv, _) = vhdl_to_sv(&src("x <= SINE(to_integer(a));"), Some("s")).unwrap();
    assert!(sv.contains("[0:255]"), "one read: a memory\n{sv}");
}
