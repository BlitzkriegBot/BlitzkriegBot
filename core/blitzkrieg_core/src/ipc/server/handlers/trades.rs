use super::prelude::*;
use crate::schema::*;

// The `trades` family verbs, moved verbatim out of `handle_line`'s dispatch match (issue 699).
//
// Pure code motion: arm bodies, error codes, audit lines and reply bytes are exactly
// the pre-split ones; the shared skeleton (READONLY gate, version gate, reply
// encoding) stays in `server.rs`.

/// Page size when `limit` is absent — the historical default, unchanged.
pub(crate) const TRADES_DEFAULT_LIMIT: usize = 50;

/// Ceiling for one `trades.history` reply (#186). The trade log is
/// append-only, so a reply with no ceiling grows for the life of the process;
/// a page has to stay a page. Same order of magnitude as the two sibling verbs
/// that already bound themselves: `account.journal` clamps to 500,
/// `kline.history` to 1,000.
pub(crate) const TRADES_MAX_LIMIT: usize = 1000;

/// Resolve a `trades.history` `limit` (#186).
///
/// Absent and `0` both mean "no page size was asked for" and get the default
/// page. That second case is the whole point: `0` used to travel through to
/// `trade_db::read_page`, where it means **uncapped** — one `usize` field left
/// at its initializer turned every snapshot into a read of the entire log. A
/// zero is not a page size, and it must never buy an unbounded read.
///
/// Values above the ceiling are clamped rather than refused, matching the
/// sibling verbs (`account.journal`, `kline.history`): an over-large ask gets
/// a bounded answer, and no existing caller has to learn a new error code.
pub(crate) fn trades_page_limit(params: &Value) -> usize {
    match params.get("limit").and_then(|v| v.as_u64()) {
        None | Some(0) => TRADES_DEFAULT_LIMIT,
        Some(n) => n.min(TRADES_MAX_LIMIT as u64) as usize,
    }
}

/// Default and ceiling row bounds for `trades.export` so a single export stays
/// memory-safe even on low-spec 2H2G VPS instances.
pub(crate) const TRADES_EXPORT_DEFAULT_LIMIT: usize = 10_000;
pub(crate) const TRADES_EXPORT_MAX_LIMIT: usize = 50_000;
const EXPORT_ORDERS_LIMIT: usize = 2_000;

pub(crate) fn trades_export_limit(params: &Value) -> usize {
    match params.get("limit").and_then(|v| v.as_u64()) {
        None | Some(0) => TRADES_EXPORT_DEFAULT_LIMIT,
        Some(n) => n.min(TRADES_EXPORT_MAX_LIMIT as u64) as usize,
    }
}

