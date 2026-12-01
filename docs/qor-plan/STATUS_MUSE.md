# QoR size status (Muse)

## Cluster run tip (for DeepSeek's 309-design run)

- Measure this hash: `7fe87107d2b6a861e2ee5582ee322f27eafaf872` (short `7fe87107`).
- This docs commit updates only this header and corrects the area-recovery diff stat below (+98 to +102); the code tree is identical to `7fe87107`. The corpus LUT ratio has not been re-measured since Nov 27, 2026; this hash is the scoreboard.

Branch: `fm/qor-size-4.5` (cut from origin/fm/release-4.5 at ce268e05;
G126 cherry-picked onto it at 0399a4c7). The earlier `fm/qor-size`
branch (master-based, G126 at 333098ce) is frozen; never force-push it.
Scope: Helion-xilinx7 up to packer cell counts only. Never timing,
place, or route code: that is DeepSeek's territory. Heavy builds,
tests, and sweeps run on the USF Slurm cluster only; this VM is unit
tests only. Guards on every change: x7v verify and svcheck.

There is no HELION_GAPS file in the repo (checked on this branch and
on master); the gap record lives here.

## Targets

- Corpus LUT ratio vs Vivado: median 1.02x or less, p90 1.30x or less,
  total within 5 percent, no design over 2x.
- DSP, BRAM, carry, and FF counts equal to Vivado on every micro unit.
- PicoRV32 and Ibex at most 1.2x Vivado LUTs.
- Every Ibex unit packs in 8 GB.

## Today (Nov 27, 2026)

- Corpus LUT ratio: median 1.09x, p90 3.00x, total plus 15 percent.
- PicoRV32: 1.67x Vivado LUTs. Ibex: 1.69x Vivado LUTs.

## Gaps, in order

| Gap | What | Status |
|-----|------|--------|
| G126 | Small multiplies (8x8 and below) go to DSP; Vivado uses LUTs. Copy Vivado's thresholds. | Landed on fm/qor-size-4.5 at 0399a4c7 (cherry-pick of 333098ce) |
| G125 | VHDL multiply on DSP; reuse the G3 path. | Landed via the coverage lane (see below) |
| Coverage | The 10-bit decision must cover every multiply form, not just bare a*b / a*b+c over plain idents. | Landed (this lane, hashes in the report) |
| G127 | Popcount and hamming as LUT trees. | Landed (this lane, hashes in the report) |
| G130 | Ibex over 62 GB; ibex_multdiv_fast mac_res_signed_6 huge cone; remove unobservable logic first, multipliers to DSP. | Landed on fm/qor-size-4.5-g130 at 377c14b3 |
| G128 | Rest of the LUT tail, one cause at a time. | Open |
| Resynthesis | Wire the existing `rewrite_aig_4cut` / `fraig_sat_sweep` passes into the v2 flow (RESEARCH rank 1 follow-up; the remaining CPU gap is in the AIG structure itself). | Landed (this lane, hashes in the report) |
| CPUs | PicoRV32 and Ibex at most 1.2x Vivado LUTs. | Open; first pass measured Nov 28, 2026 (no code change; two apparent causes exonerated, next causes named in the CPUs status section) |
| MUXF | MUXF7/MUXF8 mapping: the existing `pack_muxf7_muxf8_trees` pass had no callers and the packer never consumed its output. | Landed (this lane, hashes in the report) |

## G126 status

- Vivado threshold established from UG902 v2020.1 Table 15, p.170:
  multiplications which are >= 10 bits are implemented on a DSP48 macro
  cell; multiplication lower than this limit are implemented using LUTs.
  Rule used: DSP iff the wider operand is at least 10 bits, so 8x8 and
  9x9 map to LUTs and 10x10 stays on DSP.
- Decision point: `crates/helion-sv/src/ug901.rs`, step 1 of
  `apply_ug901_dsp_pass`, which runs before the `emit_mac27` paths.
  Intercepted, only when no explicit `use_dsp` is set: exact bare
  `a * b` and exact single `a * b + c` / `c + a * b`, all operands plain
  idents, output width within the product (and `c`) width.
- Lowering: a new Carry4 array multiplier in the same file, one LUT per
  partial-product bit (S LUT folds the AND into the carry-chain S input,
  Carry4 carries). An 8x8 multiply is 64 LUTs plus 14 Carry4 cells,
  matching Vivado's 61-71 LUTs for an 8x8 LUT multiplier; the LUT6-only
  array multiplier needs 128 LUTs. A clocked MAC registers the sum once,
  so it stays a single register stage like the DSP PREG it replaces.
- Explicit `use_dsp = "yes"` still forces DSP.
- Open check items for the cluster size run: the 9x9 boundary (if Vivado
  uses a DSP for 9x9, the constant moves from 10 to 9) and asymmetric
  multiplies (rule uses the wider operand).
- Tests: 13 new G126 unit tests in `crates/helion-sv/src/lib.rs` plus
  `dependent_param_ow_equals_two_times_dw` widened from DW 8 to DW 16 so
  it still exercises the DSP path. All 13 pass. Full helion-sv lib suite
  on the 4.5 base: 265 passed, 0 failed.
- Guards (exact numbers in the G126 worker report):
  - helion-sim value guard (the effective guard): 4 sim tests over 75
    deterministic vectors each (11 corners plus 64 xorshift) pass for
    comb 8x8, reg 8x8, reg MAC 8x8, and comb 9x9. The LUT multiplier
    computes the exact unsigned product and the MAC keeps one register
    stage.
  - svcheck (rung5 script) cannot verify multiply designs as configured:
    it models a Carry4 carry-out only on a pin literally named `CO`,
    while Helion emits per-bit `CO0`-`CO3`, so it ties every Carry4
    carry chain to zero (the pre-existing 32-bit adder fails svcheck
    the same way); and it does not model the `Dsp48e1` cell kind at all,
    so the DSP path fails there too. Both are pre-existing svcheck
    limitations, not G126 regressions. The helion-sim tests above are
    the guard that actually covers the changed code.
  - x7v verify: not feasible on this VM (no Project X-Ray zynq7
    database at `~/.cache/helion/prjxray-db`, no zedbit binary, no
    `nvc`, no Vivado golden bitstream for a multiply design). The
    bitstream-level check belongs on the cluster run.

## Coverage status (this lane)

G126 only fired on a bare `a*b` or `a*b+c` with plain ident operands.
Every other form still went to a DSP whatever its width. The coverage
lane moves the decision to one place and covers every form.

- Single decision point: `mul_uses_dsp(wa, wb)` in
  `crates/helion-sv/src/ug901.rs` (DSP iff the wider elaborated operand
  is at least 10 bits, `VIVADO_DSP_MIN_BITS = 10`). It is consulted by
  the whole-RHS matcher (`match_whole_mul_form`, which matches bare
  `a*b`, `a*b+c`, `a*b-c`, and `a0*b0+a1*b1` with generalized operands)
  and by the embedded-multiply splice (`splice_small_muls`), and the
  flatten-cap exemption consults the matcher through
  `whole_mul_form_eligible` in the same file. There is no second
  matcher: VHDL multiplies flow through the same `synth_rtl_inner`
  and DSP pass (helion-vhdl translates VHDL to SV, then calls
  `helion_sv::synth_sv_sources`), so the G125 VHDL routing is this
  same decision, not a separate path.
- Operand widths are elaborated widths, resolved by
  `mul_operand_width`: Ident is the signal width, Range is the span,
  Bit is 1, Const is the declared width, Concat is the sum of the part
  widths. Bit nets come from `mul_operand_bits` (via the existing
  `extract_arith_operand_nets`, plus per-part resolution for Concat).
- Forms now covered (each with exact counts plus a helion-sim value
  test): slice operands (`a[7:0]*b`, `a[15:8]*b`, 64 LUTs / 14 Carry4 /
  0 DSP), bit operand (`a[3]*b`, 8 LUTs / 7 Carry4 / 0 DSP), constant
  operands (`a * 8'd5`, 72 LUTs / 14 Carry4 / 0 DSP), concat operands
  (`{a[3:0], b[3:0]} * c`, 64 LUTs / 14 Carry4 / 0 DSP),
  enable/clear-mux-wrapped multiplies (one shared 8x8 product, muxes
  kept, 291 LUTs / 14 Carry4 / 16 HFFs / 0 DSP; see the LUT note below),
  `a*b-c` (combinational and registered, 80 LUTs / 18 Carry4 / 0 DSP,
  Carry4 subtract with S = XNOR and CYINIT = 1), and sums of two
  products (combinational and clocked, 144 LUTs / 32 Carry4 / 0 DSP).
  Combinational MAC/sub/sumprod reach the pass only because the
  flatten-cap exemption now covers whole-RHS multiply forms; the cap
  path itself also lowers small whole-RHS forms to LUTs instead of
  dropping the assign or emitting a DSP per NBA.
- The splice (`splice_small_muls`, step 1c of the DSP pass) replaces
  each small multiply embedded in a larger RHS (mux arms, wider Add
  trees, per-bit NBAs from if/else flattening) with an Ident of a
  shared temp product. Each unique multiply is emitted once per module
  and shared: the enable-wrapped MAC flattens to 16 per-bit NBAs that
  all contain the same Mul, and one temp product serves all 16
  (verified by the cell breakdown: exactly one 64-LUT multiplier).
  Wide multiplies stay in place for the DSP steps; IndexPart/WordAt
  subtrees are never entered (address math is not a DSP multiply).
- Constant-operand decision: the constant's DECLARED width is used
  (`a * 8'd5` goes to LUTs, `a * 16'd5` stays on DSP). Evidence: the
  repo's Vivado data does NOT settle this. `tools/qor/vivado.json`
  (Vivado 2017.3, xc7z020clg484-1, 2026-11-17) holds only blinky,
  bram_fill, dsp_fill_prims, ibex, mmcm, and pico; there is no multiply
  micro unit in it, and `tools/qor/baseline.json` holds the same 12
  run.py designs with no micro units either. So the choice follows the
  UG902 width rule (a constant is an operand whose width is its
  declared width) and is flagged here as needing cluster confirmation:
  if Vivado puts a small-valued wide constant on LUTs (or folds it by
  shift-add), the constant rule must be revisited. A constant operand
  materialized as Lut6 const cells costs one LUT per constant bit on
  top of the multiplier (8 for `8'd5`); shift-add const folding is a
  follow-up, not this lane.
- Enable-wrapped LUT note: 291 LUTs is heavy against Vivado's ~80 for
  the same form. The breakdown is one shared 8x8 product (64 LUTs,
  14 Carry4) plus the per-bit bit-blast of the 16-bit add (172 LUTs, no
  Carry4: the if/else flattens to per-bit NBAs, so the add never reaches
  the Carry4 ripple helper) and the clear/enable muxes (53 LUTs). The
  decision itself is right (one shared product, 0 DSPs) and the values
  are correct (sim proves clear/hold/accumulate); the whole-vector
  reconstruction that would route the add through Carry4 is G128
  scope, not a decision-coverage gap.
- Tests: 22 new coverage tests in `crates/helion-sv/src/lib.rs`
  (counts plus helion-sim value checks, 75 vectors each where a sim
  test applies) plus 11 ported G125 VHDL tests in
  `crates/helion-vhdl/tests/g125_vhdl_dsp.rs` (counts plus sim values;
  the G125 worker was stopped before pushing, so its test file and
  probe findings were ported here verbatim, with a header note). Two
  pre-existing tests were updated, not weakened: the 8-bit ranged
  comb-multiply DSP pin (`comb_mul_assign_infers_mac27`) moved to
  DW=16 because an 8x8 multiply belongs on LUTs under the approved
  rule (its ranged form is pinned to LUTs by the coverage slice test),
  and the G126 mux-wrapped DSP pin (`g126_mux_wrapped_mac_8x8_stays_dsp`)
  was renamed and re-pinned to the new LUT lowering. The shared
  `g126_bit_blast_ports` test helper now expands a port into per-bit
  ports for every bit net that exists, not just a contiguous run from
  bit 0, so sliced operands can be driven in sim.
- Full helion-sv lib suite on the coverage tip: 287 passed, 0 failed
  (265 base + 22 new). Full helion-sv suite (all targets): 429 passed,
  0 failed across 22 targets (407 on the rebase baseline + 22 new).
  helion-vhdl: 60 passed, 0 failed (36 lib + 11 ported G125 tests + 13
  across the other targets).
- Guards (exact):
  - helion-sim value tests are the effective guard: 22 coverage tests
    include sim value checks (75 deterministic vectors each where a
    sim test applies) plus the 11 G125 VHDL tests include 3 sim value
    tests; all pass. The LUT multiplier, the Carry4 subtractor, and
    the sum-of-products form compute the exact unsigned results.
  - svcheck: BLOCKED on this VM, not passed. The `hnf` release binary
    cannot be built from this branch: `helion-cli` unconditionally
    depends on `helion-ultrascale`, which fails to compile with a
    pre-existing E0061 (`write_frame_bit` called with 9 arguments at
    `crates/helion-ultrascale/src/bitgen.rs:1761`, takes 3 at
    `bitgen.rs:1616`; the file is unmodified vs HEAD 0399a4c7, so the
    error is on the base, and it is UltraScale+ bitgen code, out of
    this lane's scope). Verilator 5.053 is available (oss-cad-suite),
    so the hnf build is the only blocker, and no prebuilt hnf exists
    in any worktree. The expected svcheck failure mode for multiply
    designs was verified by reading `tools/svcheck/svcheck.py`:
    its Carry4 model only emits a carry-out for a pin literally named
    `CO` (line 327), while Helion emits per-bit `CO0`-`CO3`, and its
    cell dispatch has no branch for `Dsp48e1` or `Mac27` (lines
    230-328), so both paths are unmodelled there. Both are
    pre-existing svcheck limitations, not coverage regressions.
  - x7v verify: not feasible on this VM (no Project X-Ray zynq7
    database at `~/.cache/helion/prjxray-db`, no zedbit binary, no
    `nvc`, no Vivado golden bitstream for a multiply design). The
    bitstream-level check belongs on the cluster run.
- Unit list for the cluster check: `docs/qor-plan/sub10bit-units.md`.
  No run.py design (12 designs) contains a multiply with both operands
  under 10 bits (verified by source inspection: Ibex's multiplies are
  17x17, dsp_fill's are 25x18 and 32-bit, pico's multiplier is disabled,
  the rest have no multiply), so the run.py check is a regression gate
  (counts unchanged). The 309-design sweep list lives in DeepSeek's
  cluster harness, not the repo; DeepSeek runs exactly the sub-10-bit
  units from his harness and reports before/after LUT and DSP counts
  vs Vivado per unit.

## G127 status (this lane)

Landed at 248fa6e0 on fm/qor-size-4.5-g127 (base 47ed5d3f).

Popcount / Hamming weight was a serial carry-adder chain (popcount32:
167 LUTs / 54 Carry4 in Helion vs 53 LUTs / 0 Carry4 in Vivado,
RESEARCH.md 1.8.3), and the common forms were worse than slow: the
manual bit-sum was dropped by the flatten cap (0 cells, output
undriven), `$countones` at 32 bits drove only its low 3 output bits,
and `$countones(a ^ b)` was wrong on 68 of 75 sim vectors.

- Single decision point: `apply_popcount_lut_pass` in
  `crates/helion-sv/src/ug901.rs`, called from `synth_rtl_inner`
  right after `apply_ug901_dsp_pass`. It scans assigns and NBAs for a
  whole-RHS popcount form, emits a LUT compressor tree, and removes
  the consumed entries. The matcher (`match_popcount_form`) is a pure
  Add tree whose leaves are all 1-bit terms: bit selects, 1-bit
  idents, NOT/XOR/AND/OR of 1-bit terms, 0/1 constants, and
  zero-extended 1-bit concats (`{5'b00000, a[i]}`). Any sum of 1-bit
  terms is a population count, so the match is semantics-preserving
  by construction; a wider leaf, a Sub/Mul mixed in, or fewer than 3
  leaves falls through to the generic lowering. The flatten-cap
  exemption consults the same matcher (`popcount_form_eligible`), and
  the cap path itself lowers popcount forms (`lower_popcount`), so a
  capped module keeps its popcounts the way the coverage lane keeps
  its small multiplies.
- Emitter: a Wallace tree of LUT6 full/half adders. A full adder is
  two LUT6 (XOR3 for the sum, MAJ3 for the carry); a half adder is
  two LUT6 (XOR2, AND2). Values are carried as LUT6 truth tables
  over up to 6 input nets (`LutVal`, composed by truth-table
  composition), so compound leaves fold into the first-level
  full-adder LUTs: the per-bit XOR of a Hamming form costs no
  separate XOR LUTs, and NOT leaves fold the same way. Reduction is
  greedy per round, lowest weight first: triples become full adders,
  pairs become half adders only when no carry can arrive from the
  weight below in a later round (otherwise the pair waits for the
  carry and becomes a full adder, one LUT cheaper than two half
  adders). Final compressor LUTs drive the lhs bit nets directly
  (combinational case) or HFFs (NBA case). popcount32 is 26 full
  adders plus 5 half adders, 62 LUTs and 0 Carry4: the optimum for a
  full/half-adder Wallace tree (each full adder removes one bit, so
  26 are forced; each weight needs one half adder to clear its last
  pair). Against Vivado's 53 LUTs that is 1.17x, inside the 1.2x stop
  condition. A GPC-based tree ((6,3) counters, 3 LUTs per 6 inputs)
  could reach ~53; that is a follow-up, not this lane.
- `$countones` / `$countbits` reroute: `lower_countbits_rexpr` in
  `crates/helion-sv/src/lib.rs` now builds a balanced Add tree over
  the 1-bit terms instead of the serial ripple counter, so both the
  system-function form and the manual bit-sum go through the one
  popcount decision. Bit terms come from `countbits_bit_terms`, which
  descends through Xor/And/Or/Not/Shr/Shl to true 1-bit terms (the
  old `bit_extract` path returned `Shr(e, k)`, the whole shifted
  expression, which the ripple counter then miscounted; that is why
  `$countones(a ^ b)` was wrong). When the terms cannot be extracted
  (an exotic argument), the ripple counter is kept as before. The
  balanced tree keeps every intermediate width small and avoids the
  deep spine a left-nested sum builds.
- Forms now covered (each with exact counts plus a helion-sim value
  test, 75 deterministic vectors each where a sim test applies):
  manual popcount32/16/8 (62 / 30 / 14 LUTs, 0 Carry4, 0 DSP),
  registered popcount32 (62 LUTs, 0 Carry4, 6 HFFs),
  `$countones` 32/16/8 and a 16-bit slice (62 / 30 / 14 LUTs),
  registered `$countones`32 (62 LUTs, 6 HFFs), hamming
  `$countones(a ^ b)` combinational and registered (62 LUTs, 0
  Carry4; the XOR folds into the tree), `$countbits(a, '0)`
  (counting zeros, 62 LUTs), the ip/h_popcount wire-plus-register
  form (62 tree LUTs plus 6 BUF LUTs from the generic reg loop, see
  below), a popcount in a capped module (62 LUTs, FLATTEN_CAP still
  set), and zero-extended concat terms `{5'b00000, a[i]}` (62 LUTs).
  VHDL: the explicit-sum popcount translates to the zero-extended
  form and lowers as the same 62-LUT tree (32-bit) and 14-LUT tree
  (8-bit).
- Guards (exact):
  - helion-sim value tests are the effective guard: 22 new G127
    tests in `crates/helion-sv/src/lib.rs` include 6 sim value tests
    (75 deterministic vectors each: 10 corners plus 65 xorshift),
    all pass. The tree, the `$countones` reroute, and the hamming
    fold compute the exact popcount / Hamming distance on every
    vector, including 0, all-ones, and alternating patterns.
  - Full helion-sv lib suite on the G127 tip: 309 passed, 0 failed
    (287 coverage tip + 22 new). Full helion-sv suite (all targets):
    451 passed, 0 failed across 22 targets (429 coverage tip + 22
    new). helion-vhdl: 62 passed, 0 failed (60 coverage tip + 2 new
    G127 tests).
  - svcheck: BLOCKED on this VM, not passed. Same pre-existing
    E0061 as the coverage lane (`helion-ultrascale` bitgen.rs:1761,
    `write_frame_bit` called with 9 args, takes 3); the hnf release
    binary cannot build from this branch. The fix has since landed
    on its own branch, fm/ultra-bitgen-e0061fix at d5f40815 (Nov 28,
    2026), and the release build works there, so svcheck is unblocked
    once that fix reaches the QoR-size line; merging it in is a
    parent decision, not this lane (no merges). The popcount tree
    uses only Lut6 and HFF cells, both modelled by svcheck's LUT/FF
    handling, so the blocker is the build, not the new cells. x7v
    verify: not feasible on this VM (same reasons as the coverage
    lane). The bitstream-level check belongs on the cluster run.
- Residuals (pre-existing or out of scope, not changed by this lane):
  - Procedural-accumulation popcount (an `always_comb` / VHDL
    `process` `for` loop doing `out = out + a[i]`, or `c := c + 1`
    under an `if`) still produces 0 cells (SV) / 1 LUT (VHDL loop).
    It is not a whole-RHS Add tree, so no RHS matcher can see it;
    it needs loop unrolling into an Add tree, which is a front-end
    change, not a lowering decision. The ip/h_popcount explicit-sum
    form is the one that matters for the IP, and it works.
  - The h_popcount wire-plus-register form costs 68 LUTs, not 62:
    the generic reg loop emits one BUF LUT per D bit even for a plain
    wire read (`count <= pc`), pre-existing behaviour verified on a
    plain `q <= d` register (6 LUTs / 6 HFFs). Eliminating those BUFs
    would help every registered wire in every design and belongs in
    G128, not the popcount decision.
  - A mixed-width sum (`a[0] + a[1] + b`, an 8-bit bus leaf) is not a
    popcount form and stays on the generic LUT adder path (25 LUTs,
    0 Carry4, identical on the base commit). Its values are wrong
    there (it computes `b - (a[0]+a[1])`, a pre-existing generic
    adder bug, identical on base); the G127 guard test pins routing
    only, not values. Fixing that adder is G128 scope.
  - A GPC-based tree could close the remaining 62-vs-53 gap
    (1.17x). Not attempted: the full/half-adder tree already meets
    the 1.2x stop condition, and GPCs change the compressor model.

## G130 status (this lane)

The 62 GB figure never reproduced from a repo-visible unit on the v2
path. Every Ibex unit the repo can build synths and packs in about
100 MB on v2. The blowup is on the zb fallback path, reached when v2
rejects an Ibex configuration: `--front=auto` falls back to zb, zb
has DSP inference OFF, and Ibex multiplies fall through to LUT cones
in a front end whose elaborator builds per-bit Expr trees (shared
subexpressions duplicated at every use site). Measured on the multdiv
module alone through zb: the wide_cone diagnostic fires for
`mac_res_signed_6`, then RSS grows about 1.4 GB/min (3.39 GB at 2:14,
5.37 GB at 3:40), reaching 62 GB in about 45 minutes. The full Ibex
through zb stack-overflows instead. The zb copies are frozen and must
not be edited, so the fix keeps Ibex units off the zb path by making
v2 accept the configurations it rejected. Two v2 gaps, both fixed
here; a third (RegFileLatch) is a residual.

- Gap 1, RegFileFPGA: v2 failed with "'..._en_latch' is a latch; a
  latch is only supported as a clock gate". The FPGA register file's
  memory is a LUT RAM whose WCLK pin carries the gated core clock;
  lower() built hard-cell inputs as data roots, followed the AND into
  the latch Read, and errored. Fix in
  `crates/helion-sv/src/v2/lower.rs`: `hard_clock_pins()` maps each
  hard cell's clock pin to its enable pins (LUT RAM WCLK to WE,
  RAMB18E1/RAMB36E1 CLKARDCLK to ENARDEN and CLKBWRCLK to ENBWREN,
  DSP48E1 CLK to none, its inference already passes the root clock),
  and the hard_ins build resolves a clock pin through `clock_shape`
  to the root clock and folds the gate enable into the enable pins
  (two-pass, so pin order does not matter). The fold is load-bearing:
  without it the cell would act on root edges the RTL gates off. For
  a single-port BRAM the gate folds into ENARDEN, the port master
  enable, which gates both the read and the write, so WEA stays the
  plain write enable. The fold reads the latch DATA (the enable
  level), not the latch output: exact for a synchronous enable
  (stable while clk is high, as in Ibex) and it does not capture an
  enable that toggles while clk is high.
- Gap 2, RV32BFull: v2 failed with "internal error: synthesis
  panicked" at `crates/helion-sv/src/v2/mem.rs:230`, indexing
  `lv.steps[0]` on an empty step list. Root cause: the RV32B ALU's
  bit-count partial array (`bitcnt_partial`, 32 words of 6 bits, 192
  bits total) is written whole in always_comb
  (`bitcnt_partial = '{default: '0};`), so the lvalue has no element
  step. Fix in `mem.rs`: an empty step list returns the existing
  RETRY (the memory is declined and built from flops/LUTs), the same
  path as the other unsupported write forms. The retry warning is
  quiet for this memory (192 bits is under MIN_BITS 1024).

Config sweep, ibex_simple_system through v2, 18 combos
(RV32M Fast/SingleCycle/Slow x RV32B None/Full x RegFile FF/FPGA/
Latch), logs ~/workspace/g130-v2cfg.log (before) and
~/workspace/g130-v2cfg3.log (after): 3 of 18 passed before the lane,
6 of 18 after the clock fix, 12 of 18 after both fixes. Passing
configs, LUTs/FFs: Fast/BNone/FF 6000/2196, Fast/BNone/FPGA
5305/1204, Fast/BFull/FF 8675/2202, Fast/BFull/FPGA 7962/1210,
SingleCycle/BNone/FF 6090/2195, SingleCycle/BNone/FPGA 5322/1203,
SingleCycle/BFull/FF 8751/2201, SingleCycle/BFull/FPGA 7988/1209,
Slow/BNone/FF 6291/2195, Slow/BNone/FPGA 5651/1203, Slow/BFull/FF
8993/2201, Slow/BFull/FPGA 8331/1209. All 6 RegFileLatch configs
still fail (residual below).

Pack evidence, ibex_obs_wrap through v2 synth plus
helion-xilinx7 pack (log ~/workspace/g130-pack.log): FF/BNone synth
11.5 s / 80 MB, pack 289 ms / 87 MB, packed 5980 LUTs / 2246 FFs /
107 carries / 1 DSP (matches tools/qor/baseline.json); FPGA/BNone
synth 11.3 s / 89 MB, pack 219 ms / 89 MB, packed 5270 / 1254 /
107 / 1 DSP; FF/RV32BFull synth 24.0 s / 132 MB, pack 421 ms /
134 MB, packed 8616 / 2252 / 147 / 1 DSP. Every fixed Ibex unit
packs in about 100 MB, far under the 8 GB target. The 62 GB was the
zb fallback, not the packer.

Tests: three new regression tests in
`crates/helion-sv/tests/v2_hard.rs`:
`g130_gated_clock_lutram_we_is_folded` (two RAM32M cells, WCLK is
the root clock, WE is a Lut6 AND of we and the gate enable,
init 0x8888_8888_8888_8888, no en_q net survives),
`g130_gated_clock_bram_en_is_folded` (RAMB18E1, CLKARDCLK is the
root clock, ENARDEN is the gate enable, WEA stays the plain write
enable), `g130_whole_memory_write_falls_back_to_flops` (no BlackBox
cell, helion-sim values din+1 exact for 0, 1, 5, 62, 63). The
behavioral (Verilator co-sim) guard for the gate fold is
`tools/svcheck/tests_hard/gated_lutram.sv` and `gated_bram.sv`,
added to the corpus; svcheck could not run on this VM (no
verilator 5.x installed, apt cannot fetch it), so that guard is
unrun here and must be run where verilator exists.

Residuals from this lane (not fixed here):
- RegFileLatch: all 6 configs still fail v2 with "line 7409: a
  latch must assign the whole signal" (v2/exec.rs:1769). The latch
  register file's always_latch blocks assign one element mem[i]
  (32 of 1024 bits) per block; v2 requires the whole signal.
  Fixing it needs latch-as-storage in the back end (the back end
  only supports latches as clock gates). Until it lands, the latch
  config still drops to the zb fallback and still blows up there.
- ibex_dummy_instr: "streaming operators are not supported (at
  '<<')" (prim_lfsr, line 25088). Affects SecureIbex /
  DummyInstructions configs; a separate v2 gap.
- The DSP-sharing gap is unchanged: the single-cycle Ibex uses 3
  DSPs where Vivado uses 1 for its ibex build.
- The zb front end still cannot synth Ibex-scale designs; the
  cluster-side confirmation of which Ibex configurations the
  309-design sweep runs, and a rerun of the failing ones on the
  fixed tip, is still owed by DeepSeek.

## G128 status

Logged causes (open, not fixed here; one cause at a time, in gap order):

- Enable-wrapped MAC: 291 LUTs against Vivado's ~80 for the same form
  (pinned by `cov_enable_wrapped_mac_8x8_maps_to_luts`, 291 LUTs / 14 Carry4 /
  16 HFFs / 0 DSP). Breakdown: one shared 8x8 product (64 LUTs, 14 Carry4)
  plus the per-bit bit-blast of the 16-bit add (172 LUTs, no Carry4: the
  if/else flattens to per-bit NBAs, so the add never reaches the Carry4
  ripple helper) plus the clear/enable muxes (53 LUTs). The decision is
  right (one shared product, 0 DSPs) and the values are correct (sim proves
  clear/hold/accumulate). Fix is whole-vector reconstruction that routes
  the add through Carry4. Not this lane.

### G128 progress: enable-wrapped MAC fixed (first cause)

Branch fm/qor-size-4.5-g128. The splice in step 1c of
`apply_ug901_dsp_pass` (`crates/helion-sv/src/ug901.rs`) now routes an
embedded whole-vector Add in an NBA through one shared Carry4 temp sum
(new `try_splice_add`, same single decision point as the multiply
splice): the temp is emitted once per unique add via
`emit_carry4_add_buses` and registered as a signal, so the per-bit NBAs
mux the sum bits instead of bit-blasting the add. The per-module splice
state (multiply cache/counter, add cache/counter, arena) is bundled in
`SpliceState` so the helpers stay under clippy's argument limit. Scope
is deliberately narrow: NBAs only, non-root Adds only, both operands
plain buses (Ident or low-anchored Range) with widths up to
RIPPLE_ADD_MAX and the wider operand at least as wide as the NBA lhs,
so every temp bit is driven. Root Adds keep their existing lowering and
assigns kept the multiply splice only, so the assigns loop's ripple
paths were untouched. That assign-side exclusion was the second cause
below.

Before/after, all 0 DSP:

- Enable-wrapped MAC (`cov_enable_wrapped_mac_8x8_maps_to_luts`,
  `g126_mux_wrapped_mac_8x8_maps_to_luts`): 291 LUTs / 14 Carry4 /
  16 HFFs to 96 LUTs / 18 Carry4 / 16 HFFs. Breakdown now: one shared
  8x8 product (64 LUTs, 14 Carry4) plus the Carry4 add (16 XOR LUTs,
  4 Carry4) plus the clear/enable muxes (16 LUTs, one per bit). 96
  against Vivado's ~80 is 1.2x, at the stop. Sim values exact
  (`cov_enable_wrapped_mac_sim_values`).
- Plain registered add behind an enable, same cause without the
  multiply (`g128_addreg_enable_add_through_carry4`): 214 LUTs /
  0 Carry4 / 16 HFFs to 32 LUTs / 4 Carry4 / 16 HFFs, sim values exact.

Deliberately unchanged, pinned as the next G128 causes:

- Root Add in an NBA (`g128_root_add_nba_unchanged`): plain
  `p <= x + y` stays 129 LUTs / 0 Carry4 against 16 LUTs plus 4 Carry4
  through the ripple path. Fixed by the third cause below; the
  measured count was 32 LUTs, not 16, because the generic reg loop
  added one BUF LUT per FF D bit (see the third-cause section).
  The fifth cause below folds those BUFs away, so the form is
  16 LUTs now.
- The remaining 16 LUTs on the MAC form are the per-bit clear/enable
  muxes, which Vivado folds into the FFs' CE/SR pins. Folding them is
  the next cause after the pin above.
