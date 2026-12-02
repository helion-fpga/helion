"""G172: an inout port is compared, and a released pad reads its pull.

The plasma's I2C SDA (`hdmi_sda : inout`, XDC `PULLUP true`) was left out of
the co-simulation: VHDL inout ports never reached the compared outputs, and a
released pad read z on both sides instead of the 1 the board's pull-up gives.
Run: python3 tests/tristate.py (from tools/x7v).
"""
import os
import sys
import tempfile

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from x7v import cosim, mmcm  # noqa: E402

XDC = """
set_property -dict {PACKAGE_PIN Y16 IOSTANDARD LVCMOS33 PULLUP true} [get_ports sda]
set_property -dict {PACKAGE_PIN AA18 IOSTANDARD LVCMOS33} [get_ports scl]
set_property PULLTYPE PULLDOWN [get_ports {d[0]}]
"""
VHDL = """entity t is port (clk : in std_logic; scl : out std_logic; sda : inout std_logic); end t;"""

with tempfile.TemporaryDirectory() as d:
    x = os.path.join(d, "t.xdc")
    open(x, "w").write(XDC)
    assert cosim.parse_pulls(x) == {"sda": "H", "d[0]": "L"}, cosim.parse_pulls(x)
    v = os.path.join(d, "t.vhd")
    open(v, "w").write(VHDL)
    ports = cosim.vhdl_ports([v], "t")
    assert [(p.name, p.direction) for p in ports] == [("clk", "in"), ("scl", "out"), ("sda", "inout")]
    tb = cosim.vhdl_tb("t", ports, "clk", [], ["scl", "sda"], "s", "o", {"sda": "H"})
    assert "  sda <= 'H';" in tb, tb
    vtb = cosim.rtl_verilog_tb("t", ports, "clk", [], ["scl", "sda"], 4, "s", "o", {"sda": "H"})
    assert "pullup (sda);" in vtb, vtb

# The VHDL unisim shims declare what the plasma instantiates.
for name in ("PLLE2_BASE", "ODDR", "BUFG"):
    assert f"entity {name} is" in mmcm.VHDL_PRIMS and f"component {name}" in mmcm.VHDL_PRIMS, name
print("tristate: ok")