fn trade_row_matches_account(row: &Value, account: &str) -> bool {
    let row_acc = row
        .get("accountId")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match row_acc {
        Some(a) => a == account,
        None => account == "default",
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_trades(
    method: &str,
    core: &Arc<AsyncMutex<Core>>,
    params: Value,
) -> Result<Value, (i32, String, Option<ErrorData>)> {
    match method {
        method::TRADES_HISTORY => {
            let limit = trades_page_limit(&params);
            // The optional page window, counted back from the newest end
            // (0 = latest). Absent = 0, preserving the wire shape for callers
            // that send `limit` only.
            let offset = params.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            let log_opt = { core.lock().await.trade_log_handle() };
            let trades = if let Some(log) = log_opt {
                tokio::task::spawn_blocking(move || {
                    Core::read_trades_page_from_log(&log, limit, offset)
                })
                .await
                .unwrap_or_else(|e| {
                    tracing::error!(error = ?e, "spawn_blocking trade page read panicked");
                    None
                })
            } else {
                core.lock().await.recent_trades_page(limit, offset)
            };
            Ok(serde_json::json!({
                "version": crate::schema::PROTOCOL_VERSION,
                "trades": trades,
            }))
        }
        method::TRADES_SUMMARY => {
            let account = params
                .get("accountId")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let (log_opt, mem_summary) = {
                let guard = core.lock().await;
                match guard.trade_log_handle() {
                    Some(log) => (Some(log), serde_json::Value::Null),
                    None => (None, guard.trade_summary(account.as_deref())),
                }
            };
            let summary = if let Some(log) = log_opt {
                let acct = account.clone();
                tokio::task::spawn_blocking(move || {
                    Core::trade_summary_from_log(&log, acct.as_deref())
                })
                .await
                .unwrap_or(serde_json::Value::Null)
            } else {
                mem_summary
            };
            Ok(serde_json::json!({
                "version": crate::schema::PROTOCOL_VERSION,
                "summary": summary,
            }))
        }
        method::TRADES_EXPORT => {
            let limit = trades_export_limit(&params);
            let account = params
                .get("accountId")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);

            let (
                log_opt,
                mode,
                fill_model,
                summary,
                accounts,
                strategy_stats,
                risk_config,
                positions,
                orders,
                suppressed_stops,
            ) = {
                let guard = core.lock().await;
                let log_opt = guard.trade_log_handle();
                let mode = format!("{:?}", guard.mode()).to_ascii_lowercase();
                let summary = if log_opt.is_some() {
                    serde_json::Value::Null
                } else {
                    guard.trade_summary(account.as_deref())
                };
                let accounts = guard.account_views(now_ms);
                let strategy_stats = match account.as_deref() {
                    Some(a) => guard.strategy_stats_for_account(a),
                    None => guard.strategy_stats(),
                };
                let rc = guard.risk_config();
                let risk_config = serde_json::json!({
                    "maxOrderNotional": rc.max_order_notional,
                    "maxOrderNotionalPct": rc.max_order_notional_pct,
                    "maxOpenNotionalUsd": rc.max_open_notional_usd,
                    "minPrice": rc.min_price,
                    "maxPrice": rc.max_price,
                });
                let positions: Vec<_> = guard
                    .position_views(now_ms)
                    .into_iter()
                    .filter(|p| match account.as_deref() {
                        Some(a) => {
                            let pa = p.account_id.trim();
                            if pa.is_empty() {
                                a == "default"
                            } else {
                                pa == a
                            }
                        }
                        None => true,
                    })
                    .collect();
                let (orders_raw, _) = guard.list_orders_window(EXPORT_ORDERS_LIMIT, 0);
                let orders: Vec<_> = orders_raw
                    .into_iter()
                    .filter(|o| match account.as_deref() {
                        Some(a) => o.account_id.as_str() == a,
                        None => true,
                    })
                    .collect();
                let fill_model = guard.config().fill_model;
                let suppressed_stops = guard.positions().suppressed_stop_count();
                (
                    log_opt,
                    mode,
                    fill_model,
                    summary,
                    accounts,
                    strategy_stats,
                    risk_config,
                    positions,
                    orders,
                    suppressed_stops,
                )
            };

            let (mut summary, raw_trades) = if let Some(log) = log_opt {
                let acct_for_summary = account.clone();
                let log_for_summary = log.clone();
                let summary_res = tokio::task::spawn_blocking(move || {
                    Core::trade_summary_from_log(&log_for_summary, acct_for_summary.as_deref())
                })
                .await
                .unwrap_or(serde_json::Value::Null);
                let rows = tokio::task::spawn_blocking(move || {
                    Core::read_trades_page_from_log(&log, limit, 0)
                })
                .await
                .unwrap_or_else(|e| {
                    tracing::error!(error = ?e, "spawn_blocking trade export read panicked");
                    None
                })
                .unwrap_or_default();
                (summary_res, rows)
            } else {
                let rows = core
                    .lock()
                    .await
                    .recent_trades_page(limit, 0)
                    .unwrap_or_default();
                (summary, rows)
            };

            let truncated = raw_trades.len() >= limit;
            let trades: Vec<Value> = match account.as_deref() {
                Some(a) => raw_trades
                    .into_iter()
                    .filter(|row| trade_row_matches_account(row, a))
                    .collect(),
                None => raw_trades,
            };

            let merge_legs = trades
                .iter()
                .filter(|row| {
                    row.get("exitReason")
                        .and_then(Value::as_str)
                        .is_some_and(|r| r == "merge")
                })
                .count();
            let non_merge_legs = trades.len().saturating_sub(merge_legs);
            let mut unique_rounds = std::collections::HashSet::<(&str, &str)>::new();
            for row in &trades {
                let cid = row.get("conditionId").and_then(Value::as_str).unwrap_or("");
                let strat = row.get("strategy").and_then(Value::as_str).unwrap_or("");
                if !cid.is_empty() {
                    unique_rounds.insert((cid, strat));
                }
            }
            let folded = fold_round_level_stats(&trades);
            align_summary_to_round_stats(&mut summary, &folded);
            let mut strategy_stats = strategy_stats;
            for row in &mut strategy_stats {
                let Some(name) = row.get("name").and_then(Value::as_str).map(str::to_string) else {
                    continue;
                };
                if let Some(&(sw, sl, sf)) = folded.by_strategy.get(&name) {
                    let st_total = sw + sl + sf;
                    let st_wr = crate::metrics::Tally::win_rate_of(sw, sl).unwrap_or(0.0);
                    row["roundTrades"] = serde_json::json!(st_total);
                    row["roundWins"] = serde_json::json!(sw);
                    row["roundLosses"] = serde_json::json!(sl);
                    row["roundFlat"] = serde_json::json!(sf);
                    row["roundWinRate"] = serde_json::json!(st_wr);
                }
            }
            let estimated_entry_cycles = non_merge_legs + merge_legs.div_ceil(2);

            Ok(serde_json::json!({
                "version": crate::schema::PROTOCOL_VERSION,
                "schema": "blitzkrieg.trade_analysis.v1",
                "exportedAtMs": now_ms,
                "mode": mode,
                "fillModel": {
                    "isIdentity": fill_model.is_identity(),
                    "takerLatencyMs": fill_model.taker_latency_ms,
                    "takerRttMs": fill_model.taker_rtt_ms,
                    "makerLatencyMs": fill_model.maker_latency_ms,
                    "makerFillRule": fill_model.maker_fill_rule.as_str(),
                    "makerDepthShareBps": fill_model.maker_depth_share_bps,
                },
                "accountId": account,
                "summary": summary,
                "executionSummary": {
                    "totalClosedLegs": trades.len(),
                    "mergeLegs": merge_legs,
                    "nonMergeLegs": non_merge_legs,
                    "estimatedEntryCycles": estimated_entry_cycles,
                    "uniqueRounds": unique_rounds.len(),
                    "roundTrades": folded.trades,
                    "roundWins": folded.wins,
                    "roundLosses": folded.losses,
                    "roundFlat": folded.flat,
                    "roundWinRate": folded.win_rate,
                    "suppressedStops": suppressed_stops,
                },
                "accounts": accounts,
                "strategyStats": strategy_stats,
                "riskConfig": risk_config,
                "positions": positions,
                "ordersScope": "active_ome_only",
                "ordersCount": orders.len(),
                "orders": orders,
                "tradesCount": trades.len(),
                "truncated": truncated,
                "trades": trades,
            }))
        }
        // Routed here only from `handle_line`'s dispatch, which sends exactly
        // this family's verbs; `&str` matching needs the exhaustive arm.
        _ => unreachable!("family handler called with a verb of another family"),
    }
}

struct RoundLevelStats {
    trades: u64,
    wins: u64,
    losses: u64,
    flat: u64,
    win_rate: f64,
    by_strategy: std::collections::HashMap<String, (u64, u64, u64)>,
}

/// D1/A1: align exported top-level `summary.winRate` to round-level win rate
/// so partial `merge` micro-legs never inflate the headline metric while
/// preserving the original leg-level rate as `summary.legWinRate`.
fn align_summary_to_round_stats(summary: &mut Value, folded: &RoundLevelStats) {
    let Some(obj) = summary.as_object_mut() else {
        return;
    };
    if let Some(leg_wr) = obj.get("winRate").cloned() {
        obj.insert("legWinRate".to_string(), leg_wr);
    }
    obj.insert("roundTrades".to_string(), serde_json::json!(folded.trades));
    obj.insert("roundWins".to_string(), serde_json::json!(folded.wins));
    obj.insert("roundLosses".to_string(), serde_json::json!(folded.losses));
    obj.insert("roundFlat".to_string(), serde_json::json!(folded.flat));
    obj.insert(
        "roundWinRate".to_string(),
        serde_json::json!(folded.win_rate),
    );
    if folded.trades > 0 {
        obj.insert("winRate".to_string(), serde_json::json!(folded.win_rate));
    }
}

/// Collapse exported closed-leg rows by `(accountId, strategy, conditionId)`
/// (falling back to unique `id` when `conditionId` is absent) to obtain true
/// round-level win/loss/flat tallies without partial `merge` micro-leg inflation.
fn fold_round_level_stats(trades: &[Value]) -> RoundLevelStats {
    let mut round_pnl: std::collections::HashMap<(String, String, String), f64> =
        std::collections::HashMap::new();
    for (idx, row) in trades.iter().enumerate() {
        let acct = row
            .get("accountId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let cid = row.get("conditionId").and_then(Value::as_str).unwrap_or("");
        let strat = row.get("strategy").and_then(Value::as_str).unwrap_or("");
        let round_key = if !cid.is_empty() {
            cid.to_string()
        } else if let Some(id) = row
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            format!("trade:{id}")
        } else {
            format!("row:{idx}")
        };
        let net_pnl = row
            .get("netPnlUsd")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        *round_pnl
            .entry((acct, strat.to_string(), round_key))
            .or_insert(0.0) += net_pnl;
    }
    let (mut round_wins, mut round_losses, mut round_flat) = (0u64, 0u64, 0u64);
    let mut per_strat_rounds: std::collections::HashMap<String, (u64, u64, u64)> =
        std::collections::HashMap::new();
    for ((_, strat, _), net) in &round_pnl {
        let entry = per_strat_rounds.entry(strat.clone()).or_insert((0, 0, 0));
        match crate::metrics::Outcome::of_net_f64(*net) {
            crate::metrics::Outcome::Win => {
                round_wins += 1;
                entry.0 += 1;
            }
            crate::metrics::Outcome::Loss => {
                round_losses += 1;
                entry.1 += 1;
            }
            crate::metrics::Outcome::Flat => {
                round_flat += 1;
                entry.2 += 1;
            }
        }
    }
    let round_trades = round_wins + round_losses + round_flat;
    let round_win_rate =
        crate::metrics::Tally::win_rate_of(round_wins, round_losses).unwrap_or(0.0);
    RoundLevelStats {
        trades: round_trades,
        wins: round_wins,
        losses: round_losses,
        flat: round_flat,
        win_rate: round_win_rate,
        by_strategy: per_strat_rounds,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fold_round_level_stats_collapses_merge_micro_legs_into_true_round_win_rate() {
        let rows = vec![
            // Round 1 (win): 3 partial merge micro-legs + 1 parent trailing_stop leg.
            serde_json::json!({ "id": "t1", "accountId": "default", "strategy": "mid_reversion_5m_taker", "conditionId": "c1", "exitReason": "merge", "netPnlUsd": 1.0 }),
            serde_json::json!({ "id": "t2", "accountId": "default", "strategy": "mid_reversion_5m_taker", "conditionId": "c1", "exitReason": "merge", "netPnlUsd": 2.0 }),
            serde_json::json!({ "id": "t3", "accountId": "default", "strategy": "mid_reversion_5m_taker", "conditionId": "c1", "exitReason": "merge", "netPnlUsd": 1.5 }),
            serde_json::json!({ "id": "t4", "accountId": "default", "strategy": "mid_reversion_5m_taker", "conditionId": "c1", "exitReason": "trailing_stop", "netPnlUsd": 5.0 }),
            // Round 2 (loss): parent leg lost more than its tiny merge leg recovered.
            serde_json::json!({ "id": "t5", "accountId": "default", "strategy": "mid_reversion_5m_taker", "conditionId": "c2", "exitReason": "merge", "netPnlUsd": 0.5 }),
            serde_json::json!({ "id": "t6", "accountId": "default", "strategy": "mid_reversion_5m_taker", "conditionId": "c2", "exitReason": "stop_loss", "netPnlUsd": -4.5 }),
            // Round 3 (loss): plain stop_loss.
            serde_json::json!({ "id": "t7", "accountId": "default", "strategy": "mid_reversion_5m_taker", "conditionId": "c3", "exitReason": "stop_loss", "netPnlUsd": -6.0 }),
        ];
        // Raw legs look like 5W / 2L = 71.4%, whereas true rounds are 1W / 2L = 33.3%.
        let folded = fold_round_level_stats(&rows);
        assert_eq!(
            (folded.trades, folded.wins, folded.losses, folded.flat),
            (3, 1, 2, 0)
        );
        assert!((folded.win_rate - (1.0 / 3.0)).abs() < 1e-9);
        assert_eq!(
            folded.by_strategy.get("mid_reversion_5m_taker"),
            Some(&(1, 2, 0))
        );

        // D1/A1: top-level summary.winRate aligns to round-level win rate and preserves legWinRate.
        let mut summary = serde_json::json!({
            "total": 7,
            "wins": 5,
            "losses": 2,
            "winRate": 5.0 / 7.0,
        });
        align_summary_to_round_stats(&mut summary, &folded);
        assert!((summary["winRate"].as_f64().unwrap() - (1.0 / 3.0)).abs() < 1e-9);
        assert!((summary["legWinRate"].as_f64().unwrap() - (5.0 / 7.0)).abs() < 1e-9);
        assert_eq!(summary["roundTrades"], 3);
        assert_eq!(summary["roundWins"], 1);
        assert_eq!(summary["roundLosses"], 2);
        assert_eq!(summary["roundFlat"], 0);
        assert!((summary["roundWinRate"].as_f64().unwrap() - (1.0 / 3.0)).abs() < 1e-9);
    }

    #[test]
    fn trades_export_limit_clamps_bounds() {
        assert_eq!(
            trades_export_limit(&serde_json::json!({})),
            TRADES_EXPORT_DEFAULT_LIMIT
        );
        assert_eq!(
            trades_export_limit(&serde_json::json!({ "limit": 0 })),
            TRADES_EXPORT_DEFAULT_LIMIT
        );
        assert_eq!(
            trades_export_limit(&serde_json::json!({ "limit": 250 })),
            250
        );
        assert_eq!(
            trades_export_limit(&serde_json::json!({ "limit": 999_999 })),
            TRADES_EXPORT_MAX_LIMIT
        );
    }

    #[test]
    fn trade_row_matches_account_handles_default_and_named() {
        let legacy = serde_json::json!({ "asset": "BTC" });
        assert!(trade_row_matches_account(&legacy, "default"));
        assert!(!trade_row_matches_account(&legacy, "acc-b"));

        let scoped = serde_json::json!({ "asset": "BTC", "accountId": "acc-b" });
        assert!(trade_row_matches_account(&scoped, "acc-b"));
        assert!(!trade_row_matches_account(&scoped, "default"));
    }
}
