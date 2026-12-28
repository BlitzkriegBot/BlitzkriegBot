//! Off-lock background persistence worker for `OrderDb` and `PositionDb` / `StoreApi`.
//!
//! Keeps disk `fsync`, atomic `.bak` copies, and SQLite position writes off the
//! hot `Core` mutex path while preserving crash-recovery durability, failure
//! latching, and deterministic `flush()` barriers on shutdown or account reset.

use crate::model::TrackedOrder;
use crate::order_db::OrderDb;
use crate::position::OpenPosition;
use crate::position_db::PositionDb;
use crate::store::StoreApi;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};

const QUEUE_CAP: usize = 4096;

enum PersistCmd {
    AppendOrder {
        db: Arc<OrderDb>,
        order: Box<TrackedOrder>,
    },
    SavePositions {
        db: Option<Arc<PositionDb>>,
        store: Option<Arc<dyn StoreApi>>,
        positions: Vec<OpenPosition>,
        failures: Arc<AtomicU32>,
    },
    Run(Box<dyn FnOnce() + Send + 'static>),
    AppendNearMisses {
        path: std::path::PathBuf,
        records: Vec<crate::shadow::NearMissRecord>,
    },
    Flush(SyncSender<()>),
}

/// Dedicated OS thread draining order-log appends and coalesced open-position
/// snapshots without holding `Core`'s mutex.
pub struct AsyncPersistWorker {
    tx: SyncSender<PersistCmd>,
}

impl std::fmt::Debug for AsyncPersistWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AsyncPersistWorker")
    }
}

impl AsyncPersistWorker {
    pub fn spawn() -> Self {
        let (tx, rx) = mpsc::sync_channel::<PersistCmd>(QUEUE_CAP);
        let _ = std::thread::Builder::new()
            .name("bk-persist-writer".to_string())
            .spawn(move || {
                let mut pending_next: Option<PersistCmd> = None;
                loop {
                    let cmd = match pending_next.take() {
                        Some(c) => c,
                        None => match rx.recv() {
                            Ok(c) => c,
                            Err(_) => break,
                        },
                    };
                    match cmd {
                        PersistCmd::AppendOrder { db, order } => {
                            db.append(&order);
                        }
                        PersistCmd::SavePositions {
                            mut db,
                            mut store,
                            mut positions,
                            mut failures,
                        } => {
                            // Coalesce consecutive queued position snapshots into one
                            // atomic rewrite + fsync + SQLite save.
                            loop {
                                match rx.try_recv() {
                                    Ok(PersistCmd::SavePositions {
                                        db: next_db,
                                        store: next_store,
                                        positions: next_pos,
                                        failures: next_fail,
                                    }) => {
                                        db = next_db;
                                        store = next_store;
                                        positions = next_pos;
                                        failures = next_fail;
                                    }
                                    Ok(other) => {
                                        pending_next = Some(other);
                                        break;
                                    }
                                    Err(_) => break,
                                }
                            }
                            write_positions_sync(
                                db.as_deref(),
                                store.as_deref(),
                                &positions,
                                &failures,
                            );
                        }
                        PersistCmd::Run(task) => {
                            task();
                        }
                        PersistCmd::AppendNearMisses { path, records } => {
                            if let Err(e) = crate::shadow::persist_near_misses(&path, &records) {
                                tracing::warn!(error = %e, path = %path.display(), "async near-miss persist failed");
                            }
                        }
                        PersistCmd::Flush(ack) => {
                            let _ = ack.send(());
                        }
                    }
                }
            });
        Self { tx }
    }

    /// Enqueue an order snapshot append. Falls back to synchronous write only
    /// if the bounded queue is full or disconnected so durability is never
    /// silently dropped.
    pub fn enqueue_order(&self, db: Arc<OrderDb>, order: TrackedOrder) {
        let cmd = PersistCmd::AppendOrder {
            db: Arc::clone(&db),
            order: Box::new(order),
        };
        if let Err(err) = self.tx.try_send(cmd) {
            let order = match err {
                TrySendError::Full(PersistCmd::AppendOrder { order, .. })
                | TrySendError::Disconnected(PersistCmd::AppendOrder { order, .. }) => order,
                _ => return,
            };
            tracing::warn!("async persist queue saturated; falling back to sync order append");
            db.append(&order);
        }
    }

