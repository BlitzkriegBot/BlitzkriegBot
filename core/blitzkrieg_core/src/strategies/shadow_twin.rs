//! Shadow twins: replay a strategy's **own** entry/exit logic against a
//! counterfactual parameter set (E2-c / #28).
//!
//! The pre-E2-c shadow variant re-implemented spread_arb's entry discipline
//! inside the kernel, so "evaluate the variant" meant "evaluate a kernel-side
//! copy of one strategy". That cannot be extended to a second strategy, and it
//! drifts from the strategy it claims to model.
//!
//! Now a strategy produces a **twin**: an independent instance of itself with a
//! parameter set applied. The kernel wraps that twin in
//! [`EngineStrategyShadow`], which builds the same [`StrategyCtx`] a live
//! evaluation gets and calls the twin's own `find_candidates` /
//! `take_exit_intents`. Whatever the strategy decides for real is what the
//! shadow decides — in-tree or loaded from a dylib (external remains only a
//! loading difference).

use super::{EngineStrategy, StrategyCtx};
use crate::exit_policy::{
    ExitConfig, ExitState, ExitTickInput, decide_exit, taker_fee_pct, update_exit_state,
};
use crate::model::{CryptoMarket, OrderbookSnapshot};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use std::collections::{HashMap, HashSet, VecDeque};
use strategy_logic::params::{KnobSpec, StrategyParams};

/// One strategy's shadow contract: what it declares evolvable, and how to build
/// an independent twin with a parameter set applied.
///
/// A strategy that returns `None` from `EngineStrategy::shadow_factory` — or an
/// empty knob declaration — has explicitly declared itself **not evolvable**.
/// The kernel then builds no variants for it and records that fact, rather than
/// inventing a counterfactual it cannot honestly run.
pub trait ShadowFactory: Send + Sync {
    fn strategy(&self) -> String;
    /// Declared knobs: names, the values in force, and the domains.
    fn knobs(&self) -> Vec<KnobSpec>;
    /// Build a twin with `params` applied to its own logic. `None` when the twin
    /// cannot be created (e.g. the source strategy is gone).
    fn make(&self, params: &StrategyParams) -> Option<Box<dyn EngineStrategy>>;
}

/// The instantaneous, read-only view a shadow twin gets for one tick: the same
/// shape a live evaluation sees (round markets, this token's book, round
/// timing). No credentials, OME or venue handle is reachable from here, so a
/// twin can only ever produce an intent.
pub struct ShadowTickCtx<'a> {
    pub markets: &'a [CryptoMarket],
    pub token_id: &'a str,
    pub book: &'a OrderbookSnapshot,
    pub round_slot: i64,
    pub time_left_sec: i64,
    pub now_ms: i64,
}

/// What one shadow tick produced.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ShadowTickResult {
    /// The twin would rest this entry bid (price only; the kernel sizes it).
    pub entry: Option<Decimal>,
    /// The twin's own close reasons for this token, in order.
    pub exit_reasons: Vec<String>,
}

/// Wraps a strategy twin so the shadow engine can replay a tick through the
/// strategy's own code path.
pub struct EngineStrategyShadow {
    inner: Box<dyn EngineStrategy>,
    /// Multi-token book cache for the active round so strategies inspecting
    /// both Up and Down (or sibling) books receive the full live view.
    books: HashMap<String, OrderbookSnapshot>,
}

impl EngineStrategyShadow {
    pub fn new(inner: Box<dyn EngineStrategy>) -> Self {
        Self {
            inner,
            books: HashMap::new(),
        }
    }

    pub fn name(&self) -> String {
        self.inner.name().to_string()
    }

    /// Forward a closed kline bar into the twin strategy.
    pub fn on_kline(&mut self, kline: &crate::kline::Kline) {
        self.inner.on_kline(kline);
    }

    /// Forward a live/replay spot price update into the twin strategy so
    /// spot-driven Lua strategies (e.g. fair-value dislocation) receive the
    /// exact same underlying price stream as live execution.
    pub fn on_spot(&mut self, asset: &str, price: Decimal, now_ms: i64) {
        self.inner.on_spot(asset, price, now_ms);
    }

    /// A new round: reset the twin's per-round state and seed multi-token books.
    pub fn on_round(
        &mut self,
        markets: &[CryptoMarket],
        seeds: &[(String, OrderbookSnapshot)],
        now_ms: i64,
    ) {
        self.books.clear();
        let slot = markets.first().map(|m| m.round_slot).unwrap_or(0);
        let time_left_sec = markets
            .first()
            .map(|m| ((m.expires_at_ms - now_ms) / 1000).max(0))
            .unwrap_or(0);
        self.inner.on_round(slot, time_left_sec, now_ms);
        for (token_id, snap) in seeds {
            self.books.insert(token_id.clone(), snap.clone());
            self.inner.on_book(token_id, snap, now_ms);
        }
    }

    /// Feed the tick and ask the twin what it would do, serving both the
    /// ticked token and any cached sibling/opposite token books in the round.
    pub fn on_tick(&mut self, ctx: &ShadowTickCtx<'_>) -> ShadowTickResult {
        self.books
            .insert(ctx.token_id.to_string(), ctx.book.clone());
        self.inner.on_book(ctx.token_id, ctx.book, ctx.now_ms);

        let token = ctx.token_id;
        let book = ctx.book;
        let books_ref = &self.books;
        let fresh = move |t: &str| -> Option<OrderbookSnapshot> {
            if t == token {
                Some(book.clone())
            } else {
                books_ref.get(t).cloned()
            }
        };
        let sctx = StrategyCtx::new(
            ctx.markets,
            ctx.round_slot,
            ctx.time_left_sec,
            ctx.now_ms,
            &fresh,
        );
        let mut out = ShadowTickResult::default();
        for sig in self.inner.find_candidates(&sctx) {
            if sig.token_id == token && out.entry.is_none() {
                out.entry = Some(sig.price);
            }
        }
        for intent in self.inner.take_exit_intents() {
            if intent.token_id == token {
                out.exit_reasons.push(intent.reason);
            }
        }
        let _ = self.inner.take_breaks();
        out
    }
}

/// The fixed virtual position size of a twin. The live host owns sizing; a
/// shadow can never reach it, so the replay carries this constant — but the
/// fillability checks below still require the book to actually cover it.
const TWIN_SHARES: Decimal = dec!(10);

