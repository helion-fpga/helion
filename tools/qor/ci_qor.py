#!/usr/bin/env python3
"""Cluster/CI QoR wrapper around tools/qor/run.py (gap G21).

Preserves tools/qor/run.py's default regression gate (including its wall_s > 2x
failure invariant) while offering opt-in noise handling for shared cluster hosts:
  --retry-runtime-noise   Retry once on runtime-only (wall_s/t_route) >2x outliers.
  --ignore-runtime-noise  Retry once, and if only runtime-only >2x outliers remain,
                          warn instead of failing (count/slack/build regressions still fail).
"""
import argparse
import json
import os
import re
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
if HERE not in sys.path:
    sys.path.insert(0, HERE)
import run as qor_run  # noqa: E402

RUNTIME_RE = re.compile(r"^([^:]+): (wall_s|t_route) ")


def split_regressions(regressions):
    """Split regressions into (runtime_only_designs, non_runtime_regressions)."""
    rt_designs = []
    non_rt = []
    for msg in regressions:
        m = RUNTIME_RE.match(msg)
        if m:
            d = m.group(1)
            if d not in rt_designs:
                rt_designs.append(d)
        else:
            non_rt.append(msg)
    return rt_designs, non_rt


def evaluate_outcome(base, cur, targets, strict_targets, retry_fn=None, retry_noise=False, ignore_noise=False):
    """Evaluate QoR results with optional runtime-noise retry/ignore."""
    fails, warns = qor_run.compare(base, cur) if base is not None else ([], ["no baseline.json yet"])
    target_fails = qor_run.target_failures(targets) if strict_targets else []
    retried = False
    if fails and (retry_noise or ignore_noise):
        rt_designs, non_rt = split_regressions(fails)
        if rt_designs and not non_rt and retry_fn is not None:
            retried = True
            updated = retry_fn(rt_designs)
            cur = dict(cur)
            cur.update(updated)
            fails, warns = qor_run.compare(base, cur) if base is not None else ([], warns)
    if fails and ignore_noise:
        rt_designs, non_rt = split_regressions(fails)
        if rt_designs and not non_rt:
            for f in fails:
                warns.append(f"ignored runtime noise: {f}")
            fails = []
    ok = (not fails) and (not target_fails)
    return ok, cur, fails, warns, target_fails, retried


def invoke_run_py(args_list, json_path):
    cmd = [sys.executable, os.path.join(HERE, "run.py"), *args_list, "--json", json_path]
    rc = subprocess.run(cmd).returncode
    if not os.path.exists(json_path):
        raise RuntimeError(f"run.py exited {rc} without writing {json_path}")
    with open(json_path) as f:
        return rc, json.load(f)


