#!/usr/bin/env python3
"""
Reproducible Smart-Route L2 Archive Replay, Parameter Perturbation, and
Block Bootstrap Validation Harness.

Audits:
  1. Local L2 orderbook archive microstructure (`data/archive/events*.jsonl`):
     spread distribution, top-of-book depth, and Maker->Taker upgrade surface.
  2. 30-day strict blind walk-forward (`data/audit/walkforward-30d-latest.json`)
     with deterministic parameter perturbation across Maker/Taker fee & slippage
     regimes (modeling Maker-First execution discipline vs unguarded Taker).
  3. Block Bootstrap confidence intervals (mean, CI90, P(Net>0), PeakDD p50/p95)
     over the 6 blind time blocks so stability is measured honestly.
  4. Optional live invocation of `blitzkrieg-core --replay ... --auto-route
     --fill-model l2-delay --fee-model official` when `--run-core-replay` is set.
"""
import argparse
import glob
import json
import math
import os
import random
import statistics
import subprocess
import sys
import time
from typing import Any, Dict, List, Optional, Tuple


# Default Maker-First core directional pool (post band-gate & passive exclusion).
DEFAULT_CORE_STRATEGIES = [
    "volatile_obi_reversion_5m_maker",
    "elevated_vol_breakout_maker",
    "obi_pressure_5m_maker",
    "obi_velocity_5m_maker",
]

# Parameter perturbation scenarios: (label, taker_share, taker_k, slip_cents)
PERTURBATION_GRID = [
    ("maker_0fee_0slip", 0.00, 0.00, 0.00),
    ("maker_adverse_02c", 0.00, 0.00, 0.20),
    ("maker_adverse_05c", 0.00, 0.00, 0.50),
    ("maker_first_80_20_03c", 0.20, 0.07, 0.30),
    ("hybrid_50_50_05c", 0.50, 0.07, 0.50),
    ("taker_official_05c", 1.00, 0.07, 0.50),
    ("taker_stress_10c", 1.00, 0.07, 1.00),
]


def polymarket_taker_fee_per_share(price: float, k: float = 0.07) -> float:
    """Official Polymarket crypto curve approximation: k * p * (1 - p)."""
    p = max(0.01, min(0.99, price))
    return k * p * (1.0 - p)


