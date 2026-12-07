#!/usr/bin/env python3
"""
Hourly rolling 30-day incremental puller for Polymarket 5m on-chain markets
(Gamma outcomes + CLOB prices-history / Data API fills) and Binance 1m spot.
Designed to run unattended via macOS launchd (scripts/com.blitzkrieg.onchain-pull.plist).
"""
import argparse, concurrent.futures, json, os, sys, time, urllib.request, urllib.error

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
OUT_DIR = os.path.join(REPO_ROOT, "data", "onchain")
OUT_FILE = os.path.join(OUT_DIR, "pm5m_30d.jsonl")
SPOT_FILE = os.path.join(OUT_DIR, "binance_spot_30d_1m.json")
STATUS_FILE = os.path.join(OUT_DIR, "pull_status.json")
ASSETS = ["btc", "eth", "sol", "xrp"]
BINANCE_SYMS = {"btc": "BTCUSDT", "eth": "ETHUSDT", "sol": "SOLUSDT", "xrp": "XRPUSDT"}

def fetch_json(url, retries=3):
    for attempt in range(retries):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": "BlitzkriegBot-AutoPull/1.0"})
            with urllib.request.urlopen(req, timeout=15) as r:
                return json.loads(r.read().decode())
        except urllib.error.HTTPError as e:
            if e.code == 404: return None
            if e.code in (429, 500, 502, 503, 504):
                time.sleep(0.8 * (attempt + 1)); continue
            return None
        except Exception:
            time.sleep(0.5 * (attempt + 1))
    return None

def parse_list(v):
    if isinstance(v, list): return v
    if isinstance(v, str) and v.strip(): return json.loads(v)
    return []

def update_binance_spot(start_ms, end_ms):
    spot = {}
    if os.path.exists(SPOT_FILE):
        try:
            with open(SPOT_FILE) as f: spot = json.load(f)
        except Exception: spot = {}
    cutoff_ms = start_ms - 5 * 86400 * 1000
    for asset, sym in BINANCE_SYMS.items():
        key = asset.upper()
        candles = [c for c in spot.get(key, []) if c[0] >= cutoff_ms]
        cur = (candles[-1][0] + 60000) if candles else start_ms
        while cur < end_ms - 60000:
            url = f"https://api.binance.com/api/v3/klines?symbol={sym}&interval=1m&startTime={cur}&endTime={end_ms}&limit=1000"
            rows = fetch_json(url)
            if not rows: break
            for r in rows:
                candles.append([int(r[0]), float(r[1]), float(r[2]), float(r[3]), float(r[4])])
            last_t = int(rows[-1][0])
            if last_t <= cur: break
            cur = last_t + 60000
        spot[key] = candles
    tmp = SPOT_FILE + ".tmp"
    with open(tmp, "w") as f: json.dump(spot, f)
    os.replace(tmp, SPOT_FILE)
    return {k: len(v) for k, v in spot.items()}

def pull_one(args):
    asset, slot = args
    slug = f"{asset}-updown-5m-{slot}"
    gm = fetch_json(f"https://gamma-api.polymarket.com/markets?slug={slug}&closed=true") or fetch_json(f"https://gamma-api.polymarket.com/markets?slug={slug}")
    if not gm or not isinstance(gm, list): return None
    m = gm[0]; cid = m.get("conditionId")
    if not cid: return None
    tids = parse_list(m.get("clobTokenIds")); op = parse_list(m.get("outcomePrices"))
    if len(tids) < 2 or len(op) < 2: return None
    up_px, dn_px = float(op[0]), float(op[1])
    if up_px >= 0.99: up_won = True
    elif dn_px >= 0.99: up_won = False
    else: return None
    res = fetch_json(f"https://clob.polymarket.com/prices-history?market={tids[0]}&startTs={slot}&endTs={slot+300}&fidelity=1")
    ph = [[int(x["t"]), round(float(x["p"]), 4)] for x in res["history"]] if (isinstance(res, dict) and res.get("history")) else []
    return {"slot": slot, "asset": asset.upper(), "cid": cid, "up_won": up_won, "fills": [], "ph": ph}

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--days", type=int, default=30)
    ap.add_argument("--workers", type=int, default=8)
    ap.add_argument("--max-new", type=int, default=400, help="Max new markets per hourly run to stay under rate limits")
    args = ap.parse_args()

    os.makedirs(OUT_DIR, exist_ok=True)
    now = int(time.time())
    end_slot = ((now - 600) // 300) * 300
    start_slot = end_slot - args.days * 86400
    spot_counts = update_binance_spot(start_slot * 1000, (end_slot + 300) * 1000)

    done = set()
    if os.path.exists(OUT_FILE):
        with open(OUT_FILE) as f:
            for line in f:
                try:
                    d = json.loads(line)
                    done.add((d["asset"].lower(), int(d["slot"])))
                except Exception: pass

    tasks = []
    for slot in range(end_slot - 300, start_slot - 300, -300):
        for a in ASSETS:
            if (a, slot) not in done:
                tasks.append((a, slot))
                if len(tasks) >= args.max_new: break
        if len(tasks) >= args.max_new: break

    pulled = 0
    with open(OUT_FILE, "a") as out, concurrent.futures.ThreadPoolExecutor(max_workers=args.workers) as ex:
        futs = [ex.submit(pull_one, t) for t in tasks]
        for fut in concurrent.futures.as_completed(futs):
            try: res = fut.result()
            except Exception: continue
            if res is not None:
                out.write(json.dumps(res) + "\n")
                pulled += 1
                if pulled % 50 == 0: out.flush()

    status = {
        "updated_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "pulled_this_run": pulled,
        "total_cached_markets": len(done) + pulled,
        "spot_candles": spot_counts,
        "window_days": args.days,
    }
    with open(STATUS_FILE, "w") as f: json.dump(status, f, indent=2)
    print(json.dumps(status))

if __name__ == "__main__":
    main()
