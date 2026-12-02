# Vivado's routed congestion and its per-tile routed wire use, for the
# Helion congestion metric (G104).
#   vivado -mode batch -source congestion_dump.tcl -tclargs <out> <rtl.sv> <top> [routed.dcp]
# Without a checkpoint the design is built the way the hotspot capture was
# (synth -flatten_hierarchy rebuilt, opt, place, phys_opt, route, no XDC);
# HELION_PLACE_DIRECTIVE (env) picks a place_design directive for another
# placement of the same design.
# Writes <out>/congestion.rpt (report_design_analysis -congestion) and
# <out>/pips.txt: every PIP of every routed net, one Vivado PIP name a line.
set out [lindex $argv 0]
set rtl [lindex $argv 1]
set top [lindex $argv 2]
set dcp [lindex $argv 3]
file mkdir $out
if {$dcp ne ""} {
    open_checkpoint $dcp
} else {
    read_verilog -sv $rtl
    synth_design -top $top -part xc7z020clg484-1 -flatten_hierarchy rebuilt
    opt_design
    if {[info exists ::env(HELION_PLACE_DIRECTIVE)]} { place_design -directive $::env(HELION_PLACE_DIRECTIVE) } else { place_design }
    phys_opt_design
    route_design
    write_checkpoint -force $out/routed.dcp
}
report_design_analysis -congestion -file $out/congestion.rpt
report_route_status -file $out/route_status.rpt
report_utilization -file $out/util.rpt
set nets [get_nets -hierarchical -filter {ROUTE_STATUS == ROUTED}]
set f [open $out/pips.txt w]
set n 0
foreach net $nets {
    set p [get_pips -quiet -of_objects $net]
    if {[llength $p]} { puts $f [join $p "\n"]; incr n [llength $p] }
}
close $f
puts "helion: [llength $nets] routed nets, $n pips"
