//! Round discovery — Rust-native (P4/P5).
//!
//! Discovers the current round's UP/DOWN markets for each configured asset by
//! querying Gamma with the slug pattern `${asset}-updown-${label}-${slotStart}`,
//! then feeds the markets to the engine and subscribes their tokens on the
//! orderbook feed. On rollover it re-discovers and re-subscribes.
//!
//! #1165 L3 (发现层全族覆盖): the loop walks EVERY round family the plugin
//! declares (`supported_round_secs` — the same table `round_labels` spells),
//! one Gamma query per (asset, family) per poll, and feeds one sub-batch per
//! family. The family table never narrows with the boot grid: a runtime grid
//! override (#1157) selects among families whose rows are ALREADY in the
//! round table — the target family's rows land before the switch and its
//! books are subscribed, so the switch recovers on its own (L5 自动恢复)
//! instead of starving on a family no instance ever fetched (#1162 root
//! cause A).
//!
//! With this running, Node is out of the market-data path entirely: the core
//! finds its own markets, pulls its own books/spot, decides and trades.

use crate::gamma::{
    PositionSystem, build_gamma_http, duration_label, fetch_gamma_markets_by_slug,
    register_position_system, slug_for,
};
use blitzkrieg_bk_contract::net::now_ms;
use blitzkrieg_bk_contract::{DataFamilyPlan, MarketDescriptor, MarketHost};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

/// Merge freshly discovered markets with still-live cached markets from the
/// same round slot so a transient Gamma timeout on 1–3 assets cannot evict
/// already-discovered assets from `last_live` and `subscribe_tokens` (REPLACE).
///
/// Rules:
/// - If `discovered` is empty, keep all still-live (`expires_at_ms > now_ms`)
///   rows from `last_live`.
/// - If `discovered` is non-empty, keep every newly discovered row, and carry
///   forward any still-live row from `last_live` in the SAME `round_slot`
///   whose `asset` is absent from `discovered`.
/// - Sort deterministically by `asset` so the batch signature never flaps when
///   concurrent Gamma queries finish in different orders.
fn merge_live_markets(
    mut discovered: Vec<MarketDescriptor>,
    last_live: Option<&[MarketDescriptor]>,
    now_ms: i64,
) -> Vec<MarketDescriptor> {
    if discovered.is_empty() {
        let mut kept: Vec<MarketDescriptor> = last_live
            .unwrap_or(&[])
            .iter()
            .filter(|m| m.expires_at_ms > now_ms)
            .cloned()
            .collect();
        kept.sort_by(|a, b| a.asset.cmp(&b.asset));
        return kept;
    }
    let active_slot = discovered[0].round_slot;
    let seen_assets: std::collections::HashSet<String> =
        discovered.iter().map(|m| m.asset.clone()).collect();
    if let Some(cached) = last_live {
        for m in cached {
            if m.expires_at_ms > now_ms
                && m.round_slot == active_slot
                && !seen_assets.contains(&m.asset)
            {
                discovered.push(m.clone());
            }
        }
    }
    discovered.sort_by(|a, b| a.asset.cmp(&b.asset));
    discovered
}

/// Live markets one family contributes to this tick's subscribe union.
///
/// `subscribe_tokens` is REPLACE: the union must include every family that
/// still has a live book, not only the families whose #548 signature changed
/// this tick. If `discovered` is empty or partial (transient Gamma miss on
/// some assets), carry forward still-live cached rows from the same slot so
/// already-discovered pairs are never evicted.
fn markets_for_subscribe_union(
    discovered: &[MarketDescriptor],
    last_live: Option<&[MarketDescriptor]>,
    now_ms: i64,
) -> Vec<MarketDescriptor> {
    merge_live_markets(discovered.to_vec(), last_live, now_ms)
}

/// Group still-live union rows into the per-venue token lists sent to
/// `subscribe_tokens`. Tokens are sorted and deduped so a stable set does
/// not flap the REST poller.
fn tokens_by_venue(all_markets: &[MarketDescriptor], now_ms: i64) -> HashMap<String, Vec<String>> {
    let mut by_venue: HashMap<String, Vec<String>> = HashMap::new();
    for m in all_markets {
        if m.expires_at_ms > now_ms {
            by_venue
                .entry(m.venue.clone())
                .or_default()
                .extend([m.up_token_id.clone(), m.down_token_id.clone()]);
        }
    }
    for tokens in by_venue.values_mut() {
        tokens.sort();
        tokens.dedup();
        tokens.retain(|t| !t.is_empty());
    }
    by_venue.retain(|_, tokens| !tokens.is_empty());
    by_venue
}

