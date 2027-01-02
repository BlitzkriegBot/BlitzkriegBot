use super::*;

/// The price a book actually OBSERVES, with its provenance (issue #176).
///
/// The ladder is [`reference_price`]'s, and for the same reason: a best bid is
/// the strongest reference, a two-sided mid is the fallback, and a book with
/// neither yields `None`. The difference this function makes is that it reports
/// WHICH rung answered, so the observation can carry its own provenance instead
/// of every price looking equally strong.
///
/// `None` covers two distinct situations that the caller must not conflate with
/// a quote: no book at all, and a book whose usable prices are zero (a
/// one-sided book — `BookView::from_book` zeroes its mid so the F6 phantom
/// `(0 + ask)/2` cannot come back through here). Neither is an observation, and
/// neither may ever be replaced by the entry price.
fn observe_from_book(book: Option<&BookView>) -> Option<(Decimal, PriceSource)> {
    let b = book?;
    if b.best_bid > Decimal::ZERO {
        return Some((b.best_bid, PriceSource::LastBid));
    }
    if b.mid_price > Decimal::ZERO {
        return Some((b.mid_price, PriceSource::BookMid));
    }
    None
}

impl PositionManager {
    /// Fold the accrued flows back into the display/audit fields of an open
    /// position: the fee rate is a VIEW of the fee actually charged, and the
    /// entry price is the basis per share still held.
    pub(super) fn refresh_view(pos: &mut OpenPosition) {
        pos.entry_fee_pct = pct_of(pos.flows.entry_fee_usd, pos.flows.entry_cost_usd);
        pos.was_maker_entry = pos.flows.entry_fee_usd == Decimal::ZERO;
        if pos.shares > Decimal::ZERO {
            pos.entry_price = pos.cost_usd / pos.shares;
        }
    }

    /// Update a position's exit state from a fresh book.
    pub fn tick(&mut self, position_id: &str, book: Option<&OrderbookSnapshot>, now_ms: i64) {
        if let Some(pos) = self.open.iter_mut().find(|p| p.id == position_id) {
            let mut cfg = self
                .config
                .account_exit
                .get(pos.account_id.as_str())
                .cloned()
                .unwrap_or_else(|| self.config.exit.clone());
            self.config.apply_cli_exit_overrides(&mut cfg);
            let view = book.map(BookView::from_snapshot);
            Self::valuate_one(pos, view.as_ref(), now_ms, &cfg);
        }
    }

    /// Update a single position's exit state AND its price state from a book.
    /// This is what makes the UI's unrealized PnL move; it must run independently
    /// of whether automated exits are enabled.
    ///
    /// F6: the mark is a REFERENCE valuation (bid, else two-sided mid, else the
    /// previously observed value) — the dashboard may keep showing it. It is
    /// never again a substitute for an executable quote: exit decisions and
    /// SELL fills price off `executable_bid`, which is zero when no bid quotes.
    ///
    /// Issue #176: a tick only ever writes an OBSERVATION. With no book (or a
    /// book that carries no usable price) the state is left exactly as it was —
    /// `Unobserved` stays `Unobserved`, and an old observation keeps its own
    /// `at_ms`, so its age stays legible instead of being refreshed into a
    /// fake "just quoted". Nothing here can write the entry price.
    fn valuate_one(pos: &mut OpenPosition, book: Option<&BookView>, now_ms: i64, cfg: &ExitConfig) {
        update_exit_state(&mut pos.state, pos.entry_price, book, now_ms, cfg);
        // Issue #176: only a real book observation may write the price state.
        // The book's OWN receive time is the observation clock — never the
        // caller's `now`; a `0` timestamp means "no clock recorded" and stays 0
        // (unknown age, a different statement from age zero).
        if let Some((price, source)) = observe_from_book(book) {
            pos.price_state = PriceState::Observed {
                price,
                source,
                at_ms: book.map(|b| b.timestamp).unwrap_or(0),
            };
        }
        // Track the freshness of the last book the valuation actually saw: the
        // SNAPSHOT's own receive time when the caller supplies one (backtest /
        // replay), else `now`. The exit path uses this to refuse pricing a SELL
        // off a stale quote. NOTE: the live service rebuilds cached snapshots
        // with `timestamp = now_ms`, which always looks fresh — preserving the
        // real receive time through that cache is a service-layer follow-up.
        if let Some(b) = book {
            pos.last_book_ts = if b.timestamp > 0 { b.timestamp } else { now_ms };
        }
    }

    /// Re-value every open position from the latest books (no exit decisions).
    /// Safe to call even when automated exits are disabled, so the dashboard
    /// always shows live unrealized PnL and HWM.
    pub fn valuate(&mut self, books: &dyn Fn(&str) -> Option<BookView>, now_ms: i64) {
        let global = self.config.exit.clone();
        for pos in self.open.iter_mut() {
            let mut cfg = self
                .config
                .account_exit
                .get(pos.account_id.as_str())
                .cloned()
                .unwrap_or_else(|| global.clone());
            self.config.apply_cli_exit_overrides(&mut cfg);
            let book = books(&pos.token_id);
            Self::valuate_one(pos, book.as_ref(), now_ms, &cfg);
        }
    }

    /// Fast-path valuation (replay `backtest_fast`, all-holder books):
    /// re-value ONLY positions whose token is in `dirty_tokens` — a book
    /// actually arrived for it since the last pass. Every other position
    /// keeps its previous marks, provably what the full pass produced:
    /// `valuate_one` is a pure function of (book, now, cfg) and the book is
    /// unchanged between arrivals, so a quiet-tick re-run reproduces the
    /// same `current_price` (only the tick-count ratchet state stands
    /// still — unobservable, the fast path never consults the holder
    /// ladder). The Decimal-heavy pass over hundreds of idle positions
    /// stops running on every 10 ms maintenance tick.
    pub fn valuate_dirty_tokens(
        &mut self,
        books: &dyn Fn(&str) -> Option<BookView>,
        now_ms: i64,
        dirty_tokens: &std::collections::HashSet<String>,
    ) {
        if dirty_tokens.is_empty() {
            return;
        }
        let global = self.config.exit.clone();
        for pos in self.open.iter_mut() {
            if !dirty_tokens.contains(&pos.token_id) {
                continue;
            }
            let mut cfg = self
                .config
                .account_exit
                .get(pos.account_id.as_str())
                .cloned()
                .unwrap_or_else(|| global.clone());
            self.config.apply_cli_exit_overrides(&mut cfg);
            let book = books(&pos.token_id);
            Self::valuate_one(pos, book.as_ref(), now_ms, &cfg);
        }
    }

    /// Evaluate every open position; returns exit requests for those that hit a
    /// rule. Updates exit state from the book first so the decision and the
    /// recorded HWM share the same quote.
    pub fn check_exits(
        &mut self,
        books: &dyn Fn(&str) -> Option<BookView>,
        now_ms: i64,
    ) -> Vec<ExitRequest> {
        self.check_exits_inner(books, now_ms, false, 0, &std::collections::HashSet::new())
    }

    /// Issue #390 (replay scheduling): refresh ONLY the display reference
    /// marks — the price state and `last_book_ts` — without touching the exit
    /// state (the counter ratchet in particular). The base kernel's every-tick
    /// valuate advances these marks on every tick and its ladder runs right
    /// after, so a consumer priced off the mark between the two passes sees the
    /// fresh observation; the merged replay pass keeps that ordering visible by
    /// refreshing marks separately:
    ///
    ///   * on a SKIP tick, only dirty tokens — the base advanced every mark
    ///     from the same (unchanged) book a quiet re-run would read, so
    ///     refreshing just the tokens whose book changed reproduces it;
    ///   * on a RUN tick, every position — the ladder's own state update
    ///     runs after this and must observe the same marks the base's
    ///     valuate fed it (strategy-signal exits price off the mark).
    ///
    /// Deliberately NOT the ladder's `valuate_one`: that would advance the
    /// counter ratchet the interval backfill already owns.
    ///
    /// Issue #176: a mark is written only from a real observation, exactly as
    /// `valuate_one` does — an unquoted token stays `Unobserved`.
    pub fn refresh_marks(
        &mut self,
        books: &dyn Fn(&str) -> Option<BookView>,
        now_ms: i64,
        all: bool,
        dirty_tokens: &std::collections::HashSet<String>,
    ) {
        for pos in self.open.iter_mut() {
            if !all && !dirty_tokens.contains(&pos.token_id) {
                continue;
            }
            let book = books(&pos.token_id);
            if let Some((price, source)) = observe_from_book(book.as_ref()) {
                pos.price_state = PriceState::Observed {
                    price,
                    source,
                    at_ms: book.as_ref().map(|b| b.timestamp).unwrap_or(0),
                };
            }
            if let Some(b) = book {
                pos.last_book_ts = if b.timestamp > 0 { b.timestamp } else { now_ms };
            }
        }
    }

