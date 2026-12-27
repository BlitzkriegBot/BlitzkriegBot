//! Standalone `SimulatedExchange` implementing [`ExecutionVenue`].
//!
//! Completely decoupled from `Core` and `Core::ledger`: maintains its own
//! independent order book, FIFO resting queue, venue-side account balances,
//! positions, realized PnL, fees, and settlement balance. Communicates with
//! Core exclusively through [`ExecutionVenue`] methods and [`ExecutionReport`]
//! events.

use blitzkrieg_market_api::BoxFuture;
use blitzkrieg_market_api::types::{CoreError, CoreErrorCode, Side};
use blitzkrieg_market_api::unified_execution::events::{
    CancelCommandAck, CancelOrderCommand, ExecutionReport, ExecutionReportKind, PlaceCommandAck,
    PlaceOrderCommand, VenueBalanceSnapshot,
};
use blitzkrieg_market_api::unified_execution::ids::{
    ClientOrderId, ExecutionId, ExternalOrderId, OrderLookupKey, RuleVersionId,
};
use blitzkrieg_market_api::unified_execution::rules::{
    CapabilitySupport, InstrumentTradingRules, OrderSemantic, UnifiedOrderType, VenueCapabilities,
    floor_to_step, validate_and_normalize_order,
};
use blitzkrieg_market_api::unified_execution::state_machine::UnifiedOrderState;
use blitzkrieg_market_api::unified_execution::venue::{
    ExecutionVenue, VenueOrderSnapshot, VenuePositionSnapshot, VenueReconcileSnapshot,
};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

/// Execution fidelity profile for [`SimulatedExchange`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimExecutionMode {
    /// Exact L2 depth replay, deterministic FIFO queue, zero synthetic slippage.
    DeterministicReplay,
    /// Full queue-ahead depth at resting price + optional adverse slippage ticks.
    ConservativeSimulation,
    /// Configurable queue-ahead ratio, simulated latency stamps, and slippage.
    CalibratedSimulation,
}

/// Configuration for [`SimulatedExchange`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimExchangeConfig {
    pub venue_id: String,
    pub mode: SimExecutionMode,
    /// Extra adverse ticks applied on taker fills in Conservative/Calibrated modes.
    pub slippage_ticks: u32,
    /// Fraction of visible level depth assumed ahead of a newly resting order (0..=1).
    pub queue_ahead_ratio: Decimal,
    /// Simulated transport/matching timestamp offset in milliseconds (must be >= 0).
    pub latency_ms: i64,
    /// Optional resting order TTL in milliseconds (`None` = GTC).
    pub default_ttl_ms: Option<i64>,
    /// Whether `auto_merge` is locally simulated and authorized for accounts.
    pub simulate_auto_merge: bool,
}

impl Default for SimExchangeConfig {
    fn default() -> Self {
        Self {
            venue_id: "sim_exchange".to_string(),
            mode: SimExecutionMode::DeterministicReplay,
            slippage_ticks: 0,
            queue_ahead_ratio: Decimal::ZERO,
            latency_ms: 0,
            default_ttl_ms: None,
            simulate_auto_merge: false,
        }
    }
}

/// One price level in the simulated exchange's independent L2 order book.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SimBookLevel {
    pub price: Decimal,
    pub size: Decimal,
}

/// Independent L2 order book maintained per instrument inside `SimulatedExchange`.
#[derive(Debug, Clone, Default)]
pub struct SimOrderBook {
    /// Descending by price (best bid first).
    pub bids: Vec<SimBookLevel>,
    /// Ascending by price (best ask first).
    pub asks: Vec<SimBookLevel>,
    pub updated_at_ms: i64,
}

impl SimOrderBook {
    pub fn from_levels(
        mut bids: Vec<SimBookLevel>,
        mut asks: Vec<SimBookLevel>,
        updated_at_ms: i64,
    ) -> Self {
        bids.retain(|l| l.price > Decimal::ZERO && l.size > Decimal::ZERO);
        asks.retain(|l| l.price > Decimal::ZERO && l.size > Decimal::ZERO);
        bids.sort_by_key(|b| std::cmp::Reverse(b.price));
        asks.sort_by_key(|a| a.price);
        Self {
            bids,
            asks,
            updated_at_ms,
        }
    }

    pub fn best_bid(&self) -> Option<Decimal> {
        self.bids.first().map(|l| l.price)
    }

    pub fn best_ask(&self) -> Option<Decimal> {
        self.asks.first().map(|l| l.price)
    }

    fn depth_at(&self, side: Side, price: Decimal) -> Decimal {
        let levels = match side {
            Side::Buy => &self.bids,
            Side::Sell => &self.asks,
        };
        levels
            .iter()
            .filter(|l| l.price == price)
            .map(|l| l.size)
            .sum()
    }
}

/// Independent venue-side account balance, position, fee, and settlement ledger.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SimAccountState {
    pub available_usd: Decimal,
    pub reserved_usd: Decimal,
    pub positions: BTreeMap<String, Decimal>,
    pub reserved_shares: BTreeMap<String, Decimal>,
    pub avg_entry_price: BTreeMap<String, Decimal>,
    pub realized_pnl_usd: Decimal,
    pub fees_paid_usd: Decimal,
    pub settlement_balance_usd: Decimal,
}

#[derive(Debug, Clone)]
struct SimOrderRecord {
    client_order_id: ClientOrderId,
    venue_order_id: ExternalOrderId,
    account_id: String,
    instrument_id: String,
    side: Side,
    price: Decimal,
    original_qty: Decimal,
    filled_qty: Decimal,
    reserved_usd: Decimal,
    reserved_shares: Decimal,
    #[allow(dead_code)]
    rule_version: RuleVersionId,
    queue_ahead_qty: Decimal,
    state: UnifiedOrderState,
    expires_at_ms: Option<i64>,
    updated_at_ms: i64,
}

impl SimOrderRecord {
    fn remaining_qty(&self) -> Decimal {
        (self.original_qty - self.filled_qty).max(Decimal::ZERO)
    }

    fn to_snapshot(&self, venue_id: &str) -> VenueOrderSnapshot {
        VenueOrderSnapshot {
            venue_id: venue_id.to_string(),
            account_id: self.account_id.clone(),
            client_order_id: Some(self.client_order_id.clone()),
            venue_order_id: self.venue_order_id.clone(),
            instrument_id: self.instrument_id.clone(),
            side: self.side,
            price: self.price,
            original_qty: self.original_qty,
            filled_qty: self.filled_qty,
            state: self.state,
            updated_at_ms: self.updated_at_ms,
        }
    }
}

