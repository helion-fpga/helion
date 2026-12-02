"""Generate the block RAM probes for the modes G18 listed as unchecked.

Usage: python3 tests/bram_ext_gen.py <dir>   (writes <dir>/rtl/<probe>.{sv,xdc})
Build with tools/vivado_ref/ref_build.tcl, dump the cell pin -> site pin
map with tools/vivado_ref/site_pins.tcl, decode the .bit with x7v, and
co-simulate it against the probe (Xilinx's unisim models as the RTL):
tests/bram_ext_cosim.py.

Every probe: clk on the GCLK pin, a free-running xorshift64 `r` (stimulus)
and every output folded into 24 pins (8 LEDs, Pmods JA and JB).

  ecc_probe   RAMB36E1 SDP 72 with ECC: encode and decode (DO_REG 0 and 1),
              encode only, decode only (a ROM whose INIT holds valid code
              words with planted single and double bit errors); error
              injection on every writer.
  casc_probe  two RAMB36E1 pairs cascaded on both ports (64K x 1), without
              and with output registers; the outputs are the cascade's.
  sdp1_probe  RAMB36E1 SDP with a 72-bit side and a narrow other side: the
              1-bit mode (widths 1 and 9) and, as controls, widths 4 and 36.
  fifo_probe  FIFO18E1 and FIFO36E1 in synchronous mode, every data width,
              DO_REG 0 and 1, ECC on one FIFO36; a reset sequence every 4096 cycles
              and write-heavy / read-heavy phases so each FIFO fills and
              empties.

The two ports of a RAM never touch the same row in one cycle (address bit
14 is r[k] on one port, ~r[k] on the other): a collision is X in unisim.
"""
import os
import sys

OUT_PINS = ["T22", "T21", "U22", "U21", "V22", "W22", "U19", "U14",      # LD0-7
            "Y11", "AA11", "Y10", "AA9", "AB11", "AB10", "AB9", "AA8",   # JA
            "W12", "W11", "V10", "W8", "V12", "W10", "V9", "V8"]         # JB
N_OUT = len(OUT_PINS)


def hexpat(seed, nbits):
    v, x = 0, (seed * 0x9E3779B1 + 1) & 0xFFFFFFFF
    for i in range(0, nbits, 32):
        x ^= (x << 13) & 0xFFFFFFFF; x ^= x >> 17; x ^= (x << 5) & 0xFFFFFFFF
        v |= x << i
    return v & ((1 << nbits) - 1)


def rb(lo, n):
    """n stimulus bits from r[lo], wrapping round the 64."""
    return "{" + ", ".join(f"r[{(lo + i) % 64}]" for i in reversed(range(n))) + "}"


def head(name):
    return [f"module {name}(input logic clk, output logic [{N_OUT - 1}:0] o);",
            "  logic cb; BUFG ubin(.I(clk), .O(cb));",
            "  logic [63:0] r = 64'h0123456789ABCDEF;",
            "  wire [63:0] r1 = r ^ (r << 13), r2 = r1 ^ (r1 >> 7), r3 = r2 ^ (r2 << 17);",
            "  always_ff @(posedge cb) r <= r3;"]


def write(out, name, lines):
    open(f"{out}/rtl/{name}.sv", "w").write("\n".join(lines + ["endmodule"]) + "\n")
    x = ["set_property -dict {PACKAGE_PIN Y9 IOSTANDARD LVCMOS33} [get_ports clk]", "create_clock -period 10.000 [get_ports clk]"]
    x += [f"set_property -dict {{PACKAGE_PIN {p} IOSTANDARD LVCMOS33}} [get_ports {{o[{i}]}}]" for i, p in enumerate(OUT_PINS)]
    open(f"{out}/rtl/{name}.xdc", "w").write("\n".join(x) + "\n")
    print(name)


