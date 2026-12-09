#!/usr/bin/env python3
"""
Unattended local instance health & anomaly detector for BlitzkriegBot.
Reads data/blitzkrieg.pid, data/orders/reconcile.jsonl, data/orders/settlements.jsonl,
data/onchain/pm5m_30d.jsonl, and dev/outbox/failed/ -> writes data/audit/autonomous-health-latest.json.
"""
import argparse
import glob
import json
import os
import time


def resolve_repo_root() -> str:
    here = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
    # When executed inside dev/worktrees/<name>, prefer the parent repo root's data/ if local data/ is absent.
    if not os.path.isdir(os.path.join(here, "data")):
        parent = os.path.abspath(os.path.join(here, "..", "..", ".."))
        if os.path.isdir(os.path.join(parent, "data")):
            return parent
    return here


def is_reconcile_drift_entry(entry: dict, tol: float = 1e-6) -> bool:
    """Return True only when a reconcile.jsonl record indicates real drift, mismatch, or freeze."""
    if entry.get("frozen") is True or entry.get("ok") is False:
        return True
    checks = entry.get("checks")
    if isinstance(checks, list):
        for chk in checks:
            if not isinstance(chk, dict):
                continue
            if chk.get("ok") is False:
                return True
            drift_val = chk.get("drift")
            if drift_val is not None:
                try:
                    if abs(float(drift_val)) > tol:
                        return True
                except (TypeError, ValueError):
                    return True
    return False


def main() -> None:
    ap = argparse.ArgumentParser(description="BlitzkriegBot local instance health check")
    ap.add_argument("--repo-root", default="", help="Override repository root containing data/ and dev/")
    ap.add_argument("--outbox-window-hours", type=float, default=2.0, help="Lookback hours for dev/outbox/failed/")
    ap.add_argument("--reconcile-window-hours", type=float, default=2.0, help="Lookback hours for reconcile.jsonl")
    ap.add_argument("--heartbeat-stale-minutes", type=float, default=15.0, help="Max age for reconcile heartbeat when pid file is absent")
    args = ap.parse_args()

    repo_root = os.path.abspath(args.repo_root) if args.repo_root else resolve_repo_root()
    data_dir = os.path.join(repo_root, "data")
    out_path = os.path.join(data_dir, "audit", "autonomous-health-latest.json")
    os.makedirs(os.path.dirname(out_path), exist_ok=True)

    now = time.time()
    alerts = []

    # 1. Process liveness (PID file + reconcile heartbeat fallback)
    pid_info = None
    pid_path = os.path.join(data_dir, "blitzkrieg.pid")
    rec_path = os.path.join(data_dir, "orders", "reconcile.jsonl")
    rec_age_min = round((now - os.path.getmtime(rec_path)) / 60.0, 2) if os.path.exists(rec_path) else None

    if os.path.exists(pid_path):
        try:
            with open(pid_path) as f:
                pid_info = json.load(f)
            os.kill(int(pid_info["pid"]), 0)
            pid_alive = True
        except Exception:
            pid_alive = False
            alerts.append({"severity": "HIGH", "kind": "process_down", "msg": "blitzkrieg.pid exists but process is not alive"})
    else:
        if rec_age_min is not None and rec_age_min <= args.heartbeat_stale_minutes:
            pid_alive = True
        else:
            pid_alive = False
            age_desc = f"{rec_age_min}m ago" if rec_age_min is not None else "missing"
            alerts.append({
                "severity": "MEDIUM",
                "kind": "pid_missing",
                "msg": f"data/blitzkrieg.pid not found and reconcile.jsonl heartbeat stale ({age_desc})",
            })

    # 2. Recent settlements (last 6h) by strategy
    strat_stats = {}
    sett_path = os.path.join(data_dir, "orders", "settlements.jsonl")
    cutoff_ms = int((now - 6 * 3600) * 1000)
    if os.path.exists(sett_path):
        with open(sett_path) as f:
            for line in f:
                try:
                    d = json.loads(line)
                except Exception:
                    continue
                if d.get("kind") != "settlement" or int(d.get("at_ms", 0)) < cutoff_ms:
                    continue
                rec = d.get("record", {})
                st = rec.get("strategy", "unknown")
                s = strat_stats.setdefault(st, {"n": 0, "w": 0, "l": 0})
                s["n"] += 1
                if rec.get("winning"):
                    s["w"] += 1
                else:
                    s["l"] += 1

    for st, s in strat_stats.items():
        if s["n"] >= 5 and s["w"] / s["n"] < 0.30:
            alerts.append({
                "severity": "HIGH",
                "kind": "strategy_bleed",
                "strategy": st,
                "msg": f"{st} won {s['w']}/{s['n']} in last 6h",
            })

    # 3. Reconcile drift check (structured JSON check within lookback window)
    drift_events = 0
    rec_cutoff_ms = int((now - args.reconcile_window_hours * 3600) * 1000)
    if os.path.exists(rec_path):
        with open(rec_path) as f:
            lines = f.readlines()[-100:]
        for line in lines:
            line = line.strip()
            if not line:
                continue
            try:
                d = json.loads(line)
            except Exception:
                continue
            at_ms = int(d.get("at_ms", 0))
            if at_ms and at_ms < rec_cutoff_ms:
                continue
            if is_reconcile_drift_entry(d):
                drift_events += 1
    if drift_events > 0:
        alerts.append({
            "severity": "HIGH",
            "kind": "ledger_drift",
            "count": drift_events,
            "msg": f"{drift_events} real drift/mismatch/freeze entries in recent reconcile.jsonl",
        })

    # 4. On-chain dataset freshness
    pm_path = os.path.join(data_dir, "onchain", "pm5m_30d.jsonl")
    onchain_age_h = round((now - os.path.getmtime(pm_path)) / 3600.0, 2) if os.path.exists(pm_path) else None
    if onchain_age_h is None or onchain_age_h > 6.0:
        alerts.append({
            "severity": "MEDIUM",
            "kind": "onchain_stale",
            "msg": f"pm5m_30d.jsonl age is {onchain_age_h}h (> 6h)",
        })

    # 5. Recent outbox failures (within lookback window)
    failed_dir = os.path.join(repo_root, "dev", "outbox", "failed")
    recent_outbox_fails = []
    outbox_window_sec = args.outbox_window_hours * 3600.0
    if os.path.isdir(failed_dir):
        for p in glob.glob(os.path.join(failed_dir, "*.json")):
            if now - os.path.getmtime(p) <= outbox_window_sec:
                recent_outbox_fails.append(os.path.basename(p))
    if recent_outbox_fails:
        alerts.append({
            "severity": "MEDIUM",
            "kind": "outbox_failed",
            "files": sorted(recent_outbox_fails),
        })

    report = {
        "checked_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "pid_alive": pid_alive,
        "mode": pid_info.get("mode") if pid_info else None,
        "reconcile_age_minutes": rec_age_min,
        "onchain_age_hours": onchain_age_h,
        "settlements_6h": strat_stats,
        "drift_events_recent": drift_events,
        "alert_count": len(alerts),
        "alerts": alerts,
    }
    with open(out_path, "w") as f:
        json.dump(report, f, indent=2, ensure_ascii=False)
    print(json.dumps(report, indent=2, ensure_ascii=False))


if __name__ == "__main__":
    main()
