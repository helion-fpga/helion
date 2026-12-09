-- x**n with a signal base and a small static exponent (web corpus billiards VGA:
-- `(hcount - holes(j).x)**2 + (vcount - holes(j).y)**2 <= HOLE_RADIUS**2`).
library ieee; use ieee.std_logic_1164.all; use ieee.numeric_std.all;
entity top is port (a, b : in std_logic_vector(3 downto 0); inside : out std_logic;
                    sq : out std_logic_vector(7 downto 0); cube : out std_logic_vector(11 downto 0)); end;
architecture rtl of top is
  constant RADIUS : integer := 5;
  signal x, y : integer range 0 to 15;
begin
  x <= to_integer(unsigned(a)); y <= to_integer(unsigned(b));
  inside <= '1' when (x - 7)**2 + (y - 8)**2 <= RADIUS**2 else '0';
  sq <= std_logic_vector(to_unsigned(x**2, 8));
  cube <= std_logic_vector(to_unsigned(y**3, 12));
end;
