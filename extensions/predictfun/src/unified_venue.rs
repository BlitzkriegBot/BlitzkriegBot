//! Concrete `ExecutionVenue` adapter for predict.fun (`PredictFunExecutionVenue`).
//!
//! Bridges `UnifiedExecutionKernel` directly to `PredictRest` + `OrderSigner`
//! over the market-agnostic
//! `blitzkrieg_bk_contract::unified_execution::venue::ExecutionVenue` contract.
//!
//! Guarantees:
//! - Enforces integer share quantities (`>= 1`, zero fractional part) before signing.
//! - Signs EIP-712 limit orders using the venue's cached market contract & fee rate.
//! - Delegates `instrument_rules()` and `capabilities()` to `PredictFunPlugin`.
//! - Converts cumulative `amountFilled` order watermarks into idempotent delta
//!   `ExecutionReportKind::Fill` events with deterministic `ExecutionId`s.

use crate::error::into_core_error;
use crate::plugin::PredictFunPlugin;
use crate::rest::PredictRest;
use crate::signing::{OrderSigner, exchange_address};
use crate::types::PredictOrder;
use blitzkrieg_bk_contract::net::now_ms;
use blitzkrieg_bk_contract::plugin::{BoxFuture, MarketPlugin};
use blitzkrieg_bk_contract::types::{CoreError, CoreErrorCode, Side};
use blitzkrieg_bk_contract::unified_execution::events::{
    CancelCommandAck, CancelOrderCommand, ExecutionReport, ExecutionReportKind, PlaceCommandAck,
    PlaceOrderCommand, VenueBalanceSnapshot,
};
use blitzkrieg_bk_contract::unified_execution::ids::{
    ClientOrderId, ExecutionId, ExternalOrderId, OrderLookupKey,
};
use blitzkrieg_bk_contract::unified_execution::rules::{InstrumentTradingRules, VenueCapabilities};
use blitzkrieg_bk_contract::unified_execution::state_machine::UnifiedOrderState;
use blitzkrieg_bk_contract::unified_execution::venue::{
    ExecutionVenue, VenueOrderSnapshot, VenuePositionSnapshot, VenueReconcileSnapshot,
};
use rust_decimal::Decimal;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
struct TokenIdentity {
    verifying_contract: &'static str,
    fee_rate_bps: u64,
}

#[derive(Debug, Clone)]
struct TrackedOrder {
    account_id: String,
    client_order_id: ClientOrderId,
    order_hash: String,
    filled_so_far: Decimal,
}

#[derive(Debug, Default)]
struct VenueState {
    next_seq: u64,
    cid_to_vid: HashMap<ClientOrderId, ExternalOrderId>,
    vid_to_order: HashMap<ExternalOrderId, TrackedOrder>,
    hash_to_vid: HashMap<String, ExternalOrderId>,
    token_identities: HashMap<String, TokenIdentity>,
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
            venue_id: "predictfun".to_string(),
            account_id,
            client_order_id,
            ts_ms,
            kind,
        });
    }
}

fn venue_order_id(o: &PredictOrder) -> Option<String> {
    o.id.clone().or_else(|| o.order_hash.clone())
}

fn map_predict_state(o: &PredictOrder) -> UnifiedOrderState {
    let filled = o.amount_filled.unwrap_or(Decimal::ZERO);
    match o.status.as_deref().map(str::to_ascii_uppercase).as_deref() {
        Some("CANCELLED" | "CANCELED") => UnifiedOrderState::Cancelled,
        Some("EXPIRED") => UnifiedOrderState::Expired,
        Some("FILLED" | "MATCHED") => UnifiedOrderState::Filled,
        _ if filled > Decimal::ZERO && o.shares > Decimal::ZERO && filled >= o.shares => {
            UnifiedOrderState::Filled
        }
        _ if filled > Decimal::ZERO => UnifiedOrderState::PartiallyFilled,
        _ => UnifiedOrderState::Acknowledged,
    }
}

