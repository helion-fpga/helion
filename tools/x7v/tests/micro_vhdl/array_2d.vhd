-- A two-dimensional array: constants, a whole-array load, a read and a write
-- by two indices (web corpus OLED controller: `array (0 to 3, 0 to 15) of
-- std_logic_vector(7 downto 0)`, `current_screen(conv_integer(page), index)`).
library ieee; use ieee.std_logic_1164.all; use ieee.numeric_std.all;
entity top is port (clk, load, we : in std_logic; page : in std_logic_vector(1 downto 0); col : in std_logic_vector(1 downto 0);
                    d : in std_logic_vector(3 downto 0); q, k : out std_logic_vector(3 downto 0)); end;
architecture rtl of top is
  type mem2 is array (0 to 3, 0 to 3) of std_logic_vector(3 downto 0);
  constant init_screen : mem2 := ((x"1", x"2", x"3", x"4"), (x"A", x"B", x"C", x"D"), (x"5", x"6", x"7", x"8"), (x"9", x"E", x"F", x"0"));
  signal screen : mem2 := (others => (others => x"0"));
begin
  process (clk) begin
    if rising_edge(clk) then
      if load = '1' then screen <= init_screen;
      elsif we = '1' then screen(to_integer(unsigned(page)), to_integer(unsigned(col))) <= d;
      end if;
      q <= screen(to_integer(unsigned(page)), to_integer(unsigned(col)));
    end if;
  end process;
  k <= init_screen(2, to_integer(unsigned(col)));
end;
