# Every wire of every routed net's nodes, one `TILE/WIRE` a line, from a
# routed checkpoint (G104: per-track occupancy, every tile a node spans).
#   vivado -mode batch -source wires_dump.tcl -tclargs <routed.dcp> <out.txt>
open_checkpoint [lindex $argv 0]
set f [open [lindex $argv 1] w]
set n 0
foreach net [get_nets -hierarchical -filter {ROUTE_STATUS == ROUTED}] {
    set w [get_wires -quiet -of_objects [get_nodes -quiet -of_objects $net]]
    if {[llength $w]} { puts $f [join $w "\n"]; incr n [llength $w] }
}
close $f
puts "helion: $n wires"
