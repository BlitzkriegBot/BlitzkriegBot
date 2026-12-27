//! Concrete `ExecutionVenue` adapter for Kalshi (`KalshiExecutionVenue`).
//!
//! Bridges `UnifiedExecutionKernel` directly to `KalshiRest` over the
//! market-agnostic `blitzkrieg_bk_contract::unified_execution::venue::ExecutionVenue`
//! contract without leaking any Kalshi-specific wire units into Core.
//!
//! Guarantees:
//! - Enforces integer share quantities (`>= 1`, zero fractional part) before dispatch.
//! - Maps `0..1` probabilities to Kalshi whole cents (`1..=99`) and `<ticker>` /
//!   `<ticker>:no` token IDs to Kalshi `(ticker, side_yes)`.
//! - Delegates `instrument_rules()` and `capabilities()` to `KalshiPlugin`.
//! - Converts Kalshi fills into idempotent `ExecutionReport` events with monotonic
//!   sequence numbers and published cent-rounded taker fees.

use crate::discovery::NO_SUFFIX;
use crate::error::into_core_error;
use crate::feed::cents_to_prob;
use crate::plugin::KalshiPlugin;
use crate::rest::{KalshiFill, KalshiRest};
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

fn prob_to_cents(price: Decimal) -> Result<u64, CoreError> {
    let cents = (price * Decimal::from(100)).round();
    if cents < Decimal::from(1) || cents > Decimal::from(99) {
        return Err(CoreError::new(
            CoreErrorCode::InvalidParams,
            format!("kalshi limit {price} does not map to 1..=99 cents"),
        ));
    }
    u64::try_from(cents).map_err(|_| {
        CoreError::new(
            CoreErrorCode::InvalidParams,
            "kalshi limit cents out of u64 range",
        )
    })
}

fn token_to_ticker_side(token_id: &str) -> Result<(String, bool), CoreError> {
    match token_id.strip_suffix(NO_SUFFIX) {
        Some(ticker) if !ticker.is_empty() => Ok((ticker.to_string(), false)),
        None if !token_id.is_empty() && !token_id.contains(':') => Ok((token_id.to_string(), true)),
        _ => Err(CoreError::new(
            CoreErrorCode::InvalidParams,
            format!("token id {token_id} is not a kalshi ticker"),
        )),
    }
}

fn fill_is_yes(fill: &KalshiFill) -> bool {
    if fill.yes_price_dollars.is_some() || fill.yes_price.is_some() {
        true
    } else {
        (fill.no_price_dollars.is_none() && fill.no_price.is_none())
            || fill.side.trim().eq_ignore_ascii_case("yes")
    }
}

fn fill_price_prob(fill: &KalshiFill) -> Option<Decimal> {
    if fill_is_yes(fill) {
        fill.yes_price_dollars
            .filter(|p| *p > Decimal::ZERO && *p < Decimal::ONE)
            .or_else(|| fill.yes_price.and_then(cents_to_prob))
    } else {
        fill.no_price_dollars
            .filter(|p| *p > Decimal::ZERO && *p < Decimal::ONE)
            .or_else(|| fill.no_price.and_then(cents_to_prob))
    }
}

fn kalshi_taker_fee_usd(price: Decimal, count: Decimal) -> Decimal {
    if price <= Decimal::ZERO || price >= Decimal::ONE || count <= Decimal::ZERO {
        return Decimal::ZERO;
    }
    let raw_cents =
        Decimal::new(7, 2) * count * price * (Decimal::ONE - price) * Decimal::ONE_HUNDRED;
    raw_cents.ceil() / Decimal::ONE_HUNDRED
}