/// A virtual position opened by a twin, priced by the shared exit policy.
#[derive(Debug, Clone)]
struct TwinPosition {
    entry_price: Decimal,
    entry_fee_usd: Decimal,
    shares: Decimal,
    entered_at_ms: i64,
    expires_at_ms: i64,
    mfe: Decimal,
    mae: Decimal,
    state: ExitState,
}

/// Detailed closed-trade record emitted for microstructure episode telemetry.
#[derive(Debug, Clone, PartialEq)]
pub struct ClosedTwinTrade {
    pub exit_ms: i64,
    pub token_id: String,
    pub entry_price: Decimal,
    pub exit_price: Decimal,
    pub net_pnl: Decimal,
    pub hold_sec: i64,
    pub mfe: Decimal,
    pub mae: Decimal,
}

#[derive(Debug, Clone)]
struct InflightEntry {
    limit_price: Decimal,
    execute_at_ms: i64,
    expires_at_ms: i64,
}

/// F7 / P1-4 — entry fillability & realistic ask-ladder VWAP sweep: a crossing
/// buy up to `limit` fills against the best (lowest-priced) asks priced at or
/// below `limit`. Returns the volume-weighted fill price when total offer depth
/// covers `shares`, or `None` when the book cannot cover the full size.
fn executable_ask_for_size(
    book: &OrderbookSnapshot,
    limit: Decimal,
    shares: Decimal,
) -> Option<Decimal> {
    if shares <= Decimal::ZERO {
        return None;
    }
    let mut eligible: Vec<(Decimal, Decimal)> = book
        .asks
        .iter()
        .copied()
        .filter(|(p, s)| *p > Decimal::ZERO && *p <= limit && *s > Decimal::ZERO)
        .collect();
    eligible.sort_by_key(|(p, _)| *p);
    let mut remaining = shares;
    let mut notional = Decimal::ZERO;
    for (p, s) in eligible {
        let take = s.min(remaining);
        notional += p * take;
        remaining -= take;
        if remaining <= Decimal::ZERO {
            break;
        }
    }
    if remaining > Decimal::ZERO {
        return None;
    }
    Some(notional / shares)
}

/// F7 — exit fillability: the price a long of `shares` can actually SELL at
/// right now, as the volume-weighted sweep of the bid ladder. `None` when
/// there is no bid at all, or the ladder cannot cover the size: a mid or a
/// reference price is never an executable exit (the +0.421937 phantom the
/// audit caught came exactly from that fallback).
fn executable_bid_for_size(book: &OrderbookSnapshot, shares: Decimal) -> Option<Decimal> {
    if book.best_bid <= Decimal::ZERO {
        return None;
    }
    let mut remaining = shares;
    let mut notional = Decimal::ZERO;
    for (p, s) in &book.bids {
        let take = (*s).min(remaining);
        notional += *p * take;
        remaining -= take;
        if remaining <= Decimal::ZERO {
            break;
        }
    }
    if remaining > Decimal::ZERO || shares <= Decimal::ZERO {
        return None;
    }
    Some(notional / shares)
}

const MAKER_RESTING_TTL_MS: i64 = 15_000;
const MAKER_ADVERSE_DRIFT: Decimal = dec!(0.04);

#[derive(Debug, Clone)]
struct RestingMakerEntry {
    limit_price: Decimal,
    placed_at_ms: i64,
    execute_at_ms: i64,
    expires_at_ms: i64,
    activated: bool,
    cancel_at_ms: Option<i64>,
}

/// One virtual variant: a strategy twin driven tick-by-tick with the shared exit
/// policy managing its virtual positions. Observation-only — it holds no
/// ledger, OME or venue handle, so it cannot reach real money.
pub struct TwinReplay {
    twin: EngineStrategyShadow,
    entry_maker: bool,
    holds_to_settlement: bool,
    exit_cfg: ExitConfig,
    open: HashMap<String, TwinPosition>,
    /// (exit_ms, net_pnl) of closed virtual trades, oldest first.
    trades: VecDeque<(i64, Decimal)>,
    /// Detailed closed trades drained by the evolution episode recorder.
    closed_details: VecDeque<ClosedTwinTrade>,
    /// Last KNOWN-executable bid per token (F7): the only price a position
    /// forced out at a round boundary may settle at.
    last_bids: HashMap<String, Decimal>,
    /// Host-calibrated execution delay (ms) injected into virtual order flight.
    exec_delay_ms: i64,
    /// Live-calibrated realized Taker BUY implementation shortfall (price units).
    taker_slippage_penalty: Decimal,
    /// Live-calibrated 5s passive Maker BUY adverse markout cost (price units).
    maker_adverse_markout_penalty: Decimal,
    pending_entries: HashMap<String, InflightEntry>,
    resting_makers: HashMap<String, RestingMakerEntry>,
    pending_exits: HashMap<String, i64>,
}

impl TwinReplay {
    pub fn new(twin: Box<dyn EngineStrategy>, exit_cfg: &ExitConfig) -> Self {
        let entry_maker = twin.entry_maker();
        let holds_to_settlement = twin.holds_to_settlement();
        Self {
            twin: EngineStrategyShadow::new(twin),
            entry_maker,
            holds_to_settlement,
            exit_cfg: exit_cfg.clone(),
            open: HashMap::new(),
            trades: VecDeque::new(),
            closed_details: VecDeque::new(),
            last_bids: HashMap::new(),
            exec_delay_ms: 0,
            taker_slippage_penalty: Decimal::ZERO,
            maker_adverse_markout_penalty: Decimal::ZERO,
            pending_entries: HashMap::new(),
            resting_makers: HashMap::new(),
            pending_exits: HashMap::new(),
        }
    }

    pub fn set_exec_delay_ms(&mut self, delay_ms: i64) {
        self.exec_delay_ms = delay_ms.max(0);
    }

    /// Inject live-calibrated Taker implementation shortfall and passive Maker
    /// 5s adverse markout costs into shadow twin fill pricing (Sim-to-Real parity).
    pub fn set_execution_friction(&mut self, taker_slippage: Decimal, maker_adverse_cost: Decimal) {
        self.taker_slippage_penalty = taker_slippage
            .max(Decimal::ZERO)
            .min(crate::sre::MAX_SLIPPAGE_PENALTY);
        self.maker_adverse_markout_penalty = maker_adverse_cost
            .max(Decimal::ZERO)
            .min(crate::sre::MAX_MAKER_MARKOUT_PENALTY);
    }

