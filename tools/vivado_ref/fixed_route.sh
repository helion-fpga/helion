#!/bin/bash
# Run Vivado on Helion's exported placement + FIXED_ROUTE (_fixed.tcl + _routes.tcl)
# and enforce G20 PASS criteria:
#   1. Every exported leaf cell has a LOC and none is moved by place_design
#   2. Every Helion net is found and FIXED_ROUTE applies without refusal/change
#   3. Zero routing errors in route_design / report_route_status
#   4. Vivado WNS is within 5% of max(period_ns, period_ns - Vivado_WNS) of Helion's WNS,
#      Vivado WHS >= 0 ns, and |Vivado WHS - Helion WHS| <= 0.050 ns when Helion WHS is given
#
# Usage:
#   bash tools/vivado_ref/fixed_route.sh <export_prefix> [helion_wns_ns] [helion_whs_ns]
#   bash tools/vivado_ref/fixed_route.sh --check-log <vivado.log> [route_status.rpt] [helion_wns_ns] [helion_whs_ns] [timing_summary_rpt]
#   bash tools/vivado_ref/fixed_route.sh --selftest
set -euo pipefail

check_logs() {
  local log="$1" rpt="${2:-}" hwns="${3:-}" hwhs="${4:-}" tsum="${5:-}" hlog="${6:-}"
  python3 - "$log" "$rpt" "$hwns" "$hwhs" "$tsum" "$hlog" <<'PY'
import os, re, sys

log_path, rpt_path, hwns_arg, hwhs_arg, tsum_path, hlog_path = sys.argv[1:7]
log = open(log_path).read()

def must_match(pat, name, expect_zero=True):
    m = re.search(pat, log)
    if not m:
        raise SystemExit(f"fixed_route FAIL: missing '{name}' line in {log_path}")
    val = int(m.group(1))
    if expect_zero and val != 0:
        raise SystemExit(f"fixed_route FAIL: {name}={val} (expected 0)")
    return val

must_match(r"helion:\s+\d+\s+cells,\s+(\d+)\s+without a LOC", "cells without LOC")
must_match(r"helion:\s+(\d+)\s+cells moved by place_design", "cells moved")
m_fix = re.search(r"helion:\s+(\d+)\s+nets on Helion's routes,\s+(\d+)\s+not", log)
if not m_fix:
    raise SystemExit(f"fixed_route FAIL: missing FIXED_ROUTE summary in {log_path}")
n_fixed, n_failed = int(m_fix.group(1)), int(m_fix.group(2))
if n_fixed <= 0 or n_failed != 0:
    raise SystemExit(f"fixed_route FAIL: applied={n_fixed} failed={n_failed}")

# Optional/new post-route checks emitted by vivado_export.rs
m_post = re.search(r"helion:\s+(\d+)\s+IS_ROUTE_FIXED,\s+(\d+)\s+unfixed,\s+(\d+)\s+changed", log)
if m_post:
    _, unfixed, changed = map(int, m_post.groups())
    if unfixed != 0 or changed != 0:
        raise SystemExit(f"fixed_route FAIL: unfixed={unfixed} changed={changed}")

# Vivado Designutils / Route errors in log
for pat in (r"(?m)^ERROR:\s+.*$", r"(?m)^CRITICAL WARNING:\s+\[Route [^\n]*$"):
    hits = re.findall(pat, log)
    if hits:
        raise SystemExit(f"fixed_route FAIL: Vivado error/critical warning: {hits[0]}")

if rpt_path and os.path.exists(rpt_path):
    rpt = open(rpt_path).read()
    m_err = re.search(r"#?\s*Nets with Routing Errors\s*:\s*(\d+)", rpt)
    if not m_err:
        m_err = re.search(r"#?\s*Route Errors\s*:\s*(\d+)", rpt)
    if m_err and int(m_err.group(1)) != 0:
        raise SystemExit(f"fixed_route FAIL: route_status errors={m_err.group(1)}")

m_wns = re.search(r"helion:\s+WNS\s+([-+]?\d+(?:\.\d+)?)\s+ns,\s+WHS\s+([-+]?\d+(?:\.\d+)?)\s+ns", log)
if not m_wns:
    raise SystemExit(f"fixed_route FAIL: missing WNS/WHS line in {log_path}")
vwns, vwhs = float(m_wns.group(1)), float(m_wns.group(2))

if vwhs < 0.0:
    raise SystemExit(f"fixed_route FAIL: Vivado WHS {vwhs:.3f} ns < 0.000 ns")

def parse_period_ns():
    env_p = os.environ.get("HELION_PERIOD_NS", "").strip()
    if env_p:
        return float(env_p)
    cand_tsum = tsum_path
    if not cand_tsum and log_path.endswith("_fixed_vivado.log"):
        cand_tsum = log_path[:-len("_fixed_vivado.log")] + "_fixed_timing_summary.rpt"
    if cand_tsum and os.path.exists(cand_tsum):
        txt = open(cand_tsum).read()
        in_clk = False
        periods = []
        for line in txt.splitlines():
            if "| Clock Summary" in line:
                in_clk = True
                continue
            if in_clk:
                if line.strip().startswith("|") or (periods and not line.strip()):
                    break
                m = re.match(r"^\s*\S+\s+\{[^}]*\}\s+([0-9]+(?:\.[0-9]+)?)\s+[0-9]+(?:\.[0-9]+)?", line)
                if m:
                    periods.append(float(m.group(1)))
        if periods:
            return max(periods)
    if hlog_path and os.path.exists(hlog_path):
        m = re.search(r'"period_ns"\s*:\s*([0-9]+(?:\.[0-9]+)?)', open(hlog_path).read())
        if m:
            return float(m.group(1))
    return None

if hwns_arg:
    hwns = float(hwns_arg)
    period_ns = parse_period_ns()
    if period_ns is None:
        period_ns = 10.0
    tol = max(0.05 * max(period_ns, period_ns - vwns), 0.05)
    diff = abs(vwns - hwns)
    if diff > tol:
        raise SystemExit(
            f"fixed_route FAIL: Vivado WNS {vwns:.3f} ns differs from Helion WNS {hwns:.3f} ns by {diff:.3f} ns (> {tol:.3f} ns, period={period_ns:.3f} ns)"
        )

if hwhs_arg:
    hwhs = float(hwhs_arg)
    hdiff = abs(vwhs - hwhs)
    if hdiff > 0.050:
        raise SystemExit(
            f"fixed_route FAIL: Vivado WHS {vwhs:.3f} ns differs from Helion WHS {hwhs:.3f} ns by {hdiff:.3f} ns (> 0.050 ns)"
        )

print(f"fixed_route PASS: fixed={n_fixed} failed={n_failed} WNS={vwns:.3f} ns WHS={vwhs:.3f} ns")
PY
}

