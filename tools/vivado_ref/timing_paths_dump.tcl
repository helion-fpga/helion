# After a Helion export's `<name>_fixed.tcl` (Vivado on Helion's routes),
# one line per setup endpoint (G100): the endpoint pin, its cell's LOC and
# BEL, the startpoint pin, slack, data path delay (logic, net), clock skew,
# uncertainty, requirement and logic levels. Run in the same session:
#   vivado -mode batch -source wrapper.tcl, wrapper = source <fixed>; source this
# with `::helion_dump` set to the output file.
set f [open $::helion_dump w]
puts $f "endpoint\tloc\tbel\tstartpoint\tslack_ns\tdatapath_ns\tlogic_ns\tnet_ns\tskew_ns\tuncertainty_ns\trequirement_ns\tlevels\tclock"
foreach p [get_timing_paths -setup -max_paths 100000 -nworst 1 -unique_pins] {
    set ep [get_property ENDPOINT_PIN $p]
    set c [get_cells -quiet -of_objects [get_pins -quiet $ep]]
    set row [list $ep [get_property -quiet LOC $c] [get_property -quiet BEL $c] [get_property STARTPOINT_PIN $p]]
    foreach k {SLACK DATAPATH_DELAY DATAPATH_LOGIC_DELAY DATAPATH_NET_DELAY SKEW UNCERTAINTY REQUIREMENT LOGIC_LEVELS ENDPOINT_CLOCK} {
        lappend row [get_property -quiet $k $p]
    }
    puts $f [join $row "\t"]
}
close $f
