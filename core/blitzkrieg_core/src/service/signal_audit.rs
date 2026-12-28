//! Bounded, episode-deduplicated signal & rejection audit ring for live/VPS
//! troubleshooting (`engine.signal_log` / `GET /api/signal-log-export`).
//!
//! Captures every concrete signal decision across the full pipeline — including
//! silent pre-submission skips (small-equity `< 5` shares, tiered quant sizing
//! below Polymarket's venue floor, policy skips, account gates, risk bulkhead,
//! arbitration, strategy limits, admission gates, venue rejections, and
//! admitted placements) — without ever storing credentials or overflowing RAM.

use rust_decimal::Decimal;
use serde::Serialize;
use std::collections::{BTreeMap, VecDeque};

/// Maximum buffered events retained in memory (~2000 coalesced episodes).
pub const DEFAULT_SIGNAL_AUDIT_CAPACITY: usize = 2_000;
/// Default export limit returned by `engine.signal_log`.
pub const SIGNAL_LOG_DEFAULT_LIMIT: usize = 1_000;
/// Hard upper bound for `engine.signal_log` limit parameter.
pub const SIGNAL_LOG_MAX_LIMIT: usize = 2_000;
/// Episode coalescing window (ms): identical non-admitted `(account, strategy,
/// token, stage, cause)` hits within this window increment `repeat_count` on
/// the latest matching record instead of flooding the ring every tick.
const DEDUP_WINDOW_MS: i64 = 5_000;
/// Maximum tail records scanned during O(1) episode coalescing.
const DEDUP_SCAN_DEPTH: usize = 32;

/// One structured signal or rejection diagnostic event (credential-free).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SignalAuditEvent {
    pub ts_ms: i64,
    pub account_id: String,
    pub strategy: String,
    pub asset: String,
    pub direction: String,
    pub token_id: String,
    pub mode: String,
    pub stage: String,
    pub outcome: String,
    pub cause: String,
    pub detail: String,
    pub price: Decimal,
    pub requested_size: Decimal,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub final_size: Option<Decimal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_left_sec: Option<i64>,
    pub repeat_count: u64,
}

/// Summary aggregates for an exported slice of [`SignalAuditEvent`]s.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SignalAuditSummary {
    pub total_recorded: u64,
    pub total_coalesced: u64,
    pub buffered_count: usize,
    pub matched_count: usize,
    pub returned_count: usize,
    pub truncated: bool,
    pub by_stage: BTreeMap<String, u64>,
    pub by_outcome: BTreeMap<String, u64>,
    pub by_cause: BTreeMap<String, u64>,
    pub by_strategy: BTreeMap<String, u64>,
}

/// Bounded ring buffer of concrete signal & rejection decisions.
#[derive(Debug, Clone)]
pub struct SignalAuditRing {
    capacity: usize,
    total_recorded: u64,
    total_coalesced: u64,
    entries: VecDeque<SignalAuditEvent>,
}

impl Default for SignalAuditRing {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_SIGNAL_AUDIT_CAPACITY)
    }
}

