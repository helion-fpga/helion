-- A one-element slice at a runtime index (web corpus Vitis HLS output:
-- `zext(to_integer(unsigned(sub)) downto to_integer(unsigned(sub)))`).
library ieee; use ieee.std_logic_1164.all; use ieee.numeric_std.all;
entity top is port (d : in std_logic_vector(7 downto 0); i : in std_logic_vector(2 downto 0);
                    b : out std_logic_vector(0 downto 0); on_px : out std_logic); end;
architecture rtl of top is
  signal s : std_logic_vector(0 downto 0);
begin
  s <= d(to_integer(unsigned(i)) downto to_integer(unsigned(i)));
  b <= s;
  on_px <= '1' when s(0) = '1' and i /= "111" else '0';
end;
