# G94 clock-PIP specimens (Vivado 2017.3, 7-series): random legal sites for
# every CMT, global buffer and CMT-fed regional buffer; Vivado places and routes;
# record the clock PIPs and a bitstream. Generalizes tools/vivado-extract
# clkfuzz.tcl (branch claude/vivado-extract-40922a) to PLLs and the PS7.
# Usage: clkspec.tcl <outdir> <part> <top> <rtl.v> <xdc> <seed> <count> [ccpad]
#   ccpad: 1 = move port `clk` to a random clock-capable pin per specimen.
# Writes spec_<seed>_<n>.bit.gz and spec_<seed>_<n>.pips.tsv.gz (net, tile,
# tile type, pip) for every net driven by a clock buffer, CMT, input buffer
# or a PS7 FCLKCLK pin.
if {[llength $argv] == 0 && [info exists ::env(VX_ARGS)]} { set argv $::env(VX_ARGS) }
lassign $argv out part top rtl xdc seed count ccpad
set out [file normalize $out]
file mkdir $out
set log [open $out/clkspec.log a]
proc note {msg} { global log; puts $log $msg; flush $log; puts $msg }
expr {srand($seed)}
proc pick {l} { lindex $l [expr {int(rand() * [llength $l])}] }
# REF_NAME of the cell driving a buffer's first clock input.
proc drv_ref {cell} {
    set p [lindex [get_pins -quiet -of $cell -filter {REF_PIN_NAME == I || REF_PIN_NAME == I0}] 0]
    if {$p eq ""} { return "" }
    set d [get_pins -quiet -leaf -of [get_nets -of $p] -filter {DIRECTION == OUT}]
    if {$d eq ""} { return "" }
    return [list [get_property REF_NAME [get_cells -of $d]] [get_cells -of $d]]
}

