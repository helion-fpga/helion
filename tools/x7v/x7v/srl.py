"""SRL: model the SLICEM LUTs X-Ray decodes in shift-register mode (`xLUT.SRL`).

What the model rests on (no Helion code): Vivado 2017.3 builds on the xc7z020
(`tests/srl_gen.py`'s probe of every SRL16E/SRLC32E use, and
tools/svcheck/tests_hard/srl_*.sv) decoded by x7v, with Vivado's cell pin to
site pin map; behaviour from Xilinx's SRL16E/SRLC32E (`tests/srl.py` checks
the model against those unisim models through Vivado's bitstreams).

* `SRLC32E`: `xLUT.SRL`. INIT[a] is LUT bits 2a and 2a+1 (`x1` is not an
  address: Vivado leaves it unrouted). Q is O6 read at `x2..x6` (A0..A4).
  The data comes in on the LUT's `xI` pin (`xLUT.DI1MUX.xI`; the D LUT's
  `DI` always) or, with no `DI1MUX` bit, from the MC31 (Q31) of the LUT
  above (C from D, B from C, A from B): a cascade inside the slice. The
  A LUT's MC31 leaves the slice on `DMUX` (`DOUTMUX.MC31`).
* `SRL16E`: `xLUT.SRL` and `xLUT.SMALL`: two 16-deep SRLs read at
  `x2..x5`. The upper one: INIT[a] is LUT bits 32+2a and 32+2a+1, data on
  `xX`, Q on O6 with `x6` = 1 (unrouted, the IMUX default). The lower one:
  data as a 32-deep SRL's (DI1), Q on O5 (Vivado's srl_fixed, INIT 0).
* Every SRL of the slice shifts on the slice clock (falling with `CLKINV`)
  while its write enable is 1: `CE` with `WEMUX.CE`, else `WE`.

Reported as errors rather than guessed: INIT pairs that differ, a driven
`x1`, a lower SRL16 with INIT other than 0, reading O6 of a SMALL LUT whose
`x6` is not 1, O5 of a 32-deep SRL or MC31 of a SMALL one, data from the
MC31 of a LUT that is not a 32-deep SRL, and SRL and RAM LUTs in one slice.
"""
from __future__ import annotations


def _sig(site: str, pin: str) -> str:
    from .netlist import sig
    return sig(site, pin)


def lut_letters(F: set) -> list[str]:
    return [c for c in "ABCD" if f"{c}LUT.SRL" in F]


def model(x, s, nl, srl: list[str], init_of) -> None:
    """Emit the SRL LUTs `srl` of SLICEM `s`: `s__<L>` (Q, O6), `s__<L>_O5`
    and `s__<L>_MC31` (Q31)."""
    F = s.features
    n = lambda pin: _sig(s.name, pin)
    L = nl.lines
    clk = x.inp(s, "CLK", "SRL clock")
    nl.clock_sinks.append((s.name, clk))
    edge = "negedge" if "CLKINV" in F else "posedge"
    we = x.inp(s, "CE" if "WEMUX.CE" in F else "WE", "SRL shift enable")
    if any(f"{c}LUT.RAM" in F for c in "ABCD") or "WA7USED" in F or "WA8USED" in F:
        x.errors.append(f"{s.name}: SRL and LUT RAM in one slice (not validated)")
    for c in "DCBA":  # top down: a cascade reads the MC31 of the LUT above
        if c not in srl:
            continue
        small = f"{c}LUT.SMALL" in F
        init = init_of(c)
        a1 = x.inp(s, f"{c}1", f"{c}LUT SRL A1", matters=False)
        if a1 != "1'b1":
            x.errors.append(f"{s.name}.{c}1 is driven ({a1}) on an SRL LUT (not validated)")
        # DI1: the LUT's own I pin, or the MC31 of the LUT above.
        if c == "D" or f"{c}LUT.DI1MUX.{c}I" in F:
            di1, di1_why = x.inp(s, f"{c}I", f"{c}LUT SRL data", matters=False), None
        else:
            up = "DCBA"["DCBA".index(c) - 1]
            di1_why = None if up in srl and f"{up}LUT.SMALL" not in F else f"data from the {up} LUT's MC31, which is not a 32-deep SRL"
            di1 = "1'bx" if di1_why else n(up + "_MC31")
        addr = [x.inp(s, f"{c}{k}", f"{c}LUT SRL address", matters=False) for k in range(2, 6 if small else 7)]
        ra = "{" + ",".join(reversed(addr)) + "}"
        halves = [("_SRLH", 32, x.inp(s, f"{c}X", f"{c}LUT SRL16 data", matters=False)), ("_SRL", 0, di1)] if small else [("_SRL", 0, di1)]
        for suf, lo, din in halves:
            w = 16 if small else 32
            bits = [(init >> (lo + 2 * a)) & 1 for a in range(w)]
            if any((init >> (lo + 2 * a + 1)) & 1 != b for a, b in enumerate(bits)):
                x.errors.append(f"{s.name}.{c}LUT: SRL INIT {init:016x} has unequal bit pairs (not validated)")
            if small and lo == 0 and any(bits):
                x.errors.append(f"{s.name}.{c}LUT: lower SRL16 with INIT other than 0 (not validated)")
            mem = n(c + suf)
            L.append(f"reg [{w - 1}:0] {mem} = {w}'h{sum(b << a for a, b in enumerate(bits)):0{w // 4}x};")
            L.append(f"always @({edge} {clk}) if ({we}) {mem} <= {{{mem}[{w - 2}:0], {din}}};")
        lo_q = f"{n(c + '_SRL')}[{ra}]"
        if small:
            a6 = x.inp(s, f"{c}6", f"{c}LUT SRL16 half select", matters=False)
            L.append(f"wire {n(c)} = {n(c + '_SRLH')}[{ra}];" if a6 == "1'b1" else f"wire {n(c)} = 1'bx;")
            if a6 != "1'b1":
                x.x_outputs[n(c)] = f"{s.name}.{c}LUT: O6 of an SRL16 LUT with {c}6 = {a6} (not validated)"
            L.append(f"wire {n(c + '_O5')} = {lo_q};")
            L.append(f"wire {n(c + '_MC31')} = 1'bx;")
            x.x_outputs[n(c + "_MC31")] = f"{s.name}.{c}LUT: MC31 of an SRL16 LUT is not modelled"
        else:
            L.append(f"wire {n(c)} = {lo_q};")
            L.append(f"wire {n(c + '_O5')} = 1'bx;")
            x.x_outputs[n(c + "_O5")] = f"{s.name}.{c}LUT: O5 of a 32-deep SRL LUT is not modelled"
            L.append(f"wire {n(c + '_MC31')} = {n(c + '_SRL')}[31];")
        if di1_why:
            # Only an error if the half that shifts DI1 is read.
            for o in ([n(c + "_O5")] if small else [n(c), n(c + "_MC31")]):
                x.x_outputs.setdefault(o, f"{s.name}.{c}LUT: {di1_why}")