def ecc_words(seed, flips):
    """512 words of 72 bits as (INIT, INITP): word w is INIT bits [64w+63:64w]
    and INITP [8w+7:8w], each a valid code word (x7v.bram.ecc_parity), then with
    `flips` set one or two bits flipped in some words (single: corrected on
    read, double: flagged)."""
    from x7v.bram import ecc_parity
    data = par = 0
    for w in range(512):
        d = hexpat(seed + w, 64)
        p = ecc_parity(d)
        n = (w % 7 == 3) + 2 * (w % 11 == 5) if flips else 0
        for f in range(n if n < 3 else 1):
            b = hexpat(seed + 2000 + 3 * w + f, 7) % 72
            if b < 64:
                d ^= 1 << b
            else:
                p ^= 1 << (b - 64)
        data |= d << 64 * w
        par |= p << 8 * w
    return ([f".INIT_{i:02X}(256'h{data >> 256 * i & (1 << 256) - 1:064X})" for i in range(128)]
            + [f".INITP_{i:02X}(256'h{par >> 256 * i & (1 << 256) - 1:064X})" for i in range(16)])


def ecc_probe(out):
    v = head("ecc_probe")
    # name, EN_ECC_WRITE, EN_ECC_READ, DO_REG, WRITE_MODE
    cfg = [("ew_er", 1, 1, 0, "READ_FIRST"), ("ew_er_reg", 1, 1, 1, "WRITE_FIRST"),
           ("ew", 1, 0, 0, "READ_FIRST"), ("er_rom", 0, 1, 1, "READ_FIRST")]
    o = 0
    for k, (n, ew, er, reg, wm) in enumerate(cfg):
        s = 9 * k
        ps = ['.RAM_MODE("SDP")', ".READ_WIDTH_A(72)", ".WRITE_WIDTH_B(72)", ".READ_WIDTH_B(0)", ".WRITE_WIDTH_A(0)",
              f'.EN_ECC_WRITE("{"TRUE" if ew else "FALSE"}")', f'.EN_ECC_READ("{"TRUE" if er else "FALSE"}")',
              f".DOA_REG({reg})", f".DOB_REG({reg})", f'.WRITE_MODE_A("{wm}")', f'.WRITE_MODE_B("{wm}")']
        # Decoding INIT words that are not code words can halt unisim (a syndrome
        # past bit 71), so every RAM starts from valid ones; the ROM has errors planted.
        ps += ecc_words(5000 + 1000 * k, n == "er_rom")
        # DRC REQP-1886: with EN_ECC_WRITE the byte enables are tied high (ENBWREN writes).
        we = "8'b0" if n == "er_rom" else "8'hFF" if ew else "{8{r[%d]}}" % ((s + 1) % 64)
        v.append(f"  logic [31:0] doa{k}, dob{k}; logic [3:0] dopa{k}, dopb{k}; logic [7:0] ep{k}; logic [8:0] ra{k}; logic sb{k}, db{k};")
        v.append(f"  RAMB36E1 #({', '.join(ps)}) e{k}(")
        v.append(f"    .CLKARDCLK(cb), .CLKBWRCLK(cb), .ENARDEN(r[{s}] | r[{s + 2}]), .ENBWREN(r[{s + 3}] | r[{s + 4}]),")
        v.append(f"    .REGCEAREGCE(r[{s + 5}] | r[{s + 6}]), .REGCEB(1'b0), .RSTRAMARSTRAM(1'b0), .RSTRAMB(1'b0), .RSTREGARSTREG(1'b0), .RSTREGB(1'b0),")
        v.append(f"    .ADDRARDADDR({{1'b1, r[{k}], {rb(s + 10, 8)}, 6'b0}}), .ADDRBWRADDR({{1'b1, ~r[{k}], {rb(s + 20, 8)}, 6'b0}}),")
        v.append(f"    .WEA(4'b0), .WEBWE({we}), .DIADI({rb(s + 7, 32)}), .DIBDI({rb(s + 31, 32)}), .DIPADIP({rb(s + 3, 4)}), .DIPBDIP({rb(s + 13, 4)}),")
        v.append(f"    .INJECTSBITERR(r[{s + 40}] & r[{s + 41}]), .INJECTDBITERR(r[{s + 42}] & r[{s + 43}] & r[{s + 44}]),")
        v.append(f"    .CASCADEINA(1'b0), .CASCADEINB(1'b0), .DOADO(doa{k}), .DOBDO(dob{k}), .DOPADOP(dopa{k}), .DOPBDOP(dopb{k}),")
        # DRC REQP-195: ECCPARITY may not be used when the RAM both encodes and decodes.
        v.append(f"    .ECCPARITY({'' if ew and er else f'ep{k}'}), .RDADDRECC(ra{k}), .SBITERR(sb{k}), .DBITERR(db{k}));")
        if ew and er:
            v.append(f"  assign ep{k} = 8'b0;")
        for e in (f"^doa{k}", f"^dob{k}", f"^{{dopa{k}, dopb{k}}}", f"sb{k}", f"db{k}", f"^{{ep{k}, ra{k}}}"):
            v.append(f"  assign o[{o}] = {e};")
            o += 1
    write(out, "ecc_probe", v)