/// Concrete `ExecutionVenue` backed by `PredictRest` and `OrderSigner`.
pub struct PredictFunExecutionVenue {
    client: Arc<PredictRest>,
    signer: Arc<OrderSigner>,
    plugin: PredictFunPlugin,
    state: Mutex<VenueState>,
}

impl std::fmt::Debug for PredictFunExecutionVenue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PredictFunExecutionVenue")
            .field("venue_id", &"predictfun")
            .field("client", &self.client)
            .finish()
    }
}

impl PredictFunExecutionVenue {
    pub fn new(client: Arc<PredictRest>, signer: Arc<OrderSigner>) -> Self {
        Self {
            client,
            signer,
            plugin: PredictFunPlugin::new(),
            state: Mutex::new(VenueState::default()),
        }
    }

    async fn resolve_token_identity(&self, token_id: &str) -> Result<TokenIdentity, CoreError> {
        if let Some(hit) = self
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .token_identities
            .get(token_id)
            .cloned()
        {
            return Ok(hit);
        }
        let market = self
            .client
            .market(token_id)
            .await
            .map_err(|e| into_core_error(&e))?;
        let identity = TokenIdentity {
            verifying_contract: exchange_address(market.is_neg_risk, market.is_yield_bearing),
            fee_rate_bps: market.fee_rate_bps,
        };
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .token_identities
            .insert(token_id.to_string(), identity.clone());
        Ok(identity)
    }

    async fn sync_watermark_fills(&self, account_id: &str) -> Result<Vec<PredictOrder>, CoreError> {
        let orders = self
            .client
            .orders(None)
            .await
            .map_err(|e| into_core_error(&e))?;
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        for o in &orders {
            let Some(row_id) = venue_order_id(o) else {
                continue;
            };
            let vid = ExternalOrderId::new(row_id.clone());
            let resolved_vid = if st.vid_to_order.contains_key(&vid) {
                Some(vid)
            } else {
                o.order_hash
                    .as_deref()
                    .and_then(|h| st.hash_to_vid.get(h).cloned())
            };
            let Some(key_vid) = resolved_vid else {
                continue;
            };
            let cumulative = o.amount_filled.unwrap_or(Decimal::ZERO);
            let mut emit = None;
            if let Some(tracked) = st.vid_to_order.get_mut(&key_vid)
                && tracked.account_id == account_id
                && cumulative > tracked.filled_so_far
            {
                let delta = cumulative - tracked.filled_so_far;
                tracked.filled_so_far = cumulative;
                if delta > Decimal::ZERO && o.price > Decimal::ZERO {
                    emit = Some((
                        tracked.account_id.clone(),
                        tracked.client_order_id.clone(),
                        tracked.order_hash.clone(),
                        delta,
                    ));
                }
            }
            if let Some((acct, cid, _hash, delta)) = emit {
                let ts_ms = o.timestamp.unwrap_or_else(now_ms);
                st.push_report(
                    acct,
                    cid,
                    ts_ms,
                    ExecutionReportKind::Fill {
                        venue_order_id: Some(key_vid),
                        execution_id: ExecutionId::new(format!(
                            "predictfun:fill:{row_id}:{cumulative}"
                        )),
                        fill_price: o.price,
                        fill_qty: delta,
                        fee_usd: Decimal::ZERO,
                        is_maker: true,
                    },
                );
            }
        }
        Ok(orders)
    }
}

