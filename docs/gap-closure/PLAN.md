# Helion gap closure plan

Written 2026-11-30 from `HELION_GAPS.md` (all 130 rows read), `HELION_ZEDBOARD_LEVEL2.md`,
`~/helion-release` at `origin/fm/release-4.5-rc` 684166f3, `docs/qor-plan/STATUS_MUSE.md`
on `origin/fm/qor-size-4.5` and `docs/qor-plan/RESEARCH.md` section 6 on `origin/fm/qor-research`.
Read only: no code, ledger or build was touched. Heavy work in this plan runs on the Slurm
cluster, never on the Mac.

Ledger rule this plan follows: a gap closes only when the fix is committed **and** a named
guard exists that fails if the gap returns. "Committed" here means **in `fm/release-4.5-rc`**,
not on a side branch, because a fix that never reaches the integration branch does not ship.

Effort: S = up to 1 day, M = 2-5 days, L = 1-3 weeks, XL = more than 3 weeks or unknown.
"Verified" in the state column means checked with `git grep` / `git log` on the rc branch
today; "unverified" means taken from the ledger without a check.

## 0. What the check found before triage

- **Counts differ from the brief.** The ledger has 130 rows: 54 closed, 76 not closed (the
  brief said 45 and about 85). The difference is the bulk closures dated 2026-11-30 (G9, G10,
  G14, G23, G29-G31, G34, G36-G39, G69, G112) plus G44 and G67, whose rows have a missing
  column so a naive parse misreads them.
- **Closed in the ledger but not in the rc.** G95, G96, G97, G98 (and the G11 tie rule and the
  G99 guard test) live on `fm/mnist-gaps` beb989b4, 10 commits that are not in
  `fm/release-4.5-rc` (`git cherry` shows all 10 as unapplied; the g95/g97/g98 tests and
  `vhdl_rom.rs` are absent from the rc). Until merged, these four "closed" rows would regress
  in the release.
- **G124's wire-priced net delay is not in the rc.** `claude/wire-priced-nets` a5dbe32e is
  one commit ahead of the rc; the rc's `timing.rs:293` still has `net_extra_ps = 130 + 95*min(d,13)`.
- **DeepSeek's CDC depth fix is not in the rc.** `fm/qor-speed` 2bd7af9b is the one commit
  on that branch not merged. Auto I/O (02c4781f) and `--ooc` (165c4e78) are in.
- **Ledger rows that are stale against the rc:** G56 (fixed in 684166f3, guard
  `ug953_fractional_mmcm_with_bufg_feedback`; the ledger still says "measured, not
  implemented"); G57 (narrowed by the same commit); G85 (the xc7z020 part list and its test
  are merged, the ledger says "local branch, not merged"); G87 (`helion-cli` now loads through
  `x7_bit_with_shutdown` too, so "plain CLI loads not covered" is no longer true); G92 (b84f587c
  made `MARGIN_PS` = 235 the uncertainty alone and charges the clock path explicitly, not
  "35 + 200 ps skew"); G4/G6/G71 (targets met at 390833b per G74/G76 rows, status still
  "in progress"); G1/G8 numbers (now PicoRV32 1,371 vs 877 = 1.56x, Ibex 5,334 vs 3,532 =
  1.51x, depth 17, at 986be4a7 per STATUS_MUSE).
- **Already closed, contrary to "not yet in the ledger":** G81 and G123 are closed rows in
  the ledger already.
- **Second ledger in the repo.** `docs/zedboard-handoff/GAPS.md` on the rc is an 81-row copy
  (G1-G81) that 684166f3 still edits. Two ledgers will drift; one of them should become a
  pointer.
- **Malformed rows.** G41, G67 and G122 have 5 cells, G26/G44/G55/G87/G88 have 6, so their
  Status/Guard columns are shifted. G122 has no owner or status cell ("Ready to move to Closed").
- **rc is not green.** 5 OLED tests fail from the packer carry-fusion S3 bug (Muse fixing).
  Nothing in this plan closes on a red rc.

## 1. Re-triage of every non-closed gap (76 rows)

