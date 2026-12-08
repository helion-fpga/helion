-- G190: latch_probe.sv in VHDL (same ports, same pins, same behaviour).
library ieee;
use ieee.std_logic_1164.all;
use ieee.numeric_std.all;

entity latch_probe is
  port (clk : in std_logic;
        sw  : in std_logic_vector(7 downto 0);
        btn : in std_logic_vector(2 downto 0);
        led : out std_logic_vector(7 downto 0));
end entity;

architecture rtl of latch_probe is
  signal ph  : unsigned(1 downto 0) := "00";
  signal en  : std_logic := '0';
  signal sel : std_logic_vector(1 downto 0) := "00";
  signal a, b, r : unsigned(3 downto 0) := "0000";
  signal l   : unsigned(3 downto 0) := "0101";
begin
  process (clk) begin
    if rising_edge(clk) then
      if ph = 2 then ph <= "00"; else ph <= ph + 1; end if;
      case ph is
        when "00" => en <= '0';
        when "01" => a <= unsigned(sw(3 downto 0)); b <= unsigned(sw(7 downto 4)); sel <= btn(2 downto 1);
        when others => en <= btn(0);
      end case;
      r <= l + 1;
    end if;
  end process;
  process (en, sel, a, b) begin
    if en = '1' then
      case sel is
        when "00" => l <= a;
        when "01" => l <= b;
        when "10" => l <= a xor b;
        when others => null;
      end case;
    end if;
  end process;
  led <= std_logic_vector(r) & std_logic_vector(l);
end architecture;
