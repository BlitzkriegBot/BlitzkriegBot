//! Structured, timestamped order-rejection audit log shared across IPC, WebUI, and TUI.
//!
//! Every order refused by the risk admission funnel (`Core::place` / `place_inner`)
//! records a bounded entry here with timestamp, account, strategy, token, side,
//! price, size, error code, and human-readable reason so operators never rely on
//! a single overwritten `last_error` slot.

use crate::model::{CoreError, OrderRequest, Side};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

/// Default bounded capacity of the in-memory rejection audit ring buffer.
pub const DEFAULT_REJECTION_LOG_CAPACITY: usize = 200;

/// One structured risk/admission rejection event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RejectedOrderRecord {
    pub timestamp_ms: i64,
    pub account_id: String,
    pub strategy: String,
    pub token_id: String,
    pub side: String,
    pub price: Decimal,
    pub size: Decimal,
    pub internal_key: String,
    pub code: String,
    pub reason: String,
}

/// Bounded ring buffer of recent order rejections.
#[derive(Debug, Clone)]
pub struct RejectionLog {
    capacity: usize,
    total_recorded: u64,
    entries: VecDeque<RejectedOrderRecord>,
}

impl Default for RejectionLog {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_REJECTION_LOG_CAPACITY)
    }
}

impl RejectionLog {
    pub fn with_capacity(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            total_recorded: 0,
            entries: VecDeque::with_capacity(cap),
        }
    }

    pub fn record(&mut self, req: &OrderRequest, err: &CoreError, now_ms: i64) {
        if self.entries.len() >= self.capacity {
            self.entries.pop_front();
        }
        self.total_recorded = self.total_recorded.saturating_add(1);
        self.entries.push_back(RejectedOrderRecord {
            timestamp_ms: now_ms,
            account_id: req.account_id.to_string(),
            strategy: req.strategy.clone(),
            token_id: req.token_id.clone(),
            side: match req.side {
                Side::Buy => "BUY".to_string(),
                Side::Sell => "SELL".to_string(),
            },
            price: req.price,
            size: req.size,
            internal_key: req.internal_key.clone(),
            code: format!("{:?}", err.code),
            reason: err.message.clone(),
        });
    }

    /// Return up to `limit` most recent rejections (newest first), optionally
    /// filtered by `account_id`.
    pub fn recent(&self, limit: usize, account_id: Option<&str>) -> Vec<RejectedOrderRecord> {
        let take = limit.clamp(1, self.capacity);
        self.entries
            .iter()
            .rev()
            .filter(|r| account_id.is_none_or(|a| r.account_id == a))
            .take(take)
            .cloned()
            .collect()
    }

    pub fn total_recorded(&self) -> u64 {
        self.total_recorded
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AccountId, CoreErrorCode, FillPolicy};
    use rust_decimal_macros::dec;

    fn sample_req(account: &str, strategy: &str) -> OrderRequest {
        OrderRequest {
            token_id: "tok_1".into(),
            condition_id: "cond_1".into(),
            side: Side::Buy,
            mode: FillPolicy::Maker,
            price: dec!(0.50),
            size: dec!(10),
            internal_key: "entry:1".into(),
            strategy: strategy.into(),
            asset: "BTC".into(),
            direction: "up".into(),
            round_slot: 100,
            account_id: AccountId::from(account),
        }
    }

    #[test]
    fn rejection_log_evicts_oldest_and_returns_newest_first() {
        let mut log = RejectionLog::with_capacity(2);
        let err = CoreError::new(CoreErrorCode::KillSwitchActive, "kill switch active");
        log.record(&sample_req("acct_a", "s1"), &err, 1_000);
        log.record(&sample_req("acct_b", "s2"), &err, 2_000);
        log.record(&sample_req("acct_a", "s3"), &err, 3_000);

        assert_eq!(log.total_recorded(), 3);
        assert_eq!(log.len(), 2);

        let all = log.recent(10, None);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].timestamp_ms, 3_000);
        assert_eq!(all[0].strategy, "s3");
        assert_eq!(all[1].timestamp_ms, 2_000);
        assert_eq!(all[1].strategy, "s2");

        let only_a = log.recent(10, Some("acct_a"));
        assert_eq!(only_a.len(), 1);
        assert_eq!(only_a[0].strategy, "s3");
        assert_eq!(only_a[0].code, "KillSwitchActive");
    }
}
