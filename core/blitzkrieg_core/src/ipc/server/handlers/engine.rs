use super::super::{SessionState, typed};
use super::prelude::*;
use crate::schema::*;

// The `engine` family verbs, moved verbatim out of `handle_line`'s dispatch match (issue 699).
//
// Pure code motion: arm bodies, error codes, audit lines and reply bytes are exactly
// the pre-split ones; the shared skeleton (READONLY gate, version gate, reply
// encoding) stays in `server.rs`.

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_engine(
    method: &str,
    core: &Arc<AsyncMutex<Core>>,
    registry: &crate::market::registry::MarketPluginRegistry,
    session: &SessionState,
    params: Value,
) -> Result<Value, (i32, String, Option<ErrorData>)> {
    match method {
        method::ENGINE_BOOK => {
            typed(params, |p: BookSnapshotParams| {
                let core = core.clone();
                async move {
                    let bids: Vec<(Decimal, Decimal)> =
                        p.bids.into_iter().map(|l| (l.price, l.size)).collect();
                    let asks: Vec<(Decimal, Decimal)> =
                        p.asks.into_iter().map(|l| (l.price, l.size)).collect();
                    let now = now_ms();
                    let mut c = core.lock().await;
                    // Engine feed only: no `book_snapshot`, so no DRY maker-fill
                    // simulation. This is the path the Rust-native feed drives, and
                    // the one the archive/replay pair must agree with.
                    if c.has_engine() {
                        c.engine_on_data(
                            crate::engine::DataEvent::Book {
                                token_id: p.token_id,
                                bids,
                                asks,
                                now_ms: now,
                            },
                            now,
                        );
                    }
                    Ok::<_, CoreError>(serde_json::json!({ "ok": true }))
                }
            })
            .await
        }
        method::ENGINE_STATS => {
            let account = params.get("accountId").and_then(|v| v.as_str());
            let now = now_ms();
            match account {
                Some(a) => {
                    if let Some(cached) = session.read_cache.get_stats_for_account(a, now) {
                        return Ok(cached);
                    }
                    let c = core.lock().await;
                    let mut stats = c.engine_stats();
                    let mut fp_snap = c.fastpath().snapshot();
                    stats["strategies"] = serde_json::json!(c.strategy_stats_for_account(a));
                    stats["diagnostics"] = c.diagnostics_view(a, now);
                    drop(c);
                    let (hits, misses) = session.read_cache.counters();
                    fp_snap.read_cache_hits = hits;
                    fp_snap.read_cache_misses = misses;
                    stats["fastPath"] = serde_json::to_value(fp_snap).unwrap_or(Value::Null);
                    session
                        .read_cache
                        .put_stats_for_account(a, now, stats.clone());
                    Ok(stats)
                }
                None => {
                    if let Some(cached) = session.read_cache.get_stats(now) {
                        return Ok(cached);
                    }
                    let c = core.lock().await;
                    let mut stats = c.engine_stats();
                    let mut fp_snap = c.fastpath().snapshot();
                    drop(c);
                    let (hits, misses) = session.read_cache.counters();
                    fp_snap.read_cache_hits = hits;
                    fp_snap.read_cache_misses = misses;
                    stats["fastPath"] = serde_json::to_value(fp_snap).unwrap_or(Value::Null);
                    session.read_cache.put_stats(now, stats.clone());
                    Ok(stats)
                }
            }
        }
        method::ENGINE_SIGNAL_LOG => {
            let account = params.get("accountId").and_then(|v| v.as_str());
            let strategy = params.get("strategy").and_then(|v| v.as_str());
            let outcome = params.get("outcome").and_then(|v| v.as_str());
            let limit = match params.get("limit").and_then(|v| v.as_u64()) {
                None | Some(0) => crate::service::signal_audit::SIGNAL_LOG_DEFAULT_LIMIT,
                Some(n) => (n as usize).min(crate::service::signal_audit::SIGNAL_LOG_MAX_LIMIT),
            };
            let now = now_ms();
            let c = core.lock().await;
            Ok(c.signal_log_export(account, strategy, outcome, limit, now))
        }
        method::ENGINE_ROUND => {
            let now = now_ms();
            if let Some(cached) = session.read_cache.get_round(now) {
                return Ok(cached);
            }
            let c = core.lock().await;
            let mut doc = serde_json::to_value(c.round_view()).unwrap_or(Value::Null);
            // 逐市场行（venue 维度），替代 view 里按 asset 去重的
            // `marketPrices`。引擎缺席时市场清单为空 → 空数组，前端照旧
            // 渲染"无行情"。
            //
            // 行情页重复行（同一 (venue,asset) 两行、价格不同）的根因：
            // descriptor 的 `round_slot` 是「到期所属 slot」（end_ms/1000/
            // round_sec），正在交易的一轮其行永远标当前 slot+1；两所
            // discovery 都按「现在还开着」列市场，slot 边界附近再下一档
            // （当前+2）与当前轮（当前+1）并存于 scanner，而这里的逐市场
            // 行从不看 slot —— 边界窗口内同一 (venue,asset) 两行同页。
            // 修在快照装配层（本方法是行情行的唯一数据源）：按「到期
            // slot = 当前 slot + 1」过滤，只留正在交易的一轮；
            // round_slot == 0 是老语料/老插件的缺省（serde default），永不
            // 命中 +1，照旧放行桥接。再按 (venue,asset) 唯一化（先到先得，
            // 行序稳定）：任何上游组合再送进同一 (venue,asset) 的重复行也
            // 只成一行。
            //
            // E2（多族读面）：过滤谓词升级为 scanner 的共用纯函数
            // `is_live_round_row` —— 每行按自己的 (venue, duration) 族钟
            // 判定（行声明 `round_duration_sec`，0 = 老语料 → 全局网格），
            // 与 `books_view` 同一谓词：外族行（如 86400s discovery 按自家
            // 轮长盖的 round_slot）在全局 900s 网格上永不等于 +1，旧谓词
            // 会把 B1d 多族实例喂出的行整体滤没。单族部署下族钟 ≡ 全局
            // 网格，判定与升级前逐位一致。
            let now = now_ms();
            let markets: Vec<serde_json::Value> = c
                .engine()
                .map(|e| {
                    let scanner = e.scanner();
                    // 选族（活行过滤 + 当前网格优先 + (venue,asset) 唯一化）
                    // 收归 `Scanner::live_round_rows` 单一入口：本方法和
                    // `engine.books` 的深度行共用同一判据，两个读面因此不会
                    // 指向不同的族（此前各自「先到先得」，盘口显示 A 族、
                    // 行情卡显示 B 族时，看起来就是「书簿在刷、价格冻住」）。
                    let rows: Vec<serde_json::Value> = scanner
                        .live_round_rows(now)
                        .into_iter()
                        .map(|m| {
                            let up_book = e.book_snapshot(&m.up_token_id);
                            let down_book = e.book_snapshot(&m.down_token_id);
                            let (up, down, unreliable) = crate::service::reliable_pair_prices(
                                up_book.as_ref(),
                                down_book.as_ref(),
                                m.up_price,
                                m.down_price,
                            );
                            let duration_sec = if m.round_duration_sec > 0 {
                                m.round_duration_sec
                            } else {
                                scanner.round_duration_sec()
                            };
                            let mut row = serde_json::json!({
                                "asset": m.asset,
                                "up": up,
                                "down": down,
                                "venue": m.venue,
                                "durationSec": duration_sec,
                            });
                            if unreliable {
                                row["source"] = serde_json::json!("unreliable");
                            }
                            row
                        })
                        .collect();
                    // RFC-661 M3: natural rows only — the dual-key table
                    // carries every venue's OWN rows (M1), so the retired
                    // shadow-batch synthesis arm has nothing left to add.
                    rows
                })
                .unwrap_or_default();
            doc["marketPrices"] = serde_json::json!(markets);
            // per-venue 轮次钟行（#550 症状②；B1a 升级为逐族一行）。来源
            // = `observed_clock_keys()`（已经开口的 (venue,duration) 钟 ×
            // 全部）× `round_timing_for` —— 与 trading 侧的多族读同一口径，
            // 显示链不自立尺度。老内核没有该键 → 前端 feature-detect 缺失
            // 时走现行为；`durationSec` 为向后兼容增量字段（见 PR 正文
            // 契约段），旧面板忽略该字段，新面板 feature-detect 在场才用。
            let venue_rounds: Vec<serde_json::Value> = c
                .engine()
                .map(|e| {
                    e.scanner()
                        .observed_clock_keys()
                        .into_iter()
                        .map(|(venue, duration)| {
                            let t = e.scanner().round_timing_for(&venue, duration, now);
                            serde_json::json!({
                                "venue": venue,
                                "durationSec": duration,
                                "slot": t.slot,
                                "roundId": crate::round_id::venue_round_id(t.slot, duration),
                                "ageSec": t.age_sec,
                                "timeLeftSec": t.time_left_sec,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            doc["venueRounds"] = serde_json::json!(venue_rounds);
            // Per-account current round (the panel market-section SSOT).
            // Forwarded as a first-class key so the gateway can copy the
            // array as-is; duration / start / end / prices / books for
            // that account's family live on each element, never inferred
            // from the process-default `round` scalar.
            doc["currentRounds"] = serde_json::to_value(c.current_rounds_view(now))
                .unwrap_or_else(|_| serde_json::json!([]));
            doc["feedEconomy"] = serde_json::to_value(c.family_feed_inspect())
                .unwrap_or_else(|_| serde_json::json!({}));
            drop(c);
            session.read_cache.put_round(now, doc.clone());
            Ok(doc)
        }
        method::ENGINE_BOOKS => {
            let now = now_ms();
            if let Some(cached) = session.read_cache.get_books(now) {
                return Ok(cached);
            }
            let c = core.lock().await;
            let mut view = serde_json::to_value(c.books_view(15, now)).unwrap_or(Value::Null);
            if let Some(rows) = view.as_array_mut() {
                for row in rows.iter_mut() {
                    let venue = match row.get("venue").and_then(Value::as_str) {
                        Some(v) if !v.is_empty() => v.to_string(),
                        _ => row
                            .get("upTokenId")
                            .and_then(Value::as_str)
                            .map(|tok| c.engine().and_then(|e| e.venue_of(tok)).unwrap_or_default())
                            .unwrap_or_default(),
                    };
                    row["venue"] = serde_json::json!(venue);
                }
            }
            drop(c);
            session.read_cache.put_books(now, view.clone());
            Ok(view)
        }
        method::ENGINE_MARKETS => {
            typed(params, |p: EngineMarketsParams| {
                let core = core.clone();
                async move {
                    let now = now_ms();
                    // #183: the batch's tokens are NOT the subscription.
                    // `set_tokens` is REPLACE, so subscribing this batch alone
                    // evicts every sibling family on the same venue — the 5m
                    // family's poll displaced the 15m family's and the next
                    // 15m poll displaced it back. The batch's real job is to
                    // land on the (venue, family) plane; the venue's ONE write
                    // entry then publishes that plane's union (configured
                    // venue) or the shared-account routing below — the exact
                    // three shapes `CoreHost::subscribe_tokens` uses.
                    //
                    // Untagged rows (legacy corpus / Node bridge) keep
                    // routing to the registry's active plugin — the
                    // single-plugin shape.
                    let venue = p
                        .markets
                        .first()
                        .map(|m| m.venue.clone())
                        .unwrap_or_default();
                    let tokens: Vec<String> = p
                        .markets
                        .iter()
                        .flat_map(|m| [m.up_token_id.clone(), m.down_token_id.clone()])
                        .collect();
                    let mut c = core.lock().await;
                    if c.has_engine() {
                        // The `RoundMarkets` arm calls
                        // `note_family_feed_markets` on these same markets, so
                        // the plane already holds this batch when the write
                        // entry below reads the union.
                        c.engine_on_data(
                            crate::engine::DataEvent::RoundMarkets {
                                markets: p.markets,
                                now_ms: now,
                            },
                            now,
                        );
                    } else {
                        // Hostless replay / a core that never enabled the
                        // engine: nothing above touches the plane, so record
                        // the batch here — the entry would otherwise publish
                        // an EMPTY union for a configured venue. Same plane
                        // write the engine path performs (venue-tagged rows
                        // only; untagged legacy batches stay untracked).
                        c.note_family_feed_markets(&p.markets, now);
                    }
                    let plugin = if venue.is_empty() {
                        registry.active().unwrap_or_default()
                    } else {
                        venue
                    };
                    // No `.await` from the lock to the end of this scope
                    // (#182): the entry and every publisher it calls are
                    // synchronous `try_send`s.
                    c.republish_venue_subscription(&plugin, tokens);
                    Ok::<_, CoreError>(serde_json::json!({ "ok": true }))
                }
            })
            .await
        }
        // Routed here only from `handle_line`'s dispatch, which sends exactly
        // this family's verbs; `&str` matching needs the exhaustive arm.
        _ => unreachable!("family handler called with a verb of another family"),
    }
}
