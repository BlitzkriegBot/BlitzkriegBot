//! Live maintenance wake: when the server's housekeeping loop may sleep past
//! its `tick_ms` cadence.
//!
//! The live loop used to run `tick` + `engine_evaluate` every `tick_ms`
//! (10 ms) forever, taking the trading lock twice per pass even with nothing
//! to maintain. Fresh market data already wakes evaluation through
//! `eval_notify`; the timer only has to cover the clock-driven gates. While
//! the kernel holds anything a fast maintenance pass acts on (live orders,
//! open positions, buffered fills, in-flight taker legs, unconsumed strategy
//! exits, standing candidates) the cadence stays exactly `tick_ms`. Only a
//! QUIET kernel sleeps until its earliest clock deadline, capped at
//! [`QUIET_WAKE_CAP_MS`].
//!
//! Counter note: `stats.evaluations` counts loop passes, so a quiet kernel
//! reports fewer of them than the fixed 10 ms grid did; nothing decides on it.

use crate::position::{DAY_MS, utc_day_index};
use crate::service::Core;

/// The longest a quiet kernel sleeps between maintenance passes. Bounds the
/// delay of anything that turns the kernel busy without waking the loop (an
/// IPC-placed order, a fill that opens a position while no data arrives).
pub const QUIET_WAKE_CAP_MS: i64 = 250;

impl Core {
    /// True when no state a `tick_ms` maintenance pass acts on is held, and
    /// the evaluation gate can tell real work from a quiet cycle by itself.
    pub fn live_maintenance_quiet(&self) -> bool {
        !self.replay_sched()
            && (self.engine.is_none()
                || (self.live_event_eval_engaged() && !self.fast_path.live_force_eval))
            && self.inflight_takers.is_empty()
            && self.strategy_exits.is_empty()
            && self.ome.pending_unknown_count() == 0
            && self.ome.live_orders().is_empty()
            && self.positions.open_positions().is_empty()
            && !self.has_standing_candidates()
    }

    /// The instant the next live maintenance pass is due. `None` = keep the
    /// plain `tick_ms` cadence (busy kernel, or replay). `Some(t)`: the
    /// earliest clock deadline any quiet-time gate fires at — the next unix
    /// second (kline preview, archive flush, round-clock evaluation), the
    /// book-freshness edge, breaker resume, the accounting audit, the UTC
    /// day roll, settlement clocks, cooldowns and account-gate expiries —
    /// never later than `now_ms + QUIET_WAKE_CAP_MS`.
    pub fn next_live_maintenance_ms(&self, now_ms: i64) -> Option<i64> {
        if !self.live_maintenance_quiet() {
            return None;
        }
        let mut best = now_ms.saturating_add(QUIET_WAKE_CAP_MS);
        let mut consider = |t: i64| {
            if t > now_ms && t < best {
                best = t;
            }
        };
        // The evaluation gate sees a new second at the first ms past it.
        consider(now_ms.div_euclid(1000).saturating_add(1) * 1000 + 1);
        consider(self.fast_path.live_next_stale_ms);
        consider(self.breaker.next_resume_ms());
        if self.config.audit_interval_sec > 0 {
            consider(
                self.audit
                    .last_at_ms
                    .saturating_add(self.config.audit_interval_sec * 1000),
            );
        }
        consider((utc_day_index(now_ms) + 1) * DAY_MS);
        consider(self.settlement.next_query_deadline_ms());
        consider(self.settlement.next_redemption_ms());
        consider(self.settlement.next_merge_ms());
        for cd in self.place_cooldowns.values() {
            consider(cd.next_ok_ms);
        }
        for until in self.policy_cooldowns.values() {
            consider(*until);
        }
        for gate in self.account_gates.values() {
            if let Some(t) = gate.expires_at_ms {
                consider(t);
            }
        }
        Some(best)
    }
}

/// How long the loop sleeps after a maintenance pass at `now_ms`: the plain
/// cadence for a busy kernel, else until the quiet wake (at least 1 ms so the
/// loop never spins, never past the cap).
pub fn maintenance_delay_ms(tick_ms: u64, now_ms: i64, wake: Option<i64>) -> u64 {
    match wake {
        None => tick_ms,
        Some(t) => t.saturating_sub(now_ms).clamp(1, QUIET_WAKE_CAP_MS) as u64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::CoreConfig;

    #[test]
    fn busy_kernel_keeps_the_tick_cadence_quiet_one_sleeps_to_its_deadline() {
        assert_eq!(maintenance_delay_ms(10, 5_000, None), 10);
        assert_eq!(maintenance_delay_ms(10, 5_000, Some(5_400)), 250);
        assert_eq!(maintenance_delay_ms(10, 5_000, Some(5_003)), 3);
        assert_eq!(maintenance_delay_ms(10, 5_000, Some(5_000)), 1);
    }

    #[test]
    fn a_quiet_kernel_wakes_at_the_next_second_edge_not_every_tick() {
        let c = Core::new(CoreConfig::default());
        assert!(c.live_maintenance_quiet());
        // 1_700_000_000_900 → the second edge is 1 ms past ..._001_000.
        let now = 1_700_000_000_900;
        assert_eq!(c.next_live_maintenance_ms(now), Some(1_700_000_001_001));
        // Far from an edge the cap bounds the sleep.
        let now = 1_700_000_000_100;
        assert_eq!(
            c.next_live_maintenance_ms(now),
            Some(now + QUIET_WAKE_CAP_MS)
        );
    }

    #[test]
    fn idle_second_runs_a_handful_of_passes_instead_of_a_hundred() {
        let c = Core::new(CoreConfig::default());
        let start = 1_700_000_000_000;
        let mut now = start;
        let mut passes = 0;
        while now < start + 1_000 {
            passes += 1;
            now += maintenance_delay_ms(10, now, c.next_live_maintenance_ms(now)) as i64;
        }
        // Fixed 10 ms grid: 100 passes. Deadline wake: cap + second edge.
        assert!(passes <= 6, "quiet second ran {passes} maintenance passes");
    }

    #[test]
    fn buffered_state_or_replay_keeps_the_fixed_cadence() {
        let c = Core::new(CoreConfig {
            replay_scheduling: true,
            ..CoreConfig::default()
        });
        assert_eq!(c.next_live_maintenance_ms(1_700_000_000_000), None);

        let mut c = Core::new(CoreConfig::default());
        c.strategy_exits
            .push(crate::strategies::StrategyExitIntent {
                token_id: "t".into(),
                reason: "tp".into(),
                account_id: "a".into(),
                use_maker: false,
                exit_price: None,
            });
        assert_eq!(c.next_live_maintenance_ms(1_700_000_000_000), None);

        let mut c = Core::new(CoreConfig::default());
        c.enable_engine(crate::engine::Engine::new(
            crate::engine::EngineConfig::default(),
        ));
        c.fast_path.live_force_eval = true;
        assert_eq!(c.next_live_maintenance_ms(1_700_000_000_000), None);
    }
}
