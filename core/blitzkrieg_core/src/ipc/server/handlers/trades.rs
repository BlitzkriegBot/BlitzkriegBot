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
                )
            };

            let (summary, raw_trades) = if let Some(log) = log_opt {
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
                },
                "accounts": accounts,
                "strategyStats": strategy_stats,
                "riskConfig": risk_config,
                "positions": positions,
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

#[cfg(test)]
mod tests {
    use super::*;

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