    /// Issue #390 (replay nofast): [`check_exits`] on a deadline schedule.
    ///
    /// `run_now` forces the ladder to run this tick (first pass, dirty token,
    /// deadline); otherwise it is skipped and the caller keeps the previous
    /// verdicts. `tick_boundary_ms` is the replay maintenance grid — the
    /// skipped-tick count the counter ratchet compensates over. Tokens in
    /// `dirty_tokens` (books that arrived since the last pass) must run.
    ///
    /// Output contract: the sequence of (books × ticks) the every-tick pass
    /// observes is partitioned by this pass into "runs" and "skips", and a
    /// skip is exactly a re-observation of the previous run's inputs at a
    /// later clock — its only durable effect is the counter ratchets, which
    /// the interval backfill reproduces (`update_exit_state_interval`). The
    /// timestamps every command and report carries stay `now_ms` — the tick
    /// the verdict actually fires on.
    pub fn check_exits_interval(
        &mut self,
        books: &dyn Fn(&str) -> Option<BookView>,
        now_ms: i64,
        run_now: bool,
        interval_mode: bool,
        tick_boundary_ms: i64,
        dirty_tokens: &std::collections::HashSet<String>,
    ) -> Vec<ExitRequest> {
        if !run_now {
            return Vec::new();
        }
        self.check_exits_inner(books, now_ms, interval_mode, tick_boundary_ms, dirty_tokens)
    }
    /// The shared ladder body. `interval_mode` selects the #390 spelling: the
    /// per-position state update is the merged maintenance update — ONE call
    /// per run at the DOUBLE (2×) backfill rate, because the base kernel's
    /// every-tick valuate pass and every-tick ladder each advance the same
    /// counter ratchet once per tick, and this single run replaces both (the
    /// per-position last-run ledger of the first #390 spelling is gone: two
    /// independent 1× backfills over one shared counter disagree with the
    /// base's joint walk on latch-mid-gap and reset-walk corners). The legacy
    /// spelling keeps `valuate_one` and never touches a ledger.
    ///
    /// The interval branch reuses the legacy tail VERBATIM through
    /// `finish_exit_tick` (the push/report section below it); only the state
    /// update differs (`update_exit_state_interval_2x`).
    /// Rolling median notional (`cost_usd`) across the last 30 non-merge closed
    /// positions plus currently open primary positions, used by
    /// [`crate::exit_policy::HeavyPositionStopMode`] to classify heavy vs. light
    /// positions in a scale-invariant way.
    ///
    /// Partial `ExitReason::Merge` micro-legs (often `$0.03–$0.90` opposite-leg
    /// profit-hedge fills) and temporary smaller opposite-leg open hedges are
    /// excluded so they cannot poison the rolling median downward and force
    /// false `35%` heavy-position stop-loss caps onto ordinary trades.
    pub fn recent_median_notional_usd(&self) -> Option<Decimal> {
        let mut samples: Vec<Decimal> = Vec::with_capacity(32);
        for c in self
            .closed
            .iter()
            .rev()
            .filter(|c| c.exit_reason != ExitReason::Merge && c.cost_usd > Decimal::ZERO)
            .take(30)
        {
            samples.push(c.cost_usd);
        }
        for o in &self.open {
            if o.cost_usd <= Decimal::ZERO {
                continue;
            }
            // Skip temporary smaller opposite-leg hedge positions waiting for merge.
            let is_smaller_hedge_leg = !o.condition_id.is_empty()
                && self.open.iter().any(|other| {
                    other.id != o.id
                        && other.account_id == o.account_id
                        && other.condition_id == o.condition_id
                        && other.direction != o.direction
                        && other.cost_usd > o.cost_usd
                });
            if !is_smaller_hedge_leg {
                samples.push(o.cost_usd);
            }
        }
        if samples.len() < 3 {
            return None;
        }
        samples.sort();
        Some(samples[samples.len() / 2])
    }

    /// Compute the effective `ExitConfig` for one open position, matching the
    /// exact per-account override, CLI override, round-family scaling,
    /// heavy-position / risk-symmetry stop caps, holder view, and trailing
    /// override applied by [`Self::check_exits`].
    pub fn effective_exit_config_for(&self, pos: &OpenPosition) -> ExitConfig {
        let heavy_mode = crate::exit_policy::HeavyPositionStopMode::active();
        let base_notional = if heavy_mode != crate::exit_policy::HeavyPositionStopMode::Off {
            self.recent_median_notional_usd()
        } else {
            None
        };
        self.effective_exit_config_for_with_median(pos, base_notional)
    }

    /// Hot-path variant of [`Self::effective_exit_config_for`] that accepts a
    /// precomputed `recent_median_notional_usd()` so per-tick position loops do
    /// not re-allocate and re-sort closed history for every open position.
    pub fn effective_exit_config_for_with_median(
        &self,
        pos: &OpenPosition,
        base_notional: Option<Decimal>,
    ) -> ExitConfig {
        let heavy_mode = crate::exit_policy::HeavyPositionStopMode::active();
        let sym_mode = crate::exit_policy::RiskSymmetryStopMode::active();
        let mut cfg = self
            .config
            .account_exit
            .get(pos.account_id.as_str())
            .cloned()
            .unwrap_or_else(|| self.config.exit.clone());
        self.config.apply_cli_exit_overrides(&mut cfg);
        if pos.round_duration_sec > 0
            && pos.round_duration_sec < 900
            && cfg.min_time_left_sec > 0
            && cfg.min_time_left_sec * 2 >= pos.round_duration_sec
        {
            cfg.min_time_left_sec = (cfg.min_time_left_sec * pos.round_duration_sec / 900).max(1);
        }
        let mut tightened_cap: Option<Decimal> = None;
        if let Some(base) = base_notional
            && base > Decimal::ZERO
            && pos.cost_usd > Decimal::ZERO
            && let Some(cap) = heavy_mode.stop_cap_pct(pos.cost_usd / base)
        {
            tightened_cap = Some(tightened_cap.map_or(cap, |prev| prev.min(cap)));
        }
        if let Some(&acct_eq) = self.account_equities.get(&pos.account_id)
            && let Some(cap) =
                heavy_mode.equity_anchor_stop_cap_pct(pos.cost_usd, pos.shares, acct_eq)
        {
            tightened_cap = Some(tightened_cap.map_or(cap, |prev| prev.min(cap)));
        }
        if let Some(cap) = sym_mode.stop_cap_pct(pos.entry_price) {
            tightened_cap = Some(tightened_cap.map_or(cap, |prev| prev.min(cap)));
        }
        if let Some(cap) = crate::exit_policy::strategy_holder_stop_cap_pct(&pos.strategy) {
            tightened_cap = Some(tightened_cap.map_or(cap, |prev| prev.min(cap)));
        }
        if self.holder_stop_overrides.contains_key(&pos.strategy)
            && let Some(cap) = crate::exit_policy::high_price_entry_stop_cap(pos.entry_price)
        {
            tightened_cap = Some(tightened_cap.map_or(cap, |prev| prev.min(cap)));
        }
        if self.holder_stop_overrides.contains_key(&pos.strategy)
            && let Some(cap) = crate::exit_policy::WhipsawExitMode::active()
                .stop_cap_pct(pos.state.whipsaw_rebounds)
        {
            tightened_cap = Some(tightened_cap.map_or(cap, |prev| prev.min(cap)));
        }
        if let Some(cap) = tightened_cap {
            if cfg.holder_stop_pct > Decimal::ZERO {
                cfg.holder_stop_pct = cfg.holder_stop_pct.min(cap);
            }
            if cfg.stop_loss_pct > Decimal::ZERO {
                cfg.stop_loss_pct = cfg.stop_loss_pct.min(cap);
            }
            if cfg.stop_min_pct > Decimal::ZERO {
                cfg.stop_min_pct = cfg.stop_min_pct.min(cap);
            }
            if cfg.tight_stop_pct > Decimal::ZERO {
                cfg.tight_stop_pct = cfg.tight_stop_pct.min(cap);
            }
        }
        cfg.with_breakeven_lock(&pos.strategy, pos.entry_price, pos.entry_fee_pct);
        let holder = self.holder_stop_overrides.contains_key(&pos.strategy);
        let trailing = self.trailing_overrides.get(&pos.strategy).copied();
        match (holder, trailing) {
            (false, None) => cfg,
            (false, Some(on)) => ExitConfig {
                trailing_enabled: on,
                ..cfg
            },
            (true, trailing_on) => {
                let holder_cfg = cfg.holder_view();
                ExitConfig {
                    trailing_enabled: trailing_on.unwrap_or(holder_cfg.trailing_enabled),
                    ..holder_cfg
                }
            }
        }
    }