/// Rebuild the Gamma HTTP client once consecutive query failures reach this
/// threshold so a blackholed HTTP/2 or proxy socket is evicted immediately
/// instead of trapping round discovery until process restart.
const GAMMA_REBUILD_FAILURE_THRESHOLD: u32 = 3;

fn should_rebuild_gamma_client(consecutive_failures: u32) -> bool {
    consecutive_failures >= GAMMA_REBUILD_FAILURE_THRESHOLD
}

/// Order families so live-subscribed families (e.g. 5m) are always queried
/// before placeholder families (15m/1h/daily), preventing placeholder timeouts
/// from starving the active trading round.
fn order_families_live_first(families: &[i64], plan: &DataFamilyPlan) -> Vec<i64> {
    match plan {
        DataFamilyPlan::Active { live, .. } => {
            let mut ordered = Vec::with_capacity(families.len());
            for &f in families {
                if live.contains(&f) {
                    ordered.push(f);
                }
            }
            for &f in families {
                if !live.contains(&f) {
                    ordered.push(f);
                }
            }
            ordered
        }
        _ => families.to_vec(),
    }
}

/// Resolve the live asset list for this discovery tick from the host's
/// parameter-driven `discovery_assets` query. A host that answers (`Some`) is
/// authoritative even when the list is empty ("nothing selected" — SQL is the
/// single source); only a host that does not implement the query (`None`)
/// falls back to the boot-time `DiscoveryConfig::assets`.
/// Normalizes uppercase and deduplicates in order (zero hardcoded tickers).
fn resolve_active_assets(host_assets: Option<Vec<String>>, fallback: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let source: &[String] = match host_assets.as_deref() {
        Some(list) => list,
        None => fallback,
    };
    for raw in source {
        let upper = raw.trim().to_ascii_uppercase();
        if !upper.is_empty() && !out.iter().any(|existing| existing == &upper) {
            out.push(upper);
        }
    }
    out
}