def casc_probe(out):
    v = head("casc_probe")
    o = 0
    # pair: DO_REG, WRITE_MODE_A, WRITE_MODE_B
    for k, (reg, ma, mb) in enumerate([(0, "WRITE_FIRST", "READ_FIRST"), (1, "READ_FIRST", "NO_CHANGE")]):
        s = 17 * k
        v.append(f"  wire [15:0] aa{k} = {{r[{s}], r[{k + 40}], {rb(s + 1, 14)}}}, ab{k} = {{r[{s + 15}], ~r[{k + 40}], {rb(s + 20, 14)}}};")
        v.append(f"  wire ena{k} = r[{s + 2}] | r[{s + 3}], enb{k} = r[{s + 4}] | r[{s + 5}], wa{k} = r[{s + 6}], wb{k} = r[{s + 7}];")
        v.append(f"  wire rsa{k} = r[{s + 8}] & r[{s + 9}] & r[{s + 10}], rsb{k} = r[{s + 11}] & r[{s + 12}] & r[{s + 13}];")
        v.append(f"  wire cea{k} = r[{s + 30}] | r[{s + 31}], ceb{k} = r[{s + 32}] | r[{s + 33}];")
        for half in ("lo", "up"):
            ext = "LOWER" if half == "lo" else "UPPER"
            j = 0 if half == "lo" else 1
            ps = ['.RAM_MODE("TDP")', ".READ_WIDTH_A(1)", ".WRITE_WIDTH_A(1)", ".READ_WIDTH_B(1)", ".WRITE_WIDTH_B(1)",
                  f'.RAM_EXTENSION_A("{ext}")', f'.RAM_EXTENSION_B("{ext}")', f".DOA_REG({reg})", f".DOB_REG({reg})",
                  f'.WRITE_MODE_A("{ma}")', f'.WRITE_MODE_B("{mb}")']
            ps += [f".INIT_{i:02X}(256'h{hexpat(6000 + 300 * k + 150 * j + i, 256):064X})" for i in range(128)]
            ps += [f".{p}(36'h{hexpat(6290 + 300 * k + 150 * j + q, 1):09X})" for q, p in enumerate(("INIT_A", "INIT_B", "SRVAL_A", "SRVAL_B"))]
            cin = "1'b0, 1'b0" if half == "lo" else f"ca{k}, cb{k}"
            v.append(f"  logic [31:0] doa_{half}{k}, dob_{half}{k};" + (f" logic ca{k}, cb{k};" if half == "lo" else ""))
            v.append(f"  RAMB36E1 #({', '.join(ps)}) c_{half}{k}(")
            v.append(f"    .CLKARDCLK(cb), .CLKBWRCLK(cb), .ENARDEN(ena{k}), .ENBWREN(enb{k}), .REGCEAREGCE(cea{k}), .REGCEB(ceb{k}),")
            v.append(f"    .RSTRAMARSTRAM(rsa{k}), .RSTRAMB(rsb{k}), .RSTREGARSTREG(rsa{k}), .RSTREGB(rsb{k}),")
            v.append(f"    .ADDRARDADDR(aa{k}), .ADDRBWRADDR(ab{k}), .WEA({{4{{wa{k}}}}}), .WEBWE({{8{{wb{k}}}}}),")
            v.append(f"    .DIADI({{31'b0, r[{s + 34}]}}), .DIBDI({{31'b0, r[{s + 35}]}}), .DIPADIP(4'b0), .DIPBDIP(4'b0),")
            ca = f".CASCADEINA({cin.split(', ')[0]}), .CASCADEINB({cin.split(', ')[1]})"
            co = f", .CASCADEOUTA(ca{k}), .CASCADEOUTB(cb{k})" if half == "lo" else ""
            v.append(f"    {ca}{co}, .INJECTDBITERR(1'b0), .INJECTSBITERR(1'b0),")
            v.append(f"    .DOADO(doa_{half}{k}), .DOBDO(dob_{half}{k}), .DOPADOP(), .DOPBDOP());")
        # Only the cascade's own outputs (the upper RAM's): Vivado gates the
        # lower RAM's enables with logic of its own (casc_probe build: the lower's
        # ENBWREN is a LUT of the upper's enable and registered state), so the
        # lower's DO on a cycle it is not addressed is not the RTL's.
        for e in (f"doa_up{k}[0]", f"dob_up{k}[0]"):
            v.append(f"  assign o[{o}] = {e};")
            o += 1
    v.append(f"  assign o[{N_OUT - 1}:{o}] = '0;")
    write(out, "casc_probe", v)


