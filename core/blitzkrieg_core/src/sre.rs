//! SRE guardrails: entry-only slippage tolerances, live-only reconciliation
//! drift detection, and an OS-thread main-loop heartbeat watchdog.

use crate::notify::NotifyDispatcher;
use blitzkrieg_market_api::{AlertEventType, AlertLevel, SystemAlertEvent};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;

/// Default entry-only slippage tolerance (absolute price difference, e.g. 2 cents).
pub const DEFAULT_MAX_SLIPPAGE_TOLERANCE: Decimal = dec!(0.02);
/// Default live reconciliation check interval in seconds (5 minutes).
pub const DEFAULT_RECONCILE_INTERVAL_SECS: u64 = 300;
/// Default live balance drift ratio threshold (1%).
pub const DEFAULT_RECONCILE_DRIFT_PCT: Decimal = dec!(0.01);
/// Default live balance drift absolute threshold (5 USD).
pub const DEFAULT_RECONCILE_DRIFT_USD: Decimal = dec!(5);
/// Default production main-loop watchdog timeout in seconds (10s).
pub const DEFAULT_WATCHDOG_TIMEOUT_SECS: u64 = 10;

/// Threshold configuration for live-only balance reconciliation auto-freeze.
#[derive(Debug, Clone)]
pub struct ReconcileDriftConfig {
    pub interval_secs: u64,
    pub max_drift_pct: Decimal,
    pub max_drift_usd: Decimal,
}

impl Default for ReconcileDriftConfig {
    fn default() -> Self {
        Self {
            interval_secs: DEFAULT_RECONCILE_INTERVAL_SECS,
            max_drift_pct: DEFAULT_RECONCILE_DRIFT_PCT,
            max_drift_usd: DEFAULT_RECONCILE_DRIFT_USD,
        }
    }
}

/// Recorded balance divergence that breached either the absolute or relative bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriftViolation {
    pub local_usd: Decimal,
    pub venue_usd: Decimal,
    pub abs_diff_usd: Decimal,
    pub pct_diff: Option<Decimal>,
}

/// Compare local ledger balance against venue balance.
/// Returns `Some(DriftViolation)` when `abs_diff > max_drift_usd` OR
/// `(local_usd > 0 && abs_diff / local_usd > max_drift_pct)`.
pub fn evaluate_balance_drift(
    local_usd: Decimal,
    venue_usd: Decimal,
    cfg: &ReconcileDriftConfig,
) -> Option<DriftViolation> {
    let abs_diff_usd = (local_usd - venue_usd).abs();
    let pct_diff = if local_usd > Decimal::ZERO {
        Some(abs_diff_usd / local_usd)
    } else {
        None
    };
    let usd_breach = cfg.max_drift_usd > Decimal::ZERO && abs_diff_usd > cfg.max_drift_usd;
    let pct_breach =
        cfg.max_drift_pct > Decimal::ZERO && pct_diff.is_some_and(|pct| pct > cfg.max_drift_pct);
    if usd_breach || pct_breach {
        Some(DriftViolation {
            local_usd,
            venue_usd,
            abs_diff_usd,
            pct_diff,
        })
    } else {
        None
    }
}

/// Atomic heartbeat watchdog monitored by a dedicated OS thread so even a
/// stalled Tokio runtime triggers recovery (`exit(1)` under systemd).
#[derive(Clone)]
pub struct MainLoopWatchdog {
    last_beat_ms: Arc<AtomicI64>,
    stopped: Arc<AtomicBool>,
    timeout_ms: i64,
}

impl MainLoopWatchdog {
    /// Create a disabled watchdog (`timeout_secs == 0`) that spawns no thread.
    pub fn disabled() -> Self {
        Self {
            last_beat_ms: Arc::new(AtomicI64::new(0)),
            stopped: Arc::new(AtomicBool::new(true)),
            timeout_ms: 0,
        }
    }

    /// Spawn the production OS-thread watchdog that calls `std::process::exit(1)`
    /// if the main loop fails to beat within `timeout_secs`.
    pub fn spawn_production(timeout_secs: u64, notify: Arc<NotifyDispatcher>, now_ms: i64) -> Self {
        Self::spawn_with_callback(timeout_secs, Duration::from_secs(1), notify, now_ms, || {
            std::process::exit(1)
        })
    }

