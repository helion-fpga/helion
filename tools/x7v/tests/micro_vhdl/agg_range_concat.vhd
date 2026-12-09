-- An aggregate with one range choice as the left operand of `&` (web corpus
-- billiards VGA: `s_slv_reg0 <= (C_S00_AXI_DATA_WIDTH-1 downto 1 => '0') & BTNU;`).
library ieee; use ieee.std_logic_1164.all;
entity top is port (b, c : in std_logic; lo, hi, mid : out std_logic_vector(5 downto 0)); end;
architecture rtl of top is
  constant W : integer := 6;
begin
  lo  <= (W-1 downto 1 => '0') & b;
  hi  <= b & (W-2 downto 0 => c);
  mid <= (W-1 downto 4 => '1') & c & b & (1 downto 0 => '0');
end;
