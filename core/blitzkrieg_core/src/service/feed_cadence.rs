//! Feed poll urgency: how fresh the host needs a polled venue's books.
//!
//! A REST-polled feed costs bandwidth on every poll, but a fast poll only
//! pays off where a decision can still change. The kernel publishes one
//! [`PollUrgency`] per feed on each maintenance pass:
//!
//! * **Critical**: a taker leg is in flight, or a live round ends within
//!   [`CRITICAL_WINDOW_MS`].
//! * **Active**: orders, positions, unresolved submits, pending strategy exits
//!   or standing candidates are held, or a live round ends within
//!   [`ACTIVE_WINDOW_MS`], or the round clock is unknown.
//! * **Relaxed**: none of the above.
//!
//! The feed maps the tiers onto its own cadence and deduplicates repeats, so
//! publishing on every pass costs a comparison, not a message.

use crate::service::Core;
use blitzkrieg_market_api::PollUrgency;

/// A live round this close to its end polls at the fastest cadence.
pub const CRITICAL_WINDOW_MS: i64 = 30_000;
/// A live round this close to its end polls at the configured cadence.
/// Covers the full 5m active entry window (`<= 240s` left) so live books
/// do not stall at 1,000ms `Relaxed` cadence while spot streams in 20ms.
pub const ACTIVE_WINDOW_MS: i64 = 240_000;

/// The tier for the kernel's state. `nearest_end_in_ms` is the time until
/// the soonest live round of the feed's venue ends; `None` (no live round
/// known) keeps the configured cadence rather than guessing.
pub(crate) fn poll_urgency(
    taker_in_flight: bool,
    holding: bool,
    nearest_end_in_ms: Option<i64>,
) -> PollUrgency {
    if taker_in_flight {
        return PollUrgency::Critical;
    }
    match nearest_end_in_ms {
        Some(left) if left <= CRITICAL_WINDOW_MS => PollUrgency::Critical,
        Some(left) if left <= ACTIVE_WINDOW_MS => PollUrgency::Active,
        None => PollUrgency::Active,
        Some(_) if holding => PollUrgency::Active,
        Some(_) => PollUrgency::Relaxed,
    }
}

impl Core {
    /// Anything held that a fresh book can act on.
    fn feed_holding(&self) -> bool {
        !self.strategy_exits.is_empty()
            || self.ome.pending_unknown_count() > 0
            || !self.ome.live_orders().is_empty()
            || !self.positions.open_positions().is_empty()
            || self.has_standing_candidates()
    }

    /// Time until the soonest unexpired live-family round of `venue` ends.
    fn nearest_live_round_end_in_ms(&self, venue: &str, now_ms: i64) -> Option<i64> {
        let engine = self.engine.as_ref()?;
        let fallback = self.config.preferred_round_duration_for_venue(venue);
        let plane = self.family_feed();
        let mut best: Option<i64> = None;
        for m in engine.scanner().markets() {
            if m.expires_at_ms <= now_ms || !(m.venue.is_empty() || m.venue == venue) {
                continue;
            }
            let dur = crate::engine::row_family_duration(m.round_duration_sec, fallback);
            if !plane.live_durations_for(venue).any(|d| d == dur) {
                continue;
            }
            let left = m.expires_at_ms - now_ms;
            best = Some(best.map_or(left, |b| b.min(left)));
        }
        best
    }

    /// The urgency for one feed, from the kernel's current state.
    pub fn feed_poll_urgency(&self, venue: &str, now_ms: i64) -> PollUrgency {
        poll_urgency(
            !self.inflight_takers.is_empty(),
            self.feed_holding(),
            self.nearest_live_round_end_in_ms(venue, now_ms),
        )
    }

    /// Unique open-position token IDs belonging to `venue`, sorted for
    /// deterministic change detection on on-demand WebSocket feeds.
    pub fn feed_priority_tokens(&self, venue: &str) -> Vec<String> {
        let mut tokens: Vec<String> = self
            .positions
            .open_positions()
            .iter()
            .filter(|pos| {
                pos.shares > rust_decimal::Decimal::ZERO
                    && !pos.token_id.is_empty()
                    && (pos.venue == venue || (pos.venue.is_empty() && venue == "polymarket"))
            })
            .map(|pos| pos.token_id.clone())
            .collect();
        tokens.sort();
        tokens.dedup();
        tokens
    }