    /// Spawn a watchdog with a custom check interval and stall callback (used by tests).
    pub fn spawn_with_callback<F>(
        timeout_secs: u64,
        poll_interval: Duration,
        notify: Arc<NotifyDispatcher>,
        initial_now_ms: i64,
        on_stall: F,
    ) -> Self
    where
        F: FnOnce() + Send + 'static,
    {
        if timeout_secs == 0 {
            return Self::disabled();
        }
        let timeout_ms = (timeout_secs as i64).saturating_mul(1_000);
        let last_beat_ms = Arc::new(AtomicI64::new(initial_now_ms));
        let stopped = Arc::new(AtomicBool::new(false));

        let beat_ref = Arc::clone(&last_beat_ms);
        let stop_ref = Arc::clone(&stopped);
        let _ = std::thread::Builder::new()
            .name("bk-sre-watchdog".to_string())
            .spawn(move || {
                while !stop_ref.load(Ordering::Relaxed) {
                    std::thread::sleep(poll_interval);
                    if stop_ref.load(Ordering::Relaxed) {
                        break;
                    }
                    let now = blitzkrieg_market_api::net::now_ms();
                    let last = beat_ref.load(Ordering::Relaxed);
                    let elapsed = now.saturating_sub(last);
                    if elapsed > timeout_ms {
                        tracing::error!(
                            elapsed_ms = elapsed,
                            timeout_ms,
                            "SRE watchdog tripped: main loop heartbeat stalled"
                        );
                        let _ = notify.emit(SystemAlertEvent {
                            level: AlertLevel::Critical,
                            event_type: AlertEventType::WatchdogTripped,
                            account_id: None,
                            venue: None,
                            message: format!(
                                "main loop heartbeat stalled for {elapsed}ms (limit {timeout_ms}ms); exiting for supervisor restart"
                            ),
                            timestamp_ms: now,
                        });
                        std::thread::sleep(Duration::from_millis(200));
                        on_stall();
                        return;
                    }
                }
            });

        Self {
            last_beat_ms,
            stopped,
            timeout_ms,
        }
    }

    /// Record a fresh main-loop heartbeat timestamp (epoch ms).
    pub fn beat(&self, now_ms: i64) {
        if self.timeout_ms > 0 {
            self.last_beat_ms.store(now_ms, Ordering::Relaxed);
        }
    }