if {![file exists $out/synth.dcp]} {
    create_project -in_memory -part $part
    read_verilog $rtl
    read_xdc $xdc
    synth_design -top $top -part $part -flatten_hierarchy rebuilt
    write_checkpoint -force $out/synth.dcp
    close_project
}
for {set n 0} {$n < $count} {incr n} {
    set id [format "%d_%03d" $seed $n]
    if {[file exists $out/spec_$id.bit.gz]} continue
    open_checkpoint $out/synth.dcp
    set_property SEVERITY Warning [get_drc_checks -quiet {NSTD-1 UCIO-1 RTSTAT-10 PDRC-153 LUTLP-1 BIVC-1 PLCK-12 PLHOLDVIO-2 REQP-1576}]
    set regions [get_clock_regions]
    if {$ccpad eq "1"} {
        set pins [get_package_pins -quiet -filter {IS_CLK_CAPABLE && IS_MASTER}]
        if {[llength $pins]} {
            set pp [pick $pins]
            set bank [get_property BANK $pp]
            set std [expr {$bank in {13 33 0 500 501 502} ? "LVCMOS33" : "LVCMOS18"}]
            catch {set_property -dict [list PACKAGE_PIN $pp IOSTANDARD $std] [get_ports clk]}
        }
    }
    set pad [expr {[llength [get_ports -quiet clk]] ? [get_property PACKAGE_PIN [get_ports clk]] : "-"}]
    # CMTs: distinct random sites of their own type.
    array unset creg
    foreach c [get_cells -hier -filter {REF_NAME == MMCME2_ADV || REF_NAME == PLLE2_ADV}] {
        set s [pick [get_sites -filter "SITE_TYPE == [get_property REF_NAME $c]"]]
        set_property LOC $s $c
        set creg($c) [get_clock_regions -of [get_sites $s]]
    }
    # Global buffers: distinct random sites; a PS7-fed one among the upper 16,
    # the only ones the region X1Y1 HROW (where FCLK enters) reaches.
    set bufg_sites [get_sites -filter {SITE_TYPE == BUFGCTRL}]
    set top_sites [lsearch -all -inline -regexp $bufg_sites {BUFGCTRL_X0Y(1[6-9]|2[0-9]|3[01])$}]
    set used {}
    foreach b [get_cells -hier -filter {REF_NAME =~ BUFG*}] {
        set pool [expr {[lindex [drv_ref $b] 0] eq "PS7" ? $top_sites : $bufg_sites}]
        set s [pick $pool]
        while {[lsearch $used $s] >= 0} { set s [pick $pool] }
        lappend used $s
        set_property LOC $s $b
    }
    # A CMT's regional buffers (BUFHCE, BUFR) take random sites in its region.
    # The PS7's BUFHCEs and every flop are left to the placer: it keeps each
    # region within its 12 clocks (Place 30-33) and picks a BUFHCE the PS7's
    # dedicated path reaches (Place 30-470: not every one in X1Y1 is).
    set taken {}
    foreach buf [get_cells -hier -filter {REF_NAME =~ BUF*}] {
        set bt [get_property REF_NAME $buf]
        lassign [drv_ref $buf] dref dcell
        if {[string match BUFG* $bt] || ![info exists creg($dcell)]} continue
        set cand [get_sites -quiet -of [get_clock_regions $creg($dcell)] -filter "SITE_TYPE == $bt"]
        foreach t $taken { set cand [lsearch -all -inline -not -exact $cand $t] }
        if {[llength $cand]} { set s [pick $cand]; lappend taken $s; set_property LOC $s $buf }
    }
    # Random LOCs break the clock placer's dedicated-route pairing (Place 30-150/30-574).
    # The PS7's FCLK nets keep their dedicated route: that is the path measured.
    set_property CLOCK_DEDICATED_ROUTE FALSE [get_nets -of [get_pins -of [get_cells -hier -filter {REF_NAME =~ BUF* || REF_NAME == MMCME2_ADV || REF_NAME == PLLE2_ADV || REF_NAME =~ IBUF*}] -filter {DIRECTION == OUT}]]
    set cmts {}
    foreach c [array names creg] { lappend cmts [get_property LOC [get_cells $c]] }
    set cmts [join $cmts ,]
    if {[catch {place_design; route_design} e]} { note "$id\tFAIL\t$cmts\t$pad\t[string map {\n " "} $e]"; close_design; continue }
    set unrouted [llength [get_nets -quiet -hier -filter {ROUTE_STATUS != ROUTED && ROUTE_STATUS != INTRASITE && ROUTE_STATUS != NOLOADS && TYPE != POWER && TYPE != GROUND}]]
    set_property BITSTREAM.GENERAL.COMPRESS FALSE [current_design]
    set pf [open $out/spec_$id.pips.tsv w]
    set nets [get_nets -quiet -of [get_pins -of [get_cells -hier -filter {REF_NAME =~ BUF* || REF_NAME == MMCME2_ADV || REF_NAME == PLLE2_ADV || REF_NAME =~ IBUF*}] -filter {DIRECTION == OUT}]]
    set nets [concat $nets [get_nets -quiet -of [get_pins -quiet -of [get_cells -hier -filter {REF_NAME == PS7}] -filter {REF_PIN_NAME =~ FCLKCLK*}]]]
    foreach net [lsort -unique $nets] {
        foreach p [get_pips -quiet -of $net] {
            set t [get_tiles -of $p]
            puts $pf "$net\t$t\t[get_property TYPE $t]\t$p"
        }
    }
    close $pf
    if {[catch {write_bitstream -force $out/spec_$id.bit} e]} {
        note "$id\tBIT_FAIL\t$cmts\t$pad\t[string map {\n " "} $e]"
    } else {
        exec gzip -f $out/spec_$id.bit $out/spec_$id.pips.tsv
        note "$id\tOK\t$cmts\t$pad\tunrouted=$unrouted"
    }
    close_design
}
note "clkspec done seed $seed"
