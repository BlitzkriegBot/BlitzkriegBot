#!/usr/bin/env python3
"""Execution-path vs backtest parity check on one recorded corpus.

Runs `blitzkrieg-core --backtest` twice over the SAME recorded 5m corpus, once
with the backtest profile and once with the execution (DRY kernel) profile, and
prints a per-trade diff. First output line is `verdict: pass` or `verdict: fail`.

Why a replay stands in for the execution path: the DRY kernel and the replay
share one `Core` (see core/blitzkrieg_core/tests/mode_equivalence.rs). They
differ only in the config the launcher hands them, which is exactly what the
profiles below spell out. A guard re-reads the launcher source and the
canonical baseline so the `exec` profile cannot silently drift from the code.

Profiles (CLI flags handed to the replay):
  spec        STRATEGY_TUNING 6.2 command: l2-delay, official fees, maker rebate,
              fast maintenance, canonical sizing.
  legacy-doc  the pre-alignment doc command (size-pct 10, explicit share band).
  exec        what a DRY boot runs: live-vps fill model, no maker rebate (a live
              core never credits cash the venue has not reported), per-tick
              maintenance (no --backtest-fast), canonical sizing.

Usage:
  python3 scripts/exec-backtest-parity.py --corpus c5m.jsonl
  python3 scripts/exec-backtest-parity.py --corpus c5m.jsonl --a spec --b exec \
      --export panel-export.json --out dev/tmp/parity.txt
  python3 scripts/exec-backtest-parity.py --corpus c5m.jsonl --from-ms 1798297080000 --to-ms 1798297560000
  python3 scripts/exec-backtest-parity.py --self-check --corpus c5m.jsonl  # a == b
  python3 scripts/exec-backtest-parity.py --a-report a.json --b-report b.json  # no replay

Exit code: 0 pass, 1 fail, 2 usage/tool error.
"""
import argparse
import json
import os
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BASELINE = os.path.join(ROOT, "core/blitzkrieg_core/src/canonical_baseline.json")
LAUNCHER_MAIN = os.path.join(ROOT, "core/blitzkrieg_launcher/src/main.rs")
ASSETS = "BTC,ETH,SOL,XRP,DOGE,BNB,HYPE"

COMMON = ["--auto-route", "--fee-model", "official", "--seed-balance", "1000"]
PROFILES = {
    "spec": COMMON + ["--fill-model", "l2-delay", "--maker-rebate", "--backtest-fast", "--canonical-sizing"],
    "legacy-doc": COMMON + ["--fill-model", "l2-delay", "--maker-rebate", "--backtest-fast",
                            "--size-pct", "10", "--min-shares", "5", "--max-shares", "100000"],
    "exec": COMMON + ["--fill-model", "live-vps", "--canonical-sizing"],
}

# Official taker fee, per share: 0.07 * p * (1 - p).
FEE_RATE = 0.07


def canonical_flags(binary):
    """`--canonical-sizing` when the binary has it; else the same triple read
    from the same baseline file (binaries built before the flag existed)."""
    h = subprocess.run([binary, "--help"], capture_output=True, text=True)
    if "--canonical-sizing" in h.stdout + h.stderr:
        return ["--canonical-sizing"]
    ds = json.load(open(BASELINE))["defaultSettings"]
    return ["--size-pct", ds["BK_SIZE_PCT"], "--min-shares", ds["engine.min_shares"],
            "--max-shares", ds["engine.max_shares"]]


def run_replay(binary, corpus, report, profile, lua_dir, assets):
    flags = [f for x in PROFILES[profile] for f in
             (canonical_flags(binary) if x == "--canonical-sizing" else [x])]
    cmd = [binary, "--backtest", corpus, "--backtest-report", report, *flags,
           "--assets", assets, "--no-strategy-dir", "--no-strategy-state"]
    if lua_dir:
        cmd += ["--lua-strategy-dir", lua_dir]
    env = dict(os.environ, RUST_LOG="error")
    r = subprocess.run(cmd, env=env, capture_output=True, text=True)
    if r.returncode != 0 or not os.path.exists(report):
        sys.stderr.write(r.stderr[-2000:])
        sys.exit(2)


def slice_corpus(src, dst, lo, hi):
    """Copy the corpus lines whose `at` lies in [lo, hi]. A replay starts a fresh
    $1000 account, so compare against an observed run from the same state."""
    pat = re.compile(rb'"at":(\d+)')
    kept = 0
    with open(src, "rb") as f, open(dst, "wb") as o:
        for line in f:
            m = pat.search(line)
            if m and (lo is None or int(m.group(1)) >= lo) and (hi is None or int(m.group(1)) <= hi):
                o.write(line)
                kept += 1
    if not kept:
        sys.exit("slice kept no lines: check --from-ms/--to-ms")