    pub fn on_kline(&mut self, kline: &crate::kline::Kline) {
        self.twin.on_kline(kline);
    }

    pub fn on_spot(&mut self, asset: &str, price: Decimal, now_ms: i64) {
        self.twin.on_spot(asset, price, now_ms);
    }

    pub fn take_closed_details(&mut self) -> Vec<ClosedTwinTrade> {
        self.closed_details.drain(..).collect()
    }

    pub fn strategy(&self) -> String {
        self.twin.name()
    }

    pub fn open_positions(&self) -> usize {
        self.open.len()
    }

    pub fn on_round(
        &mut self,
        markets: &[CryptoMarket],
        seeds: &[(String, OrderbookSnapshot)],
        now_ms: i64,
    ) {
        self.twin.on_round(markets, seeds, now_ms);
        let valid: HashSet<&str> = markets
            .iter()
            .flat_map(|m| [m.up_token_id.as_str(), m.down_token_id.as_str()])
            .collect();
        self.pending_entries
            .retain(|t, _| valid.contains(t.as_str()));
        self.resting_makers
            .retain(|t, _| valid.contains(t.as_str()));
        self.pending_exits.retain(|t, _| valid.contains(t.as_str()));
        let dropped: Vec<(String, TwinPosition)> = self
            .open
            .iter()
            .filter(|(t, _)| !valid.contains(t.as_str()))
            .map(|(t, p)| (t.clone(), p.clone()))
            .collect();
        for (token, pos) in dropped {
            let (exit_price, pnl) = match self.last_bids.get(&token).copied() {
                Some(bid) if bid > Decimal::ZERO && self.holds_to_settlement => {
                    let settle_px = if bid > dec!(0.50) {
                        Decimal::ONE
                    } else {
                        Decimal::ZERO
                    };
                    let gross = (settle_px - pos.entry_price) * pos.shares;
                    (settle_px, gross - pos.entry_fee_usd)
                }
                Some(bid) if bid > Decimal::ZERO => {
                    let gross = (bid - pos.entry_price) * pos.shares;
                    let exit_fee = taker_fee_pct(bid) / Decimal::ONE_HUNDRED * bid * pos.shares;
                    (bid, gross - pos.entry_fee_usd - exit_fee)
                }
                _ => (
                    Decimal::ZERO,
                    -(pos.entry_price * pos.shares + pos.entry_fee_usd),
                ),
            };
            self.trades.push_back((now_ms, pnl));
            self.closed_details.push_back(ClosedTwinTrade {
                exit_ms: now_ms,
                token_id: token.clone(),
                entry_price: pos.entry_price,
                exit_price,
                net_pnl: pnl,
                hold_sec: (now_ms - pos.entered_at_ms).max(0) / 1000,
                mfe: pos.mfe,
                mae: pos.mae,
            });
            self.last_bids.remove(&token);
        }
        self.open.retain(|t, _| valid.contains(t.as_str()));
        self.last_bids
            .retain(|t, _| valid.contains(t.as_str()) || self.open.contains_key(t));
    }