    /// Enqueue an open-position book snapshot. Falls back to synchronous write
    /// if the bounded queue is full or disconnected.
    pub fn enqueue_positions(
        &self,
        db: Option<Arc<PositionDb>>,
        store: Option<Arc<dyn StoreApi>>,
        positions: Vec<OpenPosition>,
        failures: Arc<AtomicU32>,
    ) {
        let cmd = PersistCmd::SavePositions {
            db: db.clone(),
            store: store.clone(),
            positions,
            failures: Arc::clone(&failures),
        };
        if let Err(err) = self.tx.try_send(cmd) {
            let positions = match err {
                TrySendError::Full(PersistCmd::SavePositions { positions, .. })
                | TrySendError::Disconnected(PersistCmd::SavePositions { positions, .. }) => {
                    positions
                }
                _ => return,
            };
            tracing::warn!("async persist queue saturated; falling back to sync position save");
            write_positions_sync(db.as_deref(), store.as_deref(), &positions, &failures);
        }
    }

    /// Enqueue a one-shot durability closure off the `Core` mutex path.
    /// Runs inline only if the bounded queue is full or disconnected.
    pub fn enqueue_io(&self, task: impl FnOnce() + Send + 'static) {
        let cmd = PersistCmd::Run(Box::new(task));
        if let Err(
            TrySendError::Full(PersistCmd::Run(task))
            | TrySendError::Disconnected(PersistCmd::Run(task)),
        ) = self.tx.try_send(cmd)
        {
            task();
        }
    }

    /// Enqueue near-miss shadow records off the `Core` mutex path.
    pub fn enqueue_near_misses(
        &self,
        path: std::path::PathBuf,
        records: Vec<crate::shadow::NearMissRecord>,
    ) {
        let cmd = PersistCmd::AppendNearMisses {
            path: path.clone(),
            records,
        };
        if let Err(err) = self.tx.try_send(cmd) {
            let records = match err {
                TrySendError::Full(PersistCmd::AppendNearMisses { records, .. })
                | TrySendError::Disconnected(PersistCmd::AppendNearMisses { records, .. }) => {
                    records
                }
                _ => return,
            };
            if let Err(e) = crate::shadow::persist_near_misses(&path, &records) {
                tracing::warn!(error = %e, path = %path.display(), "near-miss fallback persist failed");
            }
        }
    }

    /// Block until all previously enqueued persistence writes have completed.
    pub fn flush(&self) {
        let (ack_tx, ack_rx) = mpsc::sync_channel::<()>(1);
        if self.tx.send(PersistCmd::Flush(ack_tx)).is_ok() {
            let _ = ack_rx.recv();
        }
    }
}

