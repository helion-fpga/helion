"""Block RAM: decode RAMB18E1 / RAMB36E1 configuration and model it for co-simulation.

What the model rests on (no Helion code):

* Project X-Ray's BRAM_L/BRAM_R database. A BRAM tile holds two RAMB18
  halves, `RAMB18_Y0` (site FIFO18E1, wires `BRAM_FIFO18_*`) and
  `RAMB18_Y1` (site RAMB18E1, wires `BRAM_RAMB18_*`), each with its own
  configuration bits (widths, write modes, registers, INIT/SRVAL, INIT_xx
  and INITP_xx contents). A RAMB36 has no storage of its own: the tile's
  RAMB36 site pins are wired to the two halves bit-interleaved
  (`DOADO[2k]` is the lower half's `DOADO[k]`, `DOADO[2k+1]` the upper's,
  same for DI/DIP/DOP), and both halves see the same address. So x7v models
  the two halves, each exactly as its own bits configure it, which is the
  hardware whether the design called it one RAMB36E1 or two RAMB18E1s.
* UG473 (7 Series FPGAs Memory Resources) for behaviour: synchronous read,
  port widths 1/2/4/9/18 (SDP 36), WRITE_FIRST / READ_FIRST / NO_CHANGE,
  optional output register (DO_REG, REGCE, RSTREG, RSTREG_PRIORITY),
  RSTRAM resetting the output latch to SRVAL, INIT_A/B as the power-up
  output value. Memory layout: a width-w port at address a reads data bits
  [a*d + d-1 : a*d] of the 16 Kb array (d = 1, 2, 4, 8, 16, 32 data bits)
  and parity bits [a*p + p-1 : a*p] of the 2 Kb parity array (p = 0, 0, 0,
  1, 2, 4); INIT_xx holds data bits [256*xx + 255 : 256*xx], INITP_xx
  parity bits.
* X-Ray feature naming: `Z` features are stored inverted, `ZINV_<pin>` set
  means the pin is not inverted. `ZINIT_x` / `ZSRVAL_x` are also bit-reversed:
  field bit i set means latch bit 17 - i is 0, and a 9-bit port's parity
  (INIT bit 8) is latch bit 16 (measured on Vivado 2017.3 builds,
  tools/x7v/tests/ramb36_gen.py ramb18_probe: 16 of 16 values).

A RAMB36 port 1 or 9 bits wide (`RAMB36.BRAM36_*_WIDTH_*_1`) couples the
halves: the address LSB picks the half that holds the bit (the parity bit
at 9 bits), and the lower half's pins carry it. Such a tile is modelled as
one RAMB36 (`x7v_ramb36`, one array in RAMB36 bit order; checked against
Xilinx's unisim RAMB36E1 in tests/ramb36_unisim.py) instead of two halves.

A RAMB36 with ECC (`RAMB36.EN_ECC_*`) or in a cascade
(`RAMB36.RAM_EXTENSION_*_LOWER`, and the RAMB36 above it) is one x7v_ramb36
too, as is an SDP RAMB36 in the 1-bit mode (checked against RAMB36E1 in
tests/bram_ext_unisim.py).

A FIFO in synchronous mode is x7v_fifo (model_fifo; checked against
FIFO18E1 / FIFO36E1 in tests/fifo_unisim.py).

Reported as errors rather than guessed: an asynchronous or first-word
fall-through FIFO, RSTRAM in ECC mode, and SDP with DOA_REG != DOB_REG.

Write enables: each site lane (`WEA0..3`, `WEBWE0..7`) gates one nibble of
the half's row (bits 4l..4l+3 of a 16-bit row, of a 32-bit row for the
36-bit SDP write), and parity bit j of half h is gated by lane 2j + h. This
is the one rule that fits every wiring Vivado 2017.3 chose
(tools/x7v/tests/ramb36_gen.py): RAMB18 x18 WE[k] -> lanes 2k, 2k+1;
RAMB36 x36 WE[k] -> lane k of both halves; RAMB36 x18 WE[0] -> lanes 0, 2.
"""
from __future__ import annotations

import re
from dataclasses import dataclass

HALVES = {"FIFO18E1": ("RAMB18_Y0", "BRAM_FIFO18_"), "RAMB18E1": ("RAMB18_Y1", "BRAM_RAMB18_")}
WRITE_MODES = ("WRITE_FIRST", "READ_FIRST", "NO_CHANGE")
# A RAMB36 port 1 or 9 bits wide: the tile is one x7v_ramb36 (model_ramb36).
W1_TILE = ("RAMB36.BRAM36_READ_WIDTH_A_1", "RAMB36.BRAM36_READ_WIDTH_B_1",
           "RAMB36.BRAM36_WRITE_WIDTH_A_1", "RAMB36.BRAM36_WRITE_WIDTH_B_1")
# ECC and cascade span the whole RAMB36: such a tile is one x7v_ramb36 too.
WHOLE_TILE = W1_TILE + ("RAMB36.EN_ECC_READ", "RAMB36.EN_ECC_WRITE",
                        "RAMB36.RAM_EXTENSION_A_LOWER", "RAMB36.RAM_EXTENSION_B_LOWER")

# Block RAM ECC (UG473: a Hamming SEC-DED code over 64 data bits): data bit i
# sits at the i-th code word position that is not a power of two (3, 5, 6, 7,
# 9, ...); parity bit j < 7 covers the data bits whose position has bit j set,
# parity bit 7 is the parity of the other 71. Checked against Xilinx's
# RAMB36E1 ECCPARITY in tests/bram_ext_unisim.py.
ECC_POS = [p for p in range(3, 72) if p & (p - 1)]
ECC_H = [sum(1 << i for i, p in enumerate(ECC_POS) if p >> j & 1) for j in range(7)]


def ecc_parity(d: int) -> int:
    p = [bin(d & m).count("1") & 1 for m in ECC_H]
    return sum(b << j for j, b in enumerate(p)) | ((bin(d).count("1") + sum(p)) & 1) << 7


@dataclass
class Half:
    """One RAMB18 half as its configuration bits set it."""
    in_use: bool
    ra: int            # read width A (36 = SDP read on port A)
    rb: int
    wa: int
    wb: int            # write width B (36 = SDP write on port B)
    wmode_a: str
    wmode_b: str
    doa_reg: bool
    dob_reg: bool
    regce_pri_a: bool  # RSTREG_PRIORITY_A = REGCE
    regce_pri_b: bool
    init_a: int        # 18 bits each
    init_b: int
    srval_a: int
    srval_b: int
    data: int          # 16384 bits
    parity: int        # 2048 bits
    fifo: bool
    zinv: frozenset    # pins whose inversion is disabled

    @property
    def mode(self) -> str:
        return "SDP" if 36 in (self.ra, self.wb) else "TDP"


def _width(F: set, key: str) -> int:
    # Width 1 is the all-clear encoding, so it never shows as a feature.
    ws = [int(f.rsplit("_", 1)[1]) for f in F if f.startswith(key + "_")]
    return ws[0] if len(ws) == 1 else 1


def latch(F: set, name: str, width: int) -> int:
    """`ZINIT_x` / `ZSRVAL_x` bits -> the port's INIT / SRVAL (module doc)."""
    v = sum(1 << (17 - i) for i in range(18) if f"{name}[{i}]" not in F)
    if width == 9:
        b8, b16 = v >> 8 & 1, v >> 16 & 1
        v = v & ~(1 << 8 | 1 << 16) | b8 << 16 | b16 << 8
    return v


def decode_half(F: set) -> Half:
    """Site features (prefix stripped, e.g. `READ_WIDTH_A_18`) -> configuration."""
    data = par = 0
    for f in F:
        m = re.match(r"^INIT(P?)_([0-9A-F]{2})\[(\d+)\]$", f)
        if m:
            bit = 256 * int(m.group(2), 16) + int(m.group(3))
            if m.group(1):
                par |= 1 << bit
            else:
                data |= 1 << bit
    wm = lambda p: next((m for m in WRITE_MODES[1:] if f"WRITE_MODE_{p}_{m}" in F), "WRITE_FIRST")
    ra = 36 if "SDP_READ_WIDTH_36" in F else _width(F, "READ_WIDTH_A")
    rb = _width(F, "READ_WIDTH_B")
    return Half(
        in_use="IN_USE" in F,
        ra=ra,
        rb=rb,
        wa=_width(F, "WRITE_WIDTH_A"),
        wb=36 if "SDP_WRITE_WIDTH_36" in F else _width(F, "WRITE_WIDTH_B"),
        wmode_a=wm("A"), wmode_b=wm("B"),
        doa_reg="DOA_REG" in F, dob_reg="DOB_REG" in F,
        regce_pri_a="RSTREG_PRIORITY_A_REGCE" in F, regce_pri_b="RSTREG_PRIORITY_B_REGCE" in F,
        init_a=latch(F, "ZINIT_A", ra), init_b=latch(F, "ZINIT_B", rb),
        srval_a=latch(F, "ZSRVAL_A", ra), srval_b=latch(F, "ZSRVAL_B", rb),
        data=data, parity=par, fifo="FIFO_MODE" in F,
        zinv=frozenset(f[5:] for f in F if f.startswith("ZINV_")))


def tile_halves(dec) -> dict[str, dict[str, Half]]:
    """{BRAM tile: {"RAMB18_Y0"/"RAMB18_Y1": Half}} for every configured half."""
    out: dict[str, dict[str, Half]] = {}
    for t, td in dec.tiles.items():
        if td.tile_type not in ("BRAM_L", "BRAM_R"):
            continue
        for half in ("RAMB18_Y0", "RAMB18_Y1"):
            F = {f[len(half) + 1:] for f in td.features if f.startswith(half + ".")}
            if F:
                out.setdefault(t, {})[half] = decode_half(F)
    return out


