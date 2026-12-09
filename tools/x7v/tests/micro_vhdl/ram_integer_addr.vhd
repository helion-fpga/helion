-- A RAM addressed by plain `integer` signals (web corpus FFT_FPGA fft_out_ram:
-- `w_addr : in integer`). The address is the low bits. (The corpus RAM is a
-- shared variable; nvc refuses one outside --relaxed, so this is a signal.)
library ieee; use ieee.std_logic_1164.all; use ieee.numeric_std.all;
entity top is port (clk, we, re : in std_logic; wa, ra : in std_logic_vector(3 downto 0);
                    di : in std_logic_vector(3 downto 0); do : out std_logic_vector(3 downto 0)); end;
architecture rtl of top is
  type ram_type is array (15 downto 0) of std_logic_vector(3 downto 0);
  signal ram : ram_type := (others => (others => '0'));
  signal w_addr, r_addr : integer := 0;
begin
  w_addr <= to_integer(unsigned(wa)); r_addr <= to_integer(unsigned(ra));
  process (clk) begin
    if rising_edge(clk) then
      if we = '1' then ram(w_addr) <= di; end if;
    end if;
  end process;
  process (clk) begin
    if rising_edge(clk) then
      if re = '1' then do <= ram(r_addr); end if;
    end if;
  end process;
end;