def block_bootstrap_stats(
    blocks: List[float],
    n_resamples: int = 500,
    seed: int = 20261221,
) -> Dict[str, Any]:
    """Deterministic Block Bootstrap over time-ordered PnL blocks."""
    if not blocks:
        return {
            "blocks_n": 0,
            "blocks_pos": 0,
            "observed_net": 0.0,
            "boot_mean": 0.0,
            "ci90_low": 0.0,
            "ci90_high": 0.0,
            "prob_positive": 0.0,
            "peak_dd_p50": 0.0,
            "peak_dd_p95": 0.0,
        }
    rng = random.Random(seed)
    m = len(blocks)
    totals: List[float] = []
    dds: List[float] = []
    for _ in range(n_resamples):
        sample = [blocks[rng.randrange(m)] for _ in range(m)]
        cum = 0.0
        peak = 0.0
        max_dd = 0.0
        for v in sample:
            cum += v
            if cum > peak:
                peak = cum
            dd = peak - cum
            if dd > max_dd:
                max_dd = dd
        totals.append(cum)
        dds.append(max_dd)
    totals.sort()
    dds.sort()
    ci_lo = totals[max(0, int(0.05 * n_resamples))]
    ci_hi = totals[min(n_resamples - 1, int(0.95 * n_resamples))]
    dd_p50 = dds[n_resamples // 2]
    dd_p95 = dds[min(n_resamples - 1, int(0.95 * n_resamples))]
    prob_pos = sum(1 for x in totals if x > 0.0) / float(n_resamples)
    return {
        "blocks_n": m,
        "blocks_pos": sum(1 for x in blocks if x > 0.0),
        "observed_net": round(sum(blocks), 2),
        "boot_mean": round(sum(totals) / float(n_resamples), 2),
        "ci90_low": round(ci_lo, 2),
        "ci90_high": round(ci_hi, 2),
        "prob_positive": round(prob_pos, 4),
        "peak_dd_p50": round(dd_p50, 2),
        "peak_dd_p95": round(dd_p95, 2),
    }


def perturb_strategy_blind(
    strat: Dict[str, Any],
    notional_usd: float,
    taker_share: float,
    taker_k: float,
    slip_cents: float,
) -> Dict[str, Any]:
    """Apply deterministic fee + slippage perturbation to a blind walk-forward strategy."""
    blind = strat.get("blind", {})
    n = int(blind.get("n", 0))
    gross = float(blind.get("gross", 0.0))
    blocks = [float(x) for x in blind.get("blocks", [])]
    params = strat.get("params", {})
    min_px = float(params.get("min_px", 0.45))
    max_px = float(params.get("max_px", 0.65))
    mid_px = max(0.05, min(0.95, 0.5 * (min_px + max_px)))
    avg_shares = notional_usd / mid_px if mid_px > 0 else 0.0

    # Per-trade execution drag: taker fee on taker_share + slippage on all fills.
    fee_per_trade = taker_share * avg_shares * polymarket_taker_fee_per_share(mid_px, taker_k)
    slip_per_trade = avg_shares * (slip_cents / 100.0)
    total_fee = fee_per_trade * n
    total_slip = slip_per_trade * n
    total_drag = total_fee + total_slip
    adj_net = gross - total_drag

    if blocks:
        drag_per_block = total_drag / float(len(blocks))
        adj_blocks = [b - drag_per_block for b in blocks]
    else:
        adj_blocks = []

    return {
        "name": strat.get("name", "unknown"),
        "n": n,
        "gross": round(gross, 2),
        "est_fees": round(total_fee, 2),
        "est_slip": round(total_slip, 2),
        "net": round(adj_net, 2),
        "blocks": [round(b, 2) for b in adj_blocks],
    }


def scan_l2_archive(archive_paths: List[str], max_lines: int = 250000) -> Dict[str, Any]:
    """Scan local L2 orderbook archive files for microstructure telemetry."""
    snapshots = 0
    lines_read = 0
    tokens = set()
    spreads: List[float] = []
    top_bid_usd: List[float] = []
    top_ask_usd: List[float] = []
    high_prob_tight = 0
    high_prob_total = 0

    for path in archive_paths:
        if not os.path.isfile(path):
            continue
        with open(path, "r", encoding="utf-8", errors="ignore") as f:
            for line in f:
                if lines_read >= max_lines:
                    break
                lines_read += 1
                if '"books"' not in line:
                    continue
                try:
                    rec = json.loads(line)
                except json.JSONDecodeError:
                    continue
                books = rec.get("books")
                if not isinstance(books, list):
                    continue
                for b in books:
                    if not isinstance(b, dict):
                        continue
                    tid = b.get("id") or b.get("asset_id") or b.get("token_id")
                    if tid:
                        tokens.add(str(tid))
                    bids = b.get("b") or []
                    asks = b.get("a") or []
                    if not bids or not asks:
                        continue
                    try:
                        best_bid = max(float(lvl[0]) for lvl in bids if len(lvl) >= 2)
                        best_ask = min(float(lvl[0]) for lvl in asks if len(lvl) >= 2)
                        bid_sz = sum(float(lvl[1]) for lvl in bids if abs(float(lvl[0]) - best_bid) < 1e-9)
                        ask_sz = sum(float(lvl[1]) for lvl in asks if abs(float(lvl[0]) - best_ask) < 1e-9)
                    except (ValueError, TypeError):
                        continue
                    if best_bid <= 0.0 or best_ask <= 0.0 or best_ask < best_bid:
                        continue
                    sp = best_ask - best_bid
                    snapshots += 1
                    spreads.append(sp)
                    top_bid_usd.append(best_bid * bid_sz)
                    top_ask_usd.append(best_ask * ask_sz)
                    if best_ask >= 0.80:
                        high_prob_total += 1
                        if sp <= 0.02:
                            high_prob_tight += 1
        if lines_read >= max_lines:
            break

    if not spreads:
        return {
            "files_scanned": len(archive_paths),
            "lines_read": lines_read,
            "book_snapshots": 0,
            "unique_tokens": len(tokens),
        }

    spreads.sort()
    top_bid_usd.sort()
    top_ask_usd.sort()
    n = len(spreads)
    tight_2c = sum(1 for s in spreads if s <= 0.020001)
    return {
        "files_scanned": len(archive_paths),
        "lines_read": lines_read,
        "book_snapshots": snapshots,
        "unique_tokens": len(tokens),
        "spread_median": round(spreads[n // 2], 4),
        "spread_p90": round(spreads[min(n - 1, int(0.90 * n))], 4),
        "spread_le_2c_pct": round(100.0 * tight_2c / n, 2),
        "top_bid_usd_median": round(top_bid_usd[n // 2], 2),
        "top_ask_usd_median": round(top_ask_usd[n // 2], 2),
        "high_prob_snapshots": high_prob_total,
        "high_prob_tight_2c_pct": round(
            100.0 * high_prob_tight / high_prob_total, 2
        ) if high_prob_total > 0 else 0.0,
    }


def run_core_replay_if_requested(
    core_bin: str,
    archive_file: str,
    timeout_sec: int = 120,
) -> Dict[str, Any]:
    if not os.path.isfile(core_bin):
        return {"ran": False, "reason": f"binary not found: {core_bin}"}
    if not os.path.isfile(archive_file):
        return {"ran": False, "reason": f"archive not found: {archive_file}"}
    cmd = [
        core_bin,
        "--replay",
        archive_file,
        "--auto-route",
        "--fill-model",
        "l2-delay",
        "--fee-model",
        "official",
    ]
    t0 = time.time()
    try:
        proc = subprocess.run(
            cmd,
            capture_output=True,
            text=True,
            timeout=timeout_sec,
            check=False,
        )
        return {
            "ran": True,
            "cmd": " ".join(cmd),
            "rc": proc.returncode,
            "elapsed_sec": round(time.time() - t0, 2),
            "stdout_tail": proc.stdout[-800:],
            "stderr_tail": proc.stderr[-400:],
        }
    except subprocess.TimeoutExpired:
        return {"ran": True, "cmd": " ".join(cmd), "rc": -1, "error": "timeout"}


def run_audit(
    walkforward_path: str,
    archive_glob: str,
    core_strategies: List[str],
    n_boot: int = 500,
    max_archive_lines: int = 250000,
    run_core_replay: bool = False,
    core_bin: str = "",
) -> Dict[str, Any]:
    with open(walkforward_path, "r", encoding="utf-8") as f:
        wf = json.load(f)

    notional = float(wf.get("cost_model", {}).get("notional_usd", 20.0))
    all_strats = wf.get("strategies", [])
    core_set = set(core_strategies)
    selected = [s for s in all_strats if s.get("name") in core_set]
    if not selected:
        selected = all_strats[:4]

    perturbation_rows = []
    for label, taker_share, taker_k, slip_cents in PERTURBATION_GRID:
        per_strat = [
            perturb_strategy_blind(s, notional, taker_share, taker_k, slip_cents)
            for s in selected
        ]
        n_blocks = max((len(x["blocks"]) for x in per_strat), default=0)
        port_blocks = [0.0] * n_blocks
        for x in per_strat:
            for i, bv in enumerate(x["blocks"]):
                port_blocks[i] += bv
        boot = block_bootstrap_stats(port_blocks, n_resamples=n_boot)
        perturbation_rows.append(
            {
                "scenario": label,
                "taker_share": taker_share,
                "taker_k": taker_k,
                "slip_cents": slip_cents,
                "trades_n": sum(x["n"] for x in per_strat),
                "gross_usd": round(sum(x["gross"] for x in per_strat), 2),
                "fees_usd": round(sum(x["est_fees"] for x in per_strat), 2),
                "slip_usd": round(sum(x["est_slip"] for x in per_strat), 2),
                "net_usd": round(sum(x["net"] for x in per_strat), 2),
                "bootstrap": boot,
            }
        )

    archive_paths = sorted(glob.glob(archive_glob))
    l2_stats = scan_l2_archive(archive_paths, max_lines=max_archive_lines)

    core_replay_res: Optional[Dict[str, Any]] = None
    if run_core_replay and archive_paths:
        core_replay_res = run_core_replay_if_requested(core_bin, archive_paths[-1])

    return {
        "generated_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "walkforward_source": walkforward_path,
        "rounds_total": wf.get("rounds_total"),
        "markets_blind": wf.get("markets_blind"),
        "notional_usd": notional,
        "core_strategies": [s.get("name") for s in selected],
        "l2_archive_telemetry": l2_stats,
        "perturbation_bootstrap": perturbation_rows,
        "core_replay": core_replay_res,
    }


def format_markdown(report: Dict[str, Any]) -> str:
    lines = [
        "# Smart-Route L2 Replay, Perturbation & Block Bootstrap Audit",
        "",
        f"- Generated: `{report['generated_at']}`",
        f"- Blind markets: `{report['markets_blind']}` (notional: `${report['notional_usd']:.2f}`)",
        f"- Core Maker-First pool: `{', '.join(report['core_strategies'])}`",
        "",
        "## L2 Orderbook Archive Telemetry",
    ]
    l2 = report["l2_archive_telemetry"]
    lines.append(
        f"- Files scanned: `{l2.get('files_scanned', 0)}`, "
        f"book snapshots: `{l2.get('book_snapshots', 0)}`, "
        f"unique tokens: `{l2.get('unique_tokens', 0)}`"
    )
    if l2.get("book_snapshots", 0) > 0:
        lines.append(
            f"- Spread median: `{l2['spread_median']}`, p90: `{l2['spread_p90']}`, "
            f"`<= 2c`: `{l2['spread_le_2c_pct']}%`, "
            f"high-prob (`>= 0.80`) tight `<= 2c`: `{l2['high_prob_tight_2c_pct']}%`"
        )
    lines.extend(
        [
            "",
            "## Parameter Perturbation & Block Bootstrap (Blind Portfolio)",
            "| Scenario | Taker% | Slip(c) | Gross($) | Fees($) | Net($) | Boot CI90($) | P(Net>0) | Blocks+ |",
            "|---|---:|---:|---:|---:|---:|---|---:|---:|",
        ]
    )
    for row in report["perturbation_bootstrap"]:
        b = row["bootstrap"]
        lines.append(
            f"| `{row['scenario']}` | {row['taker_share']*100:.0f}% | {row['slip_cents']:.2f} "
            f"| {row['gross_usd']:+.2f} | {row['fees_usd']:.2f} | {row['net_usd']:+.2f} "
            f"| [{b['ci90_low']:+.2f}, {b['ci90_high']:+.2f}] | {b['prob_positive']*100:.1f}% "
            f"| {b['blocks_pos']}/{b['blocks_n']} |"
        )
    return "\n".join(lines) + "\n"


def run_self_test() -> None:
    """Deterministic unit verification with zero external file dependencies."""
    b1 = block_bootstrap_stats([100.0, 120.0, -20.0, 80.0, 90.0, 110.0], n_resamples=300, seed=42)
    b2 = block_bootstrap_stats([100.0, 120.0, -20.0, 80.0, 90.0, 110.0], n_resamples=300, seed=42)
    assert b1 == b2, "bootstrap must be deterministic for fixed seed"
    assert b1["observed_net"] == 480.0
    assert b1["blocks_pos"] == 5 and b1["blocks_n"] == 6
    assert b1["prob_positive"] > 0.95

    neg = block_bootstrap_stats([-100.0, -80.0, -50.0, -90.0, -40.0, -60.0], n_resamples=200, seed=42)
    assert neg["prob_positive"] == 0.0
    assert neg["peak_dd_p50"] > 0.0

    mock_strat = {
        "name": "mock_maker",
        "params": {"min_px": 0.45, "max_px": 0.55},
        "blind": {"n": 100, "gross": 120.0, "blocks": [20.0] * 6},
    }
    mk = perturb_strategy_blind(mock_strat, 20.0, taker_share=0.0, taker_k=0.07, slip_cents=0.0)
    tk = perturb_strategy_blind(mock_strat, 20.0, taker_share=1.0, taker_k=0.07, slip_cents=0.5)
    assert mk["net"] == 120.0 and mk["est_fees"] == 0.0
    assert tk["est_fees"] > 0.0 and tk["est_slip"] > 0.0 and tk["net"] < mk["net"]
    print("route-l2-replay-audit self-test: PASS")


def main() -> int:
    repo_root = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
    parser = argparse.ArgumentParser(description="Smart-Route L2 Replay & Bootstrap Audit")
    parser.add_argument("--self-test", action="store_true", help="Run deterministic unit self-test")
    parser.add_argument(
        "--walkforward",
        default=os.path.join(repo_root, "data", "audit", "walkforward-30d-latest.json"),
    )
    parser.add_argument(
        "--archive-glob",
        default=os.path.join(repo_root, "data", "archive", "events*.jsonl"),
    )
    parser.add_argument("--max-archive-lines", type=int, default=250000)
    parser.add_argument("--boot", type=int, default=500)
    parser.add_argument("--run-core-replay", action="store_true")
    parser.add_argument(
        "--core-bin",
        default=os.path.join(repo_root, "target", "release", "blitzkrieg-core"),
    )
    parser.add_argument("--out-json", default="")
    parser.add_argument("--out-md", default="")
    args = parser.parse_args()

    if args.self_test:
        run_self_test()
        return 0

    report = run_audit(
        walkforward_path=args.walkforward,
        archive_glob=args.archive_glob,
        core_strategies=DEFAULT_CORE_STRATEGIES,
        n_boot=args.boot,
        max_archive_lines=args.max_archive_lines,
        run_core_replay=args.run_core_replay,
        core_bin=args.core_bin,
    )
    md = format_markdown(report)
    if args.out_json:
        os.makedirs(os.path.dirname(os.path.abspath(args.out_json)), exist_ok=True)
        with open(args.out_json, "w", encoding="utf-8") as f:
            json.dump(report, f, indent=2)
    if args.out_md:
        os.makedirs(os.path.dirname(os.path.abspath(args.out_md)), exist_ok=True)
        with open(args.out_md, "w", encoding="utf-8") as f:
            f.write(md)
    print(md)
    return 0


if __name__ == "__main__":
    sys.exit(main())
