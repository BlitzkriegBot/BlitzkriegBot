//! Concrete `ExecutionVenue` adapter for Polymarket (`PolymarketExecutionVenue`).
//!
//! Bridges `UnifiedExecutionKernel` directly to `LiveVenue` over the
//! market-agnostic `blitzkrieg_bk_contract::unified_execution::venue::ExecutionVenue`
//! contract without leaking any Polymarket CLOB SDK details into Core.
//!
//! Guarantees:
//! - Enforces integer share quantities (`>= 1`, zero fractional part) before dispatch.
//! - Routes protective exits (`FullClose`/`ReduceOnly`) via `LiveVenue::place_urgent`
//!   so stop-losses never stall behind entry bursts.
//! - Delegates `instrument_rules()` and `capabilities()` to `PolymarketPlugin`.
//! - Converts REST sweep trades (`LiveVenue::snapshot`) into idempotent
//!   `ExecutionReport` events with monotonic sequence numbers.

use crate::plugin::PolymarketPlugin;
use crate::venue::LiveVenue;
use blitzkrieg_bk_contract::net::now_ms;
use blitzkrieg_bk_contract::plugin::{BoxFuture, MarketPlugin};
use blitzkrieg_bk_contract::types::{CoreError, CoreErrorCode, FillPolicy, PendingOrder, Side};
use blitzkrieg_bk_contract::unified_execution::events::{
    CancelCommandAck, CancelOrderCommand, ExecutionReport, ExecutionReportKind, PlaceCommandAck,
    PlaceOrderCommand, VenueBalanceSnapshot,
};
use blitzkrieg_bk_contract::unified_execution::ids::{
    ClientOrderId, ExecutionId, ExternalOrderId, OrderLookupKey,
};
use blitzkrieg_bk_contract::unified_execution::rules::{
    InstrumentTradingRules, OrderSemantic, UnifiedOrderType, VenueCapabilities,
};
use blitzkrieg_bk_contract::unified_execution::state_machine::UnifiedOrderState;
use blitzkrieg_bk_contract::unified_execution::venue::{
    ExecutionVenue, VenueOrderSnapshot, VenuePositionSnapshot, VenueReconcileSnapshot,
};
use rust_decimal::Decimal;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

#[derive(Debug, Clone)]
struct TrackedOrder {
    account_id: String,
    client_order_id: ClientOrderId,
    instrument_id: String,
    side: Side,
    price: Decimal,
    quantity: Decimal,
}

#[derive(Debug, Default)]
struct VenueState {
    next_seq: u64,
    cid_to_vid: HashMap<ClientOrderId, ExternalOrderId>,
    vid_to_order: HashMap<ExternalOrderId, TrackedOrder>,
    seen_trade_keys: HashSet<String>,
    reports: Vec<ExecutionReport>,
}

impl VenueState {
    fn push_report(
        &mut self,
        account_id: String,
        client_order_id: ClientOrderId,
        ts_ms: i64,
        kind: ExecutionReportKind,
    ) {
        self.next_seq += 1;
        self.reports.push(ExecutionReport {
            seq: self.next_seq,
            venue_id: "polymarket".to_string(),
            account_id,
            client_order_id,
            ts_ms,
            kind,
        });
    }
}

fn fill_policy_for(order_type: UnifiedOrderType) -> FillPolicy {
    match order_type {
        UnifiedOrderType::FillAndKill | UnifiedOrderType::FillOrKill | UnifiedOrderType::Market => {
            FillPolicy::Taker
        }
        UnifiedOrderType::LimitGtc | UnifiedOrderType::LimitPostOnly => FillPolicy::Maker,
    }
}

/// Concrete `ExecutionVenue` backed by Polymarket's `LiveVenue` actor handle.
pub struct PolymarketExecutionVenue {
    live: LiveVenue,
    plugin: PolymarketPlugin,
    state: Mutex<VenueState>,
}

impl std::fmt::Debug for PolymarketExecutionVenue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PolymarketExecutionVenue")
            .field("venue_id", &"polymarket")
            .field("signer", &self.live.signer)
            .finish()
    }
}

