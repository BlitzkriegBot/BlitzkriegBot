#!/usr/bin/env python3
"""Offline self-test for dry-vs-backtest-daily.py (stdlib only, in-memory file DB)."""
import importlib.util
import json
import os
import sqlite3
import sys
import tempfile
from pathlib import Path

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location(
    "dvb", os.path.join(HERE, "dry-vs-backtest-daily.py"))
M = importlib.util.module_from_spec(spec)
spec.loader.exec_module(M)

COLS = ("mode, account_id, id, exit_time, payload_json, net_pnl_usd, "
        "gross_pnl_usd, fees_usd, hold_time_sec, source, written_at_ms")
T26 = 1_798_214_400_000 + 3_600_000  # 2026-12-26 01:00 CST
T27 = T26 + M.DAY_MS

FAILED = []


def check(name, cond):
    print(("PASS " if cond else "FAIL ") + name)
    if not cond:
        FAILED.append(name)


def trade_row(mode, account, tid, exit_time, cond, net):
    payload = json.dumps({"id": tid, "conditionId": cond, "netPnlUsd": net})
    return (mode, account, tid, exit_time, payload, str(net), str(net), "0", 1, "venue", exit_time)


def make_db(path, live, archived, with_archive=True):
    con = sqlite3.connect(path)
    base = f"""(mode TEXT, account_id TEXT, id TEXT, exit_time INTEGER, payload_json TEXT,
        net_pnl_usd TEXT, gross_pnl_usd TEXT, fees_usd TEXT, hold_time_sec INTEGER,
        source TEXT, written_at_ms INTEGER"""
    con.execute(f"CREATE TABLE trades {base})")
    q = ",".join("?" * 11)
    con.executemany(f"INSERT INTO trades ({COLS}) VALUES ({q})", live)
    if with_archive:
        con.execute(f"CREATE TABLE trades_archive {base}, archived_at_ms INTEGER)")
        con.executemany(
            f"INSERT INTO trades_archive ({COLS}, archived_at_ms) VALUES ({q},?)",
            [row + (at,) for row, at in archived],
        )
    con.commit()
    con.close()


def main():
    with tempfile.TemporaryDirectory() as tmp:
        db = Path(tmp) / "t.sqlite"
        # 12-26: a merged two-leg position, archived. 12-27: one live leg.
        archived = [
            (trade_row("dry", "a", "hft-1", T26, "0xaa", 2.0), 100),
            (trade_row("dry", "a", "hft-2", T26, "0xaa", 3.0), 100),
            # same identity archived twice (two resets): must count once
            (trade_row("dry", "a", "hft-3", T26 + 1, "0xbb", -1.0), 100),
            (trade_row("dry", "a", "hft-3", T26 + 1, "0xbb", -1.0), 200),
            (trade_row("live", "a", "hft-9", T26, "0xzz", 9.0), 100),
        ]
        live = [
            trade_row("dry", "a", "hft-4", T27, "0xcc", 4.0),
            # also still present in archive: live copy must win, count once
            trade_row("dry", "a", "hft-1", T26, "0xaa", 2.0),
        ]
        make_db(db, live, archived)
        legs = M.read_dry_legs(db, "dry", 8)
        check("archived + live rows all read (4 unique legs)", len(legs) == 4)
        pos = M.fold_positions(legs)
        days = M.by_day(pos)
        d26, d27 = sorted(days)
        check("12-26 has 2 positions (merged double leg + single)", len(days[d26]) == 2)
        check("12-26 merged leg net = 5.0", abs(days[d26][0]["net"] - 5.0) < 1e-9)
        check("12-27 has 1 live position", len(days[d27]) == 1)
        check("other mode excluded", all(l["condition"] != "0xzz" for l in legs))

        old = Path(tmp) / "old.sqlite"
        make_db(old, live, [], with_archive=False)
        check("db without trades_archive still reads", len(M.read_dry_legs(old, "dry", 8)) == 2)
    if FAILED:
        print(f"{len(FAILED)} FAILED")
        return 1
    print("all passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