#[derive(Debug)]
struct SimExchangeState {
    config: SimExchangeConfig,
    clock_ms: i64,
    next_seq: u64,
    next_venue_order_num: u64,
    next_exec_num: u64,
    rules: HashMap<String, InstrumentTradingRules>,
    books: HashMap<String, SimOrderBook>,
    accounts: HashMap<String, SimAccountState>,
    orders_by_client: HashMap<ClientOrderId, SimOrderRecord>,
    client_by_venue: HashMap<ExternalOrderId, ClientOrderId>,
    /// FIFO resting queue per instrument (stores `ClientOrderId` in submission order).
    resting_queue: HashMap<String, Vec<ClientOrderId>>,
    reports_by_account: HashMap<String, Vec<ExecutionReport>>,
}

impl SimExchangeState {
    fn new(config: SimExchangeConfig) -> Self {
        Self {
            config,
            clock_ms: 0,
            next_seq: 0,
            next_venue_order_num: 0,
            next_exec_num: 0,
            rules: HashMap::new(),
            books: HashMap::new(),
            accounts: HashMap::new(),
            orders_by_client: HashMap::new(),
            client_by_venue: HashMap::new(),
            resting_queue: HashMap::new(),
            reports_by_account: HashMap::new(),
        }
    }

    fn emit_report(
        &mut self,
        account_id: &str,
        client_order_id: &ClientOrderId,
        ts_ms: i64,
        kind: ExecutionReportKind,
    ) {
        self.next_seq += 1;
        let report = ExecutionReport {
            seq: self.next_seq,
            venue_id: self.config.venue_id.clone(),
            account_id: account_id.to_string(),
            client_order_id: client_order_id.clone(),
            ts_ms,
            kind,
        };
        self.reports_by_account
            .entry(account_id.to_string())
            .or_default()
            .push(report);
    }

    fn next_venue_order_id(&mut self) -> ExternalOrderId {
        self.next_venue_order_num += 1;
        ExternalOrderId::new(format!(
            "{}-ord-{}",
            self.config.venue_id, self.next_venue_order_num
        ))
    }

    fn next_exec_id(&mut self) -> ExecutionId {
        self.next_exec_num += 1;
        ExecutionId::new(format!(
            "{}-exec-{}",
            self.config.venue_id, self.next_exec_num
        ))
    }

    fn compute_fee(
        rules: &InstrumentTradingRules,
        price: Decimal,
        qty: Decimal,
        is_maker: bool,
    ) -> Decimal {
        let bps = if is_maker {
            rules.fee_rules.maker_fee_bps
        } else {
            rules.fee_rules.taker_fee_bps
        };
        if bps.is_zero() {
            return Decimal::ZERO;
        }
        if !is_maker
            && rules.fee_rules.fee_curve_id.as_deref() == Some("binary_variance_curve")
            && price > Decimal::ZERO
            && price < Decimal::ONE
        {
            let rate = Decimal::new(7, 2) * price * (Decimal::ONE - price);
            return (rate * qty).round_dp(6);
        }
        let notional = price * qty;
        (notional * bps / Decimal::from(10_000)).round_dp(6)
    }

    fn apply_fill_to_venue_account(
        &mut self,
        order: &SimOrderRecord,
        fill_qty: Decimal,
        fill_price: Decimal,
        fee_usd: Decimal,
    ) {
        let account_id = order.account_id.as_str();
        let instrument_id = order.instrument_id.as_str();
        let side = order.side;
        let reserved_price = order.price;
        let acct = self.accounts.entry(account_id.to_string()).or_default();
        acct.fees_paid_usd += fee_usd;

        match side {
            Side::Buy => {
                let release_reserve = (reserved_price * fill_qty).min(acct.reserved_usd);
                acct.reserved_usd -= release_reserve;
                let actual_cost = fill_price * fill_qty + fee_usd;
                let diff = release_reserve - actual_cost;
                acct.available_usd += diff;

                let prev_qty = acct
                    .positions
                    .get(instrument_id)
                    .copied()
                    .unwrap_or(Decimal::ZERO);
                let prev_avg = acct
                    .avg_entry_price
                    .get(instrument_id)
                    .copied()
                    .unwrap_or(Decimal::ZERO);
                let new_qty = prev_qty + fill_qty;
                if new_qty > Decimal::ZERO {
                    let new_avg = (prev_qty * prev_avg + fill_qty * fill_price) / new_qty;
                    acct.avg_entry_price
                        .insert(instrument_id.to_string(), new_avg.round_dp(6));
                }
                acct.positions.insert(instrument_id.to_string(), new_qty);
            }
            Side::Sell => {
                let reserved = acct
                    .reserved_shares
                    .entry(instrument_id.to_string())
                    .or_insert(Decimal::ZERO);
                *reserved = (*reserved - fill_qty).max(Decimal::ZERO);

                let prev_qty = acct
                    .positions
                    .get(instrument_id)
                    .copied()
                    .unwrap_or(Decimal::ZERO);
                let avg = acct
                    .avg_entry_price
                    .get(instrument_id)
                    .copied()
                    .unwrap_or(Decimal::ZERO);
                let new_qty = (prev_qty - fill_qty).max(Decimal::ZERO);
                if new_qty.is_zero() {
                    acct.positions.remove(instrument_id);
                    acct.avg_entry_price.remove(instrument_id);
                } else {
                    acct.positions.insert(instrument_id.to_string(), new_qty);
                }

                let proceeds = fill_price * fill_qty - fee_usd;
                acct.available_usd += proceeds;
                acct.realized_pnl_usd += (fill_price - avg) * fill_qty - fee_usd;
            }
        }
    }

    fn release_order_reserve(&mut self, order: &mut SimOrderRecord) {
        let acct = self.accounts.entry(order.account_id.clone()).or_default();
        if order.reserved_usd > Decimal::ZERO {
            let release = order.reserved_usd.min(acct.reserved_usd);
            acct.reserved_usd -= release;
            acct.available_usd += release;
            order.reserved_usd = Decimal::ZERO;
        }
        if order.reserved_shares > Decimal::ZERO {
            let entry = acct
                .reserved_shares
                .entry(order.instrument_id.clone())
                .or_insert(Decimal::ZERO);
            *entry = (*entry - order.reserved_shares).max(Decimal::ZERO);
            order.reserved_shares = Decimal::ZERO;
        }
    }

    fn queue_ahead_for_resting(&self, instrument_id: &str, side: Side, price: Decimal) -> Decimal {
        let level_depth = self
            .books
            .get(instrument_id)
            .map(|b| b.depth_at(side, price))
            .unwrap_or(Decimal::ZERO);
        match self.config.mode {
            SimExecutionMode::DeterministicReplay => Decimal::ZERO,
            SimExecutionMode::ConservativeSimulation => level_depth,
            SimExecutionMode::CalibratedSimulation => (level_depth
                * self
                    .config
                    .queue_ahead_ratio
                    .clamp(Decimal::ZERO, Decimal::ONE))
            .round_dp(6),
        }
    }