| ID | Gap (one line) | True current state | Category | Owner | Effort | Closing guard |
|---|---|---|---|---|---|---|
| G1 | PicoRV32 LUTs above 1.5x Vivado | 1,371 vs 877 = 1.56x at 986be4a7 (in rc via 413acea0); LUT RAM done and guarded. Needs about 56 fewer LUTs | QoR size | Muse | M | `tools/qor/targets.json` G1 (pico `lut_ratio` <= 1.5) passing in the cluster qor run (G21) |
| G4 | Router much slower than Vivado | Targets met at last measure (pico route 28.6 s, ibex_soc 119 s at 390833b); unverified on rc head | tooling-guard-only | DeepSeek | S | targets.json G4 (pico `t_route` <= 60 s, ibex and ibex_soc <= 600 s) in the cluster qor run |
| G5 | Helion placement reaches 71% / 83% of Vivado Fmax | Last Vivado-timed numbers are from 2026-11-17 (hx2); placer and timer changed since, not re-measured | QoR speed | DeepSeek | XL | New qor metric `fmax_ratio_hx` (Vivado timing of Helion's placement / Vivado's own Fmax) >= 0.85 on pico and ibex |
| G6 | Ibex below Vivado's 38.9 MHz | Met: ibex_soc +4.075 ns at 25.714 ns (390833b); ran on the board at 38.89 MHz (seed 3, 2026-11-18) | tooling-guard-only | DeepSeek | S | targets.json G6 (`fmax_mhz` >= 38.9) and G74 in the cluster qor run |
| G7 | Helion slack differs from Vivado's | rc has vendor-measured arcs (b84f587c); distance net model still in rc; same subject as G100 and G124 | timing accuracy | DeepSeek | merge | Merge into G124 (section 4) |
| G90 | FF arcs off Vivado | Verified: `FF_CKQ_PS` = 456 and per-pin setups in rc, pinned by `arcs_follow_the_measured_model`. Open: 5% D-setup outliers, hold | timing accuracy | DeepSeek | S | Setup part closes on `arcs_follow_the_measured_model`; hold moves to G101 (section 4) |
| G91 | CARRY4 delays one number each | Per-bit tables in rc (verified). Open: S-arc offset (SDF+148 vs SDF+24 ps), DI not timed | timing accuracy | DeepSeek | M | Unit test: per-bit S/CI/DI arcs vs a fixture extracted from `cell_arcs.csv`, within 30 ps per arc |
| G92 | Clock timing is a flat margin | Verified: rc charges `CLOCK_PAD_PS`/`CLOCK_BUFH_PS`/`CLOCK_TREE_PS` explicitly; still constants, no per-endpoint skew or CPR | timing accuracy | DeepSeek | M | Test against golden reports: per-path clock skew within 50 ps of Vivado on the 82 worst paths of the six golden designs |
| G94 | X-Ray lacks bits for many clock/config pips | Partly measured (165 specimens); no code. No Level 2 design needs these pips today | correctness | Claude | M | `xdevice` test: bit-less CLK_HROW BUFHCE pips are pseudo pips; the 1-bit candidates confirmed by 3+ more Vivado specimens on the cluster |
| G8 | Ibex LUTs and logic depth above Vivado | 5,334 vs 3,532 = 1.51x, depth 17 vs 12 (986be4a7). Depth tie-break is a known dead end (row) | QoR size | Muse | L | targets.json G8 (ibex `lut_ratio` <= 1.5) plus a new `lut_levels` <= 17 pin; the 1.2x stretch is tracked in G128 |
| G41 | Placer wire model underestimates routed hops | Superseded: G93 replaced it (`wire_model_matches_the_timer`, within 15% per distance bin, in rc) | timing accuracy | DeepSeek | merge | Close as merged into G93 (section 4) |
| G42 | No fanout replication for critical nets | Tried, no gain on Ibex, not committed (unverified on rc) | QoR speed | DeepSeek | M | Unit test: a flop driving 200 CE pins across the die gets copies within N tiles; hx_pico Fmax gain >= 5% or the row records a measured negative and closes as "not worth it" |
| G61 | LUT RAM: one primitive per SLICEM | Unverified on rc; no change logged | QoR size | Muse | M | Test: two RAM32X1D sharing a write port land in one SLICEM; PicoRV32's LUT RAM slices hold their read flops |
| G78 | 64-bit `!=` takes 21 LUTs | STATUS_MUSE: zedboard_mmcm 155 packed / 39 effective vs Vivado 37. The packed count includes 97 carry route-throughs; the qor ratio may be a metric problem now, not logic | QoR size | Muse (logic), Claude (qor metric) | S | Unit test: 64-bit `!=` maps to <= 13 LUTs; targets.json G78 on a LUT count that excludes route-throughs (same rule as G103) |
| G11 | RAMB36 not supported | Refusal guarded in rc; tie rule (prefer RAMB18) only on `fm/mnist-gaps` | correctness | Claude | L | Test: one inferred 1024x36 RAM builds as RAMB36 and x7v verifies it (cluster) |
| G43 | Block RAM/DSP inputs tied to 1 are FASM-only | Ties to 0 routed and guarded; ties to 1 open (unverified) | correctness | DeepSeek | S | `hard_blocks_z020`: an input tied to 1 is a routed tie net from the INT TIEOFF |
| G12 | Inferred block RAM lacks parity, DO_REG, RSTRAM, SDP 72 | Unverified; no change logged | QoR size | Muse | M | svcheck `tests_hard` case per feature, built with the feature (cell attribute asserted) |
| G55 | Paired (same-tile) CARRY4 cascade not proven on silicon | Guard half done (`real_slice_above_walks_one_column`, in rc) | correctness | DeepSeek | S | Software route: remove the paired form from `route.rs` if no build emits it, with a test that it is refused. Hardware route: a two-CARRY4 chain on the board |
| G16 | VGA, Pmod, HDMI, audio outputs never observed | OLED passed on the board; the rest loaded with logic running | board-observation | Claude + user | S | Board check per peripheral, recorded in the README of each build (section 3) |
| G56 | Fractional MMCM refused | **Fixed in rc 684166f3** (verified), test `ug953_fractional_mmcm_with_bufg_feedback` | correctness | Claude | S | That test; optional x7v `tests/cmt.py` decode of a fractional build |
| G57 | Other MMCM/PLL modes refused | Narrowed by 684166f3: left are PLL BUFG feedback, logic-driven RST/PWRDWN/CLKINSEL, CLKIN2, DRP, dynamic phase shift | correctness | Claude | L | Per mode: a Vivado build on the cluster decoded by x7v, and Helion's build verifies; until then the refusals stay as guards |
| G18 | x7v cannot check several BRAM/DSP features | Unverified; open | tooling-guard-only | Claude | L | x7v test per feature against a Vivado reference bitstream (cluster) |
| G19 | No flash gate on timing | Open (no gate in `helion-cli` program path, unverified in the IDE) | tooling-guard-only | Claude | S | Unit test: program refuses a .bit whose zedbit summary has negative slack unless `--ignore-timing` |
| G20 | Vivado export has no FIXED_ROUTE | Verified: `vivado_export.rs` writes no FIXED_ROUTE | timing accuracy | Claude | M | Export test: every routed net carries FIXED_ROUTE; cluster hx_* job with fixed routes, Vivado slack within 0.1 ns of Helion's on blinky and pico |
| G21 | qor benchmark not run on every merge | CI runs `cargo test --workspace` only (verified `.github/workflows/ci.yml`); qor is manual | tooling-guard-only | DeepSeek (harness), Claude (`tools/qor`) | M | Slurm job runs `tools/qor/run.py --set full` on each rc head, keeps the JSON, fails on regression |
| G44 | (closed; listed only because its row is malformed) | Closed bbc83a4 | - | - | - | - |
| G28 | fm/zedboard-l2 and fm/zedboard-v2 diverged | Obsolete: everything now integrates in `fm/release-4.5-rc` | tooling-guard-only | Claude | merge | Close as obsolete (section 4) |
| G50 | Fill reset behaviour barely checked | `--reset-at` exists; no regular run | tooling-guard-only | Claude | S | qor full set step: x7v verify of bram_fill_25mhz with a mid-scan and an after-pass reset, asserting 0 mismatches and pass reached |
| G51 | Vivado job kit not in the repo | rc `tools/vivado_export` has only `prims.v`, `simcheck.py` | tooling-guard-only | Claude | M | `tools/vivado_ref/` with one directory per run, `--selftest` that writes a job directory |
| G52 | Export XDC keeps unused ports; x7v prints "(120 RAMB36)" | Unverified | tooling-guard-only | Claude | S | Export unit test with an unused-port XDC (no pin line); x7v test on ref_bram reports 0 RAMB36 |
| G64 | LUT RAM not in the Vivado export | Same gap as G122, which is fixed and guarded | tooling-guard-only | Claude | merge | Close with G122 (section 4) |
| G65 | LUT RAM timing unmeasured; crossing check skips LUT RAM | Unverified | timing accuracy | DeepSeek | M | Unit test: a crossing through LUT RAM is refused; hx_pico comparison inside the G124 tolerance |
| G66 | v2 LUT RAM limits (falling edge, two ports, part-select, < 64 bits) | Unverified | QoR size | Muse | M | svcheck `tests_hard` case per limit, each built as LUT RAM |
| G67 | (closed; malformed row) | Closed 0e47602 | - | - | - | - |
| G68 | targets.json had G6 at 50 MHz | Fixed: rc targets.json G6 min 38.9 (verified) | tooling-guard-only | Claude | S | `tools/qor/test_summary.py` asserts the G6 target is 38.9 |
| G80 | x7v default simulator fails designs with no reset | Verified: default still iverilog (`cosim.py:98`) | tooling-guard-only | Claude | S | x7v test: verify zedboard_blinky with the default simulator passes |
| G85 | IDE cannot build a ZedBoard design | Merged in rc: part list (`helion-targets` lib.rs:382 assert) and `zedboard_blinky_project_builds_a_bit_with_the_xdc_flow` (verified). Not in a released app | views-IDE | Claude | S | Those two tests; row closes when a release containing them ships |
| G86 | 7-series IDE report tabs empty or refuse | Tabs refuse with a clear message; no power/DRC/methodology numbers | views-IDE | Claude | L | Test per tab on xc7z020: real numbers or an explicit named refusal; numbers arrive through G102, G119 |
| G87 | JTAG reload leaves the PL live (OLED wedges) | Fixed in IDE and CLI (`helion-cli` main.rs:2195, verified); unit test in rc | views-IDE | Claude | S | `x7_bit_with_shutdown_inserts_after_first_rcrc` |
| G88 | zb front end leaves a ROM net undriven | Unverified | correctness | Claude | S | Test: `--front=zb` on a localparam-array ROM either builds or stops at synthesis naming the signal |
| G24 | Schematic hitch per click on Ibex | Unverified | views-IDE | Claude | M | Perf test (release build, cluster): Ibex schematic click under 16 ms |
| G25 | iCE40 bitstreams have wrong routing | Paused until Level 2 | correctness | Claude | L | i40v check passes on D1/D2 |
| G26 | Flaky IDE snapshot test | Not reproduced in 4 runs incl. 8x load | views-IDE | Claude | merge | Close as not reproduced; the test is its own guard; reopen with the failing scene/key (section 4) |
| G53 | 7-series back end cannot build SRLs | Blocked only on a Vivado SRL reference; the cluster is usable again | QoR size | Claude (emit, x7v), DeepSeek (SRL pins in route.rs) | L | x7v verify of srl_fixed / srl_dynamic / srl_cascade built with `HELION_V2_SRL=1`, against a Vivado build of the same RTL |
| G54 | svcheck `--regs` fails on BRAM select registers | Unverified | tooling-guard-only | Claude | S | `svcheck --corpus tools/svcheck/tests_hard --regs` 14/14 (cluster, Verilator 5) |
| G71 | Router had no timing weight | Fixed 9f3db75 (in rc); guarded only through qor targets | tooling-guard-only | DeepSeek | S | `route.rs` unit test: a critical net pays a lower congestion price than a non-critical one; G6 target in the harness |
| G72 | No dual-output LUT6 (O5+O6) packing | Deferred; RESEARCH rank 22 (about 10% fewer LUT sites) | QoR size | Muse (pack), Claude (emit, x7v O5) | L | Unit test: pairs sharing <= 5 inputs pack into one LUT6; x7v verify of pico; qor pico/ibex `lut_ratio` |
| G75 | Placer could not gather a register bank | Fixed 2339693 (in rc); unguarded | tooling-guard-only | Claude (qor), DeepSeek (runs) | S | 96-lane design in the qor full set: route <= 120 s, slack >= 0 at 100 MHz |
| G77 | Router does not converge on the full fill (rung 6) | Not converging: 155,404 overused after 5 iterations / 3 h; overuse sits at the Zynq config gap (Y50-149) | QoR speed | DeepSeek | XL | `zedboard_fill` routes with 0 overused nodes within 4 h on the cluster, x7v verify passes; added to qor full set |
| G82 | DSP assignment depends on processing order | Open; QoR only | QoR size | Muse | S | Tests: more products than DSP sites, and the asymmetric cycle, equal across source orders |
| G83 | I2C NACK invisible: v2 rejects `inout`, no IOBUF | Verified: `v2/elab.rs:856` refuses inout | correctness | Muse (v2 inout), Claude (IOBUF in pack/emit, designs) | M | v2 test: an `inout` port builds as IOBUF; x7v models the tristate; board ACK LED check (section 3) |
| G84 | Initialized, undriven variable reads 0 | Same cause as G98, whose fix is on `fm/mnist-gaps` only | correctness | Muse | merge | Close with G98 after the merge, plus one scalar test (section 4) |
| G99 | MNIST design misses 100 MHz | Guard test `z020_rom_mac_timing` exists only on `fm/mnist-gaps` and fails on the measured timer (-1.37 ns) | QoR speed | DeepSeek | M | `z020_rom_mac_timing`: slack >= 0 at 100 MHz |
| G100 | WNS differs from Vivado by up to 2.7 ns | `golden_vivado` in rc asserts <= 3.0 ns | timing accuracy | DeepSeek | merge | Merge into G124 (section 4) |
| G101 | Hold slack pessimistic; false hold violation on bram | Test `hold_takes_the_shortest_path_at_the_fast_corner` in rc; corner ratio 0.363 vs Vivado 0.452 | timing accuracy | DeepSeek | M | `golden_vivado` WHS within 0.1 ns of Vivado per design (now 0.5 ns) |
| G102 | Power estimate off by up to 26% | Open | views-IDE | Claude | L | `golden_vivado` total power within 10% per design (now 45 mW) |
| G103 | Utilization differs (route-through LUTs, slices, flops) | Open | views-IDE | Claude (counting), Muse (slice density, extra flops) | M | `golden_vivado`: route-through LUTs not counted (blinky 1 LUT), slices within 30% |
| G104 | Congestion threshold assumed | Open | views-IDE | Claude | M | `golden_vivado` builds `hotspot.sv` and matches the level per direction |
| G105 | RTL schematic: constants as cells, no RTL_ROM | Open | views-IDE | Claude | M | `v2::rtl` test: constants are pin values, a case-table ROM is one RTL_ROM |
| G106 | RTL schematic loses bit ranges | Open | views-IDE | Claude | M | Test: a slice reader carries its range on `NetlistPin`; ripper drawn |
| G107 | Synthesized schematic is the pre-pack netlist | Open | views-IDE | Claude | M | Test: synthesized stage built from `Packed7`; inserted IBUF/BUFG have pins |
| G108 | Board pins missing (audio AC-GPIO1, HDMI INT/SPDIF) | Open; needs the Digilent master XDC as source | views-IDE | Claude | S | `boards.rs` `board_xdc_pins_exist_on_their_parts` with the added pins |
| G109 | Schematic draws one wire per bit | Open | views-IDE | Claude | M | Test: a bus is one grouped wire in the contract and on the sheet |
| G110 | Expanded hierarchy legs pass under cells | Open | views-IDE | Claude | M | Test: block terminals; leg uses the block's tracks |
| G111 | Clock through the HCLK neighbour link (XC7S25 failure) | Fixed and guarded in rc (`a_row_clock_takes_the_tiles_own_buffer...`, x7v R6, verified); ZedBoard runs without the link | correctness | Claude | S | Existing guards; XC7S25 confirmation is the contributor's (section 3) |
| G113 | iCE40/ECP5 timing is a placed-graph estimate | Open | views-IDE | Claude | L | Per-sink routed delay from each router; correlation test against nextpnr on 3 designs |
| G114 | ECP5 placer splits a 4-bit counter across quadrants | Open, not investigated | views-IDE | Claude | M | Placement test: a small design's flops within 4 tiles |
| G115 | HL10 view contract approximations | Open | views-IDE | Claude | M | Test: per-tile capacity, net wires survive a checkpoint reload |
| G116 | iCE40 view approximations | Open | views-IDE | Claude | M | Test: full CT256 pin table; padin pad per global buffer |
| G117 | ECP5 view approximations | Open | views-IDE | Claude | M | Test: IO type and SR mode kept by the packer |
| G118 | No RTL schematic for HL10/iCE40/ECP5 | Open | views-IDE | Claude | M | The three family tests flip from "absent" to "present" |
| G119 | DRC deck: 9 rules, two narrow | Open | views-IDE | Claude | L | Golden comparison of rule hits against the reference `drc.rpt` / `methodology.rpt` |
| G120 | Non-7-series congestion uses 7-series threshold | Open | views-IDE | Claude | M | A congested test design per family with a stated threshold |
| G121 | Headless HL10 prints two timing analyses | Open | views-IDE | Claude | S | `headless_counter_is_the_release_gold` reads the routed view's one WNS line |
| G122 | Vivado export refused LUT RAM | Fixed, guard `lut_ram_pins_are_unisim_buses` in rc (verified); Vivado accepted hx_pico | tooling-guard-only | Claude | S | That test (row says "ready to move to Closed") |
| G124 | Timer optimistic on mmcm/bram/pico, pessimistic on ibex | Wire-priced fix a5dbe32e **not in rc**; mmcm gap is the clk_a->clk_b crossing; bram gap is routing | timing accuracy | DeepSeek | L | Stage 1: on the six hx_* designs Helion slack is never more than 0.1 ns above Vivado's and within 0.5 ns. Stage 2: within 0.2 ns (RESEARCH target) |
| G128 | LUT tail: 62 designs over 1.5x, corpus +15% | Many causes landed (STATUS_MUSE); corpus not re-measured since 11-27 | QoR size | Muse | XL | `tools/helion_vs_vivado.py` on the cluster: LUT p90 <= 1.5x (stage 1), then <= 1.3x (README target) |
| G129 | LUT output used as a clock is refused | Verified: message still at `pack.rs:3673` | correctness | DeepSeek | S | Sweep unit `timing_lut_as_clock` packs; unit test that a LUT-driven clock is accepted and timed |