impl SignalAuditRing {
    pub fn with_capacity(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            total_recorded: 0,
            total_coalesced: 0,
            entries: VecDeque::with_capacity(cap.min(256)),
        }
    }

    /// Record one signal or rejection event, coalescing identical non-admitted
    /// rejections within [`DEDUP_WINDOW_MS`] so a stuck gate cannot evict
    /// earlier distinct events.
    pub fn record(&mut self, mut event: SignalAuditEvent) {
        if event.repeat_count == 0 {
            event.repeat_count = 1;
        }
        self.total_recorded = self.total_recorded.saturating_add(1);

        if event.outcome != "admitted" {
            for existing in self.entries.iter_mut().rev().take(DEDUP_SCAN_DEPTH) {
                if event.ts_ms.saturating_sub(existing.ts_ms) > DEDUP_WINDOW_MS {
                    break;
                }
                if existing.account_id == event.account_id
                    && existing.strategy == event.strategy
                    && existing.token_id == event.token_id
                    && existing.stage == event.stage
                    && existing.outcome == event.outcome
                    && existing.cause == event.cause
                {
                    existing.repeat_count =
                        existing.repeat_count.saturating_add(event.repeat_count);
                    existing.ts_ms = event.ts_ms;
                    existing.price = event.price;
                    existing.requested_size = event.requested_size;
                    existing.final_size = event.final_size;
                    existing.time_left_sec = event.time_left_sec;
                    existing.detail = event.detail;
                    self.total_coalesced = self.total_coalesced.saturating_add(1);
                    return;
                }
            }
        }

        if self.entries.len() >= self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back(event);
    }

    #[cfg(test)]
    pub fn buffered_len(&self) -> usize {
        self.entries.len()
    }

    /// Filter and return the latest `limit` matching events (oldest-to-newest
    /// chronological order) together with weighted stage/outcome/cause/strategy
    /// summaries.
    pub fn export_filtered(
        &self,
        account_id: Option<&str>,
        strategy: Option<&str>,
        outcome: Option<&str>,
        limit: usize,
    ) -> (SignalAuditSummary, Vec<SignalAuditEvent>) {
        let cap = limit.clamp(1, SIGNAL_LOG_MAX_LIMIT);
        let acct_filter = account_id.map(str::trim).filter(|s| !s.is_empty());
        let strat_filter = strategy.map(str::trim).filter(|s| !s.is_empty());
        let out_filter = outcome.map(str::trim).filter(|s| !s.is_empty());

        let mut matched: Vec<&SignalAuditEvent> = Vec::new();
        let mut by_stage: BTreeMap<String, u64> = BTreeMap::new();
        let mut by_outcome: BTreeMap<String, u64> = BTreeMap::new();
        let mut by_cause: BTreeMap<String, u64> = BTreeMap::new();
        let mut by_strategy: BTreeMap<String, u64> = BTreeMap::new();

        for ev in &self.entries {
            if let Some(a) = acct_filter
                && ev.account_id != a
            {
                continue;
            }
            if let Some(s) = strat_filter
                && ev.strategy != s
            {
                continue;
            }
            if let Some(o) = out_filter
                && ev.outcome != o
            {
                continue;
            }
            let weight = ev.repeat_count.max(1);
            *by_stage.entry(ev.stage.clone()).or_default() += weight;
            *by_outcome.entry(ev.outcome.clone()).or_default() += weight;
            *by_cause.entry(ev.cause.clone()).or_default() += weight;
            *by_strategy.entry(ev.strategy.clone()).or_default() += weight;
            matched.push(ev);
        }

        let matched_count = matched.len();
        let truncated = matched_count > cap;
        let start = matched_count.saturating_sub(cap);
        let events: Vec<SignalAuditEvent> = matched[start..].iter().map(|e| (*e).clone()).collect();
        let returned_count = events.len();

        let summary = SignalAuditSummary {
            total_recorded: self.total_recorded,
            total_coalesced: self.total_coalesced,
            buffered_count: self.entries.len(),
            matched_count,
            returned_count,
            truncated,
            by_stage,
            by_outcome,
            by_cause,
            by_strategy,
        };
        (summary, events)
    }
}