def ramb36_site(dec, tile: str) -> bool:
    """The tile's RAMB36 site has bits of its own (1-bit mode, ECC, cascade).
    Only then do the bits show a RAMB36E1: in every other mode one is two
    RAMB18 halves (module doc), so both halves in use is no evidence (G52)."""
    return any(f.startswith("RAMB36.") for f in dec.tiles[tile].features)


def usage(dec) -> tuple[int, int, int]:
    """(RAMB18 halves in use, BRAM tiles with one in use, tiles whose RAMB36 site is configured)."""
    th = tile_halves(dec)
    used = {t: sum(h.in_use for h in hs.values()) for t, hs in th.items()}
    return sum(used.values()), sum(u > 0 for u in used.values()), sum(ramb36_site(dec, t) for t in th)


def summary(dec) -> list[str]:
    """One line per configured BRAM half (the `x7v bram` report), then the totals."""
    lines = []
    for t, hs in sorted(tile_halves(dec).items()):
        r36 = ramb36_site(dec, t)
        for half, h in sorted(hs.items()):
            rows = len({i // 256 for i in range(16384) if h.data >> i & 1})
            lines.append(
                f"{t}.{half}{' (RAMB36 half)' if r36 else ''}: {'in use' if h.in_use else 'NOT IN_USE'} {h.mode} "
                f"A r{h.ra}/w{h.wa} {h.wmode_a}{' DOA_REG' if h.doa_reg else ''} "
                f"B r{h.rb}/w{h.wb} {h.wmode_b}{' DOB_REG' if h.dob_reg else ''} "
                f"INIT_A={h.init_a:05x} INIT_B={h.init_b:05x} SRVAL_A={h.srval_a:05x} SRVAL_B={h.srval_b:05x} "
                f"data rows {rows}/64, data sum32 {_sum32(h.data, 16384):08x}, parity sum32 {_sum32(h.parity, 2048):08x}")
    if lines:
        halves, tiles, r36 = usage(dec)
        lines.append(f"{halves} RAMB18 halves in use in {tiles} BRAM tiles; {r36} tiles with the RAMB36 site configured")
    return lines


def _sum32(v: int, nbits: int) -> int:
    return sum((v >> (32 * i)) & 0xFFFFFFFF for i in range(nbits // 32)) & 0xFFFFFFFF


# ---- netlist models ------------------------------------------------------------

def model_ramb36(x, s, nl):
    """The RAMB36 site has no storage of its own (see module doc). A tile in
    the 1-bit mode, with ECC or in a cascade is modelled as one RAMB36
    (x7v_ramb36; its halves then model nothing); any other is two halves."""
    from .netlist import sig  # netlist imports this module
    if not any(f"RAMB36.{f}" in WHOLE_TILE for f in s.features) or "RAMB18_Y0.FIFO_MODE" in x.active.get(s.tile, ()):
        return  # two halves, or a FIFO (model_fifo)
    err = lambda m: x.errors.append(f"{s.name} ({s.tile}.RAMB36): {m}")
    tt = x.fab.tt(x.db.tilegrid[s.tile]["type"])
    idx = {st["type"]: i for i, st in enumerate(tt.sites)}
    halves = [x.site_at(s.tile, idx["FIFO18E1"]), x.site_at(s.tile, idx["RAMB18E1"])]
    hl, hu = (decode_half(h.features) for h in halves)
    if not (hl.in_use and hu.in_use):
        err("RAMB36 mode with a half not IN_USE")
    for k in ("ra", "rb", "wa", "wb", "wmode_a", "wmode_b", "doa_reg", "dob_reg", "regce_pri_a", "regce_pri_b"):
        if getattr(hl, k) != getattr(hu, k):
            err(f"halves differ in {k}")
    flag = lambda f: f"BRAM36_{f}_1" in s.features
    # Half width -> RAMB36 width; a half's 36-bit SDP side is the RAMB36's 72-bit one.
    w36 = lambda hw, one: {1: 1 if one else 2, 2: 4, 4: 9, 9: 18, 18: 36, 36: 72}.get(hw, 0)
    ra, rb = w36(hl.ra, flag("READ_WIDTH_A")), w36(hl.rb, flag("READ_WIDTH_B"))
    wa, wb = w36(hl.wa, flag("WRITE_WIDTH_A")), w36(hl.wb, flag("WRITE_WIDTH_B"))
    sdp = 72 in (ra, wb)
    eccw, eccr = "EN_ECC_WRITE" in s.features, "EN_ECC_READ" in s.features
    ext = {p: f"RAM_EXTENSION_{p}_LOWER" in s.features for p in "AB"}
    if (eccw or eccr) and (ra, wb) != (72, 72):
        err(f"ECC with READ_WIDTH_A {ra} / WRITE_WIDTH_B {wb} (needs SDP 72)")
    for p in "AB":
        if ext[p] and (ra, wa, rb, wb)[0 if p == "A" else 2:][:2] != (1, 1):
            err(f"cascade LOWER on port {p} at a width other than 1")
    pin_wire = {pin: w for w, (si, pin) in tt.site_pin_wire.items() if si == idx["RAMBFIFO36E1"]}
    zinv = hl.zinv

    def wire_of(pin: str) -> int:
        return x.fab.node(s.tile, pin_wire[pin])

    def base(pin: str) -> str:  # RAMB36 pin -> the halves' ZINV name
        return re.sub(r"(LRST|L|U)$", "", pin)

    def inp(pin: str, what: str, inv_pin: bool = False) -> str:
        d = x.driver(wire_of(pin))
        if d[0] == "site":
            x.used_sites.add(d[1])
        elif d[0] != "const":
            err(f"{pin} ({what}) is undriven")
        e = x.expr(d)
        return f"(~{e})" if inv_pin and base(pin) not in zinv else e

    def clock(pin: str) -> str | None:
        d = x.driver(wire_of(pin))
        if d[0] != "site":
            return None
        x.used_sites.add(d[1])
        e = x.expr(d)
        return f"(~{e})" if base(pin) not in zinv else e

    def cascade_in(p: str) -> str:
        # CASCADEIN is a fixed wire from the tile below's CASCADEOUT (pin names
        # as the database gives them: its CASCADEINA pin is the
        # BRAM_FIFO36_CASCADEINB wire); it carries data only when that tile is
        # a LOWER on the same port.
        for t, w in x.fab.nodes[wire_of(f"CASCADEIN{p}")]:
            if t == s.tile or not (w.startswith("BRAM_FIFO36_CASCADEOUT") and w.endswith("_1")):
                continue
            btt = x.fab.tt(x.db.tilegrid[t]["type"])
            pin = btt.site_pin_wire[w[:-2]][1]
            if f"RAMB36.RAM_EXTENSION_{pin[-1]}_LOWER" not in x.active.get(t, ()):
                continue
            if pin != f"CASCADEOUT{p}":
                err(f"CASCADEIN{p} comes from {t}'s {pin}")
            below = x.site_at(t, idx["RAMBFIFO36E1"])
            x.used_sites.add(below.name)
            return sig(below.name, pin)
        return "1'bx"

    pins = {"A": ("CLKARDCLKL", "ENARDENL", "RSTRAMARSTRAMLRST", "REGCLKARDRCLKL", "REGCEAREGCEL", "RSTREGARSTREGL", "WEAL", "ADDRARDADDRL", "DIADI", "DIPADIP"),
            "B": ("CLKBWRCLKL", "ENBWRENL", "RSTRAMBL", "REGCLKBL", "REGCEBL", "RSTREGBL", "WEBWEL", "ADDRBWRADDRL", "DIBDI", "DIPBDIP")}
    shift = {1: 0, 2: 1, 4: 2, 9: 3, 18: 4, 36: 5, 72: 6}
    ndata = {1: 1, 2: 2, 4: 4, 9: 8, 18: 16, 36: 32, 72: 32}
    npar = {9: 1, 18: 2, 36: 4, 72: 4}
    conn = {}
    for p in "AB":
        clk_p, en_p, rstram_p, regclk_p, regce_p, rstreg_p, we_p, addr_p, di_p, dip_p = pins[p]
        rw, ww = (ra, wa) if p == "A" else (rb, wb)
        # SDP: port A only reads (the 72-bit read), port B only writes.
        if sdp:
            rw, ww = (ra, 0) if p == "A" else (0, wb)
        nwe = 8 if ww == 72 else 4
        c = dict(CLK="1'b0", EN="1'b0", WE=f"{nwe}'b0", RSTRAM="1'b0", REGCLK="1'b0", REGCE="1'b0", RSTREG="1'b0",
                 ADDR="16'b0", DI="32'b0", DIP="4'b0", CASCADEIN=cascade_in(p))
        clk = clock(clk_p)
        en = inp(en_p, "enable", True) if clk else "1'b0"
        if en not in ("1'b0", "(~1'b1)"):
            c.update(CLK=clk, EN=en, RSTRAM=inp(rstram_p, "output latch reset", True))
            if p == "A" and eccr and c["RSTRAM"] not in ("1'b0", "(~1'b1)"):
                pass  # modelled in x7v_ramb36 below (G18)
            wes = [inp(f"{we_p}{i}", "write enable") for i in range(nwe)] if ww else []
            writes = any(w != "1'b0" for w in wes)
            used = [w for w in (rw, ww) if w]
            lo = min(shift[w] for w in used) if used else 15
            c["ADDR"] = "{" + ",".join(inp(f"{addr_p}{i}", "address") if i >= lo or i == 15 else "1'b0" for i in reversed(range(16))) + "}"
            if writes:
                c["WE"] = "{" + ",".join(reversed(wes)) + "}"
                # The 72-bit write takes its low 32 data / 4 parity bits from port A's pins.
                for q in (("A", "B") if ww == 72 else (p,)):
                    dq, dpq = pins[q][8], pins[q][9]
                    conn["DI" + q] = "{" + ",".join(inp(f"{dq}{i}", "write data") if i < ndata[ww] else "1'b0" for i in reversed(range(32))) + "}"
                    conn["DIP" + q] = "{" + ",".join(inp(f"{dpq}{i}", "write parity") if i < npar.get(ww, 0) else "1'b0" for i in reversed(range(4))) + "}"
            if (rw or (p == "B" and sdp)) and (hl.doa_reg if p == "A" else hl.dob_reg):
                regclk = clock(regclk_p)
                if regclk:
                    c.update(REGCLK=regclk, REGCE=inp(regce_p, "output register enable"),
                             RSTREG=inp(rstreg_p, "output register reset", True))
        for k, v in c.items():
            if k in ("DI", "DIP"):
                conn.setdefault(k + p, v)
            else:
                conn[k + p] = v
    if eccw or eccr:
        conn["INJECTSBITERR"] = inp("INJECTSBITERR", "ECC error injection") if conn["ENB"] != "1'b0" else "1'b0"
        conn["INJECTDBITERR"] = inp("INJECTDBITERR", "ECC error injection") if conn["ENB"] != "1'b0" else "1'b0"
    else:
        conn["INJECTSBITERR"] = conn["INJECTDBITERR"] = "1'b0"
    n = sig(s.name, "RAM")
    outs = {}
    for port, n_bits in (("DOA", 32), ("DOB", 32), ("DOPA", 4), ("DOPB", 4), ("ECCPARITY", 8), ("RDADDRECC", 9)):
        nl.lines.append(f"wire [{n_bits - 1}:0] {n}_{port};")
        outs[port] = f"{n}_{port}"
    # The RAMB36 site's own outputs (netlist resolves these to this site).
    for port in ("CASCADEOUTA", "CASCADEOUTB", "SBITERR", "DBITERR"):
        nl.lines.append(f"wire {sig(s.name, port)};")
        outs[port] = sig(s.name, port)
    for i in range(8):
        nl.lines.append(f"wire {sig(s.name, f'ECCPARITY{i}')} = {n}_ECCPARITY[{i}];")
    # RDADDRECC[k] leaves on the RAMB36 site's RDCOUNTk pin, which the tile
    # shares with the lower half's (Vivado's site pin map, ecc_probe); 0 without ECC read.
    for i in range(9):
        nl.lines.append(f"wire {sig(halves[0].name, f'RDCOUNT{i}')} = {n}_RDADDRECC[{i}];")
    # Half h's output pin i is RAMB36 bit 2i + h.
    for h, (hs, (_, wp)) in enumerate(zip(halves, (HALVES["FIFO18E1"], HALVES["RAMB18E1"]))):
        for port, wpre, k in (("DOA", "DOADO", 16), ("DOB", "DOBDO", 16), ("DOPA", "DOPADOP", 2), ("DOPB", "DOPBDOP", 2)):
            for i in range(k):
                o = sig(hs.name, tt.site_pin_wire[f"{wp}{wpre}{i}"][1])
                nl.lines.append(f"wire {o} = {n}_{port}[{2 * i + h}];")
    raw = lambda name: [latch(h.features, name, 0) for h in halves]
    if ra == 72:
        ia, ib = w72_value(raw("ZINIT_A"), raw("ZINIT_B"))
        sa, sb = w72_value(raw("ZSRVAL_A"), raw("ZSRVAL_B"))
    else:
        ia, sa = ramb36_value(raw("ZINIT_A"), ra), ramb36_value(raw("ZSRVAL_A"), ra)
        ib, sb = ramb36_value(raw("ZINIT_B"), rb), ramb36_value(raw("ZSRVAL_B"), rb)
    wmi = {m: i for i, m in enumerate(WRITE_MODES)}
    params = dict(RA=ra, RB=rb, WA=wa, WB=wb, WMA=wmi[hl.wmode_a], WMB=wmi[hl.wmode_b],
                  DOA_REG=int(hl.doa_reg), DOB_REG=int(hl.dob_reg), PRIA=int(hl.regce_pri_a), PRIB=int(hl.regce_pri_b),
                  EXTA=int(ext["A"]), EXTB=int(ext["B"]), ECCW=int(eccw), ECCR=int(eccr),
                  INIT_A=f"36'h{ia:09x}", INIT_B=f"36'h{ib:09x}", SRVAL_A=f"36'h{sa:09x}", SRVAL_B=f"36'h{sb:09x}",
                  DATA=f"32768'h{interleave(hl.data, hu.data, 16384):08192x}",
                  PAR=f"4096'h{interleave(hl.parity, hu.parity, 2048):01024x}")
    ps = ", ".join(f".{k}({v})" for k, v in params.items())
    cs = ", ".join(f".{k}({v})" for k, v in {**conn, **outs}.items())
    nl.lines.append(f"// {s.name} ({s.tile}) RAMB36 A r{ra}/w{wa} B r{rb}/w{wb}"
                    + (f" ECC w{int(eccw)} r{int(eccr)}" if eccw or eccr else "")
                    + "".join(f" cascade {p} {'LOWER' if ext[p] else 'UPPER'}" for p in "AB" if ext[p] or conn[f"CASCADEIN{p}"] != "1'bx"))
    nl.lines.append(f"x7v_ramb36 #({ps}) u_{n} ({cs});")


def w72_value(la: list[int], lb: list[int]) -> tuple[int, int]:
    """The halves' raw INIT_A/INIT_B (or SRVAL) latches of a 72-bit SDP read
    -> the RAMB36's INIT_A, INIT_B (36 bits each, unisim: the 72-bit value is
    {B[35:32], A[35:32], B[31:0], A[31:0]}). Each half's 36-bit SDP word is
    {INIT_B[17:16], INIT_A[17:16], INIT_B[15:0], INIT_A[15:0]} (x7v_ramb18
    `val`), and RAMB36 data bit m / parity bit j is half m%2's / j%2's bit m>>1 / j>>1."""
    half = [(lb[h] >> 16 & 3) << 34 | (la[h] >> 16 & 3) << 32 | (lb[h] & 0xFFFF) << 16 | la[h] & 0xFFFF for h in (0, 1)]
    d = p = 0
    for m in range(64):
        d |= (half[m % 2] >> (m >> 1) & 1) << m
    for j in range(8):
        p |= (half[j % 2] >> 32 + (j >> 1) & 1) << j
    return (p & 0xF) << 32 | d & 0xFFFFFFFF, (p >> 4) << 32 | d >> 32


def model_fifo(x, s, nl):
    """A FIFO18E1 (FIFO_MODE in the lower half) or FIFO36E1 (in both) as one
    x7v_fifo, called for the lower half's site. Its bits (Vivado 2017.3,
    tests/bram_ext_gen.py fifo_probe): EN_SYN and FIRST_WORD_FALL_THROUGH
    on the tile, DO_REG as the halves' DOA_REG, the width as the halves'
    port A read width (a FIFO36 twice it, the widest as SDP 36), the almost
    offsets inverted in ZALMOST_*_OFFSET, INIT / SRVAL as the read port's
    (port A) latches. Data in on DIB (the widest width: low half on DIA),
    out on DOA then DOB; a FIFO36 uses the RAMB36 pins, its halves
    interleaved. Only synchronous mode is modelled (x7v_fifo)."""
    from .netlist import sig  # netlist imports this module
    tile_f = x.active.get(s.tile, set())
    tt = x.fab.tt(x.db.tilegrid[s.tile]["type"])
    idx = {st["type"]: i for i, st in enumerate(tt.sites)}
    halves = [x.site_at(s.tile, idx["FIFO18E1"]), x.site_at(s.tile, idx["RAMB18E1"])]
    hl, hu = (decode_half(h.features) for h in halves)
    big = hu.fifo
    size = 36 if big else 18
    err = lambda m: x.errors.append(f"{s.name} ({s.tile}) FIFO{size}: {m}")
    en_syn = "EN_SYN" in tile_f
    fwft = "FIRST_WORD_FALL_THROUGH" in tile_f
    if big and any(getattr(hl, k) != getattr(hu, k) for k in ("ra", "wb", "doa_reg")):
        err("halves differ")
    hw = 36 if hl.ra == 36 else hl.ra
    code = sum(1 << i for i in range(3) if f"FIFO_SYNC_WIDTH[{i}]" in tile_f)
    if code != {2: 0, 4: 1, 9: 2, 18: 3, 36: 4}.get(hw):
        err(f"FIFO_SYNC_WIDTH {code} does not match the halves' width {hl.ra}")
    dw = {2: 4, 4: 9, 9: 18, 18: 36, 36: 72}.get(hw) if big else {4: 4, 9: 9, 18: 18, 36: 36}.get(hw)
    if dw is None or (hl.wb if hl.wb != 36 else 36) != hw:
        err(f"read width {hl.ra} / write width {hl.wb} of the half is no FIFO width")
        return
    eccw, eccr = "RAMB36.EN_ECC_WRITE" in tile_f, "RAMB36.EN_ECC_READ" in tile_f
    zoff = lambda name: (~sum(1 << i for i in range(13) if f"{name}[{i}]" in tile_f)) & 0x1FFF
    raw = lambda name: [latch(h.features, name, 0) for h in halves]
    if big and dw == 72:
        lo, hi = w72_value(raw("ZINIT_A"), raw("ZINIT_B")); init = hi << 36 | lo
        lo, hi = w72_value(raw("ZSRVAL_A"), raw("ZSRVAL_B")); srval = hi << 36 | lo
    elif big:
        init, srval = ramb36_value(raw("ZINIT_A"), dw), ramb36_value(raw("ZSRVAL_A"), dw)
    elif dw == 36:
        init = latch(s.features, "ZINIT_B", 0) << 18 | latch(s.features, "ZINIT_A", 0)
        srval = latch(s.features, "ZSRVAL_B", 0) << 18 | latch(s.features, "ZSRVAL_A", 0)
    else:
        init, srval = latch(s.features, "ZINIT_A", dw), latch(s.features, "ZSRVAL_A", dw)
    zinv = hl.zinv
    if big:
        pin_wire = {pin: w for w, (si, pin) in tt.site_pin_wire.items() if si == idx["RAMBFIFO36E1"]}
        node = lambda pin: x.fab.node(s.tile, pin_wire[pin])
        name = dict(RDCLK="CLKARDCLKL", WRCLK="CLKBWRCLKL", RDEN="ENARDENL", WREN="ENBWRENL", RST="RSTRAMARSTRAMLRST",
                    RSTREG="RSTREGARSTREGL", REGCE="REGCEAREGCEL", REGCLK="REGCLKARDRCLKL")
        ndi, npi = 32, 4
    else:
        wp = HALVES["FIFO18E1"][1]
        node = lambda pin: x.fab.node(s.tile, wp + pin)
        name = dict(RDCLK="CLKARDCLK", WRCLK="CLKBWRCLK", RDEN="ENARDEN", WREN="ENBWREN", RST="RSTRAMARSTRAM",
                    RSTREG="RSTREGARSTREG", REGCE="REGCEAREGCE", REGCLK="REGCLKARDRCLK")
        ndi, npi = 16, 2
    base = lambda pin: re.sub(r"(LRST|L|U)$", "", pin)

    def inp(pin: str, what: str, inv_pin: bool = False) -> str:
        d = x.driver(node(pin))
        if d[0] == "site":
            x.used_sites.add(d[1])
        elif d[0] != "const":
            err(f"{pin} ({what}) is undriven")
        e = x.expr(d)
        return f"(~{e})" if inv_pin and base(pin) not in zinv else e

    clk, wclk = inp(name["RDCLK"], "read clock", True), inp(name["WRCLK"], "write clock", True)
    if en_syn and clk != wclk:
        err(f"read clock {clk} and write clock {wclk} differ (synchronous mode needs one)")
    if hl.doa_reg and not fwft and inp(name["REGCLK"], "output register clock", True) != clk:
        err("output register clocked apart from RDCLK not modelled")
    d, p = {4: 4, 9: 8, 18: 16, 36: 32, 72: 64}[dw], {4: 0, 9: 1, 18: 2, 36: 4, 72: 8}[dw]
    wide = dw == (72 if big else 36)
    # Data in: DIB alone, or {DIB, DIA} at the widest width.
    if wide:
        di = [f"DIADI{i}" for i in range(ndi)] + [f"DIBDI{i}" for i in range(ndi)]
        dip = [f"DIPADIP{i}" for i in range(npi)] + [f"DIPBDIP{i}" for i in range(npi)]
    else:
        di, dip = [f"DIBDI{i}" for i in range(2 * ndi)], [f"DIPBDIP{i}" for i in range(2 * npi)]
    bus = lambda pins, n, used, what: "{" + ",".join(inp(pins[i], what) if i < used else "1'b0" for i in reversed(range(n))) + "}"
    conn = dict(CLK=clk, WRCLK=wclk, RST=inp(name["RST"], "reset", True), RDEN=inp(name["RDEN"], "read enable", True),
                WREN=inp(name["WREN"], "write enable", True),
                REGCE=inp(name["REGCE"], "output register enable") if hl.doa_reg and not fwft else "1'b0",
                RSTREG=inp(name["RSTREG"], "output register reset", True) if hl.doa_reg and not fwft else "1'b0",
                INJECTSBITERR=inp("INJECTSBITERR", "ECC error injection") if eccw or eccr else "1'b0",
                INJECTDBITERR=inp("INJECTDBITERR", "ECC error injection") if eccw or eccr else "1'b0",
                DI=bus(di, 64, d, "write data"), DIP=bus(dip, 8, p, "write parity"))
    n = sig(s.name, "FIFO")
    for port, nb in (("DO", 64), ("DOP", 8), ("RDCOUNT", 13), ("WRCOUNT", 13), ("ECCPARITY", 8)):
        nl.lines.append(f"wire [{nb - 1}:0] {n}_{port};")
        conn[port] = f"{n}_{port}"
    hpin = lambda h, wire: sig(halves[h].name, tt.site_pin_wire[HALVES[halves[h].stype][1] + wire][1])
    flags = ("EMPTY", "FULL", "ALMOSTEMPTY", "ALMOSTFULL", "RDERR", "WRERR")
    for f in flags:
        nl.lines.append(f"wire {hpin(0, f)};")
        conn[f] = hpin(0, f)
    # Outputs: DO[k] is DOA bit k then DOB; a FIFO36's RAMB36 bit k is half k%2's bit k>>1.
    for port, wa, wb_, nbits in (("DO", "DOADO", "DOBDO", 2 * ndi), ("DOP", "DOPADOP", "DOPBDOP", 2 * npi)):
        half_n = nbits // 2
        for k in range(nbits):
            wire, j = (wa, k) if k < half_n else (wb_, k - half_n)
            h, i = (j % 2, j >> 1) if big else (0, j)
            nl.lines.append(f"wire {hpin(h, f'{wire}{i}')} = {n}_{port}[{k}];")
    for port in ("RDCOUNT", "WRCOUNT"):
        for k in range(12):
            nl.lines.append(f"wire {hpin(0, f'{port}{k}')} = {n}_{port}[{k}];")
        if big:
            nl.lines.append(f"wire {sig(x.site_at(s.tile, idx['RAMBFIFO36E1']).name, f'{port}12')} = {n}_{port}[12];")
    r36 = x.site_at(s.tile, idx["RAMBFIFO36E1"]).name
    for port in ("SBITERR", "DBITERR"):
        nl.lines.append(f"wire {sig(r36, port)};")
        conn[port] = sig(r36, port)
    for i in range(8):
        nl.lines.append(f"wire {sig(r36, f'ECCPARITY{i}')} = {n}_ECCPARITY[{i}];")
    params = dict(SIZE=size, DW=dw, DO_REG=int(hl.doa_reg and not fwft), ECCW=int(eccw), ECCR=int(eccr),
                  EN_SYN=int(en_syn), FWFT=int(fwft),
                  AE=f"13'h{zoff('ZALMOST_EMPTY_OFFSET'):04x}", AF=f"13'h{zoff('ZALMOST_FULL_OFFSET'):04x}",
                  INIT=f"72'h{init:018x}", SRVAL=f"72'h{srval:018x}")
    ps = ", ".join(f".{k}({v})" for k, v in params.items())
    cs = ", ".join(f".{k}({v})" for k, v in conn.items())
    nl.lines.append(f"// {s.name} ({s.tile}) FIFO{size} x{dw} {'sync' if en_syn else 'async'}{' FWFT' if fwft else ''}")
    nl.lines.append(f"x7v_fifo #({ps}) u_{n} ({cs});")


def interleave(lo: int, hi: int, n: int) -> int:
    """Two halves' n-bit arrays -> the RAMB36 array: bit 2i + h is half h's bit i."""
    out = 0
    for i in range(n):
        out |= (lo >> i & 1) << 2 * i | (hi >> i & 1) << 2 * i + 1
    return out


def ramb36_value(latches: list[int], width: int) -> int:
    """The halves' raw 18-bit output latches -> the RAMB36 port's 36-bit
    INIT/SRVAL value: the inverse of Helion's bram.rs `ramb36_latches`
    (measured on Vivado's ramb36_probe and initab_probe)."""
    def src(h: int, i: int) -> int:
        if width == 9 and h == 0 and i < 16:
            return 2 * i if i < 4 else 2 * i + 2
        if width == 9 and h == 0 and i == 16:
            return 8
        if width == 18 and i < 16:
            return 2 * i + h if i < 8 else 2 * i + 2 + h
        if width == 18 and i == 16:
            return 16 + h
        return 2 * i + h if i < 16 else 32 + 2 * (i - 16) + h
    return sum((latches[h] >> i & 1) << src(h, i) for h in (0, 1) for i in range(18))


def model_ramb18(x, s, nl):
    from .netlist import sig  # netlist imports this module
    half, wp = HALVES[s.stype]
    h = decode_half(s.features)
    tile_f = x.active.get(s.tile, set())
    if "RAMB18_Y0.FIFO_MODE" in tile_f:
        if half == "RAMB18_Y0":
            model_fifo(x, s, nl)
        elif not h.fifo and h.in_use:
            x.errors.append(f"{s.name} ({s.tile}.{half}): a RAM beside a FIFO18 not modelled")
        return
    if h.fifo:
        x.errors.append(f"{s.name} ({s.tile}.{half}): FIFO mode in the upper half alone not modelled")
        return
    if any(f in tile_f for f in WHOLE_TILE):
        return  # one RAMB36 (1-bit mode, ECC, cascade): model_ramb36 models the tile
    err = lambda m: x.errors.append(f"{s.name} ({s.tile}.{half}): {m}")
    if not h.in_use:
        err(f"configured but not IN_USE: {sorted(s.features)[:6]}")
    tt = x.fab.tt(x.db.tilegrid[s.tile]["type"])
    # An address bus read from the tile below (BRAM_CASCINBOT_* pips) is
    # driven only with CASCOUT_<bus>_ACTIVE set there: Vivado sets it in every
    # such case (168 of 168 in the ZedBoard BRAM fill), so its absence is an error.
    for bus, act in (("ADDRARDADDR", "CASCOUT_ARD_ACTIVE"), ("ADDRBWRADDR", "CASCOUT_BWR_ACTIVE")):
        w = next((f.split(".")[1] for f in sorted(tile_f) if f".BRAM_CASCINBOT_{bus}" in f), None)
        if w and not any(act in x.active.get(t, ()) for t, wn in x.fab.nodes[x.fab.node(s.tile, w)] if wn.startswith("BRAM_CASCOUT_")):
            m = f"{s.tile}: reads {bus} from the tile below ({w}) but no {act} drives it"
            if m not in x.errors:
                x.errors.append(m)

    def inp(pin: str, what: str, inv_pin: bool = False) -> str:
        d = x.driver(x.fab.node(s.tile, wp + pin))
        if d[0] == "site":
            x.used_sites.add(d[1])
        elif d[0] != "const":
            err(f"{pin} ({what}) is undriven")
        e = x.expr(d)
        return f"(~{e})" if inv_pin and pin not in h.zinv else e

    def clock(pin: str) -> str | None:
        # A clock pin no logic drives never ticks: the port does nothing and
        # its outputs hold INIT, which is what the device does too.
        d = x.driver(x.fab.node(s.tile, wp + pin))
        if d[0] != "site":
            return None
        x.used_sites.add(d[1])
        e = x.expr(d)
        return f"(~{e})" if pin not in h.zinv else e

    def bus(pin: str, n: int, used: int, what: str) -> str:
        return "{" + ",".join(inp(f"{pin}{i}", what) if i < used else "1'b0" for i in reversed(range(n))) + "}"

    sdp_r, sdp_w = h.ra == 36, h.wb == 36
    # Vivado's 36-bit SDP sides (ramb18_probe s36, ramb36_probe sdp72): the read
    # also sets READ_WIDTH_B_18, the write WRITE_WIDTH_A_18 and _B_18. Without
    # them the half is in a mode no Vivado build uses.
    for on, need in ((sdp_r, ("READ_WIDTH_B_18",)), (sdp_w, ("WRITE_WIDTH_A_18", "WRITE_WIDTH_B_18"))):
        missing = [f for f in need if on and f not in s.features]
        if missing:
            err(f"36-bit SDP without {missing} (Vivado always sets them)")
    if False:
        err("SDP read with DOA_REG != DOB_REG not modelled")
    shift = {1: 0, 2: 1, 4: 2, 9: 3, 18: 4, 36: 5}
    ndata = {1: 1, 2: 2, 4: 4, 9: 8, 18: 16, 36: 16}
    npar = {9: 1, 18: 2, 36: 2}
    pins = {"A": ("CLKARDCLK", "ENARDEN", "RSTRAMARSTRAM", "REGCLKARDRCLK", "REGCEAREGCE", "RSTREGARSTREG", "WEA", "ADDRARDADDR", "DIADI", "DIPADIP"),
            "B": ("CLKBWRCLK", "ENBWREN", "RSTRAMB", "REGCLKB", "REGCEB", "RSTREGB", "WEBWE", "ADDRBWRADDR", "DIBDI", "DIPBDIP")}
    conn = {}
    for p in "AB":
        clk_p, en_p, rstram_p, regclk_p, regce_p, rstreg_p, we_p, addr_p, di_p, dip_p = pins[p]
        rw, ww = (h.ra, h.wa) if p == "A" else (h.rb, h.wb)
        # SDP: port A only reads (all 36 bits), port B only writes.
        reads = not (p == "B" and (sdp_r or sdp_w))
        writes = not (p == "A" and (sdp_r or sdp_w))
        c = dict(CLK="1'b0", EN="1'b0", WE="8'b0", RSTRAM="1'b0", REGCLK="1'b0", REGCE="1'b0", RSTREG="1'b0",
                 ADDR="14'b0")
        clk = clock(clk_p)
        en = inp(en_p, "enable", True) if clk else "1'b0"
        if en not in ("1'b0", "(~1'b1)"):
            c.update(CLK=clk, EN=en, RSTRAM=inp(rstram_p, "output latch reset", True))
            if writes:
                # One enable per site lane (nibble of the row; see the Verilog model).
                wes = [inp(f"{we_p}{i}", "write enable") for i in range(8 if sdp_w else 4)]
                writes = any(w != "1'b0" for w in wes)
                c["WE"] = "{" + ",".join(reversed(wes + ["1'b0"] * (8 - len(wes)))) + "}" if writes else "8'b0"
            used_w = [w for w, on in ((rw, reads), (ww, writes)) if on]
            lo = min(shift[w] for w in used_w) if used_w else 14
            c["ADDR"] = "{" + ",".join(inp(f"{addr_p}{i}", "address") if i >= lo else "1'b0" for i in reversed(range(14))) + "}"
            if (reads or (p == "B" and sdp_r)) and (h.doa_reg if p == "A" else h.dob_reg):
                regclk = clock(regclk_p)
                if regclk:
                    c.update(REGCLK=regclk, REGCE=inp(regce_p, "output register enable"),
                             RSTREG=inp(rstreg_p, "output register reset", True))
            if writes:
                # An SDP write takes its upper 18 bits from port A's data pins.
                for q, w in ((p, ww), ("A", 36)) if sdp_w else ((p, ww),):
                    conn["DI" + q] = bus(pins[q][8], 16, ndata[w], "write data")
                    conn["DIP" + q] = bus(pins[q][9], 2, npar.get(w, 0), "write parity")
        for k, v in c.items():
            conn[k + p] = v
    for q in "AB":
        conn.setdefault("DI" + q, "16'b0")
        conn.setdefault("DIP" + q, "2'b0")
    outs = {}
    for port, wpre, n in (("DOA", "DOADO", 16), ("DOB", "DOBDO", 16), ("DOPA", "DOPADOP", 2), ("DOPB", "DOPBDOP", 2)):
        bits = []
        for i in reversed(range(n)):
            _, pin = tt.site_pin_wire[f"{wp}{wpre}{i}"]
            o = sig(s.name, pin)
            nl.lines.append(f"wire {o};")
            bits.append(o)
        outs[port] = "{" + ",".join(bits) + "}"
    wmi = {m: i for i, m in enumerate(WRITE_MODES)}
    params = dict(HALF=int(half == "RAMB18_Y1"), RA=h.ra, RB=h.rb, WA=h.wa, WB=h.wb, WMA=wmi[h.wmode_a], WMB=wmi[h.wmode_b],
                  DOA_REG=int(h.doa_reg), DOB_REG=int(h.dob_reg), PRIA=int(h.regce_pri_a), PRIB=int(h.regce_pri_b),
                  INIT_A=f"18'h{h.init_a:05x}", INIT_B=f"18'h{h.init_b:05x}",
                  SRVAL_A=f"18'h{h.srval_a:05x}", SRVAL_B=f"18'h{h.srval_b:05x}",
                  DATA=f"16384'h{h.data:04096x}", PAR=f"2048'h{h.parity:0512x}")
    ps = ", ".join(f".{k}({v})" for k, v in params.items())
    cs = ", ".join(f".{k}({v})" for k, v in {**conn, **outs}.items())
    nl.lines.append(f"// {s.name} ({s.tile}.{half}) {h.mode}")
    nl.lines.append(f"x7v_ramb18 #({ps}) u_{sig(s.name, 'RAM')} ({cs});")


# ---- behavioural Verilog --------------------------------------------------------

ECC_FUNCS = r"""  // Code word position of data bit i (x7v.bram.ECC_POS).
  localparam [447:0] POS = @ECC_POS@;
  // ECC: the XOR of the positions of the set data bits is parity[6:0];
  // parity[7] makes the 72-bit word even.
  function [6:0] hsum(input [63:0] d);
    integer i;
    begin
      hsum = 0;
      for (i = 0; i < 64; i = i + 1) if (d[i]) hsum = hsum ^ POS[7 * i +: 7];
    end
  endfunction
  function [7:0] enc(input [63:0] d);
    begin enc[6:0] = hsum(d); enc[7] = ^{d, enc[6:0]}; end
  endfunction
  // {single, double, word}: an odd word has one error, at the position the
  // syndrome names (0: parity bit 7, 2^j: parity bit j), corrected; an even
  // word with a non-zero syndrome has two, left as read.
  function [73:0] dec(input [71:0] w);
    reg [6:0] s;
    integer i;
    begin
      s = hsum(w[63:0]) ^ w[70:64];
      dec = {2'b00, w};
      if (^w) begin
        dec[73] = 1'b1;
        if (s == 0) dec[71] = ~w[71];
        else if (s > 71) dec[71:0] = {72{1'bx}};
        else begin
          for (i = 0; i < 7; i = i + 1) if (s == (7'd1 << i)) dec[64 + i] = ~w[64 + i];
          for (i = 0; i < 64; i = i + 1) if (POS[7 * i +: 7] == s) dec[i] = ~w[i];
        end
      end else if (s != 0) dec[72] = 1'b1;
    end
  endfunction
"""

VERILOG_MODEL = r"""
// x7v behavioural model of one RAMB18 half, written from UG473 (not a
// Xilinx simulation model). Widths 1/2/4/9/18; RA = 36 is an SDP read on
// port A (DOB/DOPB carry the upper 18 bits), WB = 36 an SDP write on port B
// (DIB/DIPB the upper 18 bits). Write modes: 0 WRITE_FIRST, 1 READ_FIRST,
// 2 NO_CHANGE. Memory is written with nonblocking assignments, so a read on
// the other port in the same instant sees the old word.
module x7v_ramb18 #(
  parameter integer HALF = 0,
  parameter integer RA = 1, RB = 1, WA = 1, WB = 1, WMA = 0, WMB = 0,
  parameter integer DOA_REG = 0, DOB_REG = 0, PRIA = 0, PRIB = 0,
  parameter [17:0] INIT_A = 0, INIT_B = 0, SRVAL_A = 0, SRVAL_B = 0,
  parameter [16383:0] DATA = 0,
  parameter [2047:0] PAR = 0
)(
  input CLKA, ENA, RSTRAMA, REGCLKA, REGCEA, RSTREGA, input [7:0] WEA, input [13:0] ADDRA, input [15:0] DIA, input [1:0] DIPA,
  input CLKB, ENB, RSTRAMB, REGCLKB, REGCEB, RSTREGB, input [7:0] WEB, input [13:0] ADDRB, input [15:0] DIB, input [1:0] DIPB,
  output [15:0] DOA, output [1:0] DOPA, output [15:0] DOB, output [1:0] DOPB
);
  function integer dw(input integer w); dw = w == 36 ? 32 : w == 18 ? 16 : w == 9 ? 8 : w; endfunction
  function integer pw(input integer w); pw = w == 36 ? 4 : w == 18 ? 2 : w == 9 ? 1 : 0; endfunction
  function integer sh(input integer w); sh = w == 36 ? 5 : w == 18 ? 4 : w == 9 ? 3 : w == 4 ? 2 : w == 2 ? 1 : 0; endfunction
  reg [16383:0] mem;
  reg [2047:0] par;
  // A port word {parity[3:0], data[31:0]}; bits a width does not have are X.
  function [35:0] word(input integer w, input [31:0] d, input [3:0] p);
    integer i;
    begin
      word = {36{1'bx}};
      for (i = 0; i < dw(w); i = i + 1) word[i] = d[i];
      for (i = 0; i < pw(w); i = i + 1) word[32 + i] = p[i];
    end
  endfunction
  function [35:0] rd(input integer w, input [13:0] a);
    integer i, k;
    begin
      rd = {36{1'bx}};
      k = a >> sh(w);
      for (i = 0; i < dw(w); i = i + 1) rd[i] = mem[k * dw(w) + i];
      for (i = 0; i < pw(w); i = i + 1) rd[32 + i] = par[k * pw(w) + i];
    end
  endfunction
  // INIT/SRVAL: READ_WIDTH-wide {parity, data}; SDP 36 = port A's 18 bits low, B's high.
  function [35:0] val(input integer w, input [17:0] va, input [17:0] vb);
    val = w == 36 ? {vb[17:16], va[17:16], vb[15:0], va[15:0]} : word(w, va, va >> dw(w));
  endfunction
  // Write-enable lane of data bit m / parity bit m of the array for width w:
  // the nibble of its row, and lane 2j + HALF for the row's parity bit j.
  function integer dl(input integer w, input integer m); dl = w == 36 ? (m % 32) / 4 : (m % 16) / 4; endfunction
  function integer pl(input integer w, input integer m); pl = 2 * (w == 36 ? m % 4 : m % 2) + HALF; endfunction
  // The read-width (rw) word at a after a write-width (ww) write of d/p under
  // lane enables we: what WRITE_FIRST shows (unisim RAMB18E1, mixed widths too).
  function [35:0] merged(input integer rw, input integer ww, input [13:0] a, input [31:0] d, input [3:0] p, input [7:0] we);
    integer i, kr, kw, m;
    begin
      merged = rd(rw, a);
      kr = a >> sh(rw);
      kw = a >> sh(ww);
      for (i = 0; i < dw(ww); i = i + 1) begin
        m = kw * dw(ww) + i - kr * dw(rw);
        if (we[dl(ww, kw * dw(ww) + i)] && m >= 0 && m < dw(rw)) merged[m] = d[i];
      end
      for (i = 0; i < pw(ww); i = i + 1) begin
        m = kw * pw(ww) + i - kr * pw(rw);
        if (we[pl(ww, kw * pw(ww) + i)] && m >= 0 && m < pw(rw)) merged[32 + m] = p[i];
      end
    end
  endfunction
  // Port B's write word: DIB (TDP), or {DIB, DIA} for the 36-bit SDP write.
  wire [31:0] wdB = WB == 36 ? {DIB, DIA} : DIB;
  wire [3:0] wpB = WB == 36 ? {DIPB, DIPA} : DIPB;
  reg [35:0] la, lb, qa, qb;
  integer i, ka, kb;
  initial begin
    mem = DATA; par = PAR;
    la = val(RA, INIT_A, INIT_B); qa = la;
    lb = RA == 36 ? la : val(RB, INIT_B, INIT_B); qb = lb;
  end
  wire wa = |WEA, wb = |WEB;
  always @(posedge CLKA) if (ENA) begin
    if (RSTRAMA) la <= val(RA, SRVAL_A, SRVAL_B);
    else if (!(wa && WMA == 2)) la <= (wa && WMA == 0) ? merged(RA, WA, ADDRA, DIA, DIPA, WEA) : rd(RA, ADDRA);
    if (wa) begin
      ka = ADDRA >> sh(WA);
      for (i = 0; i < dw(WA); i = i + 1) if (WEA[dl(WA, ka * dw(WA) + i)]) mem[ka * dw(WA) + i] <= DIA[i];
      for (i = 0; i < pw(WA); i = i + 1) if (WEA[pl(WA, ka * pw(WA) + i)]) par[ka * pw(WA) + i] <= DIPA[i];
    end
  end
  always @(posedge CLKB) if (ENB) begin
    // In SDP mode port B only writes; its output latch is not a read port.
    if (RA == 36 || WB == 36) ;
    else if (RSTRAMB) lb <= val(RB, SRVAL_B, SRVAL_B);
    else if (!(wb && WMB == 2)) lb <= (wb && WMB == 0) ? merged(RB, WB, ADDRB, DIB, DIPB, WEB) : rd(RB, ADDRB);
    if (wb) begin
      kb = ADDRB >> sh(WB);
      for (i = 0; i < dw(WB); i = i + 1) if (WEB[dl(WB, kb * dw(WB) + i)]) mem[kb * dw(WB) + i] <= wdB[i];
      for (i = 0; i < pw(WB); i = i + 1) if (WEB[pl(WB, kb * pw(WB) + i)]) par[kb * pw(WB) + i] <= wpB[i];
    end
  end
  always @(posedge REGCLKA) if (RSTREGA && (PRIA == 0 || REGCEA)) qa <= val(RA, SRVAL_A, SRVAL_B); else if (REGCEA) qa <= la;
  always @(posedge REGCLKB) if (RSTREGB && (PRIB == 0 || REGCEB)) qb <= val(RA == 36 ? RA : RB, SRVAL_A, SRVAL_B); else if (REGCEB) qb <= (RA == 36 ? la : lb);
  wire [35:0] oa = DOA_REG ? qa : la;
  wire [35:0] ob = DOB_REG ? qb : (RA == 36 ? la : lb);
  assign DOA = oa[15:0];
  assign DOPA = oa[33:32];
  assign DOB = RA == 36 ? ob[31:16] : ob[15:0];
  assign DOPB = RA == 36 ? ob[35:34] : ob[33:32];
endmodule

// x7v model of one RAMB36 as a whole, used where its halves cannot be
// modelled apart: the 1-bit mode (a port 1 or 9 bits wide), ECC and cascade.
// One array in RAMB36 bit order (bit m is half m%2's bit m>>1). Port widths
// 1 to 36; RA = 72 is the SDP read on port A (DOB/DOPB carry the upper half
// of the word), WB = 72 the SDP write on port B (data {DIB, DIA}, parity
// {DIPB, DIPA}, WEB[k] for byte k and parity bit k). Narrower writes use
// WE[3:0]: data bit m in lane (m%32)/8, parity bit j in lane j%4.
// ADDR[15] selects in a cascade: EXT = 1 (RAM_EXTENSION LOWER) works at
// ADDR[15] = 0, any other RAMB36 at ADDR[15] = 1 and otherwise shows
// CASCADEIN on bit 0 (the bits have no NONE apart from UPPER; Vivado ties
// ADDR[15] high outside a cascade, DRC PDCN-135). CASCADEOUT is DO[0].
// ECC (ECCW, ECCR; SDP 72 only): writes store the code word's parity,
// INJECTSBITERR / INJECTDBITERR flip data bit 30 / bits 30 and 62 of the
// stored word, ECCPARITY is the parity of each enabled write port cycle;
// reads correct a single error and flag it (SBITERR), flag a double one
// (DBITERR), and give the word address (RDADDRECC). Same semantics as
// x7v_ramb18 otherwise; checked against unisim RAMB36E1 (tests/ramb36_unisim.py,
// tests/bram_ext_unisim.py).
module x7v_ramb36 #(
  parameter integer RA = 1, RB = 1, WA = 1, WB = 1, WMA = 0, WMB = 0,
  parameter integer DOA_REG = 0, DOB_REG = 0, PRIA = 0, PRIB = 0,
  parameter integer EXTA = 0, EXTB = 0, ECCW = 0, ECCR = 0,
  parameter [35:0] INIT_A = 0, INIT_B = 0, SRVAL_A = 0, SRVAL_B = 0,
  parameter [32767:0] DATA = 0,
  parameter [4095:0] PAR = 0
) (
  input CLKA, ENA, RSTRAMA, REGCLKA, REGCEA, RSTREGA, input [3:0] WEA, input [15:0] ADDRA, input [31:0] DIA, input [3:0] DIPA, input CASCADEINA,
  input CLKB, ENB, RSTRAMB, REGCLKB, REGCEB, RSTREGB, input [7:0] WEB, input [15:0] ADDRB, input [31:0] DIB, input [3:0] DIPB, input CASCADEINB,
  input INJECTSBITERR, INJECTDBITERR,
  output [31:0] DOA, output [3:0] DOPA, output [31:0] DOB, output [3:0] DOPB, output CASCADEOUTA, CASCADEOUTB,
  output SBITERR, DBITERR, output reg [7:0] ECCPARITY, output [8:0] RDADDRECC
);
@ECC_FUNCS@  function integer dw(input integer w); dw = w == 72 ? 64 : w == 36 ? 32 : w == 18 ? 16 : w == 9 ? 8 : w; endfunction
  function integer pw(input integer w); pw = w == 72 ? 8 : w == 36 ? 4 : w == 18 ? 2 : w == 9 ? 1 : 0; endfunction
  function integer sh(input integer w); sh = w == 72 ? 6 : w == 36 ? 5 : w == 18 ? 4 : w == 9 ? 3 : w == 4 ? 2 : w == 2 ? 1 : 0; endfunction
  reg [32767:0] mem;
  reg [4095:0] par;
  // A port word {parity[7:0], data[63:0]}; bits a width does not have are X.
  function [71:0] word(input integer w, input [63:0] d, input [7:0] p);
    integer i;
    begin
      word = {72{1'bx}};
      for (i = 0; i < dw(w); i = i + 1) word[i] = d[i];
      for (i = 0; i < pw(w); i = i + 1) word[64 + i] = p[i];
    end
  endfunction
  function [71:0] rd(input integer w, input [15:0] a);
    integer i, k;
    begin
      rd = {72{1'bx}};
      k = a[14:0] >> sh(w);
      for (i = 0; i < dw(w); i = i + 1) rd[i] = mem[k * dw(w) + i];
      for (i = 0; i < pw(w); i = i + 1) rd[64 + i] = par[k * pw(w) + i];
    end
  endfunction
  // INIT/SRVAL: READ_WIDTH-wide {parity, data}; the 72-bit read is A's 36 bits low, B's high.
  function [71:0] val(input integer w, input [35:0] va, input [35:0] vb);
    val = w == 72 ? {vb[35:32], va[35:32], vb[31:0], va[31:0]} : word(w, va[31:0], va >> dw(w));
  endfunction
  function integer dl(input integer w, input integer m); dl = w == 72 ? (m % 64) / 8 : (m % 32) / 8; endfunction
  function integer pl(input integer w, input integer j); pl = w == 72 ? j % 8 : j % 4; endfunction
  function [71:0] merged(input integer rw, input integer ww, input [15:0] a, input [63:0] d, input [7:0] p, input [7:0] we);
    integer i, kr, kw, m;
    begin
      merged = rd(rw, a);
      kr = a[14:0] >> sh(rw);
      kw = a[14:0] >> sh(ww);
      for (i = 0; i < dw(ww); i = i + 1) begin
        m = kw * dw(ww) + i - kr * dw(rw);
        if (we[dl(ww, kw * dw(ww) + i)] && m >= 0 && m < dw(rw)) merged[m] = d[i];
      end
      for (i = 0; i < pw(ww); i = i + 1) begin
        m = kw * pw(ww) + i - kr * pw(rw);
        if (we[pl(ww, kw * pw(ww) + i)] && m >= 0 && m < pw(rw)) merged[64 + m] = p[i];
      end
    end
  endfunction
  localparam SDP = RA == 72 || WB == 72;
  reg [71:0] la, lb, qa, qb;
  reg ca, cb, qca, qcb;           // cascade: bit 0 shows CASCADEIN
  reg es, ed, qes, qed;
  reg [8:0] ea, qea;
  reg [73:0] e;
  // A cascaded port's last read word; an enabled edge where the port does not
  // work shows it (unisim RAMB36E1: the word a NO_CHANGE write held back, and
  // under RSTRAM the word read on port A but SRVAL on port B).
  reg [71:0] ba, bb;
  integer i, ka, kb;
  initial begin
    mem = DATA; par = PAR;
    la = val(RA, INIT_A, INIT_B); qa = la;
    lb = RA == 72 ? la : val(RB, INIT_B, INIT_B); qb = lb;
    {ca, cb, qca, qcb, es, ed, qes, qed} = 0; ea = 0; qea = 0; ECCPARITY = 0; ba = 0; bb = 0;
  end
  wire acta = EXTA ? !ADDRA[15] : ADDRA[15];
  wire actb = EXTB ? !ADDRB[15] : ADDRB[15];
  wire wa = |WEA && !SDP, wb = |WEB;
  wire [63:0] wdB = WB == 72 ? {DIB, DIA} : DIB;
  wire [7:0] wpB = WB == 72 ? {DIPB, DIPA} : DIPB;
  wire [63:0] inj = !(ECCW || ECCR) ? 64'h0 : INJECTDBITERR ? 64'h4000000040000000 : INJECTSBITERR ? 64'h40000000 : 64'h0;
  wire [7:0] wpE = ECCW ? enc(wdB) : wpB;
  always @(posedge CLKA) begin
    if (ENA && (WMA != 2 || !WEA[0] || RSTRAMA)) ca <= !EXTA && !ADDRA[15];
    if (ENA && acta) begin
      if (ECCR && !RSTRAMA) begin
        e = dec(rd(72, ADDRA));
        es <= e[73]; ed <= e[72]; ea <= ADDRA[14:6];
      end else if (ECCR && RSTRAMA) begin
        es <= 1'b0; ed <= 1'b0;
      end
      if (RSTRAMA) la <= val(RA, SRVAL_A, SRVAL_B);
      else if (ECCR) la <= e[71:0];
      else if (!(wa && WMA == 2)) la <= (wa && WMA == 0) ? merged(RA, WA, ADDRA, DIA, DIPA, WEA) : rd(RA, ADDRA);
      ba <= RSTRAMA ? val(RA, SRVAL_A, SRVAL_B) : (wa && WMA != 1) ? merged(RA, WA, ADDRA, DIA, DIPA, WEA) : rd(RA, ADDRA);
      if (wa) begin
        ka = ADDRA[14:0] >> sh(WA);
        for (i = 0; i < dw(WA); i = i + 1) if (WEA[dl(WA, ka * dw(WA) + i)]) mem[ka * dw(WA) + i] <= DIA[i];
        for (i = 0; i < pw(WA); i = i + 1) if (WEA[pl(WA, ka * pw(WA) + i)]) par[ka * pw(WA) + i] <= DIPA[i];
      end
    end
  end
  always @(posedge CLKA) if (ENA && !acta && !RSTRAMA && !(wa && WMA == 2)) la <= ba;
  always @(posedge CLKB) if (ENB && !actb && !RSTRAMB && !(wb && WMB == 2) && !SDP) lb <= bb;
  always @(posedge CLKB) begin
    if (ENB && (WMB != 2 || !WEB[0] || RSTRAMB)) cb <= !EXTB && !ADDRB[15];
    if (ENB && actb) begin
      if (ECCW) ECCPARITY <= enc(wdB);
      // In SDP mode port B only writes; its output latch is not a read port.
      if (SDP) ;
      else if (RSTRAMB) lb <= val(RB, SRVAL_B, SRVAL_B);
      else if (!(wb && WMB == 2)) lb <= (wb && WMB == 0) ? merged(RB, WB, ADDRB, wdB, wpB, WEB) : rd(RB, ADDRB);
      bb <= RSTRAMB ? val(RB, SRVAL_B, SRVAL_B) : (wb && WMB != 1) ? merged(RB, WB, ADDRB, wdB, wpB, WEB) : rd(RB, ADDRB);
      if (wb) begin
        kb = ADDRB[14:0] >> sh(WB);
        for (i = 0; i < dw(WB); i = i + 1) if (WEB[dl(WB, kb * dw(WB) + i)]) mem[kb * dw(WB) + i] <= wdB[i] ^ inj[i];
        for (i = 0; i < pw(WB); i = i + 1) if (WEB[pl(WB, kb * pw(WB) + i)]) par[kb * pw(WB) + i] <= wpE[i];
      end
    end
  end
  always @(posedge REGCLKA) begin
    if (REGCEA) begin qca <= ca; qes <= es; qed <= ed; qea <= ea; end
    if (RSTREGA && (PRIA == 0 || REGCEA)) qa <= val(RA, SRVAL_A, SRVAL_B); else if (REGCEA) qa <= la;
  end
  always @(posedge REGCLKB) begin
    if (REGCEB) qcb <= cb;
    if (RSTREGB && (PRIB == 0 || REGCEB)) qb <= val(RA == 72 ? RA : RB, SRVAL_A, SRVAL_B); else if (REGCEB) qb <= (RA == 72 ? la : lb);
  end
  wire [71:0] oa = DOA_REG ? qa : la;
  wire [71:0] ob = DOB_REG ? qb : (RA == 72 ? la : lb);
  wire sela = DOA_REG ? qca : ca, selb = DOB_REG ? qcb : cb;
  assign DOA = {oa[31:1], sela ? CASCADEINA : oa[0]};
  assign DOPA = oa[67:64];
  assign DOB = RA == 72 ? ob[63:32] : {ob[31:1], selb ? CASCADEINB : ob[0]};
  assign DOPB = RA == 72 ? ob[71:68] : ob[67:64];
  assign CASCADEOUTA = DOA[0];
  assign CASCADEOUTB = DOB[0];
  assign SBITERR = DOA_REG ? qes : es;
  assign DBITERR = DOA_REG ? qed : ed;
  assign RDADDRECC = DOA_REG ? qea : ea;
endmodule
// x7v model of a block RAM FIFO (FIFO18E1, SIZE 18; FIFO36E1, SIZE 36) in
// synchronous mode (EN_SYN, one clock for both sides), written from UG473
// and matched to Xilinx's unisim FIFO18E1/FIFO36E1 (tests/fifo_unisim.py):
// in one clock edge the read side acts first, then the write side, each
// seeing the other's counts as they stand (unisim's order). RST is
// asynchronous: empty, counts 0. DO_REG adds the output register (RSTREG
// loads SRVAL first, REGCE loads the latch); INIT is the power-up output.
// Counts carry ones above the bits the depth needs. ECC (SIZE 36, DW 72)
// as x7v_ramb36: the write stores the code word's parity (ECCPARITY), the
// read corrects and flags.
module x7v_fifo #(
  parameter integer SIZE = 18, DW = 18, DO_REG = 0, ECCW = 0, ECCR = 0,
  parameter integer EN_SYN = 1, FWFT = 0,
  parameter [12:0] AE = 13'h80, AF = 13'h80,
  parameter [71:0] INIT = 0, SRVAL = 0
) (
  input CLK, WRCLK, RST, RDEN, WREN, REGCE, RSTREG, INJECTSBITERR, INJECTDBITERR,
  input [63:0] DI, input [7:0] DIP,
  output [63:0] DO, output [7:0] DOP, output [12:0] RDCOUNT, WRCOUNT,
  output reg EMPTY, FULL, ALMOSTEMPTY, ALMOSTFULL, RDERR, WRERR,
  output SBITERR, DBITERR, output reg [7:0] ECCPARITY
);
@ECC_FUNCS@
  localparam integer CW = SIZE == 36 ? (DW == 4 ? 12 : DW == 9 ? 11 : DW == 18 ? 10 : DW == 36 ? 9 : 8)
                                     : (DW == 4 ? 11 : DW == 9 ? 10 : DW == 18 ? 9 : 8);
  localparam integer LIMIT = 1 << (CW + 1);
  localparam integer D = DW == 72 ? 64 : DW == 36 ? 32 : DW == 18 ? 16 : DW == 9 ? 8 : 4;
  reg [63:0] mem [0:LIMIT - 1];
  reg [7:0] memp [0:LIMIT - 1];
  reg [CW:0] rd, wr;
  reg rdf, wrf, em, fu, sb, db, sbo, dbo, rpad, wpad;
  reg fwft_valid;
  wire [CW:0] aee = AE, aef = AF;
  reg [63:0] dout, oreg;
  reg [7:0] doutp, oregp;
  reg [73:0] e;
  localparam [63:0] DMASK = D == 64 ? ~64'h0 : (64'h1 << D) - 1;
  wire [63:0] inj = !(ECCW || ECCR) ? 64'h0 : INJECTDBITERR ? 64'h4000000040000000 : INJECTSBITERR ? 64'h40000000 : 64'h0;
  function [71:0] fval(input [71:0] v);
    fval = SIZE == 18 && DW == 36 ? {4'b0, v[35:34], v[17:16], 32'b0, v[33:18], v[15:0]}
         : SIZE == 36 && DW == 72 ? {v[71:68], v[35:32], v[67:36], v[31:0]}
         : (((v >> D) & 72'hFF) << 64) | (v & {8'h0, DMASK});
  endfunction
  wire wclk = EN_SYN ? CLK : WRCLK;
  function [CW:0] fifo_used(input [CW:0] r, input rf, input [CW:0] w, input wf);
    fifo_used = (rf == wf) ? (w - r) : (LIMIT + w - r);
  endfunction
  initial begin
    rd = 0; wr = 0; rdf = 0; wrf = 0; rpad = 0; wpad = 0; fwft_valid = 0;
    EMPTY = 1; ALMOSTEMPTY = 1; FULL = 0; ALMOSTFULL = 0; RDERR = 0; WRERR = 0;
    {sb, db, sbo, dbo} = 0; ECCPARITY = 0;
    {doutp, dout} = DO_REG ? fval(INIT) : 72'b0;
    oreg = dout; oregp = doutp;
  end
  always @(posedge RST) begin
    rpad = rd != 0; wpad = wr != 0;
    rd = 0; wr = 0; rdf = 0; wrf = 0; fwft_valid = 0;
    EMPTY = 1; ALMOSTEMPTY = 1; FULL = 0; ALMOSTFULL = 0; RDERR = 0; WRERR = 0;
  end
  generate if (EN_SYN && !FWFT) begin : g_sync_std
    always @(posedge CLK) begin
      em = EMPTY; fu = FULL;
      if (DO_REG && RSTREG) begin e[71:0] = fval(SRVAL); oreg = e[63:0]; if (D >= 8) oregp = e[71:64]; end
      else if (DO_REG && REGCE) begin oreg = dout; oregp = doutp; sbo = sb; dbo = db; end
      if (RDEN && !em) begin
        e = ECCR ? dec({memp[rd], mem[rd]}) : {2'b00, memp[rd], mem[rd]};
        dout = e[63:0]; doutp = e[71:64];
        if (ECCR) begin sb = e[73]; db = e[72]; end
        if (!DO_REG) begin sbo = sb; dbo = db; end
        rd = (rd + 1) % LIMIT; rpad = 1;
        if (rd == 0) rdf = ~rdf;
      end
      RDERR = RDEN && em;
      if (WREN) EMPTY = 0;
      else if (rd == wr && rdf == wrf) EMPTY = 1;
      if (((rd + aee) > wr && rdf == wrf) || ((rd + aee) > (wr + LIMIT) && rdf != wrf)) ALMOSTEMPTY = 1;
      if ((((rd + LIMIT) > (wr + aef)) && rdf == wrf) || ((rd > (wr + aef)) && rdf != wrf))
        if (wr <= wr + aef || rdf == wrf) ALMOSTFULL = 0;
      if (WREN && !fu) begin
        if (ECCW) ECCPARITY = enc(DI);
        if (!RST) begin
          mem[wr] = DI ^ inj;
          memp[wr] = ECCW ? enc(DI) : DIP;
          wr = (wr + 1) % LIMIT; wpad = 1;
          if (wr == 0) wrf = ~wrf;
        end
      end
      if (!RST) begin
        WRERR = WREN && fu;
        if (RDEN) FULL = 0;
        else if (rd == wr && rdf != wrf) FULL = 1;
        if ((((rd + aee) <= wr) && rdf == wrf) || (((rd + aee) <= (wr + LIMIT)) && rdf != wrf))
          if (rd <= rd + aee || rdf != wrf) ALMOSTEMPTY = 0;
        if ((((rd + LIMIT) <= (wr + aef)) && rdf == wrf) || ((rd <= (wr + aef)) && rdf != wrf)) ALMOSTFULL = 1;
      end
    end
  end else begin : g_async_fwft
    always @(posedge wclk) if (!RST) begin
      fu = FULL;
      WRERR <= WREN && fu;
      if (WREN && !fu) begin
        if (ECCW) ECCPARITY <= enc(DI);
        mem[wr] = DI ^ inj;
        memp[wr] = ECCW ? enc(DI) : DIP;
        wr = (wr + 1) % LIMIT; wpad = 1;
        if (wr == 0) wrf = ~wrf;
      end
      FULL <= (rd == wr && rdf != wrf);
      ALMOSTFULL <= (fifo_used(rd, rdf, wr, wrf) + aef >= LIMIT);
      if (!FWFT) begin
        if (!(rd == wr && rdf == wrf)) EMPTY <= 0;
        ALMOSTEMPTY <= (fifo_used(rd, rdf, wr, wrf) <= aee);
      end
    end
    always @(posedge CLK) if (!RST) begin
      if (FWFT) begin
        RDERR <= RDEN && !fwft_valid;
        if (RDEN && fwft_valid) begin
          if (!(rd == wr && rdf == wrf)) begin
            e = ECCR ? dec({memp[rd], mem[rd]}) : {2'b00, memp[rd], mem[rd]};
            dout <= e[63:0]; doutp <= e[71:64];
            if (ECCR) begin sbo <= e[73]; dbo <= e[72]; end
            rd = (rd + 1) % LIMIT; rpad = 1;
            if (rd == 0) rdf = ~rdf;
            fwft_valid = 1'b1;
          end else begin
            fwft_valid = 1'b0;
          end
        end else if (!fwft_valid && !(rd == wr && rdf == wrf)) begin
          e = ECCR ? dec({memp[rd], mem[rd]}) : {2'b00, memp[rd], mem[rd]};
          dout <= e[63:0]; doutp <= e[71:64];
          if (ECCR) begin sbo <= e[73]; dbo <= e[72]; end
          rd = (rd + 1) % LIMIT; rpad = 1;
          if (rd == 0) rdf = ~rdf;
          fwft_valid = 1'b1;
        end
        EMPTY <= !fwft_valid;
        ALMOSTEMPTY <= ((fifo_used(rd, rdf, wr, wrf) + (fwft_valid ? 1 : 0)) <= aee);
        FULL <= (rd == wr && rdf != wrf);
        ALMOSTFULL <= (fifo_used(rd, rdf, wr, wrf) + aef >= LIMIT);
      end else begin
        em = EMPTY;
        if (DO_REG && RSTREG) begin e[71:0] = fval(SRVAL); oreg = e[63:0]; if (D >= 8) oregp = e[71:64]; end
        else if (DO_REG && REGCE) begin oreg = dout; oregp = doutp; sbo = sb; dbo = db; end
        if (RDEN && !em) begin
          e = ECCR ? dec({memp[rd], mem[rd]}) : {2'b00, memp[rd], mem[rd]};
          dout = e[63:0]; doutp = e[71:64];
          if (ECCR) begin sb = e[73]; db = e[72]; end
          if (!DO_REG) begin sbo = sb; dbo = db; end
          rd = (rd + 1) % LIMIT; rpad = 1;
          if (rd == 0) rdf = ~rdf;
        end
        RDERR <= RDEN && em;
        EMPTY <= (rd == wr && rdf == wrf);
        ALMOSTEMPTY <= (fifo_used(rd, rdf, wr, wrf) <= aee);
        FULL <= (rd == wr && rdf != wrf);
        ALMOSTFULL <= (fifo_used(rd, rdf, wr, wrf) + aef >= LIMIT);
      end
    end
  end endgenerate
  wire [12:0] ones = 13'h1fff << (CW + 1);
  assign DO = DO_REG ? oreg : dout;
  assign DOP = DO_REG ? oregp : doutp;
  assign RDCOUNT = (rpad ? ones : 13'h0) | rd;
  assign WRCOUNT = (wpad ? ones : 13'h0) | wr;
  assign SBITERR = sbo;
  assign DBITERR = dbo;
endmodule
""".replace("@ECC_FUNCS@", ECC_FUNCS).replace("@ECC_POS@", "{" + ", ".join(f"7'd{p}" for p in reversed(ECC_POS)) + "}")