def selftest():
    base_entry = {
        "ok": True,
        "lut": 60,
        "ff": 27,
        "carry": 3,
        "ramb18": 0,
        "ramb36": 0,
        "dsp": 0,
        "slack_ns": 6.0,
        "wall_s": 30.0,
        "t_route": 17.0,
        "deterministic": True,
    }
    base = {"pico": dict(base_entry), "blinky": dict(base_entry)}

    # Non-runtime regression (slack) must NEVER be retried or ignored.
    cur_slack = {"pico": dict(base_entry, slack_ns=5.0), "blinky": dict(base_entry)}
    ok, _, fails, _, _, retried = evaluate_outcome(
        base, cur_slack, [], False, retry_fn=lambda _: {"pico": dict(base_entry)}, retry_noise=True, ignore_noise=True
    )
    assert not ok and not retried and len(fails) == 1, (ok, retried, fails)

    # Runtime-only >2x outlier fails by default.
    cur_slow = {"pico": dict(base_entry, wall_s=70.0), "blinky": dict(base_entry)}
    ok, _, fails, _, _, _ = evaluate_outcome(base, cur_slow, [], False)
    assert not ok and len(fails) == 1, (ok, fails)

    # --retry-runtime-noise retries once and passes when the retry clears the outlier.
    seen = []
    ok, _, fails, _, _, retried = evaluate_outcome(
        base,
        cur_slow,
        [],
        False,
        retry_fn=lambda ds: (seen.extend(ds), {"pico": dict(base_entry, wall_s=31.0)})[1],
        retry_noise=True,
    )
    assert ok and retried and seen == ["pico"] and not fails, (ok, retried, seen, fails)

    # --retry-runtime-noise still fails if the retry reproduces the slowdown.
    ok, _, fails, _, _, retried = evaluate_outcome(
        base,
        cur_slow,
        [],
        False,
        retry_fn=lambda ds: {"pico": dict(base_entry, wall_s=70.0)},
        retry_noise=True,
    )
    assert not ok and retried and len(fails) == 1, (ok, retried, fails)

    # --ignore-runtime-noise downgrades persistent runtime-only noise to a warning.
    ok, _, fails, warns, _, retried = evaluate_outcome(
        base,
        cur_slow,
        [],
        False,
        retry_fn=lambda ds: {"pico": dict(base_entry, wall_s=70.0)},
        ignore_noise=True,
    )
    assert ok and retried and not fails and any("ignored runtime noise" in w for w in warns), (ok, warns)

    # Mixed runtime + count regression must still fail even with --ignore-runtime-noise.
    cur_mixed = {"pico": dict(base_entry, wall_s=70.0, lut=80), "blinky": dict(base_entry)}
    ok, _, fails, _, _, retried = evaluate_outcome(
        base, cur_mixed, [], False, retry_fn=lambda ds: {"pico": dict(base_entry)}, retry_noise=True, ignore_noise=True
    )
    assert not ok and not retried and len(fails) == 2, (ok, retried, fails)
    print("ci_qor selftest: ok")
    return 0


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--set", choices=["quick", "full"], default="quick")
    ap.add_argument("--only", help="comma-separated design names passed to run.py")
    ap.add_argument("--timeout", type=float, help="seconds per build passed to run.py")
    ap.add_argument("--json", help="write final JSON report to this path")
    ap.add_argument("--strict-targets", action="store_true", help="fail if any evaluated target fails")
    ap.add_argument("--retry-runtime-noise", action="store_true", help="retry affected design(s) once if only runtime (>2x wall_s/t_route) regressed")
    ap.add_argument("--ignore-runtime-noise", action="store_true", help="retry once, then warn instead of failing on runtime-only >2x noise")
    ap.add_argument("--selftest", action="store_true", help="check noise classification and retry logic, build nothing")
    a = ap.parse_args()
    if a.selftest:
        return selftest()

    base_args = ["--set", a.set]
    if a.only:
        base_args += ["--only", a.only]
    if a.timeout is not None:
        base_args += ["--timeout", str(a.timeout)]
    if a.strict_targets:
        base_args += ["--strict-targets"]

    with tempfile.TemporaryDirectory(prefix="helion-ci-qor-") as tmp:
        first_json = os.path.join(tmp, "first.json")
        rc, report = invoke_run_py(base_args, first_json)
        bpath = os.path.join(HERE, "baseline.json")
        base = qor_run.load("baseline.json")["designs"] if os.path.exists(bpath) else None
        if not (a.retry_runtime_noise or a.ignore_runtime_noise):
            if a.json:
                with open(a.json, "w") as f:
                    json.dump(report, f, indent=1)
            return rc

        def retry_fn(designs):
            retry_json = os.path.join(tmp, "retry.json")
            retry_args = ["--set", a.set, "--only", ",".join(designs)]
            if a.timeout is not None:
                retry_args += ["--timeout", str(a.timeout)]
            print(f"ci_qor: retrying runtime-only outlier(s): {', '.join(designs)}", flush=True)
            _, r2 = invoke_run_py(retry_args, retry_json)
            return r2["designs"]

        ok, cur, fails, warns, target_fails, retried = evaluate_outcome(
            base,
            report["designs"],
            report.get("targets", []),
            a.strict_targets,
            retry_fn=retry_fn,
            retry_noise=a.retry_runtime_noise,
            ignore_noise=a.ignore_runtime_noise,
        )
        if retried:
            report["designs"] = cur
            report["targets"] = qor_run.check_targets(qor_run.load("targets.json"), cur)
            report["regressions"] = fails
            report["warnings"] = warns
            for w in warns:
                print("ci_qor warning:", w)
            for f in fails:
                print("ci_qor REGRESSION:", f)
        if a.json:
            with open(a.json, "w") as f:
                json.dump(report, f, indent=1)
        return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