    pub fn on_tick(&mut self, ctx: &ShadowTickCtx<'_>) -> bool {
        let token = ctx.token_id;

        if let Some(bid) = executable_bid_for_size(ctx.book, TWIN_SHARES) {
            self.last_bids.insert(token.to_string(), bid);
        }

        // Advance any resting passive Maker order under strict TradeThrough
        // physics (`best_ask < limit_price`, 0% maker fee, arrival-time post-only
        // rejection, PendingCancel in-flight adverse fill race, 15s stale TTL,
        // and 0.04 runaway-drift cancellation matching live sweeps).
        if !self.open.contains_key(token)
            && let Some(mut maker) = self.resting_makers.get(token).cloned()
        {
            if !maker.activated {
                if ctx.now_ms >= maker.execute_at_ms {
                    let expired = maker.expires_at_ms > 0 && ctx.now_ms >= maker.expires_at_ms;
                    let would_cross_on_arrival =
                        ctx.book.best_ask > Decimal::ZERO && maker.limit_price >= ctx.book.best_ask;
                    if expired || would_cross_on_arrival {
                        self.resting_makers.remove(token);
                    } else {
                        maker.activated = true;
                        self.resting_makers.insert(token.to_string(), maker);
                    }
                }
            } else if maker.cancel_at_ms.is_some_and(|t| ctx.now_ms >= t) {
                self.resting_makers.remove(token);
            } else {
                let stale = ctx.now_ms.saturating_sub(maker.placed_at_ms) >= MAKER_RESTING_TTL_MS;
                let runaway = ctx.book.best_bid > Decimal::ZERO
                    && ctx.book.best_bid >= maker.limit_price + MAKER_ADVERSE_DRIFT;
                let expired = maker.expires_at_ms > 0 && ctx.now_ms >= maker.expires_at_ms;
                let mut cancelled_immediately = false;
                if maker.cancel_at_ms.is_none() && (stale || runaway || expired) {
                    if self.exec_delay_ms > 0 {
                        maker.cancel_at_ms = Some(ctx.now_ms.saturating_add(self.exec_delay_ms));
                        self.resting_makers.insert(token.to_string(), maker.clone());
                    } else {
                        self.resting_makers.remove(token);
                        cancelled_immediately = true;
                    }
                }
                if !cancelled_immediately
                    && ctx.now_ms >= maker.execute_at_ms
                    && ctx.book.best_ask > Decimal::ZERO
                    && ctx.book.best_ask < maker.limit_price
                {
                    let fillable_shares = if ctx.book.asks.is_empty() {
                        TWIN_SHARES
                    } else {
                        let strict_depth: Decimal = ctx
                            .book
                            .asks
                            .iter()
                            .filter(|(p, s)| {
                                *p > Decimal::ZERO && *p < maker.limit_price && *s > Decimal::ZERO
                            })
                            .map(|(_, s)| *s)
                            .sum();
                        TWIN_SHARES.min(strict_depth)
                    };
                    if fillable_shares > Decimal::ZERO {
                        self.resting_makers.remove(token);
                        let eff_entry = (maker.limit_price + self.maker_adverse_markout_penalty)
                            .min(dec!(0.99));
                        self.open.insert(
                            token.to_string(),
                            TwinPosition {
                                entry_price: eff_entry,
                                entry_fee_usd: Decimal::ZERO,
                                shares: fillable_shares,
                                entered_at_ms: ctx.now_ms,
                                expires_at_ms: maker.expires_at_ms,
                                mfe: Decimal::ZERO,
                                mae: Decimal::ZERO,
                                state: ExitState::new(eff_entry, ctx.now_ms),
                            },
                        );
                    }
                }
            }
        }

        // Advance any delayed in-flight entry whose flight time has elapsed.
        if !self.open.contains_key(token)
            && let Some(inflight) = self.pending_entries.get(token)
            && ctx.now_ms >= inflight.execute_at_ms
        {
            let inflight = self.pending_entries.remove(token).unwrap();
            if let Some(fill_price) =
                executable_ask_for_size(ctx.book, inflight.limit_price, TWIN_SHARES)
            {
                let eff_fill = (fill_price + self.taker_slippage_penalty).min(dec!(0.99));
                let entry_fee_usd =
                    taker_fee_pct(eff_fill) / Decimal::ONE_HUNDRED * eff_fill * TWIN_SHARES;
                self.open.insert(
                    token.to_string(),
                    TwinPosition {
                        entry_price: eff_fill,
                        entry_fee_usd,
                        shares: TWIN_SHARES,
                        entered_at_ms: ctx.now_ms,
                        expires_at_ms: inflight.expires_at_ms,
                        mfe: Decimal::ZERO,
                        mae: Decimal::ZERO,
                        state: ExitState::new(eff_fill, ctx.now_ms),
                    },
                );
            }
        }

        if let Some(pos) = self.open.get_mut(token) {
            if ctx.book.best_bid > Decimal::ZERO {
                let excursion = ctx.book.best_bid - pos.entry_price;
                if excursion > pos.mfe {
                    pos.mfe = excursion;
                }
                if excursion < pos.mae {
                    pos.mae = excursion;
                }
            }
            update_exit_state(
                &mut pos.state,
                pos.entry_price,
                Some(ctx.book),
                ctx.now_ms,
                &self.exit_cfg,
            );
            let time_left = (pos.expires_at_ms - ctx.now_ms) / 1000;
            let hold = (ctx.now_ms - pos.entered_at_ms).max(0) / 1000;
            let policy_exit = decide_exit(ExitTickInput {
                entry_price: pos.entry_price,
                book: Some(ctx.book),
                fallback_price: Some(ctx.book.mid_price),
                time_left_sec: time_left,
                hold_sec: hold,
                state: &pos.state,
                now_ms: ctx.now_ms,
                cfg: &self.exit_cfg,
            })
            .is_some();
            let (twin_res, twin_panicked) = catch(&mut self.twin, ctx);
            let twin_exit = !twin_res.exit_reasons.is_empty();
            if twin_panicked {
                return true;
            }
            if policy_exit || twin_exit {
                if self.exec_delay_ms > 0 {
                    self.pending_exits
                        .entry(token.to_string())
                        .or_insert(ctx.now_ms + self.exec_delay_ms);
                } else {
                    self.pending_exits.insert(token.to_string(), ctx.now_ms);
                }
            }
            let exit_due = self
                .pending_exits
                .get(token)
                .is_some_and(|t| ctx.now_ms >= *t);
            if exit_due && let Some(exit_price) = executable_bid_for_size(ctx.book, pos.shares) {
                let (entry, entry_fee, shares, entered_at, mfe, mae) = (
                    pos.entry_price,
                    pos.entry_fee_usd,
                    pos.shares,
                    pos.entered_at_ms,
                    pos.mfe,
                    pos.mae,
                );
                let gross = (exit_price - entry) * shares;
                let exit_fee =
                    taker_fee_pct(exit_price) / Decimal::ONE_HUNDRED * exit_price * shares;
                let net_pnl = gross - entry_fee - exit_fee;
                self.trades.push_back((ctx.now_ms, net_pnl));
                self.closed_details.push_back(ClosedTwinTrade {
                    exit_ms: ctx.now_ms,
                    token_id: token.to_string(),
                    entry_price: entry,
                    exit_price,
                    net_pnl,
                    hold_sec: (ctx.now_ms - entered_at).max(0) / 1000,
                    mfe,
                    mae,
                });
                self.open.remove(token);
                self.pending_exits.remove(token);
            }
            return false;
        }

        let (res, panicked) = catch(&mut self.twin, ctx);
        if let Some(entry) = res.entry {
            let expires_at_ms = ctx.now_ms + ctx.time_left_sec.max(0) * 1000;
            if self.entry_maker {
                // Post-only passive Maker: only rest strictly below best_ask
                // (crossing bids would be rejected WouldCross on Polymarket).
                let post_only_ok = ctx.book.best_ask <= Decimal::ZERO || entry < ctx.book.best_ask;
                if post_only_ok && entry > Decimal::ZERO {
                    self.resting_makers
                        .entry(token.to_string())
                        .or_insert(RestingMakerEntry {
                            limit_price: entry,
                            placed_at_ms: ctx.now_ms,
                            execute_at_ms: ctx.now_ms + self.exec_delay_ms,
                            expires_at_ms,
                            activated: self.exec_delay_ms == 0,
                            cancel_at_ms: None,
                        });
                }
            } else if self.exec_delay_ms > 0 {
                self.pending_entries
                    .entry(token.to_string())
                    .or_insert(InflightEntry {
                        limit_price: entry,
                        execute_at_ms: ctx.now_ms + self.exec_delay_ms,
                        expires_at_ms,
                    });
            } else if let Some(fill_price) = executable_ask_for_size(ctx.book, entry, TWIN_SHARES) {
                let eff_fill = (fill_price + self.taker_slippage_penalty).min(dec!(0.99));
                let entry_fee_usd =
                    taker_fee_pct(eff_fill) / Decimal::ONE_HUNDRED * eff_fill * TWIN_SHARES;
                self.open.insert(
                    token.to_string(),
                    TwinPosition {
                        entry_price: eff_fill,
                        entry_fee_usd,
                        shares: TWIN_SHARES,
                        entered_at_ms: ctx.now_ms,
                        expires_at_ms,
                        mfe: Decimal::ZERO,
                        mae: Decimal::ZERO,
                        state: ExitState::new(eff_fill, ctx.now_ms),
                    },
                );
            }
        }
        panicked
    }