    /// Stop the watchdog thread cleanly on graceful shutdown.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
    }

    pub fn is_armed(&self) -> bool {
        self.timeout_ms > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{FillPolicy, Mode, OrderRequest, Side};
    use crate::service::{Core, CoreConfig};
    use blitzkrieg_market_api::{BoxFuture, NotifyPlugin};
    use std::sync::Mutex;

    struct CapturePlugin {
        seen: Arc<Mutex<Vec<SystemAlertEvent>>>,
    }

    impl NotifyPlugin for CapturePlugin {
        fn name(&self) -> &str {
            "capture"
        }

        fn min_level(&self) -> AlertLevel {
            AlertLevel::Info
        }

        fn send_alert<'a>(
            &'a self,
            event: &'a SystemAlertEvent,
        ) -> BoxFuture<'a, Result<(), String>> {
            let seen = Arc::clone(&self.seen);
            let ev = event.clone();
            Box::pin(async move {
                seen.lock().unwrap().push(ev);
                Ok(())
            })
        }
    }

    #[test]
    fn balance_drift_flags_over_one_percent_or_five_usd() {
        let cfg = ReconcileDriftConfig::default();
        assert!(evaluate_balance_drift(dec!(100), dec!(100.5), &cfg).is_none());
        assert!(evaluate_balance_drift(dec!(100), dec!(102), &cfg).is_some());
        assert!(evaluate_balance_drift(dec!(1000), dec!(1006), &cfg).is_some());
    }

    #[tokio::test]
    async fn slippage_guard_blocks_only_entries_and_never_blocks_exits() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let plugin: Arc<dyn NotifyPlugin> = Arc::new(CapturePlugin {
            seen: Arc::clone(&seen),
        });
        let dispatcher = Arc::new(NotifyDispatcher::spawn(vec![plugin]));

        let cfg = CoreConfig {
            max_slippage_tolerance: dec!(0.02),
            notify_dispatcher: Some(dispatcher),
            ..Default::default()
        };
        let mut core = Core::new(cfg);
        let now = 1_796_000_000_000i64;

        core.engine_on_data(
            crate::engine::DataEvent::Book {
                token_id: "tok-1".into(),
                bids: vec![(dec!(0.50), dec!(100))],
                asks: vec![(dec!(0.52), dec!(100))],
                now_ms: now,
            },
            now,
        );

        let wide_entry = OrderRequest {
            internal_key: "entry-wide".into(),
            token_id: "tok-1".into(),
            condition_id: "cond-1".into(),
            side: Side::Buy,
            price: dec!(0.60),
            size: dec!(10),
            mode: FillPolicy::Taker,
            strategy: "strat-a".into(),
            asset: "BTC".into(),
            direction: "UP".into(),
            round_slot: 100,
            account_id: blitzkrieg_market_api::default_account_id(),
        };
        let err = core
            .place_gated(wide_entry, 5_000, now, true)
            .expect_err("entry with 0.08 slippage must be refused");
        assert!(err.message.contains("slippage"));

        // Even with huge slippage (0.40 below bid), an exit order must NEVER be blocked by slippage guard.
        let panic_exit = OrderRequest {
            internal_key: "close:pos-1".into(),
            token_id: "tok-1".into(),
            condition_id: "cond-1".into(),
            side: Side::Sell,
            price: dec!(0.10),
            size: dec!(10),
            mode: FillPolicy::Taker,
            strategy: "exit:thesis_death".into(),
            asset: "BTC".into(),
            direction: "UP".into(),
            round_slot: 100,
            account_id: blitzkrieg_market_api::default_account_id(),
        };
        let exit_res = core.place_gated(panic_exit, 5_000, now, false);
        if let Err(e) = &exit_res {
            assert!(
                !e.message.contains("slippage"),
                "exits must never be refused by slippage guard: {}",
                e.message
            );
        }

        tokio::time::sleep(Duration::from_millis(30)).await;
        let alerts = seen.lock().unwrap();
        assert!(
            alerts
                .iter()
                .any(|a| a.event_type == AlertEventType::SlippageRejected),
            "expected SlippageRejected alert, got: {alerts:?}"
        );
    }

    #[tokio::test]
    async fn live_reconcile_drift_alerts_without_freezing_while_dry_mode_stays_off() {
        let now = 1_796_000_000_000i64;

        // Dry mode must ignore live reconciliation drift.
        let dry_core = Core::new(CoreConfig::default());
        assert!(!dry_core.report_live_reconcile_drift(
            "default",
            "polymarket",
            dec!(100),
            dec!(50),
            now
        ));

        // Live mode must alert with WARN DbMismatch and NEVER freeze trading.
        let seen = Arc::new(Mutex::new(Vec::new()));
        let plugin: Arc<dyn NotifyPlugin> = Arc::new(CapturePlugin {
            seen: Arc::clone(&seen),
        });
        let dispatcher = Arc::new(NotifyDispatcher::spawn(vec![plugin]));
        let live_cfg = CoreConfig {
            mode: Mode::Live,
            notify_dispatcher: Some(dispatcher),
            ..Default::default()
        };
        let live_core = Core::new(live_cfg);

        assert!(live_core.report_live_reconcile_drift(
            "default",
            "polymarket",
            dec!(100),
            dec!(90),
            now
        ));
        assert!(
            live_core.account_freeze_reason("default", now).is_none(),
            "balance drift must never force-freeze trading"
        );

        tokio::time::sleep(Duration::from_millis(30)).await;
        let alerts = seen.lock().unwrap();
        assert!(
            alerts
                .iter()
                .any(|a| a.event_type == AlertEventType::DbMismatch && a.level == AlertLevel::Warn),
            "expected WARN DbMismatch alert, got: {alerts:?}"
        );
    }

    #[tokio::test]
    async fn watchdog_triggers_critical_alert_and_callback_on_stall() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let plugin: Arc<dyn NotifyPlugin> = Arc::new(CapturePlugin {
            seen: Arc::clone(&seen),
        });
        let dispatcher = Arc::new(NotifyDispatcher::spawn(vec![plugin]));
        let tripped = Arc::new(AtomicBool::new(false));
        let tripped_cb = Arc::clone(&tripped);

        let stale_start = blitzkrieg_market_api::net::now_ms() - 5_000;
        let wd = MainLoopWatchdog::spawn_with_callback(
            1,
            Duration::from_millis(20),
            dispatcher,
            stale_start,
            move || {
                tripped_cb.store(true, Ordering::SeqCst);
            },
        );
        assert!(wd.is_armed());

        // The watchdog trips on its own OS thread and only calls the callback
        // after a deliberate 200ms pause, so a fixed 350ms sleep raced the
        // scheduler under a loaded test binary. Wait on the observable state
        // with a bounded deadline instead of guessing a wall-clock duration;
        // the assertions (must trip, must emit a CRITICAL alert) are unchanged.
        let trip_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !tripped.load(Ordering::SeqCst) {
            assert!(
                tokio::time::Instant::now() < trip_deadline,
                "watchdog never tripped within 10s"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // `NotifyDispatcher` delivers asynchronously, so the alert can trail the
        // callback by a few milliseconds; give it the same bounded window.
        let alert_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            // Keep the guard out of the loop body that awaits: clippy's
            // `await_holding_lock` (denied under `-D warnings`) treats any
            // guard live in the body as held across the `.await`.
            let saw_critical = {
                let alerts = seen.lock().unwrap();
                alerts.iter().any(|a| {
                    a.event_type == AlertEventType::WatchdogTripped
                        && a.level == AlertLevel::Critical
                })
            };
            if saw_critical {
                break;
            }
            assert!(
                tokio::time::Instant::now() < alert_deadline,
                "expected CRITICAL WatchdogTripped alert, got: {:?}",
                seen.lock().unwrap()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let off = MainLoopWatchdog::disabled();
        assert!(!off.is_armed());
    }
}
