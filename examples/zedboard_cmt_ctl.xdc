# ZedBoard (xc7z020clg484-1) pins for examples/zedboard_cmt_ctl.sv, from the
# Digilent ZedBoard master XDC (as in zedboard_mmcm.xdc and zedboard_pico_soc.xdc).
set_property PACKAGE_PIN Y9 [get_ports {clk}]
set_property IOSTANDARD LVCMOS33 [get_ports {clk}]
create_clock -period 10.000 -name sys_clk [get_ports {clk}]
# BTNC (bank 34, at VADJ: LVCMOS18 as in zedboard_pico_soc.xdc).
set_property PACKAGE_PIN P16 [get_ports {rst}]
set_property IOSTANDARD LVCMOS18 [get_ports {rst}]
set_clock_groups -asynchronous -group [get_clocks -of_objects [get_pins u_mmcm/CLKOUT0]] -group [get_clocks -of_objects [get_pins u_pll/CLKOUT0]]
set_property PACKAGE_PIN T22 [get_ports {led[0]}]
set_property PACKAGE_PIN T21 [get_ports {led[1]}]
set_property PACKAGE_PIN U22 [get_ports {led[2]}]
set_property PACKAGE_PIN U21 [get_ports {led[3]}]
set_property PACKAGE_PIN V22 [get_ports {led[4]}]
set_property PACKAGE_PIN W22 [get_ports {led[5]}]
set_property PACKAGE_PIN U19 [get_ports {led[6]}]
set_property PACKAGE_PIN U14 [get_ports {led[7]}]
set_property IOSTANDARD LVCMOS33 [get_ports {led[*]}]