if [ "${1:-}" = "--selftest" ]; then
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  cat > "$tmp/good.log" <<'EOF'
helion: 120 cells, 0 without a LOC after link_design
helion: 0 cells moved by place_design (must be 0)
helion: 110 nets on Helion's routes, 0 not (must be 0)
helion: 110 IS_ROUTE_FIXED, 0 unfixed, 0 changed
helion: WNS 6.410 ns, WHS 0.120 ns (on Helion's routes)
EOF
  cat > "$tmp/good_status.rpt" <<'EOF'
  Nets with Routing Errors     :          0
EOF
  cat > "$tmp/good_tsum.rpt" <<'EOF'
------------------------------------------------------------------------------------------------
| Clock Summary
| -------------
------------------------------------------------------------------------------------------------

Clock    Waveform(ns)       Period(ns)      Frequency(MHz)
-----    ------------       ----------      --------------
sys_clk  {0.000 5.000}      10.000          100.000
EOF
  cat > "$tmp/long_tsum.rpt" <<'EOF'
| Clock Summary
Clock    Waveform(ns)       Period(ns)      Frequency(MHz)
-----    ------------       ----------      --------------
sys_clk  {0.000 12.500}     25.000          40.000
EOF
  # 5% of 10.0 ns = 0.500 ns: 0.160 ns delta + 0.030 ns WHS delta passes
  check_logs "$tmp/good.log" "$tmp/good_status.rpt" "6.250" "0.090" "$tmp/good_tsum.rpt"
  # 5% of 25.0 ns = 1.250 ns: 0.800 ns delta passes when period=25 ns
  check_logs "$tmp/good.log" "$tmp/good_status.rpt" "5.610" "0.120" "$tmp/long_tsum.rpt"
  if sed 's/0 not/1 not/' "$tmp/good.log" > "$tmp/bad.log" && check_logs "$tmp/bad.log" "$tmp/good_status.rpt" "6.250" "0.120" "$tmp/good_tsum.rpt" >/dev/null 2>&1; then
    echo "fixed_route selftest FAIL: rejected log passed" >&2
    exit 1
  fi
  # > 5% WNS delta on 10 ns period (0.600 ns > 0.500 ns) must fail
  if check_logs "$tmp/good.log" "$tmp/good_status.rpt" "5.810" "0.120" "$tmp/good_tsum.rpt" >/dev/null 2>&1; then
    echo "fixed_route selftest FAIL: >5% WNS delta passed" >&2
    exit 1
  fi
  # Negative Vivado WHS must fail
  if sed 's/WHS 0.120 ns/WHS -0.010 ns/' "$tmp/good.log" > "$tmp/bad_whs.log" && check_logs "$tmp/bad_whs.log" "$tmp/good_status.rpt" "6.410" >/dev/null 2>&1; then
    echo "fixed_route selftest FAIL: negative Vivado WHS passed" >&2
    exit 1
  fi
  # |vwhs - hwhs| > 0.050 ns must fail
  if check_logs "$tmp/good.log" "$tmp/good_status.rpt" "6.410" "0.050" "$tmp/good_tsum.rpt" >/dev/null 2>&1; then
    echo "fixed_route selftest FAIL: >50ps WHS delta passed" >&2
    exit 1
  fi
  echo "fixed_route selftest: PASS"
  exit 0
fi

if [ "${1:-}" = "--check-log" ]; then
  shift
  [ $# -ge 1 ] || { echo "usage: $0 --check-log <vivado.log> [route_status.rpt] [helion_wns_ns] [helion_whs_ns] [timing_summary_rpt]" >&2; exit 2; }
  check_logs "$1" "${2:-}" "${3:-}" "${4:-}" "${5:-}"
  exit 0
fi

[ $# -ge 1 ] || { echo "usage: $0 <export_prefix> [helion_wns_ns] [helion_whs_ns]" >&2; exit 2; }
PREFIX="$1"
HWNS="${2:-${HELION_WNS_NS:-}}"
HWHS="${3:-${HELION_WHS_NS:-}}"
TCL="${PREFIX}_fixed.tcl"
ROUTES="${PREFIX}_routes.tcl"
[ -f "$TCL" ] || { echo "missing $TCL" >&2; exit 2; }
[ -f "$ROUTES" ] || { echo "missing $ROUTES" >&2; exit 2; }
if [ -z "$HWNS" ] && [ -f "${PREFIX}.log" ]; then
  HWNS=$(grep -oE '"slack_ns":[-0-9.]+' "${PREFIX}.log" | head -n1 | cut -d: -f2 || true)
fi
if [ -z "$HWHS" ] && [ -f "${PREFIX}.log" ]; then
  HWHS=$(sed -nE 's/.*hold: worst slack ([-+]?[0-9.]+) ns.*/\1/p' "${PREFIX}.log" | head -n1 || true)
fi

LOG="${PREFIX}_fixed_vivado.log"
vivado -mode batch -nojournal -log "$LOG" -source "$TCL"
check_logs "$LOG" "${PREFIX}_fixed_route_status.rpt" "$HWNS" "$HWHS" "${PREFIX}_fixed_timing_summary.rpt" "${PREFIX}.log"
