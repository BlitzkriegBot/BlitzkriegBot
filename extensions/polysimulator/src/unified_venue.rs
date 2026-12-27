//! Concrete `ExecutionVenue` adapter for PolySimulator (`PolySimExecutionVenue`).
//!
//! Bridges `UnifiedExecutionKernel` directly to `PolySimRest` over the
//! market-agnostic `blitzkrieg_bk_contract::unified_execution::venue::ExecutionVenue`
//! contract without leaking any exchange wire details into Core.
//!
//! Guarantees:
//! - Enforces integer share quantities before wire serialization (`1e6`-scaled).
//! - Delegates `instrument_rules()` and `capabilities()` to `PolySimulatorPlugin`.
//! - Converts instant `matched` POST acks and `FILLED` order sweeps into
//!   idempotent `ExecutionReport` events with monotonic sequence numbers.
//! - Reports spendable venue cash (`BalanceBody::balance`), never equity, on
//!   balance/reconcile snapshots.

use crate::error::into_core_error;
use crate::plugin::PolySimulatorPlugin;
use crate::rest::PolySimRest;
use crate::types::PlaceOrderBody;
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
use blitzkrieg_bk_contract::unified_execution::rules::{
    InstrumentTradingRules, UnifiedOrderType, VenueCapabilities,
};
use blitzkrieg_bk_contract::unified_execution::state_machine::UnifiedOrderState;
use blitzkrieg_bk_contract::unified_execution::venue::{
    ExecutionVenue, VenueOrderSnapshot, VenuePositionSnapshot, VenueReconcileSnapshot,
};
use rust_decimal::Decimal;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

const TAKER_FEE_RATE: Decimal = Decimal::from_parts(7, 0, 0, false, 2);

fn official_taker_fee_usd(price: Decimal, shares: Decimal) -> Decimal {
    if price <= Decimal::ZERO || price >= Decimal::ONE || shares <= Decimal::ZERO {
        return Decimal::ZERO;
    }
    (shares * TAKER_FEE_RATE * price * (Decimal::ONE - price)).round_dp(6)
}

fn place_body_for(side: Side, price: Decimal, shares: Decimal, token_id: &str) -> PlaceOrderBody {
    let scale = Decimal::from(1_000_000u64);
    let (maker_amount, taker_amount) = match side {
        Side::Buy => (price * shares, shares),
        Side::Sell => (shares, price * shares),
    };
    PlaceOrderBody {
        token_id: token_id.to_string(),
        side: match side {
            Side::Buy => "BUY".to_string(),
            Side::Sell => "SELL".to_string(),
        },
        maker_amount: (maker_amount * scale).trunc().to_string(),
        taker_amount: (taker_amount * scale).trunc().to_string(),
    }
}

fn matched_fill_price_and_size(
    cmd: &PlaceOrderCommand,
    making_amount: Option<&str>,
    taking_amount: Option<&str>,
) -> (Decimal, Decimal) {
    let scale = Decimal::from(1_000_000u64);
    let parsed = making_amount
        .and_then(|m| m.trim().parse::<Decimal>().ok())
        .zip(taking_amount.and_then(|t| t.trim().parse::<Decimal>().ok()));
    if let Some((making, taking)) = parsed
        && making > Decimal::ZERO
        && taking > Decimal::ZERO
    {
        let (price, size) = match cmd.side {
            Side::Buy => (making / taking, taking / scale),
            Side::Sell => (taking / making, making / scale),
        };
        if price > Decimal::ZERO && price < Decimal::ONE && size > Decimal::ZERO {
            return (price, size);
        }
    }
    (cmd.price, cmd.quantity)
}

#[derive(Debug, Clone)]
struct TrackedOrder {
    account_id: String,
    client_order_id: ClientOrderId,
    price: Decimal,
    quantity: Decimal,
    is_maker: bool,
}

#[derive(Debug, Default)]
struct VenueState {
    next_seq: u64,
    cid_to_vid: HashMap<ClientOrderId, ExternalOrderId>,
    vid_to_order: HashMap<ExternalOrderId, TrackedOrder>,
    seen_fill_vids: HashSet<String>,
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
            venue_id: "polysimulator".to_string(),
            account_id,
            client_order_id,
            ts_ms,
            kind,
        });
    }
}

