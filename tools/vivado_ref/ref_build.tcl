# Vivado reference build for comparing against Helion (batch mode).
#   vivado -mode batch -source ref_build.tcl -tclargs <out_dir> <top> <part> <xdc> <rtl>...
# Writes into <out_dir>: utilization, timing summary, the 50 worst paths,
# clock use, per-step runtimes, the bitstream, and a routed checkpoint.
lassign $argv out top part xdc
set rtl [lrange $argv 4 end]
file mkdir $out
set t0 [clock milliseconds]
proc step {name body} {
    global out
    set t [clock milliseconds]
    uplevel 1 $body
    set f [open "$out/runtime.txt" a]; puts $f "$name [expr {[clock milliseconds] - $t}] ms"; close $f
}
# Optional Verilog defines, e.g. REF_DEFINES="VERILATOR"
set defs {}
if {[info exists ::env(REF_DEFINES)]} { foreach d $::env(REF_DEFINES) { lappend defs -verilog_define $d } }
foreach f $rtl {
    if {[string match *.vhd* $f]} { read_vhdl $f } elseif {[string match *.sv $f]} { read_verilog -sv $f } else { read_verilog $f }
}
read_xdc $xdc
step synth { synth_design -top $top -part $part -flatten_hierarchy rebuilt {*}$defs }
report_utilization -hierarchical -file $out/synth_util_hier.txt
write_checkpoint -force $out/synth.dcp
step opt   { opt_design }
step place { place_design }
step phys  { phys_opt_design }
write_checkpoint -force $out/placed.dcp
step route { route_design }
report_utilization -file $out/util.txt
report_timing_summary -max_paths 10 -file $out/timing_summary.txt
report_timing -max_paths 50 -nworst 1 -sort_by slack -input_pins -file $out/timing_paths.txt
report_clock_utilization -file $out/clocks.txt
report_drc -file $out/drc.txt
write_checkpoint -force $out/routed.dcp
step bitstream { write_bitstream -force $out/$top.bit }
set f [open "$out/runtime.txt" a]; puts $f "total [expr {[clock milliseconds] - $t0}] ms"; close $f