impl PolymarketExecutionVenue {
    pub fn new(live: LiveVenue) -> Self {
        Self {
            live,
            plugin: PolymarketPlugin::new(),
            state: Mutex::new(VenueState::default()),
        }
    }

    async fn sync_snapshot_trades(&self, account_id: &str) -> Result<Vec<String>, CoreError> {
        let snap = self.live.snapshot().await?;
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        for trade in snap.trades {
            let dedup_key = if trade.trade_id.is_empty() {
                format!("{}:{}:{}", trade.venue_order_id, trade.ts_ms, trade.size)
            } else {
                trade.trade_id.clone()
            };
            if st.seen_trade_keys.contains(&dedup_key) {
                continue;
            }
            let vid = ExternalOrderId::new(trade.venue_order_id.clone());
            let Some(tracked) = st.vid_to_order.get(&vid).cloned() else {
                continue;
            };
            if tracked.account_id != account_id {
                continue;
            }
            if trade.size <= Decimal::ZERO || trade.price <= Decimal::ZERO {
                continue;
            }
            st.seen_trade_keys.insert(dedup_key.clone());
            st.push_report(
                tracked.account_id,
                tracked.client_order_id,
                trade.ts_ms,
                ExecutionReportKind::Fill {
                    venue_order_id: Some(vid),
                    execution_id: ExecutionId::new(format!("polymarket:fill:{dedup_key}")),
                    fill_price: trade.price,
                    fill_qty: trade.size,
                    fee_usd: trade.venue_fee_usd.unwrap_or(Decimal::ZERO),
                    is_maker: trade.maker.unwrap_or(false),
                },
            );
        }
        Ok(snap.open_order_ids)
    }
}

impl ExecutionVenue for PolymarketExecutionVenue {
    fn venue_id(&self) -> &str {
        self.plugin.name()
    }

    fn capabilities(&self, account_id: &str) -> VenueCapabilities {
        self.plugin.venue_capabilities(account_id)
    }

    fn instrument_rules(&self, instrument_id: &str, now_ms: i64) -> Option<InstrumentTradingRules> {
        self.plugin.instrument_rules(instrument_id, now_ms)
    }