    fn check_exits_inner(
        &mut self,
        books: &dyn Fn(&str) -> Option<BookView>,
        now_ms: i64,
        interval_mode: bool,
        tick_boundary_ms: i64,
        _dirty_tokens: &std::collections::HashSet<String>,
    ) -> Vec<ExitRequest> {
        let global = self.config.exit.clone();
        let heavy_mode = crate::exit_policy::HeavyPositionStopMode::active();
        let sym_mode = crate::exit_policy::RiskSymmetryStopMode::active();
        let base_notional = if heavy_mode != crate::exit_policy::HeavyPositionStopMode::Off {
            self.recent_median_notional_usd()
        } else {
            None
        };
        let mut out = Vec::new();
        let mut withheld: Vec<SuppressedStopEvent> = Vec::new();
        // Pre-scan correlated losing siblings per `(account, round_slot, direction)`
        // to detect collective drawdown across multiple open positions before
        // it compounds into a synchronized account blowup.
        let mut collective_losing_siblings: std::collections::HashMap<
            (AccountId, i64, SignalDirection),
            usize,
        > = std::collections::HashMap::new();
        if crate::exit_policy::tiered_scale_exec_enabled() && self.open.len() >= 2 {
            for pos in &self.open {
                if pos.shares <= Decimal::ZERO
                    || pos.entry_price <= Decimal::ZERO
                    || pos.round_slot <= 0
                    || is_hedge_strategy(&pos.strategy)
                    || pos.strategy.starts_with("pair_")
                {
                    continue;
                }
                let live_px = books(&pos.token_id)
                    .map(|b| {
                        if b.best_bid > Decimal::ZERO {
                            b.best_bid
                        } else {
                            b.mid_price
                        }
                    })
                    .filter(|p| *p > Decimal::ZERO)
                    .unwrap_or_else(|| pos.mark_or_zero());
                if live_px > Decimal::ZERO
                    && pnl_pct(live_px, pos.entry_price)
                        <= crate::exit_policy::COLLECTIVE_DRAWDOWN_LOSS_PCT
                {
                    *collective_losing_siblings
                        .entry((pos.account_id.clone(), pos.round_slot, pos.direction))
                        .or_insert(0) += 1;
                }
            }
        }
        for pos in self.open.iter_mut() {
            // Per-account exit discipline: a row in `account_exit_policy` (or
            // its `BK_EXIT_*_<ACCOUNT>` env fallback) replaces the global
            // config for THIS position only. A missing row is the global
            // config, byte-identical to the pre-per-account behaviour.
            let mut cfg = self
                .config
                .account_exit
                .get(pos.account_id.as_str())
                .cloned()
                .unwrap_or_else(|| global.clone());
            self.config.apply_cli_exit_overrides(&mut cfg);
            // Scale 15m-calibrated `min_time_left_sec` (e.g. 180s) for shorter
            // round families (e.g. 300s 5m → 60s) so 5m positions do not fire
            // `TimeExit` two minutes into the round.
            if pos.round_duration_sec > 0
                && pos.round_duration_sec < 900
                && cfg.min_time_left_sec > 0
                && cfg.min_time_left_sec * 2 >= pos.round_duration_sec
            {
                cfg.min_time_left_sec =
                    (cfg.min_time_left_sec * pos.round_duration_sec / 900).max(1);
            }
            let mut tightened_cap: Option<Decimal> = None;
            if let Some(base) = base_notional
                && base > Decimal::ZERO
                && pos.cost_usd > Decimal::ZERO
                && let Some(cap) = heavy_mode.stop_cap_pct(pos.cost_usd / base)
            {
                tightened_cap = Some(tightened_cap.map_or(cap, |prev| prev.min(cap)));
            }
            let acct_eq = self
                .account_equities
                .get(&pos.account_id)
                .copied()
                .unwrap_or(Decimal::ZERO);
            if let Some(cap) =
                heavy_mode.equity_anchor_stop_cap_pct(pos.cost_usd, pos.shares, acct_eq)
            {
                tightened_cap = Some(tightened_cap.map_or(cap, |prev| prev.min(cap)));
            }
            let collective_drawdown = cfg.partial_stop_enabled
                && pos.round_slot > 0
                && !is_hedge_strategy(&pos.strategy)
                && !pos.strategy.starts_with("pair_")
                && collective_losing_siblings
                    .get(&(pos.account_id.clone(), pos.round_slot, pos.direction))
                    .copied()
                    .unwrap_or(0)
                    >= crate::exit_policy::COLLECTIVE_DRAWDOWN_MIN_SIBLINGS;
            if collective_drawdown {
                let cap = crate::exit_policy::COLLECTIVE_DRAWDOWN_STOP_CAP_PCT;
                tightened_cap = Some(tightened_cap.map_or(cap, |prev| prev.min(cap)));
            }
            if let Some(cap) = sym_mode.stop_cap_pct(pos.entry_price) {
                tightened_cap = Some(tightened_cap.map_or(cap, |prev| prev.min(cap)));
            }
            if let Some(cap) = crate::exit_policy::strategy_holder_stop_cap_pct(&pos.strategy) {
                tightened_cap = Some(tightened_cap.map_or(cap, |prev| prev.min(cap)));
            }
            if let Some(cap) = tightened_cap {
                if cfg.holder_stop_pct > Decimal::ZERO {
                    cfg.holder_stop_pct = cfg.holder_stop_pct.min(cap);
                }
                if cfg.stop_loss_pct > Decimal::ZERO {
                    cfg.stop_loss_pct = cfg.stop_loss_pct.min(cap);
                }
                if cfg.stop_min_pct > Decimal::ZERO {
                    cfg.stop_min_pct = cfg.stop_min_pct.min(cap);
                }
                if cfg.tight_stop_pct > Decimal::ZERO {
                    cfg.tight_stop_pct = cfg.tight_stop_pct.min(cap);
                }
            }
            cfg.with_breakeven_lock(&pos.strategy, pos.entry_price, pos.entry_fee_pct);
            // The strategy's own trailing declaration rides ON TOP of the
            // kernel-wide config for THIS position's verdict; every other knob
            // stays shared. Cheap: an absent override short-circuits to the
            // borrowed config via an early match arm.
            // A hold-to-settlement declaration rides the SAME overlay point:
            // its positions' protective stop runs on the WIDE containment
            // width (`holder_effective_stop_pct`) instead of the 12% ladder —
            // the @almach compromise for the live ladder that keeps walking
            // until venue settlement is proven. The overlay swaps in the
            // holder VIEW of the config, so every stop reader downstream
            // (verdict functions, ladder step, suppressed-stop reports) sees
            // the same flat wide number the PHYSICS projection composes.
            let holder = self.holder_stop_overrides.contains_key(&pos.strategy);
            let trailing = self.trailing_overrides.get(&pos.strategy);
            let overridden;
            let pos_cfg = match (holder, trailing.copied()) {
                // No declaration at all: the borrowed config, byte-identical.
                (false, None) => &cfg,
                (false, Some(on)) if on == cfg.trailing_enabled => &cfg,
                // Trailing declaration only.
                (false, Some(on)) => {
                    overridden = ExitConfig {
                        trailing_enabled: on,
                        ..cfg.clone()
                    };
                    &overridden
                }
                // Holder (with or without a trailing declaration): inherit the
                // account's `trailing_enabled` switch from `holder_view()` so
                // trailing stop protects floating profit on pullbacks; an
                // explicit per-strategy `Some(on)` still wins.
                (true, trailing_on) => {
                    let holder_cfg = cfg.holder_view();
                    overridden = ExitConfig {
                        trailing_enabled: trailing_on.unwrap_or(holder_cfg.trailing_enabled),
                        ..holder_cfg
                    };
                    &overridden
                }
            };
            let book = books(&pos.token_id);
            if interval_mode {
                crate::exit_policy::update_exit_state_interval_2x(
                    &mut pos.state,
                    pos.entry_price,
                    book.as_ref(),
                    now_ms,
                    pos_cfg,
                    self.exit_ladder_last_run
                        .get(&pos.id)
                        .copied()
                        .unwrap_or(now_ms),
                    tick_boundary_ms,
                );
                self.exit_ladder_last_run.insert(pos.id.clone(), now_ms);
            } else {
                Self::valuate_one(pos, book.as_ref(), now_ms, pos_cfg);
            }
            // F6: the exit price is an EXECUTABLE bid or nothing. The old code
            // fell back to `pos.current_price` — a stale reference that could
            // be an arbitrary number of seconds old, or a one-sided-book
            // phantom — and let forced exits book profit no buyer was offering.
            // A book older than the staleness budget is not a quote either: a
            // bid captured minutes ago is not a buyer standing here now.
            //
            // This gate prices the ORDER, and only the order. It must not skip
            // the DECISION: `decide_exit_verdict` already draws the same line
            // (a mandatory or profit-side exit needs a live bid; the protective
            // stop may read a fresh last-known price), and short-circuiting
            // here made a breached stop indistinguishable from a quiet market —
            // no order AND no report. So the verdict runs either way, and a
            // decision that cannot be priced becomes a held-stop report below.
            let exit_price = executable_bid(book.as_ref());
            // #268: the age is kept as well as the verdict on it, because
            // "stale" and "thin" need telling apart downstream and the age is
            // the only thing that can. `book_is_fresh` is the ONE spelling of
            // the budget question (an unknown age counts as fresh — see its
            // doc); a missing book has nothing to age and is left to the
            // judgement-side bounds.
            let book_age_ms = book.as_ref().and_then(|b| book_age_ms(b, now_ms));
            let book_fresh = book.as_ref().is_none_or(|b| book_is_fresh(b, now_ms, &cfg));
            let priceable = exit_price > Decimal::ZERO && book_fresh;
            // #268 item 2: how long this position has been unable to act. The
            // run starts at the first unpriceable tick and is cleared by the
            // first tick that can price it, so what the escalation below reads
            // is a continuous outage and never a lifetime total.
            let unpriceable_for_ms = if priceable {
                self.unpriceable_since.remove(&pos.id);
                0
            } else {
                let since = *self
                    .unpriceable_since
                    .entry(pos.id.clone())
                    .or_insert(now_ms);
                now_ms - since
            };
            let escalated =
                unpriceable_for_ms >= UNPRICEABLE_ESCALATION_BUDGETS * cfg.max_book_age_sec * 1_000;
            // A held exit names its reason: a stale book and a thin one are the
            // same zero to `executable_bid`, and only the age separates them.
            let hold_cause = if book_fresh {
                StopSuppressionCause::NoExecutableQuote
            } else {
                StopSuppressionCause::StaleBook
            };
            let time_left_sec = (pos.expires_at_ms - now_ms) / 1000;
            let hold_sec = (now_ms - pos.entered_at_ms) / 1000;

            // Fixed-target strategies (e.g. sharp_reversal).
            if let Some(t) = pos.target_exit_price
                && priceable
                && exit_price >= t
                && hold_sec >= cfg.exit_grace_sec
            {
                out.push(ExitRequest {
                    position_id: pos.id.clone(),
                    reason: ExitReason::TakeProfit,
                    exit_price: t,
                    use_maker: true,
                    close_shares: None,
                });
                continue;
            }

            // The verdict carries back a protective stop the wick guard
            // withheld, so "should have triggered" is reportable rather than
            // silent (P0 #177).
            let ExitVerdict {
                decision,
                suppressed_stop,
                stop_reference,
            } = decide_exit_verdict(ExitTickInput {
                entry_price: pos.entry_price,
                book: book
                    .as_ref()
                    .map(|b| b as &dyn crate::exit_policy::BookScalarView),
                fallback_price: pos.price_state.price(),
                time_left_sec,
                hold_sec,
                state: &pos.state,
                now_ms,
                cfg: pos_cfg,
            });
            if let Some(s) = suppressed_stop {
                withheld.push(SuppressedStopEvent {
                    cause: StopSuppressionCause::WickGuard,
                    reason: Some(ExitReason::StopLoss),
                    position_id: pos.id.clone(),
                    token_id: pos.token_id.clone(),
                    strategy: pos.strategy.clone(),
                    asset: pos.asset.clone(),
                    entry_price: pos.entry_price,
                    bid: s.bid,
                    mid: s.mid,
                    pnl_pct_at_bid: s.pnl_pct_at_bid,
                    pnl_pct_at_mid: s.pnl_pct_at_mid,
                    stop_pct: s.stop_pct,
                    book_age_ms,
                    unpriceable_for_ms,
                    escalated,
                    now_ms,
                });
            }
            // The held-exit report: an exit was warranted and no order could be
            // sent for it. Two things file one — a rule that fired with no buyer
            // to sell to at any price we can name (#225, #267), and a position
            // that has been unpriceable past the budget (#268, item 2). They
            // differ in ONE field, whether a rule named the reason, so they are
            // built once here: a field added for one path cannot go missing from
            // the other.
            let held_exit = |reason: Option<ExitReason>| {
                // What the exit was JUDGED on is the stop's own reference
                // whenever there is one (#225): a bid-less book whose ask
                // collapsed can only be judged on that ask, and the mark never
                // moved off the entry there — reporting it would have said
                // "flat" about the one case this report exists for. With no stop
                // reference (#267) the profit side's own judgement is what fired,
                // and the mark is the reference it read. With NO observation at
                // all there is nothing to name, and `mid` reports 0 — the same
                // "not a number to trade" spelling a zero bid already uses
                // (issue #176: never fabricate one from the entry price).
                let judged = stop_reference.map_or(pos.mark_or_zero(), |r| r.price);
                SuppressedStopEvent {
                    cause: hold_cause,
                    reason,
                    position_id: pos.id.clone(),
                    token_id: pos.token_id.clone(),
                    strategy: pos.strategy.clone(),
                    asset: pos.asset.clone(),
                    entry_price: pos.entry_price,
                    bid: exit_price,
                    mid: judged,
                    // A zero bid is no pnl to report: `pnl_pct` would call it
                    // -100%, which reads as a wipeout rather than as a market
                    // with no buyer in it.
                    pnl_pct_at_bid: if exit_price > Decimal::ZERO {
                        pnl_pct(exit_price, pos.entry_price)
                    } else {
                        Decimal::ZERO
                    },
                    pnl_pct_at_mid: pnl_pct(judged, pos.entry_price),
                    stop_pct: effective_stop_pct(pos_cfg.stop_loss_pct, time_left_sec, pos_cfg),
                    book_age_ms,
                    unpriceable_for_ms,
                    escalated,
                    now_ms,
                }
            };
            // Issue #464: the exit ladder runs on EVERY priceable tick — not
            // only where the policy's own TP/SL verdict fired — because its
            // stop floor (raised by `move_stop_to`) must patrol quiet ticks too.
            // A TP/SL verdict that DID fire is absorbed (the ladder owns this
            // position's profit-taking discipline — it either acted or is
            // exhausted); every other verdict, and every no-ladder run, keeps
            // the original single ExitRequest below, byte-identical.
            let ladder_owns_verdicts = !self.config.exit_ladder.is_empty();
            if ladder_owns_verdicts && priceable {
                let ladder = self.config.exit_ladder.clone();
                // The bound stop is the position's OWN config view (the
                // per-strategy overlay included) — a holder's ladder patrols
                // at the wide containment width, the same number the verdict
                // functions just judged on.
                let stop_pct = effective_stop_pct(pos_cfg.stop_loss_pct, time_left_sec, pos_cfg);
                let verdict = match &decision {
                    Some(d)
                        if matches!(d.reason, ExitReason::TakeProfit | ExitReason::StopLoss) =>
                    {
                        Some((d.reason, d.use_maker))
                    }
                    _ => None,
                };
                let done = self.ladder_steps_done.entry(pos.id.clone()).or_insert(0);
                let floor = self
                    .ladder_stop_floor
                    .entry(pos.id.clone())
                    .or_insert(Decimal::ZERO);
                let spread_only_during_grace = hold_sec < pos_cfg.exit_grace_sec
                    && book.as_ref().is_some_and(|b| {
                        b.has_asks
                            && b.best_ask >= pos.entry_price
                            && b.mid_price > Decimal::ZERO
                            && pnl_pct(b.mid_price, pos.entry_price) > -stop_pct
                    });
                let ladder_fired = if let Some(req) = Self::apply_exit_ladder_step(
                    pos,
                    &ladder,
                    done,
                    floor,
                    stop_pct,
                    exit_price,
                    verdict,
                    cfg.maker_first_exit_enabled,
                    !spread_only_during_grace,
                ) {
                    out.push(req);
                    true
                } else {
                    false
                };
                match &decision {
                    // Absorbed whether the ladder acted or is exhausted.
                    Some(d)
                        if matches!(d.reason, ExitReason::TakeProfit | ExitReason::StopLoss) =>
                    {
                        continue;
                    }
                    // A non-ladder verdict yields this tick to the ladder's own
                    // request if there was one; otherwise it keeps its request.
                    Some(d) if !ladder_fired => out.push(ExitRequest {
                        position_id: pos.id.clone(),
                        reason: d.reason,
                        exit_price,
                        use_maker: d.use_maker,
                        close_shares: None,
                    }),
                    _ => {}
                }
            } else if let Some(d) = decision {
                if priceable {
                    out.push(ExitRequest {
                        position_id: pos.id.clone(),
                        reason: d.reason,
                        exit_price,
                        use_maker: d.use_maker,
                        close_shares: None,
                    });
                } else {
                    // The rule fired but there is no buyer to sell to at any
                    // price we can name — hold, and report the held exit so it
                    // reaches review instead of dying in memory.
                    withheld.push(held_exit(Some(d.reason)));
                }
            } else if priceable
                && hold_sec >= pos_cfg.exit_grace_sec
                && !(pos_cfg.force_exit_sec <= 0 && time_left_sec <= 0)
            {
                let scale_enabled = crate::exit_policy::tiered_scale_exec_enabled()
                    && !is_hedge_strategy(&pos.strategy)
                    && !pos.strategy.starts_with("pair_")
                    && pos.strategy != "cross_venue_arb";
                let pos_flows = pos.flows();
                let peak_cost_usd = pos_flows.entry_cost_usd.max(pos.cost_usd);
                let peak_shares = pos_flows.opened_shares.max(pos.shares);
                let base_scale_tier = if scale_enabled {
                    crate::exit_policy::PositionScaleTier::classify(
                        peak_cost_usd,
                        peak_shares,
                        acct_eq,
                    )
                } else {
                    crate::exit_policy::PositionScaleTier::Small
                };
                let eff_scale_tier = if scale_enabled && collective_drawdown {
                    base_scale_tier.promote_for_collective_stress(pos.shares)
                } else {
                    base_scale_tier
                };

                // 1. Check ratcheted stop floor raised by prior scale-TP tranches.
                let mut tiered_emitted = false;
                if scale_enabled
                    && let Some(&floor_px) = self.tiered_stop_floor.get(&pos.id)
                    && floor_px > Decimal::ZERO
                    && !crate::exit_policy::conditional_stop_blocked(
                        pos_cfg,
                        time_left_sec,
                        book.as_ref()
                            .map(|b| b as &dyn crate::exit_policy::BookScalarView),
                    )
                {
                    let judge_px = stop_reference.map(|r| r.price).unwrap_or(exit_price);
                    if judge_px <= floor_px {
                        let reason = if floor_px >= pos.entry_price {
                            ExitReason::BreakevenLock
                        } else {
                            ExitReason::StopLoss
                        };
                        tracing::info!(
                            position = %pos.id,
                            token = %pos.token_id,
                            tier = eff_scale_tier.as_str(),
                            stop_floor = %floor_px,
                            judge_px = %judge_px,
                            reason = ?reason,
                            "tiered scale stop floor breached: closing remaining shares"
                        );
                        out.push(ExitRequest {
                            position_id: pos.id.clone(),
                            reason,
                            exit_price,
                            use_maker: false,
                            close_shares: None,
                        });
                        tiered_emitted = true;
                    }
                }

                // 2a. Early proactive 3-tier Take-Profit (0.90 / 0.94 / 0.97 when
                //     time_left >= 90s): covers Small positions across all profitable
                //     bands and Medium/Heavy/SuperHeavy positions once bid reaches >= 0.90
                //     (mid-band < 0.90 Medium/Heavy/SuperHeavy use `next_scale_tp_step`
                //     so they retain breakeven stop-floor ratcheting).
                if !tiered_emitted
                    && scale_enabled
                    && !matches!(trailing.copied(), Some(false))
                    && crate::exit_policy::early_proactive_tp_enabled()
                    && (eff_scale_tier == crate::exit_policy::PositionScaleTier::Small
                        || exit_price >= rust_decimal_macros::dec!(0.90))
                {
                    let done = self.tiered_tp_done.get(&pos.id).copied().unwrap_or(0);
                    if let Some(step) = crate::exit_policy::next_early_high_tp_step(
                        done,
                        pos.entry_price,
                        exit_price,
                        time_left_sec,
                    ) {
                        let min_tranche = rust_decimal_macros::dec!(5).max(share_grid());
                        let close = if step.close_ratio >= Decimal::ONE {
                            Some(None)
                        } else {
                            crate::exit_policy::compute_integer_tranche(
                                pos.shares,
                                step.close_ratio,
                                min_tranche,
                            )
                            .map(Some)
                        };
                        if let Some(close_shares) = close {
                            self.tiered_tp_done.insert(pos.id.clone(), step.stored_tier);
                            out.push(ExitRequest {
                                position_id: pos.id.clone(),
                                reason: ExitReason::TakeProfit,
                                exit_price,
                                use_maker: close_shares.is_some(),
                                close_shares,
                            });
                            tiered_emitted = true;
                        }
                    }
                }
                if !tiered_emitted
                    && scale_enabled
                    && time_left_sec > crate::exit_policy::HOLDER_BREAKEVEN_MIN_TIME_LEFT_SEC
                    && eff_scale_tier != crate::exit_policy::PositionScaleTier::Small
                {
                    let done_tp = self.tiered_tp_done.get(&pos.id).copied().unwrap_or(0);
                    if let Some(step) = crate::exit_policy::next_scale_tp_step(
                        eff_scale_tier,
                        done_tp,
                        pos.entry_price,
                        exit_price,
                    ) {
                        let min_tranche = rust_decimal_macros::dec!(5).max(share_grid());
                        if let Some(tranche) = crate::exit_policy::compute_integer_tranche(
                            pos.shares,
                            step.close_ratio,
                            min_tranche,
                        ) {
                            self.tiered_tp_done.insert(pos.id.clone(), step.tier);
                            // Queue the ratcheted stop floor as pending until a profitable
                            // partial exit fill actually executes in `apply_exit_fill`.
                            // Also skip arming a Taker breakeven floor for high-probability
                            // (`>= 0.80`) hold-to-settlement positions so brief pullbacks
                            // back to entry never force a Taker dump on a winning round.
                            let high_prob_holder =
                                holder && pos.entry_price >= rust_decimal_macros::dec!(0.80);
                            if !high_prob_holder
                                && let Some(offset_pct) = step.stop_floor_offset_pct
                            {
                                let new_floor = crate::exit_policy::stop_floor_price(
                                    pos.entry_price,
                                    offset_pct,
                                );
                                let floor_entry = self
                                    .tiered_stop_floor_pending
                                    .entry(pos.id.clone())
                                    .or_insert(Decimal::ZERO);
                                if new_floor > *floor_entry {
                                    *floor_entry = new_floor;
                                }
                            }
                            tracing::info!(
                                position = %pos.id,
                                token = %pos.token_id,
                                scale_tier = eff_scale_tier.as_str(),
                                tp_tier = step.tier,
                                entry_price = %pos.entry_price,
                                bid = %exit_price,
                                close_shares = %tranche,
                                remaining_shares = %(pos.shares - tranche),
                                pending_stop_floor = ?self.tiered_stop_floor_pending.get(&pos.id),
                                "position-size-scaled partial take-profit triggered"
                            );
                            out.push(ExitRequest {
                                position_id: pos.id.clone(),
                                reason: ExitReason::TakeProfit,
                                exit_price,
                                use_maker: true,
                                close_shares: Some(tranche),
                            });
                            tiered_emitted = true;
                        }
                    }
                }

                // 3. Position-size-scaled multi-tier smart Stop-Loss (Medium =
                //    2 tiers, Heavy = 3 tiers, SuperHeavy = 4 tiers, with
                //    collective-drawdown acceleration). Small positions keep
                //    existing mid-band partial-stop behavior only when enabled.
                let partial_stop_allowed = crate::exit_policy::partial_stop_allowed_for_entry(
                    pos.entry_price,
                    &pos.strategy,
                );
                let use_scaled_sl = scale_enabled
                    && partial_stop_allowed
                    && eff_scale_tier != crate::exit_policy::PositionScaleTier::Small;
                let use_legacy_partial_sl =
                    !use_scaled_sl && pos_cfg.partial_stop_enabled && partial_stop_allowed;
                if !tiered_emitted
                    && pos_cfg.partial_stop_enabled
                    && (use_scaled_sl || use_legacy_partial_sl)
                {
                    let stop_pct = if pos_cfg.simple_exit_enabled {
                        let mut s =
                            effective_stop_pct(pos_cfg.stop_loss_pct, time_left_sec, pos_cfg);
                        if s > Decimal::ZERO
                            && let Some(hi_cap) =
                                crate::exit_policy::high_price_entry_stop_cap(pos.entry_price)
                        {
                            s = s.min(hi_cap);
                        }
                        if let Some(whipsaw_cap) = crate::exit_policy::WhipsawExitMode::active()
                            .stop_cap_pct(pos.state.whipsaw_rebounds)
                        {
                            s = if s > Decimal::ZERO {
                                s.min(whipsaw_cap)
                            } else {
                                whipsaw_cap
                            };
                        }
                        s
                    } else {
                        let base_stop = if pos_cfg.tight_stop_enabled {
                            pos_cfg.tight_stop_pct.min(pos_cfg.stop_loss_pct)
                        } else {
                            pos_cfg.stop_loss_pct
                        };
                        effective_stop_pct(base_stop, time_left_sec, pos_cfg)
                    };
                    if stop_pct > Decimal::ZERO
                        && !crate::exit_policy::conditional_stop_blocked(
                            pos_cfg,
                            time_left_sec,
                            book.as_ref()
                                .map(|b| b as &dyn crate::exit_policy::BookScalarView),
                        )
                    {
                        let judge_px = stop_reference.map(|r| r.price).unwrap_or(exit_price);
                        let pnl = pnl_pct(judge_px, pos.entry_price);
                        let done_tier = self
                            .partial_stop_tier_done
                            .get(&pos.id)
                            .copied()
                            .unwrap_or(0);
                        let (target_tier, close_ratio) = if use_scaled_sl {
                            let mut hit = (0u8, Decimal::ZERO);
                            for step in eff_scale_tier.sl_schedule(collective_drawdown).iter().rev()
                            {
                                if pnl <= -(stop_pct * step.trigger_stop_frac) {
                                    hit = (step.tier, step.close_ratio);
                                    break;
                                }
                            }
                            hit
                        } else if pnl
                            <= -(stop_pct * crate::exit_policy::PARTIAL_STOP_TIER2_TRIGGER_FRAC)
                        {
                            (2u8, crate::exit_policy::PARTIAL_STOP_TIER2_CLOSE_RATIO)
                        } else if pnl
                            <= -(stop_pct * crate::exit_policy::PARTIAL_STOP_TIER1_TRIGGER_FRAC)
                        {
                            (1u8, crate::exit_policy::PARTIAL_STOP_TIER1_CLOSE_RATIO)
                        } else {
                            (0u8, Decimal::ZERO)
                        };
                        if target_tier > done_tier {
                            // Enforce Polymarket's 5-share floor on every partial stop-loss
                            // tranche AND its remaining shares so partial SL never emits
                            // an unfillable <5-share order or strands <5 shares.
                            let min_tranche = rust_decimal_macros::dec!(5).max(share_grid());
                            let tranche_opt = crate::exit_policy::compute_integer_tranche(
                                pos.shares,
                                close_ratio,
                                min_tranche,
                            );
                            if let Some(tranche) = tranche_opt {
                                self.partial_stop_tier_done
                                    .insert(pos.id.clone(), target_tier);
                                tracing::info!(
                                    position = %pos.id,
                                    token = %pos.token_id,
                                    scale_tier = eff_scale_tier.as_str(),
                                    collective_drawdown,
                                    tier = target_tier,
                                    pnl_pct = %pnl,
                                    stop_pct = %stop_pct,
                                    close_shares = %tranche,
                                    remaining_shares = %(pos.shares - tranche),
                                    "multi-tier smart partial stop-loss triggered"
                                );
                                out.push(ExitRequest {
                                    position_id: pos.id.clone(),
                                    reason: ExitReason::StopLoss,
                                    exit_price,
                                    use_maker: false,
                                    close_shares: Some(tranche),
                                });
                            }
                        }
                    }
                }
            } else if escalated {
                // #268 item 2: no rule fired, but this position has not been
                // priceable for longer than the data budget repeated N times.
                // That is not a quiet market — it is a position that cannot
                // act at all, and it is exactly the state the operator had no
                // signal for. Reported through the SAME withheld-exit channel
                // the panel already turns into a risk alert; the throttle
                // (`stop_suppression_repeat_sec`) keeps it from becoming a
                // per-tick storm.
                withheld.push(held_exit(None));
            }
        }
        for ev in withheld {
            self.note_suppressed_stop(ev);
        }
        out
    }

