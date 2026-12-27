//! Market-agnostic `ExecutionVenue` trait contract.
//!
//! Both `SimulatedExchange` (Dry) and real venue adapters (Live: Polymarket,
//! Kalshi, PredictFun, etc.) implement this exact interface. Core interacts
//! exclusively through this contract and `ExecutionReport` events; it never
//! branches on simulated vs live execution internals.

use crate::plugin::BoxFuture;
use crate::types::{CoreError, CoreErrorCode, Side};
use crate::unified_execution::events::{
    CancelCommandAck, CancelOrderCommand, ExecutionReport, PlaceCommandAck, PlaceOrderCommand,
    ReplaceCommandAck, ReplaceOrderCommand, VenueBalanceSnapshot,
};
use crate::unified_execution::ids::{ClientOrderId, ExternalOrderId, OrderLookupKey};
use crate::unified_execution::permissions::AccountPermissions;
use crate::unified_execution::rules::{InstrumentTradingRules, VenueCapabilities};
use crate::unified_execution::state_machine::UnifiedOrderState;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::fmt::Debug;

/// Venue-side order snapshot returned by `query_order`, `query_open_orders`,
/// and `reconcile`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VenueOrderSnapshot {
    pub venue_id: String,
    pub account_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_order_id: Option<ClientOrderId>,
    pub venue_order_id: ExternalOrderId,
    pub instrument_id: String,
    pub side: Side,
    pub price: Decimal,
    pub original_qty: Decimal,
    pub filled_qty: Decimal,
    pub state: UnifiedOrderState,
    pub updated_at_ms: i64,
}

/// Venue-side position snapshot returned by `query_positions` and `reconcile`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VenuePositionSnapshot {
    pub venue_id: String,
    pub account_id: String,
    pub instrument_id: String,
    pub quantity: Decimal,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_entry_price: Option<Decimal>,
    pub observed_at_ms: i64,
}

/// Atomic reconciliation snapshot returned by `ExecutionVenue::reconcile`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VenueReconcileSnapshot {
    pub venue_id: String,
    pub account_id: String,
    pub open_orders: Vec<VenueOrderSnapshot>,
    pub balances: VenueBalanceSnapshot,
    pub positions: Vec<VenuePositionSnapshot>,
    pub latest_seq: u64,
    pub observed_at_ms: i64,
}

/// Market-agnostic execution venue contract implemented by both
/// `SimulatedExchange` and real exchange adapters.
///
/// Uses `BoxFuture` for object safety without adding async-trait dependencies.
/// Default implementations fail closed so unwired capabilities are explicit.
pub trait ExecutionVenue: Debug + Send + Sync {
    /// Stable venue identifier (e.g. `"polymarket"`, `"kalshi"`, `"sim_exchange"`).
    fn venue_id(&self) -> &str;

    /// Structural capabilities available for `account_id`.
    fn capabilities(&self, account_id: &str) -> VenueCapabilities {
        let _ = account_id;
        VenueCapabilities::default()
    }

    /// Independent account-level permissions (fail-closed by default).
    fn account_permissions(&self, account_id: &str) -> AccountPermissions {
        AccountPermissions {
            account_id: account_id.to_string(),
            venue_id: self.venue_id().to_string(),
            ..AccountPermissions::default()
        }
    }

    /// Active versioned trading rules for `instrument_id` at `now_ms`.
    /// Returning `None` fails closed: Core refuses new order submissions.
    fn instrument_rules(&self, instrument_id: &str, now_ms: i64) -> Option<InstrumentTradingRules> {
        let _ = (instrument_id, now_ms);
        None
    }

    fn place_order(
        &self,
        cmd: PlaceOrderCommand,
    ) -> BoxFuture<'_, Result<PlaceCommandAck, CoreError>>;

    fn cancel_order(
        &self,
        cmd: CancelOrderCommand,
    ) -> BoxFuture<'_, Result<CancelCommandAck, CoreError>>;

    /// Optional atomic order replacement; unsupported venues fail explicitly.
    fn replace_order(
        &self,
        cmd: ReplaceOrderCommand,
    ) -> BoxFuture<'_, Result<ReplaceCommandAck, CoreError>> {
        let _ = cmd;
        Box::pin(async {
            Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                "replace_order is not supported by this venue",
            ))
        })
    }

    fn query_order(
        &self,
        key: OrderLookupKey,
    ) -> BoxFuture<'_, Result<Option<VenueOrderSnapshot>, CoreError>>;

    fn query_open_orders(
        &self,
        account_id: &str,
    ) -> BoxFuture<'_, Result<Vec<VenueOrderSnapshot>, CoreError>>;

    fn query_balances(
        &self,
        account_id: &str,
    ) -> BoxFuture<'_, Result<VenueBalanceSnapshot, CoreError>>;

    fn query_positions(
        &self,
        account_id: &str,
    ) -> BoxFuture<'_, Result<Vec<VenuePositionSnapshot>, CoreError>>;

    /// Pull execution reports with `seq > since_seq` (stream/poll adapter seam).
    fn poll_reports(
        &self,
        account_id: &str,
        since_seq: u64,
    ) -> BoxFuture<'_, Result<Vec<ExecutionReport>, CoreError>>;

    /// Full reconciliation snapshot of open orders, balances, and positions.
    fn reconcile(
        &self,
        account_id: &str,
    ) -> BoxFuture<'_, Result<VenueReconcileSnapshot, CoreError>>;

    /// Recover missed execution reports after disconnect or process crash.
    fn recover(
        &self,
        account_id: &str,
        since_seq: u64,
    ) -> BoxFuture<'_, Result<Vec<ExecutionReport>, CoreError>>;
}
