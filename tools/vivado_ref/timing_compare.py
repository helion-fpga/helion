#!/usr/bin/env python3
"""Helion's setup slack against Vivado's on the same placement and routing (G100).

    python3 timing_compare.py <prefix>

Reads `<prefix>_helion_endpoints.tsv` (timing_dump example) and
`<prefix>_vivado_paths.tsv` (timing_paths_dump.tcl after `<prefix>_fixed.tcl`),
matches endpoints by cell name (Helion's name made Verilog-safe as the
export does), and prints per endpoint Helion slack, Vivado slack and the
difference, then Vivado's split of the worst matched paths: data path
(logic, net), clock skew and uncertainty.
"""
import re
import sys

pre = sys.argv[1]
safe = lambda s: re.sub(r"[^A-Za-z0-9_]", "_", s)
h = {}
for l in open(pre + "_helion_endpoints.tsv").read().splitlines()[1:]:
    clk, ep, site, slack = l.split("\t")
    # `cnt_26_reg CFF_D` (cell, pin) or `SITE.PIN` for a hard block.
    name = ep.split(" ", 1)[1] if ep.startswith(("flop ", "LUT RAM ")) else ep.split(" ")[0]
    h.setdefault(safe(name), []).append((int(slack) / 1000, ep, site))
v = []
rows = open(pre + "_vivado_paths.tsv").read().splitlines()
head = rows[0].split("\t")
for l in rows[1:]:
    f = dict(zip(head, l.split("\t")))
    v.append(f)
match = []
for f in v:
    cell = f["endpoint"].rsplit("/", 1)[0]
    if cell in h:
        hs = min(x[0] for x in h[cell])
        match.append((float(f["slack_ns"]) - hs, hs, f))
print(f"{len(match)} of {len(v)} Vivado endpoints matched to Helion's {sum(len(x) for x in h.values())}")
if match:
    d = sorted(m[0] for m in match)
    print(f"Vivado - Helion slack (ns): min {d[0]:.3f} median {d[len(d)//2]:.3f} max {d[-1]:.3f}")
print("endpoint\thelion_slack\tvivado_slack\tdiff\tdatapath\tlogic\tnet\tskew\tuncertainty\tlevels")
for diff, hs, f in sorted(match, key=lambda m: float(m[2]["slack_ns"]))[:40]:
    print("\t".join([f["endpoint"], f"{hs:.3f}", f["slack_ns"], f"{diff:+.3f}", f["datapath_ns"], f["logic_ns"], f["net_ns"], f["skew_ns"], f["uncertainty_ns"], f["levels"]]))

# Where the difference comes from. Vivado's own split per endpoint:
#   slack = requirement + skew - uncertainty - setup - datapath
# (its skew already holds clock pessimism removal), so its setup is the
# remainder. Helion's side uses timing.rs's charges as of a9865ada: clock
# terms 35 + 394 + 278 ps and setup by pin (D by BEL, CE 205, SR 524); its
# data arrival is then the remainder of its slack.
H_CLOCK = 0.707
D_SETUP = {"A": 0.275, "B": 0.270, "C": 0.270, "D": 0.269}
D5_SETUP = {"A": 0.255, "B": 0.264, "C": 0.220, "D": 0.217}


def h_setup(ep):
    pin = ep.split()[-1]
    if pin == "CE":
        return 0.205
    if pin == "SR":
        return 0.524
    letter = pin[0] if pin[0] in "ABCD" else "A"
    return (D5_SETUP if "5FF" in pin else D_SETUP)[letter]


rows = []
for diff, hs, f in match:
    req, skew, unc = float(f["requirement_ns"]), float(f["skew_ns"]), float(f["uncertainty_ns"])
    dp, vs = float(f["datapath_ns"]), float(f["slack_ns"])
    v_setup = req + skew - unc - dp - vs
    hep = min(h[f["endpoint"].rsplit("/", 1)[0]], key=lambda x: x[0])[1]
    hsu = h_setup(hep)
    h_arr = req - hsu - H_CLOCK - hs
    # Positive: Helion charges more than Vivado (pessimistic) on that term.
    rows.append((f["endpoint"].rsplit("/", 1)[1], diff, H_CLOCK - (unc - skew), hsu - v_setup, h_arr - dp))
if rows:
    print("\npin\tn\tdiff_median\tclock_terms\tsetup\tdatapath   (ns, Helion - Vivado; median per pin)")
    for pin in sorted({r[0] for r in rows}):
        rs = [r for r in rows if r[0] == pin]
        med = lambda i: sorted(r[i] for r in rs)[len(rs) // 2]
        print(f"{pin}\t{len(rs)}\t{med(1):+.3f}\t{med(2):+.3f}\t{med(3):+.3f}\t{med(4):+.3f}")
