#!/usr/bin/env python3
"""
Fast rolling 30-day incremental puller for Polymarket 5m on-chain markets
(Gamma batched 30-slug outcomes + CLOB 32-worker prices-history) and Binance 1m spot.
Uses requests.Session keep-alive pooling when available, with urllib fallback.
Designed for both one-shot full backfills and unattended hourly macOS launchd runs
(scripts/com.blitzkrieg.onchain-pull.plist).
"""
import argparse
import concurrent.futures
import json
import os
import threading
import time
import urllib.error
import urllib.request

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
OUT_DIR = os.path.join(REPO_ROOT, "data", "onchain")
OUT_FILE = os.path.join(OUT_DIR, "pm5m_30d.jsonl")
SPOT_FILE = os.path.join(OUT_DIR, "binance_spot_30d_1m.json")
STATUS_FILE = os.path.join(OUT_DIR, "pull_status.json")
ASSETS = ["btc", "eth", "sol", "xrp"]
BINANCE_SYMS = {
    "btc": "BTCUSDT",
    "eth": "ETHUSDT",
    "sol": "SOLUSDT",
    "xrp": "XRPUSDT",
    "doge": "DOGEUSDT",
    "bnb": "BNBUSDT",
    "hype": "HYPEUSDT",
}

try:
    import requests
    HAS_REQUESTS = True
except ImportError:
    HAS_REQUESTS = False

_tls = threading.local()


def get_session():
    if not HAS_REQUESTS:
        return None
    s = getattr(_tls, "sess", None)
    if s is None:
        s = requests.Session()
        adapter = requests.adapters.HTTPAdapter(pool_connections=64, pool_maxsize=64)
        s.mount("https://", adapter)
        s.headers.update({"User-Agent": "BlitzkriegBot-AutoPull/2.0"})
        _tls.sess = s
    return s


def fetch_json(url, retries=3, timeout=15):
    sess = get_session()
    for attempt in range(retries):
        try:
            if sess is not None:
                r = sess.get(url, timeout=timeout)
                if r.status_code == 404:
                    return None
                if r.status_code in (429, 500, 502, 503, 504):
                    time.sleep(0.5 * (attempt + 1))
                    continue
                if r.status_code != 200:
                    return None
                return r.json()
            else:
                req = urllib.request.Request(url, headers={"User-Agent": "BlitzkriegBot-AutoPull/2.0"})
                with urllib.request.urlopen(req, timeout=timeout) as r:
                    return json.loads(r.read().decode())
        except urllib.error.HTTPError as e:
            if e.code == 404:
                return None
            if e.code in (429, 500, 502, 503, 504):
                time.sleep(0.5 * (attempt + 1))
                continue
            return None
        except Exception:
            time.sleep(0.4 * (attempt + 1))
    return None


def parse_list(v):
    if isinstance(v, list):
        return v
    if isinstance(v, str) and v.strip():
        return json.loads(v)
    return []


def update_binance_spot(start_ms, end_ms, assets=None):
    spot = {}
    if os.path.exists(SPOT_FILE):
        try:
            with open(SPOT_FILE) as f:
                spot = json.load(f)
        except Exception:
            spot = {}
    cutoff_ms = start_ms - 5 * 86400 * 1000
    selected = assets or ASSETS
    for asset in selected:
        sym = BINANCE_SYMS.get(asset.lower())
        if not sym:
            continue
        key = asset.upper()
        candles = [c for c in spot.get(key, []) if c[0] >= cutoff_ms]
        cur = (candles[-1][0] + 60000) if candles else start_ms
        while cur < end_ms - 60000:
            url = (
                f"https://api.binance.com/api/v3/klines?symbol={sym}&interval=1m"
                f"&startTime={cur}&endTime={end_ms}&limit=1000"
            )
            rows = fetch_json(url)
            if not rows:
                break
            for r in rows:
                candles.append([int(r[0]), float(r[1]), float(r[2]), float(r[3]), float(r[4])])
            last_t = int(rows[-1][0])
            if last_t <= cur:
                break
            cur = last_t + 60000
        spot[key] = candles
    tmp = SPOT_FILE + ".tmp"
    with open(tmp, "w") as f:
        json.dump(spot, f)
    os.replace(tmp, SPOT_FILE)
    return {k: len(v) for k, v in spot.items()}