    /// Issue #464: the exit ladder overlay — per-position stepped profit-taking
    /// and stop-floor discipline that runs on every priceable tick.
    ///
    /// Returns `Some(ExitRequest)` when this step fires, `None` when the ladder
    /// is exhausted or not yet triggered. A fired step consumes its index; an
    /// exhausted ladder absorbs the TP/SL verdict that woke this tick so the
    /// caller does not double-emit.
    #[allow(clippy::too_many_arguments)]
    fn apply_exit_ladder_step(
        pos: &mut OpenPosition,
        ladder: &[crate::arbitration::LadderStep],
        done: &mut usize,
        floor: &mut Decimal,
        stop_pct: Decimal,
        exit_price: Decimal,
        verdict: Option<(ExitReason, bool)>,
        maker_first: bool,
        stop_armed: bool,
    ) -> Option<ExitRequest> {
        // (1) The raised stop: policy's effective stop price vs. the ladder's
        // absolute floor, compared at PRICE so the two sources cannot drift.
        // Respects `exit_grace_sec` (`stop_armed`) so a fresh maker fill is
        // never instantaneously stopped out by the initial bid-ask spread.
        let policy_stop_price = pos.entry_price * (Decimal::ONE - stop_pct / Decimal::ONE_HUNDRED);
        let stop_price = (*floor).max(policy_stop_price);
        if stop_armed
            && (pnl_pct(exit_price, pos.entry_price) <= -stop_pct || exit_price <= stop_price)
        {
            tracing::info!(
                position = %pos.id,
                token = %pos.token_id,
                stop_price = %stop_price,
                bid = %exit_price,
                "exit ladder stop floor breached: closing the remaining position"
            );
            return Some(ExitRequest {
                position_id: pos.id.clone(),
                reason: ExitReason::StopLoss,
                exit_price,
                use_maker: false,
                close_shares: None,
            });
        }

        // (2) The next un-executed step. Steps before it already fired; a
        // later step never jumps the queue.
        let Some(step) = ladder.get(*done) else {
            // The ladder is exhausted; the verdict that woke this tick is
            // absorbed (the ladder owns this position's TP/SL discipline).
            return None;
        };
        let pnl = pnl_pct(exit_price, pos.entry_price);
        let triggered = if step.at_pct >= Decimal::ZERO {
            pnl >= step.at_pct
        } else {
            pnl <= step.at_pct
        };
        if !triggered {
            return None;
        }

        // (3) The tranche: close_ratio of the shares still held, floored to
        // the venue grid so the SELL can never oversell. A dust remainder
        // holds the step open — it re-arms on the next tick (the grid can
        // only round down, so a step that floors to zero today stays zero
        // until shares change).
        let tranche = floor_to_grid(pos.shares * step.close_ratio);
        if tranche <= Decimal::ZERO {
            tracing::warn!(
                position = %pos.id,
                step = *done,
                close_ratio = %step.close_ratio,
                shares = %pos.shares,
                "exit ladder step floored to an untradeable tranche; held open"
            );
            return None;
        }

        // (4) The step's stop raise, recorded BEFORE the request so a failure
        // downstream cannot leave the floor behind the price that armed it.
        if let Some(raise) = step.move_stop_to
            && raise > *floor
        {
            *floor = raise;
        }
        let (reason, use_maker) = verdict.unwrap_or_else(|| {
            if step.at_pct >= Decimal::ZERO {
                (ExitReason::TakeProfit, maker_first)
            } else {
                (ExitReason::StopLoss, false)
            }
        });
        let step_index = *done;
        *done += 1;
        tracing::info!(
            position = %pos.id,
            step = step_index,
            at_pct = %step.at_pct,
            close_ratio = %step.close_ratio,
            close_shares = %tranche,
            move_stop_to = ?step.move_stop_to,
            "exit ladder step fired"
        );
        Some(ExitRequest {
            position_id: pos.id.clone(),
            reason,
            exit_price,
            use_maker,
            close_shares: Some(tranche),
        })
    }

