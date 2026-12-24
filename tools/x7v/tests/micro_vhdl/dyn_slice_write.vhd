-- A slice of static length at a runtime position, written and read (web
-- corpus design 2, Vitis HLS `partset`: `x(sel + W - 1 downto sel) <= v`).
library ieee; use ieee.std_logic_1164.all; use ieee.numeric_std.all;
entity top is port (sel : in std_logic_vector(2 downto 0); din : in std_logic_vector(7 downto 0);
                    value : in std_logic_vector(1 downto 0);
                    dout : out std_logic_vector(7 downto 0); rd : out std_logic_vector(1 downto 0)); end;
architecture behav of top is
  signal din_tmp : std_logic_vector(9 downto 0);
  signal wide : std_logic_vector(9 downto 0);
begin
  wide <= "00" & din;
  process (din, sel, value) is
  begin
    din_tmp <= "00" & din;
    if to_integer(unsigned(sel)) >= din'low and to_integer(unsigned(sel)) <= din'high then
      din_tmp(to_integer(unsigned(sel)) + 2 - 1 downto to_integer(unsigned(sel))) <= value;
    end if;
  end process;
  dout <= din_tmp(7 downto 0);
  rd <= wide(to_integer(unsigned(sel)) + 1 downto to_integer(unsigned(sel)));
end;
