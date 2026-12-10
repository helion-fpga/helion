-- An asynchronous load of a value that is not constant (web corpus Digital-2-Labs
-- countdown counter: `if set = '1' then msb_counter <= initialval1; elsif
-- rising_edge(clk) then ...`). Vivado builds a cleared flop, a preset flop and
-- a latch per bit; so does Helion.
library ieee; use ieee.std_logic_1164.all; use ieee.numeric_std.all;
entity top is port (clk, set : in std_logic; v : in std_logic_vector(2 downto 0);
                    q : out std_logic_vector(2 downto 0); done : out std_logic); end;
architecture rtl of top is
  signal r : unsigned(2 downto 0) := "000";
begin
  process (clk, set) begin
    if set = '1' then r <= unsigned(v);
    elsif rising_edge(clk) then
      if r /= 0 then r <= r - 1; end if;
    end if;
  end process;
  q <= std_logic_vector(r);
  done <= '1' when r = 0 else '0';
end;