    /// Record a withheld protective stop, throttled per position so a wick that
    /// persists for minutes does not become a per-tick alert storm. The first
    /// occurrence is always recorded.
    fn note_suppressed_stop(&mut self, ev: SuppressedStopEvent) {
        let gap_ms = self.config.stop_suppression_repeat_sec.max(0) * 1000;
        if let Some(&last) = self.last_suppression_at.get(&ev.position_id)
            && gap_ms > 0
            && ev.now_ms - last < gap_ms
        {
            return;
        }
        self.last_suppression_at
            .insert(ev.position_id.clone(), ev.now_ms);
        self.suppressed_stop_count += 1;
        self.suppressed_stops.push(ev);
    }

    /// Take the withheld-stop reports accumulated since the last drain. The
    /// kernel turns each one into a `RiskAlert`, so the suppression reaches the
    /// panel and the audit trail instead of dying in memory.
    pub fn drain_suppressed_stops(&mut self) -> Vec<SuppressedStopEvent> {
        std::mem::take(&mut self.suppressed_stops)
    }

    /// Issue #390 (replay nofast): the earliest virtual instant the exit
    /// ladder MUST run again for its verdicts to stay byte-identical to the
    /// every-tick pass — the earliest open position's expiry (the deadline
    /// rules TimeExit/ForceExit, the settlement track, and the
    /// effective-stop ladder are all functions of time-to-expiry). The
    /// throttle beats and the counter ratchets are bounded by the caller's
    /// own report beat; dirty tokens wake the pass through the caller's set.
    /// `None` with no open positions.
    pub fn next_exit_deadline_ms(&self, now_ms: i64) -> Option<i64> {
        self.open
            .iter()
            .map(|p| p.expires_at_ms)
            .filter(|t| *t > now_ms)
            .min()
    }