    /// Drop closed trades older than the window and return a snapshot of the
    /// rest as `(exit_ms, net_pnl)`, oldest first. The caller (the evolution
    /// evaluator) owns the metric definitions so they live in exactly one place.
    pub fn windowed_trades(&mut self, window_secs: i64, now_ms: i64) -> Vec<(i64, Decimal)> {
        // Retain at least 24h of closed twin trades so short-window shadow
        // evolution checks do not discard the longer horizon needed by
        // Smart Routing EV promotion/demotion.
        let retain_secs = window_secs.max(86_400);
        let prune_cutoff = now_ms - retain_secs * 1000;
        while let Some((t, _)) = self.trades.front() {
            if *t < prune_cutoff {
                self.trades.pop_front();
            } else {
                break;
            }
        }
        let cutoff = now_ms - window_secs * 1000;
        self.trades
            .iter()
            .copied()
            .filter(|(t, _)| *t >= cutoff)
            .collect()
    }

    /// Total closed virtual trades ever (not windowed) — observability only.
    pub fn closed_trades(&self) -> usize {
        self.trades.len()
    }
}

/// Run one tick through the twin under `catch_unwind`. A panicking twin yields
/// `(default result, true)`: the panic is ABSORBED here — nothing ever
/// propagates into the live strategy path — but the boolean surfaces it so the
/// caller (`TwinReplay::on_tick`) can report it and the evolution loop can
/// quarantine a permanently panicking twin (KI-23) instead of re-ticking it
/// forever, silently.
pub fn catch(twin: &mut EngineStrategyShadow, ctx: &ShadowTickCtx<'_>) -> (ShadowTickResult, bool) {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| twin.on_tick(ctx))) {
        Ok(res) => (res, false),
        Err(_) => (ShadowTickResult::default(), true),
    }
}