fn map_kalshi_order_state(
    status: Option<&str>,
    filled: Decimal,
    original: Decimal,
) -> UnifiedOrderState {
    match status.map(str::to_ascii_lowercase).as_deref() {
        Some("canceled" | "cancelled") => UnifiedOrderState::Cancelled,
        Some("executed") => UnifiedOrderState::Filled,
        Some("expired") => UnifiedOrderState::Expired,
        _ if filled > Decimal::ZERO && original > Decimal::ZERO && filled >= original => {
            UnifiedOrderState::Filled
        }
        _ if filled > Decimal::ZERO => UnifiedOrderState::PartiallyFilled,
        _ => UnifiedOrderState::Acknowledged,
    }
}

#[derive(Debug, Clone)]
struct TrackedOrder {
    account_id: String,
    client_order_id: ClientOrderId,
    is_maker: bool,
}

#[derive(Debug, Default)]
struct VenueState {
    next_seq: u64,
    cid_to_vid: HashMap<ClientOrderId, ExternalOrderId>,
    vid_to_order: HashMap<ExternalOrderId, TrackedOrder>,
    seen_trade_ids: HashSet<String>,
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
            venue_id: "kalshi".to_string(),
            account_id,
            client_order_id,
            ts_ms,
            kind,
        });
    }
}

/// Concrete `ExecutionVenue` backed by `KalshiRest`.
pub struct KalshiExecutionVenue {
    client: Arc<KalshiRest>,
    plugin: KalshiPlugin,
    state: Mutex<VenueState>,
}

impl std::fmt::Debug for KalshiExecutionVenue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KalshiExecutionVenue")
            .field("venue_id", &"kalshi")
            .field("client", &self.client)
            .finish()
    }
}

impl KalshiExecutionVenue {
    pub fn new(client: Arc<KalshiRest>) -> Self {
        Self {
            client,
            plugin: KalshiPlugin::new(),
            state: Mutex::new(VenueState::default()),
        }
    }

    async fn sync_fill_reports(&self, account_id: &str) -> Result<(), CoreError> {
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
        let fills = self
            .client
            .fills(None)
            .await
            .map_err(|e| into_core_error(&e))?;
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        for fill in fills {
            if st.seen_trade_ids.contains(&fill.trade_id) {
                continue;
            }
            let vid = ExternalOrderId::new(fill.order_id.clone());
            let Some(tracked) = st.vid_to_order.get(&vid).cloned() else {
                continue;
            };
            if tracked.account_id != account_id {
                continue;
            }
            let Some(price) = fill_price_prob(&fill) else {
                continue;
            };
            if fill.count <= Decimal::ZERO {
                continue;
            }
            let ts_ms = fill
                .created_time
                .as_deref()
                .and_then(crate::discovery::close_time_to_ms)
                .unwrap_or_else(now_ms);
            let fee_usd = if tracked.is_maker {
                Decimal::ZERO
            } else {
                kalshi_taker_fee_usd(price, fill.count)
            };
            st.seen_trade_ids.insert(fill.trade_id.clone());
            st.push_report(
                tracked.account_id,
                tracked.client_order_id,
                ts_ms,
                ExecutionReportKind::Fill {
                    venue_order_id: Some(vid),
                    execution_id: ExecutionId::new(format!("kalshi:fill:{}", fill.trade_id)),
                    fill_price: price,
                    fill_qty: fill.count,
                    fee_usd,
                    is_maker: tracked.is_maker,
                },
            );
        }
        Ok(())
    }
}