    fn match_against_book(
        &mut self,
        instrument_id: &str,
        side: Side,
        limit_price: Decimal,
        requested_qty: Decimal,
        rules: &InstrumentTradingRules,
        fok: bool,
    ) -> Vec<(Decimal, Decimal)> {
        let step = rules.submission.quantity_step;
        let slippage = if self.config.mode == SimExecutionMode::DeterministicReplay {
            Decimal::ZERO
        } else {
            rules.submission.price_tick * Decimal::from(self.config.slippage_ticks)
        };

        let Some(book) = self.books.get_mut(instrument_id) else {
            return Vec::new();
        };
        let levels = match side {
            Side::Buy => &mut book.asks,
            Side::Sell => &mut book.bids,
        };

        // For FOK, verify total eligible step-aligned depth before mutating book.
        if fok {
            let mut eligible = Decimal::ZERO;
            for lvl in levels.iter() {
                let crosses = match side {
                    Side::Buy => lvl.price <= limit_price,
                    Side::Sell => lvl.price >= limit_price,
                };
                if !crosses {
                    break;
                }
                eligible += floor_to_step(lvl.size, step);
            }
            if eligible < requested_qty {
                return Vec::new();
            }
        }

        let mut remaining = requested_qty;
        let mut fills = Vec::new();
        for lvl in levels.iter_mut() {
            if remaining <= Decimal::ZERO {
                break;
            }
            let crosses = match side {
                Side::Buy => lvl.price <= limit_price,
                Side::Sell => lvl.price >= limit_price,
            };
            if !crosses {
                break;
            }
            let take = floor_to_step(lvl.size.min(remaining), step);
            if take <= Decimal::ZERO {
                continue;
            }
            lvl.size -= take;
            remaining -= take;
            let exec_price = match side {
                Side::Buy => (lvl.price + slippage).min(limit_price),
                Side::Sell => (lvl.price - slippage).max(limit_price),
            };
            fills.push((take, exec_price));
        }
        levels.retain(|l| l.size > Decimal::ZERO);
        fills
    }

    fn match_resting_orders_for_instrument(&mut self, instrument_id: &str, ts_ms: i64) {
        let Some(rules) = self.rules.get(instrument_id).cloned() else {
            return;
        };
        let step = rules.submission.quantity_step;
        let queue = self
            .resting_queue
            .get(instrument_id)
            .cloned()
            .unwrap_or_default();
        if queue.is_empty() {
            return;
        }

        let mut still_resting = Vec::with_capacity(queue.len());
        for cid in queue {
            let Some(mut order) = self.orders_by_client.get(&cid).cloned() else {
                continue;
            };
            if order.state.is_terminal() || order.remaining_qty() <= Decimal::ZERO {
                continue;
            }
            if let Some(exp) = order.expires_at_ms
                && ts_ms >= exp
            {
                self.release_order_reserve(&mut order);
                order.state = UnifiedOrderState::Expired;
                order.updated_at_ms = ts_ms;
                let acct_id = order.account_id.clone();
                let vid = order.venue_order_id.clone();
                self.orders_by_client.insert(cid.clone(), order);
                self.emit_report(
                    &acct_id,
                    &cid,
                    ts_ms,
                    ExecutionReportKind::Expired {
                        venue_order_id: Some(vid),
                        reason: "ttl_expired".to_string(),
                    },
                );
                continue;
            }

            let available_cross = {
                let Some(book) = self.books.get(instrument_id) else {
                    still_resting.push(cid);
                    continue;
                };
                match order.side {
                    Side::Buy => book
                        .asks
                        .iter()
                        .filter(|l| l.price <= order.price)
                        .map(|l| l.size)
                        .sum::<Decimal>(),
                    Side::Sell => book
                        .bids
                        .iter()
                        .filter(|l| l.price >= order.price)
                        .map(|l| l.size)
                        .sum::<Decimal>(),
                }
            };

            if available_cross <= Decimal::ZERO {
                still_resting.push(cid);
                continue;
            }

            // Respect queue priority: crossing volume must clear queue ahead first.
            let fillable_after_queue = if order.queue_ahead_qty > Decimal::ZERO {
                if available_cross <= order.queue_ahead_qty {
                    order.queue_ahead_qty -= available_cross;
                    order.updated_at_ms = ts_ms;
                    self.orders_by_client.insert(cid.clone(), order);
                    still_resting.push(cid);
                    continue;
                }
                let excess = available_cross - order.queue_ahead_qty;
                order.queue_ahead_qty = Decimal::ZERO;
                excess
            } else {
                available_cross
            };

            let fill_qty = floor_to_step(order.remaining_qty().min(fillable_after_queue), step);
            if fill_qty <= Decimal::ZERO {
                still_resting.push(cid);
                continue;
            }

            // Consume matched depth from opposite side of book.
            if let Some(book) = self.books.get_mut(instrument_id) {
                let mut to_consume = fill_qty;
                let levels = match order.side {
                    Side::Buy => &mut book.asks,
                    Side::Sell => &mut book.bids,
                };
                for lvl in levels.iter_mut() {
                    if to_consume <= Decimal::ZERO {
                        break;
                    }
                    let take = lvl.size.min(to_consume);
                    lvl.size -= take;
                    to_consume -= take;
                }
                levels.retain(|l| l.size > Decimal::ZERO);
            }

            let fee_usd = Self::compute_fee(&rules, order.price, fill_qty, true);
            let exec_id = self.next_exec_id();
            order.filled_qty += fill_qty;
            if order.side == Side::Buy {
                order.reserved_usd =
                    (order.reserved_usd - order.price * fill_qty).max(Decimal::ZERO);
            } else {
                order.reserved_shares = (order.reserved_shares - fill_qty).max(Decimal::ZERO);
            }
            order.updated_at_ms = ts_ms;
            let is_complete = order.remaining_qty().is_zero();
            order.state = if is_complete {
                UnifiedOrderState::Filled
            } else {
                UnifiedOrderState::PartiallyFilled
            };

            self.apply_fill_to_venue_account(&order, fill_qty, order.price, fee_usd);
            if is_complete {
                self.release_order_reserve(&mut order);
            } else {
                still_resting.push(cid.clone());
            }

            let acct_id = order.account_id.clone();
            let vid = order.venue_order_id.clone();
            let fill_price = order.price;
            self.orders_by_client.insert(cid.clone(), order);

            let kind = if is_complete {
                ExecutionReportKind::Fill {
                    execution_id: exec_id,
                    venue_order_id: Some(vid),
                    fill_qty,
                    fill_price,
                    fee_usd,
                    is_maker: true,
                }
            } else {
                ExecutionReportKind::PartialFill {
                    execution_id: exec_id,
                    venue_order_id: Some(vid),
                    fill_qty,
                    fill_price,
                    fee_usd,
                    is_maker: true,
                }
            };
            self.emit_report(&acct_id, &cid, ts_ms, kind);
        }

        self.resting_queue
            .insert(instrument_id.to_string(), still_resting);
    }
}

