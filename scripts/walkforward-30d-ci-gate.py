#!/usr/bin/env python3
"""30-day strict blind walk-forward & drawdown regression gate (CI + local).

Evaluates 3 orthogonal alpha families + the Regime-Edge smart router on
pm5m_30d.jsonl + binance_spot_30d_1m.json (70% train / 30% strict blind,
zero lookahead) under both Maker (0 fee, 0 slip) and Taker (k=0.07, 0.5c slip)
cost models, computes max drawdown, 6-block stability, and pairwise round PnL
correlation, and fails CI (exit 1) if any guarded metric degrades vs baseline.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import sys
import time
from collections import defaultdict
from pathlib import Path
from typing import Callable

NOTIONAL_USD = 20.0
TAKER_K = 0.07
TAKER_SLIP_CENTS = 0.5
NUM_BLOCKS = 6
STRAT_ORDER = (
    "spot_pm_lead_lag",
    "btc_alt_cross_lead",
    "late_spot_drift",
    "regime_edge_router",
)


def taker_fee_usd(notional: float, px: float, k: float = TAKER_K) -> float:
    # Polymarket parabolic taker fee approximation: k * p * (1-p) per share.
    shares = notional / px
    return shares * k * px * (1.0 - px)


def apply_cost(px: float, is_win: bool, fee_mode: str, notional: float = NOTIONAL_USD) -> tuple[float, float]:
    """Return (net_pnl_usd, fee_usd) for one resolved binary trade."""
    if fee_mode == "maker":
        eff_px = px
        fee = 0.0
    else:
        eff_px = min(0.99, px + TAKER_SLIP_CENTS / 100.0)
        fee = taker_fee_usd(notional, eff_px)
    gross = notional * (1.0 - eff_px) / eff_px if is_win else -notional
    return gross - fee, fee


def build_spot_index(raw_spot: dict) -> dict[str, dict[int, tuple[float, float, float, float]]]:
    return {
        asset: {
            int(r[0] // 1000): (float(r[1]), float(r[2]), float(r[3]), float(r[4]))
            for r in rows
        }
        for asset, rows in raw_spot.items()
    }


def spot_from_open_bps(spot_idx: dict, asset: str, slot: int, ts: int) -> float | None:
    m = spot_idx.get(asset)
    if not m:
        return None
    op = m.get(slot)
    cur = m.get(((ts // 60) - 1) * 60)
    if not op or not cur or op[0] <= 0:
        return None
    return (cur[3] - op[0]) / op[0] * 10000.0


def spot_vol3_bps(spot_idx: dict, asset: str, ts: int) -> float | None:
    m = spot_idx.get(asset)
    if not m:
        return None
    m1 = ((ts // 60) - 1) * 60
    hi = lo = None
    for k in (m1, m1 - 60, m1 - 120):
        c = m.get(k)
        if c:
            hi = c[1] if hi is None or c[1] > hi else hi
            lo = c[2] if lo is None or c[2] < lo else lo
    return ((hi - lo) / lo * 10000.0) if (lo and lo > 0) else None


def summarize_trades(trades: list[tuple[int, float, bool, str]], min_slot: int, max_slot: int) -> dict:
    """Summarize chronological (slot, px, is_win, fee_mode) trades."""
    n = len(trades)
    if n == 0:
        return {
            "n": 0,
            "wr_pct": 0.0,
            "be_pct": 0.0,
            "edge_pct": 0.0,
            "net_usd": 0.0,
            "fees_usd": 0.0,
            "pf": 0.0,
            "t_stat": 0.0,
            "max_dd_usd": 0.0,
            "dd_multiple": 0.0,
            "calmar": 0.0,
            "pos_blocks": 0,
            "blocks_total": NUM_BLOCKS,
            "blocks": [0.0] * NUM_BLOCKS,
        }

    ordered = sorted(trades, key=lambda x: x[0])
    w = 0
    spx = 0.0
    gp = gl = fees = eq = peak = max_dd = 0.0
    span = max(1, max_slot - min_slot + 1)
    blocks = [0.0] * NUM_BLOCKS

    for slot, px, is_win, mode in ordered:
        pnl, fee = apply_cost(px, is_win, mode)
        if is_win:
            w += 1
        spx += px
        fees += fee
        if pnl >= 0:
            gp += pnl
        else:
            gl += -pnl
        eq += pnl
        if eq > peak:
            peak = eq
        dd = peak - eq
        if dd > max_dd:
            max_dd = dd
        bi = min(NUM_BLOCKS - 1, int((slot - min_slot) / span * NUM_BLOCKS))
        blocks[bi] += pnl

    net = gp - gl
    wr = 100.0 * w / n
    be = 100.0 * spx / n
    p0 = be / 100.0
    t_stat = (wr - be) / (math.sqrt(p0 * (1.0 - p0) / n) * 100.0) if (0.0 < p0 < 1.0) else 0.0
    pf = gp / gl if gl > 0 else (99.9 if gp > 0 else 0.0)
    calmar = net / max_dd if max_dd > 0 else (99.9 if net > 0 else 0.0)
    dd_multiple = max_dd / NOTIONAL_USD if NOTIONAL_USD > 0 else 0.0
    pos_blocks = sum(1 for b in blocks if b > 0)

    return {
        "n": n,
        "wr_pct": round(wr, 2),
        "be_pct": round(be, 2),
        "edge_pct": round(wr - be, 2),
        "net_usd": round(net, 2),
        "fees_usd": round(fees, 2),
        "pf": round(pf, 3),
        "t_stat": round(t_stat, 3),
        "max_dd_usd": round(max_dd, 2),
        "dd_multiple": round(dd_multiple, 2),
        "calmar": round(calmar, 3),
        "pos_blocks": pos_blocks,
        "blocks_total": NUM_BLOCKS,
        "blocks": [round(b, 2) for b in blocks],
    }


def pearson_corr(a: dict[int, float], b: dict[int, float]) -> float:
    keys = sorted(set(a) | set(b))
    if len(keys) < 2:
        return 0.0
    xs = [a.get(k, 0.0) for k in keys]
    ys = [b.get(k, 0.0) for k in keys]
    mx = sum(xs) / len(xs)
    my = sum(ys) / len(ys)
    num = sum((x - mx) * (y - my) for x, y in zip(xs, ys))
    dx = math.sqrt(sum((x - mx) ** 2 for x in xs))
    dy = math.sqrt(sum((y - my) ** 2 for y in ys))
    if dx == 0 or dy == 0:
        return 0.0
    return round(num / (dx * dy), 3)


def evaluate_markets(markets: list[tuple[str, int, bool, list]], spot_idx: dict) -> dict:
    """Run all 3 orthogonal strategy families + Regime-Edge router on blind markets."""
    if not markets:
        raise ValueError("no blind markets provided")
    min_slot = min(m[1] for m in markets)
    max_slot = max(m[1] for m in markets)

    maker_trades: dict[str, list[tuple[int, float, bool, str]]] = {k: [] for k in STRAT_ORDER}
    hybrid_trades: dict[str, list[tuple[int, float, bool, str]]] = {k: [] for k in STRAT_ORDER}
    round_pnl: dict[str, dict[int, float]] = {k: defaultdict(float) for k in STRAT_ORDER}

    def add(strat: str, slot: int, px: float, is_win: bool, hybrid_mode: str = "maker") -> None:
        maker_trades[strat].append((slot, px, is_win, "maker"))
        hybrid_trades[strat].append((slot, px, is_win, hybrid_mode))
        pnl, _ = apply_cost(px, is_win, "maker")
        round_pnl[strat][slot] += pnl

    for asset, slot, up_won, ph in markets:
        seen_ll = seen_ca = seen_ls = seen_rr = False
        for ts, p_up in ph:
            if p_up <= 0.02 or p_up >= 0.98:
                continue
            tl = (slot + 300) - ts
            if tl < 20 or tl > 280:
                continue
            sop = spot_from_open_bps(spot_idx, asset, slot, ts)
            v3 = spot_vol3_bps(spot_idx, asset, ts)
            if sop is None or v3 is None:
                continue

            # Family 1: Spot-vs-PM Lead-Lag (8-15 bps spot move while PM still lagged)
            if not seen_ll:
                if 8.0 <= abs(sop) < 15.0 and ((sop > 0 and p_up <= 0.60) or (sop < 0 and p_up >= 0.40)):
                    go_up = sop > 0
                    px = p_up if go_up else (1.0 - p_up)
                    add("spot_pm_lead_lag", slot, px, go_up == up_won, "taker")
                    seen_ll = True

            # Family 2: Cross-Asset BTC -> Alt Lead
            if not seen_ca and asset != "BTC":
                btc_sop = spot_from_open_bps(spot_idx, "BTC", slot, ts)
                if btc_sop is not None and abs(btc_sop) >= 10.0 and abs(sop) < abs(btc_sop) * 0.5:
                    go_up = btc_sop > 0
                    px = p_up if go_up else (1.0 - p_up)
                    if 0.25 <= px <= 0.78:
                        add("btc_alt_cross_lead", slot, px, go_up == up_won, "maker")
                        seen_ca = True

            # Family 3: Late-Window Spot Drift Convergence (20-120s, |sop|>=8 bps)
            if not seen_ls and 20 <= tl <= 120 and abs(sop) >= 8.0:
                go_up = sop > 0
                px = p_up if go_up else (1.0 - p_up)
                add("late_spot_drift", slot, px, go_up == up_won, "taker" if tl <= 60 else "maker")
                seen_ls = True

            # Unified Regime-Edge Smart Router (Phase 1):
            # Score ALL eligible orthogonal candidates on this tick by estimated
            # net edge after expected execution cost (Maker-First), instead of
            # naive first-match `if/elif`.
            if not seen_rr:
                candidates: list[tuple[float, bool, str, str]] = []
                # Candidate 1: spot_pm_lead_lag (high edge when PM still lags spot move)
                if 8.0 <= abs(sop) < 15.0 and ((sop > 0 and p_up <= 0.60) or (sop < 0 and p_up >= 0.40)):
                    go_up = sop > 0
                    px_cand = p_up if go_up else (1.0 - p_up)
                    taker_drag = (taker_fee_usd(NOTIONAL_USD, min(0.99, px_cand + TAKER_SLIP_CENTS / 100.0)) / NOTIONAL_USD)
                    mode = "taker" if (v3 < 30.0 and taker_drag < 0.025) else "maker"
                    score = 0.055 - (taker_drag if mode == "taker" else 0.0) + max(0.0, 0.55 - px_cand) * 0.04
                    candidates.append((score, go_up, mode, "spot_pm_lead_lag"))
                # Candidate 2: btc_alt_cross_lead (orthogonal BTC->Alt divergence)
                if asset != "BTC" and v3 < 30.0:
                    btc_sop = spot_from_open_bps(spot_idx, "BTC", slot, ts)
                    if btc_sop is not None and abs(btc_sop) >= 10.0 and abs(sop) < abs(btc_sop) * 0.5:
                        go_up = btc_sop > 0
                        px_cand = p_up if go_up else (1.0 - p_up)
                        if 0.25 <= px_cand <= 0.78:
                            score = 0.028 + min(0.020, (abs(btc_sop) - 10.0) * 0.001)
                            candidates.append((score, go_up, "maker", "btc_alt_cross_lead"))
                # Candidate 3: late_spot_drift (terminal window convergence, Maker-First)
                if 20 <= tl <= 120 and abs(sop) >= 8.0 and v3 < 35.0:
                    go_up = sop > 0
                    px_cand = p_up if go_up else (1.0 - p_up)
                    taker_drag = (taker_fee_usd(NOTIONAL_USD, min(0.99, px_cand + TAKER_SLIP_CENTS / 100.0)) / NOTIONAL_USD)
                    mode = "taker" if (tl <= 45 and v3 < 20.0 and taker_drag < 0.015) else "maker"
                    score = 0.017 + min(0.018, (120.0 - tl) / 100.0 * 0.015) - (taker_drag if mode == "taker" else 0.0)
                    candidates.append((score, go_up, mode, "late_spot_drift"))
                if candidates:
                    candidates.sort(key=lambda c: c[0], reverse=True)
                    _, routed_dir, est_edge_mode, _ = candidates[0]
                    px = p_up if routed_dir else (1.0 - p_up)
                    add("regime_edge_router", slot, px, routed_dir == up_won, est_edge_mode)
                    seen_rr = True

    maker_summary = {k: summarize_trades(maker_trades[k], min_slot, max_slot) for k in STRAT_ORDER}
    routed_summary = {k: summarize_trades(hybrid_trades[k], min_slot, max_slot) for k in STRAT_ORDER}

    base_fams = STRAT_ORDER[:3]
    corr = {
        a: {b: pearson_corr(round_pnl[a], round_pnl[b]) for b in base_fams}
        for a in base_fams
    }

    span_days = max(1.0, (max_slot - min_slot + 300) / 86400.0)
    rr_m = maker_summary["regime_edge_router"]
    rr_r = routed_summary["regime_edge_router"]
    trades_per_day = round(rr_m["n"] / span_days, 1)

    # Passive L2 fill-rate haircut + adverse-selection decay stress scenarios.
    # As fill rate drops, unfilled opportunities bias fills toward losing ticks;
    # model an extra deterministic adverse-selection drag of 0.5% per 50%
    # missing fill rate against notional.
    haircuts = {}
    for rate in (1.0, 0.7, 0.5):
        key = f"fill_{int(rate * 100)}pct"
        adverse_drag_usd = rr_m["n"] * rate * NOTIONAL_USD * ((1.0 - rate) * 0.01)
        haircuts[key] = {
            "fill_rate": rate,
            "trades_per_day": round(trades_per_day * rate, 1),
            "adverse_drag_usd": round(adverse_drag_usd, 2),
            "maker_net_usd": round(rr_m["net_usd"] * rate - adverse_drag_usd, 2),
            "routed_net_usd": round(rr_r["net_usd"] * rate - adverse_drag_usd, 2),
            "maker_dd_multiple": round(rr_m["dd_multiple"] * math.sqrt(rate), 2),
            "routed_dd_multiple": round(rr_r["dd_multiple"] * math.sqrt(rate), 2),
        }

    return {
        "markets_blind": len(markets),
        "span_days": round(span_days, 2),
        "trades_per_day": trades_per_day,
        "target_daily_trades": 500.0,
        "maker": maker_summary,
        "routed_cost": routed_summary,
        "correlation_maker": corr,
        "fill_rate_haircuts": haircuts,
    }


def check_against_baseline(current: dict, baseline: dict, tol_pct: float = 0.05) -> list[str]:
    """Return list of regression errors; empty list means PASS."""
    errors: list[str] = []
    # Guard router + each orthogonal family under Maker and routed cost models.
    for cost_key in ("maker", "routed_cost"):
        cur_m = current.get(cost_key, {})
        base_m = baseline.get(cost_key, {})
        for strat, b in base_m.items():
            c = cur_m.get(strat)
            if not c:
                errors.append(f"{cost_key}.{strat}: missing from current run")
                continue
            b_net = float(b["net_usd"])
            c_net = float(c["net_usd"])
            net_floor = b_net * (1.0 - tol_pct) if b_net >= 0 else b_net * (1.0 + tol_pct)
            if c_net < net_floor:
                errors.append(
                    f"{cost_key}.{strat}.net_usd regressed: {c_net:.2f} < floor {net_floor:.2f} (baseline {b_net:.2f})"
                )
            b_dd = float(b["max_dd_usd"])
            c_dd = float(c["max_dd_usd"])
            dd_ceil = b_dd * (1.0 + tol_pct) + 1.0
            if c_dd > dd_ceil:
                errors.append(
                    f"{cost_key}.{strat}.max_dd_usd regressed: {c_dd:.2f} > ceil {dd_ceil:.2f} (baseline {b_dd:.2f})"
                )
            b_ddm = float(b.get("dd_multiple", b_dd / NOTIONAL_USD if NOTIONAL_USD > 0 else 0.0))
            c_ddm = float(c.get("dd_multiple", c_dd / NOTIONAL_USD if NOTIONAL_USD > 0 else 0.0))
            ddm_ceil = b_ddm * (1.0 + tol_pct) + 0.05
            if c_ddm > ddm_ceil:
                errors.append(
                    f"{cost_key}.{strat}.dd_multiple regressed: {c_ddm:.2f}x > ceil {ddm_ceil:.2f}x (baseline {b_ddm:.2f}x)"
                )
            b_cal = float(b.get("calmar", 0.0))
            c_cal = float(c.get("calmar", 0.0))
            cal_floor = b_cal * (1.0 - tol_pct) - 0.05 if b_cal >= 0 else b_cal * (1.0 + tol_pct) - 0.05
            if b_cal > 0 and c_cal < cal_floor:
                errors.append(
                    f"{cost_key}.{strat}.calmar regressed: {c_cal:.3f} < floor {cal_floor:.3f} (baseline {b_cal:.3f})"
                )
            b_t = float(b["t_stat"])
            c_t = float(c["t_stat"])
            if c_t < b_t - 0.15:
                errors.append(
                    f"{cost_key}.{strat}.t_stat regressed: {c_t:.3f} < {b_t - 0.15:.3f} (baseline {b_t:.3f})"
                )
            if int(c["pos_blocks"]) < int(b["pos_blocks"]):
                errors.append(
                    f"{cost_key}.{strat}.pos_blocks regressed: {c['pos_blocks']} < baseline {b['pos_blocks']}"
                )
    return errors


def load_real_dataset(data_dir: Path) -> tuple[list, dict, int, int]:
    pm_file = data_dir / "pm5m_30d.jsonl"
    spot_file = data_dir / "binance_spot_30d_1m.json"
    with spot_file.open() as f:
        spot_idx = build_spot_index(json.load(f))
    mkts = []
    slots_set = set()
    with pm_file.open() as f:
        for line in f:
            try:
                d = json.loads(line)
            except Exception:
                continue
            ph = d.get("ph")
            if not ph or "up_won" not in d:
                continue
            slot = int(d["slot"])
            slots_set.add(slot)
            mkts.append((d["asset"], slot, bool(d["up_won"]), sorted(ph, key=lambda x: x[0])))
    slots = sorted(slots_set)
    split_slot = slots[int(len(slots) * 0.70)]
    blind = [m for m in mkts if m[1] >= split_slot]
    return blind, spot_idx, len(mkts), len(slots)


def run_self_test() -> int:
    # Deterministic synthetic fixture verifying both PASS and RED regression teeth.
    # Use clean 60s-aligned slot/minute timestamps matching real 5m rounds.
    spot = {
        "BTC": [
            [1_020_000, 100.0, 100.1, 99.9, 100.0],
            [1_080_000, 100.0, 100.2, 100.0, 100.12],  # +12 bps
            [1_140_000, 100.12, 100.2, 100.1, 100.12],
            [1_200_000, 100.12, 100.2, 100.1, 100.12],
        ],
        "ETH": [
            [1_020_000, 50.0, 50.05, 49.95, 50.0],
            [1_080_000, 50.0, 50.04, 49.98, 50.01],  # +2 bps (lagging BTC)
            [1_140_000, 50.01, 50.06, 50.0, 50.06],  # +12 bps
            [1_200_000, 50.06, 50.08, 50.04, 50.06],
        ],
    }
    spot_idx = build_spot_index(spot)
    markets = [
        ("BTC", 1020, True, [(1140, 0.55), (1260, 0.75)]),
        ("ETH", 1020, True, [(1140, 0.52), (1260, 0.65)]),
    ]
    res = evaluate_markets(markets, spot_idx)
    assert res["maker"]["spot_pm_lead_lag"]["n"] >= 1
    assert res["maker"]["btc_alt_cross_lead"]["n"] >= 1
    assert res["maker"]["late_spot_drift"]["n"] >= 1
    assert res["maker"]["regime_edge_router"]["n"] >= 1
    assert "dd_multiple" in res["maker"]["regime_edge_router"]
    assert "fill_70pct" in res["fill_rate_haircuts"]
    assert "adverse_drag_usd" in res["fill_rate_haircuts"]["fill_70pct"]
    assert res["fill_rate_haircuts"]["fill_50pct"]["adverse_drag_usd"] > 0.0
    assert "trades_per_day" in res and res["trades_per_day"] > 0.0
    assert check_against_baseline(res, res) == [], "identical baseline must pass"

    # Teeth: worsen net_usd, max_dd_usd, dd_multiple, calmar, t_stat, pos_blocks.
    worse = json.loads(json.dumps(res))
    worse["maker"]["regime_edge_router"]["net_usd"] -= 100.0
    worse["maker"]["regime_edge_router"]["max_dd_usd"] += 50.0
    worse["maker"]["regime_edge_router"]["dd_multiple"] += 2.5
    worse["maker"]["regime_edge_router"]["calmar"] = 0.1
    worse["maker"]["regime_edge_router"]["t_stat"] -= 1.0
    worse["maker"]["regime_edge_router"]["pos_blocks"] = max(0, res["maker"]["regime_edge_router"]["pos_blocks"] - 1)
    errs = check_against_baseline(worse, res)
    assert any("net_usd regressed" in e for e in errs), f"missing net regression: {errs}"
    assert any("max_dd_usd regressed" in e for e in errs), f"missing dd regression: {errs}"
    assert any("dd_multiple regressed" in e for e in errs), f"missing dd_multiple regression: {errs}"
    assert any("calmar regressed" in e for e in errs), f"missing calmar regression: {errs}"
    assert any("t_stat regressed" in e for e in errs), f"missing t_stat regression: {errs}"
    if res["maker"]["regime_edge_router"]["pos_blocks"] > 0:
        assert any("pos_blocks regressed" in e for e in errs), f"missing blocks regression: {errs}"

    print("walkforward-30d-ci-gate: self-test PASS (scored router + dd_multiple/calmar/haircuts + teeth verified)")
    return 0


def print_summary(res: dict) -> None:
    print(f"Blind markets: {res['markets_blind']} | Notional: ${NOTIONAL_USD:.2f} | Taker: k={TAKER_K}, slip={TAKER_SLIP_CENTS}c")
    for cost_key in ("maker", "routed_cost"):
        print(f"\n[{cost_key}]")
        print(f"  {'strategy':22s} | {'n':>5s} | {'WR%':>6s} | {'BE%':>6s} | {'Edge%':>6s} | {'Net$':>9s} | {'DD$':>8s} | {'DDx':>6s} | {'PF':>5s} | {'t':>6s} | Blks")
        for s in STRAT_ORDER:
            r = res[cost_key][s]
            print(
                f"  {s:22s} | {r['n']:5d} | {r['wr_pct']:6.2f} | {r['be_pct']:6.2f} | {r['edge_pct']:+6.2f} | "
                f"{r['net_usd']:+9.2f} | {r['max_dd_usd']:8.2f} | {r['dd_multiple']:5.1f}x | {r['pf']:5.2f} | {r['t_stat']:+6.2f} | "
                f"{r['pos_blocks']}/{r['blocks_total']}"
            )
    print("\n[pairwise round PnL correlation (maker)]")
    for a, row in res["correlation_maker"].items():
        vals = "  ".join(f"{b}={v:+.3f}" for b, v in row.items())
        print(f"  {a:22s}: {vals}")
    if "trades_per_day" in res:
        print(f"\n[throughput] {res['trades_per_day']:.1f} trades/day over {res.get('span_days', 0.0):.1f}d (target 500/day)")
    if "fill_rate_haircuts" in res:
        print("\n[L2 passive fill-rate + adverse-selection stress (regime_edge_router)]")
        for k, h in res["fill_rate_haircuts"].items():
            print(
                f"  {k:12s}: {h.get('trades_per_day', 0.0):5.1f}/d drag=${h.get('adverse_drag_usd', 0.0):6.2f} | "
                f"maker_net=${h['maker_net_usd']:+8.2f} (DD {h['maker_dd_multiple']:4.1f}x) | "
                f"routed_net=${h['routed_net_usd']:+8.2f} (DD {h['routed_dd_multiple']:4.1f}x)"
            )


def main() -> int:
    parser = argparse.ArgumentParser(description="30-day blind walk-forward & drawdown CI gate")
    parser.add_argument("--self-test", action="store_true", help="Run offline synthetic teeth self-test")
    parser.add_argument("--data-dir", default=os.environ.get("BK_ONCHAIN_DATA_DIR", ""), help="Directory containing pm5m_30d.jsonl and binance_spot_30d_1m.json")
    parser.add_argument("--baseline", default="", help="Path to baseline JSON to enforce no-regression gate")
    parser.add_argument("--write-baseline", default="", help="Write current 30d blind metrics as baseline JSON")
    parser.add_argument("--tol-pct", type=float, default=0.05, help="Allowed relative tolerance (default 0.05, i.e. 5 pct)")
    args = parser.parse_args()

    if args.self_test:
        return run_self_test()

    repo_root = Path(__file__).resolve().parents[1]
    data_dir = Path(args.data_dir) if args.data_dir else (repo_root / "data" / "onchain")
    if not (data_dir / "pm5m_30d.jsonl").is_file() or not (data_dir / "binance_spot_30d_1m.json").is_file():
        print(f"walkforward-30d-ci-gate: SKIP real 30d check (dataset absent at {data_dir})")
        return 0

    blind, spot_idx, total_mkts, total_rounds = load_real_dataset(data_dir)
    res = evaluate_markets(blind, spot_idx)
    res["generated_at"] = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
    res["markets_total"] = total_mkts
    res["rounds_total"] = total_rounds
    print_summary(res)

    if args.write_baseline:
        out = Path(args.write_baseline)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(res, indent=2) + "\n", encoding="utf-8")
        print(f"\nWrote baseline -> {out}")
        return 0

    if args.baseline:
        bp = Path(args.baseline)
        if not bp.is_file():
            print(f"ERROR: baseline file not found: {bp}", file=sys.stderr)
            return 2
        baseline = json.loads(bp.read_text(encoding="utf-8"))
        errors = check_against_baseline(res, baseline, tol_pct=args.tol_pct)
        if errors:
            print("\nwalkforward-30d-ci-gate: RED (regression detected)", file=sys.stderr)
            for e in errors:
                print(f"  - {e}", file=sys.stderr)
            return 1
        print("\nwalkforward-30d-ci-gate: GREEN (no regression vs baseline)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