impl ExecutionVenue for KalshiExecutionVenue {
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
                        "kalshi requires integer share quantity >= 1, got {}",
                        cmd.quantity
                    ),
                ));
            }
            let count = u64::try_from(cmd.quantity.trunc()).map_err(|_| {
                CoreError::new(
                    CoreErrorCode::InvalidParams,
                    format!("kalshi order quantity out of u64 range: {}", cmd.quantity),
                )
            })?;
            let (ticker, side_yes) = token_to_ticker_side(&cmd.instrument_id)?;
            let price_cents = prob_to_cents(cmd.price)?;
            let action_buy = cmd.side == Side::Buy;
            let (post_only, time_in_force) = match cmd.order_type {
                UnifiedOrderType::LimitPostOnly => (Some(true), None),
                UnifiedOrderType::FillAndKill | UnifiedOrderType::Market => {
                    (None, Some("immediate_or_cancel"))
                }
                UnifiedOrderType::FillOrKill => (None, Some("fill_or_kill")),
                UnifiedOrderType::LimitGtc => (None, None),
            };
            let ack = self
                .client
                .place_limit_order_with_policy(
                    &ticker,
                    side_yes,
                    action_buy,
                    count,
                    price_cents,
                    cmd.client_order_id.as_str(),
                    None,
                    post_only,
                    time_in_force,
                )
                .await
                .map_err(|e| into_core_error(&e))?;
            let vid = ExternalOrderId::new(ack.order_id);
            let ts = now_ms();
            let is_maker = matches!(
                cmd.order_type,
                UnifiedOrderType::LimitPostOnly | UnifiedOrderType::LimitGtc
            );
            {
                let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                st.cid_to_vid
                    .insert(cmd.client_order_id.clone(), vid.clone());
                st.vid_to_order.insert(
                    vid.clone(),
                    TrackedOrder {
                        account_id: cmd.account_id.clone(),
                        client_order_id: cmd.client_order_id.clone(),
                        is_maker,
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
                        "cannot cancel {}: missing kalshi venue_order_id mapping",
                        cmd.client_order_id
                    ),
                ));
            };
            let _ = self
                .client
                .cancel_order(vid.as_str())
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
            let open = self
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
            Ok(open
                .into_iter()
                .find(|o| o.order_id == vid.as_str())
                .map(|o| {
                    let tracked = st.vid_to_order.get(&vid);
                    let side_yes = !o.side.eq_ignore_ascii_case("no");
                    let instrument_id = if side_yes {
                        o.ticker.clone()
                    } else {
                        format!("{}{NO_SUFFIX}", o.ticker)
                    };
                    let side = if o.action.eq_ignore_ascii_case("sell") {
                        Side::Sell
                    } else {
                        Side::Buy
                    };
                    let price = if side_yes {
                        o.yes_price.and_then(cents_to_prob).unwrap_or(Decimal::ZERO)
                    } else {
                        o.no_price.and_then(cents_to_prob).unwrap_or(Decimal::ZERO)
                    };
                    let original = Decimal::from(o.count.max(0));
                    let remaining = Decimal::from(o.remaining_count.unwrap_or(0).max(0));
                    let filled = (original - remaining).max(Decimal::ZERO);
                    VenueOrderSnapshot {
                        venue_id: "kalshi".to_string(),
                        account_id: tracked.map(|t| t.account_id.clone()).unwrap_or_default(),
                        client_order_id: tracked.map(|t| t.client_order_id.clone()),
                        venue_order_id: vid,
                        instrument_id,
                        side,
                        price,
                        original_qty: original,
                        filled_qty: filled,
                        state: map_kalshi_order_state(o.status.as_deref(), filled, original),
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
                .orders(None)
                .await
                .map_err(|e| into_core_error(&e))?;
            let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let ts = now_ms();
            Ok(open
                .into_iter()
                .map(|o| {
                    let vid = ExternalOrderId::new(o.order_id);
                    let tracked = st.vid_to_order.get(&vid);
                    let side_yes = !o.side.eq_ignore_ascii_case("no");
                    let instrument_id = if side_yes {
                        o.ticker
                    } else {
                        format!("{}{NO_SUFFIX}", o.ticker)
                    };
                    let side = if o.action.eq_ignore_ascii_case("sell") {
                        Side::Sell
                    } else {
                        Side::Buy
                    };
                    let price = if side_yes {
                        o.yes_price.and_then(cents_to_prob).unwrap_or(Decimal::ZERO)
                    } else {
                        o.no_price.and_then(cents_to_prob).unwrap_or(Decimal::ZERO)
                    };
                    let original = Decimal::from(o.count.max(0));
                    let remaining = Decimal::from(o.remaining_count.unwrap_or(0).max(0));
                    let filled = (original - remaining).max(Decimal::ZERO);
                    VenueOrderSnapshot {
                        venue_id: "kalshi".to_string(),
                        account_id: tracked
                            .map(|t| t.account_id.clone())
                            .unwrap_or_else(|| acct.clone()),
                        client_order_id: tracked.map(|t| t.client_order_id.clone()),
                        venue_order_id: vid,
                        instrument_id,
                        side,
                        price,
                        original_qty: original,
                        filled_qty: filled,
                        state: map_kalshi_order_state(o.status.as_deref(), filled, original),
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
                .orders(None)
                .await
                .map_err(|e| into_core_error(&e))?;
            let locked_usd: Decimal = open
                .iter()
                .filter(|o| !o.action.eq_ignore_ascii_case("sell"))
                .filter_map(|o| {
                    let rem = Decimal::from(o.remaining_count?.max(0));
                    let side_yes = !o.side.eq_ignore_ascii_case("no");
                    let price = if side_yes {
                        o.yes_price.and_then(cents_to_prob)?
                    } else {
                        o.no_price.and_then(cents_to_prob)?
                    };
                    Some(rem * price)
                })
                .sum();
            Ok(VenueBalanceSnapshot {
                venue_id: "kalshi".to_string(),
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
            self.sync_fill_reports(&acct).await?;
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
            self.sync_fill_reports(&acct).await?;
            let open_orders = self.query_open_orders(&acct).await?;
            let balances = self.query_balances(&acct).await?;
            let latest_seq = self
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .next_seq;
            Ok(VenueReconcileSnapshot {
                venue_id: "kalshi".to_string(),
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
    use crate::rest::RestConfig;
    use blitzkrieg_bk_contract::unified_execution::ids::{CommandId, RuleVersionId};
    use blitzkrieg_bk_contract::unified_execution::rules::OrderSemantic;
    use std::str::FromStr;

    #[tokio::test]
    async fn kalshi_unified_venue_enforces_rules_and_rejects_fractional_qty() {
        let client = Arc::new(KalshiRest::new(RestConfig::default(), None).unwrap());
        let venue = KalshiExecutionVenue::new(client);

        let rules = venue.instrument_rules("KXBTC-26-OCT05", 1_000).unwrap();
        assert_eq!(rules.submission.quantity_step, Decimal::ONE);
        assert_eq!(rules.rule_version.as_str(), "kalshi:rest:v1");
        assert_eq!(venue.venue_id(), "kalshi");

        let bad_cmd = PlaceOrderCommand {
            command_id: CommandId::new("k-cmd-bad"),
            client_order_id: ClientOrderId::new("k-cid-bad"),
            account_id: "acct-k".to_string(),
            instrument_id: "KXBTC-26-OCT05".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: Decimal::from_str("0.52").unwrap(),
            quantity: Decimal::from_str("2.5").unwrap(),
            semantic: OrderSemantic::Open,
            rule_version: RuleVersionId::new("kalshi:rest:v1"),
            created_at_ms: 1_000,
        };
        let err = venue.place_order(bad_cmd).await.unwrap_err();
        assert_eq!(err.code, CoreErrorCode::InvalidParams);
    }

    #[test]
    fn kalshi_token_and_price_conversions_are_strict() {
        assert_eq!(
            token_to_ticker_side("KXBTC-26").unwrap(),
            ("KXBTC-26".to_string(), true)
        );
        assert_eq!(
            token_to_ticker_side("KXBTC-26:no").unwrap(),
            ("KXBTC-26".to_string(), false)
        );
        assert!(token_to_ticker_side("bad:suffix").is_err());
        assert_eq!(prob_to_cents(Decimal::new(43, 2)).unwrap(), 43);
        assert!(prob_to_cents(Decimal::ZERO).is_err());
        assert!(prob_to_cents(Decimal::ONE).is_err());
    }
}