def derive_trades(rep):
    """Group tradeLines by (conditionId, direction); derive shares/cost/fee.

    TradeLine carries entryPrice, netPnlUsd and netPnlPct only, so
    cost = net / (pct/100) and shares = cost / entryPrice. The entry fee is the
    official formula on that notional, i.e. what a taker entry pays.
    """
    out = {}
    for t in rep.get("tradeLines", []):
        px = float(t["entryPrice"])
        net = float(t["netPnlUsd"])
        pct = float(t["netPnlPct"])
        cost = net / (pct / 100.0) if pct else 0.0
        shares = cost / px if px else 0.0
        row = {
            "strategy": t["strategy"], "asset": t["asset"], "px": px, "shares": shares,
            "cost": cost, "taker_fee": FEE_RATE * shares * px * (1 - px),
            "net": net, "reason": t["reason"], "id": t["id"],
        }
        out.setdefault((t["conditionId"], t["direction"]), []).append(row)
    for rows in out.values():
        rows.sort(key=lambda r: int(re.sub(r"\D", "", r["id"]) or 0))
    return out


def derive_export(path):
    """Observed DRY/live trades from a panel export (blitzkrieg.analysis)."""
    d = json.load(open(path))
    out = {}
    for t in d.get("trades", []):
        px = float(t["entryPrice"])
        rows = out.setdefault((t["conditionId"], t["direction"]), [])
        rows.append({
            "strategy": t["strategy"], "asset": t["asset"], "px": px, "shares": float(t["shares"]),
            "cost": float(t["costUsd"]), "taker_fee": float(t["feesUsd"]),
            "net": float(t["netPnlUsd"]), "reason": t["exitReason"], "id": t["id"],
        })
    return out


def axis_rows(rep):
    fm, fs = rep.get("fillModel", {}), rep.get("feeSchedule", {})
    strat = rep.get("strategies", [])
    first = strat[0] if strat else {}
    return [
        ("fill.takerLatency+rtt ms", f'{fm.get("takerLatencyMs")}+{fm.get("takerRttMs")}'),
        ("fill.makerLatencyMs", fm.get("makerLatencyMs")),
        ("fill.makerFillRule", fm.get("makerFillRule")),
        ("fill.makerDepthShareBps", fm.get("makerDepthShareBps")),
        ("fee.schedule", fs.get("name")),
        ("fee.makerRebateUsd (modeled)", rep.get("makerRebateUsd")),
        ("entry.makerTimeoutMs", rep.get("entryMakerTimeoutMs")),
        ("size.effectiveSizePct", first.get("effectiveSizePct")),
        ("size.effectiveMin/MaxShares", f'{first.get("effectiveMinShares")}/{first.get("effectiveMaxShares")}'),
        ("size.entryBudgetUsd@end", first.get("entryBudgetUsd")),
        ("route.enabled strategies", ",".join(sorted(s["name"] for s in strat if s.get("enabled")))),
        ("gate.exemptions", json.dumps({s["name"]: [s.get("gateExemptions"), s.get("gateExemptionTimingFloorSec")]
                                         for s in strat}, sort_keys=True)),
    ]


def source_guard(profile):
    """Fail-closed drift guard: the exec profile must match the code it models."""
    problems = []
    try:
        src = open(LAUNCHER_MAIN).read()
        m = re.search(r'BK_DRY_FILL_MODEL.*?unwrap_or_else\(\|\| "([a-z0-9-]+)"\.to_string\(\)\)', src, re.S)
        want = PROFILES[profile][PROFILES[profile].index("--fill-model") + 1] if profile == "exec" else None
        if profile == "exec":
            if not m:
                problems.append("cannot find the BK_DRY_FILL_MODEL default in launcher main.rs")
            elif m.group(1) != want:
                problems.append(f"launcher DRY default fill model is {m.group(1)!r}, exec profile uses {want!r}")
    except OSError as e:
        problems.append(f"source guard unreadable: {e}")
    return problems


