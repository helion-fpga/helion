//! Guards for VHDL RAM inference (HELION_GAPS G188 step 1): an array written
//! one element at a time in a clocked process is a SystemVerilog memory, in
//! the shapes Vivado HLS and hand-written cores use, so the back end can map
//! it to block RAM instead of flops and a mux tree.

use helion_zb_front::vhdl_to_sv;

const RAMS: &str = r#"
library ieee; use ieee.std_logic_1164.all; use ieee.std_logic_unsigned.all;
entity t is port (clk, ce, we, we1 : in std_logic; a, a1 : in std_logic_vector(5 downto 0);
  d, d1 : in std_logic_vector(7 downto 0); qrf, qwf, qdp0, qdp1, qsig : out std_logic_vector(7 downto 0));
end entity;
architecture rtl of t is
  type mem_array is array (0 to 63) of std_logic_vector(7 downto 0);
  shared variable rf : mem_array;
  shared variable wf : mem_array := (3 => x"a5", others => x"11");
  shared variable dp : mem_array;
  signal sg : mem_array := (others => x"3c");
begin
  process (clk) begin  -- read first (the HLS template)
    if (clk'event and clk = '1') then
      if (ce = '1') then
        qrf <= rf(CONV_INTEGER(a));
        if (we = '1') then rf(CONV_INTEGER(a)) := d; end if;
      end if;
    end if;
  end process;
  process (clk) begin  -- write first
    if rising_edge(clk) then
      if (we = '1') then wf(CONV_INTEGER(a)) := d; end if;
      qwf <= wf(CONV_INTEGER(a));
    end if;
  end process;
  process (clk) begin  -- two ports, one process each
    if rising_edge(clk) then
      if (ce = '1') then
        qdp0 <= dp(CONV_INTEGER(a));
        if (we = '1') then dp(CONV_INTEGER(a)) := d; end if;
      end if;
    end if;
  end process;
  process (clk) begin
    if rising_edge(clk) then
      qdp1 <= dp(CONV_INTEGER(a1));
      if (we1 = '1') then dp(CONV_INTEGER(a1)) := d1; end if;
    end if;
  end process;
  -- synthesis translate_off
  process (clk) begin assert false report "simulation only" severity note; wait; end process;
  this is not VHDL at all
  -- synthesis translate_on
  process (clk) begin  -- a signal array
    if rising_edge(clk) then
      if (we = '1') then sg(CONV_INTEGER(a)) <= d; end if;
      qsig <= sg(CONV_INTEGER(a1));
    end if;
  end process;
end rtl;
"#;

#[test]
fn indexed_clocked_writes_are_memories() {
    let (sv, _) = vhdl_to_sv(RAMS, Some("t")).unwrap();
    let mems = sv.lines().filter(|l| l.contains("[0:63]")).count();
    assert_eq!(mems, 4, "four memories:\n{sv}");
    // One write port per writing process: five, each `if (en) mem[addr] <= data;`.
    let ports = sv.lines().filter(|l| l.contains("always_ff") && l.contains("] <= d")).count();
    assert_eq!(ports, 5, "{sv}");
    // The initial values survive.
    assert!(sv.contains("8'h11, 8'h11, 8'h11, 8'ha5"), "{sv}");
    // Write-first: the read after the write in the same process sees the new data.
    assert!(sv.lines().any(|l| l.contains("we ? d :")), "{sv}");
    // Read-first with a clock enable holds the output register itself, the
    // shape the SV front end maps to a block RAM output register.
    let hold = sv.lines().filter(|l| l.contains("<= ce ?") && l.matches("hv_r0").count() == 2).count();
    assert_eq!(hold, 1, "{sv}");
}

/// An array that is also written whole cannot be a memory: it stays registers.
#[test]
fn array_written_whole_stays_registers() {
    let src = r#"
library ieee; use ieee.std_logic_1164.all; use ieee.numeric_std.all;
entity h is port (clk, we, clr : in std_logic; wa, ra : in unsigned(5 downto 0);
  d : in signed(15 downto 0); q : out signed(15 downto 0)); end entity;
architecture rtl of h is
  type hidden_t is array (0 to 63) of signed(15 downto 0);
  signal hidden : hidden_t := (others => (others => '0'));
begin
  process (clk) begin
    if rising_edge(clk) then
      if we = '1' then hidden(to_integer(wa)) <= d; end if;
      if clr = '1' then hidden <= (others => (others => '0')); end if;
      q <= hidden(to_integer(ra));
    end if;
  end process;
end architecture;
"#;
    let (sv, _) = vhdl_to_sv(src, Some("h")).unwrap();
    assert!(!sv.contains("[0:63]"), "{sv}");
}

#[test]
fn shared_variable_that_is_not_a_memory_is_refused() {
    let src = r#"
library ieee; use ieee.std_logic_1164.all;
entity s is port (clk, d : in std_logic; q : out std_logic); end entity;
architecture rtl of s is
  shared variable v : std_logic;
begin
  process (clk) begin if rising_edge(clk) then v := d; q <= v; end if; end process;
end architecture;
"#;
    let e = vhdl_to_sv(src, Some("s")).unwrap_err();
    assert!(e.contains("supported only as a memory"), "{e}");
}

/// Both arms of an `if` writing the same element are one write port with a
/// data mux. As two ports the write enable waited for the condition:
/// `zedboard_rom_mac` put a 32-bit sum's sign on it and lost 1.8 ns.
#[test]
fn write_in_both_branches_is_one_port() {
    let src = r#"
library ieee; use ieee.std_logic_1164.all; use ieee.numeric_std.all;
entity b is port (clk, we, s : in std_logic; a, ra : in unsigned(5 downto 0);
  x, y : in signed(15 downto 0); q : out signed(15 downto 0)); end entity;
architecture rtl of b is
  type m_t is array (0 to 63) of signed(15 downto 0);
  signal m : m_t := (others => (others => '0'));
begin
  process (clk) begin
    if rising_edge(clk) then
      if we = '1' then
        if s = '1' then m(to_integer(a)) <= x; else m(to_integer(a)) <= y; end if;
      end if;
      q <= m(to_integer(ra));
    end if;
  end process;
end architecture;
"#;
    let (sv, _) = vhdl_to_sv(src, Some("b")).unwrap();
    let ports: Vec<&str> = sv.lines().filter(|l| l.contains("always_ff") && l.contains("[a] <=")).collect();
    assert_eq!(ports.len(), 1, "{sv}");
    assert!(ports[0].contains("if (we)"), "{sv}");
}

/// A signed compare with zero is the sign bit, not a subtraction: on
/// `zedboard_rom_mac` the compare chain sat between a 32-bit sum and the
/// write data of a block RAM (2 ns).
#[test]
fn signed_compare_with_zero_is_the_sign_bit() {
    let src = r#"
library ieee; use ieee.std_logic_1164.all; use ieee.numeric_std.all;
entity z is port (a : in signed(31 downto 0); ge, lt, gt : out std_logic); end entity;
architecture rtl of z is begin
  ge <= '1' when a >= 0 else '0';
  lt <= '1' when a < 0 else '0';
  gt <= '1' when a > -1 else '0';
end architecture;
"#;
    helion_zb_front::set_carry_arith(true);
    let (sv, _) = vhdl_to_sv(src, Some("z")).unwrap();
    helion_zb_front::set_carry_arith(false);
    assert!(!sv.contains('+') && !sv.contains('<') && sv.lines().count() < 12, "{sv}");
}

/// What every Vivado HLS AXI adapter in VHDL uses (G188): an aggregate over
/// its own range inside a concatenation, a constant picked by `when ... else`,
/// a function that returns a string picked from a generic, a carry added as
/// `"" & bit`, and a shift by a signal times an integer constant.
#[test]
fn hls_axi_adapter_idioms() {
    let src = r#"
library ieee; use ieee.std_logic_1164.all; use ieee.numeric_std.all;
entity a is
  generic (MEM_STYLE : string := "hls_ultra"; DEPTH : integer := 16);
  port (clk : in std_logic; awaddr : in std_logic_vector(6 downto 0); cnt : in unsigned(39 downto 0);
        carry : in std_logic; off : in unsigned(1 downto 0);
        waddr : out unsigned(6 downto 0); sect : out unsigned(51 downto 0); m : out std_logic;
        inc, sh : out unsigned(39 downto 0));
end entity;
architecture rtl of a is
  function mode(style : string) return string is
  begin
    if (style = "hls_ultra") then return "RWNC"; else return "RWRF"; end if;
  end function;
  constant IMPL : string := "shiftreg" when (DEPTH <= 32) else MEM_STYLE;
  constant WMODE : string := mode(MEM_STYLE);
  constant W : integer := 8;
begin
  inc <= cnt + ("" & carry);
  sh <= shift_right(cnt, to_integer(off) * W);
  process (clk) begin
    if rising_edge(clk) then
      waddr <= unsigned(awaddr(6 downto 2) & (1 downto 0 => '0'));
    end if;
  end process;
  sect <= cnt & (11 downto 0 => '0');
  m <= '1' when IMPL = "shiftreg" and WMODE = "RWNC" else '0';
end architecture;
"#;
    let (sv, _) = vhdl_to_sv(src, Some("a")).unwrap();
    assert!(sv.contains("assign m = 1'b1") || sv.contains("assign m = 1'h1"), "{sv}");
    assert!(sv.contains("12'") && sv.contains("2'"), "the aggregates are 12 and 2 zero bits:\n{sv}");
}

/// Web corpus: plain unisim cells instantiated from VHDL (`muxcy`, `lut2`,
/// `fdre`) go through to SystemVerilog by name, where helion_sv models them.
#[test]
fn plain_vendor_cells_pass_through() {
    let sv = vhdl_to_sv(
        r#"
library ieee; use ieee.std_logic_1164.all;
library unisim; use unisim.vcomponents.all;
entity t is port (clk, a, b : in std_logic; q : out std_logic); end entity;
architecture rtl of t is signal y, c : std_logic; begin
  l0 : lut2 generic map (INIT => "0110") port map (I0 => a, I1 => b, O => y);
  m0 : muxcy port map (CI => a, DI => b, S => y, O => c);
  f0 : fdre generic map (INIT => '0') port map (C => clk, CE => '1', R => '0', D => c, Q => q);
end architecture;
"#,
        None,
    )
    .unwrap()
    .0;
    for cell in ["LUT2 #(", "MUXCY ", "FDRE #("] {
        assert!(sv.contains(cell), "{cell} missing:\n{sv}");
    }
}

/// Web corpus ("bad call", 3 designs): an element of an array is indexed
/// or sliced again in an expression: `reg(13)(3 downto 0)`, a shift
/// between elements in a loop, a bit of a ROM row picked by a signal.
#[test]
fn an_array_element_is_indexed_again() {
    let (sv, _) = vhdl_to_sv(
        r#"
library ieee; use ieee.std_logic_1164.all; use ieee.numeric_std.all;
entity t is port (clk, we : in std_logic; a : in unsigned(1 downto 0); x : in unsigned(2 downto 0);
  d : in std_logic_vector(7 downto 0); lo : out std_logic_vector(3 downto 0); bit_o, top : out std_logic);
end entity;
architecture rtl of t is
  type regs_t is array (0 to 3) of std_logic_vector(7 downto 0);
  signal reg, sh : regs_t;
  constant ROM : regs_t := (x"81", x"42", x"24", x"18");
begin
  process (clk) begin
    if rising_edge(clk) then
      if we = '1' then reg(to_integer(a)) <= d; end if;
      sh(0) <= d;
      for k in 3 downto 1 loop
        sh(k) <= sh(k)(6 downto 0) & sh(k - 1)(7);
      end loop;
    end if;
  end process;
  lo <= reg(3)(3 downto 0);
  bit_o <= ROM(to_integer(a))(to_integer(x));
  top <= sh(3)(7);
end architecture;
"#,
        None,
    )
    .expect("chained indexing must translate");
    assert!(sv.contains("module t"), "{sv}");
}

/// Web corpus (HLS AXI-lite adapters): a RAM written a byte at a time,
/// `mem(a)((i+1)*8-1 downto i*8) := d(...)` under `we(i)`, is one write
/// port with byte enables: the lanes of a process share one always block.
/// The instance ties an unused write enable off with `(others => '0')`,
/// whose width is the port's. Co-simulated against nvc on 2026-12-08:
/// 6,000 cycles, 0 differences.
#[test]
fn byte_lane_writes_are_one_port() {
    let (sv, _) = vhdl_to_sv(
        r#"
library ieee; use ieee.std_logic_1164.all; use ieee.numeric_std.all;
entity ram is generic (BYTES : integer := 4);
  port (clk, ce : in std_logic; we : in unsigned(BYTES-1 downto 0); a : in unsigned(4 downto 0);
        d : in unsigned(BYTES*8-1 downto 0); q : out unsigned(BYTES*8-1 downto 0));
end entity;
architecture rtl of ram is
  type ram_t is array (0 to 31) of unsigned(BYTES*8-1 downto 0);
  shared variable mem : ram_t := (others => (others => '0'));
begin
  process (clk) begin
    if rising_edge(clk) then
      if ce = '1' then
        q <= mem(to_integer(a));
        for i in 0 to BYTES-1 loop
          if we(i) = '1' then
            mem(to_integer(a))((i+1)*8-1 downto i*8) := d((i+1)*8-1 downto i*8);
          end if;
        end loop;
      end if;
    end if;
  end process;
end architecture;
library ieee; use ieee.std_logic_1164.all; use ieee.numeric_std.all;
entity t is port (clk, ce : in std_logic; we : in unsigned(3 downto 0); a : in unsigned(4 downto 0);
  d : in unsigned(31 downto 0); q, r : out unsigned(31 downto 0));
end entity;
architecture rtl of t is
  component ram is generic (BYTES : integer := 4);
    port (clk, ce : in std_logic; we : in unsigned(BYTES-1 downto 0); a : in unsigned(4 downto 0);
          d : in unsigned(BYTES*8-1 downto 0); q : out unsigned(BYTES*8-1 downto 0));
  end component;
begin
  rw : ram generic map (BYTES => 4) port map (clk => clk, ce => ce, we => we, a => a, d => d, q => q);
  ro : ram generic map (BYTES => 4) port map (clk => clk, ce => ce, we => (others => '0'), a => a, d => (others => '0'), q => r);
end architecture;
"#,
        Some("t"),
    )
    .expect("byte-lane writes must translate");
    let ports: Vec<&str> = sv.lines().filter(|l| l.contains("always_ff") && l.contains("+: 8] <=")).collect();
    assert!(!ports.is_empty(), "no byte-lane write port:\n{sv}");
    for p in &ports {
        for lane in ["[0 +: 8] <=", "[8 +: 8] <=", "[16 +: 8] <=", "[24 +: 8] <="] {
            assert_eq!(p.matches(lane).count(), 1, "{lane} in {p}");
        }
    }
}

/// `99:= 0` is a number and an assignment, not a literal in base 99 (it
/// panicked on two web-corpus designs); a real bad base is an error.
#[test]
fn a_colon_after_a_number_is_not_a_based_literal() {
    let src = "library ieee; use ieee.std_logic_1164.all;
        entity c is port (clk : in std_logic; q : out std_logic); end;
        architecture a of c is
          signal n : integer range 0 to 99:= 0;
        begin
          process (clk) begin
            if rising_edge(clk) then
              if n = 16:63: then n <= 0; else n <= n + 1; end if;
            end if;
          end process;
          q <= '1' when n = 99 else '0';
        end;";
    vhdl_to_sv(src, Some("c")).expect("`99:= 0` must lex as a number and `:=`");
    assert!(vhdl_to_sv(&src.replace("16:63:", "99#63#"), Some("c")).is_err());
}

/// Web corpus: an asynchronous reset tied to '0' where the entity is
/// instanced. `@(posedge clk or posedge 1'b0)` was refused downstream.
#[test]
fn a_reset_tied_off_at_the_instance_is_no_reset() {
    let src = "library ieee; use ieee.std_logic_1164.all; use ieee.numeric_std.all;
        entity div is port (clk, enable, reset : in std_logic; q : out std_logic_vector(3 downto 0)); end;
        architecture a of div is signal c : unsigned(3 downto 0) := (others => '0'); begin
          process (clk, reset) begin
            if reset = '1' then c <= (others => '0');
            elsif rising_edge(clk) and enable = '1' then c <= c + 1; end if;
          end process;
          q <= std_logic_vector(c);
        end;
        library ieee; use ieee.std_logic_1164.all;
        entity t is port (clk : in std_logic; q : out std_logic_vector(3 downto 0)); end;
        architecture a of t is begin
          u : entity work.div port map (clk => clk, enable => '1', reset => '0', q => q);
        end;";
    let (sv, _) = vhdl_to_sv(src, Some("t")).unwrap();
    assert!(sv.contains("always_ff @(posedge clk)") && !sv.contains(" or posedge"), "{sv}");
}

/// G190: a signal a combinational process leaves alone on some path is a
/// latch, with a warning that names it; so is one bit of it.
#[test]
fn an_unassigned_path_in_a_combinational_process_is_a_latch() {
    let head = "library ieee; use ieee.std_logic_1164.all; use ieee.numeric_std.all;
        entity t is port (en : in std_logic; sel : in std_logic; a, b : in unsigned(3 downto 0); q : out unsigned(3 downto 0)); end;
        architecture x of t is signal l : unsigned(3 downto 0); begin q <= l;";
    let src = format!("{head}
          process (en, sel, a, b) begin
            if en = '1' then
              if sel = '1' then l <= a; else l <= b; end if;
            end if;
          end process;
        end;");
    let (sv, _) = vhdl_to_sv(&src, Some("t")).unwrap();
    assert!(sv.contains("always_latch if ("), "{sv}");
    let w = helion_zb_front::vhdl_warnings();
    assert!(w.len() == 1 && w[0].contains("`l`") && w[0].contains("it is a latch"), "{w:?}");
    let src = format!("{head} process (en, a) begin l(3 downto 1) <= a(3 downto 1); if en = '1' then l(0) <= a(0); end if; end process; end;");
    let (sv, _) = vhdl_to_sv(&src, Some("t")).unwrap();
    assert!(sv.matches("always_latch if (en)").count() == 1 && sv.contains("// l[0:0]"), "{sv}");
}
