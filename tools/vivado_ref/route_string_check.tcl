# Check crates/helion-xilinx7/src/vivado_route.tcl against Vivado's own routing (G20 guard):
#   vivado -mode batch -source route_string_check.tcl -tclargs <routed.dcp> [max_nets]
# For every routed signal net: rebuild the route string from the net's pips
# and compare its edges with the ROUTE property; then, on up to 20 nets,
# unroute, set FIXED_ROUTE to the rebuilt string and require the net to come
# back routed with the same edges. Prints "route_string_check: PASS" or FAIL.
source [file join [file dirname [info script]] .. .. crates helion-xilinx7 src vivado_route.tcl]
lassign $argv dcp maxn
if {$maxn eq ""} { set maxn 100000 }
open_checkpoint $dcp
set nets [lrange [get_nets -hierarchical -filter {ROUTE_STATUS == ROUTED && TYPE == SIGNAL}] 0 [expr {$maxn - 1}]]
set ok 0; set bad 0; set strings [dict create]
foreach n $nets {
    set pips {}
    foreach p [get_pips -of_objects $n] {
        if {![regexp {^([^/]+)/[^.]+\.(.+?)(?:<<->>|->>|->)(.+)$} $p -> tile a b]} { error "pip name $p" }
        set u [get_nodes -uphill -of_objects $p]
        # A bidirectional pip used backwards: take the wires in route order.
        if {$u ne [get_nodes -of_objects [get_wires $tile/$a]]} { lassign [list $b $a] a b }
        lappend pips [list $tile $a $b]
    }
    if {[catch {set s [helion_route_string $pips]} e]} { incr bad; if {$bad <= 10} { puts "MISMATCH $n: $e" }; continue }
    set want [helion_route_edges [get_property ROUTE $n]]
    if {[helion_route_edges $s] eq $want} { incr ok; dict set strings $n $s } else {
        incr bad
        if {$bad <= 10} { puts "MISMATCH $n\n  vivado: [get_property ROUTE $n]\n  helion: $s" }
    }
}
puts "route strings: $ok equal, $bad differ, of [llength $nets] routed signal nets"
set fixed_ok 0; set fixed_bad 0
foreach n [lrange [dict keys $strings] 0 19] {
    set want [helion_route_edges [get_property ROUTE $n]]
    route_design -unroute -nets $n
    set_property FIXED_ROUTE [dict get $strings $n] $n
    set got [helion_route_edges [get_property ROUTE $n]]
    if {$got eq $want && [get_property IS_ROUTE_FIXED $n]} { incr fixed_ok } else { incr fixed_bad; puts "FIXED_ROUTE MISMATCH $n: [get_property ROUTE $n]" }
}
report_route_status -file route_status_after_fix.rpt
puts "fixed routes: $fixed_ok restored, $fixed_bad not"
puts "route_string_check: [expr {$bad == 0 && $fixed_bad == 0 && $ok > 0 ? "PASS" : "FAIL"}]"
