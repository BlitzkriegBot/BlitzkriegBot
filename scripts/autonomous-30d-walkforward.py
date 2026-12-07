#!/usr/bin/env python3
"""
Daily rolling 30-day Walk-Forward (70% Train / 30% Strict Blind, zero lookahead)
audit across all standard Lua strategies on data/onchain/pm5m_30d.jsonl +
data/onchain/binance_spot_30d_1m.json -> writes data/audit/walkforward-30d-latest.json.
"""
import json, math, os, re, time
from collections import defaultdict

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
DATA = os.path.join(REPO_ROOT, "data")
PM_FILE = os.path.join(DATA, "onchain", "pm5m_30d.jsonl")
SPOT_FILE = os.path.join(DATA, "onchain", "binance_spot_30d_1m.json")
STRAT_ROOT = os.path.join(REPO_ROOT, "user_layer", "strategies_lua")
OUT_FILE = os.path.join(DATA, "audit", "walkforward-30d-latest.json")
os.makedirs(os.path.dirname(OUT_FILE), exist_ok=True)

with open(SPOT_FILE) as f: raw_spot = json.load(f)
spot_idx = {a: {int(r[0] // 1000): (r[1], r[2], r[3], r[4]) for r in rows} for a, rows in raw_spot.items()}

mkts = {}
with open(PM_FILE) as f:
    for line in f:
        try: d = json.loads(line)
        except Exception: continue
        if d.get("ph"): mkts[(d["asset"], int(d["slot"]))] = d

slots = sorted({k[1] for k in mkts})
split_slot = slots[int(len(slots) * 0.70)]

def get_sp(a, ts):
    c = spot_idx[a].get(((ts // 60) - 1) * 60)
    return c[3] if c else None
def get_op(a, slot):
    c = spot_idx[a].get(slot)
    return c[0] if c else None
def get_1m(a, ts):
    m = spot_idx[a]; m1 = ((ts // 60) - 1) * 60
    c1, c2 = m.get(m1), m.get(m1 - 60)
    return ((c1[3] - c2[3]) / c2[3] * 10000.0) if (c1 and c2 and c2[3] > 0) else 0.0
def get_v3(a, ts):
    m = spot_idx[a]; m1 = ((ts // 60) - 1) * 60
    hi = lo = None
    for k in (m1, m1 - 60, m1 - 120):
        c = m.get(k)
        if c:
            hi = c[1] if hi is None or c[1] > hi else hi
            lo = c[2] if lo is None or c[2] < lo else lo
    return ((hi - lo) / lo * 10000.0) if (lo and lo > 0) else 0.0

train_m, test_m = {}, {}
for (asset, slot), d in mkts.items():
    op = get_op(asset, slot)
    if not op: continue
    ph = sorted(d["ph"], key=lambda x: x[0])
    hi_u = lo_u = ph[0][1]; hi_d = lo_d = 1.0 - ph[0][1]
    rows = []
    for ts, p_up in ph:
        if p_up <= 0.01 or p_up >= 0.99: continue
        tl = (slot + 300) - ts
        if tl < 10 or tl > 290: continue
        sp = get_sp(asset, ts)
        if not sp: continue
        sop_u = (sp - op) / op * 10000.0
        sr1_u = get_1m(asset, ts)
        vol = get_v3(asset, ts)
        p_dn = round(1.0 - p_up, 4)
        hi_u, lo_u = max(hi_u, p_up), min(lo_u, p_up)
        hi_d, lo_d = max(hi_d, p_dn), min(lo_d, p_dn)
        for is_up, px, hp, lp in [(True, p_up, hi_u, lo_u), (False, p_dn, hi_d, lo_d)]:
            sgn = 1.0 if is_up else -1.0
            rows.append((tl, px, sop_u*sgn, sr1_u*sgn, vol, hp - px, px - lp, is_up, d["up_won"]))
    if rows:
        (train_m if slot < split_slot else test_m)[(asset, slot)] = rows

def eval_strat(mdict, min_px, max_px, min_tl, max_tl, lua_sig):
    # Parse simple vol60 / drop25 / rebound25 / sr30 bounds
    vlo = float(m.group(1)) if (m := re.search(r'vol60\s*>=\s*([0-9.]+)', lua_sig)) else 0.0
    vhi = float(m.group(1)) if (m := re.search(r'vol60\s*<=\s*([0-9.]+)', lua_sig)) else 999.0
    d25 = float(m.group(1)) if (m := re.search(r'drop25\s*>=\s*([0-9.]+)', lua_sig)) else 0.0
    r25 = float(m.group(1)) if (m := re.search(r'rebound25\s*>=\s*([0-9.]+)', lua_sig)) else 0.0
    sr30 = float(m.group(1)) if (m := re.search(r'sr30\s*>=\s*(-?[0-9.]+)', lua_sig)) else -999.0
    w = l = 0; gp = gl = 0.0; px_sum = 0.0
    for rows in mdict.values():
        for tl, px, sop, sr1, vol, dr, rb, is_up, up_won in rows:
            if min_px <= px <= max_px and min_tl <= tl <= max_tl and vlo <= vol <= vhi and dr >= d25 and rb >= r25 and sr1 >= sr30:
                px_sum += px
                if is_up == up_won: w += 1; gp += 100.0 * (1.0 - px) / px
                else: l += 1; gl += 100.0
                break
    n = w + l; net = gp - gl; wr = 100*w/n if n else 0; be = 100*px_sum/n if n else 0
    pf = gp/gl if gl else (99.9 if gp else 0)
    p0 = be / 100.0
    z = (wr - be) / (math.sqrt(p0*(1-p0)/n)*100.0) if (n > 0 and 0 < p0 < 1) else 0.0
    return {"n": n, "w": w, "l": l, "wr": round(wr,1), "be": round(be,1), "pf": round(pf,2), "net": round(net,1), "z": round(z,2)}

results = []
degraded = []
for name in sorted(os.listdir(STRAT_ROOT)):
    lp = os.path.join(STRAT_ROOT, name, "strategy.lua")
    mp = os.path.join(STRAT_ROOT, name, "manifest.json")
    if not os.path.exists(lp): continue
    with open(lp) as f: code = f.read()
    m = re.search(r'-- === STRATEGY SPECIFIC SIGNAL ===\n(.*?)\n[ \t]*-- === END SIGNAL ===', code, re.S)
    if not m: continue
    with open(mp) as f: man = json.load(f)
    tun = man["tunables"]
    tr = eval_strat(train_m, float(tun["min_px"]["default"]), float(tun["max_px"]["default"]),
                    int(tun["min_time_left"]["default"]), int(tun["max_time_left"]["default"]), m.group(1))
    bl = eval_strat(test_m, float(tun["min_px"]["default"]), float(tun["max_px"]["default"]),
                    int(tun["min_time_left"]["default"]), int(tun["max_time_left"]["default"]), m.group(1))
    entry = {"name": name, "train": tr, "blind": bl}
    results.append(entry)
    if bl["net"] <= 0 or bl["z"] < 0.5:
        degraded.append(name)

summary = {
    "audited_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
    "rounds_total": len(slots),
    "markets_train": len(train_m),
    "markets_blind": len(test_m),
    "strategies_audited": len(results),
    "degraded_count": len(degraded),
    "degraded": degraded,
    "strategies": results,
}
with open(OUT_FILE, "w") as f:
    json.dump(summary, f, indent=2)
print(f"Walk-forward audit done: {len(results)} strategies, degraded={len(degraded)} -> {OUT_FILE}")
