# Every report Vivado can write for one checkpoint (batch mode).
#   vivado -mode batch -source reports_all.tcl -tclargs <checkpoint.dcp> <out_dir>
# A command this Vivado version lacks (QoR suggestions arrived in 2019.1, for example)
# is logged to missing.txt instead of stopping the run.
lassign $argv dcp out
file mkdir $out
open_checkpoint $dcp
set routed [expr {[llength [get_nets -quiet -hier -filter {ROUTE_STATUS == ROUTED}]] > 0}]
proc rep {name cmd} {
    global out
    if {[catch {uplevel 1 "$cmd -file $out/$name.rpt"} err]} {
        set f [open "$out/missing.txt" a]; puts $f "$name: $err"; close $f
    }
}
# Size and structure
rep util            {report_utilization}
rep util_hier       {report_utilization -hierarchical}
rep ram_util        {report_ram_utilization}
rep control_sets    {report_control_sets -verbose}
rep high_fanout     {report_high_fanout_nets -max_nets 50 -load_types}
rep design_analysis {report_design_analysis -complexity -congestion -timing -max_paths 20}
rep qor_suggest     {report_qor_suggestions}
rep qor_assess      {report_qor_assessment}
# Timing
rep timing_summary  {report_timing_summary -max_paths 20 -report_unconstrained -check_timing_verbose}
rep timing_paths    {report_timing -max_paths 200 -nworst 1 -sort_by slack -input_pins}
rep timing_hold     {report_timing -delay_type min -max_paths 50 -sort_by slack -input_pins}
rep clocks          {report_clocks}
rep clock_inter     {report_clock_interaction -delay_type min_max}
rep clock_networks  {report_clock_networks}
rep clock_util      {report_clock_utilization}
rep cdc             {report_cdc -details}
rep exceptions      {report_exceptions}
rep bus_skew        {report_bus_skew}
rep pulse_width     {report_pulse_width}
rep datasheet       {report_datasheet}
# Checks
rep drc             {report_drc}
rep methodology     {report_methodology}
rep ssn             {report_ssn}
rep io              {report_io}
rep route_status    {report_route_status}
# Power: default activity, then by hierarchy
rep power           {report_power}
rep power_hier      {report_power -hier all}
# Per-net routed delays feed Helion's wire model (derived values only)
if {$routed} {
    set f [open "$out/net_delays.csv" w]
    puts $f "net,driver,load,delay_ps"
    foreach n [lrange [get_nets -hier -filter {ROUTE_STATUS == ROUTED && TYPE == SIGNAL}] 0 4999] {
        foreach d [get_net_delays -of $n] {
            puts $f "$n,[get_property FROM_PIN $d],[get_property TO_PIN $d],[get_property SLOW_MAX $d]"
        }
    }
    close $f
}