def close(a, b, tol):
    return abs(a - b) <= tol


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--corpus")
    ap.add_argument("--binary", default=os.path.join(ROOT, "target/release/blitzkrieg-core"))
    ap.add_argument("--lua-dir", default=os.path.join(ROOT, "user_layer/strategies_lua"))
    ap.add_argument("--assets", default=ASSETS)
    ap.add_argument("--a", default="spec", choices=sorted(PROFILES))
    ap.add_argument("--b", default="exec", choices=sorted(PROFILES))
    ap.add_argument("--a-report")
    ap.add_argument("--b-report")
    ap.add_argument("--export", help="panel export JSON: observed DRY trades, compared to side B")
    ap.add_argument("--from-ms", type=int, help="keep corpus lines with at >= this (a fresh-account window)")
    ap.add_argument("--to-ms", type=int, help="keep corpus lines with at <= this")
    ap.add_argument("--self-check", action="store_true", help="run profile A twice (determinism check)")
    ap.add_argument("--out-dir", default=os.path.join(ROOT, "dev/tmp/parity"))
    ap.add_argument("--out", help="also write the text report here")
    ap.add_argument("--tol-usd", type=float, default=0.01)
    ap.add_argument("--tol-shares", type=float, default=0.5)
    args = ap.parse_args()

    if args.self_check:
        args.b = args.a
    os.makedirs(args.out_dir, exist_ok=True)
    reps = {}
    if args.corpus and (args.from_ms is not None or args.to_ms is not None):
        sliced = os.path.join(args.out_dir, "slice.jsonl")
        slice_corpus(args.corpus, sliced, args.from_ms, args.to_ms)
        args.corpus = sliced
    for side, prof, given in (("a", args.a, args.a_report), ("b", args.b, args.b_report)):
        path = given or os.path.join(args.out_dir, f"{side}-{prof}.json")
        if not given:
            if not args.corpus:
                ap.error("--corpus is required unless both --a-report and --b-report are given")
            run_replay(args.binary, args.corpus, path, prof, args.lua_dir, args.assets)
        reps[side] = json.load(open(path))

    lines, problems = [], []
    problems += source_guard(args.b)
    ax_a, ax_b = axis_rows(reps["a"]), axis_rows(reps["b"])
    lines.append(f"axes (A={args.a}, B={args.b}):")
    for (k, va), (_, vb) in zip(ax_a, ax_b):
        mark = "  " if va == vb else "!="
        lines.append(f"  {mark} {k:34s} A={va}  B={vb}")
        if va != vb:
            problems.append(f"axis {k}: A={va} B={vb}")

    ta, tb = derive_trades(reps["a"]), derive_trades(reps["b"])
    obs = derive_export(args.export) if args.export else None
    lines.append("")
    lines.append("trades (per conditionId/direction; shares & cost derived from net/pct/entryPrice):")
    keys = sorted(set(ta) | set(tb) | (set(obs) if obs else set()))
    n_diff = 0
    for key in keys:
        ra, rb = ta.get(key, []), tb.get(key, [])
        ro = obs.get(key, []) if obs else []
        for i in range(max(len(ra), len(rb), len(ro))):
            a = ra[i] if i < len(ra) else None
            b = rb[i] if i < len(rb) else None
            o = ro[i] if i < len(ro) else None
            tag = f"{key[0][:12]} {key[1]:4s}#{i}"
            if a is None or b is None:
                n_diff += 1
                side = "A only" if b is None else "B only"
                lines.append(f"  DIFF {tag} {side}: {(a or b)['strategy']} px={(a or b)['px']:.4f} net={(a or b)['net']:+.4f}")
                continue
            d = []
            if not close(a["px"], b["px"], 1e-9):
                d.append(f'price {a["px"]:.4f}->{b["px"]:.4f}')
            if not close(a["shares"], b["shares"], args.tol_shares):
                d.append(f'shares {a["shares"]:.2f}->{b["shares"]:.2f}')
            if not close(a["taker_fee"], b["taker_fee"], args.tol_usd):
                d.append(f'fee {a["taker_fee"]:.4f}->{b["taker_fee"]:.4f}')
            if not close(a["net"], b["net"], args.tol_usd):
                d.append(f'net {a["net"]:+.4f}->{b["net"]:+.4f}')
            if a["strategy"] != b["strategy"]:
                d.append(f'strategy {a["strategy"]}->{b["strategy"]}')
            if a["reason"] != b["reason"]:
                d.append(f'exit {a["reason"]}->{b["reason"]}')
            if d:
                n_diff += 1
            lines.append(f'  {"DIFF" if d else "ok  "} {tag} {a["strategy"]}: ' + ("; ".join(d) if d else
                         f'px={a["px"]:.4f} shares={a["shares"]:.1f} net={a["net"]:+.4f}'))
            if o:
                od = []
                if not close(o["px"], b["px"], 0.0051):
                    od.append(f'price obs {o["px"]:.4f} vs B {b["px"]:.4f}')
                if not close(o["shares"], b["shares"], args.tol_shares):
                    od.append(f'shares obs {o["shares"]:.1f} vs B {b["shares"]:.1f}')
                if not close(o["net"], b["net"], args.tol_usd):
                    od.append(f'net obs {o["net"]:+.4f} vs B {b["net"]:+.4f}')
                lines.append(f'       observed(export): ' + ("; ".join(od) if od else "matches B"))
                if od:
                    n_diff += 1
    if n_diff:
        problems.append(f"{n_diff} trade diff(s) (A vs B, or observed export vs B)")
    ma, mb = reps["a"]["trades"], reps["b"]["trades"]
    lines.append("")
    lines.append(f'totals: A closed={ma["closed"]} net={ma["netPnlUsd"]:+.2f} fees={ma["feesUsd"]:.2f} | '
                 f'B closed={mb["closed"]} net={mb["netPnlUsd"]:+.2f} fees={mb["feesUsd"]:.2f}')
    verdict = "pass" if not problems else "fail"
    head = [f"verdict: {verdict}"]
    head += [f"  - {p}" for p in problems]
    text = "\n".join(head + [""] + lines) + "\n"
    sys.stdout.write(text)
    if args.out:
        os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
        open(args.out, "w").write(text)
    sys.exit(0 if verdict == "pass" else 1)


if __name__ == "__main__":
    main()