/// Spawn the discovery loop. `assets` are e.g. ["BTC","ETH"]; `families` is
/// the declared round-family table in seconds (the plugin's
/// `supported_round_secs` — e.g. [300, 900, 3600, 86400]). Returns
/// immediately.
pub fn spawn(
    host: Arc<dyn MarketHost>,
    assets: Vec<String>,
    families: Vec<i64>,
    poll_sec: u64,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut client = match build_gamma_http() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("polymarket-extension: gamma http client init failed: {e}");
                return;
            }
        };
        let mut consecutive_gamma_failures: u32 = 0;
        if families.is_empty() {
            eprintln!("polymarket-extension: no declared round families; discovery disabled");
            return;
        }
        // Every family must be a declared label family — the slug builder's
        // own vocabulary. An unsupported entry is skipped with one line, not
        // a disabled loop: the declared table is validated by the anti-drift
        // test (plugin.rs), so this only fires on a genuine declaration bug.
        let families: Vec<i64> = families
            .into_iter()
            .filter(|f| {
                let ok = duration_label(*f).is_some();
                if !ok {
                    eprintln!("polymarket-extension: skipping unsupported round family {f}s");
                }
                ok
            })
            .collect();
        if families.is_empty() {
            eprintln!("polymarket-extension: no supported round families; discovery disabled");
            return;
        }

        // #548：每族最近一次实际喂入的 (slot, 批签名)。顶部逐 poll 重查 +
        // 这个闸替代了旧「slot == last_slot → continue」守卫（它曾让 #498
        // 轮内补查门永不可达）：同 slot 批未变跳过重喂；Gamma 补上架/换发
        // token 改变签名 → 重喂（engine 同 slot merge 按 token 去重，只增
        // 不炸）。#1165 L3：按族分键——各族自己的批各自判重。
        let mut last_fed: HashMap<i64, (i64, String)> = HashMap::new();
        // Last non-empty batch per family, for the subscribe union. The #548
        // skip-re-feed gate must not drop an unchanged family from this set:
        // `subscribe_tokens` is REPLACE, so a union built only from families
        // whose batch changed this tick evicts every unchanged family (15m
        // books freeze at a 5m rollover).
        let mut last_live: HashMap<i64, Vec<MarketDescriptor>> = HashMap::new();
        // #1165 项5（族分布直方图回归门禁）：每 poll 的族 × 资产发现计数，
        // 组成变化时打一条（限频：不变不刷屏）。这行日志是「全族覆盖没有
        // 随 boot 网格缩窄」的可 grep 证据——某个族连续缺席即回归。
        let mut last_mix: Vec<(i64, usize)> = Vec::new();
        // Kalshi-style once-per-process alarm: if a configured family yields
        // NO markets for an entire discovery cycle, warn loudly once so an
        // operator can tell "disabled on purpose / misconfigured" from "venue
        // has nothing listed" instead of silent empty books.
        let mut silent_family_warned: std::collections::HashSet<i64> =
            std::collections::HashSet::new();
        let mut last_placeholder_fetch_ms: HashMap<i64, i64> = HashMap::new();
        let mut last_window_end_ms: HashMap<i64, i64> = HashMap::new();
        let mut last_assets: Vec<String> = resolve_active_assets(None, &assets);
        let mut tick = tokio::time::interval(Duration::from_secs(poll_sec.max(3)));
        loop {
            tick.tick().await;
            let now = now_ms();
            let now_sec = now / 1000;
            let plan = host.data_family_plan("polymarket").await;
            if matches!(plan, DataFamilyPlan::Silent) {
                host.subscribe_tokens("polymarket", Vec::new()).await;
                continue;
            }
            let active_assets =
                resolve_active_assets(host.discovery_assets("polymarket").await, &assets);
            if active_assets != last_assets {
                eprintln!(
                    "polymarket-extension: discovery assets updated: [{}]",
                    active_assets.join(", ")
                );
                last_assets = active_assets.clone();
                silent_family_warned.clear();
            }
            if active_assets.is_empty() {
                host.subscribe_tokens("polymarket", Vec::new()).await;
                continue;
            }
            // The poll's family mix: (family, assets-found) per declared
            // family, logged on change (the item-5 regression gate).
            let mut mix: Vec<(i64, usize)> = Vec::new();
            // Every market discovered THIS tick across ALL families, kept so the
            // tick can end with a single per-venue UNION subscription instead of
            // each family's on_round_markets REPLACE-ing the feed's token slot
            // in turn (5 families × poll_sec = a family's book only refreshed
            // once per ~25s, which strategies read as a stalled price).
            let mut all_markets: Vec<MarketDescriptor> = Vec::new();
            let ordered_families = order_families_live_first(&families, &plan);
            let mut skip_placeholders_this_tick = false;

            for fam in &ordered_families {
                let label = duration_label(*fam).expect("families pre-filtered to declared labels");
                let slot = now_sec / fam;
                let is_live_family = match &plan {
                    DataFamilyPlan::Active { live, .. } => live.contains(fam),
                    _ => true,
                };
                let query_this_family = match &plan {
                    DataFamilyPlan::Unspecified => true,
                    DataFamilyPlan::Silent => false,
                    DataFamilyPlan::Active { live, .. } => {
                        if live.contains(fam) {
                            true
                        } else if skip_placeholders_this_tick {
                            false
                        } else {
                            let last = last_placeholder_fetch_ms.get(fam).copied().unwrap_or(0);
                            let due = last == 0 || now.saturating_sub(last) >= 300_000;
                            let end = last_window_end_ms.get(fam).copied().unwrap_or(0);
                            let rolled = end > 0 && now >= end;
                            due || rolled
                        }
                    }
                };
                if !query_this_family {
                    if let Some(cached) = last_live.get(fam) {
                        all_markets.extend(markets_for_subscribe_union(
                            &[],
                            Some(cached.as_slice()),
                            now,
                        ));
                    }
                    continue;
                }

                let mut markets: Vec<MarketDescriptor> = Vec::new();
                let gamma_url = crate::nex::resolve_endpoints().gamma_url;
                let mut join_set = tokio::task::JoinSet::new();
                for (idx, asset) in active_assets.iter().enumerate() {
                    let Some(slug) = slug_for(asset, *fam, now_sec) else {
                        continue;
                    };
                    let http = client.clone();
                    let url = gamma_url.clone();
                    let asset_owned = asset.clone();
                    join_set.spawn(async move {
                        let res = fetch_gamma_markets_by_slug(&http, &url, &slug).await;
                        (idx, asset_owned, slug, res)
                    });
                }
                let mut results = Vec::new();
                while let Some(joined) = join_set.join_next().await {
                    if let Ok(item) = joined {
                        results.push(item);
                    }
                }
                results.sort_by_key(|(idx, _, _, _)| *idx);

                let mut family_errors = 0u32;
                let mut family_ok = 0u32;
                for (_idx, asset, slug, res) in results {
                    let found = match res {
                        Ok(m) => {
                            family_ok += 1;
                            m
                        }
                        Err(e) => {
                            family_errors += 1;
                            eprintln!("polymarket-extension: gamma query failed for {slug}: {e}");
                            continue;
                        }
                    };
                    let Some(m) = found.into_iter().next() else {
                        continue;
                    };
                    if m.closed.unwrap_or(false) || !m.active.unwrap_or(false) {
                        continue;
                    }
                    let Some(condition_id) = m.condition_id.clone() else {
                        continue;
                    };
                    let system = m.position_system();
                    let outcomes = &m.outcomes;
                    let tokens = m.trading_ids();
                    let prices = m.parsed_outcome_prices();
                    if outcomes.len() < 2 || tokens.len() < 2 {
                        continue;
                    }
                    let up_idx = outcomes.iter().position(|o| {
                        let o = o.to_lowercase();
                        o == "up" || o == "yes"
                    });
                    let down_idx = outcomes.iter().position(|o| {
                        let o = o.to_lowercase();
                        o == "down" || o == "no"
                    });
                    let (Some(ui), Some(di)) = (up_idx, down_idx) else {
                        continue;
                    };

                    let end_ms = m.end_ms();
                    if end_ms <= now {
                        continue; // already expired
                    }
                    // Kalshi-style guard: a real round closes within one round
                    // length. Anything further out (strike ladders, stale
                    // events) must not hijack the round clock — the old code
                    // fed a far-future expiry into the scanner and the panel
                    // counted down years.
                    if end_ms - now > 2 * (*fam) * 1000 {
                        continue; // close time too far out for a round; skipping
                    }
                    let up_id = tokens[ui].clone();
                    let down_id = tokens[di].clone();
                    register_position_system(&up_id, system);
                    register_position_system(&down_id, system);
                    if system == PositionSystem::V2Position {
                        tracing::debug!(slug = %slug, up = %up_id, down = %down_id, "discovered V2 Position market");
                    }
                    markets.push(MarketDescriptor {
                        asset: asset.to_uppercase(),
                        condition_id,
                        question_id: m.question_id.unwrap_or_default(),
                        up_token_id: up_id,
                        down_token_id: down_id,
                        up_price: prices
                            .get(ui)
                            .copied()
                            .unwrap_or_else(|| rust_decimal::Decimal::new(5, 1)),
                        down_price: prices
                            .get(di)
                            .copied()
                            .unwrap_or_else(|| rust_decimal::Decimal::new(5, 1)),
                        expires_at_ms: end_ms,
                        round_slot: end_ms / 1000 / fam,
                        // The slug was built from this duration. The archive
                        // has to carry it or a replay cannot tell a 5m
                        // capture from a 15m one (both used to land as
                        // roundDurationSec 0).
                        round_duration_sec: *fam,
                        // #427: this plugin's own identity, declared as data.
                        venue: "polymarket".to_string(),
                        neg_risk: m.neg_risk.unwrap_or(true),
                        question: m.question.clone().unwrap_or_default(),
                    });
                }
                if family_errors == 0 && family_ok > 0 {
                    consecutive_gamma_failures = 0;
                } else if family_errors > 0 {
                    consecutive_gamma_failures =
                        consecutive_gamma_failures.saturating_add(family_errors);
                    if is_live_family {
                        skip_placeholders_this_tick = true;
                    }
                    if should_rebuild_gamma_client(consecutive_gamma_failures) {
                        crate::ws_book::trip_auto_circuit_breaker(now);
                        match build_gamma_http() {
                            Ok(fresh) => {
                                eprintln!(
                                    "polymarket-extension: rebuilding gamma http client after {consecutive_gamma_failures} consecutive query failures (evicting stale connection pool)"
                                );
                                client = fresh;
                                consecutive_gamma_failures = 0;
                            }
                            Err(e) => {
                                eprintln!(
                                    "polymarket-extension: failed to rebuild gamma http client: {e}"
                                );
                            }
                        }
                    }
                }
                // Preserve still-live assets from the same round slot when a
                // subset of concurrent Gamma queries times out, so partial
                // timeouts never shrink `last_live` or REPLACE-evict active
                // pairs from the orderbook poller and UI.
                let markets =
                    merge_live_markets(markets, last_live.get(fam).map(Vec::as_slice), now);
                mix.push((*fam, markets.len()));
                if markets.is_empty() {
                    // Kalshi-style once-per-process alarm: if a family yields
                    // nothing this poll and never has, surface it loudly so an
                    // operator can tell "misconfigured / venue has nothing" from
                    // silent empty books instead of discovering nothing forever
                    // with no log line (the 4h blind spot that hid for weeks).
                    if silent_family_warned.insert(*fam) {
                        eprintln!(
                            "polymarket-extension: discovery: family {label} ({fam}s) \
                             found NO markets this poll — if this persists the \
                             round's books will not be subscribed and the book \
                             will appear frozen. Check Gamma slug routing for \
                             assets {assets:?}.",
                            assets = active_assets
                                .iter()
                                .map(|a| a.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        );
                    }
                    continue; // retry next tick (market may not be live yet)
                }
                // Same shape as the kalshi gate — Gamma can publish the
                // round's asset markets at different instants, so keep polling
                // inside the slot until every configured asset has landed (or
                // only assets the slug builder itself rejects remain missing,
                // which is a configuration fact, not a late listing).
                let found: std::collections::HashSet<&str> =
                    markets.iter().map(|m| m.asset.as_str()).collect();
                let missing: Vec<&String> = active_assets
                    .iter()
                    .filter(|a| {
                        !found.contains(a.to_uppercase().as_str())
                            && slug_for(a, *fam, now_sec).is_some()
                    })
                    .collect();

                let signature = markets
                    .iter()
                    .map(|m| format!("{}:{}|{}", m.asset, m.up_token_id, m.down_token_id))
                    .collect::<Vec<_>>()
                    .join(",");
                // Always include this family's live batch in the tick union,
                // even when the engine re-feed is skipped below. The union is
                // the only input to `subscribe_tokens` (REPLACE).
                last_live.insert(*fam, markets.clone());
                if family_ok > 0 {
                    last_placeholder_fetch_ms.insert(*fam, now);
                }
                if let Some(end) = markets.iter().map(|m| m.expires_at_ms).max() {
                    last_window_end_ms.insert(*fam, end);
                }
                all_markets.extend(markets.iter().cloned());
                if last_fed
                    .get(fam)
                    .is_some_and(|&(s, ref sig)| s == slot && *sig == signature)
                {
                    continue;
                }

                let count = markets.len();
                let label_summary = markets
                    .iter()
                    .map(|m| m.asset.clone())
                    .collect::<Vec<_>>()
                    .join(",");

                // Registers the round with the engine. Subscription is the
                // per-venue union at the end of the tick, not this call.
                // One sub-batch PER FAMILY: the B2 soft-unload gate resolves a
                // batch's family from its own descriptors, so a mixed batch
                // would let one unloaded family drag the others down with it.
                let admitted = host.on_round_markets(markets).await;
                if !admitted {
                    // Soft-unload dropped the batch. Do not mark the slot
                    // as fed — the next poll must retry so a later
                    // round_duration.set can admit the still-open window
                    // without waiting for the next slot.
                    continue;
                }
                let note = if missing.is_empty() {
                    String::new()
                } else {
                    format!(
                        " [partial: {} still unlisted, re-polling within the slot]",
                        missing
                            .iter()
                            .map(|s| s.as_str())
                            .collect::<Vec<_>>()
                            .join(",")
                    )
                };
                eprintln!(
                    "polymarket-extension: discovered {label} round slot={slot} ({count} markets: {label_summary}){note}"
                );
                last_fed.insert(*fam, (slot, signature));
            }

            // #1165 项5：族分布直方图（回归门禁）。组成不变不打——5s poll
            // 不刷屏；变化（某族上线/掉线）即一条，grep
            // `family mix` 可直接判定全族覆盖是否随某次改动缩窄。
            if mix != last_mix {
                let hist = mix
                    .iter()
                    .map(|(f, n)| format!("{}={}", duration_label(*f).unwrap_or("?"), n))
                    .collect::<Vec<_>>()
                    .join(" ");
                eprintln!(
                    "polymarket-extension: family mix (assets found per declared family): {hist}"
                );
                last_mix = mix;
            }

            // End of this tick: subscribe the per-venue UNION of every family's
            // live tokens, exactly once. Each family's on_round_markets above
            // only registers the round and opens its family clock — it no
            // longer touches the feed. Without this union, multiple families'
            // per-family set_tokens(REPLACE) kept evicting each other's slot
            // and each family's book was re-polled only once per
            // poll_sec × family_count, which strategies read as a stalled
            // Polymarket price. One union set_tokens per tick lets the REST
            // feed re-poll every token every base cadence (1s).
            for (venue, tokens) in tokens_by_venue(&all_markets, now) {
                host.subscribe_tokens(&venue, tokens).await;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;

    fn mkt(asset: &str, dur: i64, expires_at_ms: i64, up: &str, down: &str) -> MarketDescriptor {
        MarketDescriptor {
            asset: asset.into(),
            condition_id: format!("{asset}-{dur}"),
            question_id: String::new(),
            up_token_id: up.into(),
            down_token_id: down.into(),
            up_price: Decimal::new(5, 1),
            down_price: Decimal::new(5, 1),
            expires_at_ms,
            round_slot: expires_at_ms / 1000 / dur,
            round_duration_sec: dur,
            venue: "polymarket".into(),
            neg_risk: true,
            question: String::new(),
        }
    }

    /// The live bug: at a 5m rollover the 15m batch is unchanged so the #548
    /// gate skips re-feeding the engine. The tick union must still carry the
    /// cached 15m tokens; otherwise REPLACE subscribe evicts them and the
    /// 15m price cards freeze (observed 2026-11-21 10:05 UTC+8).
    #[test]
    fn union_keeps_unchanged_15m_when_5m_rolls() {
        let now = 1_795_226_707_000; // 10:05:07 Asia/Shanghai, 5m just rolled
        let m15 = mkt("BTC", 900, 1_795_227_300_000, "btc15-up", "btc15-down");
        let m5_new = mkt("BTC", 300, 1_795_226_999_000, "btc5-up", "btc5-down");
        // 15m was skipped this tick (same slot + signature) — empty discovered,
        // last_live still holds the open 15m book.
        let from_15m = markets_for_subscribe_union(&[], Some(std::slice::from_ref(&m15)), now);
        let from_5m = markets_for_subscribe_union(std::slice::from_ref(&m5_new), None, now);
        let mut all = from_15m;
        all.extend(from_5m);
        let tokens = tokens_by_venue(&all, now);
        let poly = tokens.get("polymarket").expect("polymarket venue");
        assert!(
            poly.iter().any(|t| t == "btc15-up"),
            "15m up evicted: {poly:?}"
        );
        assert!(
            poly.iter().any(|t| t == "btc15-down"),
            "15m down evicted: {poly:?}"
        );
        assert!(
            poly.iter().any(|t| t == "btc5-up"),
            "new 5m missing: {poly:?}"
        );
        assert_eq!(poly.len(), 4);
    }

    #[test]
    fn union_drops_expired_cached_family() {
        let now = 1_795_226_707_000;
        let expired = mkt("BTC", 300, 1_795_226_700_000, "old5-up", "old5-down");
        let kept = markets_for_subscribe_union(&[], Some(&[expired]), now);
        assert!(
            kept.is_empty(),
            "expired 5m tokens must leave the union: {kept:?}"
        );
        assert!(tokens_by_venue(&kept, now).is_empty());
    }

    #[test]
    fn union_uses_cache_when_this_tick_discovers_nothing() {
        let now = 1_795_226_400_000;
        let live = mkt("ETH", 900, 1_795_227_300_000, "eth15-up", "eth15-down");
        let kept = markets_for_subscribe_union(&[], Some(std::slice::from_ref(&live)), now);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].up_token_id, "eth15-up");
    }

    #[test]
    fn discovered_batch_replaces_cache_for_that_family() {
        let now = 1_795_226_707_000;
        let old5 = mkt("BTC", 300, 1_795_226_700_000, "old5-up", "old5-down");
        let new5 = mkt("BTC", 300, 1_795_226_999_000, "new5-up", "new5-down");
        // A non-empty discovery wins over the cache (the new 5m slot).
        let kept = markets_for_subscribe_union(
            std::slice::from_ref(&new5),
            Some(std::slice::from_ref(&old5)),
            now,
        );
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].up_token_id, "new5-up");
        let tokens = tokens_by_venue(&kept, now);
        let poly = tokens.get("polymarket").expect("polymarket venue");
        assert_eq!(poly, &vec!["new5-down".to_string(), "new5-up".to_string()]);
    }

    #[test]
    fn gamma_client_rebuilds_at_failure_threshold() {
        assert!(!should_rebuild_gamma_client(0));
        assert!(!should_rebuild_gamma_client(2));
        assert!(should_rebuild_gamma_client(3));
        assert!(should_rebuild_gamma_client(10));
    }

    #[test]
    fn live_families_are_queried_before_placeholders() {
        let plan = DataFamilyPlan::Active {
            live: vec![300],
            placeholder: vec![900, 3600, 86400],
        };
        let ordered = order_families_live_first(&[900, 3600, 300, 86400], &plan);
        assert_eq!(ordered, vec![300, 900, 3600, 86400]);
    }

    #[test]
    fn partial_discovery_retains_still_live_missing_assets_in_same_slot() {
        let now = 1_796_797_850_000;
        let exp = 1_796_798_100_000;
        let cached = vec![
            mkt("BTC", 300, exp, "btc-up", "btc-down"),
            mkt("ETH", 300, exp, "eth-up", "eth-down"),
            mkt("SOL", 300, exp, "sol-up", "sol-down"),
            mkt("XRP", 300, exp, "xrp-up", "xrp-down"),
        ];
        // Only BTC answered Gamma before timeout; ETH/SOL/XRP timed out.
        let discovered = vec![mkt("BTC", 300, exp, "btc-up", "btc-down")];
        let merged = merge_live_markets(discovered, Some(&cached), now);
        let assets: Vec<&str> = merged.iter().map(|m| m.asset.as_str()).collect();
        assert_eq!(assets, vec!["BTC", "ETH", "SOL", "XRP"]);
    }

    #[test]
    fn rollover_drops_previous_slot_even_if_not_yet_expired() {
        let now = 1_796_798_099_000;
        let old_exp = 1_796_798_100_000;
        let new_exp = 1_796_798_400_000;
        let cached = vec![
            mkt("BTC", 300, old_exp, "old-btc-up", "old-btc-down"),
            mkt("ETH", 300, old_exp, "old-eth-up", "old-eth-down"),
        ];
        let discovered = vec![mkt("BTC", 300, new_exp, "new-btc-up", "new-btc-down")];
        let merged = merge_live_markets(discovered, Some(&cached), now);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].asset, "BTC");
        assert_eq!(merged[0].up_token_id, "new-btc-up");
    }

    #[test]
    fn resolve_active_assets_prefers_host_and_falls_back_cleanly() {
        let fallback = vec!["btc".to_string(), "eth".to_string()];
        assert_eq!(resolve_active_assets(None, &fallback), vec!["BTC", "ETH"]);
        assert!(resolve_active_assets(Some(Vec::new()), &fallback).is_empty());
        assert_eq!(
            resolve_active_assets(
                Some(vec!["sol".into(), "XRP".into(), "SOL".into(), " ".into()]),
                &fallback
            ),
            vec!["SOL", "XRP"]
        );
    }
}