/// Assemble the read-only tick view a twin is served (no credentials, no
/// venue, no OME — structurally out of reach).
pub fn tick_ctx<'a>(
    markets: &'a [CryptoMarket],
    token_id: &'a str,
    book: &'a OrderbookSnapshot,
    round_slot: i64,
    time_left_sec: i64,
    now_ms: i64,
) -> ShadowTickCtx<'a> {
    ShadowTickCtx {
        markets,
        token_id,
        book,
        round_slot,
        time_left_sec,
        now_ms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::SignalDirection;
    use crate::signal::TradeSignal;
    use crate::strategies::StrategyExitIntent;
    use rust_decimal::prelude::FromPrimitive;

    /// A test-only twin: emits a fixed entry price (and, when asked, a close
    /// intent) on every tick, so a test can pin the exact quote and let the
    /// replay's own fillability check decide whether a position may exist.
    struct StubStrategy {
        token: String,
        entry: Option<Decimal>,
        exit: bool,
    }

    impl EngineStrategy for StubStrategy {
        fn name(&self) -> &str {
            "stub"
        }
        fn on_book(&mut self, _t: &str, _s: &OrderbookSnapshot, _now: i64) {}
        fn on_round(&mut self, _slot: i64, _tl: i64, _now: i64) {}
        fn find_candidates(&mut self, ctx: &StrategyCtx<'_>) -> Vec<TradeSignal> {
            let Some(price) = self.entry else {
                return Vec::new();
            };
            let market = &ctx.markets()[0];
            vec![TradeSignal {
                strategy: "stub".into(),
                account_id: blitzkrieg_market_api::DEFAULT_ACCOUNT_ID.to_string(),
                asset: market.asset.clone(),
                direction: SignalDirection::Up,
                token_id: self.token.clone(),
                condition_id: market.condition_id.clone(),
                price,
                reason: "stub".into(),
                shares: None,
                pair: None,
            }]
        }
        fn take_exit_intents(&mut self) -> Vec<StrategyExitIntent> {
            if self.exit {
                vec![StrategyExitIntent {
                    token_id: self.token.clone(),
                    reason: "stub-close".into(),
                    account_id: blitzkrieg_market_api::DEFAULT_ACCOUNT_ID.to_string(),
                    use_maker: false,
                    exit_price: None,
                }]
            } else {
                Vec::new()
            }
        }
    }

    fn market(up: &str, down: &str) -> CryptoMarket {
        CryptoMarket {
            asset: "BTC".into(),
            condition_id: "c".into(),
            question_id: "q".into(),
            up_token_id: up.into(),
            down_token_id: down.into(),
            up_price: dec!(0.5),
            down_price: dec!(0.5),
            expires_at_ms: 900_000,
            round_slot: 1,
            round_duration_sec: 900,
            archive_verdict: false,
            venue: String::new(),
            neg_risk: false,
            question: "?".into(),
        }
    }

    fn book(bids: &[(f64, i64)], asks: &[(f64, i64)]) -> OrderbookSnapshot {
        OrderbookSnapshot::from_levels(
            "t",
            bids.iter()
                .map(|(p, s)| (Decimal::from_f64(*p).unwrap(), Decimal::from(*s)))
                .collect(),
            asks.iter()
                .map(|(p, s)| (Decimal::from_f64(*p).unwrap(), Decimal::from(*s)))
                .collect(),
            0,
        )
    }

    /// The audit's scenario: bid/ask = 0.49/0.51 with a 0.44 entry signal.
    /// No ask at or below 0.44 exists, so the bid could never trade — the old
    /// replay booked +0.421937 off exactly such a book.
    #[test]
    fn an_entry_needs_offer_depth_at_or_below_the_limit() {
        let m = market("t", "t-d");
        let mut rp = TwinReplay::new(
            Box::new(StubStrategy {
                token: "t".into(),
                entry: Some(dec!(0.44)),
                exit: false,
            }),
            &ExitConfig::default(),
        );

        // 0.49/0.51: the offer never reaches the 0.44 limit → no entry.
        rp.on_tick(&tick_ctx(
            std::slice::from_ref(&m),
            "t",
            &book(&[(0.49, 100)], &[(0.51, 1000)]),
            1,
            880,
            1_000,
        ));
        assert_eq!(rp.open_positions(), 0, "no offer at the limit, no position");

        // An offer AT the limit but thinner than the position → still no fill.
        rp.on_tick(&tick_ctx(
            std::slice::from_ref(&m),
            "t",
            &book(&[(0.49, 100)], &[(0.44, 5)]),
            1,
            880,
            2_000,
        ));
        assert_eq!(rp.open_positions(), 0, "5 offered shares cannot fill 10");

        // Full size at/below the limit → the resting bid fills.
        rp.on_tick(&tick_ctx(
            std::slice::from_ref(&m),
            "t",
            &book(&[(0.49, 100)], &[(0.44, 10)]),
            1,
            880,
            3_000,
        ));
        assert_eq!(rp.open_positions(), 1, "10 offered at the limit fill 10");
    }

    /// Depth across levels counts too: 6 at 0.43 + 4 at 0.44 covers 10 shares
    /// at prices not worse than a 0.44 limit; moving one level out of the band
    /// leaves only 6.
    #[test]
    fn fillable_depth_accumulates_only_within_the_limit() {
        let m = market("t", "t-d");
        let mut rp = TwinReplay::new(
            Box::new(StubStrategy {
                token: "t".to_string(),
                entry: Some(dec!(0.44)),
                exit: false,
            }),
            &ExitConfig::default(),
        );

        rp.on_tick(&tick_ctx(
            std::slice::from_ref(&m),
            "t",
            &book(&[(0.49, 100)], &[(0.44, 4), (0.43, 6)]),
            1,
            880,
            1_000,
        ));
        assert_eq!(rp.open_positions(), 1, "4 + 6 = 10 shares at <= 0.44 fill");

        let mut rp2 = TwinReplay::new(
            Box::new(StubStrategy {
                token: "t".to_string(),
                entry: Some(dec!(0.44)),
                exit: false,
            }),
            &ExitConfig::default(),
        );
        rp2.on_tick(&tick_ctx(
            std::slice::from_ref(&m),
            "t",
            &book(&[(0.49, 100)], &[(0.44, 4), (0.45, 6)]),
            1,
            880,
            1_000,
        ));
        assert_eq!(
            rp2.open_positions(),
            0,
            "the 0.45 level is worse than the limit"
        );
    }

    /// An exit only books against a REAL bid deep enough for the position. A
    /// close decided without one stays open (and settles at the round
    /// boundary) rather than being priced off a mid.
    #[test]
    fn an_exit_only_fills_against_a_deep_enough_bid() {
        let m = market("t", "t-d");
        let mut rp = TwinReplay::new(
            Box::new(StubStrategy {
                token: "t".to_string(),
                entry: Some(dec!(0.44)),
                exit: true,
            }),
            &ExitConfig::default(),
        );
        rp.on_tick(&tick_ctx(
            std::slice::from_ref(&m),
            "t",
            &book(&[(0.49, 100)], &[(0.44, 10)]),
            1,
            880,
            1_000,
        ));
        assert_eq!(rp.open_positions(), 1);

        // Close intent + no bid at all: the old code sold into the mid.
        rp.on_tick(&tick_ctx(
            std::slice::from_ref(&m),
            "t",
            &book(&[], &[(0.51, 1000)]),
            1,
            880,
            2_000,
        ));
        assert_eq!(rp.open_positions(), 1, "no bid, no exit");
        assert_eq!(rp.closed_trades(), 0, "nothing booked off a bidless book");

        // A bid thinner than the position cannot absorb it either.
        rp.on_tick(&tick_ctx(
            std::slice::from_ref(&m),
            "t",
            &book(&[(0.49, 5)], &[(0.51, 1000)]),
            1,
            880,
            3_000,
        ));
        assert_eq!(rp.open_positions(), 1, "5 bid shares cannot absorb 10");
        assert_eq!(rp.closed_trades(), 0);

        // A full-size bid books the exit at that bid.
        rp.on_tick(&tick_ctx(
            std::slice::from_ref(&m),
            "t",
            &book(&[(0.49, 100)], &[(0.51, 1000)]),
            1,
            880,
            4_000,
        ));
        assert_eq!(rp.open_positions(), 0);
        assert_eq!(rp.closed_trades(), 1);
        let trades = rp.windowed_trades(10_000, 5_000);
        let expected_entry_fee =
            taker_fee_pct(dec!(0.44)) / Decimal::ONE_HUNDRED * dec!(0.44) * TWIN_SHARES;
        let expected_exit_fee =
            taker_fee_pct(dec!(0.49)) / Decimal::ONE_HUNDRED * dec!(0.49) * TWIN_SHARES;
        assert_eq!(
            trades[0].1,
            (dec!(0.49) - dec!(0.44)) * TWIN_SHARES - expected_entry_fee - expected_exit_fee,
            "exit fills at the bid and deducts both entry and exit taker fees"
        );
    }

    /// A position whose market leaves the round is SETTLED, never deleted:
    /// at the last known executable bid when there is one.
    #[test]
    fn a_round_dropped_position_settles_at_its_last_known_bid() {
        let m = market("t", "t-d");
        let mut rp = TwinReplay::new(
            Box::new(StubStrategy {
                token: "t".to_string(),
                entry: Some(dec!(0.44)),
                exit: false,
            }),
            &ExitConfig::default(),
        );
        rp.on_tick(&tick_ctx(
            std::slice::from_ref(&m),
            "t",
            &book(&[(0.49, 100)], &[(0.44, 10)]),
            1,
            880,
            1_000,
        ));
        // Keep the position open (no exit intent; -9% is far from the 12% stop)
        // while the book prints a fresh executable bid.
        rp.on_tick(&tick_ctx(
            std::slice::from_ref(&m),
            "t",
            &book(&[(0.40, 100)], &[(0.42, 100)]),
            1,
            870,
            2_000,
        ));
        assert_eq!(rp.open_positions(), 1);

        // New round without the token: settle at the last known bid (0.40).
        let next = market("u", "d");
        rp.on_round(std::slice::from_ref(&next), &[], 5_000);
        assert_eq!(rp.open_positions(), 0);
        assert_eq!(rp.closed_trades(), 1);
        let trades = rp.windowed_trades(10_000, 6_000);
        let expected_entry_fee =
            taker_fee_pct(dec!(0.44)) / Decimal::ONE_HUNDRED * dec!(0.44) * TWIN_SHARES;
        let expected_exit_fee =
            taker_fee_pct(dec!(0.40)) / Decimal::ONE_HUNDRED * dec!(0.40) * TWIN_SHARES;
        assert_eq!(
            trades[0].1,
            (dec!(0.40) - dec!(0.44)) * TWIN_SHARES - expected_entry_fee - expected_exit_fee,
            "the dropped position books its exit at the last executable bid with two-sided fees"
        );
    }

    /// Without ANY known executable bid the settlement must not invent a
    /// price: the full entry cost plus paid entry fee is booked as a loss
    /// and stays in the statistics.
    #[test]
    fn a_round_dropped_position_without_a_bid_books_a_full_principal_loss() {
        let m = market("t", "t-d");
        let mut rp = TwinReplay::new(
            Box::new(StubStrategy {
                token: "t".to_string(),
                entry: Some(dec!(0.44)),
                exit: false,
            }),
            &ExitConfig::default(),
        );
        // Enter against a bidless book: the offer side is what fills the bid.
        rp.on_tick(&tick_ctx(
            std::slice::from_ref(&m),
            "t",
            &book(&[], &[(0.44, 10)]),
            1,
            880,
            1_000,
        ));
        assert_eq!(rp.open_positions(), 1);
        // No tick ever showed a bid → no settlement price exists.
        let next = market("u", "d");
        rp.on_round(std::slice::from_ref(&next), &[], 5_000);
        assert_eq!(rp.open_positions(), 0);
        assert_eq!(rp.closed_trades(), 1, "the loss is recorded, not dropped");
        let trades = rp.windowed_trades(10_000, 6_000);
        let expected_entry_fee =
            taker_fee_pct(dec!(0.44)) / Decimal::ONE_HUNDRED * dec!(0.44) * TWIN_SHARES;
        assert_eq!(
            trades[0].1,
            -(dec!(4.4) + expected_entry_fee),
            "full entry cost plus paid entry fee booked as a loss"
        );
    }

    /// P1-4: crossing multiple ask levels fills at VWAP and charges both entry
    /// and exit taker fees.
    #[test]
    fn entry_sweeps_ask_ladder_and_charges_both_entry_and_exit_taker_fees() {
        let m = market("t", "t-d");
        let mut rp = TwinReplay::new(
            Box::new(StubStrategy {
                token: "t".to_string(),
                entry: Some(dec!(0.44)),
                exit: true,
            }),
            &ExitConfig::default(),
        );
        // 6 shares at 0.42 + 4 shares at 0.44 => VWAP = (2.52 + 1.76) / 10 = 0.428
        rp.on_tick(&tick_ctx(
            std::slice::from_ref(&m),
            "t",
            &book(&[(0.41, 100)], &[(0.44, 4), (0.42, 6)]),
            1,
            280,
            1_000,
        ));
        assert_eq!(rp.open_positions(), 1);
        rp.on_tick(&tick_ctx(
            std::slice::from_ref(&m),
            "t",
            &book(&[(0.50, 100)], &[(0.52, 100)]),
            1,
            270,
            2_000,
        ));
        let trades = rp.windowed_trades(10_000, 3_000);
        let vwap = dec!(0.428);
        let entry_fee = taker_fee_pct(vwap) / Decimal::ONE_HUNDRED * vwap * TWIN_SHARES;
        let exit_fee = taker_fee_pct(dec!(0.50)) / Decimal::ONE_HUNDRED * dec!(0.50) * TWIN_SHARES;
        assert_eq!(
            trades[0].1,
            (dec!(0.50) - vwap) * TWIN_SHARES - entry_fee - exit_fee
        );
    }

    struct MakerStubStrategy {
        token: String,
        bid: Decimal,
    }

    impl EngineStrategy for MakerStubStrategy {
        fn name(&self) -> &str {
            "stub_maker"
        }
        fn entry_maker(&self) -> bool {
            true
        }
        fn holds_to_settlement(&self) -> bool {
            true
        }
        fn on_book(&mut self, _: &str, _: &OrderbookSnapshot, _: i64) {}
        fn on_round(&mut self, _: i64, _: i64, _: i64) {}
        fn find_candidates(&mut self, _: &StrategyCtx<'_>) -> Vec<TradeSignal> {
            vec![TradeSignal {
                strategy: self.name().into(),
                account_id: blitzkrieg_market_api::DEFAULT_ACCOUNT_ID.into(),
                asset: "BTC".into(),
                direction: SignalDirection::Up,
                token_id: self.token.clone(),
                condition_id: "c1".into(),
                price: self.bid,
                shares: None,
                reason: "maker-stub".into(),
                pair: None,
            }]
        }
    }

    #[test]
    fn entry_maker_twin_rests_and_fills_strict_trade_through_with_zero_fee() {
        let m = market("t", "t-dn");
        let mut rp = TwinReplay::new(
            Box::new(MakerStubStrategy {
                token: "t".to_string(),
                bid: dec!(0.85),
            }),
            &ExitConfig::default(),
        );
        // 1. Place resting maker at 0.85 while ask = 0.86 (no immediate fill).
        rp.on_tick(&tick_ctx(
            std::slice::from_ref(&m),
            "t",
            &book(&[(0.85, 100)], &[(0.86, 100)]),
            1,
            90,
            1_000,
        ));
        assert_eq!(rp.open_positions(), 0);
        // 2. Touch at ask = 0.85 does NOT fill under strict TradeThrough.
        rp.on_tick(&tick_ctx(
            std::slice::from_ref(&m),
            "t",
            &book(&[(0.84, 100)], &[(0.85, 100)]),
            1,
            88,
            3_000,
        ));
        assert_eq!(rp.open_positions(), 0);
        // 3. Trade-through ask = 0.84 < 0.85 fills at limit 0.85 with 0% maker fee.
        rp.on_tick(&tick_ctx(
            std::slice::from_ref(&m),
            "t",
            &book(&[(0.83, 100)], &[(0.84, 100)]),
            1,
            85,
            5_000,
        ));
        assert_eq!(rp.open_positions(), 1);
        // 4. Round settles above 0.50 -> holds_to_settlement resolves at 1.00 with 0 exit fee.
        rp.on_tick(&tick_ctx(
            std::slice::from_ref(&m),
            "t",
            &book(&[(0.96, 100)], &[(0.98, 100)]),
            1,
            10,
            80_000,
        ));
        rp.on_round(&[], &[], 90_000);
        let trades = rp.windowed_trades(300_000, 91_000);
        assert_eq!(trades.len(), 1);
        assert_eq!(trades[0].1, (Decimal::ONE - dec!(0.85)) * TWIN_SHARES);
    }

    #[test]
    fn maker_arrival_post_only_rejects_crossed_book_and_spot_reaches_twin() {
        use std::sync::{Arc, Mutex};
        struct SpotCaptureMaker {
            token: String,
            bid: Decimal,
            spots: Arc<Mutex<Vec<(String, Decimal, i64)>>>,
        }
        impl EngineStrategy for SpotCaptureMaker {
            fn name(&self) -> &str {
                "spot_maker"
            }
            fn entry_maker(&self) -> bool {
                true
            }
            fn on_book(&mut self, _: &str, _: &OrderbookSnapshot, _: i64) {}
            fn on_round(&mut self, _: i64, _: i64, _: i64) {}
            fn on_spot(&mut self, asset: &str, price: Decimal, now_ms: i64) {
                self.spots
                    .lock()
                    .unwrap()
                    .push((asset.to_string(), price, now_ms));
            }
            fn find_candidates(&mut self, _: &StrategyCtx<'_>) -> Vec<TradeSignal> {
                vec![TradeSignal {
                    strategy: self.name().into(),
                    account_id: blitzkrieg_market_api::DEFAULT_ACCOUNT_ID.into(),
                    asset: "BTC".into(),
                    direction: SignalDirection::Up,
                    token_id: self.token.clone(),
                    condition_id: "c1".into(),
                    price: self.bid,
                    shares: None,
                    reason: "spot-maker".into(),
                    pair: None,
                }]
            }
        }
        let spots = Arc::new(Mutex::new(Vec::new()));
        let m = market("t", "t-dn");
        let mut rp = TwinReplay::new(
            Box::new(SpotCaptureMaker {
                token: "t".to_string(),
                bid: dec!(0.50),
                spots: Arc::clone(&spots),
            }),
            &ExitConfig::default(),
        );
        rp.set_exec_delay_ms(200);
        rp.on_spot("BTC", dec!(65000), 1_000);
        assert_eq!(spots.lock().unwrap().len(), 1);
        assert_eq!(spots.lock().unwrap()[0], ("BTC".into(), dec!(65000), 1_000));

        // Submit post-only bid 0.50 while ask = 0.52 (rests in flight, activates at 1_200).
        rp.on_tick(&tick_ctx(
            std::slice::from_ref(&m),
            "t",
            &book(&[(0.49, 100)], &[(0.52, 100)]),
            1,
            280,
            1_000,
        ));
        // By arrival time (1_250), ask already dropped to 0.49 <= 0.50 -> post-only REJECTED, no phantom fill.
        rp.on_tick(&tick_ctx(
            std::slice::from_ref(&m),
            "t",
            &book(&[(0.48, 100)], &[(0.49, 100)]),
            1,
            279,
            1_250,
        ));
        assert_eq!(
            rp.open_positions(),
            0,
            "post-only maker crossing on arrival must be rejected rather than granted a 0-fee fill"
        );
    }

    #[test]
    fn twin_replay_applies_live_calibrated_taker_slippage_and_maker_markout_friction() {
        let m = market("t", "t-dn");

        // 1. Taker twin with +0.02 calibrated implementation shortfall vs zero friction.
        let run_taker = |slip: Decimal| -> Decimal {
            let mut rp = TwinReplay::new(
                Box::new(StubStrategy {
                    token: "t".to_string(),
                    entry: Some(dec!(0.50)),
                    exit: true,
                }),
                &ExitConfig::default(),
            );
            rp.set_execution_friction(slip, Decimal::ZERO);
            rp.on_tick(&tick_ctx(
                std::slice::from_ref(&m),
                "t",
                &book(&[(0.49, 100)], &[(0.50, 100)]),
                1,
                280,
                1_000,
            ));
            rp.on_tick(&tick_ctx(
                std::slice::from_ref(&m),
                "t",
                &book(&[(0.60, 100)], &[(0.62, 100)]),
                1,
                270,
                2_000,
            ));
            rp.windowed_trades(10_000, 3_000)[0].1
        };
        let pnl_clean = run_taker(Decimal::ZERO);
        let pnl_slipped = run_taker(dec!(0.02));
        assert!(
            pnl_slipped < pnl_clean - dec!(0.19),
            "0.02 taker slippage on 10 shares must reduce shadow PnL by ~0.20+ (clean={pnl_clean}, slipped={pnl_slipped})"
        );

        // 2. Passive Maker twin with +0.03 calibrated 5s adverse markout cost vs zero friction.
        let run_maker = |markout: Decimal| -> Decimal {
            let mut rp = TwinReplay::new(
                Box::new(MakerStubStrategy {
                    token: "t".to_string(),
                    bid: dec!(0.80),
                }),
                &ExitConfig::default(),
            );
            rp.set_execution_friction(Decimal::ZERO, markout);
            rp.on_tick(&tick_ctx(
                std::slice::from_ref(&m),
                "t",
                &book(&[(0.80, 100)], &[(0.81, 100)]),
                1,
                90,
                1_000,
            ));
            rp.on_tick(&tick_ctx(
                std::slice::from_ref(&m),
                "t",
                &book(&[(0.78, 100)], &[(0.79, 100)]),
                1,
                85,
                2_000,
            ));
            rp.on_tick(&tick_ctx(
                std::slice::from_ref(&m),
                "t",
                &book(&[(0.96, 100)], &[(0.98, 100)]),
                1,
                10,
                80_000,
            ));
            rp.on_round(&[], &[], 90_000);
            rp.windowed_trades(300_000, 91_000)[0].1
        };
        let mk_clean = run_maker(Decimal::ZERO);
        let mk_adverse = run_maker(dec!(0.03));
        assert_eq!(
            mk_clean - mk_adverse,
            dec!(0.30),
            "0.03 maker adverse markout on 10 shares must reduce shadow settlement PnL by exactly 0.30"
        );
    }
}