- Wire+register BUF LUTs: the generic reg loop emits one LUT6 per FF
  D bit even for a plain wire (6 BUFs on the G127 wire+register form,
  16 on the plain root-add form). Folding those is the cause after
  the MAC muxes. Fixed by the fifth cause below.

Guards: full helion-sv 457 passed, 0 failed across 22 targets (lib
312/0, baseline 454/0 with lib 309/0); full helion-vhdl 62/0. Clippy
lib: no new warnings (too_many_arguments count 17 to 14; the refactor
also fixes the pre-existing `try_splice_mul` 8/7 warning). svcheck and
x7v still blocked on this VM (no verilator 5.x, no prjxray DB), same as
the coverage lane; helion-sim value checks cover the changed forms.

### G128 progress: assign-side embedded add fixed (second cause)

Branch fm/qor-size-4.5-g128-2. The step-1c splice in
`apply_ug901_dsp_pass` now enables the add splice for assigns too
(one flag flip, `false` to `true` in the assigns loop): a non-root
whole-vector Add in an assign RHS is replaced by an Ident of the same
shared Carry4 temp sum. The splice already skips the root node, so a
root Add in an assign keeps its existing lowering (whole-RHS forms
absorbed in step 1, plain root adds through the ripple paths) and no
other assign path changes. The mux then selects the sum bits instead
of bit-blasting the add.

Before/after, all 0 DSP:

- Assign-side embedded add (`g128_assign_mux_add_through_carry4`,
  was `g128_assign_mux_add_unchanged`): `assign out = sel ? (x + y)
  : z` goes 82 LUTs / 0 Carry4 to 32 LUTs / 4 Carry4, exactly the
  ideal (16 XOR LUTs plus 4 Carry4 for the add, 16 LUTs for the mux).
  Vivado's count for this exact form was never recorded; 32 is the
  structural ideal, so no ratio is claimed.

Value proof, split across the two paths helion-sim can observe
(`g128_assign_mux_add_sim_values`, 6 cases): the shared temp sum
`u_add_1` samples exact (x+y mod 2^16) through the compiled
schedule, and `out` samples exact for the sel=0 arm (z through the
mux). The sel=1 arm of `out` is NOT asserted: the legacy sampler
(`pin_net_value` in crates/helion-sim/src/lib.rs) returns false for
any net driven by a Carry4 O pin (`net_lut_o` only tracks Lut6 O
pins), so a LUT downstream of a Carry4 reads 0 there. Pre-existing
helion-sim gap, verified identical on the base commit (the
bit-blasted arm read 0 there too); the netlist is verified by wiring
(mux I0=sel, I1=u_add_1 bit, I2=z bit, correct 0xD8 mux init;
Carry4 DI/S/O/CO3 wiring) plus the temp and sel=0 samples. Fixing
the sampler is out of this lane (helion-sv inference/lowering only)
and is recorded as a residual below.

Guards: full helion-sv 458 passed, 0 failed across 22 targets (lib
313/0, baseline 457/0 with lib 312/0); full helion-vhdl 62/0. svcheck
and x7v still blocked on this VM (no verilator 5.x, no prjxray DB),
same as the coverage lane.

### G128 progress: root Add in an NBA fixed (third cause)

Branch fm/qor-size-4.5-g128-3. The step-1c NBA loop in
`apply_ug901_dsp_pass` now routes a root Add in a whole-bus NBA
through the same shared Carry4 temp sum (`try_splice_add`) after
`splice_small_muls` returns: the NBA loop has no ripple path, so the
root Add used to bit-blast there (129 LUTs for a plain `p <= x + y`).
Scope is deliberately narrow: whole-bus NBAs only (`bit.is_none()`);
per-bit NBAs keep their existing lowering, since a full temp sum for
one bit would cost more than the bit-blast. Assigns are untouched:
root Adds there already have the ripple path.

Guard, new with this cause: a root Add with a multiply-register
operand is NOT spliced. Step 3 folds such an Add into a DSP48E1
accumulate (MREG/PREG), and splicing it would strand that fold and
pay a Carry4 add instead. The guard set is computed before 1c, after
step 1 absorption, with the same detection step 3 uses (the NBA's
peeled core, via `peel_sync_reset_or_en`, is a bare multiply pair
via `extract_mul_pair`, and `use_dsp` is not No/Logic). It is a
superset of step 3's set, since 1c can only remove mul cores by
splicing, never add one. A Range of a multiply register needs no
guard (step 3 only matches an exact Ident), and a small multiply
absorbed in step 1 as LUTs is not in the set, so its accumulate Add
still gets spliced. Guard evidence: `g126_reg_mac_16x16_stays_dsp`
still reports 1 DSP in the full suite.

Before/after, all 0 DSP:

- Plain registered add (`g128_root_add_nba_through_carry4`, was
  `g128_root_add_nba_unchanged`): `p <= x + y` goes 129 LUTs /
  0 Carry4 / 16 HFFs to 32 LUTs / 4 Carry4 / 16 HFFs. Breakdown,
  verified by LUT-init count: 16 XOR LUTs (init 0x6666...) plus
  4 Carry4 for the add, and 16 BUF LUTs (init 0xAAAA...) on the FF
  D inputs. Those 16 BUFs are the generic reg loop, which emits one
  LUT6 per D bit even for a plain wire; they are the wire+register
  cause, not this lane. The "16 LUTs plus 4 Carry4" in the earlier
  pin was the structural ideal for the add alone, excluding the
  reg-loop BUFs; the measured total is 32. Vivado's count for this
  exact form was never recorded, so no ratio is claimed.

Value proof, full, no sampler split (`g128_root_add_nba_sim_values`,
5 cases): the shared temp sum `u_add_1` samples exact (x+y mod
2^16) through the compiled schedule, and the registered output `p`
samples exact on the same cases, including the wraps (0xffff + 1
= 0, 0x8000 + 0x8000 = 0). The legacy-sampler gap from the second
cause does not bite here: `p` is a registered output, observed
through the compiled schedule, not a combinational LUT downstream
of a Carry4.

Guards: full helion-sv 459 passed, 0 failed across 22 targets (lib
314/0, baseline 458/0 with lib 313/0); full helion-vhdl 62/0.
Clippy lib: 664 warnings, 0 errors, identical to the base run
(warning text identical, `too_many_arguments` count 16 in both).
`cargo fmt --check`: 6638 diffs, exactly the baseline count. svcheck
and x7v still blocked on this VM (no verilator 5.x, no prjxray DB),
same as the coverage lane.

### G128 progress: clear/enable muxes folded into FF CE/SR pins (fourth cause)

Branch fm/qor-size-4.5-g128-4. The generic reg loop in
`synth_rtl_inner` now matches a register bit whose D cone is a
clear/enable mux over the bit's own Q (`sr ? v : (ce ? data : q)`,
`ce ? data : q`, or `sr ? v : data`) and emits the FF with D = data
and the mux on the SR/CE pins, spending no LUT on the mux at all.
The matcher (`match_ff_control`, with `expr_mux` splitting the exact
`Or(And(c, t), And(Not(c), f))` expansion `rexpr_to_bit` builds for a
Mux, identified by pointer equality on the shared condition) only
folds when the conditions and the data arm are plain nets and the
hold arm is exactly the bit's own Q net; anything else (a computed
condition, a computed data arm, an inverted polarity, a hold arm
that is not the bit itself) falls back to the LUT, so the fold cannot
change a cone it does not understand. The SR arm loads the constant
reset value through the SRVAL attr (set only when the value is 1;
absent means 0). This is the lowering Vivado does: the muxes move
into the FDRE CE/SR pins, SR has priority over CE, and the packer,
placer, router, emitter, and helion-sim already model CE/SR on Hff,
so no back-end work was needed.

Before/after, all 0 DSP:

- Enable-wrapped MAC
  (`cov_enable_wrapped_mac_8x8_maps_to_luts` and
  `g126_mux_wrapped_mac_8x8_maps_to_luts`, both re-pinned): 96 LUTs
  / 18 Carry4 / 16 HFFs to 80 LUTs / 18 Carry4 / 16 HFFs. Breakdown:
  one shared 8x8 product (64 LUTs, 14 Carry4) plus the Carry4 add
  (16 XOR LUTs, 4 Carry4), and no mux LUTs. 80 against Vivado's
  ~80 is at parity. Wiring proof (`g128_mac_mux_folded_to_ce_sr`):
  every FF has D = `u_add_1_k`, CE = en, SR = clear, CLK = clk, no
  SRVAL, and no LUT in the design takes clear or en as an input.
- Plain registered add behind an enable
  (`g128_addreg_enable_add_through_carry4`, re-pinned): 32 LUTs /
  4 Carry4 / 16 HFFs to 16 LUTs / 4 Carry4 / 16 HFFs (16 XOR LUTs,
  no mux LUTs).

Two more matcher arms are pinned by new tests with counts, pin
wiring, and sim values: reset-to-1 (`g128_set_reset_to_one_folds_srval`,
`if (set) c <= 16'hffff; else if (en) c <= c + x`, 16 LUTs / 4
Carry4, SR = set with SRVAL = 1, CE = en) and reset-only
(`g128_reset_only_add_folds_sr`, `if (clear) c <= 0; else c <= c + x`,
16 LUTs / 4 Carry4, SR = clear, no CE).

Value proof, full, no sampler split: the MAC sim test
(`cov_enable_wrapped_mac_sim_values`, 7 cases) still passes
unchanged with the folded FFs (clear loads 0, enable accumulates,
hold keeps, 65025 wraps exact), as do the addreg sim values
(5 cases, en-gated accumulation with wrap) and the two new tests'
sim values (set-to-1: set loads 0xffff even with en high, then
0xffff + 1 = 0; reset-only: clear loads 0, else accumulates).
The legacy-sampler gap from the second cause does not bite here:
every asserted output is a registered output observed through the
compiled schedule, which models CE/SR exactly as the folded
netlist needs (SR priority, SRVAL load, CE hold).

Deliberately unchanged: the multiply and add lowering are untouched,
and the third cause's DSP guard is untouched:
`g126_reg_mac_16x16_stays_dsp` still reports 1 DSP in the full
suite. The fold fires only in the generic reg loop, after the
wide-cone path, so wide cones keep their existing lowering. The
full lib suite is green with no other test's counts moving, so the
fold's blast radius is exactly the mux-wrapped register forms.

Guards: full helion-sv 462 passed, 0 failed across 22 targets (lib
317/0, baseline 459/0 with lib 314/0, plus the 3 new tests); full
helion-vhdl 62/0. Clippy lib: 664 warnings, 0 errors, identical to
the base run (count and warning text). `cargo fmt --check`: 1111
diff hunks, exactly the baseline count; the three hunks whose
bodies differ from baseline are the pre-existing long asserts in
the re-pinned tests, reshaped only because the counted values
changed (96 to 80, 32 to 16). svcheck and x7v still blocked on
this VM (no verilator 5.x, no prjxray DB), same as the coverage
lane.

### G128 progress: plain-wire D connects straight to the FF (fifth cause)

Branch fm/qor-size-4.5-g128-5. The generic reg loop in
`synth_rtl_inner` now checks the D cone's AIG right after it is
built: a cone with one PI, no ANDs, and the PI itself as the
output is a plain wire, so the FF D connects straight to that net
through the existing `emit_mapped_ff` helper and no LUT is emitted
for the bit at all. Scope is deliberately narrow: only the
un-inverted identity folds. An inverted single wire still needs
its NOT LUT (pinned by `g128_inverted_wire_reg_keeps_not_lut`,
6 LUTs), and anything wider keeps the existing AIG path. The
check sits after the CE/SR fold, which takes precedence for mux
cones, and before the wide-cone path, which a one-PI cone never
reaches. No back-end work was needed: the FF D pin already takes
any net, and helion-sim already models a wire-fed FF.

Before/after, all 0 DSP:

- Plain registered add (`g128_root_add_nba_through_carry4`,
  re-pinned): 32 LUTs / 4 Carry4 / 16 HFFs to 16 LUTs / 4 Carry4 /
  16 HFFs. The 16 XOR LUTs for the add remain; the 16 BUF LUTs
  (init 0xAAAA, O = `d{k}`, I = `u_add_1_k`) are gone. 16 is the
  structural ideal for this form.
- Wire+register popcount (`g127_hpopcount_style_wire_reg_maps_to_lut_tree`,
  re-pinned): 68 LUTs / 0 Carry4 / 6 HFFs to 62 LUTs / 0 Carry4 /
  6 HFFs. The 62-LUT tree remains; the 6 reg BUFs are gone.
- Plain wire register (`g128_plain_wire_reg_costs_no_lut`, new):
  `q <= d` is 0 LUTs / 0 Carry4 / 6 HFFs, down from 6 LUTs.
  Wiring proof: every FF D is the input bit straight, and no LUT
  cell exists in the design at all.

Value proof, full, no sampler split: the add sim values
(`g128_root_add_nba_sim_values`, 5 cases including wraps) still
pass unchanged, as do the new wire-register sim values
(`g128_plain_wire_reg_sim_values`, 5 cases). The legacy-sampler
gap from the second cause does not bite here: every asserted
output is a registered output observed through the compiled
schedule.

Deliberately unchanged: the multiply, add, and CE/SR-fold lowering
are untouched, and the third cause's DSP guard is untouched:
`g126_reg_mac_16x16_stays_dsp` still reports 1 DSP in the full
suite. The only other test whose counts moved is
`inverter_and_buffer_and_zero_differ`, re-pinned to the new
behaviour: a buffer D now has no LUT (`lut_init_of` returns
"no lut"), while the inverter (0x5555) and zero (0) keep their
distinct LUT inits. No other test's counts moved, so the fold's
blast radius is exactly the plain-wire register forms.

Guards: full helion-sv 465 passed, 0 failed across 22 targets (lib
320/0, baseline 462/0 with lib 317/0, plus the 3 new tests); full
helion-vhdl 62/0. Clippy lib: 664 warnings, 0 errors, identical to
the base run (count and warning text, verified by stash
comparison). `cargo fmt --check`: 1111 diff hunks, exactly the
baseline count; the added production code is fmt-clean and the new
tests are written in rustfmt form, so no new hunk is mine. svcheck
and x7v still blocked on this VM (no verilator 5.x, no prjxray DB),
same as the coverage lane.

## Residuals (pre-existing, not changed by this lane)

- A wide `a*b-c` still goes to `emit_mac27`, which wires P = A*B and
  drops the subtraction (`accum_c` only matches Add). Pinned by
  `cov_large_sub_16x16_stays_dsp` (routing only, values deliberately
  not asserted). Fixing the wide sub is G128 scope.
- A `c - a*b` form (product as subtrahend) is not matched by the
  whole-RHS matcher; the splice still lowers its multiply, and the
  surrounding Sub bit-blasts. Correct, just not Carry4-fast.
- In a capped module, embedded (mux-wrapped) multiplies are not
  spliced, so they keep the DSP path there; only whole-RHS forms lower
  to LUTs in the cap path.
- `use_dsp = "no"` / `"logic"` on a MAC, sub, or sum of products is
  still ignored by the main NBA loop (`emit_mac27` has no mode check
  there); the explicit-attribute path only lowers a bare multiply.
  Pre-existing, out of scope.
- A combinational `assign p = a * b + c` is no longer dropped: the
  flatten-cap exemption now covers whole-RHS multiply forms, so it
  reaches the DSP pass. (This closes the G126 pre-existing finding
  that it was dropped.)
- A mux-wrapped (clear/enable) MAC no longer infers 16 DSPs and no
  longer drops the mux conditions: the splice lowers the one shared
  small multiply to LUTs and keeps the muxes. (This closes the G126
  pre-existing finding.)
- helion-sim cannot simulate a DSP multiply whose operands are
  whole-bus nets: its Mul model reads operand bits `a_0`, `a_1`, ...
  but `emit_mac27` connects the whole bus `a`, so the bus reads as
  one bit. That is why the DSP-path sim value tests were not kept.
- helion-sim's legacy sampler cannot observe a LUT downstream of a
  Carry4: `pin_net_value` returns false for any net driven by a
  Carry4 O pin (`net_lut_o` only tracks Lut6 O pins), so the mux
  output of a Carry4-fed add reads 0 even though the compiled
  schedule evaluates the same nets correctly (the temp sum samples
  exact there). Found by the G128 second cause; verified identical
  on the base commit. Fixing the sampler is helion-sim scope, not
  this lane.

## CPUs status (this lane, Nov 28, 2026)

Branch fm/qor-size-4.5-cpus, base 782e052f. No code change landed in
this pass: the two largest apparent causes both turned out not to be
causes (see below), and the remaining gap is diffuse. The measurement,
the two exonerations, and the next causes are recorded here so the next
lane does not redo them.

Re-pinned on this tip (probe: `crates/helion-xilinx7/tests/cpus_probe.rs`,
TEMP, deleted; logs `~/workspace/cpus-probe-pico.log` and
`~/workspace/cpus-probe-ibex.log`):

- PicoRV32: 1464 LUTs / 516 FFs / 74 Carry4 / 0 DSP / 11 LUTRAM,
  depth 6. Identical to the Nov 25 baseline. 1.67x Vivado's 877 (raw;
  run.py lut_ratio 1.64 after the 26 route-throughs).
- Ibex: 5980 packed LUTs (synth 5981) / 2246 FFs / 107 Carry4 / 1 DSP /
  0 LUTRAM, depth 20. Identical to the Nov 25 baseline. 1.69x Vivado's
  3532 (raw; run.py lut_ratio 1.62 after the 251 route-throughs).
- 8 GB pack target HOLDS with huge margin: Ibex packs at 86 MB peak RSS
  (probe run; synth 12.3 s, pack 0.3 s). No Ibex unit is near 8 GB on
  this tip.

Method note: the probe must call `v2::dag::set_carry_arith(true)`
(matching `xdc_flow.rs` synth_v2); without it PicoRV32 measures 2748
LUTs / 0 carry, which is wrong. Ibex needs `HELION_DEFINES=VERILATOR`;
PicoRV32 needs none.

Attribution correction: the earlier first-terminal-sorted attribution
inflated the regfile share (it assigned every shared LUT to its
alphabetically-first terminal). The rerun counts LUTs under EVERY
terminal they reach and adds per-bit cones. Ibex: 3488 multi-terminal
LUTs, 64 dead. Each regfile FF bit's D cone is about 1575-1635 LUTs
(union 2714): the write data depends on the whole datapath cloud (read
muxes, ALU, write mux), so per-terminal numbers are cones, not
partitions.

Apparent cause 1, EXONERATED: carry-chain S buffer LUTs.

- Measured: Pico S inputs BUF=30, NOT=60, CONST=2, real-LUT=196;
  Ibex S inputs BUF=251, NOT=33, CONST=2, real-LUT=134. DI: Pico from
  LUT=63, direct=225; Ibex from LUT=223, direct=197.
- Micro-test (TEMP, deleted): a 32-bit incrementer synths to 32 LUTs
  (31 BUF + 1 NOT) plus 8 Carry4. The writer in `v2/lower.rs` always
  emits a LUT for each Carry4 S input, even when S is a plain wire or a
  constant.
- NOT a ratio cause: run.py already subtracts these as `lut_rt` (Pico
  26, Ibex 251 in baseline.json), so removing them would not move
  lut_ratio (1.64 Pico, 1.62 Ibex). It would move the raw ratio only
  (Ibex 1.69x to 1.62x, Pico 1.67x to 1.63x).
- Removal is BLOCKED in this lane anyway: `pack.rs`
  `fracture_adder_luts` hard-requires every adder carry S net to be
  driven by a LUT (it fractures the S LUT into a dual O5/O6 LUT:
  propagate in O6, generate in O5) and returns an error otherwise
  (`pack: carry {} S{} net ... is not driven by a LUT`). And `pack.rs`
  `prepare_prim_carries` states the silicon model: S is fed only by
  its letter's LUT O6. A direct FF-Q-to-S connection would need
  packer, placer, router, and bitgen support for non-LUT-driven carry
  S: DeepSeek's territory, out of this lane's scope. Do not attempt
  the removal without that support in place.
- The NOT S LUTs (60 Pico, 33 Ibex) cannot be removed either: a
  Carry4 S input has no inversion, and the propagate bit genuinely
  needs the complement (incrementer bit 0: S0 = ~q0).

Apparent cause 2, EXONERATED: the Ibex regfile read mux.

- First-terminal attribution said 1208 LUTs reach the regfile flops.
  That figure is sorting bias (see above): shared datapath LUTs were
  assigned to the alphabetically-first regfile terminal.
- Micro-test (TEMP, deleted): a clean 32:1 mux, 32 bits, two read
  ports, synths to exactly 704 LUTs (11 per bit-port: 8 + 2 + 1), and
  with x0-zero plus write-bypass to 712 LUTs. The mapper finds the 4:1
  cuts; the mux is at structural LUT6 cost. The repeated init
  0x084c2a6e195d3b7f (x441) is the 4:1 mux level of the read mux (two
  instruction bits plus four reg bits).
- Consequence for MUXF: a 32:1 mux with MUXF7/F8 costs 9 LUTs per
  bit-port instead of 11, so MUXF mapping would save only about 2
  LUTs per bit-port (about 128 LUTs on Ibex, about 2 percent), not
  about 500. MUXF is a small follow-up, not the big cause.

What remains (next causes, in order):

1. The diffuse logic-optimization gap. After the two exonerations,
   no single structure accounts for the remaining gap (Ibex effective
   5729 vs Vivado 3532; Pico effective 1438 vs 877). The datapath is
   one shared cloud; the mapper produces correct but unoptimized
   logic against Vivado's rewriting. The lever is RESEARCH rank 3,
   the ABC-as-subprocess experiment (oss-cad-suite ships ABC's aig*
   tools; no yosys on this VM). That is a dedicated lane with cluster
   validation, not a one-cause fix.
2. MUXF mapping (packer), worth about 128 LUTs on Ibex per the
   micro-test. Small; follow the ABC lane.
3. 81 Ibex LUTs with init 0 (constant-0 functions) and the Pico
   operand-mux cones (reg_op1 252, reg_next_pc 161, alu_out_q 161,
   reg_out 161, all cones with heavy sharing) are unexamined; they are
   small next probes, not known causes.

Guards: no source changed in this pass (probe files were TEMP and
deleted), so the tip carries the 782e052f baselines: full helion-sv
465/0 across 22 targets (lib 320/0), helion-vhdl 62/0. svcheck and x7v
still blocked on this VM (no verilator 5.x, no prjxray DB). Probe logs:
`~/workspace/cpus-probe-pico.log`, `~/workspace/cpus-probe-ibex.log`,
`~/workspace/cpus-mux-probe.log` (3 micro-tests passed).

## Native area-flow mapper status (this lane, Nov 28, 2026)

Branch `fm/qor-size-4.5-mapper`, base 213efbf1. Implements RESEARCH
rank 3 follow-up: borrow the ABC area-flow cover plus area recovery
natively in the v2 mapper (`crates/helion-sv/src/v2/lower.rs`), no ABC
port. The ABC experiment proved the mechanism (the mapper enumerated
priority cuts but `emit` always took `cuts[0]`, the depth-optimal cut)
and is the reference for the table below; its full numbers are on
`fm/qor-size-4.5-abc`.

What was built:

- Diverse cut set. Each node keeps all 24 depth-sorted cuts plus the
  8 cheapest area-flow cuts of the same candidate set (32 total).
  Sorting purely by depth dropped the deep-but-cheap cuts, so designs
  whose win is sharing a subfunction across cones could never move.
  Candidate generation still runs on the depth-only lists only, so
  the enumeration is exactly the old mapper's and the baseline cover
  is reproducible; the flow cuts are for selection only.