impl crate::service::Core {
    /// Record one structured signal or rejection event from an [`OrderRequest`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_signal_audit_req(
        &mut self,
        req: &crate::model::OrderRequest,
        stage: &str,
        outcome: &str,
        cause: impl Into<String>,
        detail: impl Into<String>,
        final_size: Option<Decimal>,
        time_left_sec: Option<i64>,
        now_ms: i64,
    ) {
        let mode = match req.mode {
            crate::model::FillPolicy::Maker => "maker",
            crate::model::FillPolicy::Taker => "taker",
            crate::model::FillPolicy::MakerThenTaker => "maker_then_taker",
        };
        self.signal_audit.record(SignalAuditEvent {
            ts_ms: now_ms,
            account_id: req.account_id.to_string(),
            strategy: req.strategy.clone(),
            asset: req.asset.clone(),
            direction: req.direction.clone(),
            token_id: req.token_id.clone(),
            mode: mode.to_string(),
            stage: stage.to_string(),
            outcome: outcome.to_string(),
            cause: cause.into(),
            detail: detail.into(),
            price: req.price,
            requested_size: req.size,
            final_size,
            time_left_sec,
            repeat_count: 1,
        });
    }

    /// Build the read-only, credential-free signal & rejection diagnostic export
    /// bundle served by `engine.signal_log` and `GET /api/signal-log-export`.
    pub fn signal_log_export(
        &self,
        account_id: Option<&str>,
        strategy: Option<&str>,
        outcome: Option<&str>,
        limit: usize,
        now_ms: i64,
    ) -> serde_json::Value {
        let acct = account_id.map(str::trim).filter(|s| !s.is_empty());
        let diag_account = acct.unwrap_or_else(|| self.accounts.display_id());
        let (summary, events) = self
            .signal_audit
            .export_filtered(acct, strategy, outcome, limit);
        let stats = self.engine_stats();
        let strategy_stats = match acct {
            Some(a) => self.strategy_stats_for_account(a),
            None => self.strategy_stats(),
        };
        let mode = format!("{:?}", self.mode()).to_ascii_lowercase();
        let recent_place_rejections = self.rejection_log.recent(200, acct);
        serde_json::json!({
            "version": crate::schema::PROTOCOL_VERSION,
            "schema": "blitzkrieg.signal_log.v1",
            "exportedAtMs": now_ms,
            "mode": mode,
            "accountId": diag_account,
            "diagnostics": self.diagnostics_view(diag_account, now_ms),
            "funnel": stats.get("funnel").cloned().unwrap_or(serde_json::Value::Null),
            "lastError": stats.get("lastError").cloned().unwrap_or(serde_json::Value::Null),
            "strategyStats": strategy_stats,
            "summary": summary,
            "events": events,
            "recentPlaceRejections": recent_place_rejections,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn sample_event(ts_ms: i64, stage: &str, outcome: &str, cause: &str) -> SignalAuditEvent {
        SignalAuditEvent {
            ts_ms,
            account_id: "default".into(),
            strategy: "btc_vol_breakout_5m_taker".into(),
            asset: "BTC".into(),
            direction: "up".into(),
            token_id: "tok-1".into(),
            mode: "taker".into(),
            stage: stage.into(),
            outcome: outcome.into(),
            cause: cause.into(),
            detail: format!("detail@{ts_ms}"),
            price: dec!(0.88),
            requested_size: dec!(6),
            final_size: None,
            time_left_sec: Some(120),
            repeat_count: 1,
        }
    }

    #[test]
    fn coalesces_repeated_rejections_within_window_and_preserves_admitted_events() {
        let mut ring = SignalAuditRing::with_capacity(16);
        ring.record(sample_event(
            1_000,
            "engine_sizing",
            "skipped",
            "sizing.equity_below_venue_floor",
        ));
        ring.record(sample_event(
            2_500,
            "engine_sizing",
            "skipped",
            "sizing.equity_below_venue_floor",
        ));
        ring.record(sample_event(3_000, "placed", "admitted", "order.placed"));
        ring.record(sample_event(3_500, "placed", "admitted", "order.placed"));
        // Past 5s window -> starts a new episode entry.
        ring.record(sample_event(
            8_000,
            "engine_sizing",
            "skipped",
            "sizing.equity_below_venue_floor",
        ));

        let (summary, events) = ring.export_filtered(Some("default"), None, None, 100);
        assert_eq!(summary.total_recorded, 5);
        assert_eq!(summary.total_coalesced, 1);
        assert_eq!(events.len(), 4);
        assert_eq!(events[0].repeat_count, 2);
        assert_eq!(events[0].ts_ms, 2_500);
        assert_eq!(events[1].outcome, "admitted");
        assert_eq!(events[2].outcome, "admitted");
        assert_eq!(events[3].repeat_count, 1);
        assert_eq!(
            summary.by_cause.get("sizing.equity_below_venue_floor"),
            Some(&3)
        );
        assert_eq!(summary.by_outcome.get("admitted"), Some(&2));
    }

    #[test]
    fn respects_ring_capacity_and_export_filters() {
        let mut ring = SignalAuditRing::with_capacity(3);
        for i in 0..5 {
            let mut ev = sample_event(
                i * 10_000,
                "place_gate",
                "rejected",
                if i % 2 == 0 {
                    "risk.max_notional"
                } else {
                    "venue.rejected"
                },
            );
            ev.account_id = if i % 2 == 0 {
                "default".into()
            } else {
                "acct2".into()
            };
            ring.record(ev);
        }
        assert_eq!(ring.buffered_len(), 3);
        let (summary, events) = ring.export_filtered(Some("default"), None, Some("rejected"), 10);
        assert_eq!(summary.matched_count, 2);
        assert_eq!(events.len(), 2);
        assert!(events.iter().all(|e| e.account_id == "default"));
    }

    #[test]
    fn core_signal_log_export_captures_quant_sizing_skip_and_bundle_metadata() {
        use crate::model::{FillPolicy, Mode, OrderRequest, Side, default_account_id};
        use crate::service::{Core, CoreConfig};

        let mut core = Core::new(CoreConfig {
            mode: Mode::Live,
            trade_log_path: None,
            order_log_path: None,
            position_log_path: None,
            ..Default::default()
        });
        core.accounts.seed_all(dec!(20));
        core.spot_panic_guard.set_auto_route(true);

        let now_ms = 1_700_000_200_000_i64;
        let slot = (now_ms / 300_000) * 300;
        // Engage an active correlation risk throttle in LIVE mode so the
        // below-floor skip path fires legitimately under the loss-only policy.
        core.positions.restore_open(
            vec![crate::position::OpenPosition {
                id: "pos-btc-corr".into(),
                strategy: "btc_vol_breakout_5m_taker".into(),
                asset: "BTC".into(),
                direction: crate::model::SignalDirection::Up,
                token_id: "tok-btc-open".into(),
                condition_id: "cond-btc-open".into(),
                entry_price: dec!(0.50),
                price_state: crate::price_state::PriceState::observed_bid(dec!(0.50), 0),
                shares: dec!(5),
                cost_usd: dec!(2.50),
                was_maker_entry: false,
                entry_fee_pct: Decimal::ZERO,
                entry_role: crate::model::OrderRole::Taker,
                exit_role: crate::model::OrderRole::Taker,
                target_exit_price: None,
                entered_at_ms: now_ms - 5_000,
                expires_at_ms: now_ms + 240_000,
                account_id: default_account_id(),
                venue: "polymarket".into(),
                partner_token_id: String::new(),
                last_book_ts: 0,
                round_duration_sec: 300,
                round_slot: slot,
                state: crate::exit_policy::ExitState::new(dec!(0.50), 0),
                flows: crate::position::CashFlows::default(),
                entry_thesis: None,
            }],
            None,
        );
        let mut req = OrderRequest {
            strategy: "elevated_vol_breakout_maker".into(),
            asset: "ETH".into(),
            direction: "up".into(),
            token_id: "tok-eth-small".into(),
            condition_id: "cond-eth-small".into(),
            side: Side::Buy,
            price: dec!(0.48),
            size: dec!(6),
            mode: FillPolicy::Maker,
            internal_key: "live-small-skip".into(),
            round_slot: slot,
            account_id: default_account_id(),
        };
        assert!(!core.apply_tiered_quant_sizing(
            &mut req,
            "elevated_vol_breakout_maker",
            100,
            true,
            now_ms
        ));

        let exported = core.signal_log_export(Some("default"), None, None, 100, now_ms + 1_000);
        assert_eq!(exported["schema"], "blitzkrieg.signal_log.v1");
        assert_eq!(exported["mode"], "live");
        assert_eq!(exported["accountId"], "default");
        assert!(exported["diagnostics"].is_object());
        assert_eq!(exported["summary"]["returnedCount"], 1);
        let ev = &exported["events"][0];
        assert_eq!(ev["stage"], "quant_sizing");
        assert_eq!(ev["outcome"], "skipped");
        assert_eq!(ev["cause"], "sizing.tiered_quant_below_venue_floor");
        let detail = ev["detail"].as_str().unwrap_or("");
        assert!(detail.contains("venue_floor=5"), "detail={detail}");
        assert!(detail.contains("turbulence="), "detail={detail}");
        assert!(detail.contains("early="), "detail={detail}");
    }
}