    fn place_order(
        &self,
        cmd: PlaceOrderCommand,
    ) -> BoxFuture<'_, Result<PlaceCommandAck, CoreError>> {
        Box::pin(async move {
            if cmd.quantity < Decimal::ONE || !cmd.quantity.fract().is_zero() {
                return Err(CoreError::new(
                    CoreErrorCode::InvalidParams,
                    format!(
                        "polymarket requires integer share quantity >= 1, got {}",
                        cmd.quantity
                    ),
                ));
            }
            let pending = PendingOrder {
                core_order_id: cmd.client_order_id.as_str().to_string(),
                internal_key: cmd.client_order_id.as_str().to_string(),
                token_id: cmd.instrument_id.clone(),
                condition_id: String::new(),
                side: cmd.side,
                price: cmd.price,
                size: cmd.quantity,
                fill_policy: fill_policy_for(cmd.order_type),
                strategy: String::new(),
                asset: String::new(),
                direction: String::new(),
                round_slot: 0,
            };
            let urgent = matches!(
                cmd.semantic,
                OrderSemantic::FullClose { .. } | OrderSemantic::ReduceOnly { .. }
            );
            let placed = if urgent {
                self.live.place_urgent(pending).await?
            } else {
                self.live.place(pending).await?
            };
            let vid = ExternalOrderId::new(placed.venue_order_id);
            let ts = now_ms();
            {
                let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                st.cid_to_vid
                    .insert(cmd.client_order_id.clone(), vid.clone());
                st.vid_to_order.insert(
                    vid.clone(),
                    TrackedOrder {
                        account_id: cmd.account_id.clone(),
                        client_order_id: cmd.client_order_id.clone(),
                        instrument_id: cmd.instrument_id,
                        side: cmd.side,
                        price: cmd.price,
                        quantity: cmd.quantity,
                    },
                );
                st.push_report(
                    cmd.account_id,
                    cmd.client_order_id.clone(),
                    ts,
                    ExecutionReportKind::Acknowledged {
                        venue_order_id: vid.clone(),
                    },
                );
            }
            Ok(PlaceCommandAck {
                client_order_id: cmd.client_order_id,
                venue_order_id: Some(vid),
                accepted_at_ms: ts,
            })
        })
    }

    fn cancel_order(
        &self,
        cmd: CancelOrderCommand,
    ) -> BoxFuture<'_, Result<CancelCommandAck, CoreError>> {
        Box::pin(async move {
            let resolved_vid = cmd.venue_order_id.clone().or_else(|| {
                self.state
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .cid_to_vid
                    .get(&cmd.client_order_id)
                    .cloned()
            });
            let Some(vid) = resolved_vid else {
                return Err(CoreError::new(
                    CoreErrorCode::InvalidParams,
                    format!(
                        "cannot cancel {}: missing polymarket venue_order_id mapping",
                        cmd.client_order_id
                    ),
                ));
            };
            self.live.cancel(vid.as_str().to_string()).await?;
            let ts = now_ms();
            {
                let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                st.push_report(
                    cmd.account_id,
                    cmd.client_order_id.clone(),
                    ts,
                    ExecutionReportKind::CancelCommandAcknowledged {
                        venue_order_id: Some(vid.clone()),
                        reason: cmd.reason,
                    },
                );
            }
            Ok(CancelCommandAck {
                client_order_id: cmd.client_order_id,
                venue_order_id: Some(vid),
                accepted_at_ms: ts,
            })
        })
    }

    fn query_order(
        &self,
        key: OrderLookupKey,
    ) -> BoxFuture<'_, Result<Option<VenueOrderSnapshot>, CoreError>> {
        Box::pin(async move {
            let snap = self.live.snapshot().await?;
            let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let target_vid = match &key {
                OrderLookupKey::ByClientOrderId(cid) => st.cid_to_vid.get(cid).cloned(),
                OrderLookupKey::ByExternalOrderId(vid) => Some(vid.clone()),
                OrderLookupKey::Both {
                    client_order_id,
                    venue_order_id,
                } => Some(
                    st.cid_to_vid
                        .get(client_order_id)
                        .cloned()
                        .unwrap_or_else(|| venue_order_id.clone()),
                ),
            };
            let Some(vid) = target_vid else {
                return Ok(None);
            };
            let ts = now_ms();
            if !snap.open_order_ids.iter().any(|id| id == vid.as_str()) {
                return Ok(None);
            }
            let tracked = st.vid_to_order.get(&vid);
            Ok(Some(VenueOrderSnapshot {
                venue_id: "polymarket".to_string(),
                account_id: tracked.map(|t| t.account_id.clone()).unwrap_or_default(),
                client_order_id: tracked.map(|t| t.client_order_id.clone()),
                venue_order_id: vid,
                instrument_id: tracked.map(|t| t.instrument_id.clone()).unwrap_or_default(),
                side: tracked.map(|t| t.side).unwrap_or(Side::Buy),
                price: tracked.map(|t| t.price).unwrap_or(Decimal::ZERO),
                original_qty: tracked.map(|t| t.quantity).unwrap_or(Decimal::ZERO),
                filled_qty: Decimal::ZERO,
                state: UnifiedOrderState::Acknowledged,
                updated_at_ms: ts,
            }))
        })
    }

    fn query_open_orders(
        &self,
        account_id: &str,
    ) -> BoxFuture<'_, Result<Vec<VenueOrderSnapshot>, CoreError>> {
        let acct = account_id.to_string();
        Box::pin(async move {
            let snap = self.live.snapshot().await?;
            let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let ts = now_ms();
            Ok(snap
                .open_order_ids
                .into_iter()
                .map(|id| {
                    let vid = ExternalOrderId::new(id);
                    let tracked = st.vid_to_order.get(&vid);
                    VenueOrderSnapshot {
                        venue_id: "polymarket".to_string(),
                        account_id: tracked
                            .map(|t| t.account_id.clone())
                            .unwrap_or_else(|| acct.clone()),
                        client_order_id: tracked.map(|t| t.client_order_id.clone()),
                        venue_order_id: vid,
                        instrument_id: tracked.map(|t| t.instrument_id.clone()).unwrap_or_default(),
                        side: tracked.map(|t| t.side).unwrap_or(Side::Buy),
                        price: tracked.map(|t| t.price).unwrap_or(Decimal::ZERO),
                        original_qty: tracked.map(|t| t.quantity).unwrap_or(Decimal::ZERO),
                        filled_qty: Decimal::ZERO,
                        state: UnifiedOrderState::Acknowledged,
                        updated_at_ms: ts,
                    }
                })
                .collect())
        })
    }

    fn query_balances(
        &self,
        account_id: &str,
    ) -> BoxFuture<'_, Result<VenueBalanceSnapshot, CoreError>> {
        let acct = account_id.to_string();
        Box::pin(async move {
            let avail = self.live.balance().await?;
            let locked_usd: Decimal = self
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .vid_to_order
                .values()
                .filter(|o| o.account_id == acct && o.side == Side::Buy)
                .map(|o| o.price * o.quantity)
                .sum();
            Ok(VenueBalanceSnapshot {
                venue_id: "polymarket".to_string(),
                account_id: acct,
                venue_available_usd: avail,
                venue_locked_usd: locked_usd,
                venue_total_usd: avail + locked_usd,
                observed_at_ms: now_ms(),
            })
        })
    }

    fn query_positions(
        &self,
        _account_id: &str,
    ) -> BoxFuture<'_, Result<Vec<VenuePositionSnapshot>, CoreError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn poll_reports(
        &self,
        account_id: &str,
        since_seq: u64,
    ) -> BoxFuture<'_, Result<Vec<ExecutionReport>, CoreError>> {
        let acct = account_id.to_string();
        Box::pin(async move {
            let _ = self.sync_snapshot_trades(&acct).await?;
            let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            Ok(st
                .reports
                .iter()
                .filter(|r| r.account_id == acct && r.seq > since_seq)
                .cloned()
                .collect())
        })
    }

    fn reconcile(
        &self,
        account_id: &str,
    ) -> BoxFuture<'_, Result<VenueReconcileSnapshot, CoreError>> {
        let acct = account_id.to_string();
        Box::pin(async move {
            let _ = self.sync_snapshot_trades(&acct).await?;
            let open_orders = self.query_open_orders(&acct).await?;
            let balances = self.query_balances(&acct).await?;
            let latest_seq = self
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .next_seq;
            Ok(VenueReconcileSnapshot {
                venue_id: "polymarket".to_string(),
                account_id: acct,
                open_orders,
                balances,
                positions: Vec::new(),
                latest_seq,
                observed_at_ms: now_ms(),
            })
        })
    }

    fn recover(
        &self,
        account_id: &str,
        since_seq: u64,
    ) -> BoxFuture<'_, Result<Vec<ExecutionReport>, CoreError>> {
        self.poll_reports(account_id, since_seq)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polymarket_order_type_mapping_and_plugin_rules_match_contract() {
        assert_eq!(
            fill_policy_for(UnifiedOrderType::FillAndKill),
            FillPolicy::Taker
        );
        assert_eq!(
            fill_policy_for(UnifiedOrderType::FillOrKill),
            FillPolicy::Taker
        );
        assert_eq!(
            fill_policy_for(UnifiedOrderType::LimitGtc),
            FillPolicy::Maker
        );
        assert_eq!(
            fill_policy_for(UnifiedOrderType::LimitPostOnly),
            FillPolicy::Maker
        );

        let plugin = PolymarketPlugin::new();
        let rules = plugin.instrument_rules("123456", 1_000).unwrap();
        assert_eq!(rules.submission.min_order_size, Decimal::from(5));
        assert_eq!(rules.submission.quantity_step, Decimal::ONE);
        assert_eq!(rules.rule_version.as_str(), "polymarket:clob:v1");
    }
}