def pull_batch_gamma(slug_batch):
    qs = "&".join(f"slug={s}" for s in slug_batch)
    res = fetch_json(
        f"https://gamma-api.polymarket.com/markets?{qs}&closed=true&limit={len(slug_batch)}"
    )
    if not res or not isinstance(res, list):
        return []
    out = []
    for m in res:
        slug = m.get("slug") or ""
        parts = slug.split("-")
        if len(parts) < 4:
            continue
        asset = parts[0].upper()
        try:
            slot = int(parts[-1])
        except Exception:
            continue
        cid = m.get("conditionId")
        if not cid:
            continue
        tids = parse_list(m.get("clobTokenIds"))
        op = parse_list(m.get("outcomePrices"))
        if len(tids) < 2 or len(op) < 2:
            continue
        try:
            up_px, dn_px = float(op[0]), float(op[1])
        except Exception:
            continue
        if up_px >= 0.99:
            up_won = True
        elif dn_px >= 0.99:
            up_won = False
        else:
            continue
        out.append((asset, slot, cid, tids[0], up_won))
    return out


def pull_clob_ph(item):
    asset, slot, cid, up_tid, up_won = item
    res = fetch_json(
        f"https://clob.polymarket.com/prices-history?market={up_tid}&startTs={slot}&endTs={slot+300}&fidelity=1"
    )
    ph = (
        [[int(x["t"]), round(float(x["p"]), 4)] for x in res["history"]]
        if (isinstance(res, dict) and res.get("history"))
        else []
    )
    if not ph:
        return None
    return {"slot": slot, "asset": asset, "cid": cid, "up_won": up_won, "fills": [], "ph": ph}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--days", type=float, default=30.0)
    ap.add_argument("--workers", type=int, default=32)
    ap.add_argument("--gamma-workers", type=int, default=16)
    ap.add_argument("--batch-size", type=int, default=30)
    ap.add_argument("--max-new", type=int, default=40000, help="Max new markets per run")
    ap.add_argument(
        "--assets",
        default=",".join(ASSETS),
        help="Comma-separated 5m asset symbols (default: btc,eth,sol,xrp; supports doge,bnb,hype)",
    )
    args = ap.parse_args()
    assets = [a.strip().lower() for a in args.assets.split(",") if a.strip()]

    os.makedirs(OUT_DIR, exist_ok=True)
    t0 = time.time()
    now = int(time.time())
    end_slot = ((now - 600) // 300) * 300
    start_slot = ((end_slot - int(args.days * 86400)) // 300) * 300
    spot_counts = update_binance_spot(start_slot * 1000, (end_slot + 300) * 1000, assets=assets)

    done = set()
    if os.path.exists(OUT_FILE):
        with open(OUT_FILE) as f:
            for line in f:
                try:
                    d = json.loads(line)
                    done.add((d["asset"].lower(), int(d["slot"])))
                except Exception:
                    pass

    slugs = []
    for slot in range(end_slot - 300, start_slot - 300, -300):
        for a in assets:
            if (a, slot) not in done:
                slugs.append(f"{a}-updown-5m-{slot}")
                if len(slugs) >= args.max_new:
                    break
        if len(slugs) >= args.max_new:
            break

    batches = [slugs[i : i + args.batch_size] for i in range(0, len(slugs), args.batch_size)]
    settled = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=args.gamma_workers) as ex:
        futs = [ex.submit(pull_batch_gamma, b) for b in batches]
        done_b = 0
        for fut in concurrent.futures.as_completed(futs):
            done_b += 1
            try:
                settled.extend(fut.result())
            except Exception:
                pass
            if done_b % 100 == 0 or done_b == len(batches):
                print(
                    f"[gamma] {done_b}/{len(batches)} batches -> {len(settled)} settled ({time.time()-t0:.1f}s)",
                    flush=True,
                )

    pulled = 0
    with open(OUT_FILE, "a") as out, concurrent.futures.ThreadPoolExecutor(
        max_workers=args.workers
    ) as ex:
        futs = [ex.submit(pull_clob_ph, item) for item in settled]
        done_c = 0
        for fut in concurrent.futures.as_completed(futs):
            done_c += 1
            try:
                rec = fut.result()
            except Exception:
                rec = None
            if rec is not None:
                out.write(json.dumps(rec) + "\n")
                pulled += 1
                if pulled % 500 == 0:
                    out.flush()
            if done_c % 2000 == 0 or done_c == len(settled):
                out.flush()
                print(
                    f"[clob] {done_c}/{len(settled)} checked -> {pulled} saved ({time.time()-t0:.1f}s)",
                    flush=True,
                )

    status = {
        "updated_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "pulled_this_run": pulled,
        "total_cached_markets": len(done) + pulled,
        "spot_candles": spot_counts,
        "window_days": args.days,
        "elapsed_sec": round(time.time() - t0, 1),
    }
    with open(STATUS_FILE, "w") as f:
        json.dump(status, f, indent=2)
    print(json.dumps(status), flush=True)


if __name__ == "__main__":
    main()
