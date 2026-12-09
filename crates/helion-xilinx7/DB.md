# Xilinx 7-series database sources (Worker A notes)

The raw Project X-Ray database is **not** committed to git. It lives at
`~/workspace/xilinx-dbsrc/` on the dev box (override with `HELION_XILINX_DB`).

## Provenance (all open data, CC0 / permissive)

- DB: `f4pga/prjxray-db` (CC0), `master` as of 2026-10-12.
  `xc7a35t` maps to the `xc7a50t` die fabric (`artix7/mapping/devices.yaml`:
  `"xc7a35t": {fabric: "xc7a50t"}`), so fabric files come from
  `artix7/xc7a50t/` and part/package files from `artix7/xc7a35tcsg324-1/`.
- Validation tools only (never runtime): `fasm2frames.py` and
  `tools/xc7frames2bit.cc` from `f4pga/prjxray`.
- Golden reference: `openXC7/demo-projects`, `blinky-digilent-arty/blinky.bit`
  (2.19 MB, matches 5408 frames x 101 words x 4 bytes) plus `blinky.v`,
  `blinky.xdc` (clk=E3, led=H5).

## openXC7/prjxray-db 0c3504f (checked 2026-11-19)

`openXC7/prjxray-db@0c3504f26f5cf77b6a7605c7bc83ebe1ac67b26f` (a fork of the
above) adds spartan7, kintex7 and virtex7, and works as the only database
root. Against f4pga master for artix7/zynq7: the xc7z020 tilegrid, tileconn,
part.json and package pins are identical; 74 of the 80 differing files only
add lines; the rest are zynq7's part list and a few ppips in HCLK_IOI3 and
GTP_COMMON tiles. With the same zedbit (b1c2c92) both databases give
byte-identical bitstreams for blinky, the PicoRV32 SoC, the MMCM design, the
Ibex SoC, the 240-RAM fill and the 192-DSP fill (ZedBoard), and for a counter
and PicoRV32 on all four boards (`tools/x7v/tests/boards.sh`); x7v verify
passes all of them decoding with 0c3504f. Neither database ships
`required_features.fasm` for xc7z020clg484-1; the loader takes the same die's
xc7z020clg400-1 file (G79). openXC7's spartan7 has none for any part.

## openXC7/prjxray-db 837a963 (checked 2026-12-09, Spartan-7)

`openXC7/prjxray-db@837a9631e18f0ee28bd90036653787da19308bfb` (2026-12-08) is
the database `tests/parts_spartan7.rs` is checked against. Spartan-7 state in
it: fabrics for xc7s25, xc7s50 and xc7s100 (xc7s75 maps onto xc7s100). xc7s6
and xc7s15 have part directories (IDCODE, 1,324 frames, package pins) but no
fabric and are not in `parts.yaml`, so `parts::resolve` reports them as
unknown parts. The package pin tables of xc7s75/xc7s100 list 188 (FGGA484) and
250 (FGGA676) user I/Os against the datasheet's 338 and 400. No part has a
`required_features.fasm`. `tools/x7v/tests/parts.sh` builds and verifies a
counter and PicoRV32 for parts without a board.

With the `xc7s15` fabric added (tilegrid.json derived by
`utils/tilegrid_derive.py` from a Vivado 2025.2 grid dump, tileconn.json the
family's, `parts.yaml` and `devices.yaml` entries for xc7s6 and xc7s15, both
mapped to it) xc7s6 and xc7s15 resolve and load: 4,823 tiles on a 91 x 53
grid, 2,000 slices, 10 RAMB36, 20 DSP48, 16 BUFGCTRL, 1,324 frames, 100 user
I/Os per package. xc7s6 is the same die with its own IDCODE: Vivado reports
the identical tile grid for both, though the xc7s6 datasheet has 3,750 LUTs,
5 RAMB36 and 10 DSP48, so the model lets a design be placed on xc7s6 that the
part cannot hold.

## Layout under `~/workspace/xilinx-dbsrc/`

- `artix7/xc7a50t/tilegrid.json` (6.6 MB, 18055 tiles) and `tileconn.json`
  (11.9 MB, 748 stitch entries)
- `artix7/xc7a35tcsg324-1/part.json` (idcode `0x0362D093`, 5408 frames),
  `package_pins.csv` (212 pins)
- `artix7/tile_type_*.json` (128 files), `segbits_*.db` (56),
  `mask_*.db` (45), `ppips_*.db` (67)
- `tools/prjxray/`, `tools/openxc7-blinky/`

## Key facts baked into `helion-xilinx7`

- Tilegrid key: tile name (`INT_L_X0Y0`); entry has `grid_x/grid_y`,
  `type`, `sites` (name -> site type), `bits` (bus -> baseaddr/frames/offset/words).
- `tileconn.json` entries: `tile_types: [A, B]`, `grid_deltas: [dx, dy]`
  relative to the A tile; `wire_pairs: [[wire_in_A, wire_in_B], ...]`.
- Frame math: `frame = baseaddr + frame_offset`,
  `word = offset + bitpos / 32`, `bit = bitpos % 32`.
- The grid is the 50T die: 4075 CLB tiles = 8150 slices (the real 35T has
  5200; the DB simply reuses the 50T fabric, and the 35T bitstream frame
  count 5408 matches the golden blinky.bit size).
- E3 (clk) -> `IOB_X1Y76` on `RIOB33_X43Y75`, bank 35;
  H5 (led) -> `IOB_X1Y51` on `RIOB33_X43Y51`, bank 35.
- `segbits` bit tokens are `[!]frame_offset_bitpos`; this DB revision has no
  `<const0>`/`<candidates>` lines (parsers tolerate them anyway).
- Pip names: `TILE.SRC->DST` / `TILE.SRC->>DST`; `is_directional`/`is_pseudo`
  are loose `"1"`/`1` values.