def sdp1_probe(out):
    v = head("sdp1_probe")
    DW, PW = {72: 64, 36: 32, 18: 16, 9: 8}, {72: 8, 36: 4, 18: 2, 9: 1}
    # READ_WIDTH_A, WRITE_WIDTH_B, DO_REG, WRITE_MODE
    cfg = [(72, 1, 0, "READ_FIRST"), (72, 9, 1, "WRITE_FIRST"), (1, 72, 0, "READ_FIRST"),
           (9, 72, 1, "WRITE_FIRST"), (72, 4, 0, "WRITE_FIRST"), (36, 72, 1, "READ_FIRST")]
    o = 0
    for k, (ra, wb, reg, wm) in enumerate(cfg):
        s = 10 * k
        ps = ['.RAM_MODE("SDP")', f".READ_WIDTH_A({ra})", f".WRITE_WIDTH_B({wb})", ".READ_WIDTH_B(0)", ".WRITE_WIDTH_A(0)",
              f".DOA_REG({reg})", f".DOB_REG({reg})", f'.WRITE_MODE_A("{wm}")', f'.WRITE_MODE_B("{wm}")']
        ps += [f".INIT_{i:02X}(256'h{hexpat(8000 + 200 * k + i, 256):064X})" for i in range(128)]
        ps += [f".INITP_{i:02X}(256'h{hexpat(8150 + 200 * k + i, 256):064X})" for i in range(16)]
        ps += [f".{p}(36'h{hexpat(8190 + 200 * k + q, 36):09X})" for q, p in enumerate(("INIT_A", "INIT_B", "SRVAL_A", "SRVAL_B"))]
        # Narrow write: one enable repeated over the lanes (cosim36_probe); 72-bit: one per byte.
        nwe = {72: 8, 36: 4, 18: 2}.get(wb, 1)
        we = "{" + ", ".join(f"r[{(s + 40 + l % nwe) % 64}]" for l in reversed(range(8))) + "}"
        v.append(f"  logic [31:0] doa{k}, dob{k}; logic [3:0] dopa{k}, dopb{k};")
        v.append(f"  RAMB36E1 #({', '.join(ps)}) s{k}(")
        v.append(f"    .CLKARDCLK(cb), .CLKBWRCLK(cb), .ENARDEN(r[{s}] | r[{s + 1}]), .ENBWREN(r[{s + 2}] | r[{s + 3}]),")
        v.append(f"    .REGCEAREGCE(r[{s + 4}] | r[{s + 5}]), .REGCEB(1'b0), .RSTRAMARSTRAM(r[{s + 6}] & r[{s + 7}] & r[{s + 8}]), .RSTRAMB(1'b0),")
        v.append(f"    .RSTREGARSTREG(r[{s + 9}] & r[{s + 10}] & r[{s + 11}]), .RSTREGB(1'b0),")
        v.append(f"    .ADDRARDADDR({{1'b1, r[{k}], {rb(s + 12, 14)}}}), .ADDRBWRADDR({{1'b1, ~r[{k}], {rb(s + 26, 14)}}}),")
        v.append(f"    .WEA(4'b0), .WEBWE({we}), .DIADI({rb(s + 17, 32)}), .DIBDI({rb(s + 49, 32)}), .DIPADIP({rb(s + 9, 4)}), .DIPBDIP({rb(s + 21, 4)}),")
        v.append("    .CASCADEINA(1'b0), .CASCADEINB(1'b0), .INJECTDBITERR(1'b0), .INJECTSBITERR(1'b0),")
        v.append(f"    .DOADO(doa{k}), .DOBDO(dob{k}), .DOPADOP(dopa{k}), .DOPBDOP(dopb{k}));")
        if ra == 72:
            folds = [f"^doa{k}", f"^dob{k}", f"^{{dopa{k}, dopb{k}}}", f"doa{k}[0] ^ dob{k}[31]"]
        else:
            d, p = DW.get(ra, ra), PW.get(ra, 0)
            folds = [f"^doa{k}[{d - 1}:0]", f"doa{k}[0]", f"^dopa{k}[{p - 1}:0]" if p else "1'b0", f"doa{k}[{d - 1}]"]
        for e in folds:
            v.append(f"  assign o[{o}] = {e};")
            o += 1
    write(out, "sdp1_probe", v)