impl ExecutionVenue for PredictFunExecutionVenue {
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
                        "predictfun requires integer share quantity >= 1, got {}",
                        cmd.quantity
                    ),
                ));
            }
            let identity = self.resolve_token_identity(&cmd.instrument_id).await?;
            let side_buy = cmd.side == Side::Buy;
            let (body, order_hash) = self
                .signer
                .sign_limit_order(
                    &cmd.instrument_id,
                    cmd.price,
                    cmd.quantity,
                    side_buy,
                    identity.fee_rate_bps,
                    identity.verifying_contract,
                )
                .await
                .map_err(|e| {
                    CoreError::new(
                        CoreErrorCode::InvalidParams,
                        format!("predictfun order signing failed: {e}"),
                    )
                })?;
            let placed = self
                .client
                .place_order(body)
                .await
                .map_err(|e| into_core_error(&e))?;
            let vid = ExternalOrderId::new(placed.venue_id);
            let ts = now_ms();
            {
                let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                st.cid_to_vid
                    .insert(cmd.client_order_id.clone(), vid.clone());
                st.hash_to_vid.insert(order_hash.clone(), vid.clone());
                st.vid_to_order.insert(
                    vid.clone(),
                    TrackedOrder {
                        account_id: cmd.account_id.clone(),
                        client_order_id: cmd.client_order_id.clone(),
                        order_hash,
                        filled_so_far: Decimal::ZERO,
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
                        "cannot cancel {}: missing predictfun venue_order_id mapping",
                        cmd.client_order_id
                    ),
                ));
            };
            self.client
                .cancel_orders(&[vid.as_str()])
                .await
                .map_err(|e| into_core_error(&e))?;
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
            let orders = self
                .client
                .orders(None)
                .await
                .map_err(|e| into_core_error(&e))?;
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
            Ok(orders
                .into_iter()
                .find(|o| venue_order_id(o).as_deref() == Some(vid.as_str()))
                .map(|o| {
                    let tracked = st.vid_to_order.get(&vid);
                    let side = if o
                        .side
                        .as_deref()
                        .is_some_and(|s| s.eq_ignore_ascii_case("SELL"))
                    {
                        Side::Sell
                    } else {
                        Side::Buy
                    };
                    let state = map_predict_state(&o);
                    VenueOrderSnapshot {
                        venue_id: "predictfun".to_string(),
                        account_id: tracked.map(|t| t.account_id.clone()).unwrap_or_default(),
                        client_order_id: tracked.map(|t| t.client_order_id.clone()),
                        venue_order_id: vid,
                        instrument_id: o.token_id,
                        side,
                        price: o.price,
                        original_qty: o.shares,
                        filled_qty: o.amount_filled.unwrap_or(Decimal::ZERO),
                        state,
                        updated_at_ms: o.timestamp.unwrap_or(ts),
                    }
                }))
        })
    }

    fn query_open_orders(
        &self,
        account_id: &str,
    ) -> BoxFuture<'_, Result<Vec<VenueOrderSnapshot>, CoreError>> {
        let acct = account_id.to_string();
        Box::pin(async move {
            let orders = self
                .client
                .orders(None)
                .await
                .map_err(|e| into_core_error(&e))?;
            let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let ts = now_ms();
            Ok(orders
                .into_iter()
                .filter(|o| !o.is_terminal())
                .filter_map(|o| {
                    let vid = ExternalOrderId::new(venue_order_id(&o)?);
                    let tracked = st.vid_to_order.get(&vid);
                    let side = if o
                        .side
                        .as_deref()
                        .is_some_and(|s| s.eq_ignore_ascii_case("SELL"))
                    {
                        Side::Sell
                    } else {
                        Side::Buy
                    };
                    let state = map_predict_state(&o);
                    Some(VenueOrderSnapshot {
                        venue_id: "predictfun".to_string(),
                        account_id: tracked
                            .map(|t| t.account_id.clone())
                            .unwrap_or_else(|| acct.clone()),
                        client_order_id: tracked.map(|t| t.client_order_id.clone()),
                        venue_order_id: vid,
                        instrument_id: o.token_id,
                        side,
                        price: o.price,
                        original_qty: o.shares,
                        filled_qty: o.amount_filled.unwrap_or(Decimal::ZERO),
                        state,
                        updated_at_ms: o.timestamp.unwrap_or(ts),
                    })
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
            let bal = self
                .client
                .balance()
                .await
                .map_err(|e| into_core_error(&e))?;
            let open = self
                .client
                .orders(None)
                .await
                .map_err(|e| into_core_error(&e))?;
            let locked_usd: Decimal = open
                .iter()
                .filter(|o| {
                    !o.is_terminal()
                        && !o
                            .side
                            .as_deref()
                            .is_some_and(|s| s.eq_ignore_ascii_case("SELL"))
                })
                .map(|o| {
                    let rem =
                        (o.shares - o.amount_filled.unwrap_or(Decimal::ZERO)).max(Decimal::ZERO);
                    rem * o.price
                })
                .sum();
            Ok(VenueBalanceSnapshot {
                venue_id: "predictfun".to_string(),
                account_id: acct,
                venue_available_usd: bal.balance,
                venue_locked_usd: locked_usd,
                venue_total_usd: bal.balance + locked_usd,
                observed_at_ms: now_ms(),
            })
        })
    }

    fn query_positions(
        &self,
        account_id: &str,
    ) -> BoxFuture<'_, Result<Vec<VenuePositionSnapshot>, CoreError>> {
        let acct = account_id.to_string();
        Box::pin(async move {
            let positions = self
                .client
                .positions()
                .await
                .map_err(|e| into_core_error(&e))?;
            let ts = now_ms();
            Ok(positions
                .into_iter()
                .filter_map(|p| {
                    let qty = p.signed_shares();
                    if qty.is_zero() {
                        return None;
                    }
                    Some(VenuePositionSnapshot {
                        venue_id: "predictfun".to_string(),
                        account_id: acct.clone(),
                        instrument_id: p.token_id,
                        quantity: qty,
                        avg_entry_price: p.avg_entry_price,
                        observed_at_ms: ts,
                    })
                })
                .collect())
        })
    }

    fn poll_reports(
        &self,
        account_id: &str,
        since_seq: u64,
    ) -> BoxFuture<'_, Result<Vec<ExecutionReport>, CoreError>> {
        let acct = account_id.to_string();
        Box::pin(async move {
            let _ = self.sync_watermark_fills(&acct).await?;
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
            let _ = self.sync_watermark_fills(&acct).await?;
            let open_orders = self.query_open_orders(&acct).await?;
            let balances = self.query_balances(&acct).await?;
            let positions = self.query_positions(&acct).await?;
            let latest_seq = self
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .next_seq;
            Ok(VenueReconcileSnapshot {
                venue_id: "predictfun".to_string(),
                account_id: acct,
                open_orders,
                balances,
                positions,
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
    use crate::rest::RestConfig;
    use blitzkrieg_bk_contract::unified_execution::ids::{CommandId, RuleVersionId};
    use blitzkrieg_bk_contract::unified_execution::rules::{OrderSemantic, UnifiedOrderType};
    use std::str::FromStr;

    #[tokio::test]
    async fn predictfun_unified_venue_enforces_rules_and_rejects_fractional_qty() {
        let client = Arc::new(PredictRest::new(RestConfig::default(), None).unwrap());
        // Deterministic throwaway test key (never holds funds).
        let signer = Arc::new(
            OrderSigner::from_hex_key(
                "0x0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            )
            .unwrap(),
        );
        let venue = PredictFunExecutionVenue::new(client, signer);

        let rules = venue.instrument_rules("tok-pf-1", 1_000).unwrap();
        assert_eq!(rules.submission.quantity_step, Decimal::ONE);
        assert_eq!(rules.rule_version.as_str(), "predictfun:clob:v1");
        assert_eq!(venue.venue_id(), "predictfun");

        let bad_cmd = PlaceOrderCommand {
            command_id: CommandId::new("pf-cmd-bad"),
            client_order_id: ClientOrderId::new("pf-cid-bad"),
            account_id: "acct-pf".to_string(),
            instrument_id: "tok-pf-1".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: Decimal::from_str("0.50").unwrap(),
            quantity: Decimal::from_str("3.25").unwrap(),
            semantic: OrderSemantic::Open,
            rule_version: RuleVersionId::new("predictfun:clob:v1"),
            created_at_ms: 1_000,
        };
        let err = venue.place_order(bad_cmd).await.unwrap_err();
        assert_eq!(err.code, CoreErrorCode::InvalidParams);
    }
}
