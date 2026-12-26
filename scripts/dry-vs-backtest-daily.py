#!/usr/bin/env python3
"""Daily DRY-vs-backtest reconciliation export (read-only).

Reads the kernel's durable SQLite trade book (``data/blitzkrieg.sqlite``,
tables ``trades`` + ``trades_archive``) for the DRY mode rows, reads one ``blitzkrieg-core --backtest`` report JSON,
folds both sides to POSITION-level statistics — Merge 双腿按 conditionId 合并
求和，同一双腿绝不单独计为一笔仓位 — and writes a per-day comparison
(WR / PF / Net / MaxDD) to ``dev/audit/daily-dry-vs-backtest.md``.

口径（与 dev-docs/STRATEGY_TUNING.md Step 3 一致）:
  * a position = all rows sharing one conditionId inside one exit-day bucket;
  * WR   = winning positions / decided positions (net > 0 wins, net < 0 loses);
  * PF   = sum(net of winning positions) / |sum(net of losing positions)|;
  * Net  = summed net PnL of the day's positions;
  * MaxDD = peak-to-trough of the realized equity curve ordered by exit time.

The export never writes to SQLite and never touches kernel state; it is an
auditor-facing artifact only. Reports produced by older kernels carry
``tradeLines`` without per-line timestamps — those degrade to a whole-window
aggregate bucket (labelled as such), never to fabricated per-day rows.

Usage:
  python3 scripts/dry-vs-backtest-daily.py \
      [--db data/blitzkrieg.sqlite] \
      [--report data/audit/stone-backtest-<tag>.json] \
      [--out dev/audit/daily-dry-vs-backtest.md] \
      [--mode dry] [--tz-hours 8] [--max-days 0]
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import sqlite3
import sys
from pathlib import Path

DAY_MS = 86_400_000


def day_label(day_index: int, tz_hours: int) -> str:
    base = dt.datetime(1970, 1, 1) + dt.timedelta(days=day_index)
    shifted = base + dt.timedelta(hours=tz_hours)
    return shifted.date().isoformat()


def ms_to_local(ms: int, tz_hours: int) -> str:
    shifted = dt.datetime(1970, 1, 1) + dt.timedelta(milliseconds=ms, hours=tz_hours)
    return shifted.strftime("%Y-%m-%d %H:%M:%S")


def fold_positions(legs: list[dict]) -> list[dict]:
    """Fold raw legs into positions keyed by (day bucket, conditionId)."""
    grouped: dict[tuple[int, str], dict] = {}
    for leg in legs:
        key = (leg["day"], leg["condition"])
        pos = grouped.setdefault(
            key,
            {
                "day": leg["day"],
                "condition": leg["condition"],
                "net": 0.0,
                "exit_ms": leg["exit_ms"],
                "reasons": set(),
                "strategy": leg.get("strategy", ""),
                "asset": leg.get("asset", ""),
                "legs": 0,
            },
        )
        pos["net"] += leg["net"]
        pos["exit_ms"] = min(pos["exit_ms"], leg["exit_ms"])
        if leg.get("reason"):
            pos["reasons"].add(leg["reason"])
        pos["legs"] += 1
    return sorted(grouped.values(), key=lambda p: (p["day"], p["exit_ms"]))


def stats(positions: list[dict]) -> dict:
    decided = wins = 0
    gross_win = gross_loss = 0.0
    net_total = 0.0
    equity = peak = max_dd = 0.0
    for pos in sorted(positions, key=lambda p: p["exit_ms"]):
        net = pos["net"]
        net_total += net
        if net > 0:
            wins += 1
            decided += 1
            gross_win += net
        elif net < 0:
            decided += 1
            gross_loss += net
        equity += net
        peak = max(peak, equity)
        max_dd = max(max_dd, peak - equity)
    pf = (gross_win / abs(gross_loss)) if gross_loss < 0 else None
    wr = (wins / decided * 100.0) if decided else None
    return {
        "pos": len(positions),
        "wr": wr,
        "pf": pf,
        "net": net_total,
        "max_dd": max_dd,
    }


def by_day(positions: list[dict]) -> dict[int, list[dict]]:
    out: dict[int, list[dict]] = {}
    for pos in positions:
        out.setdefault(pos["day"], []).append(pos)
    return out


def read_dry_legs(db_path: Path, mode: str, tz_hours: int) -> list[dict]:
    """Read DRY closes from ``trades`` AND ``trades_archive``.

    An account trade-history reset moves every row of that account from
    ``trades`` to ``trades_archive`` (same columns plus archive metadata) and
    deletes the originals, so the archive holds closes that are no longer in
    ``trades``. Rows are de-duplicated on the trade identity
    (account_id, id, exit_time); the live ``trades`` row wins, and among
    archive generations the most recently archived one wins.
    """
    con = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True)
    try:
        rows = con.execute(
            "SELECT account_id, id, exit_time, payload_json, 0 AS archived_at_ms "
            "FROM trades WHERE mode = ?",
            (mode,),
        ).fetchall()
        has_archive = con.execute(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'trades_archive'"
        ).fetchone()
        if has_archive:
            rows += con.execute(
                "SELECT account_id, id, exit_time, payload_json, archived_at_ms "
                "FROM trades_archive WHERE mode = ?",
                (mode,),
            ).fetchall()
    finally:
        con.close()
    # live rows (archived_at_ms = 0) first, then archive rows newest-first,
    # so the first row seen per identity is the one kept.
    rows.sort(key=lambda r: (r[4] != 0, -r[4]))
    seen: set[tuple[str, str, int]] = set()
    unique = []
    for account_id, trade_id, exit_time, payload, _archived_at in rows:
        key = (account_id, trade_id, exit_time)
        if key in seen:
            continue
        seen.add(key)
        unique.append((exit_time, payload))
    unique.sort(key=lambda r: r[0])
    legs: list[dict] = []
    for exit_time, payload in unique:
        try:
            p = json.loads(payload)
        except json.JSONDecodeError as exc:
            raise SystemExit(f"unreadable trade payload at exit_time {exit_time}: {exc}")
        legs.append(
            {
                "day": (exit_time + tz_hours * 3_600_000) // DAY_MS,
                "condition": p.get("conditionId") or p.get("id", ""),
                "net": float(p.get("netPnlUsd") or 0.0),
                "exit_ms": exit_time,
                "reason": p.get("exitReason") or "",
                "strategy": p.get("strategy") or "",
                "asset": p.get("asset") or "",
            }
        )
    return legs


def read_backtest_legs(report_path: Path, tz_hours: int) -> tuple[list[dict], dict]:
    report = json.loads(report_path.read_text())
    lines = report.get("tradeLines") or []
    start_ms = int(report.get("startAtMs") or 0)
    end_ms = int(report.get("endAtMs") or 0)
    stamped = all(isinstance(line.get("exitTimeMs"), int) for line in lines)
    legs: list[dict] = []
    for line in lines:
        exit_ms = line.get("exitTimeMs")
        if not isinstance(exit_ms, int):
            # shortcut: whole-report window bucket — never a fabricated day.
            exit_ms = end_ms if end_ms else start_ms
        legs.append(
            {
                "day": (exit_ms + tz_hours * 3_600_000) // DAY_MS,
                "condition": line.get("conditionId") or line.get("id", ""),
                "net": float(line.get("netPnlUsd") or 0.0),
                "exit_ms": exit_ms,
                "reason": line.get("reason") or "",
                "strategy": line.get("strategy") or "",
                "asset": line.get("asset") or "",
            }
        )
    meta = {
        "stamped": stamped and bool(lines),
        "start_ms": start_ms,
        "end_ms": end_ms,
        "virtual_hours": (end_ms - start_ms) / 3_600_000.0,
        "fill_model": report.get("fillModel") or {},
        "fee_schedule": (report.get("feeSchedule") or {}).get("name", ""),
        "source": report.get("source") or "",
    }
    return legs, meta


def fmt(value, pattern="{:+.2f}") -> str:
    if value is None:
        return "n/a"
    return pattern.format(value)


def render(
    dry_positions: list[dict],
    bt_positions: list[dict],
    bt_meta: dict | None,
    args: argparse.Namespace,
    dry_row_count: int,
    db_path: Path,
    report_path: Path | None,
) -> str:
    now = dt.datetime.now(dt.timezone.utc).astimezone(
        dt.timezone(dt.timedelta(hours=args.tz_hours))
    )
    lines: list[str] = []
    lines.append("# Daily DRY vs Backtest Reconciliation")
    lines.append("")
    lines.append(f"- generated_at: {now.isoformat(timespec='seconds')}")
    lines.append(f"- timezone: UTC{'+' if args.tz_hours >= 0 else ''}{args.tz_hours:02d}:00 "
                 "(day buckets use exit time)")
    lines.append(f"- dry book: `{db_path}` (rows read: {dry_row_count}, mode={args.mode})")
    if report_path is not None and bt_meta is not None:
        lines.append(f"- backtest report: `{report_path}`")
        lines.append(
            f"- backtest window: {ms_to_local(bt_meta['start_ms'], args.tz_hours)} → "
            f"{ms_to_local(bt_meta['end_ms'], args.tz_hours)} "
            f"({bt_meta['virtual_hours']:.2f} virtual hours, fill="
            f"{json.dumps(bt_meta['fill_model'])}, fee={bt_meta['fee_schedule']})"
        )
        if not bt_meta["stamped"]:
            lines.append(
                "- backtest tradeLines carry NO per-line timestamps: backtest "
                "positions are bucketed to the report's END day as one window "
                "aggregate (rerun the backtest with a kernel that stamps "
                "exitTimeMs for true per-day rows)"
            )
    else:
        lines.append("- backtest report: NONE supplied — backtest columns are "
                     "explicitly unavailable in this export")
    lines.append("")

    dry_days = by_day(dry_positions)
    bt_days = by_day(bt_positions) if bt_positions else {}
    day_keys = sorted(set(dry_days) | set(bt_days))
    if args.max_days > 0:
        day_keys = day_keys[-args.max_days:]

    lines.append("## Per-day positions (Merge 双腿按 conditionId 合并)")
    lines.append("")
    lines.append("| Day | Side | Pos | WR% | PF | Net$ | MaxDD$ |")
    lines.append("| --- | --- | ---: | ---: | ---: | ---: | ---: |")
    deltas = []
    for day in day_keys:
        label = day_label(day, args.tz_hours)
        dry_stats = stats(dry_days.get(day, []))
        bt_stats = stats(bt_days.get(day, []))
        lines.append(
            f"| {label} | dry | {dry_stats['pos']} | {fmt(dry_stats['wr'], '{:.1f}')} | "
            f"{fmt(dry_stats['pf'], '{:.2f}')} | {fmt(dry_stats['net'])} | "
            f"{dry_stats['max_dd']:.2f} |"
        )
        if day in bt_days:
            lines.append(
                f"| {label} | backtest | {bt_stats['pos']} | {fmt(bt_stats['wr'], '{:.1f}')} | "
                f"{fmt(bt_stats['pf'], '{:.2f}')} | {fmt(bt_stats['net'])} | "
                f"{bt_stats['max_dd']:.2f} |"
            )
            deltas.append(
                (label,
                 dry_stats["net"] - bt_stats["net"],
                 (dry_stats["wr"] - bt_stats["wr"]) if None not in (dry_stats["wr"], bt_stats["wr"]) else None,
                 (dry_stats["pf"] - bt_stats["pf"]) if None not in (dry_stats["pf"], bt_stats["pf"]) else None,
                 dry_stats["pos"] - bt_stats["pos"])
            )
        else:
            lines.append(f"| {label} | backtest | 0 | n/a | n/a | n/a | n/a |")
    lines.append("")

    if deltas:
        lines.append("## Delta (dry − backtest)")
        lines.append("")
        lines.append("| Day | ΔNet$ | ΔWR% | ΔPF | ΔPos |")
        lines.append("| --- | ---: | ---: | ---: | ---: |")
        for label, dnet, dwr, dpf, dpos in deltas:
            lines.append(
                f"| {label} | {dnet:+.2f} | {fmt(dwr, '{:+.1f}')} | "
                f"{fmt(dpf, '{:+.2f}')} | {dpos:+d} |"
            )
        lines.append("")

    dry_all = stats(dry_positions)
    bt_all = stats(bt_positions) if bt_positions else None
    lines.append("## Whole-window aggregate (dry book vs report window)")
    lines.append("")
    lines.append("| Side | Pos | WR% | PF | Net$ | MaxDD$ |")
    lines.append("| --- | ---: | ---: | ---: | ---: | ---: |")
    lines.append(
        f"| dry ({args.mode} book) | {dry_all['pos']} | {fmt(dry_all['wr'], '{:.1f}')} | "
        f"{fmt(dry_all['pf'], '{:.2f}')} | {fmt(dry_all['net'])} | {dry_all['max_dd']:.2f} |"
    )
    if bt_all is not None:
        lines.append(
            f"| backtest | {bt_all['pos']} | {fmt(bt_all['wr'], '{:.1f}')} | "
            f"{fmt(bt_all['pf'], '{:.2f}')} | {fmt(bt_all['net'])} | {bt_all['max_dd']:.2f} |"
        )
    else:
        lines.append("| backtest | n/a | n/a | n/a | n/a | n/a |")
    lines.append("")

    lines.append("## Notes")
    lines.append("")
    lines.append("- 仓位级口径：同一 conditionId 的双腿（含 Merge 对冲腿）合并求和后计为一笔仓位；单腿盈亏不进入统计。")
    lines.append("- MaxDD 为已实现权益曲线的峰谷回撤（未持仓浮亏不计）。")
    lines.append("- DRY 实时侧走内核真实撮合（fill model 见内核启动日志）；回测侧以报告自带的 fill/fee 坐标为准，两侧坐标系差异需在复核时人工标注。")
    lines.append("- 本导出只读 SQLite（ro 模式），不改任何账本；落库路径为内核 StoreApi trade log（trades 与 trades_archive 两表按 mode 列分账，按 account_id/id/exit_time 去重）。")
    lines.append("- 建议每日复核节奏：收盘后先跑当日语料回测生成报告，再执行本导出，最后阅读 Delta 表。")
    lines.append("")
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--db", default="data/blitzkrieg.sqlite")
    parser.add_argument("--report", default=None)
    parser.add_argument("--out", default="dev/audit/daily-dry-vs-backtest.md")
    parser.add_argument("--mode", default="dry")
    parser.add_argument("--tz-hours", type=int, default=8)
    parser.add_argument("--max-days", type=int, default=0)
    args = parser.parse_args()

    db_path = Path(args.db)
    if not db_path.is_file():
        print(f"dry book not found: {db_path}", file=sys.stderr)
        return 2
    dry_legs = read_dry_legs(db_path, args.mode, args.tz_hours)
    dry_positions = fold_positions(dry_legs)

    report_path = Path(args.report) if args.report else None
    bt_positions: list[dict] = []
    bt_meta: dict | None = None
    if report_path is not None:
        if not report_path.is_file():
            print(f"backtest report not found: {report_path} — exporting dry side only", file=sys.stderr)
            report_path = None
        else:
            bt_legs, bt_meta = read_backtest_legs(report_path, args.tz_hours)
            bt_positions = fold_positions(bt_legs)

    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(render(dry_positions, bt_positions, bt_meta, args, len(dry_legs), db_path, report_path))
    print(f"wrote {out_path} (dry legs={len(dry_legs)}, dry positions={len(dry_positions)}, "
          f"backtest legs={'n/a' if bt_meta is None else len(bt_positions)})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
