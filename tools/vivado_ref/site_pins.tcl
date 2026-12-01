# Cell pin -> site pin map of every cell of the given types in a routed checkpoint.
#   vivado -mode batch -source site_pins.tcl -tclargs <routed.dcp> <out.txt> [REF_NAME ...]
# One line per pin: cell, cell pin, site, tile, site pins, net type (- when unconnected).
lassign $argv dcp out
set types [lrange $argv 2 end]
if {$types eq ""} { set types RAMB36E1 }
open_checkpoint $dcp
set f [open $out w]
foreach t $types {
    foreach c [lsort [get_cells -hierarchical -filter "REF_NAME == $t"]] {
        set site [get_property LOC $c]
        set tile [get_tiles -of [get_sites $site]]
        foreach p [lsort [get_pins -of $c]] {
            set sp [get_site_pins -quiet -of $p]
            set net [get_nets -quiet -of $p]
            set names {}
            foreach s $sp { lappend names [lindex [split $s /] end] }  ;# Tcl 8.5: no lmap
            puts $f "$c [get_property REF_PIN_NAME $p] $site $tile [join $names ,] [expr {$net eq "" ? "-" : [get_property TYPE $net]}]"
        }
    }
}
close $f