/// Standalone simulated exchange implementing [`ExecutionVenue`].
#[derive(Debug)]
pub struct SimulatedExchange {
    venue_id: String,
    state: Mutex<SimExchangeState>,
}

impl SimulatedExchange {
    pub fn new(config: SimExchangeConfig) -> Self {
        let venue_id = config.venue_id.clone();
        Self {
            venue_id,
            state: Mutex::new(SimExchangeState::new(config)),
        }
    }

    /// Register or update versioned trading rules for an instrument.
    pub fn register_rules(&self, rules: InstrumentTradingRules) {
        let mut guard = self.state.lock().expect("sim exchange lock poisoned");
        guard.rules.insert(rules.instrument_id.clone(), rules);
    }

    /// Seed or deposit venue-side cash for an account.
    pub fn seed_account_cash(&self, account_id: &str, amount_usd: Decimal) {
        let mut guard = self.state.lock().expect("sim exchange lock poisoned");
        let acct = guard.accounts.entry(account_id.to_string()).or_default();
        acct.available_usd += amount_usd;
    }

    /// Seed venue-side position for an account (e.g. for sell/reduce-only tests).
    pub fn seed_account_position(
        &self,
        account_id: &str,
        instrument_id: &str,
        qty: Decimal,
        avg_price: Decimal,
    ) {
        let mut guard = self.state.lock().expect("sim exchange lock poisoned");
        let acct = guard.accounts.entry(account_id.to_string()).or_default();
        acct.positions.insert(instrument_id.to_string(), qty);
        acct.avg_entry_price
            .insert(instrument_id.to_string(), avg_price);
    }

    /// Apply a new L2 book snapshot with strict no-look-ahead monotonic clock.
    pub fn apply_book_snapshot(
        &self,
        instrument_id: &str,
        bids: Vec<SimBookLevel>,
        asks: Vec<SimBookLevel>,
        ts_ms: i64,
    ) -> Result<(), CoreError> {
        let mut guard = self.state.lock().expect("sim exchange lock poisoned");
        if ts_ms < guard.clock_ms {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                format!(
                    "no-look-ahead violation: book ts_ms {ts_ms} < exchange clock {}",
                    guard.clock_ms
                ),
            ));
        }
        guard.clock_ms = ts_ms;
        guard.books.insert(
            instrument_id.to_string(),
            SimOrderBook::from_levels(bids, asks, ts_ms),
        );
        guard.match_resting_orders_for_instrument(instrument_id, ts_ms);
        Ok(())
    }

    /// Advance simulated clock and expire any resting orders past their TTL.
    pub fn advance_clock(&self, now_ms: i64) -> Result<(), CoreError> {
        let mut guard = self.state.lock().expect("sim exchange lock poisoned");
        if now_ms < guard.clock_ms {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                "cannot move simulated exchange clock backwards",
            ));
        }
        guard.clock_ms = now_ms;
        let instruments: Vec<String> = guard.resting_queue.keys().cloned().collect();
        for inst in instruments {
            guard.match_resting_orders_for_instrument(&inst, now_ms);
        }
        Ok(())
    }

    /// Settle an expired binary instrument on the venue side into
    /// `settlement_balance_usd` and `available_usd`.
    pub fn settle_instrument(&self, instrument_id: &str, payout_per_share: Decimal, now_ms: i64) {
        let mut guard = self.state.lock().expect("sim exchange lock poisoned");
        guard.clock_ms = guard.clock_ms.max(now_ms);
        for acct in guard.accounts.values_mut() {
            if let Some(qty) = acct.positions.remove(instrument_id) {
                let avg = acct
                    .avg_entry_price
                    .remove(instrument_id)
                    .unwrap_or(Decimal::ZERO);
                let payout = qty * payout_per_share;
                acct.settlement_balance_usd += payout;
                acct.available_usd += payout;
                acct.realized_pnl_usd += (payout_per_share - avg) * qty;
            }
            acct.reserved_shares.remove(instrument_id);
        }
    }

    /// Inspect venue-side account state (for assertions & shadow verification).
    pub fn account_state(&self, account_id: &str) -> Option<SimAccountState> {
        let guard = self.state.lock().expect("sim exchange lock poisoned");
        guard.accounts.get(account_id).cloned()
    }
}

impl ExecutionVenue for SimulatedExchange {
    fn venue_id(&self) -> &str {
        &self.venue_id
    }

    fn capabilities(&self, _account_id: &str) -> VenueCapabilities {
        let guard = self.state.lock().expect("sim exchange lock poisoned");
        let mut caps = VenueCapabilities::from_legacy(
            self.venue_id.clone(),
            format!("{}:caps:v1", self.venue_id),
            CapabilitySupport {
                native_venue: false,
                local_simulated: guard.config.simulate_auto_merge,
                on_chain_operation: false,
                account_authorized: guard.config.simulate_auto_merge,
            },
            false,
            true,
            true,
            true,
            true,
            true,
        );
        caps.source = blitzkrieg_market_api::unified_execution::CapabilitySource::SimulatedProfile;
        caps
    }

    fn account_permissions(
        &self,
        account_id: &str,
    ) -> blitzkrieg_market_api::unified_execution::AccountPermissions {
        let guard = self.state.lock().expect("sim exchange lock poisoned");
        let mut perms =
            blitzkrieg_market_api::unified_execution::AccountPermissions::verified_spot_trading(
                account_id,
                self.venue_id.clone(),
                format!("{}:perm:v1", self.venue_id),
            );
        perms.allow_auto_merge = guard.config.simulate_auto_merge;
        perms
    }

    fn instrument_rules(&self, instrument_id: &str, now_ms: i64) -> Option<InstrumentTradingRules> {
        let guard = self.state.lock().expect("sim exchange lock poisoned");
        guard
            .rules
            .get(instrument_id)
            .filter(|r| r.is_active_at(now_ms))
            .cloned()
    }

