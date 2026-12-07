#!/usr/bin/env python3
"""
Unattended local instance health & anomaly detector for BlitzkriegBot.
Reads data/blitzkrieg.pid, data/orders/reconcile.jsonl, data/orders/settlements.jsonl,
data/onchain/pull_status.json, and dev/outbox/failed/ -> writes data/audit/autonomous-health-latest.json.
"""
import glob, json, os, time

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
DATA = os.path.join(REPO_ROOT, "data")
OUT = os.path.join(DATA, "audit", "autonomous-health-latest.json")
os.makedirs(os.path.dirname(OUT), exist_ok=True)

now = time.time()
alerts = []

# 1. Process liveness
pid_info = None
pid_path = os.path.join(DATA, "blitzkrieg.pid")
if os.path.exists(pid_path):
    try:
        with open(pid_path) as f: pid_info = json.load(f)
        os.kill(int(pid_info["pid"]), 0)
        pid_alive = True
    except Exception:
        pid_alive = False
        alerts.append({"severity": "HIGH", "kind": "process_down", "msg": "blitzkrieg.pid exists but process is not alive"})
else:
    pid_alive = False
    alerts.append({"severity": "MEDIUM", "kind": "pid_missing", "msg": "data/blitzkrieg.pid not found"})

# 2. Recent settlements (last 6h) by strategy
strat_stats = {}
sett_path = os.path.join(DATA, "orders", "settlements.jsonl")
cutoff_ms = int((now - 6 * 3600) * 1000)
if os.path.exists(sett_path):
    with open(sett_path) as f:
        for line in f:
            try: d = json.loads(line)
            except Exception: continue
            if d.get("kind") != "settlement" or int(d.get("at_ms", 0)) < cutoff_ms: continue
            rec = d.get("record", {})
            st = rec.get("strategy", "unknown")
            s = strat_stats.setdefault(st, {"n": 0, "w": 0, "l": 0})
            s["n"] += 1
            if rec.get("winning"): s["w"] += 1
            else: s["l"] += 1

for st, s in strat_stats.items():
    if s["n"] >= 5 and s["w"] / s["n"] < 0.30:
        alerts.append({"severity": "HIGH", "kind": "strategy_bleed", "strategy": st,
                       "msg": f"{st} won {s['w']}/{s['n']} in last 6h"})

# 3. Reconcile drift check (last 20 lines)
rec_path = os.path.join(DATA, "orders", "reconcile.jsonl")
drift_events = 0
if os.path.exists(rec_path):
    with open(rec_path) as f:
        lines = f.readlines()[-50:]
    for line in lines:
        if '"drift"' in line or '"mismatch"' in line or '"freeze"' in line:
            drift_events += 1
if drift_events > 0:
    alerts.append({"severity": "HIGH", "kind": "ledger_drift", "count": drift_events,
                   "msg": f"{drift_events} drift/mismatch/freeze entries in recent reconcile.jsonl"})

# 4. On-chain dataset freshness
pm_path = os.path.join(DATA, "onchain", "pm5m_30d.jsonl")
onchain_age_h = round((now - os.path.getmtime(pm_path)) / 3600.0, 2) if os.path.exists(pm_path) else None
if onchain_age_h is None or onchain_age_h > 6.0:
    alerts.append({"severity": "MEDIUM", "kind": "onchain_stale",
                   "msg": f"pm5m_30d.jsonl age is {onchain_age_h}h (> 6h)"})

# 5. Recent outbox failures (last 24h)
failed_dir = os.path.join(REPO_ROOT, "dev", "outbox", "failed")
recent_outbox_fails = []
if os.path.isdir(failed_dir):
    for p in glob.glob(os.path.join(failed_dir, "*.json")):
        if now - os.path.getmtime(p) <= 86400:
            recent_outbox_fails.append(os.path.basename(p))
if recent_outbox_fails:
    alerts.append({"severity": "MEDIUM", "kind": "outbox_failed", "files": recent_outbox_fails})

report = {
    "checked_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
    "pid_alive": pid_alive,
    "mode": pid_info.get("mode") if pid_info else None,
    "onchain_age_hours": onchain_age_h,
    "settlements_6h": strat_stats,
    "drift_events_recent": drift_events,
    "alert_count": len(alerts),
    "alerts": alerts,
}
with open(OUT, "w") as f:
    json.dump(report, f, indent=2, ensure_ascii=False)
print(json.dumps(report, indent=2, ensure_ascii=False))