    /// Publish every feed's urgency and priority open-position tokens.
    /// Synchronous and cheap: each feed deduplicates an unchanged value.
    pub fn publish_feed_poll_urgency(&self, now_ms: i64) {
        for (venue, feed) in &self.feeds {
            feed.set_poll_urgency(self.feed_poll_urgency(venue, now_ms));
            feed.set_priority_tokens(self.feed_priority_tokens(venue));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_taker_in_flight_is_critical_whatever_the_clock() {
        assert_eq!(
            poll_urgency(true, false, Some(290_000)),
            PollUrgency::Critical
        );
        assert_eq!(poll_urgency(true, false, None), PollUrgency::Critical);
    }

    #[test]
    fn the_round_clock_sets_the_tier_when_nothing_is_held() {
        assert_eq!(
            poll_urgency(false, false, Some(290_000)),
            PollUrgency::Relaxed
        );
        assert_eq!(
            poll_urgency(false, false, Some(240_001)),
            PollUrgency::Relaxed
        );
        assert_eq!(
            poll_urgency(false, false, Some(240_000)),
            PollUrgency::Active
        );
        assert_eq!(
            poll_urgency(false, false, Some(30_001)),
            PollUrgency::Active
        );
        assert_eq!(
            poll_urgency(false, false, Some(30_000)),
            PollUrgency::Critical
        );
        assert_eq!(poll_urgency(false, false, Some(1)), PollUrgency::Critical);
    }

    #[test]
    fn holding_anything_keeps_the_configured_cadence() {
        assert_eq!(
            poll_urgency(false, true, Some(290_000)),
            PollUrgency::Active
        );
        assert_eq!(
            poll_urgency(false, true, Some(10_000)),
            PollUrgency::Critical
        );
    }

    #[test]
    fn an_unknown_round_clock_never_slows_the_feed() {
        assert_eq!(poll_urgency(false, false, None), PollUrgency::Active);
    }

    #[test]
    fn a_core_without_markets_publishes_the_configured_cadence() {
        let core = Core::new(crate::service::CoreConfig::default());
        assert_eq!(
            core.feed_poll_urgency("polymarket", 1_000),
            PollUrgency::Active
        );
        assert!(core.feed_priority_tokens("polymarket").is_empty());
    }

    #[test]
    fn feed_priority_tokens_filters_by_venue_and_deduplicates_sorted() {
        let mut core = Core::new(crate::service::CoreConfig::default());
        let open_with_fill =
            |c: &mut Core, tok: &str, venue: &str, shares: rust_decimal::Decimal| {
                let pos = c.positions.open(
                    crate::position::OpenParams {
                        strategy: "test_strat".into(),
                        asset: "ETH".into(),
                        direction: crate::model::SignalDirection::Up,
                        token_id: tok.into(),
                        condition_id: format!("cond_{tok}_{venue}"),
                        entry_price: rust_decimal_macros::dec!(0.75),
                        expires_at_ms: 300_000,
                        was_maker: true,
                        target_exit_price: None,
                        account_id: crate::model::default_account_id(),
                        venue: venue.into(),
                        partner_token_id: String::new(),
                        round_duration_sec: 300,
                        round_slot: 1,
                    },
                    1_000,
                );
                if shares > rust_decimal::Decimal::ZERO {
                    c.positions
                        .apply_entry_fill(
                            &pos.id,
                            shares,
                            rust_decimal_macros::dec!(0.75),
                            rust_decimal::Decimal::ZERO,
                            crate::model::OrderRole::Maker,
                        )
                        .unwrap();
                }
            };

        open_with_fill(
            &mut core,
            "tok_b",
            "polymarket",
            rust_decimal_macros::dec!(10),
        );
        open_with_fill(&mut core, "tok_a", "", rust_decimal_macros::dec!(5));
        open_with_fill(
            &mut core,
            "tok_b",
            "polymarket",
            rust_decimal_macros::dec!(4),
        );
        open_with_fill(
            &mut core,
            "tok_zero",
            "polymarket",
            rust_decimal::Decimal::ZERO,
        );
        open_with_fill(
            &mut core,
            "tok_kalshi",
            "kalshi",
            rust_decimal_macros::dec!(8),
        );

        assert_eq!(
            core.feed_priority_tokens("polymarket"),
            vec!["tok_a".to_string(), "tok_b".to_string()]
        );
        assert_eq!(
            core.feed_priority_tokens("kalshi"),
            vec!["tok_kalshi".to_string()]
        );
        assert!(core.feed_priority_tokens("predictfun").is_empty());
    }
}