G44 and G67 appear above only because their rows are malformed; they are closed and not counted.

## 2. Quick wins: guard only, or a status update with evidence

Each of these needs at most a day. None needs hardware. Ledger edits are done by whoever
owns the ledger update step (Claude), after the evidence below is attached.

| ID | What to do | Exact guard / test |
|---|---|---|
| G56 | Status update: fixed in rc 684166f3 | `crates/helion-xilinx7/tests/ug953_primitives.rs::ug953_fractional_mmcm_with_bufg_feedback`; G57's row rewritten to the remaining modes |
| G122 | Move to closed (row already says so); fix its missing columns | `vivado_export::tests::lut_ram_pins_are_unisim_buses` |
| G87 | Close: fixed in IDE and CLI | `helion-hw::tests::x7_bit_with_shutdown_inserts_after_first_rcrc`. Optional board check in section 3 |
| G111 | Close: fixed and guarded; XC7S25 confirmation is a note, not a gap | `xdevice::tests::a_row_clock_takes_the_tiles_own_buffer_not_the_neighbour_link`, `tools/x7v/tests/clock_inout.py` (R6) |
| G68 | Close | Add to `tools/qor/test_summary.py`: load `targets.json`, assert the G6 `fmax_mhz` min is 38.9 |
| G85 | Status update now; close when a release ships | `helion-rune` `zedboard_blinky_project_builds_a_bit_with_the_xdc_flow`, `helion-targets` lib.rs:382 part-list assert |
| G4 | Close after the first harness run passes | targets.json G4 entries (pico, ibex, ibex_soc) |
| G6 | Close after the first harness run passes | targets.json G6 and G74 |
| G71 | Write one unit test, then close | New `route::tests::a_critical_net_pays_less_for_congestion` (criticality 1.0 vs 0.0 on one shared wire: the critical net's cost is at most 1/5) |
| G75 | Add the 96-lane design to qor, then close | `tools/qor/run.py` full set entry `lanes96` + targets.json G75: `t_route` <= 120, `slack_ns` >= 0 |
| G50 | Add a reset step to qor, then close | qor full set step: `x7v verify bram_fill_25mhz --reset-at 6000` and `--reset-at 13500`, assert 0 mismatches and the pass LED pattern reached |
| G90 | Close the setup part; move hold to G101 | `timing::tests::arcs_follow_the_measured_model` (pins `FF_CKQ_PS` = 456 and per-pin setups) |

## 3. Gaps that need hardware or a person

These cannot close from software alone.

| ID | What the user must do | What software does first |
|---|---|---|
| G16 | Attach and look: a VGA monitor (VGA design), an HDMI monitor or a USB HDMI capture device (HDMI design), headphones on HPH OUT (audio tone), 8 jumper wires JA to JB (Pmod loopback). Flash each existing bitstream over JTAG and report what is seen or heard | Nothing new; the four bitstreams exist (BOARD_RUN_2026-11-24.md). Claude writes each result into the build README, which is the guard record |
| G83 | After IOBUF lands: same monitor and headphones, and read the new ACK-error LED (off = every I2C write acknowledged) | Muse: `inout` in v2; Claude: IOBUF pack/emit, x7v tristate, ACK LED in `zedboard_hdmi` and `zedboard_audio` |
| Rung 6 (G77) | Flash the routed fill and read LD7/LD6/heartbeat on camera | DeepSeek makes it route (wave 4); Claude runs x7v verify first |
| G55 | Only if the paired cascade is kept: flash a two-CARRY4 paired chain test | Preferred: DeepSeek removes the paired form (software close, no board needed) |
| G87 | Optional: power-cycle the board, then load through the IDE once and check the OLED (first load after power-up with the SHUTDOWN preamble) | None |
| G111 | The Arty S7-25 contributor runs the NMEM sweep on PR 155 | None; the row closes on the software guard either way |
| G108 | Approve downloading the Digilent ZedBoard master XDC (public file) or supply it, since inventing pins is not allowed | Claude adds the pins and the existing pin test covers them |
| G85 | Decide when to cut a release that contains the IDE part list | None |

Not hardware but needs Vivado on the cluster (no human step beyond cluster access): G5,
G11, G18, G20, G53, G57, G94, G124, G128, and the qor `hx_*` metrics.

## 4. Duplicates and obsolete rows

Rule 5 says never delete a row, so "merge" means: mark the row `closed: merged into Gxx`,
with the reason, and carry anything still open into the target row.

| Row | Proposal | Reason |
|---|---|---|
| G7 | Merge into G124 | Same subject (Helion slack vs Vivado slack on the same placement). G124 has the current data (six hx_* designs, per-wire fit); G7's numbers are from 2026-11-17 |
| G100 | Merge into G124 | Same subject from the views side; its `golden_vivado` 3.0 ns assert becomes G124's stage-0 guard, tightened to 0.5 ns at stage 1 |
| G41 | Close as superseded by G93 | G93 replaced the placer wire model with the router fit plus `net_extra_ps`, guarded within 15% per bin (`wire_model_matches_the_timer`, in rc). G41's own guard ("within 10% of routed STA") is the same check, and the row itself says constants cannot reach it |
| G64 | Close with G122 | Identical gap (export refuses LUT RAM); G122 fixed and guarded it |
| G84 | Close with G98 once `fm/mnist-gaps` is in the rc | G98's fix is "an undriven signal with an initial value is that constant", which is G84's case. Add one scalar test (`logic [6:0] bx = 7'd60;` reads 60) so the scalar form is guarded too |
| G28 | Close as obsolete | The branches it names are history; `fm/release-4.5-rc` is the single integration branch and its CI runs every crate's tests |
| G26 | Close as not reproduced | 4 clean runs including 8x CPU load; no shared state, RNG or thread in the scene code. The test stays and already prints the failing scene and key, so a recurrence reopens it with data |
| G90 | Close the setup part, move hold to G101 | Setup arcs are in rc and pinned; hold is G101's subject |
| `docs/zedboard-handoff/GAPS.md` | Replace with a pointer to the one ledger | It is an 81-row copy that already disagrees with the ledger (G56) |

Not merged, on purpose: G1/G8/G128 (different metrics: PicoRV32 ratio, Ibex ratio and depth,
corpus tail), G101/G124 (hold vs setup), G72/G78 (packing vs logic).

## 5. Execution plan in waves

Ownership of files for the whole plan (one owner per file at a time):

| Owner | Files |
|---|---|
| Muse | `crates/helion-sv/**`, `crates/helion-vhdl/**`, `crates/helion-ir/**`, `crates/helion-xilinx7/src/pack.rs` (cell counts), `crates/helion-xilinx7/src/lutram.rs` |
| DeepSeek | `crates/helion-xilinx7/src/{timing.rs,place.rs,place_sa.rs,route.rs,xdevice.rs}`, `crates/helion-sta/**`, the Slurm harness |
| Claude | `tools/qor/**`, `tools/x7v/**`, `tools/svcheck/**`, `tools/vivado_ref/**` (new), `crates/helion-xilinx7/src/{vivado_export.rs,cmt.rs,bram.rs,emit.rs,device.rs}`, `crates/zb/**`, `crates/helion-hw/**`, `crates/helion-cli/**`, `crates/helion-targets/**`, `crates/helion-rune/**`, `boards/**`, the ledger |

Shared-file handoffs are called out where they happen (pack.rs in wave 2; route.rs for G53).

### Wave 0: make the rc green and complete (days 0-1)

1. **Muse:** fix the packer carry-fusion S3 bug; the 5 OLED tests pass. Guard: those 5 tests.
2. **Claude:** merge `fm/mnist-gaps` (10 commits) into the rc after step 1. It touches
   Muse's helion-sv/helion-vhdl files and DeepSeek's `place.rs`, so for that window Muse and
   DeepSeek do not edit those files; conflicts are resolved by the file's owner. Afterwards
   `g95_*`, `g97_*`, `g98_*`, `vhdl_rom.rs`, `g11_tie_*` and `z020_rom_mac_timing` exist in rc.
   Note: `z020_rom_mac_timing` is expected to fail (-1.37 ns, G99); mark it `#[ignore]` with
   the G99 reference until wave 6 rather than leaving the rc red.
3. **DeepSeek:** merge `fm/qor-speed` 2bd7af9b (CDC depth) and `claude/wire-priced-nets`
   a5dbe32e (G124 net delay) into the rc. Re-run `golden_vivado` with `HELION_VIVADO_REF` on
   the cluster and record the six WNS/WHS pairs.
4. **Claude:** ledger bookkeeping from sections 0, 2 and 4 (status updates with commit hashes,
   fix the malformed rows, G1/G8 numbers, the pointer in `docs/zedboard-handoff/GAPS.md`).

### Wave 1: the standing benchmark, then the guard-only closures (days 1-3)

1. **DeepSeek (G21):** Slurm job that checks out the rc head, runs
   `python3 tools/qor/run.py --set full`, stores the JSON next to the commit hash, and exits
   non-zero on a regression. Triggered on each push to the rc. Guard: the job itself, plus
   `--selftest` in the same job.
2. **Claude (`tools/qor`, in one commit series):** add the `lanes96` design (G75), the reset
   step (G50), the G6 assertion (G68), a `lut_levels` pin for Ibex (G8), a LUT count that
   excludes carry route-throughs for G78/G103 (`lut_ratio_eff`), and `fmax_ratio_hx` /
   `slack_gap_hx` fields fed from the cluster's hx_* Vivado jobs (G5, G124).
3. **DeepSeek:** the G71 unit test in `route.rs`.
4. After the first green harness run: close G4, G6, G50, G68, G71, G75 with the run's job ID.

### Wave 2: small correctness and tooling fixes (days 2-7, all three owners in parallel)

- **Claude**
  - G19: `helion-cli` program and `helion-hw` load path read the zedbit summary JSON next to
    the .bit; refuse on negative slack unless `--ignore-timing`. Unit test in `helion-hw`.
  - G80: `tools/x7v/x7v/cosim.py`: for iverilog, add a generated `initial` block zeroing every
    reg without an initializer (the FPGA power-up value), or default to Verilator when it is
    installed. Test: blinky verifies with the default simulator.
  - G88: `crates/zb/helion-zb-front`: refuse at synthesis a variable-index read of an unpacked
    localparam array it cannot build, naming the signal. Test on the OLED demo's FONT table.
  - G52: `vivado_export.rs` drops XDC lines for ports the design lacks; x7v `bram` counts
    RAMB36 only when the RAMB36 site is configured. Two tests.
  - G54: `tools/svcheck/svcheck.py` skips regmap entries the RTL does not declare (ask
    Verilator's XML), reporting them as "internal". Guard: `--regs` 14/14 on the cluster.
  - G51: commit the Vivado job kit as `tools/vivado_ref/` (per-run directory, `--mem 32G`,
    ps7_ref case, clk_half generated clock) with a `--selftest`.
  - G108: after the master XDC is supplied, add the missing pins.
- **DeepSeek**
  - G129: accept a LUT-driven clock in `pack.rs` (clock section only; Muse hands pack.rs over
    after wave 0 step 1 and does not touch it until G129 lands): put it on a BUFG and time it.
    Guard: sweep unit packs, unit test.
  - G43: route ties to 1 as tie nets like ties to 0. Guard in `hard_blocks_z020`.
  - G55: grep every qor and example build for the paired cascade; if none uses it, remove it
    from `route.rs` with a refusal test. If some design needs it, it goes to the board list.
- **Muse**
  - G84: one scalar test after the mnist merge.
  - G82: build the member of a product cycle that fits under the current narrowing first;
    tests across source orders.
  - G66, G12: one svcheck `tests_hard` case per feature, then the inference.

### Wave 3: timer accuracy (DeepSeek; gates wave 6, per RESEARCH 6.3)

RESEARCH section 6.3 is right that a placer and router tuned against a wrong delay model
optimise the wrong thing, so this wave comes before any Fmax work.

1. G124 (with G7, G100 merged in): on the cluster, decompose each of the six hx_* designs'
   slack error into cell, net, clock and uncertainty using the existing `recon/gt_*` data.
   The mmcm part is the clk_a->clk_b crossing Helion does not time: decide whether to time it
   (Vivado does) and say so in the row.
2. G92: per-endpoint clock delay from the clock route instead of constants; test against the
   82 worst Vivado paths.
3. G91: per-bit S and DI arcs; fixture test.
4. G101 (+ G90 hold): fast-corner wire ratio 0.452 instead of 0.363, per-pin hold from the
   SDF, clock skew in hold. Guard: `golden_vivado` WHS within 0.1 ns.
5. G65: LUT RAM arcs checked on hx_pico; crossing check walks LUT RAM.
6. **Claude in parallel (G20):** FIXED_ROUTE in `vivado_export.rs`. With it, Vivado times
   Helion's own routes, which separates "delay model wrong" from "Vivado routed differently"
   (the bram and part of the ibex gap). This is the single most useful input to step 1.

Defensible "closed" for G124: stage 1, within days of FIXED_ROUTE landing: on the six hx_*
designs with Helion's routes fixed, Helion slack is never more than 0.1 ns above Vivado's
and within 0.5 ns. Stage 2 (weeks, RESEARCH target): within 0.2 ns, per-net median error
<= 5% and p95 <= 15% on held-out designs. Close the row at stage 1 and open a new row for
stage 2 rather than leaving one row open forever.

### Wave 4: rung 6 routing, G77 (DeepSeek; starts at wave 0, runs in parallel with wave 3)

Files: `route.rs`, `xdevice.rs`, `place_sa.rs`. Wave 3 also touches `place_sa.rs`
(`wire_ps`), so DeepSeek sequences the two internally; nobody else edits them.

1. Run the ledger's decisive test alone on the cluster (no swap, longer cap): the box for
   nets on an overused feedthrough node extends 32-48 grid rows down. Pass: feedthrough and
   band overuse each fall at least 0.5x per iteration from iteration 4, INT X44-49 below Y50
   stays near baseline.
2. In parallel, the placement-only check of the cut-capacity penalty (tile-grid band
   gy <= 103, west gx <= 111, east gx >= 124, penalty past about 5,600 crossings per direction),
   27 min run; pass if lower-crossing demand stays <= 3,400 per direction.
3. Take whichever passes into a full fill route on the cluster (8+ h allowance).
4. Measure Vivado on the same `zedboard_fill.sv` once, to know the reference route time.
5. When it routes: x7v verify (Claude), qor full-set entry with a route-time target, then the
   board run (section 3).

Honest outlook: this has failed to converge through two rounds of router work since
2026-11-19. It is unlikely to close in days. Defensible "closed": the unmodified
`examples/zedboard_fill.sv` (85.3% LUTs, 86% RAM, 87% DSP) routes with 0 overused nodes in
under 4 h on the cluster, x7v verify passes, timing met at whatever clock Helion reports
(Level 2 allows a slower clock if stated), and the board self-check passes. Not acceptable:
shrinking the design or reshaping it to suit the router (the no-bending rule).

### Wave 5: QoR size (Muse; parallel with waves 3-4, disjoint files)

1. G1 and G8 at 1.5x (existing targets): PicoRV32 needs about 56 fewer LUTs, Ibex about 36.
   STATUS_MUSE says the in-scope mapper causes are exhausted on Ibex, so the next lever is
   G72 (dual-output LUT6), RESEARCH rank 22, about 10% LUT sites, which alone should cross
   1.5x on both.
2. G72: packer pairs LUTs with <= 5 distinct shared inputs (Muse, `pack.rs`); emit writes
   O5/O6 and x7v models them (Claude, `emit.rs`, `tools/x7v`); placement and routing must
   accept the O5 pin (DeepSeek reviews). Guard: x7v verify pico and ibex, qor ratios.
3. G78: confirm with `lut_ratio_eff` (wave 1); if the effective ratio is <= 1.5, close with a
   64-bit `!=` unit test; otherwise fix `Aig::balance` to group three XNOR pairs.
4. G61, G66, G12, G82 as listed in section 1.
5. G128: continue one cause at a time from `helion_vs_vivado_xc7z020.csv`; re-measure the
   corpus on the cluster after each landing.

Honest outlook: G1 and G8 at 1.5x are days to a couple of weeks away. The CPU 1.2x target
and G128's README target (median 1.02x, p90 1.30x) are not days of work; STATUS_MUSE's own
CPU passes stopped with "no further in-scope cause". Defensible closes: G128 stage 1 = LUT
p90 <= 1.5x and no design over 3x on the 261-design corpus; stage 2 (new row) = README targets.

### Wave 6: QoR speed (DeepSeek, after wave 3 stage 1)

1. G99 (MNIST at 100 MHz), with the G124 timer in: un-ignore `z020_rom_mac_timing`.
2. G42 fanout replication for critical nets only (RESEARCH rank 5), measured with
   `fmax_ratio_hx`. If it again gives no gain, close the row with the measured negative.
3. G5: timing-driven placement improvements (RESEARCH rank 4) measured as Vivado-timed Fmax.

Honest outlook: Vivado speed parity is not a days item. Defensible "closed" for G5:
`fmax_ratio_hx` >= 0.85 on pico and ibex (RESEARCH phase 2 gate). 95% is a later, new row.

### Wave 7: Vivado-ground-truth coverage (Claude, cluster Vivado; any time after wave 1)

G53 (SRL; DeepSeek adds the SRL pins in `route.rs` and SRL arcs in `timing.rs`), G57 (each
remaining CMT mode), G94 (clock pips), G18 (x7v features), G11 (RAMB36). Each one is: build
the reference in Vivado on the cluster, decode with x7v, implement, verify. None blocks
Level 2.

### Wave 8: views and IDE (Claude; lowest priority, outside Level 2)

G86 with G102 and G119 first (they fill the empty 7-series tabs), then G103-G110 (golden and
schematic), G121, G24, then the other-family rows G113-G120 and G25. Defensible "closed" for
the approximation rows (G113, G115-G117, G120): each approximation either replaced by the
real data or reported by name in the view with a test that the reason is shown. Several of
these will stay open for weeks; that is acceptable because none affects a bitstream.

### What is unlikely to close in days

| Gap | Why | Measured threshold that defines closed |
|---|---|---|
| G77 | Two router rounds have not converged | Fill routes, 0 overuse, under 4 h on the cluster, x7v and board pass |
| G124 (G7, G100) | Needs FIXED_ROUTE plus a decomposition | Stage 1: never > 0.1 ns optimistic, within 0.5 ns on six designs |
| G5 | Depends on G124 and placement work | Vivado-timed Fmax >= 85% of Vivado's own on pico and ibex |
| G128 | Long tail, one cause at a time | LUT p90 <= 1.5x, no design over 3x (stage 1) |
| G8/G1 at 1.2x | No in-scope mapper cause left | Not a row target; 1.5x closes G1/G8 |
| G72 | Touches pack, emit, x7v, route | x7v verify of pico/ibex with O5 use, LUT ratio drop recorded |
| G53, G57, G11 | Each needs Vivado references | x7v verify against a Vivado build per feature |
| G25, G113, G119, G102 | Other families and analyses | As in section 1 |

## 6. Counts

| Measure | Count |
|---|---|
| Rows in the ledger | 130 |
| Closed today | 54 |
| Not closed (open, in progress, fixed-unguarded) | 76 |
| Close by merge or as obsolete (section 4: G7, G100, G41, G64, G84, G28, G26, G90) | 8 |
| Quick wins excluding G90 (section 2: G56, G122, G87, G111, G68, G85, G4, G6, G71, G75, G50) | 11 |
| Software-closable, real work (everything else except G16, G83) | 55 |
| Hardware-blocked (cannot close from software alone: G16, G83) | 2 |
| Of the 55, unlikely to close in days (G77, G124, G5, G128, G72, G53, G57, G11, G18, G25, G86, G102, G113, G119) | 14 |

Category counts over the 76 not-closed rows (one category each, as in section 1):

| Category | Count | Rows |
|---|---|---|
| correctness | 12 | G11, G25, G43, G55, G56, G57, G83, G84, G88, G94, G111, G129 |
| QoR size | 10 | G1, G8, G12, G53, G61, G66, G72, G78, G82, G128 |
| QoR speed | 4 | G5, G42, G77, G99 |
| timing accuracy | 10 | G7, G20, G41, G65, G90, G91, G92, G100, G101, G124 |
| board-observation | 1 | G16 |
| views-IDE | 23 | G24, G26, G85, G86, G87, G102-G110, G113-G121 |
| tooling-guard-only | 16 | G4, G6, G18, G19, G21, G28, G50, G51, G52, G54, G64, G68, G71, G75, G80, G122 |

Effort over the 76: S 25, M 29, L 12, XL 3, merge-only 7.
