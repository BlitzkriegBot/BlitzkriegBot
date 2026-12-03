//! Shadow Evolution 2.0 — Regime-Aware UCB1 Knob Bandit & Canary Auto-Rollback.
//!
//! Replaces static single-knob sweep stalling with an exploration-exploitation
//! bandit partitioned by `LatencyRegime`, plus a post-promotion `CanaryWatch`
//! that automatically rolls back a newly adopted parameter set if realized
//! performance falls sharply below shadow expectations and temporarily taboos
//! the failed direction.

use super::latency::LatencyRegime;
use rust_decimal::Decimal;
use std::collections::BTreeMap;
use strategy_logic::params::KnobSpec;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ArmKey {
    regime: LatencyRegime,
    knob: String,
    up: bool,
}

#[derive(Debug, Clone, Default)]
struct ArmStats {
    pulls: u64,
    reward_sum: f64,
    taboo_until_ms: i64,
}

/// Regime-partitioned UCB1 bandit over `(knob, direction)` arms.
#[derive(Debug, Clone, Default)]
pub struct KnobBandit {
    arms: BTreeMap<ArmKey, ArmStats>,
    total_pulls: u64,
}

impl KnobBandit {
    pub fn new() -> Self {
        Self::default()
    }

    /// Select up to `count` distinct `(knob_name, move_up)` arms for `regime`,
    /// skipping arms currently inside their taboo cooldown. Untried arms are
    /// explored first; tried arms are ranked by UCB1 (`mean + sqrt(2 ln N / n)`).
    pub fn select_arms(
        &self,
        regime: LatencyRegime,
        specs: &[KnobSpec],
        count: usize,
        now_ms: i64,
    ) -> Vec<(String, bool)> {
        let mut candidates: Vec<(String, bool, f64)> = Vec::new();
        let total = (self.total_pulls.max(1)) as f64;
        for spec in specs.iter().filter(|k| k.min < k.max) {
            for up in [true, false] {
                let key = ArmKey {
                    regime,
                    knob: spec.name.clone(),
                    up,
                };
                let stats = self.arms.get(&key);
                if let Some(st) = stats
                    && st.taboo_until_ms > now_ms
                {
                    continue;
                }
                let score = match stats {
                    None | Some(ArmStats { pulls: 0, .. }) => f64::INFINITY,
                    Some(st) => {
                        let mean = st.reward_sum / (st.pulls as f64);
                        let explore = (2.0 * total.ln() / (st.pulls as f64)).sqrt();
                        mean + explore
                    }
                };
                candidates.push((spec.name.clone(), up, score));
            }
        }
        candidates.sort_by(|a, b| b.2.total_cmp(&a.2));
        candidates
            .into_iter()
            .take(count)
            .map(|(k, up, _)| (k, up))
            .collect()
    }

    pub fn record_outcome(&mut self, regime: LatencyRegime, knob: &str, up: bool, reward: f64) {
        let key = ArmKey {
            regime,
            knob: knob.to_string(),
            up,
        };
        let entry = self.arms.entry(key).or_default();
        entry.pulls += 1;
        if reward.is_finite() {
            entry.reward_sum += reward;
        }
        self.total_pulls += 1;
    }

    pub fn mark_taboo(&mut self, regime: LatencyRegime, knob: &str, up: bool, until_ms: i64) {
        let key = ArmKey {
            regime,
            knob: knob.to_string(),
            up,
        };
        let entry = self.arms.entry(key).or_default();
        entry.taboo_until_ms = entry.taboo_until_ms.max(until_ms);
    }
}

/// Verdict returned as trades arrive during a post-promotion canary watch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanaryVerdict {
    Watching,
    Passed,
    RollbackRequired(String),
}

/// Post-promotion canary guard for one strategy.
#[derive(Debug, Clone)]
pub struct CanaryWatch {
    pub regime: LatencyRegime,
    pub moved_arms: Vec<(String, bool)>,
    pub started_at_ms: i64,
    pub window_secs: i64,
    pub target_trades: u32,
    pub max_consecutive_losses: u32,
    pub min_avg_pnl: Decimal,
    pub observed_trades: u32,
    pub consecutive_losses: u32,
    pub pnl_sum: Decimal,
}

impl CanaryWatch {
    pub fn new(
        regime: LatencyRegime,
        moved_arms: Vec<(String, bool)>,
        started_at_ms: i64,
        min_avg_pnl: Decimal,
    ) -> Self {
        Self {
            regime,
            moved_arms,
            started_at_ms,
            window_secs: 3600,
            target_trades: 10,
            max_consecutive_losses: 4,
            min_avg_pnl,
            observed_trades: 0,
            consecutive_losses: 0,
            pnl_sum: Decimal::ZERO,
        }
    }

    pub fn on_trade(&mut self, net_pnl: Decimal, now_ms: i64) -> CanaryVerdict {
        self.observed_trades += 1;
        self.pnl_sum += net_pnl;
        if net_pnl < Decimal::ZERO {
            self.consecutive_losses += 1;
        } else {
            self.consecutive_losses = 0;
        }
        if self.consecutive_losses >= self.max_consecutive_losses {
            return CanaryVerdict::RollbackRequired(format!(
                "canary hit {} consecutive losses",
                self.consecutive_losses
            ));
        }
        let elapsed_sec = (now_ms - self.started_at_ms) / 1000;
        if self.observed_trades >= self.target_trades || elapsed_sec >= self.window_secs {
            let avg = self.pnl_sum / Decimal::from(self.observed_trades.max(1));
            if avg < self.min_avg_pnl {
                return CanaryVerdict::RollbackRequired(format!(
                    "canary avg pnl {avg} < floor {}",
                    self.min_avg_pnl
                ));
            }
            return CanaryVerdict::Passed;
        }
        CanaryVerdict::Watching
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn bandit_respects_taboo_and_prefers_higher_reward() {
        let specs = vec![
            KnobSpec::new("a", dec!(0.5), dec!(0.1), dec!(0.9)),
            KnobSpec::new("b", dec!(0.5), dec!(0.1), dec!(0.9)),
        ];
        let mut bandit = KnobBandit::new();
        bandit.record_outcome(LatencyRegime::Low, "a", true, 2.0);
        bandit.record_outcome(LatencyRegime::Low, "a", false, -1.0);
        bandit.record_outcome(LatencyRegime::Low, "b", true, 0.1);
        bandit.record_outcome(LatencyRegime::Low, "b", false, 0.0);
        bandit.mark_taboo(LatencyRegime::Low, "a", true, 10_000);

        let picked = bandit.select_arms(LatencyRegime::Low, &specs, 2, 5_000);
        assert!(!picked.contains(&("a".to_string(), true)));
        assert_eq!(picked.len(), 2);
    }

    #[test]
    fn canary_triggers_rollback_on_consecutive_losses() {
        let mut c = CanaryWatch::new(LatencyRegime::High, vec![("a".into(), true)], 0, dec!(0));
        assert_eq!(c.on_trade(dec!(-1), 1000), CanaryVerdict::Watching);
        assert_eq!(c.on_trade(dec!(-1), 2000), CanaryVerdict::Watching);
        assert_eq!(c.on_trade(dec!(-1), 3000), CanaryVerdict::Watching);
        assert!(matches!(
            c.on_trade(dec!(-1), 4000),
            CanaryVerdict::RollbackRequired(_)
        ));
    }
}