    /// Issue #390 (replay scheduling): the earliest clock at which the next
    /// maintenance run MUST observe something new — the earlier of the next
    /// position expiry and the next report beat (the 1 s grid that keeps the
    /// every-1 s alert stamps the every-tick pass produced). A quiet gap
    /// between this clock and the previous run re-observes the previous run's
    /// inputs, so the driver may jump the tick grid straight here without
    /// changing any output: the counter ratchets backfill over the whole gap,
    /// and nothing else in the maintenance pass reads the elapsed wall.
    /// `None` with no open positions.
    pub fn next_maintenance_deadline_ms(&self, now_ms: i64, report_beat_ms: i64) -> Option<i64> {
        self.open
            .iter()
            .map(|p| p.expires_at_ms)
            .chain(std::iter::once(now_ms.saturating_add(report_beat_ms)))
            .filter(|t| *t > now_ms)
            .min()
    }

    /// How many suppressed stops have been reported in this process (panel counter).
    pub fn suppressed_stop_count(&self) -> u64 {
        self.suppressed_stop_count
    }
}

#[cfg(test)]
mod heavy_position_stop_tests {
    use super::*;
    use crate::exit_policy::HeavyPositionStopMode;
    use rust_decimal_macros::dec;

    fn open_holder(
        pm: &mut PositionManager,
        asset: &str,
        entry_price: Decimal,
        shares: Decimal,
        now_ms: i64,
    ) -> OpenPosition {
        let mut p = super::tests::params(asset, SignalDirection::Up, entry_price);
        p.strategy = "holder".into();
        let pos = pm.open(p, now_ms);
        pm.apply_entry_fill(
            &pos.id,
            shares,
            entry_price,
            Decimal::ZERO,
            OrderRole::Maker,
        )
        .unwrap()
    }

    fn book_for(token: &str, bid: Decimal, ask: Decimal, ts: i64) -> BookView {
        BookView::from_snapshot(&OrderbookSnapshot::from_levels(
            token.to_string(),
            vec![(bid, dec!(100))],
            vec![(ask, dec!(100))],
            ts,
        ))
    }

    #[test]
    fn heavy_position_stop_mode_tier_boundaries() {
        assert_eq!(HeavyPositionStopMode::Off.stop_cap_pct(dec!(1.0)), None);
        assert_eq!(HeavyPositionStopMode::Off.stop_cap_pct(dec!(1.5)), None);
        assert_eq!(HeavyPositionStopMode::Off.stop_cap_pct(dec!(3.0)), None);

        assert_eq!(HeavyPositionStopMode::Tiered.stop_cap_pct(dec!(1.0)), None);
        assert_eq!(HeavyPositionStopMode::Tiered.stop_cap_pct(dec!(1.49)), None);
        assert_eq!(
            HeavyPositionStopMode::Tiered.stop_cap_pct(dec!(1.5)),
            Some(dec!(50))
        );
        assert_eq!(
            HeavyPositionStopMode::Tiered.stop_cap_pct(dec!(2.19)),
            Some(dec!(50))
        );
        assert_eq!(
            HeavyPositionStopMode::Tiered.stop_cap_pct(dec!(2.2)),
            Some(dec!(35))
        );
        assert_eq!(
            HeavyPositionStopMode::Tiered.stop_cap_pct(dec!(3.5)),
            Some(dec!(35))
        );
    }

    #[test]
    fn recent_median_notional_cold_start_and_outlier_resistance() {
        let mut pm = PositionManager::new(PositionConfig::default());
        assert_eq!(pm.recent_median_notional_usd(), None);

        let p1 = open_holder(&mut pm, "BTC", dec!(0.50), dec!(4), 0); // $2.00
        assert_eq!(pm.recent_median_notional_usd(), None);

        open_holder(&mut pm, "ETH", dec!(0.50), dec!(4), 0); // $2.00
        assert_eq!(pm.recent_median_notional_usd(), None);

        // 3rd sample activates rolling median; a single $10 outlier cannot skew it.
        open_holder(&mut pm, "SOL", dec!(0.50), dec!(20), 0); // $10.00
        assert_eq!(pm.recent_median_notional_usd(), Some(dec!(2.00)));

        // Closing one position keeps it inside the 30-trade closed window.
        pm.close(
            &p1.id,
            dec!(0.55),
            ExitReason::TakeProfit,
            true,
            10_000,
            "test",
        )
        .unwrap();
        open_holder(&mut pm, "XRP", dec!(0.50), dec!(4), 11_000); // $2.00
        assert_eq!(pm.recent_median_notional_usd(), Some(dec!(2.00)));
    }

