# Vivado directed-routing strings from a net's pips (G20: FIXED_ROUTE in
# Helion's export). A pip is {tile src_wire dst_wire} in X-Ray names; Vivado
# itself names the nodes, so no node naming is guessed here. The string is
# the route tree from the driver: a node's last child continues the line,
# every other child is a `{ ... }` branch. Nodes are written by their full
# name (TILE/WIRE): a long line drives same-named wires at more than one
# tap, and by wire name alone Vivado followed the wrong one (20 of 1,447
# PicoRV32 nets and about 350 of 6,000 Ibex nets refused).
proc helion_node {tile wire} {
    set w [get_wires -quiet $tile/$wire]
    if {$w eq ""} { error "helion_route: no wire $tile/$wire" }
    return [get_nodes -of_objects $w]
}
proc helion_walk {n kidsName} {
    upvar $kidsName kids
    set s $n
    set ks [expr {[info exists kids($n)] ? $kids($n) : {}}]
    foreach k [lrange $ks 0 end-1] { append s " \{ [helion_walk $k kids] \}" }
    if {[llength $ks]} { append s " [helion_walk [lindex $ks end] kids]" }
    return $s
}
proc helion_route_string {pips} {
    array set kids {}
    array set up {}
    set seen {}
    foreach p $pips {
        lassign $p tile src dst
        set u [helion_node $tile $src]
        set d [helion_node $tile $dst]
        if {$u eq $d} continue
        if {[info exists up($d)]} { error "helion_route: node $d driven twice" }
        set up($d) $u
        lappend kids($u) $d
        lappend seen $u $d
    }
    set roots {}
    foreach n [lsort -unique $seen] { if {![info exists up($n)]} { lappend roots $n } }
    if {[llength $roots] != 1} { error "helion_route: [llength $roots] roots ($roots)" }
    return "\{ [helion_walk [lindex $roots 0] kids] \}"
}
# The edges of a route string, {parent child} by node wire name (a tile
# prefix dropped, as Vivado's own ROUTE strings have none), sorted: two
# strings route the same when their edge sets are equal.
proc helion_route_edges {s} {
    set toks [string map {"{" " { " "}" " } "} $s]
    set edges {}
    set stack {}
    set prev ""
    foreach t $toks {
        if {$t eq "\{"} { lappend stack $prev; continue }
        if {$t eq "\}"} { set prev [lindex $stack end]; set stack [lrange $stack 0 end-1]; continue }
        set t [lindex [split $t /] end]
        if {$prev ne ""} { lappend edges [list $prev $t] }
        set prev $t
    }
    return [lsort $edges]
}