pub(crate) fn write_positions_sync(
    db: Option<&PositionDb>,
    store: Option<&dyn StoreApi>,
    positions: &[OpenPosition],
    failures: &AtomicU32,
) -> Option<(u32, String)> {
    if let Some(db) = db {
        db.save(positions);
    }
    if let Some(store) = store {
        match store.save_positions(positions) {
            Ok(true) => {
                failures.store(0, Ordering::Release);
                tracing::debug!(
                    count = positions.len(),
                    "open positions persisted via StoreApi"
                );
            }
            Ok(false) => {
                tracing::warn!("open positions not persisted: no StoreApi carrier configured");
            }
            Err(e) => {
                let streak = failures.fetch_add(1, Ordering::AcqRel).saturating_add(1);
                if streak >= 2 {
                    let msg = format!(
                        "persist_positions_failed_repeatedly: StoreApi::save_positions failed \
                         {streak} times in a row ({}) — disk/SQLite persistence degraded",
                        e.message
                    );
                    tracing::error!(streak, error = %e.message, "{msg}");
                    return Some((streak, msg));
                }
                tracing::warn!(
                    streak,
                    error = %e.message,
                    "open positions persist via StoreApi failed"
                );
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exit_policy::ExitState;
    use crate::model::*;
    use rust_decimal::Decimal;
    use rust_decimal_macros::dec;

    fn sample_order(id: &str, status: OrderStatus) -> TrackedOrder {
        TrackedOrder {
            order_id: id.into(),
            internal_key: format!("k-{id}"),
            strategy: "late_favorite".into(),
            asset: "BTC".into(),
            direction: "up".into(),
            token_id: "tok".into(),
            condition_id: "cond".into(),
            side: Side::Buy,
            mode: FillPolicy::MakerThenTaker,
            price: dec!(0.55),
            size: dec!(10),
            filled_size: Decimal::ZERO,
            avg_fill_price: None,
            status,
            round_slot: 1,
            submitted_at_ms: 1,
            updated_at_ms: 1,
            decision_at_ms: 1,
            execute_at_ms: 1,
            report_at_ms: 1,
            venue_order_id: None,
            place_uncertain: false,
            escalate_at_ms: None,
            maker_timeout_ms: 0,
            role: OrderRole::Maker,
            account_id: default_account_id(),
            venue: String::new(),
            round_duration_sec: 0,
            rejected_reason: None,
            cancel_requested: false,
            probe_attempts: 0,
            terminal_evidence: None,
        }
    }

    fn sample_pos(id: &str) -> OpenPosition {
        OpenPosition {
            id: id.into(),
            strategy: "late_favorite".into(),
            asset: "BTC".into(),
            direction: SignalDirection::Up,
            token_id: "tok".into(),
            condition_id: "cond".into(),
            entry_price: dec!(0.55),
            price_state: crate::price_state::PriceState::observed_bid(dec!(0.56), 2_000),
            shares: dec!(10),
            cost_usd: dec!(5.5),
            was_maker_entry: true,
            entry_fee_pct: Decimal::ZERO,
            entry_role: OrderRole::Maker,
            exit_role: OrderRole::Pending,
            target_exit_price: None,
            entered_at_ms: 1000,
            expires_at_ms: 900_000,
            account_id: default_account_id(),
            venue: String::new(),
            partner_token_id: String::new(),
            last_book_ts: 0,
            round_duration_sec: 0,
            round_slot: 0,
            state: ExitState::new(dec!(0.55), 1000),
            flows: crate::position::CashFlows {
                entry_cost_usd: dec!(5.5),
                opened_shares: dec!(10),
                ..Default::default()
            },
            entry_thesis: None,
        }
    }

    #[test]
    fn worker_persists_orders_and_coalesces_positions_before_flush() {
        let dir = std::env::temp_dir().join(format!(
            "bk-async-persist-test-{}-{}",
            std::process::id(),
            blitzkrieg_market_api::net::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let order_db = Arc::new(OrderDb::new(dir.join("orders.jsonl")));
        let pos_db = Arc::new(PositionDb::new(dir.join("positions.jsonl")));
        let failures = Arc::new(AtomicU32::new(0));
        let worker = AsyncPersistWorker::spawn();

        worker.enqueue_order(
            Arc::clone(&order_db),
            sample_order("o1", OrderStatus::Pending),
        );
        worker.enqueue_order(Arc::clone(&order_db), sample_order("o1", OrderStatus::Live));
        worker.enqueue_positions(
            Some(Arc::clone(&pos_db)),
            None,
            vec![sample_pos("p1")],
            Arc::clone(&failures),
        );
        worker.enqueue_positions(
            Some(Arc::clone(&pos_db)),
            None,
            vec![sample_pos("p1"), sample_pos("p2")],
            Arc::clone(&failures),
        );
        worker.flush();

        let loaded_orders = order_db.load();
        assert_eq!(loaded_orders.len(), 1);
        assert_eq!(loaded_orders[0].status, OrderStatus::Live);

        let loaded_positions = pos_db.load();
        assert_eq!(loaded_positions.len(), 2);
        assert_eq!(loaded_positions[1].id, "p2");

        let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ran_clone = Arc::clone(&ran);
        worker.enqueue_io(move || {
            ran_clone.store(true, Ordering::Release);
        });
        worker.flush();
        assert!(ran.load(Ordering::Acquire));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