- Two flows per node. `flow` is the old depth-priced flow (the
  depth-optimal cut's flow over its fanouts), which downstream
  candidate generation prices with, so the enumeration never drifts.
  `aflow` is the ABC area-flow recursion (cheapest merged cut's area
  flow over its fanouts), which the cover choice compares.
- Level-capped cover choice. Each node emits the lowest-area-flow cut
  whose worst-case level fits its baseline level plus
  `AREA_LEVEL_SLACK` (0, shipped). The baseline level `level0[i]` is
  the depth-optimal cover's level for the node, from the baseline
  cut's leaves, so the baseline cover is always reachable and the cap
  bounds the emitted cover depth by the baseline depth plus slack.
  A deeper cut is only taken when its flow is at most 0.8x the best
  cut at the shallowest level (`FLOW_WORTH_IT`).
- Area recovery. After the flow cover, a top-down pass (every user
  before its leaves, so reference counts are final when a node is
  visited) re-selects each node's cut by EXACT area: the LUT delta
  of switching cuts, counted from reference counts (a new leaf's cone
  adds only LUTs nothing else references; an old leaf's cone drops
  only LUTs that lose their last reference). It repeats until a full
  pass changes nothing (at most 3 passes). The pass never leaves the
  cover worse than the old mapper's depth-optimal cover: if the
  recovered cover has more LUTs or a deeper max depth than that
  baseline, the whole pass reverts to the baseline.

Per-design packed LUTs, before (Helion baseline on 213efbf1) to after,
with cover depth (all depths exactly at baseline) and the ABC
experiment's numbers for reference. Counts are the 7-series flow
(`xdc_flow::synth` v2 plus `pack::pack`); `depth_cover` is the true
emitted LUT levels.

| design | Helion before | Helion after | depth | ABC full | ABC map-only | Vivado |
| --- | --- | --- | --- | --- | --- | --- |
| h_rot_mm | 1489 | 1301 | 4 | 1266 | 1562 | 199 |
| carry_add_sub_cmp | 181 | 165 | 3 | 140 | 207 | 44 |
| zedboard_mmcm | 155 | 155 | 3 | 280* | 280* | 46 |
| h_hamming | 210 | 210 | 3 | 170 | 178 | 63 |
| h_iir_biquad | 176 | 176 | 1 | 115 | 115 | 53 |
| dsp_wide_regs | 1191 | 1191 | 1 | 272 | 272 | 367 |
| h_popcount | 174 | 174 | 2 | 99 | 100 | 60 |
| serv_aligner | 98 | 98 | 1 | 21 | 21 | 35 |
| dsp_comb | 92 | 92 | 2 | 14 | 14 | 33 |
| h_mask_gen | 345 | 345 | 4 | 355 | 373 | 137 |
| pico | 1464 | 1452 | 6 | 859 | 1041 | 877 |
| ibex | 5980 | 5677 | 18 | 4080 | 4634 | 3532 |

* zedboard_mmcm ABC 280 is the carry-loss artifact recorded in the ABC
lane. Vivado 199 for h_rot_mm is as recorded in the ABC table; it is
an outlier against every other design's ratio and is not verified
here.

What moved and why:

- h_rot_mm 1489 to 1301 (-188, -12.6 percent): the barrel rotate
  amount fans out to every result bit, so the cover choice decides
  whether the amount logic is shared or duplicated. Now beats ABC
  map-only (1562) and is close to ABC full (1266).
- carry_add_sub_cmp 181 to 165 (-16): the flow cover plus recovery
  shares the add/sub/compare subcones.
- Ibex 5980 to 5677 (-303, -5.1 percent): 5980 to 5785 from the
  flow cover plus one recovery pass, then to 5677 from iterating the
  recovery to convergence. Still 1.61x Vivado (3532); the 1.2x target
  is NOT met.
- PicoRV32 1464 to 1452 (-12, -0.8 percent): barely moves. Still
  1.66x Vivado (877); the parity target is NOT met.
- The other eight designs do not move. dsp_wide_regs, serv_aligner,
  and dsp_comb are NOT mapper gaps at all (see the AIGER correction
  below); h_hamming, h_iir_biquad, h_popcount, zedboard_mmcm, and
  h_mask_gen are already at their cover optimum for this cut set
  (h_mask_gen was 367 under the flow cover alone and recovery
  restored it to 345).

Measurements that shaped the design (probe logs below):

- Flow cover alone is not enough and is sometimes worse than
  baseline: with the level cap at slack 0 it gave pico 1487 (+23),
  ibex 6007 (+26), mask_gen 366 (+21). Area flow double-counts
  shared cones, so it is a guide, not a decider; the recovery pass
  is what fixes those regressions and finds the gains.
- Slack 0 then 1, both measured. With the cap enforced on CURRENT
  cover levels, slack 1 blew depth up (ibex cover 18 to 23, pico 6
  to 10) because a leaf re-selected deeper after its parent pushes
  the parent above its cap; the guard reverted the whole pass to
  baseline. The cap is now enforced on WORST-CASE levels (a leaf's
  baseline level plus slack), which is order-independent: with that
  fix, slack 1 gives byte-identical results to slack 0 on all 12
  designs, depths at baseline, so the extra slack admits no cut the
  recovery can use. Shipped slack is 0.
- 32 depth cuts (instead of 24) were tried and REJECTED: pico -45
  and ibex -78 more, but depth regressed on mmcm (cover 3 to 4),
  pico (cover 6 to 7), and ibex map depth (20 to 21), and the larger
  set drifts the baseline the guard compares against. Kept at 24.
- Iterating the recovery to convergence (at most 3 passes) gained
  ibex -108 (5785 to 5677), rot_mm -14, pico -1.

CORRECTION to the ABC experiment table (found by this lane, verified
in code): `emit_aiger_ascii` (`crates/helion-lib/src/sby.rs`, via
`FormalSystem::from_design`) emits one AIGER output per PORT looked
up by port name, so multi-bit vector outputs collapse to one bit or
const 0, and logic feeding hard-cell inputs (DSP/BRAM/LUTRAM) is dead
in the model and swept by ABC. In `~/workspace/abc-exp/aag/*.aag`:
dsp_comb 13 outputs, 10 const 0, 1 const 1, 2 real; pico 34 outputs,
28 const 0, 6 real; serv_aligner 4 outputs all real but each is one
bit of a 32-bit vector. Consequence: the ABC numbers for dsp_comb
(14), dsp_wide_regs (272), and serv_aligner (21) are FRAGMENTS, not
full-design counts, and are NOT comparable to Helion's full-design
counts; do not cite them as mapper gaps. The pico (859) and ibex
(4080) rows are mostly trustworthy (latch cones dominate and are
per-bit accurate), but their output-port cones and DSP-input cones
are still dropped, so ABC's map-only figures (1041, 4634) undercount
the full design too. The AIGER emission needs a bit-accurate fix (or
an ABC re-run on a correct model) in a follow-up lane, and the ABC
STATUS record needs the same correction.

Tests pinned (`crates/helion-sv/tests/v2_xilinx_mapping.rs`): Ibex
(v2 front end 6,371 LUTs, was 6,671; depth 20; flow counts 5,678,
was 5,981), PicoRV32 (v2 front end 2,257 LUTs; depth 6; flow counts
1,452, was 1,464), h_rot_mm (1,301 LUTs, was 1,489; depth 4), and a
shared-cone design (at most 24 LUTs, with a helion-sim value check on
four input triples). Note the v2 front end and the 7-series flow count
differently (Ibex 6,371 vs 5,678; Pico 2,257 vs 1,452): the flow
applies further passes after the front end. Both moved down with this
lane; the pins use the front-end numbers because that is what the
test measures.

Guards: full helion-sv 468/0 across 22 targets (lib 320/0; baseline
465/0 plus the 3 new tests), helion-vhdl 62/0, on the final committed
tree. Log paths: `~/workspace/mapper-full-sv.log`,
`~/workspace/mapper-full-vhdl.log`. Probe logs (final run):
`~/workspace/mapper-probe-final.log` (slack 0, 24 cuts, iterated
recovery); earlier runs `~/workspace/mapper-probe-level0*.log`,
`~/workspace/mapper-probe-rec*.log`, `~/workspace/mapper-probe-cut32.log`.
svcheck and x7v still blocked on this VM (no verilator 5.x, no
prjxray DB). Probe files were TEMP and deleted before committing.

Residuals:

- CPU targets NOT met: PicoRV32 1,452 vs Vivado 877 (parity wanted),
  Ibex 5,677 vs Vivado 3,532 (1.61x; 1.2x wanted). The mapper cover
  plus recovery captures the sharing inside the current AIG; the
  remaining gap is in the AIG structure itself (resynthesis: the
  `rewrite_aig_4cut` / `fraig_sat_sweep` helpers in helion-ir are
  test-only today and were NOT wired in here) and in front-end
  recognition (barrel-shifter recognition, G127 port to v2, VHDL
  carry inference, S-LUT pass-through), which are separate lanes.
- The AIGER bit-accuracy fix and ABC re-run (see the correction
  above) is a follow-up lane; until then, do not reuse the three
  fragment rows as mapper gaps.
- The recovery is a single greedy top-down pass (iterated to
  convergence); a second, bottom-up pass or a different cut order
  might find more, but was not measured.

## AIGER bit-accuracy fix and ABC re-run (this lane, Nov 28, 2026)

Branch fm/qor-size-4.5-aiger, base 213efbf1. Measurement-correctness
lane only: no v2 mapper, inference, lowering, packer, timing, place,
or route code changed; helion-ultrascale untouched. The mapper lane
(fm/qor-size-4.5-mapper, daac81b8) found that the ABC experiment's
AIGER emission was not bit-accurate; this lane fixes the emission and
re-runs the experiment. The old ABC table lives on
fm/qor-size-4.5-abc (b7eb644c); every number in it is withdrawn below.

### Root cause (proven, not inferred)

`emit_aiger_ascii` in crates/helion-lib/src/sby.rs builds a
FormalSystem via `FormalSystem::from_design`, which emitted one
AIGER output per PORT looked up by the port's bare name. Two defects:

1. Carry4 chain deadlock. The v2 front end emits Carry4 cells with
   pins S0..S3, DI0..DI3, O0..O3, CI, and a SINGLE `CO` pin for the
   chain carry-out (the final carry, i.e. CO[3]; see
   crates/helion-sv/src/v2/lower.rs, `d.connect(&format!
   ("cc{ci}_co{g}"), &cell, "CO")`). But `from_design` only looked
   up CO pins as `CO[0..3]` / `CO0..CO3`, so the carry net was never
   published into net_to_node. The next cell in the chain saw its CI
   net as comb-driven and waited forever in the fixpoint loop. Every
   LUT past the first four adder bits dropped out of the model, and
   Hff D nets fed by those dead cones became phantom PIs. Proven by
   a TEMP dump probe on the pico synth design: the raw emit gave
   header `aag 10409 189 516 1 9704 0 0`, identical to the old
   pico.aag except outputs; adding the 33 observed-output ports
   reproduced the old file's output literals exactly, including the
   28 const 0s.
2. Vector ports collapsed to one bit. A multi-bit output port
   resolved to a single net (or const 0), and the 8 IobOut cells of
   the pico `led` port all share the PAD net `led`, so the bare
   output resolved to one bit's cone (led_7, last insert wins).
   Also found while reading the code: chain-head CYINIT is a cell
   ATTRIBUTE in v2 (lower.rs sets "CYINIT" to "1"/"0" on g==0 cells),
   not a pin, but `from_design` only looked for a CI/CYINIT PIN, so
   CYINIT=1 chains modeled cin=0 (wrong function, same LUT count).
   And per-bit input PIs were created lazily in evaluation order,
   plus one dead bare PI per vector port.

Old-model inventory (parsed from ~/workspace/abc-exp/aag/*.aag):
pico 34 outs, 6 real, 28 const 0 (wrdata_4..31); dsp_comb 13 outs,
2 real, 11 const; dsp_wide_regs 8 outs, 6 real, 2 const; ibex 37
outs, 35 real, 2 const; serv_aligner 4 outs, all real but each one
bit of a vector. The old ABC numbers were computed on models
missing about 30 percent of pico's combinational logic (2961 of
12665 ANDs) and about 39 percent of ibex's (23806 of 61000 ANDs),
with most of the datapath replaced by free inputs (pico 189 inputs
in the old model vs 70 in the fixed one; ibex 808 vs 45).

### The fix (crates/helion-lib/src/sby.rs, plus the same bug class in equiv_sec.rs)

1. Carry4 `CO` pin: the CO lookup now tries `CO[i]`, `COi`, and for
   i==3 falls back to bare `CO` (the v2 single carry-out pin = final
   carry). Same fallback added at both equiv_sec.rs sites (with the
   comment pointing at sby.rs). `is_driven_by_comb` already treats
   `CO` as comb-driven, so no change needed there; the deadlock is
   resolved by publishing the net.
2. CYINIT attribute: after the CI/CYINIT pin loop, if no CI/CYINIT
   pin was found and the cell attr CYINIT is "1"/"true"/"TRUE",
   cin = c1. Only affects chain heads (v2 sets the attr only on
   g==0 cells).
3. Per-bit port expansion (mirrors the existing
   g126_bit_blast_ports rule in helion-sv/src/lib.rs): in the input
   loop and the output loop, if any `{name}_{i}` nets exist for i in
   0..1024 (gaps allowed), emit one PI/output per existing bit net
   in bit order and skip the bare port; otherwise keep the bare port
   behavior. Clock skip applied per bit on the input side. The bare
   output is NOT also emitted (it would duplicate one bit's cone
   via the shared IobOut PAD net).
4. Observed outputs for hard-cell inputs: new public helper
   `add_observed_outputs_for_hard_cells(design: &mut Design) ->
   Vec<String>`. A net qualifies when driven by modeled logic
   (Lut6 O, Carry4 O/CO including bare `CO`, Hff Q) and every
   consumer endpoint sits on a hard cell (a BlackBox whose module is
   not a formal kind: $assert/$bad/$assume/$cover/$fair, formal_*
   variants, case-insensitive); nets feeding modeled logic, a
   top-level output, or a register are already observable and left
   alone; nets driven by a hard-cell output or a top-level input are
   already PIs. Returns added port names sorted. Hard cells are NOT
   removed (the model ignores them either way, so stripping is a
   no-op). `emit_aiger_ascii` itself is unchanged for formal flows;
   observation is opt-in via the helper.
5. Symbol dedup in `emit_aiger_ascii`: symbol names must be unique
   across inputs, latches, outputs, covers, bads, and constraints,
   because aigtoblif rejects the BLIF as "defined more than once"
   when a vector output that is a register shares bit names with
   latch state vars (e.g. `output reg [31:0] mm_rdata` and its Q
   nets `mm_rdata_0`..`mm_rdata_31`). Priority: outputs keep clean
   net names; then covers (with `cover:` prefix), latches, inputs,
   bads, constraints take a `__2`, `__3`, ... suffix on collision.
   First occurrence keeps the clean name.

Residual: the equiv_sec.rs CYINIT attribute handling was NOT fixed
(only the CO pin was fixed there; the CYINIT attr fallback exists
only in sby.rs; equiv_sec has the same pin-only CI/CYINIT loop).
That is a known leftover in the same bug class, not a regression.

### Regression tests (crates/helion-lib/tests/sby_formal_flow.rs, 6 new)

- Vector port emits one output per bit and carry chain resolves:
  8-bit adder, two chained Carry4s (CO pin, CYINIT "0"), S/DI
  driven by XOR/AND LUTs; asserts 8 outputs s_0..s_7 (no bare `s`),
  16 inputs a_0..a_7, b_0..b_7 (no bare `a`/`b`), all outputs real,
  and value checks via a small AIGER evaluator in the test:
  0x0f+0x01=0x10, 0xff+0x01=0x00, 0x00+0x00=0x00.
- CYINIT attribute honored: 4-bit adder with CYINIT "1"; asserts
  0+0=0x1 and 0x0e+0=0x0f.
- Hard-cell input cone stays observable: LUT w=~x feeding only a
  RAM32M DIA0 pin; helper returns ["w"], AIGER has outputs y and w,
  both real, values checked.
- Hard-cell input shared with logic is not duplicated: w feeds
  RAM32M and a LUT driving port z; helper returns [], outputs are y
  and z only, no `w` output.
- Formal blackbox is not a hard cell: w feeds only a $assert cell;
  helper returns [], 1 output, 1 bad.
- Output register bit names do not collide with latch names: 2-bit
  output register; asserts symbols i0 d_0, i1 d_1, l0 q_0__2,
  l1 q_1__2, o0 q_0, o1 q_1, and all symbols unique.

Negative controls: with the CO fallback + output expansion
temporarily reverted, the vector-port test FAILED (log
~/workspace/aiger-negctl1.log); with only the CYINIT block
reverted, the CYINIT test FAILED (log
~/workspace/aiger-negctl2.log). Fix restored after each control.
Full helion-lib suite after the fix: 19 passed, 0 failed (log
~/workspace/aiger-lib-suite.log: lib 2, equiv_cec_sec_flow 3,
formal_lec_bmc_pdr 5, sby_formal_flow 9).

### Corrected table (Helion packed unchanged by this lane; ABC re-run on the fixed emission)

Method: same 12 designs, same recipes as the ABC lane (Helion v2
synth, set_hard, srl off, carry_arith, xdc_flow synth_v2; packed
netlist emitted as AIGER via the fixed `emit_aiger_ascii` with
`add_observed_outputs_for_hard_cells` applied; ABC 1.01 canonical
area flow `balance; rewrite; refactor; balance; rewrite; refactor;
dch; if -K 6 -a` and map-only flow `if -K 6 -a` on the AIGER via
aigtoblif; Yosys 0.70 `synth_xilinx -top <top> -family xc7` on the
RTL as the whitebox cross-check; cec equivalence on every ABC run).
New AIGERs in ~/workspace/abc-exp2/aag/, runners in
~/workspace/abc-exp2/run_abc.sh, run_maponly.sh, run_yosys.sh.
Logs: ~/workspace/abc-rerun-abc2.log (full), 
~/workspace/abc-rerun-maponly.log (map-only),
~/workspace/abc-rerun-yosys.log (Yosys).

| design | Helion packed | ABC full new (old) | ABC map-only new (old) | Yosys new (old) | Vivado | Helion Carry4 |
|---|---|---|---|---|---|---|
| h_rot_mm | 1489 | 1346 (1266) | 1624 (1562) | 1258 (1258) | 199 | 0 |
| carry_add_sub_cmp | 181 | 148 (140) | 214 (207) | n/a (VHDL) | 44 | 0 |
| zedboard_mmcm | 155 | 317 (280) | 315 (280) | 33 (31, see note) | 46 | 27 |
| h_hamming | 210 | 205 (170) | 295 (178) | 73 (73) | 63 | 54 |
| h_iir_biquad | 176 | 315 (115) | 310 (115) | 119 (119) | 53 | 28 |
| dsp_wide_regs | 1191 | 1812 (272) | 2439 (272) | 399 (399) | 367 | 305 |
| h_popcount | 174 | 133 (99) | 200 (100) | 51 (51) | 60 | 54 |
| serv_aligner | 98 | 95 (21) | 94 (21) | 64 (64) | 35 | 8 |
| dsp_comb | 92 | 82 (14) | 76 (14) | 16 (16) | 33 | 15 |
| h_mask_gen | 345 | 385 (355) | 404 (373) | 384 (384) | 137 | 0 |
| pico | 1464 | 1484 (859) | 1822 (1041) | 1056 (1056) | 877 | 74 |
| ibex | 5980 | 6157 (4080) | 7837 (4634) | n/a (Yosys parse) | 3532 | 107 |

All 24 ABC runs (12 full, 12 map-only) cec "Networks are
equivalent"; no "not equivalent" anywhere in the new logs. Yosys
re-run is byte-identical to the old run on all 11 runnable designs
(ibex still fails Yosys 0.70 with a syntax error on ysyx_ibex.sv:345,
n/a as before; carry_add_sub_cmp is VHDL, no Yosys run, n/a as
before), so the Yosys column is unchanged except mmcm: the old
table's 31 was a counting error (top-only 30 plus one `por`
instance); the stated method is LUT1-6 across all modules, which is
top 30 plus three `por` instances x 1 LUT3 = 33. Corrected to 33.

### What is withdrawn

ALL old ABC full and map-only numbers are withdrawn and superseded
by the corrected table above. The old models were missing
chained-adder logic (the CO deadlock) and had phantom inputs, so the
old numbers understated ABC's LUTs on every row. The fragment rows
dsp_comb 14, dsp_wide_regs 272, serv_aligner 21 were already
withdrawn by the mapper lane; now the whole ABC column is withdrawn,
including the headline numbers pico 859 and ibex 4080. The old
Yosys mmcm 31 is corrected to 33 (see above). The Helion packed,
Yosys (other rows), and Vivado columns are unchanged and stand.

### What the corrected table means

The headline flips. "ABC full beats Helion on 10 of 12" is
withdrawn; the corrected count is 6 of 12 (h_rot_mm, carry,
h_hamming, h_popcount, serv_aligner, dsp_comb), and ABC full is now
slightly WORSE than Helion on both CPUs: pico 1484 vs 1464 (+1.4%),
ibex 6157 vs 5980 (+3.0%). ABC full is also worse on mmcm (317 vs
155), h_iir_biquad (315 vs 176), dsp_wide_regs (1812 vs 1191), and
h_mask_gen (385 vs 345). ABC map-only is worse than Helion on 10 of
12 (only serv_aligner 94 vs 98 and dsp_comb 76 vs 92 are better).

Caveat that cuts the other way, and it matters: ABC's AIG model
has no Carry4, so adder logic that Helion implements in Carry4s
(free in the LUT count) is counted as LUTs by ABC. The old mmcm
footnote ("carry-loss artifact") generalizes to every design with
Carry4s: the ABC numbers are UPPER BOUNDS on the mapper gap for
carry-heavy designs, not exact gaps. The per-design Carry4 counts
are in the table above. The carry LUT-equivalent is unmeasured; do
not subtract an estimate. The clean mapper-signal rows are the
carry-free ones: h_rot_mm (ABC full 1346 vs Helion 1489, a real
10 percent mapper/structure gap, plus the barrel-shifter structure
gap), carry_add_sub_cmp (148 vs 181, a real 18 percent gap, but
this is the VHDL carry-inference gap: Helion has 0 Carry4, Vivado
9), and h_mask_gen (ABC 385 vs Helion 345, Helion beats ABC; the
mask_gen residual is still unexplained but Helion is ahead).

Implication for the mapper lane (fm/qor-size-4.5-mapper, daac81b8):
its measured gain stands on its own. It was measured in Helion's
own flow with carry chains intact (Ibex packed 5980 to 5677, Pico
1464 to 1452), not via ABC, so the ABC correction does not take it
away. What the correction takes away is the motivation's size: the
ABC table no longer shows a large mapper gap on the CPUs, so the
remaining case for the mapper rests on its own measured packed gain
and on the clean carry-free rows, not on pico 859 / ibex 4080.

### What is still dropped from the model (documented, with counts)

Remaining const outputs in the new emission: dsp_comb 9 (p_ss,
p_uu, p_mix, p_trunc, p_wide, p_swap, p_k100, p_kneg are DSP48E1
P-output ports, unmodeled by design; const1=1 is a true constant);
dsp_wide_regs 2 (const0=0, const1=1, true constants); h_rot_mm 1
(mm_ready=1); h_hamming, h_popcount, h_mask_gen, h_iir_biquad 1
each (st_ready=1). All other designs 0 const outputs. The old
mmcm const0 observed output is gone in the new run (the helper
added 0 for mmcm; that net was a constant feeding a hard cell and
contributes nothing to ABC). The DSP P-output ports are free inputs
in the AIGER, so logic downstream of a DSP output is present; logic
feeding a DSP input is kept observable by the helper (dsp_wide_regs
130 observed outputs, ibex 34, pico 33, h_iir_biquad 44).

Guards: full helion-sv 465/0 across 22 targets (lib 320/0), helion-vhdl
62/0, both run on the final committed tree (logs
~/workspace/aiger-sv-tip.log and ~/workspace/aiger-vhdl-tip.log;
no FAILED lines in either). Full helion-lib 20/0 on the same tree
(log ~/workspace/aiger-lib-tip.log: lib 2, equiv_cec_sec_flow 3,
formal_lec_bmc_pdr 5, sby_formal_flow 10, doc 0, including all 6 new
AIGER tests by name). Correction: an earlier pre-commit lib run
showed 19 with sby 9 because it predated the 6th new test (the
latch-collision test, added with the symbol-dedup fix); the tip
total is 20. svcheck and x7v blocked on this VM, reported honestly (no
verilator 5.x, no prjxray DB). The fixed emission changes no
Helion-side count: it only changes the AIGER export; the Helion
packed column above is identical to the ABC lane's. Probe and
experiment logs: ~/workspace/aiger-rerun.log,
~/workspace/aiger-rerun2.log, ~/workspace/abc-rerun-abc2.log,
~/workspace/abc-rerun-maponly.log, ~/workspace/abc-rerun-yosys.log;
new experiment dir ~/workspace/abc-exp2/ (aag/, logs/); the old
experiment dir ~/workspace/abc-exp/ is untouched evidence.

## Resynthesis wiring status (this lane, Nov 28, 2026)

The `helion-ir` passes `rewrite_aig_4cut` (absorbs single-fanout
upstream LUTs into a downstream LUT when the combined cut has at most
4 inputs; canonicalizes and shares identical 4-input LUTs) and
`fraig_sat_sweep` (64-bit parallel simulation, candidate equivalence
classes, CDCL SAT proof, up to 8 merges per call) were test-only
before this lane. They are now wired into the v2 synthesis flow.

### Insertion point

`crates/helion-sv/src/v2/resynth.rs` (`apply`): the 4-cut rewrite
always, then the budgeted SAT sweep only when the rewritten network
has at most `SWEEP_MAX_LUTS = 512` LUTs (`SWEEP_SAT_BUDGET = 64`).
Called from `crates/helion-sv/src/v2/mod.rs` `run()` after
`srl::infer`, so it sees the final LUT network the packer consumes.
Only Lut6 cells move; FFs, Carry4s, DSPs, BRAMs, SRLs are untouched.
`st.luts` is recomputed from the Design after the passes; `st.depth`
is deliberately left as `lower()` computed it (it measures AIG/mapper
depth including carry chains, e.g. popcount 28, hamming 29, ibex 20,
vs emitted LUT depths 2, 3, 18). `crates/helion-xilinx7/src/xdc_flow.rs`
`synth_v2` logs a `zedbit resynth:` line (rewrite before/after, cones,
depth; sweep merged/budget_hit or skipped).

### Solver bounds (crates/helion-ir/src/fraig.rs)

The unbounded sweep was too slow to wire in: h_mask_gen took 44 s
with 291 refutations and 0 merges; h_rot_mm's sweep ran 5+ minutes;
PicoRV32's sweep ran 8+ minutes with no result. Three bounds, all
with unit tests:

- SAT query budget (64): `fraig_sat_sweep_with_budget(design,
  max_sat_queries)`, exact local `sat_queries` counter (the stats
  fields undercount because one merge costs 2 solver calls),
  `budget_hit` flag on `FraigSweepStats`; `fraig_sat_sweep` delegates
  with `usize::MAX`.
- Per-query conflict cap (1000): new `SolveOutcome` enum
  (`Sat`/`Unsat`/`Unknown`); conflicts past the cap return `Unknown`,
  never merged.
- Per-query propagation-visit cap (2,000,000): new `PropOut` enum
  (`Conflict`/`Clean`/`Aborted`); root cause found by reading the code:
  `propagate` is a naive full clause scan with no watched literals,
  so one query can burn minutes in unit propagation without ever
  reaching a conflict (the conflict cap alone did not fix PicoRV32).
  Aborted propagation returns `Unknown`. `sat_unknown` field added to
  `FraigSweepStats`.

Measured effect: rot_mm sweep 77 s to 8.7 s; pico sweep 8+ min
(unfinished) to 8.4 s with 64 unknowns; h_mask_gen 44 s to 6.9 s.
The caps do not break small-design proofs (popcount/hamming/serv/mmcm
all still find their merges with unknown=0).

### The mmcm pack failure and its fix

The first flow-probe run failed at pack on zedboard_mmcm: `pack:
carry u_cc0_c0 S1 net 'cnt_a_1' is not driven by a LUT`. Root cause,
proven by a temporary diagnostic (deleted before committing): the
unguarded sweep merged 8 Carry4 S BUF LUTs into their FF-Q leaf nets.
The packer (`pack.rs` `fracture_adder_luts`) requires adder-carry S
nets to be LUT-driven and rejects S LUTs with more than 5 inputs;
`prepare_prim_carries` inserts BUF LUTs only for NON-adder carries,
so for adder carries the "saving" is fatal, not just illusory. The
rewrite was exonerated: its `single_fanout_to_b` check counts ALL net
endpoints, so it cannot absorb an S LUT that also feeds an S pin; its
4-cut bound keeps rewritten S LUTs at 4 inputs max. Fix in `fraig.rs`
Step B, next to the existing inverted-candidate guard: new helper
`has_non_lut_load` plus a direct-merge guard - when `net_v` has any
non-LUT load, the representative `net_u` must be a Lut6 output with at
most 5 distinct input nets, else the pair is skipped. Regression test
`fraig_sat_sweep_keeps_hard_loads_lut_driven` in
`crates/helion-ir/tests/fraig_sat_sweep_rewrite.rs` (verified it FAILS
with the guard disabled and passes with it enabled). New budget test
`fraig_sat_sweep_budget_stops_early_and_keeps_values` also added
(budget 0 merges nothing with `budget_hit`, budget 1 cannot prove a
pair, budget 64 matches unbounded).

### Per-design table (packed LUTs, a1abd173 baseline to resynthesized)

Flow: `xdc_flow::synth` v2 (set_hard, srl off, carry_arith) plus
`pack::pack`; depth is the emitted LUT depth. No packed LUT increase
and no depth regression on any of the 12 designs. FF/Carry4/DSP
packed counts match baselines on all designs (ibex 2246 FF / 107
carry / 1 DSP; pico 516 FF / 74 carry / 0 DSP; dsp_comb 0 FF / 15
carry / 10 DSP).

| design | packed before | packed after | change | depth | rewrite (synth LUTs) | sweep |
|--------|--------------:|-------------:|-------:|------:|----------------------|-------|
| h_rot_mm | 1301 | 1301 | 0 | 4 | 0 cones | skipped (over 512) |
| carry_add_sub_cmp | 165 | 158 | -7 | 3 | 1 cone, 165 to 164 | 6 merged |
| zedboard_mmcm | 155 | 155 | 0 | 3 | 0 cones | 0 merged (guard) |
| h_hamming | 210 | 197 | -13 | 3 | 11 cones, 211 to 200 | 3 merged |
| h_iir_biquad | 176 | 174 | -2 | 1 | 3 cones, 177 to 174 | 0 merged |
| dsp_wide_regs | 1191 | 1110 | -81 | 1 | 81 cones, 1191 to 1110 | skipped (over 512) |
| h_popcount | 174 | 170 | -4 | 2 | 4 cones, 175 to 171 | 1 merged |
| serv_aligner | 98 | 98 | 0 | 1 | 0 cones | 0 merged (guard) |
| dsp_comb | 92 | 82 | -10 | 2 | 2 cones, 92 to 90 | 8 merged |
| h_mask_gen | 345 | 345 | 0 | 4 | 0 cones | 0 merged (budget_hit) |
| pico | 1452 | 1405 | -47 | 6 | 47 cones, 1452 to 1405 | skipped (over 512) |
| ibex | 5677 | 5550 | -127 | 18 | 97 cones, 5678 to 5558 | skipped (over 512) |

CPU targets NOT met: Ibex 5550 vs Vivado 3532 (1.57x, target at most
1.2x); Pico 1405 vs Vivado 877 (1.60x, target at most 1.2x). The
v2 front-end pins moved too (hard off): ibex 6371 to 6249, pico 2257
to 2211 in `crates/helion-sv/tests/v2_xilinx_mapping.rs`; rot_mm
1301 holds.

Correction, recorded so no one re-confuses the two files: the QoR
"dsp_comb" is `tools/svcheck/tests_hard/dsp_comb.sv` (top
`dsp_comb`, combinational DSP products, baseline 92 LUTs). The
board design `examples/zedboard_dsp_comb.sv` (top
`zedboard_dsp_comb`, LFSR lanes) is a different design at 436 LUTs /
334 FFs / 28 DSPs; it is not one of the 12.

The guard trades front-end counts for pack correctness: the
pre-guard front-end probe showed serv_aligner sweep -8 and mmcm
sweep -8; both were S-BUF-style merges the guard now blocks
(serv and mmcm packed counts unchanged, sweep merged 0). Popcount
sweep 8 to 1 and hamming 8 to 3 likewise (the blocked merges were
S BUF LUTs into leaf nets).

### Tests

New wired-path test `resynth_wired_path_keeps_values_and_s_luts`
in `crates/helion-sv/tests/v2_xilinx_mapping.rs`: an inline design
with a duplicate cone (`(a & b) | (a & c)` vs `a & (b | c)`) and a
carry chain (`s = a + b`), synthesized through `v2::synth`. It pins
rewrite 24 to 17 LUTs (7 cones, depth held), sweep merged 0,
reported LUTs equal the resynthesized count, every Carry4 S net
still LUT-driven, and helion-sim values exact for y (always 0),
z, and all 8 Carry4 S nets (a ^ b) over 5 vectors. The sum bits
themselves are NOT sim-checked: see the helion-sim residual below.

### Residuals

- Sweep capped at 8 merges per call (1 per round, 8 rounds max); a
  second sweep call finds 8 more on mmcm, so the cap is per-call,
  not per-design. A second call was not wired in: the per-call gain
  is small and each call costs SAT time.
- Sweep skipped over 512 LUTs by design; the CPUs get rewrite only.
- h_mask_gen sweep hits the 64-query budget with 0 merges
  (budget_hit=true); its 345 LUTs already beat ABC 355 and Yosys 384.
- `s.depth` semantics quirk (AIG depth including carry chains)
  documented in code at the insertion point.
- Pre-existing helion-sim gap (NOT a resynthesis bug, verified by a
  temporary base check with resynthesis disabled, same result):
  sampling a Carry4 O output reads the inter-Carry4 CO to CI chain
  as 0, so bit 4 of an 8-bit add reads wrong (0xff + 0x55 reads 68,
  expect 84; only bit 4 wrong, the first bit of the second Carry4).
  Fixing that sampler is helion-sim scope, outside this lane.
- svcheck and x7v honestly blocked on this VM (no verilator 5.x,
  no prjxray DB); do not claim them.

Guards: full helion-sv 469/0 across 22 targets (lib 320/0) on the
final committed tree (log ~/workspace/resynth-sv-final.log; 468
baseline plus the 1 new wired-path test, 0 FAILED lines),
helion-vhdl 62/0 (log ~/workspace/resynth-vhdl-tip.log), helion-lib
20/0 (log ~/workspace/resynth-lib-tip.log), helion-ir 44/0 including
all 5 fraig tests (log ~/workspace/resynth-ir-tip.log). Flow probe
(packed table above, all 12 designs, exit 0): log
~/workspace/resynth-flow-probe.log. helion-xilinx7 lib as a sanity
check: 169 passed, 4 failed, all 4 pre-existing environmental
(missing prjxray DB files: PSS2.sdf absent, xc7a100t part absent),
verified to fail identically on the stashed base (0 passed, 4
failed); the lane's only xilinx7 change is a log line in
`xdc_flow.rs`. svcheck and x7v blocked on this VM, reported honestly
(no verilator 5.x, no prjxray DB).
## CPUs status, second pass (this lane, Nov 28, 2026)

Branch fm/qor-size-4.5-cpus2, base 0d043f58 (the resynthesis tip).
One fix landed (wide case as a bit tree); it saves 11 LUTs on Ibex
and 0 on PicoRV32. 1.2x is NOT reached on either CPU, and the lane
stopped there per the task instruction: the top-3 sinks were
measured, the one in-scope cause was fixed, and the remaining gap
has no further in-scope cause (see below).

Re-measurement on this tip (probe
`crates/helion-xilinx7/tests/cpus2_probe.rs`, TEMP, deleted; logs
`~/workspace/cpus2-probe-pico.log` and
`~/workspace/cpus2-probe-ibex.log`) confirmed the resynthesis table
exactly:

- PicoRV32: 1405 packed LUTs / 516 FFs / 74 Carry4 / 0 DSP / 11
  LUTRAM, synth LUTs 1405, emitted depth 6. 1.60x Vivado's 877
  (target at most 1052, needs minus 353).
- Ibex: 5550 packed LUTs (synth 5558) / 2246 FFs / 107 Carry4 / 1
  DSP / 0 LUTRAM, emitted depth 18. 1.57x Vivado's 3532 (target at
  most 4238, needs minus 1312).

Attribution by module (probe
`crates/helion-xilinx7/tests/cpus2_cones.rs`, TEMP, deleted; script
`~/workspace/cpus2-attr.py`; logs `~/workspace/cpus2-cones-pico.log`
and `~/workspace/cpus2-cones-ibex.log`, the Ibex log is 2,717,090
bytes). Method: per-LUT terminal sets by bitset DP over the LUT DAG
in reverse topological order (Python ints as bitsets), each terminal
mapped to a module by deepest matching instance token in its
flattened hierarchical name; packed names are generated, so
attribution uses the SYNTH design. Exclusive totals count LUTs
reaching one module only; shared LUTs reach two or more; dead LUTs
reach no FF or output.

PicoRV32 top 3 sinks (exclusive total 976, shared 0, dead 429):

1. picorv32 938 (per-bit register cones, union over bits: reg_op1
   184, reg_out 137, reg_op2 118, alu_out_q 94, mem_do_rinst 76,
   decoded_imm 72, reg_next_pc 63, reg_sh 54, cpu_state 47,
   decoder_trigger 40).
2. zedboard_pico_soc 38.
3. Dead 429, of which 250 are Carry4-feeding S/DI LUTs (already
   exonerated, subtracted as lut_rt in run.py), 32 feed BlackBox
   (LUTRAM inputs), 117 feed only dead LUTs, about 14 drive FF
   CE/SR/CLK pins, 8 feed IobOut (terminal-set artifact).

Ibex top 3 sinks (exclusive total 2764, shared 1974, dead 820):

1. ibex_cs_registers 708 (per-bit cones, heavily shared: minstret
   counter 1535, mcycle 1531, mtval csr_rdata_q 1397, mepc 1376,
   depc 1310, mscratch/dscratch1/dscratch0 1235 each, mtvec 1135).
2. ibex_register_file_ff 658 (regfile read mux cloud 2354 per bit,
   shared across the whole datapath).
3. ibex_id_stage 298 (then ibex_simple_system 295, ibex_if_stage
   287, ibex_fetch_fifo 143, ibex_multdiv 112, ibex_prefetch_buffer
   40, ibex_controller 39, ibex_load_store_unit 29, ibex_top 4,
   plus about 151 in OTHER sig_* obs-wrap registers). Top shared
   module-sets: cs_registers + regfile 452; cs_registers + id_stage
   + multdiv + regfile 371; controller + cs_registers + fetch_fifo
   + id_stage + if_stage + regfile 219.

### Fix 1: wide case maps as a bit tree

`crates/helion-sv/src/v2/exec.rs` (`case_bits` +
`case_bits_tree`), commit aed6077b.

Root cause, proven by a cone dump of one arm (probe
`cpus2_cone1.rs`, TEMP, deleted; log
`~/workspace/cpus2-cone1.log`): `exec.rs` `case_tree` merges on the
OR of one-hot decodes (sel == value per arm), so every group mux
depends on all selector bits through its decode ANDs (4 data + 5
select = 9 inputs, past the 6-input cut), and the mapper keeps the
decode/AND-OR form. The explicit balanced tree uses raw sel bits as
mux selects (4 data + 2 sel = 6 inputs = one LUT6).

Micro-benchmarks (probe `cpus2_micro.rs`, TEMP, deleted; logs
`~/workspace/cpus2-micro.log`, `cpus2-micro2.log`,
`cpus2-micro3.log`): mux40 (40:1 x 32-bit case) 648 to 449
(structural ideal 448); mux32x2 (two 32:1 x 32-bit cases) 1279 to
705 (ideal 704); explicit balanced 4:1 tree 704 (exactly ideal);
shift32 barrel shifter 160 (exactly ideal); ifchain8 linear 8-way
if-else chain 128, which IS the floor for a priority mux (7 muxes
paired 2-per-LUT gives 4 LUTs/bit; the 3/bit ideal assumes a
binary-encoded select, which does not apply to independent priority
conditions). So if-chains, the shifter, and array reads (balanced
`select()` tree in `exec.rs:173`, already optimal) were already at
their structural optimum; only the case form was suboptimal.

The fix: a balanced decision tree keyed on raw selector bits,
splitting on the highest discriminating bit, merging Envs with
select = `dag.slice(sel, bit, 1)`. Eligibility: plain
`CaseKind::Case` only, at least 16 distinct constant arm values, no
ranges, no wildcards, no x/z bits, no non-constant items, no
duplicate values, selector width 1..=128; anything else returns
None and the caller falls back to `case_tree`. Same (any-matched,
merged-env) contract as `case_tree`; any is the OR of conds.

Gate history: the ungated version gave Pico 1395 LUTs but depth 7
(baseline 6); an 8-value gate gave 1384 depth 7; root cause of the
depth regression is mapper-cover ripple (proved by stash test:
base packed critical path is 6 LUTs ending at decoder_trigger_d
via n773, fixed path is 7 via n754 then n756; the bit tree itself
is not deeper, the changed DAG shifted the cover; logs
`~/workspace/cpus2-pdepth.log` and `cpus2-pdepth-base.log`). The
16-value gate restored Pico exactly to baseline (1405, depth 6)
because Pico's cases are all under 16 values (its 8-arm load-data
case over mem_rdata_latched[15:13] was the one that fired at the
8-gate).

Per-fix table (packed LUTs; flow probe log
`~/workspace/cpus2-flow.log`):

| design | Helion LUTs | Vivado LUTs | ratio | commit |
|--------|------------:|------------:|------:|--------|
| PicoRV32 | 1405 | 877 | 1.60x | aed6077b |
| Ibex | 5539 | 3532 | 1.57x | aed6077b |

Ibex still needs minus 1301 to reach 4238 (1.2x); Pico still needs
minus 353 to reach 1052 (1.2x).

### Tests

Two new tests in `crates/helion-sv/tests/v2_xilinx_mapping.rs`,
both with helion-sim value checks:
`wide_case_maps_as_a_bit_tree` (32:1 x 2-port case mux, asserts
front-end LUTs at most 720 and values over 5 select pairs) and
`wide_case_default_arm_is_reached` (20-value case with default,
asserts covered values and default 0xdeadbeef for sel 20 and 63).
Test debugging note: the default test first failed on BOTH the
fixed tree AND the base `case_tree`, proving the failures were
test-sampling artifacts, not case_bits bugs: bits constant across
all arms and the default have no driving net, so sim.sample returns
None and the test read 0; and the front end deduplicates identical
output bits to a single net. The final test uses 20 random arm
constants with all 32 bit-columns pairwise distinct and no constant
columns (verified in Python with seed 12345), hardcoded in the
test. `ibex_depth_and_carry_chains` re-pinned: front-end LUTs 6249
to 6255 (front-end intermediate rose 6 while the 7-series packed
count fell 11 and depth improved 18 to 17).

### Depth table (12-design flow probe, emitted packed depth)

Flow: `xdc_flow::synth` v2 (set_hard, srl off, carry_arith) plus
`pack::pack`; probe `crates/helion-xilinx7/tests/cpus2_flow.rs`,
TEMP, deleted. No depth regression on any design vs the 0d043f58
baselines; Ibex improved 18 to 17. Log
`~/workspace/cpus2-flow.log` (exit 0, 1 passed).

| design | packed LUTs | depth | baseline depth |
|--------|------------:|------:|---------------:|
| h_rot_mm | 1301 | 4 | 4 |
| carry_add_sub_cmp | 158 | 3 | 3 |
| zedboard_mmcm | 155 | 3 | 3 |
| h_hamming | 197 | 3 | 3 |
| h_iir_biquad | 174 | 1 | 1 |
| dsp_wide_regs | 1110 | 1 | 1 |
| h_popcount | 170 | 2 | 2 |
| serv_aligner | 98 | 1 | 1 |
| dsp_comb | 82 | 2 | 2 |
| h_mask_gen | 345 | 4 | 4 |
| pico | 1405 | 6 | 6 |
| ibex | 5539 | 17 | 18 |

### Residuals

- Dual-output LUT6_2 packing is the largest measured remaining
  mechanism, but it is BLOCKED from landing in this lane: general
  pairing requires place/route support for O5 driver nets, which is
  DeepSeek's territory and explicitly out of scope. Greedy pairing
  estimate (script `~/workspace/cpus2-pair.py`; pairing rule: two
  LUTs share a site iff union of input nets at most 6 and min inputs
  at most 5, neither drives the other; Carry4-feeding S/DI LUTs
  excluded as already dualed by `fracture_adder_luts`): Pico 221
  pairs = 221 sites (15.7 percent of 1405); Ibex 713 pairs = 713
  sites (12.8 percent of 5558). Both exceed the RESEARCH rank-4 gate
  of more than 5 percent. Evidence place/route cannot consume O5
  nets today: `route.rs:438` `add_ep` registers only `lut.output_net`
  as a driver endpoint; `route.rs:670` driven set only contains
  `output_net`; `place.rs:898` maps `output_net` to LUT index; no
  place/route/bitgen code references `dual_luts` or `__o5`;
  `vivado_export.rs:250` lut5 map derives `{name}__o5` and only
  rewrites Carry4 DI nets (lines 355-359). The packed representation
  already supports dual LUTs for S+DI (`fracture_adder_luts`
  rewrites the S LUT init to the combined 64-bit dual init, marks
  `dual_luts`, removes the DI LUT), and `packed.luts.len()` counts
  physical sites. RESEARCH 1.9 (Tu and Xu 2023) reports average
  10.21 percent LUT reduction from maximum-cardinality matching;
  the Lu arXiv numbers (34.96 percent / 23.39 percent) are marked
  UNVERIFIED in RESEARCH and must not be cited.
- If-chains, the barrel shifter, and array reads are already at
  their structural optimum (see the micro-benchmarks above); no
  further fix there.
- The two exonerations from the first CPUs pass still stand
  (carry-chain S LUTs, subtracted as lut_rt in run.py and removal
  blocked on packer support; Ibex regfile read mux at structural
  cost, MUXF worth only about 128 LUTs).
- 1.2x is NOT reachable from the top-3 sinks with in-scope fixes:
  case_bits saves 11 on Ibex and 0 on Pico; dual-output packing
  (minus 221 Pico, minus 713 Ibex) is blocked on place/route O5
  support; the remaining gap is the diffuse logic-optimization gap
  (the datapath is one shared cloud; the mapper produces correct
  but unoptimized logic against Vivado's rewriting). Next causes,
  in order: dual-output packing once place/route O5 support exists
  (DeepSeek); MUXF mapping, about 128 LUTs on Ibex; the 81 Ibex
  init-0 LUTs and the Pico operand-mux cones, unexamined.
- svcheck and x7v honestly blocked on this VM (no verilator 5.x,
  no prjxray DB); do not claim them.

Guards: full helion-sv 471/0 across 22 targets (lib 320/0) on the
final committed tree (log `~/workspace/cpus2-sv-committed.log`; 469
baseline plus the 2 new wide_case tests, 0 FAILED lines),
helion-vhdl 62/0 (log `~/workspace/cpus2-vhdl-committed.log`),
helion-lib 20/0 (log `~/workspace/cpus2-lib-committed.log`),
helion-ir 44/0 (log `~/workspace/cpus2-ir-committed.log`). The
resynthesis guard paragraph above cites the pre-commit logs
(`resynth-sv-final.log`, `resynth-vhdl-tip.log`,
`resynth-lib-tip.log`, `resynth-ir-tip.log`); the numbers are
correct, but the committed-tree logs are
`resynth-sv-committed.log`, `resynth-vhdl-committed.log`,
`resynth-lib-committed.log`, `resynth-ir-committed.log`, with
identical totals (sv 469/0 across 22, vhdl 62/0, lib 20/0, ir
44/0). Flow probe (depth table above, all 12 designs, exit 0):
log `~/workspace/cpus2-flow.log`. svcheck and x7v blocked on this
VM, reported honestly (no verilator 5.x, no prjxray DB).

## Frontend1 lane: S-LUT pass-through in the carry chain loop (Nov 28, 2026)

Base fm/qor-size-4.5 at 675f0ee1. Branch fm/qor-size-4.5-frontend1.
Code commit 8ecbd4a7 (docs: this section). Scope: synth/inference/
mapping only (`crates/helion-sv/src/v2/lower.rs`, `chain()`); no
timing, place, or route code.

### Cause (probed on the base tip)

`zedboard_mmcm` sat at 155 packed LUTs (synth 156) vs Vivado 46
(parent brief) or 37 (`tools/qor/vivado.json` and `targets.json`;
see the discrepancy note below). Probe (TEMP test
`crates/helion-xilinx7/tests/frontend1_probe.rs`, deleted; logs
`~/workspace/frontend1-mmcm.log`, `~/workspace/frontend1-mmcm2.log`;
method: v2 synth + `pack::pack`, mirroring `xdc_flow::synth`):
synth LUTs 156, Carry4 27, FF 260. S pins total 101, class BUF 97,
NOT 4, zero real-logic S LUTs. Non-S LUTs 55 of 156, fully itemized:
15 hold ripple (`u_por_a/b/c_hold_0..4_d_lut`, 5 each), 3 por rst
(NOT hold_4), 3 `!s2` NOTs, 6 LFSR next-state, 20 for the 32-bit
compare `got_b != expect_b`, 7 control, 1 const0 (dropped at pack,
explaining 156 to 155). Packed: 155 LUTs, 260 FF, 27 carries,
101 dual LUTs, `lut_rt` 97, effective 58. Carry chains: cnt_a (25 S),
cnt_b (26), cnt_c (24), words_b (26). The 3 hold counters (3x 5-bit)
are NOT carry chains; they ripple in the AIG.

### S-LUT removal is NOT legitimate (do not force it)

Proven from code, not inferred: (1) `pack.rs`
`fracture_adder_luts` hard-errors on a non-LUT-driven adder S net
and rewrites each S LUT into a dual LUT6_2 (O6 = propagate, O5 =
generate); `prepare_prim_carries` inserts route-thru LUTs for
non-adder carries whose S is not LUT-driven, and states S is fed
only by its letter's LUT O6. (2) `vivado_export.rs:250,355-359`
rewires adder Carry4 DI pins to the dual LUT's O5 output
(`{s_lut}__o5`), so the S LUT genuinely provides both S and DI.
(3) `emit.rs` CARRY4 section: FASM emitted for adder carries is
only PRECYINIT + per-bit `{letter}CY0` + OUTMUX.XOR; there are NO
FASM bits for S inputs, S is entirely defined by the LUT INIT bits,
so a missing S LUT leaves S undefined in the bitstream. (4)
`route.rs` ZB-04 comment: the placer co-places each bit S-LUT and
FF in the group slice; S nets get sink endpoints while LUT outputs
are the driver endpoints. (5) The CPUs first-pass exoneration
stands. Removing the 97 BUF S LUTs from the packed netlist would
produce a netlist place/route/bitgen cannot realize (no physical
path Q to S); it would be a false QoR win. The honest comparison
is the run.py effective count (packed minus `lut_rt`).

### Fix 1: unit increments chain

In `chain()` (`lower.rs`), a one-sided ADD wider than 4 bits now
goes on a carry chain instead of AIG ripple, but ONLY when its
constant side is exactly 1 (a unit increment, i.e. a counter). The
3 hold counters are exactly this case: their 15 ripple LUTs become
15 pass-through S LUTs on 6 new Carry4s. Measured: packed stays
155, `lut_rt` 97 to 109, effective 58 to 46, Carry4 27 to 33,
depth stays 3.

The constant-equals-1 gate was forced by measurement, not chosen
up front. The first version chained every one-sided 5-8 bit add
and regressed three designs (12-design flow probe, logs
`~/workspace/frontend1-flow-fix1.log` vs
`~/workspace/frontend1-flow-base.log`): mask_gen 345 to 393 (+48,
depth 4 to 5), pico 1405 to 1416 (+11), ibex 5539 to 5565 (+26).
Instrumentation (TEMP `eprintln` in `chain()`, log
`~/workspace/frontend1-flow-chains.log`) named the chained adds:
mask_gen 1x `width + 32` (const 31, 6 bits), pico 4x `x + K`
(const 9, 22, 27, 30), ibex 4x `x + K` (const 31 x3, 30); mmcm
3x `hold + 1` (const 1). The mask_gen chain was probed directly
(TEMP test, log `~/workspace/frontend1-maskgen.log`): it computes
`width_r + 32` and only its carry-out (`ones_31`, the
`width_r >= 6'd32` comparison) is used, feeding 47 LUTs; the sum
bits n0..n5 are dead. A synth-LUT dump diff (logs
`~/workspace/frontend1-maskgen-dump-base.log` and
`-fix1.log`) shows the mechanism: in the base the 47 consumers read
`n0` (a LUT whose function the mapper can absorb/share); chained,
they read `ones_31` (an opaque chain-O leaf) and the mux trees
re-map wider (+42 LUTs of the +48). Rule: chain a one-sided add
only when the constant is exactly 1 (counters, whose sums are
register next-values); larger constants are offsets/comparisons
whose sums feed combinational logic. Subtractions (`cin` set) and
the `x + 0` identity stay in LUT logic, as before (the `31 - i`
test still passes).

### Fix 2: +1 low bit folds into CYINIT

At a chain's first bit, with carry-in 0, a `+1` low bit makes the
propagate `~x` (a NOT S LUT). Rewriting the constant to 0 and the
carry-in to 1 keeps the sum (`~x` either way) and the carry-out
(`x` either way) and makes the propagate `x` (a BUF S LUT, with
CYINIT=1 on the chain head). Only the chain's copy is patched;
the ripple path already returned, so it is untouched. Measured on
mmcm: S pins 116, class all BUF (was 109 BUF + 7 NOT after fix 1);
`lut_rt` 109 to 116, effective 46 to 39. Log
`~/workspace/frontend1-mmcm-fix2.log`.

### Per-design table (12-design flow probe, final tree)

Flow: `xdc_flow::synth` v2 (set_hard, srl off, carry_arith) plus
`pack::pack`; probe TEMP, deleted. Log
`~/workspace/frontend1-flow-fix2.log` (exit 0). Packed LUTs are
the raw count; effective is packed minus `lut_rt` (the run.py
number). Depth is the emitted LUT depth (resynthesis
`depth_after`; `st.depth` is the AIG/mapper depth and is NOT
comparable, e.g. hamming 29 / popcount 28 there).

| design | packed (base -> after) | effective (base -> after) | depth (base -> after) | FF | Carry4 | DSP |
|--------|-----------------------:|--------------------------:|----------------------:|---:|-------:|----:|
| h_rot_mm | 1301 -> 1301 | 1301 -> 1301 | 4 -> 4 | 103 | 0 | 0 |
| carry_add_sub_cmp | 158 -> 158 | 158 -> 158 | 3 -> 3 | 65 | 0 | 0 |
| zedboard_mmcm | 155 -> 155 | 58 -> 39 | 3 -> 3 | 260 | 27 -> 33 | 0 |
| h_hamming | 197 -> 197 | 67 -> 67 | 3 -> 3 | 71 | 54 | 0 |
| h_iir_biquad | 174 -> 174 | 174 -> 174 | 1 -> 1 | 105 | 28 | 5 |
| dsp_wide_regs | 1110 -> 1110 | 1110 -> 1110 | 1 -> 1 | 256 | 305 | 26 |
| h_popcount | 170 -> 170 | 40 -> 40 | 2 -> 2 | 39 | 54 | 0 |
| serv_aligner | 98 -> 98 | 67 -> 67 | 1 -> 1 | 17 | 8 | 0 |
| dsp_comb | 82 -> 82 | 70 -> 70 | 2 -> 2 | 0 | 15 | 10 |
| h_mask_gen | 345 -> 345 | 345 -> 345 | 4 -> 4 | 44 | 0 | 0 |
| pico | 1405 -> 1405 | 1375 -> 1375 | 6 -> 6 | 516 | 74 | 0 |
| ibex | 5539 -> 5540 (+1) | 5289 -> 5287 (-2) | 17 -> 17 | 2246 | 107 | 1 |

mmcm vs Vivado: effective 39 is 1.05x vs the run.py reference 37
and 0.85x vs the parent brief's 46 (packed 155 is unchanged, see
the S-removal proof above). No depth regression anywhere.

### Tests

Two new tests in `crates/helion-sv/tests/v2_xilinx_mapping.rs`,
both with helion-sim S-net value checks (the sum bits are Carry4
O outputs, which helion-sim reads wrong today per the known gap,
so S nets are asserted, as the resynthesis test does):
`short_one_sided_add_uses_a_carry_chain` (5-bit `a + 1` chains,
2 Carry4, 5 S LUTs, S nets sample `a_k` for k >= 1) and
`plus_one_chain_folds_low_bit_into_cyinit` (head Carry4 carries
CYINIT=1, every S net samples `a_k`). Both pass; the existing
chain tests (`constant_side_index_math_needs_no_chain`,
`wide_add_is_one_carry_chain`, `ibex_depth_and_carry_chains`,
`constant_high_bits_stop_the_chain`) still pass.

### Guards (final committed tree 8ecbd4a7)

- helion-sv 473/0 across 22 targets (lib 320/0; 471 baseline plus
  the 2 new tests), log `~/workspace/frontend1-sv.log` (exit 0,
  22 `test result:` lines, 0 FAILED lines).
- helion-vhdl 62/0, log `~/workspace/frontend1-vhdl.log`.
- helion-lib 20/0, log `~/workspace/frontend1-lib.log`.
- helion-ir 44/0, log `~/workspace/frontend1-ir.log`.
- svcheck and x7v honestly blocked on this VM (no verilator 5.x,
  no prjxray DB); do not claim them.

### Residuals

- Vivado reference discrepancy (unresolved, flag): `vivado.json`
  and `targets.json` say mmcm Vivado LUTs 37; the STATUS tables
  and the parent brief say 46. Ratios above are given against
  both. The 37 vs 46 gap is a data question, not a code question.
- ibex packed +1 (5539 to 5540) from fix 2, effective -2. Packed
  LUT dump diff (logs `~/workspace/frontend1-ibex-dump-fix1.log`
  and `-fix2.log`): the fold turned 3 NOT S LUTs into BUFs and
  the packer emitted one extra const LUT (init
  0xffffffffffffffff) for a folded chain's const-0 DI. Depth
  unchanged, effective improved; kept as a packer const-LUT
  artifact, not a semantic regression.
- x-const subtractions still ripple (kept conservative in this
  lane); a `x - const` chain is a follow-up.
- The 4 big-counter bit-0 NOTs are gone via the CYINIT fold, so
  all 116 mmcm S LUTs are BUF pass-throughs. The remaining
  effective 39 LUTs are the non-S LUTs (20 compare, 6 LFSR,
  7 control, 3 por rst, 3 `!s2` NOTs). Vivado's mmcm carry count
  is unrecorded.
- Dual-output LUT6_2 packing still blocked on place/route O5
  support (DeepSeek's territory); MUXF worth about 128 LUTs on
  Ibex (CPUs second pass).

## Frontend2 lane: G127 popcount/hamming Wallace tree ported to v2 (Nov 28, 2026)

Base fm/qor-size-4.5 at 459041b6. Branch fm/qor-size-4.5-frontend2.
Code commit 8033a917 (docs: this section). Scope: synth/inference/
mapping only (`crates/helion-sv/src/v2/lower.rs`, `Blaster`, plus two
tests in `crates/helion-sv/tests/v2_xilinx_mapping.rs`); no timing,
place, or route code.

### Cause (verified on the base tip before fixing)

The v2 front end had no popcount pass, so a manual sum bit-blasted
into a serial carry chain. Measured on the base tip with a TEMP probe
(`crates/helion-xilinx7/tests/v2pop.rs`, deleted; the 12-design flow
probe `frontend2_flow.rs` is also deleted, logs kept):

- Micro popcount32 (`a[0]+...+a[31]`, combinational): v2 163 LUTs /
  54 Carry4 / AIG depth 28. The zb G127 tree is 62 LUTs / 0 Carry4.
- Micro hamming32 (`(a[i]^b[i])` summed): v2 186 LUTs / 54 Carry4 /
  depth 29. The zb G127 tree is 62 LUTs / 0 Carry4.
- Micro `$countones(a)`: v2 already good, 58 LUTs / 2 Carry4 /
  depth 5. `exec.rs` builds a balanced Add tree for it, and the
  balanced adds lower well; it needs no help.
- Full `ip/h_hamming` (v2 flow): 197 packed LUTs / 54 Carry4 /
  lut_rt 130 / effective 67 / lut_depth 3.
- Full `ip/h_popcount` (v2 flow): 170 packed LUTs / 54 Carry4 /
  lut_rt 130 / effective 40 / lut_depth 2.

The zb path for the same full designs (measured with
`helion_sv::synth_sv`, micro confirmed 62/0 so the probe is sane):
`h_popcount` 102 LUTs / 0 Carry4 (62 tree + about 40 load path),
`h_hamming` 714 LUTs / 0 Carry4. The 714 is NOT the popcount tree:
the tree is 62 `u_pc` LUTs and the other 612 are `u_wshare` LUTs, a
zb-side sharing artifact, out of this lane's scope (v2 is already
far better than zb on full `h_hamming`). The lane's target is the
micro forms plus the popcount part of the ip designs, not zb's 714.

Vivado numbers for these two designs are UNSOURCED in-repo:
`tools/qor/vivado.json` has no `h_hamming` or `h_popcount` entry
(designs: blinky, pico, ibex, bram_fill, dsp_fill_prims, mmcm), so
the 63 (hamming) / 60 (popcount) figures in the STATUS ABC table
are unsourced, same class of issue as the mmcm 46 that frontend1
proved wrong (vivado.json says 37). No ratio is claimed for either
design in this section.

### Fix

`Blaster::bit` in `crates/helion-sv/src/v2/lower.rs` now recognises
a whole-RHS popcount sum and lowers it as a Wallace LUT compressor
tree, mirroring `plan_popcount_tree` in `ug901.rs` (G127). Three
pieces:

- `popcount_leaves`: walks an `Add` tree and collects its leaves;
  it accepts the node only when every leaf is a one-bit term and
  there are at least three of them. `one_bit_term` is the
  recognition: width one, or a wider node whose bits above bit 0
  are all constant zero. Bitwise `And`/`Or`/`Xor` preserve the
  property (their upper bits combine zero upper bits), as does a
  `Mux` of two such terms; `Const`/`Slice`/`Concat` are decided by
  `const_bit`, which folds them. `Not` does NOT preserve it
  (`~000001` is `111110`), and `Add`/`Sub`/`Mul` can carry into the
  upper bits, so neither is accepted. This is deliberately more
  general than the zb matcher's syntactic set: the tree computes
  the sum of the leaf values, and every leaf contributes exactly
  its bit-0 value. The first version missed the hamming form
  because `const_bit` only folds `Const`/`Slice`/`Concat`, not
  bitwise ops; the hamming leaves are width-6 zero-extended XORs,
  which `one_bit_term` now accepts by recursing through the `Xor`.
- `popcount_wallace`: rounds over all columns, lowest weight
  first, so a carry produced below is visible when the column
  above is decided in the same round; triples to full adders,
  pairs to half adders only when no carry can arrive from below
  (the column below still holds 2 bits, or produced a carry this
  round). The loop ends only when every column holds at most one
  bit, so the result is just the first bit of each column; a carry
  out of the top column is dropped (the caller only reads 0..w).
  An earlier draft had a separate final half-adder that discarded
  its carry; that was wrong and was replaced by the G127 round
  structure before any commit.
- The hook: on the first `bit()` call for an `Add` node, the tree
  is built once and stored in `whole`, so both the wide Add arm
  (which already consulted `whole`) and the narrow Add arm (which
  now does too) take it. A `Sub` never matches, so the narrow arm
  only fires for an accepted `Add`.

### Results (flow probe, base 459041b6 to tip 8033a917)

Packed / effective / lut_depth. The other ten designs are
byte-identical on all three columns. Logs
`~/workspace/frontend2-flow-calib.log` (base) and
`~/workspace/frontend2-flow-fix.log` (tip); every FLOW line in
both was checked against this table.

| design | packed base to tip | effective base to tip | lut_depth base to tip |
|---|---|---|---|
| rot_mm | 1301 to 1301 | 1301 to 1301 | 4 to 4 |
| carry_add_sub_cmp | 158 to 158 | 158 to 158 | 3 to 3 |
| zedboard_mmcm | 155 to 155 | 39 to 39 | 3 to 3 |
| h_hamming | 197 to 88 | 67 to 88 | 3 to 8 |
| h_iir_biquad | 174 to 174 | 174 to 174 | 1 to 1 |
| dsp_wide_regs | 1110 to 1110 | 1110 to 1110 | 1 to 1 |
| h_popcount | 170 to 65 | 40 to 65 | 2 to 8 |
| serv_aligner | 98 to 98 | 67 to 67 | 1 to 1 |
| dsp_comb | 82 to 82 | 70 to 70 | 2 to 2 |
| h_mask_gen | 345 to 345 | 345 to 345 | 4 to 4 |
| pico | 1405 to 1405 | 1375 to 1375 | 6 to 6 |
| ibex | 5540 to 5540 | 5287 to 5287 | 17 to 17 |

Carry4 on both target designs: 54 to 0. AIG depth (`depth` in the
FLOW lines): hamming 29 to 8, popcount 28 to 8. Micro counts:
popcount32 163 to 58 LUTs / 0 Carry4, hamming32 186 to 77 / 0
Carry4, `$countones`32 unchanged at 58 / 2 Carry4.

### The metric tradeoff, stated plainly

Two metrics move the other way on the two target designs, and the
brief's depth guard as literally written is not met for them:

- Effective LUTs rise: hamming 67 to 88, popcount 40 to 65.
- `lut_depth` rises: hamming 3 to 8, popcount 2 to 8.

Both metrics are blind to carry-chain cost, and that is exactly
what this change removes. The chain hid 54 Carry4 slices behind
130 route-through S LUTs: `lut_rt` subtracted the BUF S LUTs and
`lut_depth` counted only LUT levels, so the chain looked shallow
and cheap while its critical path ran through 54 Carry4s in series
(AIG depth 28/29). The tree does the work in LUTs, so every one of
its LUTs is real logic (`lut_rt` 0) and its LUT depth is the honest
combinational depth (8), which is still far shallower than the
chain's AIG depth. The tree wins on every physically counted
measure: packed LUTs (197 to 88, 170 to 65), Carry4 (54 to 0),
slices (about 54 to about 22), and AIG depth (28/29 to 8). It also
meets the session's carry-count target for the popcount micro unit
(0 Carry4, matching Vivado's tree; the chain's 54 did not). The
change is shipped on this branch with the tradeoff recorded here;
whether the line advances on it is the main agent's call, and the
guard is flagged, not hidden.

### Guards (on the committed code tree 8033a917; the docs commit is markdown-only)

- helion-sv 475/0 across 22 `test result:` lines, log
  `~/workspace/frontend2-sv.log` (exit 0, 0 FAILED lines). Lib
  320/0; `v2_xilinx_mapping` 16/0 (14 base + 2 new). Both new
  tests individually ok, as are all 4 G127 tests.
- helion-vhdl 62/0, log `~/workspace/frontend2-vhdl.log`.
- helion-lib 20/0, log `~/workspace/frontend2-lib.log`.
- helion-ir 44/0, log `~/workspace/frontend2-ir.log`.
- svcheck and x7v honestly blocked on this VM (no verilator 5.x,
  no prjxray DB); do not claim them.

### Tests

- `manual_popcount32_is_a_lut_tree`: 58 LUTs / 0 Carry4, plus
  helion-sim values over 8 patterns (0, 1, top bit, all ones,
  alternating, 0x12345678, 0xdeadbeef) against `count_ones`. The
  outputs are LUT outputs, so no Carry4 sampler gap applies.
- `manual_hamming32_is_a_lut_tree`: 77 LUTs / 0 Carry4, plus
  helion-sim values over 6 (a, b) pairs against `(a ^ b).count_ones()`.

### Residuals

- Hamming micro is 77 LUTs, not the zb G127 62: the v2 mapper
  materializes about half the XOR leaves as separate LUTs instead
  of absorbing them into the full-adder LUTs. Pinned as 77; closing
  the 15-LUT gap is mapper cover work, not this lane.
- `$countones` does not take the Wallace path: `exec.rs` wraps
  each pair in a `zext` (`Concat`), so the walker meets a wide
  `Concat` leaf whose upper bits are real values and rejects the
  tree. It is already at the Wallace count (58 LUTs), so this is
  only 2 Carry4s; unwrapping zero-extensions in the matcher is a
  follow-up, not done here.
- The zb full `h_hamming` 714 LUTs (612 `u_wshare`) is a zb-side
  artifact, out of scope; v2 is already far better there.
- The Vivado 63/60 figures for h_hamming/h_popcount in the STATUS
  ABC table are unsourced (no vivado.json entry); no ratio is
  claimed for either design until a sourced Vivado number exists.
- Procedural-loop popcount still 0 cells (G127 residual, unchanged).

## Shifter lane: one-hot rotate muxes as barrel shifters (Nov 28, 2026)

Base fm/qor-size-4.5 at 2fdc7c46. Branch fm/qor-size-4.5-shifter.
Code commit 78bd3b83 (docs: this section). Scope: synth/inference/
mapping only (`crates/helion-sv/src/v2/lower.rs`, `Blaster`, plus six
tests in `crates/helion-sv/tests/v2_xilinx_mapping.rs`); no timing,
place, or route code.

### Cause (verified on the base tip before fixing)

`ip/h_rot_mm/h_rot_mm.v` is a 32-bit rotate by a 5-bit amount written
as a 32-way one-hot mux per bit, twice: `rol` (32 arms
`{32{n==k}} & rotated d`) and `ror` (same, right), selected by
`rot_w = dir_r ? ror : rol`, registered into `result` on a go pulse,
with MMIO regs (data_r, amt_r, dir_r, do_rot, result, mm_rdata).
Measured on the base tip with a TEMP probe
(`crates/helion-xilinx7/tests/shifter_flow.rs`, deleted; logs
`~/workspace/shifter-flow-base.log` and `~/workspace/shifter-micros.log`):

- Full `h_rot_mm` (v2 flow): 1301 packed LUTs / 103 FFs / 0 Carry4 /
  0 DSP / lut_depth 4. Resynthesis finds 0 cones there and its sweep
  skips over 512 LUTs. The mapper had already taken it 1489 to 1301.
- Combinational micro, both directions one-hot: 1266 LUTs.
  Rol-only one-hot: 696. Ror-only one-hot: 696. The 32 equality
  compares alone are 32 LUTs; the rest is the 32-way mux per bit.
- A plain barrel shifter is 5 stages x 32 bits = 160 LUTs, and a
  single-direction shift-op form measures 169. The CPU lane's
  barrel-shifter micro measured 160, exactly ideal, so the v2 front
  end lowers shift operators fine: the gap is the one-hot form, not
  shift recognition. The ABC experiment called it a structure gap
  (32-way mux, not a barrel shifter; ABC 1346, Yosys 1258, neither
  recovers it).
- The DAG shape, dumped from `Blaster::bit` (TEMP debug, removed):
  a left-deep Or tree of 32 `And(perm, mask)` arms, where the mask
  is `Concat([Eq(sel, k); 32])` and the perm is `data` itself (k=0)
  or a two-part concat of slices of one bus. That shape is what the
  matcher below is written against, not the source text.
- Vivado 199 for h_rot_mm is as recorded in the ABC table; it is NOT
  in `tools/qor/vivado.json` (designs: blinky, pico, ibex,
  bram_fill, dsp_fill_prims, mmcm), so no ratio is claimed as
  verified. The structural argument stands on its own: one fused
  bidirectional shifter is 160 LUTs and the MMIO around it is about
  39, so 199 is the structural floor for this RTL.

### What moved and why

`Blaster::bit` in `v2/lower.rs` now recognises a whole-RHS one-hot
rotate mux, mirroring the frontend2 popcount pre-step: an `Or` tree
of `replicate(sel == k) & rotate(data, k)` arms, one arm per `k` in
`0..w`, all over the same `(data, sel)` and the same direction, with
the selector exactly `log2(w)` bits wide, lowered as a barrel
shifter (`rotate_barrel`, one LUT6 per bit per stage). A
`Mux(dir, ror, rol)` over the same `(data, sel)` with opposite
directions shares one fused bidirectional shifter: each stage bit is
one 5-input function of the stage select, `dir`, the bit, and its
two rotated sources, so the mapper covers it as one LUT6. The
`whole` map is read by the `Op::Or` and `Op::Mux` arms, the same
pattern as the Add arms. Two matcher subtleties, both found by
measurement on the micro forms, not by reasoning:

- The k=16 arm (and k=0) is direction-neutral: a left rotate by 16
  and a right rotate by 16 are the same function, so the perm matches
  the left check and the arm must not break direction agreement.
  Before this fix ror-only stayed at 696 while rol-only went to 96.
- The `And` operand order varies by construction (mask first in one
  tree, perm first in the other), so the arm matcher must try both
  orders without bailing on the first: a `?` inside the order loop
  returned None for the whole arm when the mask was second. Before
  this fix the fused form measured 792 (one barrel plus one one-hot)
  instead of 160.

Micro counts after the fix (combinational, v2 front end): rol-only
696 to 96, ror-only 696 to 96, both directions one-hot 1266 to 160.
The single-direction 96 (not 160) is the mapper pair-merging two
stages into one 4:1 mux LUT6 per bit; the fused 160 cannot
pair-merge (two fused stages need 7 inputs). The shift-op forms are
unchanged (both directions 363, rol-only 169): they build two
separate shifters plus a direction mux, and this lane does not fuse
shift operators, only the one-hot form.

### Per-design table (base 2fdc7c46 to tip 78bd3b83; packed / effective / lut_depth)

| design | before | after | Carry4 | Vivado | ratio |
| --- | --- | --- | --- | --- | --- |
| h_rot_mm | 1301 / 1301 / 4 | 199 / 199 / 3 | 0 | 199* | 1.00x* |
| carry_add_sub_cmp | 158 / 158 / 3 | 158 / 158 / 3 | 0 | - | - |
| zedboard_mmcm | 155 / 39 / 3 | 155 / 39 / 3 | 33 | 37 | 1.05x |
| h_hamming | 88 / 88 / 8 | 88 / 88 / 8 | 0 | - | - |
| h_iir_biquad | 174 / 174 / 1 | 174 / 174 / 1 | 28 | - | - |
| dsp_wide_regs | 1110 / 1110 / 1 | 1110 / 1110 / 1 | 305 | - | - |
| h_popcount | 65 / 65 / 8 | 65 / 65 / 8 | 0 | - | - |
| serv_aligner | 98 / 67 / 1 | 98 / 67 / 1 | 8 | - | - |
| dsp_comb | 82 / 70 / 2 | 82 / 70 / 2 | 15 | - | - |
| h_mask_gen | 345 / 345 / 4 | 345 / 345 / 4 | 0 | - | - |
| pico | 1405 / 1375 / 6 | 1405 / 1375 / 6 | 74 | 877 | 1.57x |
| ibex | 5540 / 5287 / 17 | 5540 / 5287 / 17 | 107 | 3532 | 1.50x |

* Vivado 199 for h_rot_mm is the ABC-table figure, not in
vivado.json; the 1.00x is a match against that recorded figure, not
a verified Vivado parity claim. Only h_rot_mm moves; the other 11
designs are byte-identical on packed, effective, lut_depth, FF, and
Carry4. h_rot_mm depth 4 to 3 (the barrel shifter is shallower than
the 32-way mux tree); no other depth moves. The tip FLOW lines in
`~/workspace/shifter-flow-tip.log` (committed tree) are
byte-identical to the pre-commit fix run
`~/workspace/shifter-flow-fix2.log`.

### Guards (on the committed tree 78bd3b83)

- helion-sv: 481 passed / 0 failed across 22 targets
  (baseline 475 plus 6 new tests), log
  `~/workspace/shifter-sv-committed.log`. All 6 new tests
  individually ok (4 value-checked, 2 negative gates).
- helion-vhdl: 62 passed / 0 failed, log
  `~/workspace/shifter-vhdl-committed.log`.
- helion-lib: 20 passed / 0 failed, log
  `~/workspace/shifter-lib-committed.log`.
- helion-ir: 44 passed / 0 failed, log
  `~/workspace/shifter-ir-committed.log`.
- svcheck and x7v honestly blocked on this VM (no verilator 5.x,
  no prjxray DB); not claimed.
- 0 em dashes in the diff.

### Tests

Six new tests in `crates/helion-sv/tests/v2_xilinx_mapping.rs`,
following the frontend2 pattern (`synth()` helper,
`bit_blast_ports`, `helion_sim::Sim` value checks):

- `one_hot_rol32_is_a_barrel_shifter`: 96 LUTs / 0 Carry4, values
  exact over 8 `(d, n)` pairs including the k=16 half turn.
- `one_hot_ror32_is_a_barrel_shifter`: 96 LUTs / 0 Carry4, values
  exact over 8 pairs.
- `one_hot_bidirectional_rotate_is_one_fused_shifter`: 160 LUTs /
  0 Carry4, values exact over 12 `(d, n, dir)` pairs, both
  directions.
- `one_hot_rol8_is_a_barrel_shifter`: 16 LUTs / 0 Carry4, values
  exact over 7 pairs (pins the width generality).
- `incomplete_one_hot_rotate_is_not_a_barrel_shifter`: 633 LUTs
  (a 31-arm mux stays one-hot; pins the arm-count gate).
- `wide_selector_one_hot_rotate_is_not_a_barrel_shifter`: 640 LUTs
  (a 32-bit rotate driven by a 6-bit selector stays one-hot; pins
  the selector-width gate).

### Residuals

- The fused shifter is 160 LUTs while two single-direction
  shifters would be 96 + 96 = 192 plus a 32-LUT direction mux =
  224: the fused form wins, but a single-direction rotate is 96,
  not 160, because the mapper pair-merges its stages. No further
  gain is available from stage merging in the fused form (two fused
  stages need 7 inputs).
- Shift operators are not fused: `(d << n) | (d >> (32 - n))`
  still builds two shifters (363 for both directions). Fusing
  shift-op rotates is a separate matcher, not done here.
- The Vivado 199 figure for h_rot_mm remains unverified (not in
  vivado.json); the 199-to-199 equality is a match against the
  recorded ABC-table figure, not a verified Vivado parity claim.
- The `enable()` walk visits the rol/ror arms before `bit()` on the
  fused mux, so single-direction barrel shifters are built for both
  arms and then discarded when the fused shifter is used; they are
  dead AIG nodes and the mapper drops them (the 199 total proves it:
  160 fused + about 39 MMIO, with no single-shifter LUTs in the
  netlist). The pre-fix MMIO delta was 35 (1301 - 1266); the
  post-fix rest is about 39 (199 - 160), the 4-LUT difference is the
  enable muxing around the new shifter outputs, not separately
  measured.

## Carry lane: VHDL add/sub/compare must reach the v2 carry chains (Nov 28, 2026)

Base fm/qor-size-4.5 at d08bf97d. Branch fm/qor-size-4.5-carry.
Code commit a31bd637 (docs: this section). Scope: synth-only (one
line in `crates/helion-xilinx7/src/xdc_flow.rs` plus three flow tests
in `crates/helion-xilinx7/tests/vhdl_carry_flow.rs`); no timing,
place, or route code; the frozen zb front end is NOT edited.

### Cause (verified on the base tip before fixing)

`tools/x7v/tests/micro_vhdl/carry_add_sub_cmp.vhd` is a 16-bit
add/sub/compare: registers a, b (16-bit, shifted in from sw),
s = a + b, d = a - b, lt = (a < b), led an xor-fold of s and d bytes
or d high byte when lt. Measured on the base tip with TEMP probes
(`crates/helion-xilinx7/tests/carry_probe.rs`, deleted; logs
`~/workspace/carry-probe.log` and `~/workspace/carry-probe2.log`):

- Full design through the v2 flow: 158 packed LUTs / 65 FFs /
  0 Carry4 / 0 DSP / lut_depth 3.
- The equivalent hand-written SV through the same flow: 42 packed
  LUTs / 65 FFs / 9 Carry4 / lut_depth 1. Same registers, same
  operations, 116 fewer LUTs. The gap is at the VHDL translation
  boundary, not in the v2 chain lowering.
- Per-op VHDL micros (same register shape): add-only 83 LUTs /
  0 Carry4 / depth 3, sub-only 82 / 0 / 3. With the translator flag
  set, add-only is 24 / 4 / 1 and sub-only 25 / 5 / 1, identical to
  the SV per-op micros. The deltas (59 + 57 = 116) exactly equal the
  full-design saving, so the whole gap is the add and the sub. The
  compare rides the sub chain: the full SV design has 9 Carry4
  (4 add + 5 sub), no separate compare chain.
- The translated SV proves the mechanism in text. Flag off, the
  translator emits 424 lines of per-bit gate soup (`hv_t31 =
  hv_r0[0] ^ hv_r1[0]`, `hv_t32 = hv_r0[0] & hv_r1[0]`, ...): the
  Kogge-Stone prefix adder expanded to 1-bit gates, with no
  word-level `+` anywhere. Flag on, it emits 32 lines with
  word-level ops (`hv_t29 = hv_r0 + hv_r1` and the 18-bit
  concat-add for the sub).

The mechanism is two independent carry flags. `synth_v2` set only
the SV-side flag (`helion_sv::v2::dag::set_carry_arith`, line 75);
the translator has its own (`CARRY_ARITH` in
`crates/zb/helion-vhdl/src/v2/dag.rs`, thread-local, default
false), and only `synth_zb` set it (line 53). With the flag off,
`dag::add()` for width over 4 lowers to `prefix_add` and `sub()` to
`prefix_add(a, ~b, 1)`, so v2 never sees a word-level op to chain.
The fix is one line in `synth_v2`, mirroring `synth_zb` and
honouring the same `HELION_NO_CARRY` escape hatch:
`helion_zb_front::set_carry_arith(std::env::var("HELION_NO_CARRY").is_err())`.

### Per-design table (base d08bf97d to tip a31bd637; packed / effective / lut_depth)

| design | before | after | Carry4 | Vivado | ratio |
| --- | --- | --- | --- | --- | --- |
| h_rot_mm | 199 / 199 / 3 | 199 / 199 / 3 | 0 | 199* | 1.00x* |
| carry_add_sub_cmp | 158 / 158 / 3 | 42 / 42 / 1 | 9 | 44* | 0.95x* |
| zedboard_mmcm | 155 / 39 / 3 | 155 / 39 / 3 | 33 | 37 | 1.05x |
| h_hamming | 88 / 88 / 8 | 88 / 88 / 8 | 0 | - | - |
| h_iir_biquad | 174 / 174 / 1 | 174 / 174 / 1 | 28 | - | - |
| dsp_wide_regs | 1110 / 1110 / 1 | 1110 / 1110 / 1 | 305 | - | - |
| h_popcount | 65 / 65 / 8 | 65 / 65 / 8 | 0 | - | - |
| serv_aligner | 98 / 67 / 1 | 98 / 67 / 1 | 8 | - | - |
| dsp_comb | 82 / 70 / 2 | 82 / 70 / 2 | 15 | - | - |
| h_mask_gen | 345 / 345 / 4 | 345 / 345 / 4 | 0 | - | - |
| pico | 1405 / 1375 / 6 | 1405 / 1375 / 6 | 74 | 877 | 1.57x |
| ibex | 5540 / 5287 / 17 | 5540 / 5287 / 17 | 107 | 3532 | 1.50x |

* Vivado 44 for carry_add_sub_cmp and 199 for h_rot_mm are the
ABC-table figures, not in vivado.json (designs: blinky, pico, ibex,
bram_fill, dsp_fill_prims, mmcm), so the ratios are matches against
those recorded figures, not verified Vivado parity claims. The
structural case stands on its own: the VHDL design now lands on
exactly the same counts as the hand-written SV equivalent (42
packed, 9 Carry4, 65 FFs, depth 1), and 42 is the structural floor
for this RTL through the v2 flow. Only carry_add_sub_cmp moves; the
other 11 designs are byte-identical on packed, effective, lut_depth,
FF, and Carry4. carry depth 3 to 1; no other depth moves. The tip
FLOW lines are in `~/workspace/carry-flow-tip.log` (TEMP probe
`crates/helion-xilinx7/tests/carry_flow.rs`, deleted).

### Guards (on the committed tree a31bd637)

- helion-sv: 481 passed / 0 failed across 22 targets (baseline,
  unchanged; the new tests live in helion-xilinx7), log
  `~/workspace/carry-sv-committed.log`.
- helion-vhdl: 62 passed / 0 failed, log
  `~/workspace/carry-vhdl-committed.log`.
- helion-lib: 20 passed / 0 failed, log
  `~/workspace/carry-lib-committed.log`.
- helion-ir: 44 passed / 0 failed, log
  `~/workspace/carry-ir-committed.log`.
- helion-xilinx7 `vhdl_carry_flow`: 3 passed / 0 failed (the new
  tests), log `~/workspace/carry-xilinx7-committed.log`.
- svcheck and x7v honestly blocked on this VM (no verilator 5.x,
  no prjxray DB); not claimed.
- 0 em dashes in the diff.

### Tests

Three new tests in `crates/helion-xilinx7/tests/vhdl_carry_flow.rs`,
each running `xdc_flow::synth` (v2) plus `pack::pack` and pinning
packed LUTs, Carry4, lut_depth, and FFs:

- `carry_add_sub_cmp_uses_carry4`: 42 / 9 / 1 / 65 (was 158 / 0 /
  3 / 65).
- `vhdl_add_only_uses_carry4`: 24 / 4 / 1 / 48 (was 83 / 0 / 3 /
  48).
- `vhdl_sub_only_uses_carry4`: 25 / 5 / 1 / 48 (was 82 / 0 / 3 /
  48).

### Sim value check: blocked by the pre-existing helion-sim Carry4 gaps

A helion-sim value check was attempted on the combinational form
(s, d, lt as outputs) of the flag-on translated design, against a
Rust model over 6 vectors (TEMP probe
`crates/helion-xilinx7/tests/carry_sim_probe.rs`, deleted; logs
`~/workspace/carry-sim-probe.log` and
`~/workspace/carry-sim-probe2.log`). It reads wrong in exactly the
documented gap pattern: the carry-in / CO-to-CI chain reads as 0
(0xff + 0x55 reads 0x0044, wrong in bits 4 and 8; 0x8000 - 0x0001
reads 0x7ffe, bit 0 wrong from the CYINIT carry-in) and lt sticks
at 1. The control is decisive: the hand-written SV equivalent,
through the same v2 chain, synthesises to identical counts (9
Carry4, 34 LUTs) and the sim misreads it BYTE-IDENTICALLY on all 6
vectors. The failure is the pre-existing helion-sim gap (gaps 1
and 2 from the frontend2 lane: `pin_net_value` false for Carry4
O-driven nets; CO-to-CI chain reads as 0), not this lane's fix.
No sim test is committed because it would fail on the sim gap, not
on the netlist. The function is pinned structurally instead: the
translated SV carries the word-level ops, and the VHDL design lands
on exactly the SV equivalent's counts. Fixing the sim sampler is
helion-sim scope, outside this lane.

### Residuals

- The compare (a < b) rides the sub chain; there is no separate
  compare chain to pin. A VHDL compare-only micro collapses to
  1 LUT in both flag states because its led mux has two constant-0
  branches (s and d unassigned in the micro), so it measures
  nothing; not committed as a test.
- The zb translator's `CARRY_ARITH` flag still defaults false;
  only the two flow entry points (`synth_zb`, `synth_v2`) set it.
  Any future flow entry that calls `helion_zb_front::vhdl_to_sv`
  directly must set it too.
- The `helion-vhdl` crate (`map_vhdl`) has its own separate
  translator implementation and is unaffected by this fix; it never
  goes through the zb flag.
- Standing residuals from the tip, unchanged by this lane:
  `$countones` does not take the Wallace path; procedural-loop
  popcount still 0 cells; x-const subtractions still ripple;
  RegFileLatch still fails and drops to zb; single-cycle Ibex uses
  3 DSPs vs Vivado 1; shift-op rotates not fused.

## MUXF mapping status (this lane, Nov 28, 2026)

### The cause, proven by measurement (not assumed)

The CPUs lane estimated MUXF mapping at about 128 LUTs on Ibex
(about 2 percent), about 2 LUTs per bit-port on the regfile read-mux
cloud. The prove-first probe (TEMP
`crates/helion-xilinx7/tests/muxf_flow.rs`, later committed as the
FLOW pin test; logs `~/workspace/muxf-probe.log` and
`~/workspace/muxf-flow-base.log`) found the pass already exists:
`pack_muxf7_muxf8_trees` in `crates/helion-ir/src/datapath_extract.rs`
(added in commit bc17e5de, unit-tested in
`crates/helion-ir/tests/datapath_carry_mux_alu.rs`) has NO callers in
any flow. A second MUXF mechanism,
`Design::decompose_wide_cone_muxf` in `crates/helion-ir/src/opt.rs`,
is likewise only called from its unit test.

Applying the existing pass to each design's post-synth network found
candidates on 3 of the 12 designs only: rot_mm 64 pass-1 sites, pico
10 sites plus 1 pass-2 promotion, ibex 154 sites plus 25 pass-2
promotions. The other 9 designs have zero mux candidates at all.

Wiring the pass in as-is would REGRESS. `pack()` in
`crates/helion-xilinx7/src/pack.rs` dispatches on `cell.kind`, and a
`CellKind::Lut6` cell is always packed as a PackedLut regardless of
its PRIM attr. The MUXF7/MUXF8 arms in `pack_blackbox_primitive`
only fire for `CellKind::BlackBox { module: "MUXF7"/"MUXF8" }`, which
nothing creates. The probe proved it: rot_mm +128, pico +20, ibex
+308 packed LUTs, rot_mm depth 3 to 4, `muxfs_packed=0` everywhere.
A second disconnect: pin convention. `pack_muxf` reads I0/I1/S/O, but
the IR pass connects the select to I2 (I0/I1/I2/O, Lut6-style pins).

The downstream stack already supports MUXF once the cells reach it:
pack packs PRIM MUXF7/8 into `out.muxfs` (separate from `out.luts`);
place co-locates MUXF8 trees (`place_muxf_trees`,
`place_f7_inputs`); emit emits F7AMUX/F7BMUX/F8MUX FASM;
vivado_export handles `packed.muxfs`.

### The fix (three points, narrow)

1. `crates/helion-xilinx7/src/pack.rs`, Lut6 arm of `pack()`: if
   `cell.is_muxf()`, build a PackedMuxf from I0/I1/I2-as-select/O
   into `out.muxfs` instead of `out.luts`. The `continue` skips
   nothing else: the match is the loop body's last statement.
2. `crates/helion-ir/src/opt.rs`, `compute_lut_depths`: a MUXF cell
   is a dedicated slice multiplexer, not a LUT, so it adds no LUT
   level. In dfs_arr a MUXF cell's arrival is its max fanin arrival
   with no +1; in dfs_rev the +1 per fanout hop applies only for
   non-MUXF fanouts. `compute_lut_depths` feeds `max_lut_depth` and
   `phys_opt_retime`; retiming is not called in the v2 flow (only its
   own unit tests call it), and no existing design has MUXF cells, so
   baselines do not move.
3. `crates/helion-sv/src/v2/mod.rs`, `run()`: after
   `resynth::apply`, call `helion_ir::pack_muxf7_muxf8_trees`. New
   `Synth.muxf` field (`MuxPackStats`); `st.luts` is recomputed to
   count only non-MUXF Lut6 cells. `crates/helion-xilinx7/src/xdc_flow.rs`
   logs a `zedbit muxf:` line mirroring the resynth line.

The pass is idempotent: a second application finds 0 MUXF7 / 0 MUXF8
on all 12 designs with identical packed counts and depth (test
`muxf_probe`).

### Per-design table (packed / effective / lut_depth, 8fe619c0 to tip)

| design | packed | effective | depth | muxfs | Vivado | ratio |
|--------|--------|-----------|-------|-------|--------|-------|
| h_rot_mm | 199 to 135 | 199 to 135 | 3 to 2 | 0 to 192 | 199* | 1.00x* to 0.68x* |
| carry_add_sub_cmp | 42 to 42 | 42 to 42 | 1 to 1 | 0 to 0 | 44* | 0.95x* |
| zedboard_mmcm | 155 to 155 | 39 to 39 | 3 to 3 | 0 to 0 | 37 | 4.19x packed / 1.05x effective |
| h_hamming | 88 to 88 | 88 to 88 | 8 to 8 | 0 to 0 | | |
| h_iir_biquad | 174 to 174 | 174 to 174 | 1 to 1 | 0 to 0 | | |
| dsp_wide_regs | 1110 to 1110 | 1110 to 1110 | 1 to 1 | 0 to 0 | | |
| h_popcount | 65 to 65 | 65 to 65 | 8 to 8 | 0 to 0 | | |
| serv_aligner | 98 to 98 | 67 to 67 | 1 to 1 | 0 to 0 | | |
| dsp_comb | 82 to 82 | 70 to 70 | 2 to 2 | 0 to 0 | | |
| h_mask_gen | 345 to 345 | 345 to 345 | 4 to 4 | 0 to 0 | | |
| pico | 1405 to 1394 | 1375 to 1364 | 6 to 6 | 0 to 31 | 877 | 1.60x to 1.59x |
| ibex | 5540 to 5361 | 5287 to 5108 | 17 to 17 | 0 to 487 | 3532 | 1.57x to 1.52x |

\* Vivado 199 for h_rot_mm and 44 for carry_add_sub_cmp are ABC-table
figures, NOT in vivado.json; ratios against them are matches against
recorded figures, not verified parity. MUXF counts are reported
alongside packed LUTs because Vivado's LUT counts already reflect its
own MUXF usage, which is unknown for the ABC-table figures.

Site counts behind the moved designs (from the probe): rot_mm 64
pass-1 sites, 0 pass-2; pico 10 pass-1 sites, 1 pass-2 level-0
promotion; ibex 154 pass-1 sites, 25 pass-2 level-0 promotions. The
S-driver hazard did not materialize: no pack error on any design
(a MUXF output feeding a Carry4 S net would break
`fracture_adder_luts`).

### Front-end pins that moved (v2_xilinx_mapping.rs, non-hard elaboration)

- ibex 6,255 to 6,074; pico 2,211 to 2,073; rot_mm 1,301 to 135.
- rol32/ror32: total Lut6-kind 96 to 160 (32 pass-1 sites add 2 cells
  each); packable 64, MUXF 96 (64 F7 + 32 F8). wide_case: total 705
  to 961, packable 577, MUXF 384 (256 F7 + 128 F8).
- Hard mode vs non-hard: the flow runs `set_hard(true)`; pico sees
  21 MUXF7 + 10 MUXF8 in the flow against 276 + 138 in the non-hard
  elaboration pinned by the mapping tests. The QoR table uses the
  flow (hard) numbers.
- Fused bidirectional rotate unchanged at 160 total LUTs: no clean
  mux roots there, the direction select is fused into the LUTs.

### Why small SV muxes do not promote (mapper cover)

The area-flow cover re-covers small mux cones globally, so no small
SV mux survives as a clean mux LUT for the pass to promote. Measured
by dumping the netlist (TEMP probes, deleted):
a 4:1 mux with 2-input arms folds to one LUT per bit; with 4-input
arms it still folds (4 data + 2 select = 6 inputs); with 5-input
arms the cover inverts one arm and compensates in the root, so the
root is not a pure 4:1 mux and the pass correctly leaves it alone.
A 2:1 mux with 6-input arms is likewise re-covered as 3 LUTs in a
non-mux decomposition. The pass only fires where the mux structure
survives the mapper (wide, shared muxes in real designs). This is a
property of the pass's exact functional classifiers, not a bug: the
classifiers accept a mux only when a cofactor equals exactly one data
pin, never its complement.

### Sim value check

The sim path through promoted cells is pinned, not the full moved
designs. helion-sim evaluates a promoted MUXF cell as a Lut6 with
MUX2_INIT (select on I2); test
`two_to_one_mux_with_lut_arms_promotes_to_muxf`
(`crates/helion-sv/tests/v2_xilinx_mapping.rs`) builds the 2:1 mux
network directly in IR (8 bits, 6-input AND/OR arms), promotes all
8 roots to MUXF7, and sim-checks 4 vectors times both select values.
Note the MUX2_INIT convention, sel ? I1 : I0: the sel=0 arm goes on
I0 and the sel=1 arm on I1 (an early version of this test wired them
backwards and the sim correctly returned the swapped function).
helion-sim also has a separate MUXF model (`classify_muxf_cell` in
`crates/helion-sim/src/fast.rs`: BlackBox MUXF7/8 or
primitive/type/bel_type attrs, select on S) that the pass's Lut6-kind
cells do NOT use; they take the plain-LUT path. Do not confuse the
two. The IR unit test pins truth tables over all 16 input combos for
both the 2:1 cascade and the 4:1 forms, and the rol32/ror32/wide_case
sim checks in the mapping tests now run on designs whose muxes
promoted (96 / 96 / 384 MUXF cells) and pass. No per-design sim run
was done on rot_mm, pico, or ibex: rot_mm needs its MMIO bus protocol
driven, and pico/ibex hit the pre-existing helion-sim Carry4 gaps 1
and 2 for chained designs (same gap the carry lane's control proved).
The pass is function-preserving by construction (it rewrites only
cells whose truth table is exactly a mux, into the same mux function
in dedicated hardware), and the FLOW counts are pinned.

### Guards

- helion-sv 482/0 (481 baseline + 1 new sim test), log
  `~/workspace/muxf-guard-sv3.log`. The first full run showed 3
  failures, all count pins the pass legitimately moves (rol32,
  ror32, wide_case); all three were re-pinned with the cause, and
  the re-run is green. Note: that first run executed only 19 of 21
  test binaries (wide_cone_secded and wire_copy_assign compiled but
  did not run, 9 tests); both pass standalone (5/0 and 4/0) and the
  green re-run executed all 21.
- helion-vhdl 62/0, log `~/workspace/muxf-guard-vhdl.log`.
- helion-lib 20/0, log `~/workspace/muxf-guard-lib.log`.
- helion-ir 45/0 (44 baseline + 1 new depth test), log
  `~/workspace/muxf-guard-ir2.log`. The 4 lib warnings in the log
  are pre-existing (power_opt unused import, cell_index never used,
  out_net never read, promoted_Chains snake case), none from this
  lane.
- helion-xilinx7 lib unittests 169 passed / 4 failed, all 4
  environmental, not this lane: 3 fail on the missing prjxray DB file
  (`/home/hatch/workspace/xilinx-dbsrc/zynq7/timings/PSS2.sdf: No
  such file or directory`; the `timings/` directory does not exist on
  this VM) and 1 on the DB holding only 2 parts (`unknown part
  xc7a100tcsg324-1`). Log `~/workspace/muxf-guard-x7.log`. Flow
  tests: muxf_flow 2/0 (the 12-design pin table plus idempotency),
  pico_acceptance 1/0, vhdl_carry_flow 3/0, z020_flow_smoke 1/0,
  e2e_smoke 1/0; logs `~/workspace/muxf-guard-x7flow.log`,
  `~/workspace/muxf-guard-x7int.log`,
  `~/workspace/muxf-guard-x7smoke.log`. The full `-p helion-xilinx7`
  run executes only the lib binary (cargo stops scheduling further
  targets after the lib failures), so the integration files were run
  explicitly by name.
- lut_depth: no regressions (rot_mm 3 to 2 improved; all others
  unchanged).
- svcheck and x7v honestly blocked on this VM (no verilator 5.x, no
  prjxray DB); do not claim them.

### Residuals

- The pass fires only where the mapper preserves mux structure.
  Teaching it to recognize inverted-arm muxes (a cofactor equal to
  the complement of a data pin) would need inversion handling in the
  MUXF emission and is out of scope for this lane.
- The CPUs 1.2x targets are still NOT met (pico 1.59x, ibex 1.52x).
  Largest remaining mechanism is still dual-output LUT6_2 packing,
  BLOCKED on place/route O5 driver-net support, DeepSeek's
  territory.
- Next in recorded order: the h_mask_gen probe is done (see the
  maskgen section below); next are the small unexamined probes (81
  Ibex init-0 LUTs, Pico operand-mux cones).
- Standing residuals from the tip, unchanged by this lane:
  `$countones` does not take the Wallace path; procedural-loop
  popcount still 0 cells; x-const subtractions still ripple;
  RegFileLatch still fails and drops to zb; single-cycle Ibex uses
  3 DSPs vs Vivado 1; shift-op rotates not fused.

## h_mask_gen probe status (this lane, Nov 29, 2026)

### The cause, proven by measurement (not assumed)

`h_mask_gen` is a one-hot mux forest, not a shifter, to the mapper.
`ones` is a 33-way OR of `(width_r == k)` and `k`-ones constants;
`shifted` is a 32-way OR of `(off == k)` and `(ones << k)`; the mask
is registered. Cone split on the cbf29bb4 tip (TEMP
`crates/helion-xilinx7/tests/maskgen_probe.rs`, log
`~/workspace/maskgen-probe.log`): `ones` (width-only leaves) 31 LUTs,
`shift` (offset-involving leaves) 309 LUTs, load path 3, other 2;
per-bit mask cones grow from 2 LUTs (mask_0) to 76 (mask_30); union
341 LUTs. The `ones` cone was already optimal; the whole gap was the
shift cone.

The resynthesis sweep burns its 64-query budget there with 0 merges
because it refutes candidate equivalences one by one: on the base
network consts=0, equiv=0, inverted=0, unsat=0, cex=32, unknown=8,
budget_hit=true. There is nothing equivalent to merge in a mux
forest, and cut-based mapping cannot invent barrel-shifter stage
signals: the five stage-select muxes per bit do not exist in the
network, so no cover can find them.

The shifter lane's recognizer (`RotateSpec` in
`crates/helion-sv/src/v2/lower.rs`) rejected `shifted` at exactly one
gate: `rotate_arm` required both concat parts to be slices of the
same data bus, but a shift's zero-fill part is a constant, not a
slice. Every other gate passed: 32 arms, a full select, consistent
direction.

### The fix (one gate, narrow)

`RotateSpec` gained a `shift: bool` field. `rotate_arm` now returns
`(sel, k, data, Option<bool> left, Option<bool> shift)` and accepts a
two-part concat with one data slice and one all-zero constant fill:
zeros below the data is a left shift by k, zeros above it a right
shift by k, direction read off the layout. `rotate_mux` tracks shift
agreement across arms and never mixes rotate and shift arms;
`fused_rotate` requires shift agreement; `rotate_barrel` takes a
shift flag and zero-fills out-of-range reads instead of wrapping.
`bit()` passes shift through at both call sites. New `is_zero_const`
helper built on `const_bit`. The k == 0 arm still carries no
direction or shift opinion, as before.

### Per-design table (packed / effective / lut_depth, cbf29bb4 to tip)

| design | packed | effective | depth | muxfs | Vivado | ratio |
|--------|--------|-----------|-------|-------|--------|-------|
| h_rot_mm | 135 to 135 | 135 to 135 | 2 to 2 | 192 to 192 | 199* | 0.68x* |
| carry_add_sub_cmp | 42 to 42 | 42 to 42 | 1 to 1 | 0 to 0 | 44* | 0.95x* |
| zedboard_mmcm | 155 to 155 | 39 to 39 | 3 to 3 | 0 to 0 | 37 | 4.19x packed / 1.05x effective |
| h_hamming | 88 to 88 | 88 to 88 | 8 to 8 | 0 to 0 | | |
| h_iir_biquad | 174 to 174 | 174 to 174 | 1 to 1 | 0 to 0 | | |
| dsp_wide_regs | 1110 to 1110 | 1110 to 1110 | 1 to 1 | 0 to 0 | | |
| h_popcount | 65 to 65 | 65 to 65 | 8 to 8 | 0 to 0 | | |
| serv_aligner | 98 to 98 | 67 to 67 | 1 to 1 | 0 to 0 | | |
| dsp_comb | 82 to 82 | 70 to 70 | 2 to 2 | 0 to 0 | | |
| h_mask_gen | 345 to 95 | 345 to 95 | 4 to 4 | 0 to 107 | 137* | 2.52x* to 0.69x* |
| pico | 1394 to 1394 | 1364 to 1364 | 6 to 6 | 31 to 31 | 877 | 1.59x |
| ibex | 5361 to 5361 | 5108 to 5108 | 17 to 17 | 487 to 487 | 3532 | 1.52x |

\* Vivado 137 for h_mask_gen, 199 for h_rot_mm, and 44 for
carry_add_sub_cmp are ABC-table figures, NOT in vivado.json; ratios
against them are matches against those figures, not verified parity.
mask_gen now sits BELOW the ABC-table figure (95 vs 137) with depth
still 4 and 44 FFs unchanged. New flow log
`~/workspace/maskgen-flow.log`: `zedbit muxf: 72 MUXF7 + 35 MUXF8,
132 -> 95 packable LUTs`.

Micro-test pins (in `crates/helion-sv/tests/v2_xilinx_mapping.rs`,
all with helion-sim value checks): shl32 70 packable / 50 MUXF,
shr32 74 / 54, shl8 14 / 0, fused bidirectional shift 160 total
LUTs, 31-arm shift stays one-hot at 410. The FALSE fill folds
differently from wraparound: FALSE-filled stage muxes are ANDs, not
muxes, so fewer LUTs promote to MUXF (50 vs the rotate's 96) and the
packable count lands above the rotate's 64. Trap note: these pins
are on the canonical carry_arith-on path (the mapper keeps 24 cuts
there vs 8 off); the raw `v2::synth` path without the flag measures
differently (shl32 74, fused 214). The numbers are deterministic on
the canonical path (two identical runs).

### Guards

Code commit 6702ad28 on fm/qor-size-4.5-maskgen (0 em dashes in the
diff). Guards on the committed tree, all green: helion-sv 487/0
(482 baseline plus 5 new), helion-vhdl 62/0, lib 20/0, ir 45/0;
helion-xilinx7 lib 169/4, the same 4 environmental failures as the
cbf29bb4 tip (3 missing prjxray `PSS2.sdf`, 1 `xc7a100t` not in the
DB); muxf_flow 2/0 (the 12-design pin table plus idempotency),
pico_acceptance 1/0, vhdl_carry_flow 3/0. Logs
`~/workspace/maskgen-guard-sv.log`, `~/workspace/maskgen-guard-vhdl.log`,
`~/workspace/maskgen-guard-lib.log`, `~/workspace/maskgen-guard-ir.log`,
`~/workspace/maskgen-guard-x7.log`, `~/workspace/maskgen-guard-x7flow.log`,
`~/workspace/maskgen-guard-x7int.log`. Probe logs
`~/workspace/maskgen-probe.log`, `~/workspace/maskgen-probe2.log`
(post-fix: cones 29/168/3/2, union 198), `~/workspace/maskgen-micro2.log`
(measured pins), `~/workspace/maskgen-tests2.log`,
`~/workspace/maskgen-tests3.log`. svcheck and x7v honestly blocked
on this VM (no verilator 5.x, no prjxray DB); do not claim them.
TEMP probes (`maskgen_probe.rs`, `maskgen_micro_probe.rs`) deleted
before commit.

### Residuals

- The flow's resynth sweep still hits its 64-query budget with 0
  merges on the new 132-LUT pre-MUXF network, and a second sweep call
  on the swept network finds 8 more equivalences (202 to 194 total
  cells, budget_hit=false). The first sweep burns its budget
  refuting non-equivalent candidates before the provable ones are
  reached. This is a resynth-lane budget/cap residual, already
  recorded there (a second call finds 8 more on mmcm, not wired in),
  not a maskgen cause; left untouched.
- The shifter lane's shift-op rotates are still not fused
  (`(d<<n)|(d>>(32-n))` still builds two shifters, 363 both
  directions): that RTL is two separate `Op::Shl`/`Op::Lshr` nodes,
  not one one-hot mux, so this recognizer does not see it.
- Small SV muxes still do not promote to MUXF (area-flow cover
  re-covers them globally).
- The CPUs 1.2x targets are still NOT met (pico 1.59x, ibex 1.52x).
  Largest remaining mechanism is still dual-output LUT6_2 packing,
  BLOCKED on place/route O5 driver-net support, DeepSeek's
  territory.
- Next in recorded order: the Pico operand-mux cones (the 81 Ibex
  init-0 LUTs are resolved, see the ibex-init0 section below).
- Standing residuals from the tip, unchanged by this lane:
  `$countones` does not take the Wallace path; procedural-loop
  popcount still 0 cells; x-const subtractions still ripple;
  RegFileLatch still fails and drops to zb; single-cycle Ibex uses
  3 DSPs vs Vivado 1; shift-op rotates not fused.

## Ibex init-0 LUTs probe status (this lane, Nov 29, 2026)

### The cause, proven by measurement: already resolved by the resynthesis lane

The CPUs lane counted 81 Ibex LUTs with init
0x0000000000000000 (constant-0 functions) on the 782e052f tip
(`cpus-probe-ibex.log` line 480). Re-counted on the bf571676 tip
with a TEMP probe
(`crates/helion-xilinx7/tests/ibex_init0_probe.rs`, log
`~/workspace/ibexinit0-probe.log`): exactly 1 init-0 LUT remains
in both the IR design and the packed netlist, the front end's
shared `u_const0` (init 0, no inputs, dual). Its `const0` net
feeds 767 consumers: 355 LUT inputs, 12 FF D inputs, 2 MUXF
inputs, and 398 other pins (DSP BlackBox config pins and Carry4
DI0-DI3 pins). It is the single shared source of constant 0 for
the whole design and is required; the only way to remove it would
be tie-off support in pack/place/route, which does not exist in
this flow. Gain available: 0 LUTs. Proven negative, no code
change.

Bisection of the init-0 count across tips (TEMP count probe, logs
`~/workspace/ibexinit0-count-*.log`):

| tip | lane | IR init-0 | packed init-0 |
| 782e052f | G128-5 (CPUs count) | 81 | 81 |
| daac81b8 | mapper | 84 | 84 |
| 0d043f58 | resynthesis | 1 | 1 |
| 675f0ee1 | cpus2 / wide-case | 1 | 1 |
| bf571676 | current tip | 1 | 1 |

Mechanism: the single code commit between the mapper and
resynthesis tips (0d043f58, "wire 4-cut rewrite and SAT sweep into
the v2 flow") did it. The SAT sweep is not involved: it runs only
on networks of at most 512 LUTs and Ibex has 5558, so it is
skipped. The 4-cut rewrite (`rewrite_aig_4cut`,
`crates/helion-ir/src/fraig.rs`) kills constant LUTs two ways:
single-fanout absorption re-specializes the downstream LUT with
the constant folded into its init and sweeps the dead const LUT,
and identical-4-cut sharing merges every remaining const-0 LUT
into one representative, because `canonicalize_small_lut` drops
all don't-care inputs and every const-0 LUT canonicalizes to the
same key (init 0, no inputs). One shared const-0 LUT is the floor:
it is multi-fanout to the whole design, so absorption can never
remove it.

Notes: the mapper lane added 3 const-0 LUTs (81 to 84) before the
rewrite removed 83. The IR init-1 count is 1 at every tip from
resynthesis on; the packed init-1 count is 0 at the resynthesis
and cpus2 tips and 1 at the current tip. A follow-up name probe
(log `~/workspace/ibexinit0-const-names.log`) confirms the current
tip's two constant LUTs are the front end's shared pair:
`u_const0` (init 0, 0 inputs, out `const0`, 767 consumers) and
`u_const1` (init MAX, 0 inputs, out `const1`, 9 consumers). Both
are required; the const-1 side has the same shape as const-0, one
shared LUT feeding the design's constant-1 needs.

### Guards

No source changed in this lane (probe files were TEMP and
deleted), so the tip carries the bf571676 baselines; the probes
themselves re-verified Ibex packed at 5361 on the tip, matching
the baseline. Probe logs: `~/workspace/ibexinit0-probe.log`,
`~/workspace/ibexinit0-count-g1285.log`,
`~/workspace/ibexinit0-count-mapper.log`,
`~/workspace/ibexinit0-count-resynth.log`,
`~/workspace/ibexinit0-count-cpus2.log`,
`~/workspace/ibexinit0-const-names.log`.

### Residuals

- Next in recorded order: the Pico operand-mux cones.

## Pico operand-mux cones probe status (this lane, Nov 29, 2026)

### The cause, proven by measurement

The CPUs lane's top-3-sinks accounting for PicoRV32 (packed 1394
LUTs, 1.59x Vivado's 877) named reg_op1 184, reg_out 137, reg_op2
118, alu_out_q 94 LUTs. Per-bit cone dumps on the f42855d0 tip
(TEMP probes, logs `~/workspace/picomux-probe.log`,
`~/workspace/picomux-detail.log`) exonerate three of the four at
the structural floor:

- reg_op1 (216 LUTs / 8 Carry4, per-bit 28-34): the D mux selects
  five genuine sources (regfile read, reg_pc/0 for lui/auipc,
  adder sum for ldmem/stmem, shifted reg_op1 for the shift state,
  hold via CE). Decomposition is about 32 read-mux + 32 lui/pc +
  32 shift + 32 adder S + 32 D LUTs + about 50 shared decode,
  about 210 against 216 measured. At floor.
- The load/store address adder (`reg_op1 <= reg_op1 +
  decoded_imm`, cpu_state_stmem/ldmem) is UNCONDITIONAL and is the
  SOLE effective-address computation, not a duplicate of alu_add_sub.
- reg_op2 (118, per-bit exactly 25): about 20 shared decode +
  32x3, about 116 against 118 measured. At floor.
- reg_out (169): a wide mux over about 8 sources, presumed at
  floor (not decomposed in detail).
- alu_out_q (155 / 18 Carry4): REAL MECHANISM. The cone contains
  TWO adder chains for the single `alu_add_sub` expression
  (`instr_sub ? reg_op1 - reg_op2 : reg_op1 + reg_op2`,
  picorv32.v lines 1231/1240): an add chain (S = XOR) and a sub
  chain (S = XNOR), plus a per-bit sum mux.

Micro-benchmark (TEMP `crates/helion-sv/tests/picomux_micro.rs`,
log `~/workspace/picomux-micro.log`, front-end post-mapper Lut6
counts, carry_arith on): add 32 LUTs / 8 Carry4; sub 33 / 9;
addsub (`sub ? a-b : a+b`) 97 / 17 (= 32 + 33 chains + 32 sum
mux); addsub_eq 116 / 17; fused-manual (b2 = sub ? ~b : b; y = a
+ b2 + {31'b0, sub}) 88 / 16 (naive manual fusion does NOT work;
the front end builds two chains for the +sub). Eq alone 19 / 0.

### The fix (one chain, narrow)

`Mux(s, Add(x, y), Sub(x, y))` with the same operand pair, either
arm order, lowers to ONE carry chain: B' = y ^ s and carry-in = s,
so the chain computes a + b when s = 0 and a - b when s = 1. Each
S LUT computes a ^ b ^ s (3 inputs), DI is the a net (correct
because when S = 0, a == b ^ s, so the generate is a), and the
head Carry4 takes its carry-in from the s net on the CYINIT pin
instead of a constant. Points:

- `crates/helion-sv/src/v2/lower.rs`: `Chain` gains
  `sel: Option<Lit>`; new `chain_sel` (full width, no constant
  folds, which assume a constant carry-in) and `fused_addsub`
  matcher (hooked into `bit()`'s Mux pre-step beside
  `fused_rotate`); the writer emits the 3-input S LUT, DI = x,
  and the CYINIT pin on the head. The matcher also unwraps the
  DAG's wide-subtraction rewrite: `Dag::sub` turns `a - b` into
  `a + ~b + 1` via `carry_add_plus_one`, so the Sub arm is
  `Slice(Add(Concat([0, x, 1]), Concat([0, Not(y), 1])), 1)`;
  ambiguous shapes (both sides negated, negated minuend) fall
  back to two chains.
- The AIG `balance` remap (`lower.rs`) remaps chain xs/ys/sums
  but never knew about `sel`: the fused select kept a stale
  literal from the old AIG and the S LUTs computed garbage
  (CYINIT read `b_21`, S read `b_21 ^ a_0 ^ b_0`). Fixed by
  adding `sel` to the balance roots, the chain remap, the
  `arrive` map, and the area-recovery roots.
- `crates/helion-xilinx7/src/pack.rs`: `prim_carries` excludes
  adder carries. Without it a fused chain (head CYINIT from a
  net) is misclassified as a directly instantiated primitive,
  and route rejects it (DI0 and CYINIT both needing AX) and emit
  takes the primitive branch. No behavior change for existing
  designs: no current adder carry has a CYINIT net.
- `crates/helion-xilinx7/src/emit.rs`: the adder-carry branch
  selects AX when `cyinit_net` is a fabric net (else C0/C1/CIN
  as before). Without it the bitstream would select CIN with CI
  unconnected and the sub case would compute a - b - 1. Route
  already delivers a CYINIT net to AX for adder carries; place
  is unaffected (the chain is in `adder_carries`, so `column`
  is true either way).
- `crates/helion-sim/src/fast.rs`: the sim read a chain's
  carry-out only from the `CO3` pin, but the v2 writer wires it
  to the `CO` pin (pack reads it as CO3). Without the fallback
  every multi-group chain sims wrong past bit 3. This was a
  pre-existing gap (one of the recorded helion-sim Carry4 gaps);
  the fused chain's sim check is what exposed it.

### Per-design table (packed / effective / lut_depth, f42855d0 to tip)

| design | packed | effective | depth | Vivado |
|---|---:|---:|---:|---:|
| rot_mm | 135 | 135 | 2 | 199* |
| carry | 42 | 42 | 1 | 44* |
| mmcm | 155 | 39 | 3 | 37 |
| hamming | 88 | 88 | 8 | - |
| iir | 174 | 174 | 1 | - |
| dsp_wide_regs | 1110 | 1110 | 1 | - |
| popcount | 65 | 65 | 8 | - |
| serv | 98 | 67 | 1 | - |
| dsp_comb | 82 | 70 | 2 | - |
| mask_gen | 95 | 95 | 4 | 137* |
| pico | 1393 | 1363 | 6 | 877 |
| ibex | 5361 | 5108 | 17 | 3532 |

PicoRV32 1394 to 1393 (-1), Ibex unchanged at 5361, the other
ten byte-identical. Pico 1.59x Vivado (1393/877), Ibex 1.52x
(5361/3532); the 1.2x CPU targets are NOT met. Front-end pins
that moved (`v2_xilinx_mapping.rs`, non-hard elaboration):
PicoRV32 2073 to 2074 (the comparisons rebuild a LUT the packer
then absorbs; the packed count falls).

Why Pico nets only -1 when the micro saves 65: the ALU's
comparisons (`alu_eq = reg_op1 == reg_op2`, `alu_ltu`,
`alu_lts`) shared the old sub chain's S LUTs (the equality's
`a ^ b` and the less-thans' carry ripple). Fusing removes that
shared resource and they rebuild it. Micro with Pico's exact
comparison set: fused 86 LUTs / 26 Carry4 against the unfused
control's 118 / 26, a net -32 (the comparisons cost 33 more
when fused). The full Pico nets -1; the remaining about 31 is
in the mapper/resynthesis global cover choices on the full
design (the alu_out_q cone alone is -29, matching the micro;
the other three cones are unchanged, so about 28 LUTs grow
outside the four measured cones), not yet decomposed. Ibex is
unchanged because its ALU is a different shape: a 33-bit
operand_b_neg mux (`operand_b_neg = {operand_b_i, 1'b0} ^
{33{1'b1}}`, feeding both the adder and the bwlogic path) plus
one adder, not a Mux(Add, Sub); there is no dual chain to fuse.

### Guards (on the committed tree)

- helion-sv 491/0 (`~/workspace/picomux-guard-sv.log`, 22
  "test result:" lines; 487 baseline + 4 new addsub tests).
- helion-vhdl 62/0 (`~/workspace/picomux-guard-vhdl.log`).
- helion-lib 20/0 (`~/workspace/picomux-guard-lib.log`).
- helion-ir 45/0 (`~/workspace/picomux-guard-ir.log`).
- helion-sim 50/0 (`~/workspace/picomux-guard-sim.log`).
- helion-xilinx7 lib 170/4 (`~/workspace/picomux-guard-x7.log`;
  the 4 are the known environmental failures: 3 missing
  PSS2.sdf, 1 xc7a100t not in the prjxray DB).
- 12-design FLOW table (`~/workspace/picomux-flow.log`): all
  rows pass; pico re-pinned 1394 to 1393 (1363 effective).
- vhdl_carry_flow 3/0
  (`~/workspace/picomux-guard-carryflow.log`).
- svcheck and x7v blocked (no verilator 5.x, no prjxray DB on
  this VM), as on the tip.

### Tests (new, all in `crates/helion-sv/tests/v2_xilinx_mapping.rs`)

- `addsub_mux_is_one_fused_carry_chain`: 8 Carry4, 32 LUTs,
  sim-checked on 11 vectors (both arms, overflow, all-ones).
- `addsub_mux_swapped_arms_is_one_fused_carry_chain`: 8
  Carry4, 33 LUTs (32 S + 1 inverter for the `!sub` CYINIT
  net), sim-checked.
- `addsub_with_different_operands_stays_two_chains`: 17
  Carry4, negative control.
- `addsub_mux_with_comparisons_is_one_fused_carry_chain`: 26
  Carry4, 86 LUTs, sim-checks y and eq (see below for ltu/lts).
- `emit_adder_head_with_cyinit_net_selects_ax` (in
  `crates/helion-xilinx7/src/emit.rs`): a fabric CYINIT net on
  an adder head emits PRECYINIT.AX, not CIN.

### Sim value check

The fused chain's y and eq sim-check correctly (the CO fix in
helion-sim unblocked multi-group chain sim). ltu/lts are NOT
sim-checked: helion-sim has two further pre-existing Carry4
gaps that block them, proven on a bare comparison design with
no mux present (so the fusion cannot be involved): the sim
ignores the CYINIT attribute on plain sub-chain heads (head
carry-in reads 0), and a LUT reading a Carry4 O output can be
scheduled before the Carry4, so the comparison's NOT-of-carry-
out reads stale (bare `a < b` sims ltu = 1 for every input,
including (5, 3) where the sampled carry-out net n32 is the
correct 1). The verilate.rs Carry4 path has the same CO-pin
gap as fast.rs had (reads `CO{i}` only); it is not fixed here
because no test exercises it on this VM.

### Residuals

- Next lane candidates, in order: (1) comparison carry-out
  sharing: PROVEN NEGATIVE by this lane, see the section
  below (the fused chain's top carry-out is select-dependent
  and cannot serve `alu_ltu`/`alu_lts`; the only alternative,
  a LUT ripple, saves 11 LUTs but regresses depth 1 to 13);
  (2) Ibex B-negation fusion: fold
  the 33-bit `operand_b_neg` mux into the adder chain
  (B' = b ^ negate, carry-in = negate), accounting for the
  bwlogic path's separate use of `~b`; (3) decompose the
  remaining about 31 LUTs of mapper/resynthesis global effects
  on the full Pico (the micro says -32, the flow says -1);
  (4) the fused chain's route behavior (CYINIT net to AX, no
  DI0 conflict) is argued from the shared code path only;
  confirm end-to-end with x7v on the cluster; (5) the two
  remaining helion-sim Carry4 gaps above (CYINIT attribute,
  LUT-before-Carry4 scheduling) and the verilate.rs CO pin.

## Comparison carry-out sharing probe status (this lane, Nov 29, 2026)

PROVEN NEGATIVE, docs only, no code. The briefed mechanism (expose
the fused chain's top carry-out to `carry()` so `alu_ltu`/`alu_lts`
use it instead of rebuilding the ripple) is impossible as stated,
and the only alternative costs more in depth than it saves in LUTs.

### The cause, proven by measurement

TEMP probe `crates/helion-sv/tests/picocarryout_probe.rs`
(deleted before commit; logs `~/workspace/picocarryout-probe-tip.log`,
`~/workspace/picocarryout-probe-base.log`,
`~/workspace/picocarryout-probe-ripple.log`), front-end
post-mapper Lut6 counts, carry_arith on, all 32-bit `a`, `b`:

- Sharing premise CONFIRMED on the unfused control
  (`f42855d0`): `addsub` 97 LUTs / 17 Carry4, `addsub+ltu` 98 /
  17 (plus 1 LUT, the NOT; plus 0 Carry4). The Ult's Add node
  IS the Sub arm's Add node: `Dag::ult` returns `not(co)` of
  `carry_add_plus_one(a, ~b)`, the same interned Add node
  `Dag::sub` slices for the difference, so one chain serves
  both. `addsub+lts` is 98 / 26: lts builds its own chain
  (plus 9 Carry4) whose S LUTs merge fully into the sub
  chain's, so it costs only the NOT in LUTs.
- Fusion orphans the Ult (tip `05a025cb`): `addsub` 32 / 8,
  `addsub+ltu` 66 / 17, `addsub+lts` 66 / 17,
  `addsub+ltu+lts` 67 / 26, `addsub+eq` 51 / 8,
  `addsub+eq+ltu+lts` 86 / 26. The Ult builds a duplicate
  chain (cc1: 33 S LUTs, 9 Carry4); ult and slt share that
  one duplicate chain's S LUTs, so the pair costs 33 plus 2
  NOTs. Full comparison set: fused 86 vs unfused control 118,
  net minus 32. Carry4 parity: both designs end at 26 for the
  full set, the duplicate Ult chain offsets the removed Add
  chain. Eq alone is 19 / 0 in both designs.

### Why direct sharing is impossible

Carry4 CO is `S ? CI : DI`. On the fused chain S = a ^ b ^ sel
and DI = a, so the top carry-out is `sel ? co_sub : co_add`:
it is select-dependent, while `alu_ltu` needs `co_sub`
unconditionally, and `co_sub` cannot be recovered from (CO,
sel) when sel = 0. The writer does not even emit a top CO net
for the fused chain (CO is only connected when
`(g+1)*4 < bits`; the top group's CO is dropped). The S LUTs
are forced too: the fused sums require S = a ^ b ^ sel, so
the Ult chain's S LUTs (a ^ ~b) cannot merge into them, and
the eq's `a ^ b` is S ^ sel per bit, the same LUT count either
way. No sharing exists at any level of the fused chain.

### The only alternative, measured: a LUT ripple

A carry-out computed as explicit LUT ripple (no Add node, so
no chain), measured on the tip with `v2::synth` for LUTs and
depth: `ltu` alone 23 LUTs / depth 13 / 0 Carry4 against the
chain's 34 / depth 1 / 9; `addsub+ltu` 55 / 13 / 8 against
66 / 1 / 17; `addsub+ltu+lts` 56 / 13 / 8 against 67 / 1 /
26 (slt shares the ripple's c[31], bits 0..30 of its add are
identical to the ltu add's, so its top bit is 1 extra LUT).
It saves 11 LUTs but replaces a Carry4 chain with a 13-level
LUT path: Pico's pinned depth is 6, a ripple ltu would push
it to about 14. Implementing it would also need a nontrivial
lowering change (carry-out-only Add nodes to LUT logic instead
of a chain), for about 11 LUTs on the micro (about 0.8 percent
of Pico) at a depth regression that fails the flow pin, with
the full-Pico benefit unpredictable given the global cover
effects that already dominate this cone. Not shippable; not
built.

### Conclusion

The 33-LUT duplicate Ult chain is structurally necessary once
the Sub arm is fused: the fused chain's carry-out is
select-dependent and cannot serve a select-independent
comparison. Fusion still nets minus 32 on the micro (minus 29
on the Pico alu_out_q cone) because it removes the 32-LUT sum
mux. The comparison penalty of fusion is the price of the
fused chain, not a fixable sharing gap. Candidate (1) is
closed; the next lanes are Ibex B-negation fusion and
decomposing the remaining about 31 LUTs of mapper/resynthesis
global effects on the full Pico.

### Guards (docs-only commit, no code changed)

- helion-sv full suite on the committed tree: 491/0
  (`~/workspace/picocarryout-guard-sv.log`, 22 "test result:
  ok" lines), matching the `05a025cb` baseline exactly. The
  TEMP probe file was deleted before commit, so the tree is
  `05a025cb` plus this STATUS entry.
- No FLOW re-run: no code changed, the `05a025cb` baselines
  (pico 1393 depth 6, ibex 5361 depth 17) stand.
- svcheck and x7v blocked (no verilator 5.x, no prjxray DB on
  this VM), as on the tip.

## Ibex B-negation fusion status (this lane, Nov 29, 2026)

### The cause, proven by measurement

Ibex's ALU is a different shape from Pico's: a 33-bit
`operand_b_neg` mux plus one adder, not a `Mux(Add, Sub)`, so
the pico-mux fusion did not move Ibex (5361 packed LUTs, 1.52x
Vivado 3532). DAG dump (TEMP probes, logs
`~/workspace/ibexbneg-probe5.log`, `~/workspace/ibexbneg-probe.log`):
`adder_result_ext_o` is driven by `Add(1508, 1510)`, 34 bits,
with operands `Concat([Const(0), Read(adder_in_a)])` and
`Concat([Const(0), Read(adder_in_b)])` (zero-extended 33-bit
signals). `adder_in_b` is a case-tree mux:
`Mux(Or(multdiv_sel_i, adder_op_b_negate), Mux(multdiv_sel_i,
multdiv_operand_b_i, operand_b_neg), {operand_b_i, 0})`, and
`operand_b_neg = Concat([Not(operand_b_i), Const(1)])`, the exact
bitwise complement of `{b, 0}`. No net is named `*negate*`
anywhere (the select is an operator decode inlined into the
B-mux LUTs). Flow config is RV32BNone, so `bwlogic_op_b_negate`
folds to 0, but the fix must stay correct for RV32BFull, where
bwlogic uses `~b` separately. Bit 0 of the adder result IS used
(`res_adder_l = alu_adder_ext_i[32:0]` in
`examples/ysyx_ibex.sv:16741`; also `unused_alu_adder_ext =
{ext[33], ext[0]}` at line 13707), so the S-only-sel
formulation is required (exact on all bits), not the pico
CYINIT form.

Micro-benchmarks (TEMP `crates/helion-sv/tests/ibexbneg_probe.rs`,
logs `~/workspace/ibexbneg-probe.log`,
`~/workspace/ibexbneg-probe2.log`,
`~/workspace/ibexbneg-probe3.log`,
`~/workspace/ibexbneg-probe4.log`,
`~/workspace/ibexbneg-probe6.log`,
`~/workspace/ibexbneg-probe7.log`, front-end post-mapper Lut6
counts, carry_arith on): exact B mux (`ibex_b`) 58 LUTs / 9
Carry4 baseline, 34 after fusion; with multdiv arm
(`ibex_b_md`) 124 to 98; adder plus bwlogic (`ibex_b_bw`) 90 to
66; explicit-Or case-tree spelling (`ibex_b_casetree`) 34 after
fusion. Negative control (`ibex_b_nomatch`, mux arms not
complements) 57 LUTs / 8 Carry4, correctly unfused. Isolated
real `ibex_alu` 665 LUTs / 9 Carry4 / depth 9 baseline, 642
after fusion. Full Ibex synth LUTs 5879 to 5814 (minus 65 at
synth level). Pre-resynth the fused micro is 66 LUTs; the
4-cut rewrite absorbs only 8 cones (one cone per pass, max 8
passes, `crates/helion-ir/src/fraig.rs`). A hand-written XOR
form (`fused_manual`) also lands at 58, so the fix had to be
at the chain level, not the RTL level.

### The fix (chain fusion plus a pack fallback)

`crates/helion-sv/src/v2/lower.rs`: `Chain` gains `sel_cin`
(false means sel feeds only the S LUTs and the head Carry4
takes carry-in from `cin`, Ibex B-negation; true is the pico
fused add/sub CYINIT form), `b_outer: Option<(Lit, Vec<Lit>)>`
(outer B mux: S LUT computes `x ^ (outer_sel ? outer :
(y ^ sel))`, DI still `x`), and `sel_top` (sel/outer apply
below this bit only; at and above, the chain is plain
`x ^ y`, so the zero-extension top bit stays the carry-out).
New `chain_bneg(xs, ys, sel, sel_top, b_outer)` and a
`fused_bneg` matcher (hooked into `bit()`'s Add pre-step,
after `fused_addsub`), with `dag_is_not` (complement test:
`Not`, `Xor` with all-ones const, `Concat` of complementary
parts, `Const` opposite bits; follows Reads via `deref_word`),
`word_node` (follows an Add operand through `wire` to the
word-level node computing its non-const bits), and `bneg_shape`
for three shapes: simple `Mux(s, ~base, base)`, nested ternary
`Mux(s1, outer, Mux(s2, ~base, base))` in either arm order,
and case-tree `Mux(Or(s1, s2), Mux(s1, outer, ~base), base)`.
`Dag::add` sorts operands by node id, so the matcher tries
either side as the mux. Fusion only changes the Add lowering;
the `operand_b_neg` node stays live for bwlogic. The writer,
balance/remap/arrive/recover sites, and the generate comment
mirror the existing sel handling for the outer sel and arm
bits.

The fused chain then failed pack (first FLOW run, log
`~/workspace/ibexbneg-flow.log`, exit 101): `pack: carry
u_cc0_c0 DI1 net 'u_ibex_..._i_alu_i_adder_in_a_1' does not
fit the S1 LUT`. Mechanism (`fracture_adder_luts` in
`crates/helion-xilinx7/src/pack.rs`): for each adder Carry4
bit, the generate (DI) must be expressible as a function of
the S LUT's at most 5 shared vars (LUT6_2 dual output: O6
propagate, O5 generate share I0-I4). On the fused ALU chain,
bit 1's S LUT has 5 vars `[n227, n255, adder_op_b_negate,
n199, n257]`, DI is `adder_in_a_1`, whose driver is a 6-input
A-mux LUT (init `0xbbb8ffffbbb80000`, inputs `[pc_id_o_0,
n226, n224, n220, n199, n200]`); merged vars are 7 to 10, so
it errored. Ground truth (TEMP pack probe, logs
`~/workspace/ibexbneg-packprobe.log`,
`~/workspace/ibexbneg-packprobe2.log`): the DI net is EXACTLY
the complement of the S LUT input net `n227`: `n227`'s driver
LUT has init `0x444700004447ffff` with the identical 6 inputs
in the same order, and `~0xbbb8ffffbbb80000 ==
0x444700004447ffff`. So DI = ~n227, a function of one S var.
The DI net vs S LUT input split is inherent to `emit()`
memoizing per lit including polarity: the S LUT takes the
stripped (positive) net while the DI takes the complemented
lit's net, producing a complementary LUT pair with the same
inputs. The baseline has the same split and packs only because
its 2-input S LUTs leave room for fracture to absorb the DI
driver. Resynth was exonerated as the source of the split by
a temporary experiment that skipped `resynth::apply` (synth
5915, same S/DI split; log
`~/workspace/ibexbneg-packprobe-noresynth.log`).

Fix in `fracture_adder_luts`: after the existing merged-absorb
case fails and before the error (ordering matters so baseline
behavior is unchanged, since baseline bits succeed via the
merged case), a new case: if the DI net's driving LUT has an
`input_nets` array exactly equal to the input array of the LUT
driving one of the S vars, then `di_tt = VAR5[k]` when the
inits are equal, or `di_tt = !VAR5[k]` when the inits are
bitwise complements. This uses exact LUT functions, not net
names, so it is sound. The DI LUT is absorbed like a merged
one and swept below unless another reader keeps it. Emit takes
the generate from the S LUT's O5 (`{letter}CY0` for adder
carries), so the truth table is all fracture needs to supply.
New regression test `pack_fractures_complement_generate`
(`crates/helion-xilinx7/src/pack.rs`): a 5-var S LUT whose DI
driver complements the LUT driving S var 0; asserts the S LUT
becomes dual with O5 = !VAR5[0] (low half `0x5555_5555`) and
the DI LUT is swept.

### Results

FLOW (log `~/workspace/ibexbneg-guards-flow.log`, committed
tree): ibex 5361 to 5334 packed (5108 to 5081 effective),
depth still 17, MUXF cells 487 to 447 (the fused-away B-mux
LUTs no longer promote). The other 11 designs are
byte-identical: rot_mm 135 depth 2, carry 42 depth 1, mmcm
155/39 depth 3, hamming 88 depth 8, iir 174 depth 1,
dsp_wide_regs 1110 depth 1, popcount 65 depth 8, serv 98/67
depth 1, dsp_comb 82/70 depth 2, mask_gen 95 depth 4, pico
1393/1363 depth 6. Ibex is now 5334 vs Vivado 3532 (1.51x,
was 1.52x); Pico unchanged at 1393 vs 877 (1.59x). The 1.2x
CPU targets are still NOT met.

Committed tests (6, appended to
`crates/helion-sv/tests/v2_xilinx_mapping.rs`, all pass):
`bneg_mux_is_one_fused_carry_chain` (34 LUTs, 9 Carry4, sim
check incl. top bit via `sample_u32` low 32 plus
`sim.sample("y_32")`),
`bneg_mux_nested_ternary_is_one_fused_carry_chain` (98 LUTs,
9 Carry4, sim check with multdiv arm bit 32 driven),
`bneg_mux_casetree_is_one_fused_carry_chain` (34 LUTs, 9
Carry4, sim check),
`bneg_mux_with_bwlogic_use_stays_correct` (66 LUTs, 9 Carry4,
sim checks both `y` and `z`),
`bneg_mux_noncomplement_stays_mux_and_chain` (57 LUTs, 8
Carry4, negative control), `ibex_alu_bneg_fusion` (real
`ibex_alu` from `examples/ysyx_ibex.sv` via
`helion_sv::v2::synth`, top `ibex_alu`, defines
`VERILATOR=1`: 642 LUTs, 9 Carry4, depth 9). The 33-bit sim
sampling uses a u64 expected value with mask `0x1_ffff_ffff`
(`sample_u32` cannot sample 33 bits).

### Guards (on the committed tree, code commit 2c9dbfa8)

- helion-sv full suite: 497/0 across 22 targets
  (`~/workspace/ibexbneg-guards-sv.log`; 491 baseline plus
  the 6 new tests).
- helion-vhdl: 62/0 (`~/workspace/ibexbneg-guards-vhdl.log`).
- helion-lib: 20/0 (`~/workspace/ibexbneg-guards-lib.log`).
- helion-ir: 45/0 (`~/workspace/ibexbneg-guards-ir.log`).
- helion-sim: 50/0 (`~/workspace/ibexbneg-guards-sim.log`).
- helion-xilinx7 lib: 171 passed, 4 failed
  (`~/workspace/ibexbneg-guards-x7lib.log`; 171 is 170
  baseline plus the new pack test; the 4 failures are the
  known environmental ones: 3 missing PSS2.sdf, 1 xc7a100t
  not in prjxray DB).
- muxf_flow: 1 passed, 0 failed, full 12-design table above
  (`~/workspace/ibexbneg-guards-flow.log`).
- vhdl_carry_flow: 3 passed, 0 failed
  (`~/workspace/ibexbneg-guards-vhdlcarry.log`).
- svcheck and x7v blocked (no verilator 5.x, no prjxray DB on
  this VM), as on the tip.

### Residuals

- The `n*` duplicate LUTs seen next to `a_in_*` LUTs in micro
  dumps pre-exist on the baseline (58 `n*` LUTs in baseline
  `ibex_b_md` vs 32 fused); they are a mapper/resynth artifact,
  not caused by this lane.
- The complement fracture case is general (any chain whose DI
  driver complements an S var driver), but only Ibex's fused
  chain triggers it today.
- Next in recorded order: the about-31-LUT decomposition is done
  (Pico mapper/resynthesis decomposition status, below); after it,
  confirm the pico-mux fused chain's route behavior end-to-end with
  x7v on the cluster, then the two remaining helion-sim Carry4 gaps
  and the verilate.rs CO pin.

## Pico mapper/resynthesis decomposition status (this lane, Nov 29, 2026)

PROVEN, docs only, no code. The remaining about 31 LUTs are fully
decomposed: 32 of them are the micro's standalone sum mux, which
never existed in the full design (the per-bit ALU-result D LUTs
absorb the add/sub select), and the fusion's real effect on the
full design is minus 1 LUT at the flow stage. No in-scope fix
exists: the only structural redundancy left is a duplicate carry
chain costing 9 Carry4 and 0 LUTs.

### The cause, proven by measurement

Two TEMP probes (both deleted before commit): a front-end cone
probe `crates/helion-sv/tests/picodc_probe.rs` (logs
`~/workspace/picodc-base4.log`, `picodc-base6.log`,
`~/workspace/picodc-tip4.log`, `picodc-tip5.log`,
`picodc-tip6.log`) and a hard-flow stage probe
`crates/helion-xilinx7/tests/picodc_flow_probe.rs` (logs
`~/workspace/picodc-flow-base.log`, `~/workspace/picodc-flow-tip.log`).
Base is the pre-pico-mux `f42855d0`, tip is `9741d6ee`. The probe
synths the SoC via `v2::synth` (non-hard, carry_arith on) and
walks cones back from FF D/CE/SR nets and IobOut inputs through
LUTs and carry chains; the flow probe runs `xdc_flow::synth`
plus `pack::pack` and inventories the chains.

Front-end stage (non-hard), totals: base 2073 LUTs, tip 2074
(+1). MUXF 414, Carry4 74, FF 1540, depth 6 on both. Resynthesis
4-cut rewrite 2257 to 2211 (46 cones) on base vs 2258 to 2212
(46 cones) on tip; SAT sweep skipped on both (over 512 LUTs).
So the front end and the resynthesis behave identically; the
gap is not a resynthesis effect.

Cone walk (D+CE/SR roots): ONLY `alu_out_q` moves, 155 to 132
(minus 23); every other group byte-identical in LUTs, MUXF, and
Carry4. Union over all cones 2036 to 2013 (minus 23); "dead"
(in no cone) 37 to 61 (plus 24). True dead is 0 on both: every
"dead" LUT has consumers.

The plus-24 dead are exactly the S LUTs of chain `cc2` (24 of
33: `cc2_s1, s2, s3, s5, s6, s7, s9, s10, s11, s13, s14, s15,
s17, s18, s19, s21, s22, s23, s25, s26, s27, s29, s30, s31`).
S = reg_op1 ^ ~reg_op2, shared between chains `u_cc2` and
`u_cc3`. The live ones among them are only the S3-per-group
LUTs (bits 3, 7, 11, 15, 19, 23, 27, 31, reached via the CO
recursion) plus c8 S0. This is a cone-accounting artifact, not
physical growth: a chain S LUT drops out of FF-D reachability
when the chain's sum outputs go unconsumed, while staying
physically necessary for the comparison carry-out.

Chain inventory (non-hard), verified on both base and tip:

- `u_cc3` is the SUB chain (S = a^~b, DI = a, O = a-b): on the
  base its O outputs feed `u_cpu_alu_out_q_{1..31}_d_lut` (the
  ALU result mux); on the tip all its O outputs are unconsumed
  except c8 O0 to `n588_lut` (comparison carry-out).
- `u_cc2` is the ULT chain: its O outputs are unconsumed on
  both base and tip except c8 O0 to `n585_lut`/`n588_lut`
  (comparison carry-out). Both chains share S LUTs; DI is
  reg_op1 on both; CYINIT is 1 on both (functionally identical
  chains, verified by head dump: DI=[reg_op1_0..3], CYINIT
  attr=1 for both, on both base and tip).
- `u_cc8` is the ADD chain on the base (CYINIT attr 0) and the
  FUSED chain on the tip (CYINIT pin = `u_cpu_instr_sub`).
  Base: TWO chains feed the alu_out_q D LUTs, `u_cc3` (sub)
  and `u_cc8` (add). Tip: only `u_cc8` (fused).
- `u_cc1` (DI=reg_op1, CYINIT attr 0) is identical on base
  and tip and feeds shifter-side LUTs; not part of the delta.

True `alu_out_q` cone, adding back the 24 unreached S LUTs:
base 155 = 32 add-S + 33 shared-S + 32 D + 58 other; tip 156
= 32 fused-S + 33 shared-S + 32 D + 59 other. Delta +1. The
walk's minus 23 is the 24 unreached shared S LUTs plus 1 real
LUT of other-logic growth. CORRECTION to the carry-out entry's
"minus 29 on the Pico alu_out_q cone": the true cone delta is
+1; the minus 23 / minus 29 walk figures are the cone-accounting
artifact above, not a physical saving.

Hard flow stage, per-stage: rewrite base 1452 to 1405 (47
cones) vs tip 1451 to 1404 (47 cones); sweep skipped on both;
MUXF 1405 to 1394 vs 1404 to 1393 (21 MUXF7 + 10 MUXF8 both);
packed 1394 to 1393, FF 516, Carry4 74, depth 6 both. Chain
inventory byte-identical except `u_cc2` o_live: base 33, tip
1 (hard numbering: `u_cc1`/`u_cc2` are the 9-group 33-S
sub/ult pair, `u_cc3` the 8-group 32-S add/fused chain with
o_live 32 on both). The whole flow minus 1 comes from the
mapper stage (1452 to 1451); every downstream stage moves
identically.

### The decomposition, closing the 31

Micro minus 32 = minus 32 (add-chain S LUTs removed) minus 32
(standalone sum mux removed) plus 32 (fused-chain S LUTs
added). In the full design:

- The standalone sum mux does not exist. The per-bit ALU-result
  D LUTs (`u_cpu_alu_out_q_*_d_lut`, 32, one per bit) already
  implement the add/sub select as one input of a 6-input mux
  over all ALU result sources: they take add-O and sub-O on
  the base, fused-O on the tip, same 32 LUTs either way. So 32
  of the micro's minus 32 never existed in the full design.
- Chain S LUTs net to zero: add 32 out, fused 32 in; sub/ult
  33 shared S LUTs persist, still needed for the comparison
  carry-outs.
- The sub chain persists as a functionally identical duplicate
  of the ult chain (same S LUTs, same DI, same CYINIT=1): 9
  Carry4 wasted, 0 LUTs.
- Net physical effect: mapper output minus 1 (hard) / plus 1
  (non-hard); rewrite minus 47 both; MUXF minus 11 both;
  packed 1394 to 1393 (minus 1). 32 minus 1 = 31. Fully
  decomposed; nothing left unaccounted.

### Why there is no fix

Removing the duplicate sub chain would save 9 Carry4 and 0
LUTs: its S LUTs are shared with the ult chain, so no LUT
count moves. Doing it needs a chain-dedup pass (the same
interned Add is lowered twice: once for the sub result, once
for the ult carry-out), with regression risk across all
designs, for zero LUT payoff. The freed D-LUT input slot on
the tip did not enable any extra mapper merging: the mapper
already re-covers globally and netted minus 1. Depth is pinned
at 6 and all 11 other designs are byte-identical, so there is
nothing to trade against. Docs-only; the duplicate chain is
recorded as a residual below.

### Guards (docs-only commit, no code changed)

- helion-sv full suite on the committed tree: 497/0
  (`~/workspace/pico-decomp-guard-sv.log`, 22 "test result:
  ok" lines), matching the `9741d6ee` baseline exactly.
- muxf_flow on the committed tree: 2/0
  (`~/workspace/pico-decomp-guard-flow.log`); all 12 FLOW
  lines match the `9741d6ee` baselines exactly (rot_mm 135,
  carry 42, mmcm 155/39, hamming 88, iir 174, dsp_wide_regs
  1110, popcount 65, serv 98, dsp_comb 82, mask_gen 95, pico
  1393, ibex 5334).
- The code tree is `9741d6ee` plus this STATUS entry, so the
  `9741d6ee` guard totals stand: helion-sv 497/0, helion-vhdl
  62/0, helion-lib 20/0, helion-ir 45/0, helion-sim 50/0,
  helion-xilinx7 lib 171/4 (all 4 environmental: 3 missing
  PSS2.sdf, 1 xc7a100t not in prjxray DB), muxf_flow 1/0,
  vhdl_carry_flow 3/0.
- svcheck and x7v blocked (no verilator 5.x, no prjxray DB on
  this VM), as on the tip.

### Residuals

- The duplicate sub chain: `u_cc3` on the tip is functionally
  identical to `u_cc2` (same S LUTs, same DI=reg_op1, same
  CYINIT=1); its sum outputs are entirely unconsumed, only
  its top carry-out feeds `n588_lut`, duplicating `u_cc2`'s.
  A chain-dedup pass could remove it (9 Carry4, 0 LUTs); no
  LUT payoff, so not built in this lane.
- The mapper's minus 1 (hard) vs the non-hard plus 1 is a
  2-LUT hard-vs-non-hard elaboration difference; the single
  LUT of other-logic growth in the `alu_out_q` cone (58 to
  59) was not chased further.
- Next in recorded order: confirm the pico-mux fused chain's
  route behavior end-to-end with x7v on the cluster, then the
  two remaining helion-sim Carry4 gaps and the verilate.rs CO
  pin.

## helion-sim Carry4 gaps status (this lane, Nov 29, 2026)

Branch fm/qor-size-4.5-sim-gaps, base 63271293. Code commit
a863c597. All five recorded gaps are fixed in scope (helion-sim
and verilate.rs only; no synth, inference, mapping, pack,
place, or route code touched). The carry_add_sub_cmp VHDL
design and its hand-written SV equivalent now sim identically
on all 6 vectors, and the addsub micro sims ltu/lts correctly.

Two TEMP probes (both deleted before commit): a hand-built IR
probe `crates/helion-sim/tests/picosim_probe.rs` (base log
`~/workspace/picosim-probe-base.log`, fixed log
`~/workspace/picosim-probe-fixed.log`) and an end-to-end probe
`crates/helion-xilinx7/tests/carry_sim_probe.rs` (log
`~/workspace/pico-sim-e2e-probe.log`). The probe builds an
8-bit adder (2 Carry4 groups, S = a^b, DI = a, head CYINIT
attr "0", group 0 CO on the bare `CO` pin into group 1 CI),
an 8-bit subtractor (S = a^~b, DI = a, head CYINIT attr "1",
no CYINIT pin), and a 9-bit comparison chain (bit 8
zero-extended, ltu = NOT(carry-out)).

### Gap 1: legacy sampler returns false for Carry4 O nets

Repro on base: 0xff + 0x55 sims s = 0x54 (right, via the
compiled fallback for O nets) but the LUT y = NOT(s_4) reads
y = 1, expect 0, via `Sim::sample`. `pin_net_value` only knew
FF Q and LUT O drivers (`net_lut_o` tracks Lut6 O pins), so
any LUT downstream of a chain read 0. Fix
(`crates/helion-sim/src/lib.rs`): `Sim::new` builds
`carry_cells` (S/DI/CI/CYINIT-pin/CYINIT-attr per Carry4),
`net_carry_o` (O net to cell and bit), and `net_carry_co`
(CO net to cell and bit, `CO{i}` pins plus the bare `CO` pin
as the carry-out after bit 3); `pin_net_value` resolves those
nets through `carry4_bit_value`, which walks the chain
(o = s ^ c, co = s ? c : di) with S/DI/CI resolved recursively
through `pin_net_value`, under the same memo/stack loop guard.
After: y = 0. This also fixes the `ff_d_lut` fallback in
`step_posedge` for FF D cones through a chain, and line-coverage
`probe_value`, which both call `pin_net_value`.

### Gap 2: inter-Carry4 CO-to-CI chain read as 0

Recorded repro (resynthesis lane, on its base): 0xff + 0x55
read 68, expect 84, wrong only in bit 4. ALREADY FIXED on
this base: the pico-mux lane's fast.rs CO fallback (if
`co_nets[3]` is unconnected, resolve the bare `CO` pin)
fixed the compiled engine, and `Sim::sample` routes Carry4 O
nets to the compiled engine, so the legacy sampler never had
an independent O-net path to fix. Probe on this base before
any fix: s = 0x54 via both `Sim::sample` and compiled. No
code change for this gap; the new test pins it (vectors
(0xff, 0x55, 0x54), (0x12, 0x34, 0x46), (0xff, 0x01, 0x00),
(0x00, 0x00, 0x00)).

### Gap 3: sim ignores the CYINIT attribute on sub-chain heads

Repro on base: 0x80 - 0x01 sims d = 0x7e via both paths,
expect 0x7f (head carry-in read 0, so every result was one
less). The v2 chain writer sets CYINIT as a cell attribute
("1"/"0") on head Carry4s, not a pin, but the sim only read
a CYINIT pin. Fix (same rule as sby.rs, which already had
the attr fallback): in `fast.rs` compile, when neither the
CI nor the CYINIT pin is connected and the cell carries
CYINIT "1"/"true"/"TRUE", set `cyinit_net = NET_ONE` (fixes
both the 2-state and 4-state evaluators, which share the
compiled net). Same fallback added in `verilate.rs` (new
`cyinit_attr` field on the Carry4 op; both emitters start
the head carry at 1). After: d = 0x7f via both paths; vectors
(0x80, 0x01, 0x7f), (0x00, 0x01, 0xff), (0x05, 0x09, 0xfc),
(0xff, 0xff, 0x00), (0x00, 0x00, 0x00) all exact.

### Gap 4: LUT reading a Carry4 O output misreads

Repro on base: bare a < b sims ltu = 1 for every input via
`Sim::sample`, including (5, 3) where the sampled carry-out
net is the correct 1; the compiled engine already simmed it
right (ltu_compiled = 0 for (5, 3)). So this was the legacy
`pin_net_value` mechanism (gap 1), not a compiled-schedule
ordering bug: `fast.rs` levelization builds dependencies
from input/output nets and the Carry4 O net is a listed
output. Fixed by the gap 1 fix, no separate change. After:
ltu correct via both paths on (5, 3, 0), (3, 5, 1), (7, 7,
0), (0, 0, 0), (0xff, 0x01, 0), (0x01, 0xff, 1).

### Gap 5: verilate.rs reads only CO{i} pins

Repro on base: the emitted C++ declares `uint64_t
n_c0_co0{0};` and reads it (`uint64_t c_u_c1 =
(this->n_c0_co0 & 1ULL);`) but never assigns it, so the
downstream group always sees carry 0; same in the Rust
emitter. The v2 writer wires the inter-group carry to the
bare `CO` pin, which `co_nets` never read. Fix
(`crates/helion-sim/src/verilate.rs`): if `co_nets[3]` is
unconnected, resolve the bare `CO` pin (the fast.rs pattern),
plus the CYINIT-attr fallback from gap 3. After: the C++
emits `this->n_c0_co0 = c_u_c0;` after group 0's bit-3
update, the Rust emitter assigns `self.n_c0_co0`, the sub
head carries `uint64_t c_u_c0 = 1ULL;` / `let mut c_u_c0:
u64 = 1u64;`, and the adder head carries 0.

### End-to-end verification

The carry lane's probe (`~/workspace/carry-sim-probe2.log`)
had VHDL and SV rows byte-identical and wrong on all 6
vectors: 0xff + 0x55 got_s=0x0044 exp_s=0x0154,
got_d=0xff99 exp_d=0x00aa, got_lt stuck at 1. On the fixed
tree both synth to 34 LUTs / 9 Carry4 and sim exact on all
6 vectors, VHDL and SV identical:

- (0x0000, 0x0000): s=0x0000 d=0x0000 lt=0
- (0x00ff, 0x0055): s=0x0154 d=0x00aa lt=0
- (0x1234, 0x00ff): s=0x1333 d=0x1135 lt=0
- (0x8000, 0x0001): s=0x8001 d=0x7fff lt=0
- (0xffff, 0xffff): s=0xfffe d=0x0000 lt=0
- (0x0005, 0x0009): s=0x000e d=0xfffc lt=1

The carry sim control is now pinned as a test
(`carry_add_sub_cmp_sims_identically_in_vhdl_and_sv` in
`crates/helion-xilinx7/tests/vhdl_carry_flow.rs`, which also
pins the 34 LUT / 9 Carry4 synth counts per side), not just
structural counts. That needed `helion-sim` as a
dev-dependency of helion-xilinx7 (test-only; no flow code
touched). The addsub micro with comparisons
(`addsub_mux_with_comparisons_is_one_fused_carry_chain`)
now sim-checks ltu/lts on all 8 vectors; the resynth test
samples the sum bits (s = a + b, including the 0xff + 0x55
gap-2 vector) and the short-add test samples y = a + 1.
Their comments saying the sum bits could not be sampled are
updated. CORRECTION to the G128 residuals entry and the
resynthesis entry: the legacy sampler gap they record as
open is fixed by this lane; the DSP whole-bus Mul sim gap
recorded in the same G128 entry is untouched.

### Tests

- 5 new in `crates/helion-sim/tests/carry4_sim.rs`, one
  per gap, each with exact sim values on hand-built IR
  designs (adder, subtractor, comparison chain, verilate
  text checks for both emitters).
- 1 new in `crates/helion-xilinx7/tests/vhdl_carry_flow.rs`
  (VHDL/SV sim equivalence, 6 vectors, counts pinned).
- 3 strengthened in
  `crates/helion-sv/tests/v2_xilinx_mapping.rs`
  (addsub ltu/lts asserts; resynth sum sampling; short-add
  y sampling).

### FLOW table (packed LUTs, 63271293 baselines to this tree)

Nothing moves: rot_mm 135, carry 42, mmcm 155/39, hamming
88, iir 174, dsp_wide_regs 1110, popcount 65, serv 98/67,
dsp_comb 82/70, mask_gen 95, pico 1393/1363 depth 6, ibex
5334/5081 depth 17. Full FLOW lines in
`~/workspace/pico-sim-guards-flow.log`.

### Guards (committed tree a863c597)

- helion-sim full suite: 55/0 (50 lib + 5 new carry4_sim)
  (`~/workspace/pico-sim-guards-sim.log`, 3 "test result:
  ok" lines).
- helion-sv full suite: 497/0
  (`~/workspace/pico-sim-guards-sv.log`, 22 "test result:
  ok" lines), matching the 63271293 baseline exactly.
- helion-vhdl: 62/0 (`~/workspace/pico-sim-guards-vhdl.log`).
- helion-lib: 20/0 (`~/workspace/pico-sim-guards-lib.log`).
- helion-ir: 45/0 (`~/workspace/pico-sim-guards-ir.log`).
- helion-xilinx7 lib: 171/4
  (`~/workspace/pico-sim-guards-x7lib.log`), the 4 read
  directly from the failure output and adjudicated
  environmental, same set as the 63271293 baseline: 3
  missing PSS2.sdf
  (`ps7::tests::clocked_ports_launch_and_capture_on_their_clock`,
  `ps7::tests::sdf_takes_the_slow_corner_maximum`,
  `timing::tests::ps7_ends_are_timed_and_crossings_refused`),
  1 xc7a100t not in the prjxray DB
  (`xdevice::tests::exact_search_can_expand_the_whole_device`).
  Full failure output in
  `~/workspace/pico-sim-guards-x7lib-full.log`.
- muxf_flow: 2/0 (`~/workspace/pico-sim-guards-flow.log`);
  all 12 FLOW lines match the 63271293 baselines exactly.
- vhdl_carry_flow: 4/0
  (`~/workspace/pico-sim-guards-vhdlcarry.log`), was 3/0
  plus the new sim-equivalence test.
- svcheck and x7v blocked (no verilator 5.x, no prjxray DB
  on this VM), as on the tip.

### Residuals

- `Sim::sample` still routes Carry4 O nets to the compiled
  engine rather than the legacy evaluator; both agree now,
  so this is a routing detail, not a value gap. The legacy
  path matters for LUT/FF-D cones through a chain.
- CORRECTION (verilate-mul lane, Nov 29, 2026): the DSP
  whole-bus Mul sim gap recorded here as still open is
  closed by the dsp-sim lane at 8524229f (see its section
  below); this line was stale.
- `cargo fmt --check` fails repo-wide on this toolchain
  (1.99.1) including pre-existing lines; this lane's new
  and edited lines are fmt-clean, pre-existing deviations
  were left alone.
- Next in recorded order: confirm the pico-mux fused chain's
  route behavior end-to-end with x7v on the cluster (needs
  DeepSeek/cluster, not runnable from this VM).

## DSP whole-bus Mul sim gap status (this lane, Nov 29, 2026)

Branch fm/qor-size-4.5-dsp-sim, base 209eff5a. Code commit
8524229f. The last open item in the G128 residuals is fixed in
scope (helion-sim only; no synth, inference, mapping, pack,
place, or route code touched). CORRECTION to the sim-gaps entry
above: the DSP whole-bus Mul sim gap it records as still open is
closed by this lane.

### The gap, proven first

A TEMP probe `crates/helion-sv/tests/dspsim_probe.rs` (deleted
before commit; base log `~/workspace/dspsim-probe-base.log`,
fixed log `~/workspace/dspsim-probe-fixed.log`, shapes log
`~/workspace/dspsim-probe-shapes.log`) synths `assign p = a * b`
(16x16) via `synth_sv` and dumps the design: one Dsp48e1 cell
`u_mac0` (opmode 5, alumode 0, attrs MREG 0, PREG 0,
sim_mul comb), pin A on the bare bus net `a`, B on `b`, P on
`p`; ports are the bare buses `a, b, p`; nets are `a`, `b`, `p`
plus `p_0..p_31` (created by the 32 IobOut cells, I = `p_i`,
PAD = `p`). There are no `a_0..` or `b_0..` nets anywhere: the
output bits exist because something consumes them per bit, the
input buses exist only as bare nets.

On the base, the compiled Mul model read the bare net `a` as a
single-bit operand (its `bus` closure fell back to the bare net
when no `a_0` net existed), and the per-bit ports did not exist
at all:

- `drive_input("a_0")` errors: `no port a_0 (ports: a, b, p)`.
- a=2, b=3 (only bit 0 visible to the model): P = 0x0, expect
  0x6, via both `Sim::sample` and `compiled().sample`.
- a=1, b=1: P = 0x1, correct by luck (the 1-bit case).

### The fix

`crates/helion-sim/src/fast.rs`,
`LevelizedSchedule::compile`, plus the legacy `Sim` port
registration in `crates/helion-sim/src/lib.rs`:

1. The `bus` closure synthesizes the pin's architectural bits
   when a bus has no bit nets at all: A 25, B 18, C 48, P 48
   (DSP48E1 multiplier/adder port widths, UG479; the
   multiplier takes A[24:0] by B[17:0], the adder takes
   C[47:0], P is 48 bits). The synthesized bits are the Mul
   node's operands, so the multiply sees the whole bus.
2. Bits synthesized for a top-level input bus are registered as
   drivable input ports, so `drive_input("a_3", ...)` works.
3. Driving a bare bus port also drives its bit 0 (in
   `CompiledSim::drive_input_4state`, mirrored in the legacy
   `Sim::input_values`), so a 1-bit operand driven through its
   bare port keeps working: the old behavior was bare net as
   the 1-bit operand, the new behavior is bare drive as bit 0.
4. A net driven by a 1-bit data output of a non-Mul cell (LUT
   `O`, FF `Q`, IobIn `O`, Carry4 `O0`-`O3`, MUXF `O`) is a
   1-bit signal and keeps the bare net as its bit; synthesis
   only applies to buses with no such driver. A Mul `P`
   output is a bus, not a 1-bit driver, so the producer
   synthesizes the product bits and a downstream Mul reads
   them by the same names (DSP-to-DSP chaining works).
   Undriven synthesized bits read 0 in 2-state, matching
   unconnected DSP inputs in the netlist.

### Before/after sim values (same probe, fixed tree)

Multiply `assign p = a * b`, per-bit drives, both
`Sim::sample` and `compiled().sample` agree on every vector:

- a=0x3, b=0x5: 0xf (was 0x1: only bit 0 of each operand).
- a=0xff, b=0x55: 0x54ab (was 0x1: only bit 0 of each operand).
- a=0x1234, b=0x5678: 0x6260060 (was 0x0).
- a=0xffff, b=0xffff: 0xfffe0001.
- a=0x0, b=0x1234: 0x0.

Registered MAC `p <= a * b + c` (one DSP, sim_mul preg,
PREG 1), product after the clock edge, all exact: (3, 5, 7)
to 0x16; (0xff, 0x55, 0x1000) to 0x64ab; (0x1234, 0x5678,
0xdead) to 0x626df0d; (0xffff, 0xffff, 1) to 0xfffe0002.
Registered multiply `p <= a * b` (sim_mul preg): 0x1234 by
0x5678 to 0x6260060 after one posedge, 0 before the edge.

1-bit operand `flag * b` driven through the bare `flag` port:
flag=1 gives 0x1234, flag=0 gives 0. A LUT-driven internal
1-bit operand (`flag = NOT(x)` on the bare net) also reads
the bare net: x=0 gives 0x1234, x=1 gives 0.

4-state (`CompiledSim::new_4state`, fully driven per-bit
operands): 0x1234 by 0x5678 gives exactly 0x6260060, not X;
one explicitly X-driven input bit poisons the whole product
to X (pinned by test).

### Tests

- 6 new in `crates/helion-sim/tests/dsp_mul_sim.rs`, one per
  shape above, each with exact sim values on hand-built IR
  designs (multiply, MAC with C, preg, bare-port 1-bit,
  LUT-driven internal 1-bit, 4-state).
- 3 new in `crates/helion-sv/tests/dsp_mul_sim.rs`, end to
  end through `synth_sv` (multiply, registered MAC, 1-bit
  operand). All 9 fail on the base (0 passed, drive errors
  on the missing per-bit ports) and pass on the fix.

### FLOW table (packed LUTs, 209eff5a baselines to this tree)

Nothing moves: rot_mm 135, carry 42, mmcm 155/39, hamming
88, iir 174, dsp_wide_regs 1110, popcount 65, serv 98/67,
dsp_comb 82/70, mask_gen 95, pico 1393/1363 depth 6, ibex
5334/5081 depth 17. All 12 FLOW lines in
`~/workspace/pico-dspsim-flow.log` are byte-identical to the
209eff5a baselines in `~/workspace/pico-sim-guards-flow.log`
(verified by diff).

### Guards (committed tree 8524229f)

- helion-sim full suite: 61/0 (50 lib + 5 carry4_sim + 6 new
  dsp_mul_sim) (`~/workspace/pico-dspsim-sim.log`).
- helion-sv full suite: 500/0
  (`~/workspace/pico-dspsim-sv.log`, 23 "test result: ok"
  lines), baseline 497/0 plus the 3 new dsp_mul_sim tests.
- helion-vhdl: 62/0 (`~/workspace/pico-dspsim-vhdl.log`).
- helion-lib: 20/0 (`~/workspace/pico-dspsim-lib.log`).
- helion-ir: 45/0 (`~/workspace/pico-dspsim-ir.log`).
- helion-xilinx7 lib: 171/4
  (`~/workspace/pico-dspsim-x7lib.log`), the 4 read directly
  from the failure output and adjudicated environmental, same
  set as the 209eff5a baseline: 3 missing PSS2.sdf
  (`ps7::tests::clocked_ports_launch_and_capture_on_their_clock`,
  `ps7::tests::sdf_takes_the_slow_corner_maximum`,
  `timing::tests::ps7_ends_are_timed_and_crossings_refused`),
  1 xc7a100t not in the prjxray DB
  (`xdevice::tests::exact_search_can_expand_the_whole_device`).
- muxf_flow: 2/0 (`~/workspace/pico-dspsim-flow.log`); all 12
  FLOW lines match the 209eff5a baselines exactly.
- vhdl_carry_flow: 4/0
  (`~/workspace/pico-dspsim-vhdlcarry.log`).
- svcheck and x7v blocked (no verilator 5.x, no prjxray DB
  on this VM), as on the tip.

Guard process note: the first helion-sv run died at link
time (`ld terminated with signal 7 [Bus error]` on the
bus_soft test binary) and the retry could not even write its
log (`Disk quota exceeded`): the workspace quota was full.
Freed about 56G by deleting target/ dirs of 5 completed
lanes (sim-gaps, pico-decomp, ibex-bneg, maskgen, muxf;
build cache only, no source, those worktrees still clean),
then the sv suite ran clean at 500/0. The quota filled
because each lane worktree carries a multi-GB target dir
(sim-gaps 11G, pico-decomp 7.5G, ibex-bneg 11G, maskgen 11G,
muxf 16G).

### Residuals

- CORRECTION (verilate-mul lane, Nov 29, 2026): the
  verilate.rs Mul gap recorded here as needing its own lane
  is closed by that lane at 0b520926 (see its section below);
  the emitted models now assign the DSP product bits. This
  line was stale.
- Signed operands: the emitted netlist has no sign extension
  (emit_mac27 connects the bare bus), so a signed multiply
  sims the zero-extended product: a=-1, b=2 gives 0x1fffe,
  while the RTL product is -2 (0xfffffffe). The sim models
  the netlist faithfully; front-end sign handling for DSP
  operands is the open question, out of scope here.
- The assign-side MAC `p = a * b + c` hits the front end's
  flatten cap and synths to zero cells (diagnostic:
  flatten_cap on `p`, no_body, cells=0); front-end behavior,
  out of scope here. The registered NBA MAC is the DSP MAC
  shape that sims.
- The G128 enable-wrapped 8x8 MAC maps to LUTs (80 LUTs, 0
  DSP), so it does not sim through a DSP; the 16-bit
  registered MAC is the DSP MAC shape tested here.
- `cargo fmt --check` fails repo-wide on this toolchain
  (1.99.1) including pre-existing lines; this lane's new
  and edited lines are fmt-clean, pre-existing deviations
  were left alone.
- Next in recorded order: confirm the pico-mux fused chain's
  route behavior end-to-end with x7v on the cluster (needs
  DeepSeek/cluster, not runnable from this VM).

## verilate.rs Mul model status (this lane, Nov 29, 2026)

Branch fm/qor-size-4.5-verilate-mul, base ccb84faa. Code commit
0b520926. Scope helion-sim (verilate.rs) only; no synth,
inference, mapping, pack, place, or route code touched.
CORRECTION to the dsp-sim entry above: the verilate.rs Mul
gap it records as needing its own lane is closed by this
lane. The sim-gaps stale line about the DSP whole-bus Mul
sim gap is corrected in this same docs commit; that gap was
already closed by the dsp-sim lane at 8524229f.

### The gap, proven first

A TEMP probe `crates/helion-sim/tests/vermul_probe.rs`
(deleted before commit; base log
`~/workspace/vermul-probe-base.log`, fixed log
`~/workspace/vermul-fixed.log`) emits the C++ and Rust
cycle models for `assign p = a * b` (16x16), one Dsp48e1
`u_mac0`, opmode 5, sim_mul comb, 32 IobOuts on `p_i`. On
the base:

- Neither emitter mentions `u_mac0`; no `n_p_0 =` assign;
  no `n_a_0` declaration.
- The only `n_p_` assignments are the 32 IobOut Assign ops
  reading the never-driven `p_i` nets, so P reads 0.
- All 5 new regression tests fail on the base (0 passed;
  base log `~/workspace/vermul-probe-base.log`): the string
  test fails, and the compile-run tests fail at g++/rustc
  compile time because the generated mains reference
  `n_a_0`, which the base model never declares.

### The fix

`crates/helion-sim/src/verilate.rs`, plus new tests
`crates/helion-sim/tests/verilate_mul.rs` (5 tests):

- New `VerilateCombOp::Mul { cell_name, a_nets, b_nets,
  c_nets, p_nets, registered }`, P = A * B + C wrapping at
  the P width, for Mac27/Dsp48e1 cells marked sim_mul.
- Bus closure mirrors fast.rs exactly (dsp-sim lane):
  existing `{base}_{i}` nets are used as-is; a bus with no
  bit nets gets its architectural bits synthesized (A 25,
  B 18, C 48, P 48, UG479) unless the bare net is a 1-bit
  signal driven by a LUT/FF/IOB/Carry4/MUXF output;
  synthesized nets are declared as model members. sim_mul
  preg registers the product via one FF per P bit onto
  internal `$p{i}` nets (CE 1, RST 0, SRVAL 0, same shape as
  fast.rs).
- C++ computes the product in `unsigned __int128` (GCC/Clang
  extension, accepted under `-std=c++20 -Wall -Wextra
  -Werror` on both toolchains; the repo's model tests
  already compile with clang++ where available, g++ here);
  Rust uses `u128`. Bus values are built in 128-bit
  arithmetic so buses wider than 64 bits match fast.rs
  (which reads up to 128 bits).
- Zero-extended product only: the netlist carries no sign
  extension, so no sign handling is invented (the dsp-sim
  lane's open front-end question, still out of scope).
- VPI: no change needed; `VpiRegistry` exposes design
  ports/nets, and the real P bits are design nets.
  Synthesized operand bits are internal to the model, same
  as fast.rs's internal `$p{i}` nets.
- Two test-harness bugs found while proving the fix, both in
  the new tests only, not the model: the generated C++
  mains redeclared `uint64_t got` per vector (compile
  error), and the preg test expected 0 before the tick for
  the second vector when the registers still hold the first
  product (now expects the previous product).

### Before/after emitted-model values

Design: `assign p = a * b`, 16x16, one Dsp48e1, sim_mul
comb (MAC row connects C at the cell level; preg rows use
sim_mul preg). Compiled C++ model (g++ 13.3) and compiled
Rust model (rustc 1.85.0). Before values are from the base
probe dump: the product bits are never assigned and the
members default to 0, so P reads 0 (the base compile-run
tests could not even compile, because the generated mains
reference `n_a_0`, which the base model never declares).

| a, b | C | Before (base) | After (0b520926) | Expect |
|------|---|---------------|------------------|--------|
| 0x1234, 0x5678 | - | 0 | 0x6260060 | 0x6260060 |
| 0xffff, 0xffff | - | 0 | 0xfffe0001 | 0xfffe0001 |
| 0, 0 | - | 0 | 0x0 | 0x0 |
| 0x0001, 0x0001 | - | 0 | 0x1 | 0x1 |
| 0x8000, 0x0002 | - | 0 | 0x10000 | 0x10000 |
| 0xff, 0x55 | 0x1000 (MAC) | 0 | 0x64ab | 0x64ab |
| 0x1234, 0x5678 preg | - | 0 | 0 before tick, 0x6260060 after | same |
| 0xff, 0x55 preg | - | 0 | 0x6260060 before tick (previous product), 0x54ab after | same |

### FLOW table (nothing moved)

muxf_flow 2/0 pins all 12 (packed/effective): rot_mm
135/135, carry 42/42, mmcm 155/39, hamming 88/88, iir
174/174, dsp_wide_regs 1110/1110, popcount 65/65, serv
98/67, dsp_comb 82/70, mask_gen 95/95, pico 1393/1363,
ibex 5334/5081. Vivado: pico 877, ibex 3532; h_rot_mm 199
and carry_add_sub_cmp 44 are ABC-table figures, not in
vivado.json.

### Guards (on the committed tree)

- helion-sim: 66/0 (50 lib + 5 carry4_sim + 6 dsp_mul_sim
  + 5 new verilate_mul; base was 61/0)
  (`~/workspace/pico-vermul-sim.log`).
- helion-sv: 500/0 (`~/workspace/pico-vermul-sv.log`).
- helion-vhdl: 62/0 (`~/workspace/pico-vermul-vhdl.log`).
- helion-lib: 20/0 (`~/workspace/pico-vermul-lib.log`).
- helion-ir: 45/0 (`~/workspace/pico-vermul-ir.log`).
- helion-xilinx7 lib: 171/4, the 4 being the known
  environmental failures, adjudicated from the log: 3
  missing PSS2.sdf (ps7 clocked_ports, ps7
  sdf_takes_the_slow_corner_maximum, timing
  ps7_ends_are_timed), 1 xc7a100t not in the prjxray DB
  (xdevice exact_search_can_expand_the_whole_device)
  (`~/workspace/pico-vermul-x7.log`).
- muxf_flow: 2/0 (`~/workspace/pico-vermul-muxf.log`).
- vhdl_carry_flow: 4/0
  (`~/workspace/pico-vermul-vhdlcarry.log`).
- svcheck and x7v blocked (no verilator 5.x, no prjxray DB
  on this VM), as on the tip.

Guard process note: the helion-xilinx7 lib run was
interrupted by a VM/service restart mid-run (log ended at
"running 177 tests", no test result lines, no cargo
process left); re-ran cleanly at 171/4. A fmt check found
deviations in this lane's new lines (long-line wraps in
the test file, one if-chain in verilate.rs); they were
fixed and folded into the code commit before push, so the
committed lines are fmt-clean and the only remaining
`rustfmt --check` diffs in verilate.rs are the three
pre-existing ones (LUT idx line, two VPI lines).

### Residuals

- Constant-operand quirk, shared with fast.rs (mirrored
  exactly, not introduced here): a constant "1" operand bus
  synthesizes undriven zero bits, so both models read it as
  0. fast.rs and verilate.rs agree; whether a constant
  operand should read its value is a front-end/sim
  decision, out of scope here.
- Signed operands: still the zero-extended product (dsp-sim
  lane's open front-end question, out of scope).
- The assign-side MAC `p = a * b + c` still hits the front
  end's flatten cap and synths to zero cells (dsp-sim lane
  residual, unchanged); the MAC shape tested here connects
  C at the cell level.
- `unsigned __int128` in the emitted C++ is a GCC/Clang
  extension, not standard C++20; MSVC does not support it.
  The repo's model tests compile with clang++/g++.
- `cargo fmt --check` fails repo-wide on this toolchain
  (1.99.1) including pre-existing lines; this lane's new
  and edited lines are fmt-clean, pre-existing deviations
  were left alone.
- Next in recorded order: confirm the pico-mux fused chain's
  route behavior end-to-end with x7v on the cluster (needs
  DeepSeek/cluster, not runnable from this VM).


## Area-recovery round 2 status (this lane, Nov 29, 2026)

Branch fm/qor-size-4.5-area-recov, base 5a4277aa (code identical
to b8c3d517). Code commit 986be4a7. Scope: v2 mapper only
(`crates/helion-sv/src/v2/lower.rs`) plus test pins in
helion-sv and helion-xilinx7. No timing, place, route, or
packer code touched. RESEARCH rank 8 remainder (sections
1.1, 1.6.1, 1.9): the mapper lane already implemented
area-flow cut-cover selection plus ONE exact local-area
recovery pass; this lane iterates the recovery a second
time. Depth is pinned alongside LUT counts on every design.

### The change

`Mapper::recover` in `crates/helion-sv/src/v2/lower.rs` now
runs two rounds and keeps the better one:

- Round 1 is the existing behavior: the area-flow cover
  plus one exact recovery (`recover_once`, renamed from the
  old `recover` body).
- Round 2 recomputes area flows from the round-1 cover
  (new `reflow`: each cut's flow is 1 plus the sum of its
  leaves' flows under the cover; each node's flow is its
  chosen cut's flow shared over AIG fanouts, bottom-up),
  re-selects the flow cover from those flows (new
  `reselect_flow_cover`, same level cap via `select_cut`
  on worst-case levels from `level0`), then runs exact
  recovery again (`recover_once`).
- Keep-best by exact LUTs then depth (`cover_stats`).
  Each round alone never leaves the cover worse than the
  depth-optimal baseline cover (the mapper lane's revert
  rule is preserved inside `recover_once`), so round 2
  can only help or tie.

Diff: 1 file, +102/-18 in lower.rs (plus pin updates).

### FLOW table (packed/effective, depth)

Baseline is 5a4277aa (`~/workspace/area-recov-baseline-muxf.log`,
2 passed, 207.71s); after is 986be4a7
(`~/workspace/area-recov-muxf.log`, 2 passed, 147.26s).
Vivado: pico 877, ibex 3532; h_rot_mm 199 and
carry_add_sub_cmp 44 are ABC-table figures, not in
vivado.json.

| Design | Before packed/eff/depth | After packed/eff/depth | Delta |
|--------|-------------------------|------------------------|-------|
| h_rot_mm | 135/135/2 | 135/135/2 | 0 |
| carry_add_sub_cmp | 42/42/1 | 42/42/1 | 0 |
| zedboard_mmcm | 155/39/3 | 155/39/3 | 0 |
| h_hamming | 88/88/8 | 84/84/8 | -4 |
| iir_fir_filter | 174/174/1 | 174/174/1 | 0 |
| dsp_wide_regs | 1110/1110/1 | 1110/1110/1 | 0 |
| h_popcount | 65/65/8 | 63/63/8 | -2 |
| serv | 98/67/1 | 98/67/1 | 0 |
| dsp_comb | 82/70/2 | 82/70/2 | 0 |
| h_mask_gen | 95/95/4 | 95/95/4 | 0 |
| picorv32 | 1393/1363/6 | 1371/1341/6 | -22 |
| ibex | 5334/5081/17 | 5334/5081/17 | 0 |

Total packed delta -28. No depth regression on any design.
Pico 1371/877 = 1.56x (was 1.59x); Ibex 5334/3532 = 1.51x
(unchanged). The 1.2x CPU targets are still NOT met.

The gains come from the second round's reflowed cover
finding cheaper cuts that the first round's area flows
priced too high: the hamming/popcount Wallace trees drop
4 and 2 LUTs, and Pico drops 22 (MUXF 31, Carry4 74, FF
516 all unchanged; the drop is plain LUTs). Ibex gains
nothing: its cover is already at the flow/recovery fixed
point for this cut set, so round 2 ties round 1 and the
keep-best keeps round 1.

Micro pins moved the same way (all improvements, in
`crates/helion-sv/tests/v2_xilinx_mapping.rs`): popcount32
58 to 56, hamming32 77 to 73, ibex_alu B-negation fusion
642 to 641 (unfused 665, carries still 9, depth still 9).

### Guards (on the committed tree)

- helion-sv: 500/0 across 23 result lines
  (`~/workspace/area-recov-guards-sv2.log`; the earlier
  pre-pin run `~/workspace/area-recov-guards-sv.log` was
  488 passed / 3 failed, all three the improved pins
  above, confirmed by re-running the
  `v2_xilinx_mapping` target at 38/0 including the sim
  value checks, `~/workspace/area-recov-guards-sv-mapping.log`).
- helion-sim: 66/0
  (`~/workspace/area-recov-guards-sim.log`).
- helion-vhdl: 62/0
  (`~/workspace/area-recov-guards-vhdl.log`).
- helion-lib: 20/0
  (`~/workspace/area-recov-guards-lib.log`).
- helion-ir: 45/0
  (`~/workspace/area-recov-guards-ir.log`).
- helion-xilinx7 lib: 171/4, the 4 being the known
  environmental failures, adjudicated from the log: 3
  missing PSS2.sdf (ps7 clocked_ports, ps7
  sdf_takes_the_slow_corner_maximum, timing
  ps7_ends_are_timed), 1 xc7a100t not in the prjxray DB
  (xdevice exact_search_can_expand_the_whole_device)
  (`~/workspace/area-recov-guards-x7lib.log`).
- muxf_flow: 2/0, all 12 FLOW lines verified
  (`~/workspace/area-recov-muxf.log`).
- vhdl_carry_flow: 4/0
  (`~/workspace/area-recov-guards-vhdlcarry.log`).
- svcheck and x7v blocked (no verilator 5.x, no prjxray DB
  on this VM), as on the tip.

Guard process notes: one fixed FLOW run
(`~/workspace/area-recov-fixed-muxf.log`) was killed by a
VM/service restart mid-muxf_probe with only 4 FLOW lines
flushed; a probe run with the assert temporarily neutered
(`~/workspace/area-recov-fixed-muxf3.log`) produced the
full table, and the pinned re-run after the pin update
(`~/workspace/area-recov-muxf.log`) confirms it. A
`cargo fmt --check` pass found one deviation in this
lane's new lines (the `cut.flow` expression in `reflow`);
fixed and folded into the code commit, so the committed
new lines are fmt-clean and the remaining `rustfmt
--check` diffs in lower.rs are pre-existing (repo-wide
on this toolchain, as recorded by the verilate-mul lane).

### Residuals

- Round 2 buys nothing on Ibex and on 8 of the 12 designs:
  the recovery is at a fixed point for the current 32-cut
  set on those designs. A third round would reflow from
  the same cover and re-select the same cuts, so it is
  not expected to move anything further; not run.
- The 1.2x CPU targets are still not met (Pico 1.56x,
  Ibex 1.51x). The largest remaining CPU mechanism is
  still dual-output LUT6_2 packing (greedy Pico minus
  221, Ibex minus 713), BLOCKED on place/route O5
  driver-net support, DeepSeek's territory.
- Next in recorded order: confirm the pico-mux fused
  chain's route behavior end-to-end with x7v on the
  cluster (needs DeepSeek/cluster, not runnable from
  this VM).

## OLED S3 packing legality status (this lane, Nov 30, 2026)

Release blocker from DeepSeek's qualification of fm/release-4.5-rc
(684166f3): 5 tests fail on the OLED design, all with
`route: no wire for load SLICE_X29Y41.S3 (net cc5_s7)`. Bisect pins
all 7 failures (these 5 plus 2 CDC tests, DeepSeek's) to
fm/qor-size-4.5 (07251415); they pass on base ce268e05 and on
fm/qor-speed.

### Diagnosis

S0-S3 are site-internal carry pins (`route.rs`, `is_site_internal_pin`):
they have no fabric wire, so the LUT driving an S net must sit in the
same slice as the carry it feeds. Four S nets on OLED violate that,
all one bug class (a shared S driver that can sit in only one slice):

- `cc5_s7` feeds S3 of both `u_cc5_c1` (tx adder) and `u_cc8_c1`
  (scroll increment); `cc5_s8` feeds S0 of both `u_cc5_c2` and
  `u_cc8_c2`; `cc4_s0` feeds S0 of both `u_cc4_c0` (data_idx
  increment) and `u_cc7_c0`. The resynthesis 4-cut sharing
  (`helion-ir/src/fraig.rs`, `rewrite_aig_4cut`, the "share identical
  4-cuts" step) merges identical S LUTs of two chains into one net;
  place co-locates the survivor with only one carry (its `s_slot`
  map in `place.rs` is keyed by net, last writer wins). Proven by a
  probe test: the synth'd Design has no `cc8_s7_lut` and
  `u_cc8_c1.S3 = cc5_s7`.
- `const0` feeds S3 of `u_cc6_c1` and the D of three FFs; the FF loop
  in `place.rs` claims the shared const-0 LUT into an FF slice
  before the s_slot branch runs. Proven by place instrumentation:
  `u_const0` claimed by `glyph_q_7_reg` into SLICE_X5Y39 while
  s_slot says SLICE_X2Y38 (the carry's slice).

The mechanism is NOT the suspected fusions: the chains involved are
plain adders/increments, and the sharing step was wired into the v2
flow by the resynthesis lane (0d043f58, on the line but not on base
ce268e05), which is exactly the bisect. The SAT sweep has the same
hole in principle (its `has_non_lut_load` guard only requires the
representative to be a LUT, which a merged S LUT is); the packer fix
below makes that moot for correctness.

### Fix

`split_shared_carry_s_luts` in `crates/helion-xilinx7/src/pack.rs`,
run in `pack()` before `fracture_adder_luts`: for every carry S net,
if its driving LUT feeds S pins on two or more carries, or is
claimed by an earlier place phase (FF D net, MUXF I0/I1 net), the
first carry keeps the original LUT and every other carry gets a
clone (same init, same inputs, fresh output net, deterministic
`__srep{n}` names) that the s_slot branch co-places with it. A
clone feeds only its carry's S pins. Sharing one LUT across bits of
the SAME carry stays shared (legal: one slice). No change to
route.rs, place.rs, or timing/place/route code; no CDC code touched.

### Guard test

`crates/helion-xilinx7/tests/oled_carry_s_split.rs`:
`oled_shared_carry_s_inputs_are_split_by_pack` synths the OLED
design, packs it, asserts no S net feeds two carries and no
S-driving LUT is FF-D/MUXF claimed, then places and routes (578
nets). It FAILS on the pre-fix tree (stash proof:
`S net cc5_s8 feeds S pins on 2 carries: [("u_cc5_c2", 0),
("u_cc8_c2", 0)]`) and PASSES after the fix.

### LUT table (packed / effective, before -> after)

The added LUTs are legality, not savings lost: a shared S net
cannot route, so the pre-fix counts were unroutable. The fusion
savings survive (Pico 1405 is still far below the pre-fusion base).
iir is proven end to end as a second design: pre-fix route fails
`no wire for load SLICE_X81Y82.S3 (net cc0_s23)`, post-fix it
clears all S loads. Pico/dsp deltas are the same proven class
(cross-carry S sharing), not individually route-verified.

| Design | Before | After | Vivado | Ratio (packed) |
|--------|--------|-------|--------|----------------|
| oled (zedboard_oled_demo) | 318 | 322 | - | - |
| rot_mm | 135 / 135 | 135 / 135 | 199 (ABC) | - |
| carry | 42 / 42 | 42 / 42 | 44 (ABC) | - |
| mmcm | 155 / 39 | 155 / 39 | 37 | 1.05x eff |
| hamming | 84 / 84 | 84 / 84 | - | - |
| iir | 174 / 174 | 176 / 176 | - | - |
| dsp_wide_regs | 1110 / 1110 | 1130 / 1130 | - | - |
| popcount | 63 / 63 | 63 / 63 | 53 | 1.19x |
| serv | 98 / 67 | 98 / 67 | - | - |
| dsp_comb | 82 / 70 | 83 / 71 | - | - |
| mask_gen | 95 / 95 | 95 / 95 | - | - |
| pico | 1371 / 1341 | 1405 / 1375 | 877 | 1.60x (was 1.56x) |
| ibex | 5334 / 5081 | 5336 / 5083 | 3532 | 1.51x |

Depths and MUXF counts unchanged everywhere. The muxf_flow pins
were updated for the five moved designs with a comment recording
the legality correction.

### Verification (this lane branch, fixed tree)

- 5 OLED tests pass: runs_family `oled_run_*` 4/4
  (`oled-s3-runs-after.log`, 176.69s) and cli
  `headless_lone_sv_with_xdc_on_a_7series_part` 1/1
  (`oled-s3-cli-after.log`, 118.09s).
- Guard test passes on the final code (`oled-s3-guard-final.log`,
  packed 322, 578 nets routed, 118.75s).
- Guards: helion-sv 500/0, helion-sim 66/0, helion-vhdl 62/0,
  helion-lib 20/0, helion-ir 45/0, helion-xilinx7 lib 171/4 (the
  known environmental 4: ps7 clocked_ports, ps7 sdf_takes_slow_corner,
  timing ps7_ends, xdevice exact_search), muxf_flow 2/0,
  vhdl_carry_flow 4/0.
- The 2 CDC tests still fail exactly as before (DeepSeek's, not
  this lane): `helion-sta` cdc 20 passed, 2 failed
  (`single_ff_sync_flagged` at cdc/mod.rs:76,
  `multibit_bus_single_ff` at cdc/mod.rs:113, same report_cdc
  assertion); no CDC code was touched.

### Residuals

- iir does not route end to end even post-fix, for a separate
  pre-existing reason: a DSP48E1 blackbox whose CARRYCASCIN is fed
  by `cc2_s26` fails BFS (`net cc2_s26 unroutable to
  DSP48_X0Y1.CARRYCASCIN`). The DSP load exists pre-fix too (the S
  failure masks it there); it is DSP/front-end territory, not this
  lane, and not one of the 7 qualification failures.
- A front-end guard in the resynthesis sharing step (do not merge
  LUTs whose outputs drive Carry4 S pins on different carries)
  would stop the merges at the source; not done here, the packer
  fix makes it unnecessary for correctness and the sharing is
  load-bearing for QoR elsewhere.
- Disk quota was hit mid-lane (Nov 30, 2026): freed 43G by deleting
  the target/ build cache of three completed, pushed lanes
  (resynth, pico-mux, area-recov); source untouched.

## G72 status: general LUT6_2 pairing in pack.rs (this lane, Dec 1, 2026)

Branch `fm/muse-gaps-g72`, base `6563d8ab` (fm/muse-gaps with G135
widened `b5bf1e6f` and G138 `6563d8ab`; rebased cleanly, no
conflicts). Code commit `cc225877`, guard-test commit `8d91cc66`.
Scope: `crates/helion-xilinx7/src/pack.rs` only (plus its unit tests
in the same file and this doc). No timing, place, route, emit, or
front-end code touched.

### What it does

Greedy pairing of two LUTs into one physical LUT6_2 site
(`pair_lut62`, runs last in `pack()`), behind the environment
switch `HELION_PACK_LUT62=1`, off by default. With the switch off,
packed counts are byte-identical to the base (muxf_flow 2/0, exact
FLOW match). With it on, PicoRV32 and Ibex both drop under 1.5x vs
Vivado (see table below). End-to-end use needs place/route O5
driver-net support (DeepSeek) and emit.rs plus the x7v O5 model
(Claude); neither exists yet, so x7v verification of paired
designs is NOT runnable from this lane and is not claimed.

### The physical rule (corrects the brief and the Nov 28 estimate)

A LUT6_2 has ONE shared 64-bit INIT: O6 is INIT[{I5..I0}], O5 is
INIT[{I4..I0}] (the low 32 bits). Verified against
`vivado_export.rs::lut_function` (O5 half forces bit 5 to 0, O6 half
forces it to 1) and `lutram.rs` ("O5 is INIT[31:0]"). Consequence:
O6 with I5 low must equal O5. Neither the brief's starting
hypothesis (B's inputs a subset of A's) nor the Nov 28 cone-dump
rule (union of inputs at most 6, min at most 5) states this
constraint, so the 221 Pico / 713 Ibex bounds are optimistic upper
bounds, not achievable counts. Implemented rule, in `lut62_try_pair`:

- B's inputs are a subset of A's, at most 5; neither drives the
  other; neither is already dual; neither feeds a carry pin.
- If A has at most 5 distinct inputs, any subset pair works: I5
  stays unconnected (reads 1) and O6 is the high INIT half.
- If A has 6 distinct inputs, the I5 input must be one whose low
  half equals B's table; otherwise the pair is refused. Guard test
  `pack_lut62_refuses_pair_when_o5_differs_from_o6_with_i5_low`
  pins this: 6-input parity cannot carry 3-input AND on O5.

Greedy order is deterministic: O5 candidates hardest first (most
distinct inputs, then lowest index); each takes the unpaired O6
host with the fewest distinct inputs that can carry it (lowest
index on ties). LUTs feeding a carry S/DI/CI/CYINIT pin never pair,
so a carry's S LUT stays co-locatable with its carry (OLED S3
lesson). Carry-feeding LUTs are the reason the `carry` design
moves 0.

### Packed form spec (for Claude emit.rs / x7v, DeepSeek place/route)

- Membership: the O6 LUT name is in `dual_luts` (fracture duals
  and paired LUTs alike).
- O5 net: `Packed7::lut62_o5[name]` (new `BTreeMap<String,
  String>`). For Carry4 DI absorption it is `{name}__o5`
  (populated by `fracture_adder_luts`, so the map is the single
  source of truth for O5 nets); for a general pair it is the
  absorbed LUT's original output net, so no consumer is rewired.
- O5 init: `init[31:0]`, over inputs I0..I4 in
  `input_nets[0..5]` order.
- O6 init: `init[63:32]`, over I0..I4 plus I5 when connected.
  `input_nets[5]` (I5) feeds O6 only; `None` means unconnected
  (reads 1).
- O5 input selection: implicit, O5 reads exactly
  `input_nets[0..5]`. Pair construction puts B's inputs first, so
  all of B's inputs land on I0..I4.
- Consumers that must change (other owners): `vivado_export.rs`
  derives `{name}__o5` from `dual_luts` and its `lut_function`
  forces I5 to 1 for the O6 half, both wrong for paired LUTs (O5
  net is B's net, I5 may be connected). `emit.rs` and the x7v O5
  model need the same treatment. With the switch off none of this
  triggers.

### Guards

- Guard tests (in `pack.rs`, all pass post-fix;
  `g72-guard-final2.log`): `pack_lut62_pairs_two_luts_sharing_inputs`
  (6-input parity carries 5-input parity on O5; switch off stays
  two LUTs, switch on is one LUT with `dual_luts`, `lut62_o5`,
  pin order, INIT, and both outputs evaluated over all input
  assignments), `pack_lut62_pairs_small_luts_without_sixth_input`
  (at-most-5 path, I5 unconnected),
  `pack_lut62_refuses_pair_when_o5_differs_from_o6_with_i5_low`
  (shared-INIT refusal). The main guard was proven to FAIL before
  the fix (`g72-guard-prefix.log`: switch-on assertion, 2 LUTs vs
  expected 1, on the rebased tree) and PASS after.
- helion-xilinx7 lib, switch off: 184 passed, 4 failed, 2 ignored
  (`g72-lib-switchoff.log`, 1451.91s). The 4 failures are exactly
  the known environmental ones (ps7 clocked_ports, ps7
  sdf_takes_slow_corner, timing ps7_ends, xdevice exact_search).
  Note: the brief's 171/4 expectation predates base growth; the
  base at `6563d8ab` has 187 lib tests, this lane adds 3.
- muxf_flow, switch off: 2/0 (`g72-muxf-switchoff.log`, 393.49s),
  FLOW byte-identical to the base.
- No new clippy warnings in this lane's code: the 3 clippy
  findings in the new code (collapsible if, unnecessary cast,
  type complexity) were fixed; the remaining 108 lib warnings are
  pre-existing (`g72-clippy2.log`). One fmt nit in the new code
  was fixed; the other fmt diffs in pack.rs are pre-existing.
- The guard tests toggle `HELION_PACK_LUT62` with
  `std::env::set_var` around a single tiny `pack()` call each and
  remove it right after; a parallel test run could in principle
  observe the switch during that window, so guard runs here used
  `--test-threads=1`.

### Measurement (switch on vs off, 12-design FLOW probe)

Probe was a temporary test file (copy of the muxf_flow counting
logic), run with `HELION_PACK_LUT62=1` and with it unset, then
deleted before commit. Logs: `g72-measure-switchon.log`,
`g72-measure-switchoff.log`. Depth and `lut_rt` unchanged on every
design. Pairs found: 474 total (Pico 93, Ibex 320).

| design | packed off | packed on | effective off | effective on | pairs |
|--------|-----------:|----------:|--------------:|-------------:|------:|
| rot_mm | 135 | 133 | 135 | 133 | 2 |
| carry | 42 | 42 | 42 | 42 | 0 |
| mmcm | 155 | 153 | 39 | 37 | 2 |
| hamming | 84 | 62 | 84 | 62 | 22 |
| iir | 176 | 172 | 176 | 172 | 4 |
| dsp_wide_regs | 1130 | 1129 | 1130 | 1129 | 1 |
| popcount | 63 | 51 | 63 | 51 | 12 |
| serv | 98 | 97 | 67 | 66 | 1 |
| dsp_comb | 83 | 82 | 71 | 70 | 1 |
| mask_gen | 95 | 79 | 95 | 79 | 16 |
| pico | 1405 | 1312 | 1375 | 1282 | 93 |
| ibex | 5336 | 5016 | 5083 | 4763 | 320 |

Pico: 1312 packed vs Vivado 877 is 1.4960x (base 1.6021x), under
1.5x with 3.5 LUTs of margin (1.5x is 1315.5). Ibex: 5016 vs
Vivado 3532 is 1.4202x (base 1.5108x). Effective: Pico 1282
(1.4618x), Ibex 4763 (1.3485x). The 1.2x CPU targets are still not
met; pairing alone does not close them. dsp_wide_regs moves only 1
because 1128 of its 1130 LUTs are already fracture duals from the
wide-multiplier adder trees. The `carry` design moves 0 because
every candidate LUT feeds a carry pin and is excluded by design.

### Residuals

- Place/route O5 driver-net support is DeepSeek's; emit.rs and
  the x7v O5 model (plus the `vivado_export.rs` O5 net and I5
  handling noted above) are Claude's. Until all three land, the
  switch stays off and the packed savings above are not usable
  end to end.
- The greedy is not maximum-cardinality matching: a better
  matcher could find more pairs (the physical-rule upper bound is
  below the Nov 28 221/713, exact count unmeasured). Pico's 1.5x
  margin is thin (3.5 LUTs); a matcher improvement or one more
  pairing-friendly change would widen it.