def fifo_probe(out):
    D = {4: 4, 9: 8, 18: 16, 36: 32, 72: 64}
    P = {4: 0, 9: 1, 18: 2, 36: 4, 72: 8}
    v = head("fifo_probe")
    # Every 4096 cycles: enables low for 16 cycles with RST high in cycles 2-9
    # (unisim: RST high >= 5 cycles with RDEN/WREN low, low >= 2 cycles after);
    # then a write-heavy phase (7/8 writes, 1/8 reads) and a read-heavy one.
    v.append("  logic [11:0] ph = '0; always_ff @(posedge cb) ph <= ph + 1'b1;")
    v.append("  logic frst = 1'b0, quiet = 1'b1;")
    v.append("  always_ff @(posedge cb) begin frst <= ph[11:4] == 0 && ph[3:0] >= 1 && ph[3:0] < 9; quiet <= ph[11:4] == 0; end")
    # name, prim, DATA_WIDTH, EN_SYN, FWFT, DO_REG, AE, AF, ECC
    # Synchronous mode only: x7v models no asynchronous FIFO (an earlier build
    # with four of them gave their bits: async offsets are stored adjusted,
    # AE - 1 / AF + 1 with first-word fall-through, AF + 1 without).
    cfg = [("f0", "FIFO18E1", 18, 1, 0, 0, 0x011, 0x023, 0), ("f1", "FIFO18E1", 36, 1, 0, 1, 0x005, 0x1F0, 0),
           ("f2", "FIFO18E1", 9, 1, 0, 1, 0x006, 0x400, 0), ("f3", "FIFO18E1", 4, 1, 0, 0, 0x00C, 0x00A, 0),
           ("f4", "FIFO36E1", 72, 1, 0, 1, 0x080, 0x007, 0), ("f5", "FIFO36E1", 72, 1, 0, 1, 0x009, 0x1A5, 1),
           ("f6", "FIFO36E1", 4, 1, 0, 1, 0xAAA, 0x1555, 0), ("f7", "FIFO36E1", 36, 1, 0, 0, 0x3F0, 0x00F, 0)]
    o = 0
    for k, (n, prim, dw, syn, fwft, reg, ae, af, ecc) in enumerate(cfg):
        big = prim == "FIFO36E1"
        s = 7 * k
        nd, npar, nc = (64, 8, 13) if big else (32, 4, 12)
        tf = lambda b: '"TRUE"' if b else '"FALSE"'
        ps = [f".DATA_WIDTH({dw})", f".EN_SYN({tf(syn)})", f".FIRST_WORD_FALL_THROUGH({tf(fwft)})", f".DO_REG({reg})",
              f".ALMOST_EMPTY_OFFSET(13'h{ae:04X})", f".ALMOST_FULL_OFFSET(13'h{af:04X})",
              f'.FIFO_MODE("{"FIFO36" if big else "FIFO18"}{"_72" if dw == 72 else "_36" if dw == 36 and not big else ""}")',
              f".INIT({72 if big else 36}'h{hexpat(9500 + k, 72 if big else 36):0{18 if big else 9}X})",
              f".SRVAL({72 if big else 36}'h{hexpat(9600 + k, 72 if big else 36):0{18 if big else 9}X})"]
        if big:
            ps += [f".EN_ECC_WRITE({tf(ecc)})", f".EN_ECC_READ({tf(ecc)})"]
        v.append(f"  wire wph{k} = ~ph[11];")
        v.append(f"  wire wr{k} = ~quiet & (wph{k} ? ~(r[{s}] & r[{s + 1}] & r[{s + 2}]) : (r[{s}] & r[{s + 1}]));")
        v.append(f"  wire rd{k} = ~quiet & (wph{k} ? (r[{s + 3}] & r[{s + 4}] & r[{s + 5}]) : ~(r[{s + 3}] & r[{s + 4}]));")
        v.append(f"  logic [{nd - 1}:0] do{k}; logic [{npar - 1}:0] dop{k}; logic [{nc - 1}:0] rc{k}, wc{k};")
        v.append(f"  logic em{k}, fu{k}, ae{k}, af{k}, re{k}, we{k};" + (f" logic sb{k}, db{k}; logic [7:0] ep{k};" if big else ""))
        v.append(f"  {prim} #({', '.join(ps)}) q{k}(")
        v.append(f"    .RDCLK(cb), .WRCLK(cb), .RST(frst), .RDEN(rd{k}), .WREN(wr{k}), .REGCE(r[{s + 6}] | r[{s + 7}]), .RSTREG(r[{s + 8}] & r[{s + 9}] & r[{s + 10}]),")
        v.append(f"    .DI({rb(s + 11, nd)}), .DIP({rb(s + 30, npar)}),")
        if big:
            inj = f".INJECTSBITERR(r[{s + 50}] & r[{s + 51}] & r[{s + 52}]), .INJECTDBITERR(r[{s + 53}] & r[{s + 54}] & r[{s + 55}] & r[{s + 56}])" if ecc else ".INJECTSBITERR(1'b0), .INJECTDBITERR(1'b0)"
            v.append(f"    {inj}, .SBITERR(sb{k}), .DBITERR(db{k}), .ECCPARITY(ep{k}),")
        v.append(f"    .DO(do{k}), .DOP(dop{k}), .RDCOUNT(rc{k}), .WRCOUNT(wc{k}), .EMPTY(em{k}), .FULL(fu{k}),")
        v.append(f"    .ALMOSTEMPTY(ae{k}), .ALMOSTFULL(af{k}), .RDERR(re{k}), .WRERR(we{k}));")
        extra = f", sb{k}, db{k}" if big else ""
        for e in (f"em{k} ^ af{k} ^ re{k}", f"fu{k} ^ ae{k} ^ we{k}{''.join(' ^ ' + x for x in extra.split(', ')[1:])}",
                  # only the data bits the width has: unisim drives the others X
                  f"^{{do{k}[{D[dw] - 1}:0], {f'dop{k}[{P[dw] - 1}:0], ' if P[dw] else ''}rc{k}, wc{k}{', ep' + str(k) if big else ''}}}"):
            v.append(f"  assign o[{o}] = {e};")
            o += 1
    write(out, "fifo_probe", v)


if __name__ == "__main__":
    out = sys.argv[1]
    os.makedirs(f"{out}/rtl", exist_ok=True)
    sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
    for probe in (casc_probe, sdp1_probe, fifo_probe, ecc_probe):
        probe(out)