/// Concrete `ExecutionVenue` backed by `PolySimRest`.
pub struct PolySimExecutionVenue {
    client: Arc<PolySimRest>,
    plugin: PolySimulatorPlugin,
    state: Mutex<VenueState>,
}

impl std::fmt::Debug for PolySimExecutionVenue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PolySimExecutionVenue")
            .field("venue_id", &"polysimulator")
            .field("client", &self.client)
            .finish()
    }
}

impl PolySimExecutionVenue {
    pub fn new(client: Arc<PolySimRest>) -> Self {
        Self {
            client,
            plugin: PolySimulatorPlugin::new(),
            state: Mutex::new(VenueState::default()),
        }
    }

    async fn sync_filled_reports(&self, account_id: &str) -> Result<(), CoreError> {
        let has_tracked = self
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .vid_to_order
            .values()
            .any(|o| o.account_id == account_id);
        if !has_tracked {
            return Ok(());
        }
        let filled = self
            .client
            .filled_orders()
            .await
            .map_err(|e| into_core_error(&e))?;
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        for o in filled {
            let vid_str = o.venue_id();
            if st.seen_fill_vids.contains(&vid_str) {
                continue;
            }
            let vid = ExternalOrderId::new(vid_str.clone());
            let Some(tracked) = st.vid_to_order.get(&vid).cloned() else {
                continue;
            };
            if tracked.account_id != account_id {
                continue;
            }
            let price = o.fill_price.unwrap_or(tracked.price);
            let qty = o.quantity.unwrap_or(tracked.quantity);
            if qty <= Decimal::ZERO || price <= Decimal::ZERO || price >= Decimal::ONE {
                continue;
            }
            let ts_ms = o
                .filled_at
                .as_deref()
                .and_then(crate::types::iso_to_ms)
                .unwrap_or_else(now_ms);
            let fee_usd = if tracked.is_maker {
                Decimal::ZERO
            } else {
                official_taker_fee_usd(price, qty)
            };
            st.seen_fill_vids.insert(vid_str.clone());
            st.push_report(
                tracked.account_id,
                tracked.client_order_id,
                ts_ms,
                ExecutionReportKind::Fill {
                    venue_order_id: Some(vid),
                    execution_id: ExecutionId::new(format!("polysim:fill:{vid_str}")),
                    fill_price: price,
                    fill_qty: qty,
                    fee_usd,
                    is_maker: tracked.is_maker,
                },
            );
        }
        Ok(())
    }
}

