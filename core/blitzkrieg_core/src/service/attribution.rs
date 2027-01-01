//! Read-only strategy conditional-slice `+EV` attribution and cross-strategy
//! return-stream correlation matrix on `Core` (Stage 3 · Round 2 / P1-1).
//!
//! Uses the existing `TradeRead::load_trades` seam — zero new raw SQL.
//! Fail-closed on SQLite read failure: returns `Err` instead of silently
//! degrading to an empty report.

use crate::contracts::trades::{TradeRead, TradeScope};
use crate::service::Core;
use crate::strategy_attribution::{
    AttributionConfig, AttributionDataSource, StrategyAttributionReport, analyze_trades_with_source,
};
use crate::trade::TradeRecord;
use std::num::NonZeroU32;

impl Core {
    /// Compute per-strategy conditional-slice `+EV` attribution and the
    /// cross-strategy return-stream correlation matrix over all closed trades.
    ///
    /// - When a durable `trade_log` (SQLite) is wired, reads through
    ///   `TradeRead::load_trades(TradeScope::AllAccounts, 0, NonZeroU32::MAX)`
    ///   and tags `AttributionDataSource::SqliteTradeLog`. A store read failure
    ///   returns `Err` (fail-closed, never silently treated as 0 trades).
    /// - When no `trade_log` is wired (in-memory replay / unit tests), reads
    ///   `self.positions.closed_positions()` and tags
    ///   `AttributionDataSource::InMemoryClosedPositions`.
    pub fn strategy_attribution_report(
        &self,
        cfg: &AttributionConfig,
    ) -> Result<StrategyAttributionReport, String> {
        if let Some(log) = self.trade_log.as_ref() {
            let trades = log
                .load_trades(TradeScope::AllAccounts, 0, NonZeroU32::MAX)
                .map_err(|e| format!("failed to load closed trades from SQLite: {e:?}"))?;
            analyze_trades_with_source(&trades, cfg, AttributionDataSource::SqliteTradeLog)
        } else {
            let records: Vec<TradeRecord> = self
                .positions
                .closed_positions()
                .iter()
                .map(TradeRecord::from_closed)
                .collect();
            analyze_trades_with_source(
                &records,
                cfg,
                AttributionDataSource::InMemoryClosedPositions,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::db::Database;
    use crate::db::trades::TradeLog;
    use crate::model::Mode;
    use crate::service::{Core, CoreConfig};
    use crate::strategy_attribution::{
        AttributionConfig, AttributionDataSource, CorrelationStatus, EvVerdict,
    };
    use crate::trade::TradeRecord;
    use blitzkrieg_market_api::default_account_id;
    use rust_decimal::Decimal;
    use rust_decimal_macros::dec;

    fn make_record(id: &str, strategy: &str, net_pnl: Decimal, exit_time: i64) -> TradeRecord {
        TradeRecord {
            id: id.into(),
            strategy: strategy.into(),
            asset: "BTC".into(),
            direction: "up".into(),
            token_id: format!("tok-{id}"),
            condition_id: format!("cond-{id}"),
            account_id: default_account_id(),
            entry_price: dec!(0.45),
            exit_price: dec!(0.55),
            shares: dec!(10),
            cost_usd: dec!(4.5),
            gross_pnl_usd: net_pnl + dec!(0.05),
            entry_fee_pct: Decimal::ZERO,
            exit_fee_pct: dec!(1),
            fees_usd: dec!(0.05),
            net_pnl_usd: net_pnl,
            net_pnl_pct: net_pnl * dec!(20),
            hold_time_sec: 90,
            entry_time: exit_time - 90_000,
            exit_time,
            exit_reason: "take_profit".into(),
            was_maker_entry: true,
            was_maker_exit: false,
            market_price_at_entry: dec!(0.45),
            market_price_at_exit: dec!(0.55),
            high_pnl_pct: dec!(20),
            low_pnl_pct: dec!(-1),
            venue: "polymarket".into(),
            source: "venue".into(),
            original_fallback_price: None,
            price_source: String::new(),
            fallback_dust_shares: None,
        }
    }

    #[test]
    fn core_strategy_attribution_reads_durable_sqlite_trades() {
        let dir = std::env::temp_dir().join(format!(
            "bk-attr-r2-{}-{}",
            std::process::id(),
            blitzkrieg_market_api::net::now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("blitzkrieg.db");

        let db = Database::open(&db_path).expect("open sqlite db");
        let log = TradeLog::new(db, Mode::Dry);
        let bucket = 3_600_000i64;
        let base = 1_700_000_000_000i64;
        let pnls = [dec!(2), dec!(-1), dec!(3), dec!(-2), dec!(4)];
        for (i, &pnl) in pnls.iter().enumerate() {
            let ts = base + (i as i64) * bucket + 1_000;
            let _ = log
                .append(&make_record(&format!("a-{i}"), "alpha", pnl, ts))
                .expect("record alpha");
            let _ = log
                .append(&make_record(&format!("b-{i}"), "beta", pnl * dec!(2), ts))
                .expect("record beta");
        }
        drop(log);

        // Fresh Core with empty in-memory positions, wired to the same SQLite DB.
        let cfg = CoreConfig {
            db_path: Some(db_path.clone()),
            ..Default::default()
        };
        let core = Core::new(cfg);

        let attr_cfg = AttributionConfig {
            min_slice_trades: 5,
            min_overlap_buckets: 5,
            ..AttributionConfig::default()
        };
        let report = core
            .strategy_attribution_report(&attr_cfg)
            .expect("sqlite attribution report");

        assert_eq!(report.data_source, AttributionDataSource::SqliteTradeLog);
        assert_eq!(report.total_trades, 10);
        assert_eq!(report.verified_trades, 10);
        assert_eq!(report.strategies.len(), 2);
        assert_eq!(report.strategies[0].overall.ev_verdict, EvVerdict::Positive);
        assert_eq!(report.correlation.pairs.len(), 1);
        assert_eq!(
            report.correlation.pairs[0].status,
            CorrelationStatus::PseudoDiversified
        );
        assert!(report.correlation.pairs[0].pseudo_diversified);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn core_without_trade_log_tags_in_memory_source() {
        let cfg = CoreConfig {
            db_path: None,
            ..Default::default()
        };
        let core = Core::new(cfg);
        let report = core
            .strategy_attribution_report(&AttributionConfig::default())
            .expect("in-memory attribution report");
        assert_eq!(
            report.data_source,
            AttributionDataSource::InMemoryClosedPositions
        );
        assert_eq!(report.total_trades, 0);
    }
}