    #[test]
    fn heavy_holder_positions_tighten_stop_while_normal_positions_stay_open() {
        let mut pm = PositionManager::new(PositionConfig {
            exit: ExitConfig {
                holder_stop_pct: dec!(80),
                floor_stop_price: Decimal::ZERO,
                exit_grace_sec: 15,
                partial_stop_enabled: false,
                ..Default::default()
            },
            ..Default::default()
        });
        pm.set_holder_stop_overrides([("holder".into(), dec!(80))].into_iter().collect());

        // 3 normal $2.00 positions + 1 mid-heavy $3.60 (1.8x) + 1 extra-heavy $5.00 (2.5x)
        // in the <0.50 cheap band (no mid-band cap) so heavy-position tiers are isolated.
        // Median across [2, 2, 2, 3.6, 5] = $2.00.
        let p_btc = open_holder(&mut pm, "BTC", dec!(0.40), dec!(5), 0);
        let p_eth = open_holder(&mut pm, "ETH", dec!(0.40), dec!(5), 0);
        let p_sol = open_holder(&mut pm, "SOL", dec!(0.40), dec!(5), 0);
        let p_doge = open_holder(&mut pm, "DOGE", dec!(0.40), dec!(9), 0);
        let p_xrp = open_holder(&mut pm, "XRP", dec!(0.40), dec!(12.5), 0);
        assert_eq!(pm.recent_median_notional_usd(), Some(dec!(2.00)));

        // Drop all tokens by -36% (0.40 -> 0.256): only the 2.5x extra-heavy
        // position (35% cap) should fire StopLoss.
        let now = 30_000;
        let reqs = pm.check_exits(
            &|tok| Some(book_for(tok, dec!(0.256), dec!(0.276), now)),
            now,
        );
        assert_eq!(
            reqs.len(),
            1,
            "only the 2.5x heavy position fires at -36%: {reqs:?}"
        );
        assert_eq!(reqs[0].position_id, p_xrp.id);
        assert_eq!(reqs[0].reason, ExitReason::StopLoss);
        assert!(!reqs.iter().any(|r| r.position_id == p_doge.id));
        assert!(!reqs.iter().any(|r| r.position_id == p_btc.id));
        assert!(!reqs.iter().any(|r| r.position_id == p_eth.id));
        assert!(!reqs.iter().any(|r| r.position_id == p_sol.id));

        // Close the stopped extra-heavy position, then drop remaining tokens by
        // -52% (0.40 -> 0.192): the 1.8x mid-heavy position (50% cap) now fires,
        // while the three 1.0x normal positions (80% stop) stay open.
        pm.close(
            &p_xrp.id,
            dec!(0.256),
            ExitReason::StopLoss,
            false,
            now,
            "test",
        )
        .unwrap();
        let now2 = 40_000;
        let reqs2 = pm.check_exits(
            &|tok| Some(book_for(tok, dec!(0.192), dec!(0.212), now2)),
            now2,
        );
        assert_eq!(
            reqs2.len(),
            1,
            "only the 1.8x mid-heavy position fires at -52%: {reqs2:?}"
        );
        assert_eq!(reqs2[0].position_id, p_doge.id);
        assert_eq!(reqs2[0].reason, ExitReason::StopLoss);
    }

    #[test]
    fn multi_tier_smart_partial_stop_loss_trims_whole_shares_then_full_stops() {
        let mut pm = PositionManager::new(PositionConfig {
            exit: ExitConfig {
                holder_stop_pct: dec!(60),
                floor_stop_price: Decimal::ZERO,
                exit_grace_sec: 5,
                partial_stop_enabled: true,
                ..Default::default()
            },
            ..Default::default()
        });
        pm.set_holder_stop_overrides([("holder".into(), dec!(60))].into_iter().collect());

        // 20 whole shares @ 0.50 (mid-band 50% cap -> Tier 1 -25% = 0.375,
        // Tier 2 -37.5% = 0.3125, Tier 3 -50% = 0.25), respecting Polymarket's
        // >= 5 share floor on both trimmed and remaining tranches:
        let pos = open_holder(&mut pm, "BTC", dec!(0.50), dec!(20), 0);

        // -20% (0.40): below Tier 1 threshold (-25%) -> no exit.
        let r0 = pm.check_exits(
            &|tok| Some(book_for(tok, dec!(0.40), dec!(0.42), 10_000)),
            10_000,
        );
        assert!(r0.is_empty());
        assert!(!pm.has_partial_stop_fired(&pos.id));

        // -30% (0.35 <= 0.375): Tier 1 fires for floor(20 * 0.30) = 6 whole shares (>= 5).
        let r1 = pm.check_exits(
            &|tok| Some(book_for(tok, dec!(0.35), dec!(0.37), 15_000)),
            15_000,
        );
        assert_eq!(r1.len(), 1);
        assert_eq!(r1[0].reason, ExitReason::StopLoss);
        assert_eq!(r1[0].close_shares, Some(dec!(6)));
        assert!(pm.has_partial_stop_fired(&pos.id));

        // Simulate Tier 1 fill (6 shares sold, 14 remaining).
        pm.apply_exit_fill(
            &pos.id,
            dec!(6),
            dec!(0.35),
            Decimal::ZERO,
            OrderRole::Taker,
            Decimal::ZERO,
        )
        .unwrap();
        assert_eq!(pm.open_positions()[0].shares, dec!(14));

        // Same -32% level (0.34 > 0.3125) on next tick must NOT repeat Tier 1.
        let r1_dup = pm.check_exits(
            &|tok| Some(book_for(tok, dec!(0.34), dec!(0.36), 16_000)),
            16_000,
        );
        assert!(r1_dup.is_empty());

        // -46% (0.27 <= 0.3125): Tier 2 fires for floor(14 * 0.50) = 7 whole shares (>= 5).
        let r2 = pm.check_exits(
            &|tok| Some(book_for(tok, dec!(0.27), dec!(0.29), 20_000)),
            20_000,
        );
        assert_eq!(r2.len(), 1);
        assert_eq!(r2[0].reason, ExitReason::StopLoss);
        assert_eq!(r2[0].close_shares, Some(dec!(7)));

        pm.apply_exit_fill(
            &pos.id,
            dec!(7),
            dec!(0.27),
            Decimal::ZERO,
            OrderRole::Taker,
            Decimal::ZERO,
        )
        .unwrap();
        assert_eq!(pm.open_positions()[0].shares, dec!(7));

        // -60% (0.20): Tier 3 full stop closes remaining 7 shares (`close_shares: None`).
        let r3 = pm.check_exits(
            &|tok| Some(book_for(tok, dec!(0.20), dec!(0.22), 25_000)),
            25_000,
        );
        assert_eq!(r3.len(), 1);
        assert_eq!(r3[0].reason, ExitReason::StopLoss);
        assert_eq!(r3[0].close_shares, None);
    }

    #[test]
    fn partial_stop_loss_skips_tiny_positions_that_cannot_split_whole_shares() {
        let mut pm = PositionManager::new(PositionConfig {
            exit: ExitConfig {
                holder_stop_pct: dec!(60),
                floor_stop_price: Decimal::ZERO,
                exit_grace_sec: 5,
                partial_stop_enabled: true,
                ..Default::default()
            },
            ..Default::default()
        });
        pm.set_holder_stop_overrides([("holder".into(), dec!(60))].into_iter().collect());

        // 8 shares cannot split into >=5 trim + >=5 remaining -> skips Tier 1 & 2, waits for Tier 3.
        let pos = open_holder(&mut pm, "ETH", dec!(0.50), dec!(8), 0);
        let r1 = pm.check_exits(
            &|tok| Some(book_for(tok, dec!(0.27), dec!(0.29), 15_000)),
            15_000,
        );
        assert!(
            r1.is_empty(),
            "8-share position must skip partial stop-loss to avoid <5-share venue rejections"
        );
        assert!(!pm.has_partial_stop_fired(&pos.id));

        let r3 = pm.check_exits(
            &|tok| Some(book_for(tok, dec!(0.20), dec!(0.22), 20_000)),
            20_000,
        );
        assert_eq!(r3.len(), 1);
        assert_eq!(r3[0].reason, ExitReason::StopLoss);
        assert_eq!(r3[0].close_shares, None);
    }

    #[test]
    fn partial_stop_loss_skips_high_prob_and_cheap_entries_but_protects_mid_band() {
        let mut pm = PositionManager::new(PositionConfig {
            exit: ExitConfig {
                holder_stop_pct: dec!(60),
                floor_stop_price: Decimal::ZERO,
                exit_grace_sec: 5,
                partial_stop_enabled: true,
                ..Default::default()
            },
            ..Default::default()
        });
        pm.set_holder_stop_overrides(
            [
                ("holder".into(), dec!(60)),
                ("mid_reversion_5m_taker".into(), dec!(60)),
            ]
            .into_iter()
            .collect(),
        );

        // High-price 0.88 entry must NOT partial-trim at -25% (0.66) or -40% (0.53);
        // it waits for the full 60% stop (0.35).
        let pos_hi = open_holder(&mut pm, "BTC", dec!(0.88), dec!(20), 0);
        assert!(
            pm.check_exits(
                &|tok| Some(book_for(tok, dec!(0.66), dec!(0.68), 15_000)),
                15_000,
            )
            .is_empty()
        );
        assert!(
            pm.check_exits(
                &|tok| Some(book_for(tok, dec!(0.53), dec!(0.55), 20_000)),
                20_000,
            )
            .is_empty()
        );
        assert!(!pm.has_partial_stop_fired(&pos_hi.id));
        let full_hi = pm.check_exits(
            &|tok| Some(book_for(tok, dec!(0.34), dec!(0.36), 25_000)),
            25_000,
        );
        assert_eq!(full_hi.len(), 1);
        assert_eq!(full_hi[0].close_shares, None);

        // Mid-band 0.65 entry gets 50% cap -> Tier 1 partial trim at -25% (0.4875).
        let mut pm_mid = PositionManager::new(PositionConfig {
            exit: ExitConfig {
                holder_stop_pct: dec!(60),
                floor_stop_price: Decimal::ZERO,
                exit_grace_sec: 5,
                partial_stop_enabled: true,
                ..Default::default()
            },
            ..Default::default()
        });
        pm_mid.set_holder_stop_overrides([("holder".into(), dec!(60))].into_iter().collect());
        let pos_mid = open_holder(&mut pm_mid, "SOL", dec!(0.65), dec!(20), 0);
        let r_mid = pm_mid.check_exits(
            &|tok| Some(book_for(tok, dec!(0.48), dec!(0.50), 15_000)),
            15_000,
        );
        assert_eq!(r_mid.len(), 1);
        assert_eq!(r_mid[0].close_shares, Some(dec!(6)));
        assert!(pm_mid.has_partial_stop_fired(&pos_mid.id));
    }