    fn place_order(
        &self,
        cmd: PlaceOrderCommand,
    ) -> BoxFuture<'_, Result<PlaceCommandAck, CoreError>> {
        Box::pin(async move {
            let mut guard = self.state.lock().expect("sim exchange lock poisoned");
            let ts_ms = cmd
                .created_at_ms
                .saturating_add(guard.config.latency_ms.max(0));
            guard.clock_ms = guard.clock_ms.max(ts_ms);

            // Idempotent re-submission by ClientOrderId.
            if let Some(existing) = guard.orders_by_client.get(&cmd.client_order_id) {
                return Ok(PlaceCommandAck {
                    client_order_id: existing.client_order_id.clone(),
                    venue_order_id: Some(existing.venue_order_id.clone()),
                    accepted_at_ms: existing.updated_at_ms,
                });
            }

            let Some(rules) = guard.rules.get(&cmd.instrument_id).cloned() else {
                guard.emit_report(
                    &cmd.account_id,
                    &cmd.client_order_id,
                    ts_ms,
                    ExecutionReportKind::Rejected {
                        reason_code: "missing_rules".to_string(),
                        message: format!("no trading rules for {}", cmd.instrument_id),
                    },
                );
                return Ok(PlaceCommandAck {
                    client_order_id: cmd.client_order_id,
                    venue_order_id: None,
                    accepted_at_ms: ts_ms,
                });
            };

            let current_pos = guard
                .accounts
                .get(&cmd.account_id)
                .and_then(|a| a.positions.get(&cmd.instrument_id).copied())
                .unwrap_or(Decimal::ZERO);
            let semantic = match cmd.semantic {
                OrderSemantic::Open => OrderSemantic::Open,
                OrderSemantic::ReduceOnly { .. } => OrderSemantic::ReduceOnly {
                    current_position_qty: current_pos,
                },
                OrderSemantic::FullClose { .. } => OrderSemantic::FullClose {
                    current_position_qty: current_pos,
                },
            };

            let validated = match validate_and_normalize_order(
                Some(&rules),
                cmd.order_type,
                cmd.price,
                cmd.quantity,
                semantic,
                ts_ms,
            ) {
                Ok(v) if !v.was_floored => v,
                Ok(_) => {
                    guard.emit_report(
                        &cmd.account_id,
                        &cmd.client_order_id,
                        ts_ms,
                        ExecutionReportKind::Rejected {
                            reason_code: "invalid_quantity_step".to_string(),
                            message: format!(
                                "quantity {} does not align with step {}",
                                cmd.quantity, rules.submission.quantity_step
                            ),
                        },
                    );
                    return Ok(PlaceCommandAck {
                        client_order_id: cmd.client_order_id,
                        venue_order_id: None,
                        accepted_at_ms: ts_ms,
                    });
                }
                Err(e) => {
                    guard.emit_report(
                        &cmd.account_id,
                        &cmd.client_order_id,
                        ts_ms,
                        ExecutionReportKind::Rejected {
                            reason_code: "rule_violation".to_string(),
                            message: format!("{e:?}"),
                        },
                    );
                    return Ok(PlaceCommandAck {
                        client_order_id: cmd.client_order_id,
                        venue_order_id: None,
                        accepted_at_ms: ts_ms,
                    });
                }
            };

            // PostOnly check: reject immediately if order would cross the book.
            if cmd.order_type == UnifiedOrderType::LimitPostOnly {
                let crosses = guard
                    .books
                    .get(&cmd.instrument_id)
                    .is_some_and(|b| match cmd.side {
                        Side::Buy => b.best_ask().is_some_and(|ask| validated.price >= ask),
                        Side::Sell => b.best_bid().is_some_and(|bid| validated.price <= bid),
                    });
                if crosses {
                    guard.emit_report(
                        &cmd.account_id,
                        &cmd.client_order_id,
                        ts_ms,
                        ExecutionReportKind::Rejected {
                            reason_code: "post_only_would_cross".to_string(),
                            message: "post-only order would immediately match".to_string(),
                        },
                    );
                    return Ok(PlaceCommandAck {
                        client_order_id: cmd.client_order_id,
                        venue_order_id: None,
                        accepted_at_ms: ts_ms,
                    });
                }
            }

            // Venue-side balance / inventory reserve check.
            let (need_usd, need_shares) = match cmd.side {
                Side::Buy => (validated.price * validated.normalized_qty, Decimal::ZERO),
                Side::Sell => (Decimal::ZERO, validated.normalized_qty),
            };
            let reserve_err: Option<(&'static str, String)> = {
                let acct = guard.accounts.entry(cmd.account_id.clone()).or_default();
                if need_usd > Decimal::ZERO && acct.available_usd < need_usd {
                    Some((
                        "insufficient_balance",
                        format!("available {} < required {}", acct.available_usd, need_usd),
                    ))
                } else if need_shares > Decimal::ZERO {
                    let pos = acct
                        .positions
                        .get(&cmd.instrument_id)
                        .copied()
                        .unwrap_or(Decimal::ZERO);
                    let already_res = acct
                        .reserved_shares
                        .get(&cmd.instrument_id)
                        .copied()
                        .unwrap_or(Decimal::ZERO);
                    if pos - already_res < need_shares {
                        Some((
                            "insufficient_inventory",
                            format!(
                                "free shares {} < required {}",
                                pos - already_res,
                                need_shares
                            ),
                        ))
                    } else {
                        *acct
                            .reserved_shares
                            .entry(cmd.instrument_id.clone())
                            .or_insert(Decimal::ZERO) += need_shares;
                        None
                    }
                } else {
                    if need_usd > Decimal::ZERO {
                        acct.available_usd -= need_usd;
                        acct.reserved_usd += need_usd;
                    }
                    None
                }
            };
            if let Some((reason_code, message)) = reserve_err {
                guard.emit_report(
                    &cmd.account_id,
                    &cmd.client_order_id,
                    ts_ms,
                    ExecutionReportKind::Rejected {
                        reason_code: reason_code.to_string(),
                        message,
                    },
                );
                return Ok(PlaceCommandAck {
                    client_order_id: cmd.client_order_id,
                    venue_order_id: None,
                    accepted_at_ms: ts_ms,
                });
            }

            let venue_order_id = guard.next_venue_order_id();
            let queue_ahead =
                guard.queue_ahead_for_resting(&cmd.instrument_id, cmd.side, validated.price);
            let expires_at_ms = guard.config.default_ttl_ms.map(|ttl| ts_ms + ttl);
            let mut record = SimOrderRecord {
                client_order_id: cmd.client_order_id.clone(),
                venue_order_id: venue_order_id.clone(),
                account_id: cmd.account_id.clone(),
                instrument_id: cmd.instrument_id.clone(),
                side: cmd.side,
                price: validated.price,
                original_qty: validated.normalized_qty,
                filled_qty: Decimal::ZERO,
                reserved_usd: need_usd,
                reserved_shares: need_shares,
                rule_version: cmd.rule_version.clone(),
                queue_ahead_qty: queue_ahead,
                state: UnifiedOrderState::Acknowledged,
                expires_at_ms,
                updated_at_ms: ts_ms,
            };

            guard.emit_report(
                &cmd.account_id,
                &cmd.client_order_id,
                ts_ms,
                ExecutionReportKind::Acknowledged {
                    venue_order_id: venue_order_id.clone(),
                },
            );

            // Immediate matching against opposite book (unless PostOnly).
            let immediate_fills = if cmd.order_type == UnifiedOrderType::LimitPostOnly {
                Vec::new()
            } else {
                guard.match_against_book(
                    &cmd.instrument_id,
                    cmd.side,
                    validated.price,
                    validated.normalized_qty,
                    &rules,
                    cmd.order_type == UnifiedOrderType::FillOrKill,
                )
            };

            for (fill_qty, fill_price) in immediate_fills {
                let fee_usd = SimExchangeState::compute_fee(&rules, fill_price, fill_qty, false);
                let exec_id = guard.next_exec_id();
                record.filled_qty += fill_qty;
                if record.side == Side::Buy {
                    record.reserved_usd =
                        (record.reserved_usd - record.price * fill_qty).max(Decimal::ZERO);
                } else {
                    record.reserved_shares = (record.reserved_shares - fill_qty).max(Decimal::ZERO);
                }
                guard.apply_fill_to_venue_account(&record, fill_qty, fill_price, fee_usd);
                let is_complete = record.remaining_qty().is_zero();
                record.state = if is_complete {
                    UnifiedOrderState::Filled
                } else {
                    UnifiedOrderState::PartiallyFilled
                };
                let kind = if is_complete {
                    ExecutionReportKind::Fill {
                        execution_id: exec_id,
                        venue_order_id: Some(venue_order_id.clone()),
                        fill_qty,
                        fill_price,
                        fee_usd,
                        is_maker: false,
                    }
                } else {
                    ExecutionReportKind::PartialFill {
                        execution_id: exec_id,
                        venue_order_id: Some(venue_order_id.clone()),
                        fill_qty,
                        fill_price,
                        fee_usd,
                        is_maker: false,
                    }
                };
                guard.emit_report(&record.account_id, &record.client_order_id, ts_ms, kind);
            }

            // Handle remainder based on order type.
            if record.remaining_qty().is_zero() {
                guard.release_order_reserve(&mut record);
            } else if matches!(
                cmd.order_type,
                UnifiedOrderType::FillOrKill
                    | UnifiedOrderType::FillAndKill
                    | UnifiedOrderType::Market
            ) {
                guard.release_order_reserve(&mut record);
                record.state = UnifiedOrderState::Cancelled;
                guard.emit_report(
                    &record.account_id,
                    &record.client_order_id,
                    ts_ms,
                    ExecutionReportKind::CancelCommandAcknowledged {
                        venue_order_id: Some(venue_order_id.clone()),
                        reason: "ioc_fok_remainder_cancelled".to_string(),
                    },
                );
            } else {
                guard
                    .resting_queue
                    .entry(cmd.instrument_id.clone())
                    .or_default()
                    .push(cmd.client_order_id.clone());
            }

            guard
                .client_by_venue
                .insert(venue_order_id.clone(), cmd.client_order_id.clone());
            guard
                .orders_by_client
                .insert(cmd.client_order_id.clone(), record);

            Ok(PlaceCommandAck {
                client_order_id: cmd.client_order_id,
                venue_order_id: Some(venue_order_id),
                accepted_at_ms: ts_ms,
            })
        })
    }

    fn cancel_order(
        &self,
        cmd: CancelOrderCommand,
    ) -> BoxFuture<'_, Result<CancelCommandAck, CoreError>> {
        Box::pin(async move {
            let mut guard = self.state.lock().expect("sim exchange lock poisoned");
            let ts_ms = cmd
                .requested_at_ms
                .saturating_add(guard.config.latency_ms.max(0));
            guard.clock_ms = guard.clock_ms.max(ts_ms);

            let Some(mut order) = guard.orders_by_client.get(&cmd.client_order_id).cloned() else {
                guard.emit_report(
                    &cmd.account_id,
                    &cmd.client_order_id,
                    ts_ms,
                    ExecutionReportKind::CancelRejected {
                        venue_order_id: cmd.venue_order_id.clone(),
                        reason: "order_not_found".to_string(),
                    },
                );
                return Ok(CancelCommandAck {
                    client_order_id: cmd.client_order_id,
                    venue_order_id: cmd.venue_order_id,
                    accepted_at_ms: ts_ms,
                });
            };

            let vid = order.venue_order_id.clone();
            if order.state.is_terminal() {
                guard.emit_report(
                    &cmd.account_id,
                    &cmd.client_order_id,
                    ts_ms,
                    ExecutionReportKind::CancelRejected {
                        venue_order_id: Some(vid.clone()),
                        reason: format!("order_already_{:?}", order.state),
                    },
                );
                return Ok(CancelCommandAck {
                    client_order_id: cmd.client_order_id,
                    venue_order_id: Some(vid),
                    accepted_at_ms: ts_ms,
                });
            }

            guard.release_order_reserve(&mut order);
            order.state = UnifiedOrderState::Cancelled;
            order.updated_at_ms = ts_ms;
            let inst = order.instrument_id.clone();
            guard
                .orders_by_client
                .insert(cmd.client_order_id.clone(), order);
            if let Some(q) = guard.resting_queue.get_mut(&inst) {
                q.retain(|c| c != &cmd.client_order_id);
            }

            guard.emit_report(
                &cmd.account_id,
                &cmd.client_order_id,
                ts_ms,
                ExecutionReportKind::CancelCommandAcknowledged {
                    venue_order_id: Some(vid.clone()),
                    reason: cmd.reason,
                },
            );

            Ok(CancelCommandAck {
                client_order_id: cmd.client_order_id,
                venue_order_id: Some(vid),
                accepted_at_ms: ts_ms,
            })
        })
    }

    fn query_order(
        &self,
        key: OrderLookupKey,
    ) -> BoxFuture<'_, Result<Option<VenueOrderSnapshot>, CoreError>> {
        Box::pin(async move {
            let guard = self.state.lock().expect("sim exchange lock poisoned");
            let venue_id = guard.config.venue_id.clone();
            let order = match key {
                OrderLookupKey::ByClientOrderId(cid) => guard.orders_by_client.get(&cid),
                OrderLookupKey::ByExternalOrderId(vid) => guard
                    .client_by_venue
                    .get(&vid)
                    .and_then(|cid| guard.orders_by_client.get(cid)),
                OrderLookupKey::Both {
                    client_order_id,
                    venue_order_id,
                } => guard.orders_by_client.get(&client_order_id).or_else(|| {
                    guard
                        .client_by_venue
                        .get(&venue_order_id)
                        .and_then(|cid| guard.orders_by_client.get(cid))
                }),
            };
            Ok(order.map(|o| o.to_snapshot(&venue_id)))
        })
    }

    fn query_open_orders(
        &self,
        account_id: &str,
    ) -> BoxFuture<'_, Result<Vec<VenueOrderSnapshot>, CoreError>> {
        let account_id = account_id.to_string();
        Box::pin(async move {
            let guard = self.state.lock().expect("sim exchange lock poisoned");
            let venue_id = guard.config.venue_id.clone();
            let open = guard
                .orders_by_client
                .values()
                .filter(|o| o.account_id == account_id && !o.state.is_terminal())
                .map(|o| o.to_snapshot(&venue_id))
                .collect();
            Ok(open)
        })
    }

    fn query_balances(
        &self,
        account_id: &str,
    ) -> BoxFuture<'_, Result<VenueBalanceSnapshot, CoreError>> {
        let account_id = account_id.to_string();
        Box::pin(async move {
            let guard = self.state.lock().expect("sim exchange lock poisoned");
            let acct = guard.accounts.get(&account_id).cloned().unwrap_or_default();
            Ok(VenueBalanceSnapshot {
                venue_id: guard.config.venue_id.clone(),
                account_id,
                venue_available_usd: acct.available_usd,
                venue_locked_usd: acct.reserved_usd,
                venue_total_usd: acct.available_usd + acct.reserved_usd,
                observed_at_ms: guard.clock_ms,
            })
        })
    }

    fn query_positions(
        &self,
        account_id: &str,
    ) -> BoxFuture<'_, Result<Vec<VenuePositionSnapshot>, CoreError>> {
        let account_id = account_id.to_string();
        Box::pin(async move {
            let guard = self.state.lock().expect("sim exchange lock poisoned");
            let venue_id = guard.config.venue_id.clone();
            let now = guard.clock_ms;
            let positions = guard
                .accounts
                .get(&account_id)
                .map(|acct| {
                    acct.positions
                        .iter()
                        .map(|(inst, qty)| VenuePositionSnapshot {
                            venue_id: venue_id.clone(),
                            account_id: account_id.clone(),
                            instrument_id: inst.clone(),
                            quantity: *qty,
                            avg_entry_price: acct.avg_entry_price.get(inst).copied(),
                            observed_at_ms: now,
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(positions)
        })
    }

    fn poll_reports(
        &self,
        account_id: &str,
        since_seq: u64,
    ) -> BoxFuture<'_, Result<Vec<ExecutionReport>, CoreError>> {
        let account_id = account_id.to_string();
        Box::pin(async move {
            let guard = self.state.lock().expect("sim exchange lock poisoned");
            let reports = guard
                .reports_by_account
                .get(&account_id)
                .map(|list| list.iter().filter(|r| r.seq > since_seq).cloned().collect())
                .unwrap_or_default();
            Ok(reports)
        })
    }

    fn reconcile(
        &self,
        account_id: &str,
    ) -> BoxFuture<'_, Result<VenueReconcileSnapshot, CoreError>> {
        let account_id = account_id.to_string();
        Box::pin(async move {
            let guard = self.state.lock().expect("sim exchange lock poisoned");
            let venue_id = guard.config.venue_id.clone();
            let now = guard.clock_ms;
            let open_orders = guard
                .orders_by_client
                .values()
                .filter(|o| o.account_id == account_id && !o.state.is_terminal())
                .map(|o| o.to_snapshot(&venue_id))
                .collect();
            let acct = guard.accounts.get(&account_id).cloned().unwrap_or_default();
            let balances = VenueBalanceSnapshot {
                venue_id: venue_id.clone(),
                account_id: account_id.clone(),
                venue_available_usd: acct.available_usd,
                venue_locked_usd: acct.reserved_usd,
                venue_total_usd: acct.available_usd + acct.reserved_usd,
                observed_at_ms: now,
            };
            let positions = acct
                .positions
                .iter()
                .map(|(inst, qty)| VenuePositionSnapshot {
                    venue_id: venue_id.clone(),
                    account_id: account_id.clone(),
                    instrument_id: inst.clone(),
                    quantity: *qty,
                    avg_entry_price: acct.avg_entry_price.get(inst).copied(),
                    observed_at_ms: now,
                })
                .collect();
            Ok(VenueReconcileSnapshot {
                venue_id,
                account_id,
                open_orders,
                balances,
                positions,
                latest_seq: guard.next_seq,
                observed_at_ms: now,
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
    use blitzkrieg_market_api::unified_execution::ids::CommandId;
    use blitzkrieg_market_api::unified_execution::rules::{
        FeeScheduleRule, FillReportRules, OrderSubmissionRules,
    };
    use std::str::FromStr;

    fn dec(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn sample_rules(instrument_id: &str) -> InstrumentTradingRules {
        InstrumentTradingRules {
            venue_id: "sim_exchange".to_string(),
            instrument_id: instrument_id.to_string(),
            rule_version: RuleVersionId::new("sim:v1"),
            effective_from_ms: 0,
            effective_until_ms: None,
            submission: OrderSubmissionRules {
                min_order_size: dec("5"),
                max_order_size: Some(dec("1000")),
                quantity_step: dec("1"),
                price_tick: dec("0.01"),
                min_notional: Some(dec("1")),
                supported_order_types: vec![
                    UnifiedOrderType::LimitGtc,
                    UnifiedOrderType::LimitPostOnly,
                    UnifiedOrderType::FillOrKill,
                    UnifiedOrderType::FillAndKill,
                ],
                reduce_only_allows_below_min_size: false,
                full_close_allows_dust_sweep: false,
            },
            fill_report: FillReportRules {
                min_fill_size: Some(dec("1")),
                fill_quantity_step: Some(dec("1")),
            },
            fee_rules: FeeScheduleRule {
                maker_fee_bps: dec("0"),
                taker_fee_bps: dec("175"),
                fee_curve_id: Some("binary_variance_curve".to_string()),
            },
        }
    }

    #[tokio::test]
    async fn sim_exchange_matches_integer_steps_never_emits_fractional_dust_fills() {
        let sim = SimulatedExchange::new(SimExchangeConfig::default());
        sim.register_rules(sample_rules("tok-up"));
        sim.seed_account_cash("acct-1", dec("100"));
        // Book has fractional depth 3.7 shares at 0.50; quantity_step=1 means only 3 shares fill!
        sim.apply_book_snapshot(
            "tok-up",
            vec![SimBookLevel {
                price: dec("0.48"),
                size: dec("10"),
            }],
            vec![SimBookLevel {
                price: dec("0.50"),
                size: dec("3.7"),
            }],
            1_000,
        )
        .unwrap();

        let ack = sim
            .place_order(PlaceOrderCommand {
                command_id: CommandId::new("cmd-1"),
                client_order_id: ClientOrderId::new("cid-1"),
                account_id: "acct-1".to_string(),
                instrument_id: "tok-up".to_string(),
                side: Side::Buy,
                order_type: UnifiedOrderType::LimitGtc,
                price: dec("0.50"),
                quantity: dec("5"),
                semantic: OrderSemantic::Open,
                rule_version: RuleVersionId::new("sim:v1"),
                created_at_ms: 1_000,
            })
            .await
            .unwrap();
        assert!(ack.venue_order_id.is_some());

        let reports = sim.poll_reports("acct-1", 0).await.unwrap();
        assert_eq!(reports.len(), 2); // Ack + PartialFill(3)
        match &reports[1].kind {
            ExecutionReportKind::PartialFill { fill_qty, .. } => {
                assert_eq!(*fill_qty, dec("3"));
                assert!(fill_qty.fract().is_zero());
            }
            other => panic!("expected PartialFill(3), got {other:?}"),
        }

        // Remaining 2 shares rest in queue; cancel releases reserved cash cleanly.
        sim.cancel_order(CancelOrderCommand {
            command_id: CommandId::new("cmd-c1"),
            client_order_id: ClientOrderId::new("cid-1"),
            venue_order_id: ack.venue_order_id,
            account_id: "acct-1".to_string(),
            reason: "user_cancel".to_string(),
            requested_at_ms: 1_050,
        })
        .await
        .unwrap();

        let bal = sim.query_balances("acct-1").await.unwrap();
        assert_eq!(bal.venue_locked_usd, Decimal::ZERO);
        let pos = sim.query_positions("acct-1").await.unwrap();
        assert_eq!(pos.len(), 1);
        assert_eq!(pos[0].quantity, dec("3"));
    }

    #[tokio::test]
    async fn sim_exchange_enforces_conservative_queue_priority_and_no_look_ahead() {
        let sim = SimulatedExchange::new(SimExchangeConfig {
            mode: SimExecutionMode::ConservativeSimulation,
            ..Default::default()
        });
        sim.register_rules(sample_rules("tok-up"));
        sim.seed_account_cash("acct-1", dec("100"));
        sim.apply_book_snapshot(
            "tok-up",
            vec![SimBookLevel {
                price: dec("0.49"),
                size: dec("10"),
            }],
            vec![SimBookLevel {
                price: dec("0.51"),
                size: dec("10"),
            }],
            1_000,
        )
        .unwrap();

        // Rejects backwards timestamp (no-look-ahead / monotone clock).
        assert!(
            sim.apply_book_snapshot("tok-up", vec![], vec![], 999)
                .is_err()
        );

        // Post resting bid at 0.49 where 10 shares are already ahead in queue.
        sim.place_order(PlaceOrderCommand {
            command_id: CommandId::new("cmd-q1"),
            client_order_id: ClientOrderId::new("cid-q1"),
            account_id: "acct-1".to_string(),
            instrument_id: "tok-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitPostOnly,
            price: dec("0.49"),
            quantity: dec("5"),
            semantic: OrderSemantic::Open,
            rule_version: RuleVersionId::new("sim:v1"),
            created_at_ms: 1_000,
        })
        .await
        .unwrap();

        // Crossing ask of 6 shares only clears 6 of the 10 queue-ahead shares -> 0 fills yet.
        sim.apply_book_snapshot(
            "tok-up",
            vec![],
            vec![SimBookLevel {
                price: dec("0.49"),
                size: dec("6"),
            }],
            1_100,
        )
        .unwrap();
        let reports_after_first = sim.poll_reports("acct-1", 0).await.unwrap();
        assert_eq!(reports_after_first.len(), 1); // Only Ack

        // Next crossing ask of 7 shares clears remaining 4 queue-ahead + fills 3 shares!
        sim.apply_book_snapshot(
            "tok-up",
            vec![],
            vec![SimBookLevel {
                price: dec("0.49"),
                size: dec("7"),
            }],
            1_200,
        )
        .unwrap();
        let reports_after_second = sim.poll_reports("acct-1", 1).await.unwrap();
        assert_eq!(reports_after_second.len(), 1);
        match &reports_after_second[0].kind {
            ExecutionReportKind::PartialFill {
                fill_qty, is_maker, ..
            } => {
                assert_eq!(*fill_qty, dec("3"));
                assert!(*is_maker);
            }
            other => panic!("expected maker PartialFill(3), got {other:?}"),
        }
    }

    #[tokio::test]
    async fn sim_exchange_rejects_missing_rules_fractional_qty_and_fok_shortfall() {
        let sim = SimulatedExchange::new(SimExchangeConfig::default());
        sim.seed_account_cash("acct-1", dec("100"));

        // Missing rules -> Rejected.
        sim.place_order(PlaceOrderCommand {
            command_id: CommandId::new("cmd-m"),
            client_order_id: ClientOrderId::new("cid-missing"),
            account_id: "acct-1".to_string(),
            instrument_id: "unknown".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec("0.50"),
            quantity: dec("5"),
            semantic: OrderSemantic::Open,
            rule_version: RuleVersionId::new("sim:v1"),
            created_at_ms: 1_000,
        })
        .await
        .unwrap();

        sim.register_rules(sample_rules("tok-up"));
        sim.apply_book_snapshot(
            "tok-up",
            vec![],
            vec![SimBookLevel {
                price: dec("0.50"),
                size: dec("4"),
            }],
            1_000,
        )
        .unwrap();

        // Fractional quantity -> Rejected.
        sim.place_order(PlaceOrderCommand {
            command_id: CommandId::new("cmd-frac"),
            client_order_id: ClientOrderId::new("cid-frac"),
            account_id: "acct-1".to_string(),
            instrument_id: "tok-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::LimitGtc,
            price: dec("0.50"),
            quantity: dec("5.5"),
            semantic: OrderSemantic::Open,
            rule_version: RuleVersionId::new("sim:v1"),
            created_at_ms: 1_001,
        })
        .await
        .unwrap();

        // FOK with insufficient depth (4 < 5) -> Cancelled with 0 fills.
        sim.place_order(PlaceOrderCommand {
            command_id: CommandId::new("cmd-fok"),
            client_order_id: ClientOrderId::new("cid-fok"),
            account_id: "acct-1".to_string(),
            instrument_id: "tok-up".to_string(),
            side: Side::Buy,
            order_type: UnifiedOrderType::FillOrKill,
            price: dec("0.50"),
            quantity: dec("5"),
            semantic: OrderSemantic::Open,
            rule_version: RuleVersionId::new("sim:v1"),
            created_at_ms: 1_002,
        })
        .await
        .unwrap();

        let reports = sim.poll_reports("acct-1", 0).await.unwrap();
        assert!(matches!(
            reports[0].kind,
            ExecutionReportKind::Rejected { .. }
        ));
        assert!(matches!(
            reports[1].kind,
            ExecutionReportKind::Rejected { .. }
        ));
        assert!(matches!(
            reports[2].kind,
            ExecutionReportKind::Acknowledged { .. }
        ));
        assert!(matches!(
            reports[3].kind,
            ExecutionReportKind::CancelCommandAcknowledged { .. }
        ));
        assert_eq!(sim.query_positions("acct-1").await.unwrap().len(), 0);
    }
}
