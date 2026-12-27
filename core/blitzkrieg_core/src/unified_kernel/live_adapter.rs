//! Live Venue Adapter bridging `UnifiedExecutionKernel` (`ExecutionVenue`) to
//! real exchange plugins (`MarketPlugin`) and live transport executors.
//!
//! Design guarantees (R6 rules & venue-separation requirements):
//! - Zero hardcoded venue trading rules or exchange SDKs in Core.
//! - `instrument_rules()` and `capabilities()` delegate directly to the
//!   registered `MarketPlugin` (fail-closed when the plugin returns `None`).
//! - Transport I/O is isolated behind `LiveVenueBridge`, keeping `Core`
//!   completely agnostic to Polymarket / Kalshi / PredictFun wire protocols.

use blitzkrieg_market_api::plugin::{BoxFuture, MarketPlugin};
use blitzkrieg_market_api::types::CoreError;
use blitzkrieg_market_api::unified_execution::events::{
    CancelCommandAck, CancelOrderCommand, ExecutionReport, PlaceCommandAck, PlaceOrderCommand,
    VenueBalanceSnapshot,
};
use blitzkrieg_market_api::unified_execution::ids::OrderLookupKey;
use blitzkrieg_market_api::unified_execution::rules::{InstrumentTradingRules, VenueCapabilities};
use blitzkrieg_market_api::unified_execution::venue::{
    ExecutionVenue, VenueOrderSnapshot, VenuePositionSnapshot, VenueReconcileSnapshot,
};
use std::fmt::Debug;
use std::sync::Arc;

/// Minimal async transport seam implemented by real exchange executors
/// (Polymarket, Kalshi, PredictFun) to plug into `LiveVenueAdapter`.
pub trait LiveVenueBridge: Debug + Send + Sync {
    fn place_order(
        &self,
        cmd: PlaceOrderCommand,
    ) -> BoxFuture<'_, Result<PlaceCommandAck, CoreError>>;

    fn cancel_order(
        &self,
        cmd: CancelOrderCommand,
    ) -> BoxFuture<'_, Result<CancelCommandAck, CoreError>>;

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

    fn poll_reports(
        &self,
        account_id: &str,
        since_seq: u64,
    ) -> BoxFuture<'_, Result<Vec<ExecutionReport>, CoreError>>;

    fn reconcile(
        &self,
        account_id: &str,
    ) -> BoxFuture<'_, Result<VenueReconcileSnapshot, CoreError>>;

    fn recover(
        &self,
        account_id: &str,
        since_seq: u64,
    ) -> BoxFuture<'_, Result<Vec<ExecutionReport>, CoreError>>;
}

/// Concrete `ExecutionVenue` adapter for real-funds venues.
///
/// Pairs a `MarketPlugin` (authoritative source of versioned
/// `InstrumentTradingRules` and 4-axis `VenueCapabilities`) with a
/// `LiveVenueBridge` transport.
pub struct LiveVenueAdapter {
    plugin: Arc<dyn MarketPlugin>,
    bridge: Arc<dyn LiveVenueBridge>,
}

impl Debug for LiveVenueAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveVenueAdapter")
            .field("venue_id", &self.plugin.name())
            .field("bridge", &self.bridge)
            .finish()
    }
}

impl LiveVenueAdapter {
    pub fn new(plugin: Arc<dyn MarketPlugin>, bridge: Arc<dyn LiveVenueBridge>) -> Self {
        Self { plugin, bridge }
    }

    pub fn plugin(&self) -> &Arc<dyn MarketPlugin> {
        &self.plugin
    }
}

impl ExecutionVenue for LiveVenueAdapter {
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
        self.bridge.place_order(cmd)
    }

    fn cancel_order(
        &self,
        cmd: CancelOrderCommand,
    ) -> BoxFuture<'_, Result<CancelCommandAck, CoreError>> {
        self.bridge.cancel_order(cmd)
    }

    fn query_order(
        &self,
        key: OrderLookupKey,
    ) -> BoxFuture<'_, Result<Option<VenueOrderSnapshot>, CoreError>> {
        self.bridge.query_order(key)
    }

    fn query_open_orders(
        &self,
        account_id: &str,
    ) -> BoxFuture<'_, Result<Vec<VenueOrderSnapshot>, CoreError>> {
        self.bridge.query_open_orders(account_id)
    }

    fn query_balances(
        &self,
        account_id: &str,
    ) -> BoxFuture<'_, Result<VenueBalanceSnapshot, CoreError>> {
        self.bridge.query_balances(account_id)
    }

    fn query_positions(
        &self,
        account_id: &str,
    ) -> BoxFuture<'_, Result<Vec<VenuePositionSnapshot>, CoreError>> {
        self.bridge.query_positions(account_id)
    }

    fn poll_reports(
        &self,
        account_id: &str,
        since_seq: u64,
    ) -> BoxFuture<'_, Result<Vec<ExecutionReport>, CoreError>> {
        self.bridge.poll_reports(account_id, since_seq)
    }

    fn reconcile(
        &self,
        account_id: &str,
    ) -> BoxFuture<'_, Result<VenueReconcileSnapshot, CoreError>> {
        self.bridge.reconcile(account_id)
    }

    fn recover(
        &self,
        account_id: &str,
        since_seq: u64,
    ) -> BoxFuture<'_, Result<Vec<ExecutionReport>, CoreError>> {
        self.bridge.recover(account_id, since_seq)
    }
}