impl ExecutionVenue for PolySimExecutionVenue {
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
                        "polysimulator requires integer share quantity >= 1, got {}",
                        cmd.quantity
                    ),
                ));
            }
            let body = place_body_for(cmd.side, cmd.price, cmd.quantity, &cmd.instrument_id);
            let ack = self
                .client
                .place_order(&body)
                .await
                .map_err(|e| into_core_error(&e))?;
            let vid_str = ack.venue_id();
            let vid = ExternalOrderId::new(vid_str.clone());
            let ts = now_ms();
            let crossed = ack.status.as_deref() == Some("matched");

            {
                let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                st.cid_to_vid
                    .insert(cmd.client_order_id.clone(), vid.clone());
                st.vid_to_order.insert(
                    vid.clone(),
                    TrackedOrder {
                        account_id: cmd.account_id.clone(),
                        client_order_id: cmd.client_order_id.clone(),
                        price: cmd.price,
                        quantity: cmd.quantity,
                        is_maker: !crossed,
                    },
                );
                st.push_report(
                    cmd.account_id.clone(),
                    cmd.client_order_id.clone(),
                    ts,
                    ExecutionReportKind::Acknowledged {
                        venue_order_id: vid.clone(),
                    },
                );

                if crossed {
                    let (fill_price, fill_qty) = matched_fill_price_and_size(
                        &cmd,
                        ack.making_amount.as_deref(),
                        ack.taking_amount.as_deref(),
                    );
                    let fee_usd = official_taker_fee_usd(fill_price, fill_qty);
                    st.seen_fill_vids.insert(vid_str.clone());
                    st.push_report(
                        cmd.account_id.clone(),
                        cmd.client_order_id.clone(),
                        ts,
                        ExecutionReportKind::Fill {
                            venue_order_id: Some(vid.clone()),
                            execution_id: ExecutionId::new(format!("polysim:fill:{vid_str}")),
                            fill_price,
                            fill_qty,
                            fee_usd,
                            is_maker: false,
                        },
                    );
                }
            }

            // PolySimulator has no native FAK flag: if a FillAndKill order rested
            // `live`, cancel it immediately so it never sits on the book.
            if !crossed
                && matches!(
                    cmd.order_type,
                    UnifiedOrderType::FillAndKill | UnifiedOrderType::FillOrKill
                )
                && let Ok(true) = self.client.cancel_order_confirmed(&vid_str).await
            {
                let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                st.push_report(
                    cmd.account_id,
                    cmd.client_order_id.clone(),
                    now_ms(),
                    ExecutionReportKind::CancelCommandAcknowledged {
                        venue_order_id: Some(vid.clone()),
                        reason: "fak_unfilled_resting_cancelled".to_string(),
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
                        "cannot cancel {}: missing venue_order_id mapping",
                        cmd.client_order_id
                    ),
                ));
            };
            let confirmed_cancelled = self
                .client
                .cancel_order_confirmed(vid.as_str())
                .await
                .map_err(|e| into_core_error(&e))?;
            let ts = now_ms();
            if confirmed_cancelled {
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
            let open = self
                .client
                .open_orders()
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
            Ok(open
                .into_iter()
                .find(|o| o.venue_id() == vid.as_str())
                .map(|o| {
                    let tracked = st.vid_to_order.get(&vid);
                    let side = match o.side.as_deref().map(str::to_ascii_uppercase).as_deref() {
                        Some("SELL") => Side::Sell,
                        _ => Side::Buy,
                    };
                    VenueOrderSnapshot {
                        venue_id: "polysimulator".to_string(),
                        account_id: tracked.map(|t| t.account_id.clone()).unwrap_or_default(),
                        client_order_id: tracked.map(|t| t.client_order_id.clone()),
                        venue_order_id: vid,
                        instrument_id: o.market_id,
                        side,
                        price: o.limit_price.unwrap_or(Decimal::ZERO),
                        original_qty: o.quantity.unwrap_or(Decimal::ZERO),
                        filled_qty: Decimal::ZERO,
                        state: UnifiedOrderState::Acknowledged,
                        updated_at_ms: ts,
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
            let open = self
                .client
                .open_orders()
                .await
                .map_err(|e| into_core_error(&e))?;
            let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let ts = now_ms();
            Ok(open
                .into_iter()
                .map(|o| {
                    let vid = ExternalOrderId::new(o.venue_id());
                    let tracked = st.vid_to_order.get(&vid);
                    let side = match o.side.as_deref().map(str::to_ascii_uppercase).as_deref() {
                        Some("SELL") => Side::Sell,
                        _ => Side::Buy,
                    };
                    VenueOrderSnapshot {
                        venue_id: "polysimulator".to_string(),
                        account_id: tracked
                            .map(|t| t.account_id.clone())
                            .unwrap_or_else(|| acct.clone()),
                        client_order_id: tracked.map(|t| t.client_order_id.clone()),
                        venue_order_id: vid,
                        instrument_id: o.market_id,
                        side,
                        price: o.limit_price.unwrap_or(Decimal::ZERO),
                        original_qty: o.quantity.unwrap_or(Decimal::ZERO),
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
            let bal = self
                .client
                .balance()
                .await
                .map_err(|e| into_core_error(&e))?;
            let open = self
                .client
                .open_orders()
                .await
                .map_err(|e| into_core_error(&e))?;
            let locked_usd: Decimal = open
                .iter()
                .filter(|o| {
                    o.side.as_deref().map(str::to_ascii_uppercase).as_deref() != Some("SELL")
                })
                .filter_map(|o| Some(o.limit_price? * o.quantity?))
                .sum();
            Ok(VenueBalanceSnapshot {
                venue_id: "polysimulator".to_string(),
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
            self.sync_filled_reports(&acct).await?;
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
            self.sync_filled_reports(&acct).await?;
            let open_orders = self.query_open_orders(&acct).await?;
            let balances = self.query_balances(&acct).await?;
            let latest_seq = self
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .next_seq;
            Ok(VenueReconcileSnapshot {
                venue_id: "polysimulator".to_string(),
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
    use crate::rest::{Credentials, RestConfig};
    use blitzkrieg_bk_contract::unified_execution::ids::{CommandId, RuleVersionId};
    use blitzkrieg_bk_contract::unified_execution::rules::OrderSemantic;
    use std::str::FromStr;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_mock_polysim_server() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let body = if first_line.starts_with("POST /v1/order") {
                        r#"{"orderID":9001,"status":"matched","makingAmount":"5000000","takingAmount":"10000000","tradeIDs":["9001"],"errorMsg":""}"#
                    } else if first_line.starts_with("DELETE /v1/order") {
                        r#"{"canceled":["9001"],"not_canceled":{}}"#
                    } else if first_line.starts_with("GET /v1/orders?status=PENDING")
                        || first_line.starts_with("GET /v1/orders?status=FILLED")
                    {
                        r#"{"orders":[],"has_more":false}"#
                    } else if first_line.starts_with("GET /v1/account/balance") {
                        r#"{"balance":"995.00","currency":"USDC","total_value":"1000.00","unrealized_pnl":"0.00"}"#
                    } else {
                        r#"{}"#
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        format!("http://{}", addr)
    }

    #[tokio::test]
    async fn polysim_unified_venue_enforces_integer_qty_and_maps_matched_fill_and_reconcile() {
        let base_url = spawn_mock_polysim_server().await;
        let cfg = RestConfig {
            base_url,
            no_proxy: true,
            ..Default::default()
        };
        let client = Arc::new(
            PolySimRest::new(
                cfg,
                Some(Credentials {
                    api_key: "synthetic-test-key".to_string(),
                }),
            )
            .unwrap(),
        );
        let venue = PolySimExecutionVenue::new(client);

        // Plugin rules enforce integer step=1.
        let rules = venue.instrument_rules("tok-btc-up", 1_000).unwrap();
        assert_eq!(rules.submission.quantity_step, Decimal::ONE);
        assert_eq!(rules.rule_version.as_str(), "polysimulator:clob:v1");

        // Fractional quantity rejected before wire dispatch.
        let bad_cmd = PlaceOrderCommand {
            command_id: CommandId::new("cmd-bad"),
            client_order_id: ClientOrderId::new("cid-bad"),
            account_id: "acct-sim".to_string(),
            instrument_id: "tok-btc-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: Decimal::from_str("0.50").unwrap(),
            quantity: Decimal::from_str("5.5").unwrap(),
            semantic: OrderSemantic::Open,
            rule_version: RuleVersionId::new("polysimulator:clob:v1"),
            created_at_ms: 1_000,
        };
        assert!(venue.place_order(bad_cmd).await.is_err());

        // Compliant 10-share buy hits mock HTTP server, produces Acknowledged + Fill.
        let ok_cmd = PlaceOrderCommand {
            command_id: CommandId::new("cmd-ok"),
            client_order_id: ClientOrderId::new("cid-ok"),
            account_id: "acct-sim".to_string(),
            instrument_id: "tok-btc-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: Decimal::from_str("0.50").unwrap(),
            quantity: Decimal::from(10),
            semantic: OrderSemantic::Open,
            rule_version: RuleVersionId::new("polysimulator:clob:v1"),
            created_at_ms: 1_010,
        };
        let ack = venue.place_order(ok_cmd).await.unwrap();
        assert_eq!(ack.venue_order_id.unwrap().as_str(), "9001");

        let reports = venue.poll_reports("acct-sim", 0).await.unwrap();
        assert_eq!(reports.len(), 2);
        assert!(matches!(
            reports[0].kind,
            ExecutionReportKind::Acknowledged { .. }
        ));
        assert!(matches!(
            reports[1].kind,
            ExecutionReportKind::Fill { fill_qty, .. } if fill_qty == Decimal::from(10)
        ));

        let rec = venue.reconcile("acct-sim").await.unwrap();
        assert_eq!(
            rec.balances.venue_available_usd,
            Decimal::from_str("995.00").unwrap()
        );
    }
}