    #[test]
    fn recent_median_notional_ignores_partial_merge_micro_legs_and_open_hedges() {
        let mut pm = PositionManager::new(PositionConfig::default());
        // Seed 6 normal closed trades (~$20-$30 each).
        for i in 0..6 {
            let p = open_holder(&mut pm, "BTC", dec!(0.80), dec!(30), i * 1000);
            pm.close(
                &p.id,
                dec!(1.00),
                ExitReason::Settlement,
                true,
                i * 1000 + 500,
                "test",
            )
            .unwrap();
        }
        // Append 24 partial-merge micro-legs ($0.03-$0.50) — previously this
        // dragged the 30-sample rolling median down to ~$0.25 and forced false
        // 35% heavy-position stop caps onto ordinary $24 trades.
        for i in 0..24 {
            let p = open_holder(&mut pm, "BTC", dec!(0.05), dec!(5), 100_000 + i * 1000);
            pm.close(
                &p.id,
                dec!(0.50),
                ExitReason::Merge,
                true,
                100_000 + i * 1000 + 100,
                "test",
            )
            .unwrap();
        }
        // Also open a primary $24 leg paired with a tiny $0.40 opposite-leg open hedge.
        let mut p_up = super::tests::params("BTC", SignalDirection::Up, dec!(0.80));
        p_up.strategy = "holder".into();
        p_up.token_id = "tok_up".into();
        p_up.condition_id = "cond_pair".into();
        let primary = pm.open(p_up, 200_000);
        pm.apply_entry_fill(
            &primary.id,
            dec!(30),
            dec!(0.80),
            Decimal::ZERO,
            OrderRole::Taker,
        )
        .unwrap();

        let mut p_dn = super::tests::params("BTC", SignalDirection::Down, dec!(0.08));
        p_dn.strategy = "holder".into();
        p_dn.token_id = "tok_dn".into();
        p_dn.condition_id = "cond_pair".into();
        let small_hedge = pm.open(p_dn, 200_100);
        pm.apply_entry_fill(
            &small_hedge.id,
            dec!(5),
            dec!(0.08),
            Decimal::ZERO,
            OrderRole::Maker,
        )
        .unwrap();

        let med = pm
            .recent_median_notional_usd()
            .expect("median available from 6 non-merge closed + 1 primary open");
        assert_eq!(
            med,
            dec!(24.00),
            "partial Merge micro-legs and smaller open opposite-leg hedges must not poison median notional"
        );
    }

    #[test]
    fn tiered_scaled_sl_skips_high_price_entries_across_medium_and_heavy_tiers() {
        let mut pm = PositionManager::new(PositionConfig {
            exit: ExitConfig {
                holder_stop_pct: dec!(60),
                floor_stop_price: Decimal::ZERO,
                exit_grace_sec: 5,
                partial_stop_enabled: true,
                ..Default::default()
            },
            ..Default::default()
        });
        pm.set_holder_stop_overrides([("holder".into(), dec!(60))].into_iter().collect());

        // Medium/Heavy-sized high-price entries ($35.20 @ 0.80, $36.12 @ 0.86)
        // must never trigger tiered partial stop-loss on normal drawdowns.
        let pos_80 = open_holder(&mut pm, "BTC", dec!(0.80), dec!(44), 0);
        let pos_86 = open_holder(&mut pm, "ETH", dec!(0.86), dec!(42), 0);

        // -21.25% on 0.80 (bid 0.63) and -9.3% on 0.86 (bid 0.78): must hold.
        let r1 = pm.check_exits(
            &|tok| {
                if tok == pos_80.token_id {
                    Some(book_for(tok, dec!(0.63), dec!(0.65), 20_000))
                } else {
                    Some(book_for(tok, dec!(0.78), dec!(0.80), 20_000))
                }
            },
            20_000,
        );
        assert!(
            r1.is_empty(),
            "high-price entries must skip scaled partial SL: {r1:?}"
        );
        assert!(!pm.has_partial_stop_fired(&pos_80.id));
        assert!(!pm.has_partial_stop_fired(&pos_86.id));

        // -23.3% on 0.86 (bid 0.66): still must hold without partial trim.
        let r2 = pm.check_exits(
            &|tok| {
                if tok == pos_80.token_id {
                    Some(book_for(tok, dec!(0.63), dec!(0.65), 30_000))
                } else {
                    Some(book_for(tok, dec!(0.66), dec!(0.68), 30_000))
                }
            },
            30_000,
        );
        assert!(
            r2.is_empty(),
            "0.86 entry must not partial-stop at -23.3%: {r2:?}"
        );
        assert!(!pm.has_partial_stop_fired(&pos_86.id));

        // Full 60% stop on 0.80 (bid 0.31) still closes atomically.
        let r3 = pm.check_exits(
            &|tok| {
                if tok == pos_80.token_id {
                    Some(book_for(tok, dec!(0.31), dec!(0.33), 40_000))
                } else {
                    Some(book_for(tok, dec!(0.66), dec!(0.68), 40_000))
                }
            },
            40_000,
        );
        assert_eq!(r3.len(), 1);
        assert_eq!(r3[0].position_id, pos_80.id);
        assert_eq!(r3[0].reason, ExitReason::StopLoss);
        assert_eq!(r3[0].close_shares, None);
    }

    #[test]
    fn tiered_stop_floor_waits_for_profitable_partial_tp_fill_before_arming() {
        let mut pm = PositionManager::new(PositionConfig {
            exit: ExitConfig {
                holder_stop_pct: dec!(60),
                floor_stop_price: Decimal::ZERO,
                exit_grace_sec: 5,
                trailing_enabled: false,
                partial_stop_enabled: true,
                ..Default::default()
            },
            ..Default::default()
        });
        pm.set_holder_stop_overrides([("holder".into(), dec!(60))].into_iter().collect());

        // Mid-band Medium position: 50 shares @ 0.60 ($30.00).
        // Medium TP1 requires >= 55% upside (0.60 + 0.22 = 0.82) and queues a 0% breakeven floor.
        let pos = open_holder(&mut pm, "SOL", dec!(0.60), dec!(50), 0);

        let tp_reqs = pm.check_exits(
            &|tok| Some(book_for(tok, dec!(0.83), dec!(0.85), 20_000)),
            20_000,
        );
        assert_eq!(tp_reqs.len(), 1);
        assert_eq!(tp_reqs[0].reason, ExitReason::TakeProfit);
        assert!(tp_reqs[0].use_maker);
        let tranche = tp_reqs[0].close_shares.expect("partial TP tranche");
        assert_eq!(tranche, dec!(20));

        // If the Maker TP order is rejected/unfilled and price pulls back to entry (0.60),
        // BreakevenLock must NOT fire because no profitable partial fill executed.
        let unfilled_pullback = pm.check_exits(
            &|tok| Some(book_for(tok, dec!(0.60), dec!(0.62), 25_000)),
            25_000,
        );
        assert!(
            unfilled_pullback.is_empty(),
            "unfilled Maker TP must not arm phantom BreakevenLock: {unfilled_pullback:?}"
        );

        // Once the profitable partial TP fill executes, the pending floor promotes
        // and a pullback to 0.60 fires BreakevenLock for the remaining shares.
        pm.apply_exit_fill(
            &pos.id,
            tranche,
            dec!(0.83),
            Decimal::ZERO,
            OrderRole::Maker,
            Decimal::ZERO,
        )
        .unwrap();
        let armed_pullback = pm.check_exits(
            &|tok| Some(book_for(tok, dec!(0.60), dec!(0.62), 30_000)),
            30_000,
        );
        assert_eq!(armed_pullback.len(), 1);
        assert_eq!(armed_pullback[0].reason, ExitReason::BreakevenLock);
        assert!(!armed_pullback[0].use_maker);
        assert_eq!(armed_pullback[0].close_shares, None);
    }

    #[test]
    fn high_price_holder_never_arms_tiered_breakeven_lock_even_after_partial_tp_fill() {
        let mut pm = PositionManager::new(PositionConfig {
            exit: ExitConfig {
                holder_stop_pct: dec!(60),
                floor_stop_price: Decimal::ZERO,
                exit_grace_sec: 5,
                trailing_enabled: false,
                partial_stop_enabled: true,
                ..Default::default()
            },
            ..Default::default()
        });
        pm.set_holder_stop_overrides([("holder".into(), dec!(60))].into_iter().collect());

        // High-price Medium holder: 43 shares @ 0.84 ($36.12).
        // Medium TP1 triggers at 0.93 (+56.25% upside, +$0.09 gain).
        let pos = open_holder(&mut pm, "BTC", dec!(0.84), dec!(43), 0);

        let tp_reqs = pm.check_exits(
            &|tok| Some(book_for(tok, dec!(0.93), dec!(0.95), 20_000)),
            20_000,
        );
        assert_eq!(tp_reqs.len(), 1);
        assert_eq!(tp_reqs[0].reason, ExitReason::TakeProfit);
        let tranche = tp_reqs[0].close_shares.expect("partial TP tranche");

        // Even after the Maker partial TP fills profitably, a pullback to 0.84
        // must NOT trigger a Taker BreakevenLock dump on a >= 0.80 holder.
        pm.apply_exit_fill(
            &pos.id,
            tranche,
            dec!(0.93),
            Decimal::ZERO,
            OrderRole::Maker,
            Decimal::ZERO,
        )
        .unwrap();
        let pullback = pm.check_exits(
            &|tok| Some(book_for(tok, dec!(0.84), dec!(0.86), 30_000)),
            30_000,
        );
        assert!(
            pullback.is_empty(),
            "high-price holder must not arm Taker BreakevenLock after partial TP: {pullback:?}"
        );
    }
}
