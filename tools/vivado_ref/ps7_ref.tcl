# ZedBoard PS7 reference: board-preset Zynq PS + AXI GPIO on the LEDs.
# vivado -mode batch -source ps7_ref.tcl -tclargs <out_dir>
set out [file normalize [lindex $argv 0]]
file mkdir $out
create_project -force zp $out/proj -part xc7z020clg484-1
set boards [get_board_parts -quiet *zed*]
puts "board parts: $boards"
if {[llength $boards]} { set_property board_part [lindex [lsort $boards] end] [current_project] }
create_bd_design zed_ps7
set ps [create_bd_cell -type ip -vlnv xilinx.com:ip:processing_system7 ps7]
if {[llength $boards]} {
    apply_bd_automation -rule xilinx.com:bd_rule:processing_system7 -config {make_external "FIXED_IO, DDR" apply_board_preset "1"} $ps
} else {
    make_bd_intf_pins_external [get_bd_intf_pins ps7/DDR] [get_bd_intf_pins ps7/FIXED_IO]
}
set gpio [create_bd_cell -type ip -vlnv xilinx.com:ip:axi_gpio gpio]
set_property -dict [list CONFIG.C_GPIO_WIDTH 8 CONFIG.C_ALL_OUTPUTS 1] $gpio
apply_bd_automation -rule xilinx.com:bd_rule:axi4 -config {Master "/ps7/M_AXI_GP0" Clk "Auto"} [get_bd_intf_pins gpio/S_AXI]
create_bd_port -dir O -from 7 -to 0 led
connect_bd_net [get_bd_pins gpio/gpio_io_o] [get_bd_ports led]
validate_bd_design
save_bd_design
set_property synth_checkpoint_mode None [get_files zed_ps7.bd]
generate_target all [get_files zed_ps7.bd]
make_wrapper -files [get_files zed_ps7.bd] -top
add_files -norecurse [glob [file dirname [get_files zed_ps7.bd]]/hdl/zed_ps7_wrapper.v]
set f [open $out/led.xdc w]
foreach {i p} {0 T22 1 T21 2 U22 3 U21 4 V22 5 W22 6 U19 7 U14} { puts $f "set_property -dict {PACKAGE_PIN $p IOSTANDARD LVCMOS33} \[get_ports {led[$i]}\]" }
close $f
read_xdc $out/led.xdc
synth_design -top zed_ps7_wrapper
opt_design; place_design; route_design
report_utilization -file $out/util.txt
report_timing_summary -file $out/timing_summary.txt
write_bitstream -force $out/zed_ps7.bit
write_hwdef -force -file $out/zed_ps7.hdf
file copy -force {*}[glob -nocomplain [file dirname [get_files zed_ps7.bd]]/ip/*ps7*/ps7_init*] $out
puts "ps7_init files: [glob -nocomplain $out/ps7_init*]"
