//! `LuaStrategy: SafeStrategy` (DEV_V0_3 §6.6 / E30 #336 task 3).
//!
//! One Lua state machine per strategy ([`crate::sandbox::LuaSandbox`]); the
//! host-facing contract is [`SafeStrategy`]. Every host callback marshals its
//! data into the read-only [`BkState`] snapshot (what `bk.*` reads) and then,
//! when the strategy defined the suggested entry point, calls it inside the
//! sandbox guard. `bk_evaluate` is REQUIRED and returns the intent tables;
//! the kernel adjudicates, sizes and submits — the Lua side never sees an
//! order API (§6.4).
//!
//! Error semantics mirror the sandbox contract: a plain Lua error is a
//! deterministic strategy bug (recorded in [`LuaHealth::last_error`], the
//! host keeps calling); a resource violation (instruction budget, memory
//! ceiling) poisons the state machine — every later call is refused
//! host-side and the poison handle's one-shot alert is what the core turns
//! into a single RISK_ALERT naming this strategy (§6.3).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use blitzkrieg_strategy_api::{
    BookUpdate, Break, Entry, EntryPairDecl, Exit, FreshBook, HoldingView, Intents, Kline,
    LuaEntryPoint, MarketInfo, ParamBag, RoundContext, RoundInfo, SafeStrategy, StrategyMode,
};
use mlua::Value;

use crate::bk_api::{
    BkState, MarketFeatureView, PairViewRow, UnifiedEventView, book_to_lua, holding_to_lua,
    install_bk, interval_name, kline_to_lua, round_to_lua,
};
use crate::sandbox::LuaSandbox;

/// One tick input for `LuaStrategy::evaluate_shared` / `evaluate_batch`.
#[derive(Debug, Clone)]
pub struct SharedBatchTick {
    pub round: RoundInfo,
    pub markets: Arc<[MarketInfo]>,
    pub books: Vec<(Arc<BookUpdate>, bool)>,
    pub holdings: Vec<HoldingView>,
    pub unified: Option<Vec<UnifiedEventView>>,
    pub pairs: Option<Vec<PairViewRow>>,
    pub params_update: Option<HashMap<String, String>>,
}

/// Observable sandbox health: what `strategy.list` diagnostics surface and
/// what the core adapter logs on transitions (it owns `tracing`; this crate
/// stays dependency-light and only records).
#[derive(Debug, Clone, Default)]
pub struct LuaHealth {
    /// Last deterministic Lua error (cleared on the next clean call).
    pub last_error: Option<String>,
    /// Poison state (§6.3): once true, every host call is refused.
    pub poisoned: bool,
    /// Host→sandbox calls attempted (refused calls included).
    pub calls: u64,
    /// Calls that ended in an error of either class.
    pub errors: u64,
    /// Cumulative per-reason entry rejections the script reported in the
    /// optional `rejects` map of its `bk_evaluate` return (observability only).
    pub rejects: std::collections::BTreeMap<String, u64>,
}

/// One Lua strategy: manifest identity + sandbox + the `bk.*` state snapshot.
pub struct LuaStrategy {
    name: String,
    version: String,
    sandbox: LuaSandbox,
    state: Arc<Mutex<BkState>>,
    modes: Vec<StrategyMode>,
    health: Arc<Mutex<LuaHealth>>,
    /// Whether the entry script can observe the millisecond wall clock
    /// (`bk.now_ms()` or `round.now_ms`), judged from its source text. The
    /// sandbox strikes `load`/`require`/`debug`, so the entry file is the
    /// whole program; dynamic indexing of `bk` (`bk[...]`) is counted as a
    /// possible clock read. Read by the host's event-driven evaluation: a
    /// script that never reads the clock below whole seconds produces the
    /// same output on every tick between two input changes.
    reads_wall_clock: bool,
    /// Cached presence of optional Lua entry points so hot-path callers
    /// skip globals lookups and book string marshalling when absent or empty.
    has_on_book: bool,
    has_on_round: bool,
    has_on_kline: bool,
    /// Cached Lua registry handles for entry points (eliminates per-tick
    /// global table string hashing on hot paths).
    eval_key: mlua::RegistryKey,
    on_book_key: Option<mlua::RegistryKey>,
    on_round_key: Option<mlua::RegistryKey>,
    on_kline_key: Option<mlua::RegistryKey>,
    thesis_death_key: Option<mlua::RegistryKey>,
    thesis_death_enable: bool,
    /// Opt-in nanosecond timing accumulators for offline backtest profiling.
    timing_enabled: bool,
    on_book_vm_ns: u64,
    on_book_calls: u64,
    eval_vm_ns: u64,
    parse_intents_ns: u64,
}

/// Conservative source scan behind [`LuaStrategy::reads_wall_clock`]: any
/// mention of `now_ms` (the `bk.now_ms()` call and the `RoundInfo.now_ms`
/// field share the name), a dynamic `bk[` index, or the stdlib thesis-death
/// default (its quote-timeout leg compares `now_ms` against the book's
/// timestamp — opted into by `BK_THESIS_DEATH_ENABLE` or called directly)
/// counts as a clock read.
pub fn source_reads_wall_clock(code: &str) -> bool {
    code.contains("now_ms")
        || code.contains("bk[")
        || code.contains("thesis_death_default")
        || code.contains("BK_THESIS_DEATH_ENABLE")
}

impl std::fmt::Debug for LuaStrategy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The sandbox (a live Lua VM) is not Debug — identity only.
        f.debug_struct("LuaStrategy")
            .field("name", &self.name)
            .field("version", &self.version)
            .field("poisoned", &self.sandbox.is_poisoned())
            .finish()
    }
}

/// Conservative check for a syntactically empty global Lua callback such as
/// `function bk_on_book(_update) end`. Returns `true` only when the symbol is
/// referenced exactly once in `code` (so it cannot be reassigned dynamically)
/// and the source span reported by Lua contains only the header and `end`.
fn is_noop_lua_callback(code: &str, fn_name: &str, func: &mlua::Function) -> bool {
    if code.matches(fn_name).count() != 1 {
        return false;
    }
    let info = func.info();
    let (Some(start_line), Some(end_line)) = (info.line_defined, info.last_line_defined) else {
        return false;
    };
    if start_line == 0 || end_line < start_line {
        return false;
    }
    let lines: Vec<&str> = code.lines().collect();
    if end_line > lines.len() {
        return false;
    }
    let mut cleaned = String::new();
    for line in &lines[(start_line - 1)..end_line] {
        if line.contains("--[[") || line.contains('\'') || line.contains('"') {
            return false;
        }
        let body = match line.find("--") {
            Some(idx) => &line[..idx],
            None => line,
        };
        cleaned.push_str(body);
        cleaned.push(' ');
    }
    let rest = cleaned.trim();
    let Some(rest) = rest.strip_prefix("function") else {
        return false;
    };
    if !rest.starts_with(char::is_whitespace) {
        return false;
    }
    let rest = rest.trim_start();
    let Some(rest) = rest.strip_prefix(fn_name) else {
        return false;
    };
    let rest = rest.trim_start();
    let Some(rest) = rest.strip_prefix('(') else {
        return false;
    };
    let Some(close_idx) = rest.find(')') else {
        return false;
    };
    let params = &rest[..close_idx];
    if !params
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ',' | '.' | ' ' | '\t'))
    {
        return false;
    }
    rest[(close_idx + 1)..].trim() == "end"
}

impl LuaStrategy {
    /// Build from a validated package. `code` is the entry file's text; the
    /// caller (the core-side loader) has already checked the manifest, the
    /// sha256 and the directory name — this constructor checks only what the
    /// sandbox itself can: the chunk loads and `bk_evaluate` exists.
    pub fn build(
        name: String,
        version: String,
        modes: Vec<StrategyMode>,
        code: &str,
    ) -> Result<Self, String> {
        let sandbox = LuaSandbox::new().map_err(|e| format!("sandbox construction failed: {e}"))?;
        let state = Arc::new(Mutex::new(BkState::default()));
        install_bk(sandbox.lua(), Arc::clone(&state))
            .map_err(|e| format!("bk.* surface install failed: {e}"))?;
        sandbox
            .load(code, &name)
            .map_err(|e| format!("entry script failed to load: {}", e.message()))?;
        let evaluate_fn = sandbox
            .global_function("bk_evaluate")
            .map_err(|e| format!("globals unreadable: {e}"))?
            .ok_or_else(|| "required entry point `bk_evaluate` is not defined".to_string())?;
        let eval_key = sandbox
            .lua()
            .create_registry_value(evaluate_fn)
            .map_err(|e| format!("failed to cache bk_evaluate: {e}"))?;
        let on_book_fn = sandbox
            .global_function("bk_on_book")
            .ok()
            .flatten()
            .filter(|f| !is_noop_lua_callback(code, "bk_on_book", f));
        let has_on_book = on_book_fn.is_some();
        let on_book_key = on_book_fn.and_then(|f| sandbox.lua().create_registry_value(f).ok());
        let on_round_fn = sandbox
            .global_function("bk_on_round")
            .ok()
            .flatten()
            .filter(|f| !is_noop_lua_callback(code, "bk_on_round", f));
        let has_on_round = on_round_fn.is_some();
        let on_round_key = on_round_fn.and_then(|f| sandbox.lua().create_registry_value(f).ok());
        let on_kline_fn = sandbox
            .global_function("bk_on_kline")
            .ok()
            .flatten()
            .filter(|f| !is_noop_lua_callback(code, "bk_on_kline", f));
        let has_on_kline = on_kline_fn.is_some();
        let on_kline_key = on_kline_fn.and_then(|f| sandbox.lua().create_registry_value(f).ok());
        let thesis_death_key = sandbox
            .global_function(LuaEntryPoint::ThesisDeath.global_name())
            .ok()
            .flatten()
            .and_then(|f| sandbox.lua().create_registry_value(f).ok());
        let thesis_death_enable = matches!(
            sandbox
                .lua()
                .globals()
                .raw_get::<Value>("BK_THESIS_DEATH_ENABLE"),
            Ok(Value::Boolean(true))
        );
        Ok(Self {
            name,
            version,
            sandbox,
            state,
            modes,
            health: Arc::new(Mutex::new(LuaHealth::default())),
            reads_wall_clock: source_reads_wall_clock(code),
            has_on_book,
            has_on_round,
            has_on_kline,
            eval_key,
            on_book_key,
            on_round_key,
            on_kline_key,
            thesis_death_key,
            thesis_death_enable,
            timing_enabled: false,
            on_book_vm_ns: 0,
            on_book_calls: 0,
            eval_vm_ns: 0,
            parse_intents_ns: 0,
        })
    }

    /// See the field: whether this script may read the millisecond clock.
    pub fn reads_wall_clock(&self) -> bool {
        self.reads_wall_clock
    }

    /// Whether the script defined `bk_on_book`.
    pub fn has_on_book(&self) -> bool {
        self.has_on_book
    }

    /// Whether the script defined `bk_on_round`.
    pub fn has_on_round(&self) -> bool {
        self.has_on_round
    }

    /// Whether the script defined `bk_on_kline`.
    pub fn has_on_kline(&self) -> bool {
        self.has_on_kline
    }

    /// Enable or disable opt-in nanosecond timing collection (used by offline
    /// backtest profiling; zero `Instant::now()` overhead when disabled).
    pub fn set_timing_enabled(&mut self, enabled: bool) {
        self.timing_enabled = enabled;
        self.on_book_vm_ns = 0;
        self.on_book_calls = 0;
        self.eval_vm_ns = 0;
        self.parse_intents_ns = 0;
    }

    /// Drain accumulated `(on_book_vm_ns, on_book_calls, eval_vm_ns, parse_intents_ns)`.
    pub fn take_timing_ns(&mut self) -> (u64, u64, u64, u64) {
        let out = (
            self.on_book_vm_ns,
            self.on_book_calls,
            self.eval_vm_ns,
            self.parse_intents_ns,
        );
        self.on_book_vm_ns = 0;
        self.on_book_calls = 0;
        self.eval_vm_ns = 0;
        self.parse_intents_ns = 0;
        out
    }

    /// The one-shot poison alert (§6.3): the core emits it as a single
    /// RISK_ALERT naming this strategy. Draining is the emitter's job.
    pub fn take_poison_alert(&self) -> Option<String> {
        self.sandbox.poison_handle().take_alert()
    }

    /// A clonable view of the poison state: the core-side loader holds one
    /// clone beside the adapter so it can drain the one-shot alert (and emit
    /// the single RISK_ALERT) without reaching through the dispatch box.
    pub fn poison_handle(&self) -> crate::sandbox::PoisonHandle {
        self.sandbox.poison_handle()
    }

    pub fn is_poisoned(&self) -> bool {
        self.sandbox.is_poisoned()
    }

    /// The `bk.*` state snapshot — the host pushes the account view here
    /// (public display fields only) and reads back nothing it did not write.
    pub fn state(&self) -> Arc<Mutex<BkState>> {
        Arc::clone(&self.state)
    }

    /// Record the latest spot price for one asset (`bk.spot(asset)`).
    pub fn on_spot(&mut self, asset: &str, price: &str, now_ms: i64) {
        if let Ok(mut st) = self.state.lock() {
            st.set_now(now_ms);
            st.put_spot(asset, price.to_string(), now_ms);
        }
    }

    /// Configure the maximum allowed spot age (ms) for `bk.spot` / `bk.spot_info`.
    pub fn set_spot_freshness_max_ms(&mut self, max_ms: Option<i64>) {
        if let Ok(mut st) = self.state.lock() {
            st.spot_freshness_max_ms = max_ms;
        }
    }

    /// A snapshot of the observable health (call/error counters, the last
    /// deterministic Lua error, the poison flag) — the same record
    /// `diagnostics()` serializes, as plain data. `None` only when the health
    /// mutex is poisoned, which requires a panic in this module itself.
    pub fn health_view(&self) -> Option<LuaHealth> {
        self.health.lock().ok().map(|h| h.clone())
    }

    /// Cumulative per-reason entry rejections reported by `bk_evaluate`.
    pub fn reject_counts(&self) -> std::collections::BTreeMap<String, u64> {
        self.health
            .lock()
            .map(|h| h.rejects.clone())
            .unwrap_or_default()
    }

    /// Fold the optional `rejects = { reason = count }` map of one
    /// `bk_evaluate` return into the cumulative tally. Malformed rows are
    /// skipped: the map never gates entries.
    fn note_rejects(&self, v: &Value) {
        let Value::Table(t) = v else { return };
        let Ok(rej) = t.raw_get::<mlua::Table>("rejects") else {
            return;
        };
        let Ok(mut h) = self.health.lock() else {
            return;
        };
        for (k, n) in rej.pairs::<Value, Value>().flatten() {
            let (Value::String(k), Value::Integer(n)) = (k, n) else {
                continue;
            };
            if n > 0 {
                *h.rejects.entry(k.to_string_lossy()).or_insert(0) += n as u64;
            }
        }
    }

    fn note_ok(&self) {
        if let Ok(mut h) = self.health.lock() {
            h.calls += 1;
            h.last_error = None;
        }
    }

    fn note_err(&self, message: &str, poisoned: bool) {
        if let Ok(mut h) = self.health.lock() {
            h.calls += 1;
            h.errors += 1;
            h.last_error = Some(message.to_string());
            h.poisoned = h.poisoned || poisoned;
        }
    }

    /// Execute the cached `bk_evaluate` closure and accumulate optional timings.
    fn run_cached_evaluate(&mut self) -> Intents {
        let eval_t0 = self.timing_enabled.then(std::time::Instant::now);
        let mut parse_ns = 0u64;
        let Ok(f) = self
            .sandbox
            .lua()
            .registry_value::<mlua::Function>(&self.eval_key)
        else {
            self.note_err("bk_evaluate is not defined", false);
            return Intents::none();
        };
        let intents = match self.sandbox.invoke("bk_evaluate", |_| f.call::<Value>(())) {
            Ok(v) => {
                self.note_ok();
                self.note_rejects(&v);
                let pt0 = self.timing_enabled.then(std::time::Instant::now);
                let (intents, parse_err) = parse_intents(&v, self.name());
                if let Some(ps) = pt0 {
                    parse_ns = ps.elapsed().as_nanos() as u64;
                }
                if let Some(err) = parse_err {
                    self.note_err(&err, false);
                }
                intents
            }
            Err(e) => {
                self.note_err(e.message(), e.is_poison());
                Intents::none()
            }
        };
        if let Some(start) = eval_t0 {
            let total_ns = start.elapsed().as_nanos() as u64;
            self.eval_vm_ns = self
                .eval_vm_ns
                .saturating_add(total_ns.saturating_sub(parse_ns));
            self.parse_intents_ns = self.parse_intents_ns.saturating_add(parse_ns);
        }
        intents
    }

    /// Update per-asset market features snapshot (`bk.features(asset)`).
    pub fn on_features(&mut self, features: &HashMap<String, MarketFeatureView>) {
        if let Ok(mut st) = self.state.lock() {
            st.set_features_map(features);
        }
    }

    /// Single-lock evaluation path for shared `Arc<BookUpdate>` / `Arc<[MarketInfo]>`
    /// tick views. Acquires `self.state` once to update round, markets, books,
    /// holdings, market features, and optional unified/pair/params payloads with
    /// zero String clones for unchanged books or markets.
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_shared(
        &mut self,
        round: RoundInfo,
        markets: Arc<[MarketInfo]>,
        books: &[(Arc<BookUpdate>, bool)],
        holdings: &[HoldingView],
        features: Option<&HashMap<String, MarketFeatureView>>,
        unified: Option<Vec<UnifiedEventView>>,
        pairs: Option<Vec<PairViewRow>>,
        params_update: Option<HashMap<String, String>>,
    ) -> Intents {
        {
            let mut st = match self.state.lock() {
                Ok(st) => st,
                Err(_) => return Intents::none(),
            };
            st.note_round(round.slot, round.time_left_sec, round.now_ms);
            st.set_markets_arc(markets);
            for (book, fresh) in books {
                st.put_book_arc(Arc::clone(book), Some(*fresh));
            }
            st.set_holdings_slice(holdings);
            if let Some(f) = features {
                st.set_features_map(f);
            }
            if let Some(u) = unified {
                st.unified_events = u;
            }
            if let Some(p) = pairs {
                st.pair_views = p;
            }
            if let Some(bag) = params_update {
                st.set_params(bag);
            }
        }
        let mut intents = self.run_cached_evaluate();
        self.force_thesis_death_exits(&mut intents);
        intents
    }

    /// Dedicated backtest batch evaluation helper: executes a sequence of ticks
    /// identically to calling [`Self::evaluate_shared`] one by one while keeping
    /// the call path hot and localized inside one Rust↔Lua frame.
    pub fn evaluate_batch(&mut self, ticks: &[SharedBatchTick]) -> Vec<Intents> {
        let mut out = Vec::with_capacity(ticks.len());
        for tick in ticks {
            let intents = self.evaluate_shared(
                tick.round,
                Arc::clone(&tick.markets),
                &tick.books,
                &tick.holdings,
                None,
                tick.unified.clone(),
                tick.pairs.clone(),
                tick.params_update.clone(),
            );
            out.push(intents);
        }
        out
    }

    /// Fetch an optional entry point; `None` (absent) is a clean no-op skip.
    #[allow(dead_code)]
    fn optional_entry(&self, name: &str) -> Option<mlua::Function> {
        self.sandbox.global_function(name).ok().flatten()
    }

    /// #961: the FORCED thesis-death scan — the enforcement half of the
    /// `thesis_death_exit` standard-library hook (the declaration half is the
    /// optional `bk_thesis_death(holding)` entry point or the
    /// `BK_THESIS_DEATH_ENABLE = true` global opting into the stdlib default
    /// `bk.thesis_death_default`).
    ///
    /// Contract, per evaluation cycle:
    ///   * every held position is consulted; a truthy verdict declares the
    ///     position's ENTRY THESIS dead;
    ///   * a dead thesis is closed THIS TICK, unconditionally, as a full
    ///     TAKER sweep: the runtime injects the exit intent itself, tagged
    ///     `thesis_death_exit` (the kernel maps it to `ExitReason::
    ///     ThesisDeathExit`; the profit-side maker-first gate refuses the
    ///     tag, so a death can never rest as a maker);
    ///   * the injection SUPERSEDES the strategy's own exit rows for that
    ///     token — a dead thesis must not ride a resting maker sell that may
    ///     never fill (禁止扛单);
    ///   * the scan runs even when `bk_evaluate` errored: a buggy strategy
    ///     must not lose its way out;
    ///   * a deterministic Lua error inside one predicate is the strategy's
    ///     own bug (recorded in health, host keeps calling) and skips only
    ///     THAT position — one bad row never disables the scan for the rest;
    ///   * a package that declares NEITHER form has no death conditions: the
    ///     scan is a no-op for it (grandfathered; `scripts/
    ///     thesis-death-check.mjs` reports the gap, and new packages must
    ///     declare per the template in `docs/thesis_death.md`).
    fn force_thesis_death_exits(&mut self, intents: &mut Intents) {
        let (holdings, markets, now_ms, round) = match self.state.lock() {
            Ok(st) => {
                if st.holdings.is_empty() {
                    return;
                }
                (st.holdings.clone(), st.markets.clone(), st.now_ms, st.round)
            }
            Err(_) => return,
        };
        if holdings.is_empty() {
            return;
        }
        let eval_now_ms = if now_ms > 0 {
            now_ms
        } else {
            round.map(|(_, _, ts)| ts).unwrap_or(0)
        };
        let predicate = self
            .thesis_death_key
            .as_ref()
            .and_then(|k| self.sandbox.lua().registry_value::<mlua::Function>(k).ok());
        let default_enabled = if predicate.is_some() {
            false
        } else {
            self.thesis_death_enable
        };
        if predicate.is_none() && !default_enabled {
            return;
        }
        for h in &holdings {
            // Never evaluate `bk_thesis_death` on an already-expired or
            // rolled-over holding: once a binary round ends, `bk.round()` rolls
            // to the next round (`time_left_sec` resets to ~300s and spot open
            // resets to the new round's open), which would falsely trigger
            // thesis death on a winning position awaiting settlement.
            let market = markets.iter().find(|m| {
                (!h.condition_id.is_empty() && m.condition_id == h.condition_id)
                    || m.up_token == h.token_id
                    || m.down_token == h.token_id
            });
            if let Some(m) = market {
                if m.expires_at_ms > 0 && eval_now_ms > 0 && eval_now_ms >= m.expires_at_ms {
                    continue;
                }
            } else if h.round_slot > 0
                && !markets.is_empty()
                && let Some((cur_slot, _, _)) = round
            {
                let h_is_unix = h.round_slot >= 1_000_000_000;
                let cur_is_unix = cur_slot >= 1_000_000_000;
                let rolled_over = if h_is_unix == cur_is_unix {
                    h.round_slot < cur_slot
                } else if h_is_unix {
                    let dur = markets
                        .first()
                        .map(|m| m.round_duration_sec)
                        .filter(|&d| d > 0)
                        .unwrap_or(300);
                    (h.round_slot / dur) < cur_slot
                } else {
                    false
                };
                if rolled_over {
                    continue;
                }
            }
            let verdict = if let Some(f) = &predicate {
                self.sandbox.invoke("bk_thesis_death", |lua| {
                    let t = holding_to_lua(lua, h)?;
                    f.call::<Value>((t,))
                })
            } else {
                self.sandbox.invoke("bk.thesis_death_default", |lua| {
                    let bk: mlua::Table = lua.globals().raw_get("bk")?;
                    let f: mlua::Function = bk.raw_get("thesis_death_default")?;
                    let t = holding_to_lua(lua, h)?;
                    f.call::<Value>((t,))
                })
            };
            match verdict {
                // Truthy (true, or any non-false value a predicate returns) =
                // the thesis is dead. `nil`/`false` = alive.
                Ok(v) if v != Value::Nil && v != Value::Boolean(false) => {}
                Ok(_) => continue,
                Err(e) => {
                    self.note_err(e.message(), e.is_poison());
                    continue;
                }
            }
            let token = h.token_id.clone();
            // Supersede the strategy's own rows for this token: a forced
            // death is a TAKER sweep this tick, never a resting maker.
            intents.exits.retain(|x| x.token != token);
            intents.exits.push(Exit {
                token,
                reason: "thesis_death_exit".into(),
                use_maker: false,
                price: None,
            });
        }
    }
}

impl SafeStrategy for LuaStrategy {
    fn name(&self) -> &str {
        &self.name
    }

    fn version(&self) -> &str {
        &self.version
    }

    fn declare_modes(&self) -> Vec<StrategyMode> {
        self.modes.clone()
    }

    fn on_book(&mut self, update: &BookUpdate) {
        // The snapshot update happens host-side even if the callback is
        // absent/refused: `bk.book` must reflect the latest book regardless.
        if let Ok(mut st) = self.state.lock() {
            st.set_now(update.timestamp_ms);
            st.put_book(update.clone(), None);
        }
        if !self.has_on_book {
            return;
        }
        let Some(ref key) = self.on_book_key else {
            return;
        };
        let Ok(f) = self.sandbox.lua().registry_value::<mlua::Function>(key) else {
            return;
        };
        let t0 = self.timing_enabled.then(std::time::Instant::now);
        match self.sandbox.invoke("bk_on_book", |lua| {
            let t = book_to_lua(lua, update, None)?;
            f.call::<()>((t,))
        }) {
            Ok(()) => self.note_ok(),
            Err(e) => self.note_err(e.message(), e.is_poison()),
        }
        if let Some(start) = t0 {
            self.on_book_vm_ns = self
                .on_book_vm_ns
                .saturating_add(start.elapsed().as_nanos() as u64);
            self.on_book_calls = self.on_book_calls.saturating_add(1);
        }
    }

    fn on_eval_books(&mut self, books: &[FreshBook]) {
        // Data form of the freshness gate: overwrite the snapshot with the
        // verdict attached so `bk.book(sym).fresh` is authoritative for THIS
        // evaluation cycle.
        if let Ok(mut st) = self.state.lock() {
            for fb in books {
                st.put_book(fb.book.clone(), Some(fb.fresh));
            }
        }
    }

    fn on_holdings(&mut self, holdings: &[HoldingView]) {
        if let Ok(mut st) = self.state.lock() {
            st.set_holdings_slice(holdings);
        }
    }

    fn on_round(&mut self, round: RoundInfo) {
        if let Ok(mut st) = self.state.lock() {
            // note_round (not a bare set): the #961 round-duration seed rides
            // the same update (slot change wipes it, a wider clock re-seeds).
            st.note_round(round.slot, round.time_left_sec, round.now_ms);
        }
        if !self.has_on_round {
            return;
        }
        let Some(ref key) = self.on_round_key else {
            return;
        };
        let Ok(f) = self.sandbox.lua().registry_value::<mlua::Function>(key) else {
            return;
        };
        match self.sandbox.invoke("bk_on_round", |lua| {
            let t = round_to_lua(lua, &round)?;
            f.call::<()>((t,))
        }) {
            Ok(()) => self.note_ok(),
            Err(e) => self.note_err(e.message(), e.is_poison()),
        }
    }

    fn on_kline(&mut self, kline: &Kline) {
        // Only CLOSED bars are pushed (§6.6); the same map answers `bk.kline`.
        if kline.is_closed
            && let Ok(mut st) = self.state.lock()
        {
            let key = (
                kline.symbol.clone(),
                interval_name(kline.interval).to_string(),
            );
            st.klines.insert(key, kline.clone());
        }
        if !self.has_on_kline {
            return;
        }
        let Some(ref key) = self.on_kline_key else {
            return;
        };
        let Ok(f) = self.sandbox.lua().registry_value::<mlua::Function>(key) else {
            return;
        };
        match self.sandbox.invoke("bk_on_kline", |lua| {
            let t = kline_to_lua(lua, kline)?;
            f.call::<()>((t,))
        }) {
            Ok(()) => self.note_ok(),
            Err(e) => self.note_err(e.message(), e.is_poison()),
        }
    }

    fn evaluate(&mut self, ctx: &RoundContext) -> Intents {
        {
            let mut st = match self.state.lock() {
                Ok(st) => st,
                Err(_) => return Intents::none(),
            };
            // note_round (not a bare set): the #961 round-duration seed rides
            // the same update (slot change wipes it, a wider clock re-seeds).
            st.note_round(ctx.round.slot, ctx.round.time_left_sec, ctx.round.now_ms);
            st.set_markets_arc(Arc::from(ctx.markets.as_slice()));
        }
        let mut intents = self.run_cached_evaluate();
        // Forced thesis-death scan runs AFTER `bk_evaluate` — and also when it
        // errored: a buggy evaluate must not buy a position a way to hold.
        self.force_thesis_death_exits(&mut intents);
        intents
    }

    fn on_params(&mut self, params: &ParamBag) -> bool {
        if let Ok(mut st) = self.state.lock() {
            st.set_params(params.0.clone());
        }
        true
    }

    fn diagnostics(&self) -> Vec<serde_json::Value> {
        let h = self.health.lock().map(|h| h.clone()).unwrap_or_default();
        vec![serde_json::json!({
            "runtime": "lua5.4",
            "poisoned": h.poisoned || self.sandbox.is_poisoned(),
            "calls": h.calls,
            "errors": h.errors,
            "lastError": h.last_error,
            "rejects": h.rejects,
        })]
    }
}

/// Parse the `bk_evaluate` return value into [`Intents`]. The wire is the
/// Keys a returned entry row may carry — everything else is dropped with a
/// warn, the same observability the C ABI's reserved-key seal provides
/// (`foreign.rs` warn+drop; issue 648's micro-drift: the Lua side used to
/// ignore unknown keys in TOTAL silence).
const ENTRY_KEYS: &[&str] = &["token", "price", "reason", "shares", "pair"];
/// Keys a returned exit row may carry.
const EXIT_KEYS: &[&str] = &["token", "reason", "use_maker", "price"];
/// Keys a returned break row may carry.
const BREAK_KEYS: &[&str] = &["token", "broken_price"];

/// Warn once per unknown key on one intent row — the Lua twin of the C ABI's
/// reserved-key warn+drop (same `target: "strategy"` line shape, so an author
/// sees the same diagnostic whichever runtime they ship). The key is still
/// dropped (parse below never reads it); this only makes the drop VISIBLE.
fn warn_unknown_keys(row: &mlua::Table, allowed: &[&str], strategy: &str, token: &str) {
    for pair in row.pairs::<String, mlua::Value>() {
        if let Ok((key, _)) = pair
            && !allowed.contains(&key.as_str())
            && key != "token"
        {
            tracing::warn!(
                target: "strategy",
                strategy = %strategy,
                token = %token,
                key,
                "unknown intent key dropped (the kernel never reads it)"
            );
        }
    }
}

/// §6.5 contract:
fn parse_intents(v: &Value, strategy: &str) -> (Intents, Option<String>) {
    let mut intents = Intents::none();
    let Value::Table(t) = v else {
        return (intents, Some("bk_evaluate must return a table".into()));
    };
    // entries ─ token/price required; reason/shares optional strings;
    // pair (RFC 568) optional { key, leg } — absent ⇒ None（旧行为逐位不变）.
    if let Ok(arr) = t.raw_get::<mlua::Table>("entries") {
        for pair in arr.sequence_values::<mlua::Table>() {
            let Ok(row) = pair else { continue };
            let (Some(token), Some(price)) = (
                row.raw_get::<String>("token").ok(),
                row.raw_get::<String>("price").ok(),
            ) else {
                return (intents, Some("entry missing token/price string".into()));
            };
            let pair_decl = row.raw_get::<mlua::Table>("pair").ok().and_then(|pt| {
                let key = pt.raw_get::<String>("key").ok()?;
                let leg = pt.raw_get::<String>("leg").ok()?;
                Some(EntryPairDecl { key, leg })
            });
            warn_unknown_keys(&row, ENTRY_KEYS, strategy, &token);
            intents.entries.push(Entry {
                token,
                price,
                reason: row.raw_get::<String>("reason").unwrap_or_default(),
                shares: row.raw_get::<String>("shares").ok(),
                pair: pair_decl,
            });
        }
    }
    // exits ─ token required.
    if let Ok(arr) = t.raw_get::<mlua::Table>("exits") {
        for pair in arr.sequence_values::<mlua::Table>() {
            let Ok(row) = pair else { continue };
            let Some(token) = row.raw_get::<String>("token").ok() else {
                return (intents, Some("exit missing token string".into()));
            };
            warn_unknown_keys(&row, EXIT_KEYS, strategy, &token);
            intents.exits.push(Exit {
                token,
                reason: row.raw_get::<String>("reason").unwrap_or_default(),
                // #935: optional advisory — an absent key stays the historic
                // taker sweep (false), a present key carries the strategy's
                // own maker-first suggestion for the kernel to gate.
                use_maker: row.raw_get::<bool>("use_maker").unwrap_or(false),
                // #915: optional maker-TP limit (exact decimal string). An
                // absent key stays the historic price-less row (None) — the
                // kernel keeps pricing every close off the live book.
                price: row.raw_get::<String>("price").ok(),
            });
        }
    }
    // breaks ─ token + broken_price.
    if let Ok(arr) = t.raw_get::<mlua::Table>("breaks") {
        for pair in arr.sequence_values::<mlua::Table>() {
            let Ok(row) = pair else { continue };
            let (Some(token), Some(broken_price)) = (
                row.raw_get::<String>("token").ok(),
                row.raw_get::<String>("broken_price").ok(),
            ) else {
                return (
                    intents,
                    Some("break missing token/broken_price string".into()),
                );
            };
            intents.breaks.push(Break {
                token: token.clone(),
                broken_price,
            });
            warn_unknown_keys(&row, BREAK_KEYS, strategy, &token);
        }
    }
    (intents, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bk_api::AccountView;

    fn strategy(code: &str) -> LuaStrategy {
        LuaStrategy::build("t".into(), "0.1.0".into(), Vec::new(), code).expect("strategy builds")
    }

    /// A two-sided book row for the #961 fixtures (`ts` = the book's stamp,
    /// judged against the round clock the evaluate call pushes).
    fn book_update(symbol: &str, best_bid: &str, ts: i64) -> BookUpdate {
        BookUpdate {
            symbol: symbol.into(),
            asset: "BTC".into(),
            best_bid: Some(best_bid.into()),
            best_ask: Some("0.99".into()),
            mid: None,
            bid_depth: None,
            ask_depth: None,
            obi: None,
            spread: None,
            spread_pct: None,
            timestamp_ms: ts,
            bid_levels: 1,
            ask_levels: 1,
            bid_ladder: vec![],
            ask_ladder: vec![],
        }
    }

    fn holding(token: &str, entry: &str) -> HoldingView {
        HoldingView {
            strategy: "t".into(),
            condition_id: "cond".into(),
            token_id: token.into(),
            direction: "up".into(),
            shares: "10".into(),
            entry_price: entry.into(),
            round_slot: 1,
        }
    }

    fn eval_ctx(now_ms: i64, time_left_sec: i64) -> RoundContext {
        RoundContext {
            round: RoundInfo {
                slot: 1,
                time_left_sec,
                now_ms,
            },
            markets: vec![],
        }
    }

    // ── #961: the forced thesis-death exit ──────────────────────────────────

    /// Acceptance 1 (default-predicate form): a declared `BK_THESIS_DEATH_ENABLE`
    /// plus the stdlib default predicate — the held token's own bid 40% under
    /// entry crosses the shipped 25% reversal band → the SAME evaluate emits
    /// the unconditional taker exit intent tagged `thesis_death_exit`.
    #[test]
    fn thesis_death_default_fires_on_a_book_reversal() {
        let mut s = strategy(
            "BK_THESIS_DEATH_ENABLE = true \
             function bk_evaluate() return {} end",
        );
        s.on_holdings(&[holding("0xup", "0.50")]);
        s.on_eval_books(&[blitzkrieg_strategy_api::FreshBook {
            book: book_update("0xup", "0.30", 2_000),
            fresh: true,
        }]);
        let intents = s.evaluate(&eval_ctx(2_000, 600));
        assert_eq!(intents.exits.len(), 1, "{intents:?}");
        let x = &intents.exits[0];
        assert_eq!(x.token, "0xup");
        assert_eq!(x.reason, "thesis_death_exit");
        assert!(!x.use_maker, "a forced death is a full TAKER close");
        assert_eq!(x.price, None, "the kernel prices it off the live bid");
        assert!(s.health.lock().expect("health").last_error.is_none());
    }

    /// The optional `rejects` map accumulates across calls, skips junk rows
    /// and never produces an intent.
    #[test]
    fn evaluate_rejects_map_accumulates_without_intents() {
        let mut s = strategy(
            "function bk_evaluate() \
               return { entries = {}, rejects = { tl_window = 2, px_band = 1, bad = 'x' } } \
             end",
        );
        let a = s.evaluate(&eval_ctx(2_000, 600));
        let b = s.evaluate(&eval_ctx(3_000, 599));
        assert!(a.entries.is_empty() && b.entries.is_empty());
        let r = s.reject_counts();
        assert_eq!(r.get("tl_window"), Some(&4));
        assert_eq!(r.get("px_band"), Some(&2));
        assert!(!r.contains_key("bad"));
    }

    /// A thesis still alive (an adverse move inside the band) emits nothing.
    #[test]
    fn alive_thesis_emits_no_exit() {
        let mut s = strategy(
            "BK_THESIS_DEATH_ENABLE = true \
             function bk_evaluate() return {} end",
        );
        s.on_holdings(&[holding("0xup", "0.50")]);
        s.on_eval_books(&[blitzkrieg_strategy_api::FreshBook {
            book: book_update("0xup", "0.45", 2_000),
            fresh: true,
        }]);
        let intents = s.evaluate(&eval_ctx(2_000, 600));
        assert!(intents.exits.is_empty(), "{intents:?}");
    }

    /// Condition 1 (论点依赖字段消失): no book at all for the held token —
    /// the thesis has nothing left to stand on, death, same tick.
    #[test]
    fn vanished_book_kills_the_thesis() {
        let mut s = strategy(
            "BK_THESIS_DEATH_ENABLE = true \
             function bk_evaluate() return {} end",
        );
        s.on_holdings(&[holding("0xup", "0.50")]);
        // No on_eval_books push: the token's quoting fields are gone.
        let intents = s.evaluate(&eval_ctx(2_000, 600));
        assert_eq!(intents.exits.len(), 1, "{intents:?}");
        assert_eq!(intents.exits[0].reason, "thesis_death_exit");
    }

    /// Condition 3 (轮次时间加权越界): the death band tightens linearly as
    /// the round drains — an adverse move the FLAT band forgives crosses the
    /// TIGHTENED band late in the round.
    #[test]
    fn time_weighted_band_crosses_where_the_flat_band_forgives() {
        let mut s = strategy(
            "BK_THESIS_DEATH_ENABLE = true \
             function bk_evaluate() return {} end",
        );
        {
            let state = s.state();
            let mut st = state.lock().expect("state");
            st.params
                .insert("thesis_death_reversal_pct_tight".into(), "10".into());
        }
        // Seed the round duration: the first round push sees the full clock.
        s.on_round(RoundInfo {
            slot: 1,
            time_left_sec: 900,
            now_ms: 1_000,
        });
        s.on_holdings(&[holding("0xup", "0.50")]);
        s.on_eval_books(&[blitzkrieg_strategy_api::FreshBook {
            book: book_update("0xup", "0.44", 2_000),
            fresh: true,
        }]);
        // 810s elapsed of 900 → frac 0.9 → band 25 − 15·0.9 = 11.5%.
        // Adverse 12%: inside the flat 25% band, past the tightened one.
        let intents = s.evaluate(&eval_ctx(2_000, 90));
        assert_eq!(intents.exits.len(), 1, "{intents:?}");
        assert_eq!(intents.exits[0].reason, "thesis_death_exit");
    }

    /// The predicate-declaration form: the package defines
    /// `bk_thesis_death(h)` itself and receives the same `bk.holdings()` row
    /// shape; only the positions it declares dead are forced out.
    #[test]
    fn declared_predicate_form_decides_per_holding() {
        let mut s = strategy(
            "function bk_thesis_death(h) return h.token_id == '0xup' and h.entry_price == '0.50' end \
             function bk_evaluate() return {} end",
        );
        s.on_holdings(&[holding("0xup", "0.50"), holding("0xdown", "0.50")]);
        let intents = s.evaluate(&eval_ctx(2_000, 600));
        assert_eq!(intents.exits.len(), 1, "{intents:?}");
        assert_eq!(intents.exits[0].token, "0xup");
        assert_eq!(intents.exits[0].reason, "thesis_death_exit");
    }

    /// The injection SUPERSEDES the strategy's own exit rows for a dead
    /// token: a forced death must not ride a resting maker sell that may
    /// never fill (禁止扛单). Exactly one row leaves, and it is the taker.
    #[test]
    fn thesis_death_supersedes_the_strategy_own_exit_rows() {
        let mut s = strategy(
            "BK_THESIS_DEATH_ENABLE = true \
             function bk_evaluate() \
               return { exits = { { token = '0xup', reason = 'take_profit', use_maker = true } } } \
             end",
        );
        s.on_holdings(&[holding("0xup", "0.50")]);
        s.on_eval_books(&[blitzkrieg_strategy_api::FreshBook {
            book: book_update("0xup", "0.30", 2_000),
            fresh: true,
        }]);
        let intents = s.evaluate(&eval_ctx(2_000, 600));
        assert_eq!(intents.exits.len(), 1, "{intents:?}");
        let x = &intents.exits[0];
        assert_eq!(x.reason, "thesis_death_exit");
        assert!(!x.use_maker, "the maker-first advisory is overridden");
    }

    /// The scan runs even when `bk_evaluate` errored: a buggy strategy must
    /// not lose its way out. The deterministic Lua error is still recorded.
    #[test]
    fn thesis_death_scan_survives_a_buggy_evaluate() {
        let mut s = strategy(
            "BK_THESIS_DEATH_ENABLE = true \
             function bk_evaluate() return nil + 1 end",
        );
        s.on_holdings(&[holding("0xup", "0.50")]);
        s.on_eval_books(&[blitzkrieg_strategy_api::FreshBook {
            book: book_update("0xup", "0.30", 2_000),
            fresh: true,
        }]);
        let intents = s.evaluate(&eval_ctx(2_000, 600));
        assert_eq!(intents.exits.len(), 1, "{intents:?}");
        assert_eq!(intents.exits[0].reason, "thesis_death_exit");
        let h = s.health.lock().expect("health");
        assert!(h.last_error.is_some(), "the evaluate bug is still recorded");
    }

    /// A package that declares NEITHER form has no death conditions: the
    /// scan is a no-op (grandfathered; the CI check reports the gap).
    #[test]
    fn undeclared_thesis_death_is_a_no_op() {
        let mut s = strategy("function bk_evaluate() return {} end");
        s.on_holdings(&[holding("0xup", "0.50")]);
        s.on_eval_books(&[blitzkrieg_strategy_api::FreshBook {
            book: book_update("0xup", "0.30", 2_000),
            fresh: true,
        }]);
        let intents = s.evaluate(&eval_ctx(2_000, 600));
        assert!(intents.exits.is_empty(), "{intents:?}");
    }

    /// A predicate that ERRORS on one row skips only that row — one bad
    /// holding never disables the forced scan for the rest.
    #[test]
    fn predicate_error_skips_only_that_row() {
        let mut s = strategy(
            "function bk_thesis_death(h) \
               if h.token_id == '0xup' then return nil + 1 end \
               return h.token_id == '0xdn' \
             end \
             function bk_evaluate() return {} end",
        );
        s.on_holdings(&[holding("0xup", "0.50"), holding("0xdn", "0.50")]);
        let intents = s.evaluate(&eval_ctx(2_000, 600));
        assert_eq!(intents.exits.len(), 1, "{intents:?}");
        assert_eq!(intents.exits[0].token, "0xdn");
        let h = s.health.lock().expect("health");
        assert!(h.last_error.is_some(), "the predicate bug is recorded");
    }

    /// No holdings → no scan, no calls (the empty-book no-op stays free).
    #[test]
    fn no_holdings_no_scan() {
        let mut s = strategy(
            "BK_THESIS_DEATH_ENABLE = true \
             function bk_evaluate() return {} end",
        );
        let intents = s.evaluate(&eval_ctx(2_000, 600));
        assert!(intents.exits.is_empty());
        assert!(s.health.lock().expect("health").last_error.is_none());
    }

    /// The required entry point is enforced at build; the optional ones are
    /// not.
    #[test]
    fn missing_required_entry_point_refuses() {
        let err = LuaStrategy::build("t".into(), "0.1.0".into(), Vec::new(), "x = 1")
            .expect_err("refused");
        assert!(err.contains("bk_evaluate"), "got: {err}");
    }

    /// A clean evaluate round-trips intents through the §6.5 tables.
    #[test]
    fn evaluate_parses_intent_tables() {
        let mut s = strategy(
            "function bk_evaluate() \
               return { entries = { { token = '0xup', price = '0.55', reason = 'mom', shares = '10' } }, \
                        exits = { { token = '0xdn', reason = 'fade' } }, \
                        breaks = { { token = '0xbr', broken_price = '0.40' } } } \
             end",
        );
        let ctx = RoundContext {
            round: RoundInfo {
                slot: 1,
                time_left_sec: 60,
                now_ms: 1_000,
            },
            markets: vec![],
        };
        let intents = s.evaluate(&ctx);
        assert_eq!(intents.entries.len(), 1);
        assert_eq!(intents.entries[0].token, "0xup");
        assert_eq!(intents.entries[0].price, "0.55");
        assert_eq!(intents.entries[0].shares.as_deref(), Some("10"));
        assert_eq!(intents.exits.len(), 1);
        assert_eq!(intents.breaks.len(), 1);
        let h = s.health.lock().expect("health");
        assert!(h.last_error.is_none());
    }

    /// `on_holdings` pushes THIS strategy's open positions into the sandbox:
    /// `bk.holdings()` answers the pushed rows verbatim (decimal STRINGS),
    /// and a strategy that never receives a push reads an empty table.
    #[test]
    fn on_holdings_feeds_bk_holdings() {
        let mut s = strategy(
            "function bk_evaluate() \
               local h = bk.holdings() \
               if #h == 0 then return { entries = {}, exits = {}, breaks = {} } end \
               return { entries = { { token = h[1].token_id, price = '0.5', \
                                     shares = h[1].shares, reason = h[1].direction } }, \
                        exits = {}, breaks = {} } \
             end",
        );
        // No push yet: the empty-table path.
        let ctx = RoundContext {
            round: RoundInfo {
                slot: 1,
                time_left_sec: 60,
                now_ms: 1_000,
            },
            markets: vec![],
        };
        let intents = s.evaluate(&ctx);
        assert!(intents.entries.is_empty(), "no holdings pushed, no entry");

        // Push one holding; the strategy echoes its wire fields back.
        s.on_holdings(&[HoldingView {
            strategy: "t".into(),
            condition_id: "cond".into(),
            token_id: "0xup".into(),
            direction: "up".into(),
            shares: "3.00".into(),
            entry_price: "0.42".into(),
            round_slot: 7,
        }]);
        let intents = s.evaluate(&ctx);
        assert_eq!(intents.entries.len(), 1);
        assert_eq!(intents.entries[0].token, "0xup");
        assert_eq!(intents.entries[0].shares.as_deref(), Some("3.00"));
        assert_eq!(intents.entries[0].reason, "up");
        let h = s.health.lock().expect("health");
        assert!(h.last_error.is_none());
    }

    /// A buggy evaluate is a deterministic non-poison error; intents are
    /// empty, the host keeps calling.
    #[test]
    fn buggy_evaluate_is_non_poison_error() {
        let mut s = strategy("function bk_evaluate() return nil + 1 end");
        let ctx = RoundContext {
            round: RoundInfo {
                slot: 1,
                time_left_sec: 60,
                now_ms: 1_000,
            },
            markets: vec![],
        };
        let intents = s.evaluate(&ctx);
        assert!(intents.entries.is_empty() && intents.exits.is_empty());
        assert!(!s.is_poisoned(), "a plain Lua error is not poison");
        let h = s.health.lock().expect("health");
        assert!(h.errors == 1 && h.last_error.is_some());
    }

    /// Malformed intent tables are reported, not fatal.
    #[test]
    fn malformed_intents_reported() {
        let mut s =
            strategy("function bk_evaluate() return { entries = { { price = '0.5' } } } end");
        let ctx = RoundContext {
            round: RoundInfo {
                slot: 1,
                time_left_sec: 60,
                now_ms: 1_000,
            },
            markets: vec![],
        };
        let intents = s.evaluate(&ctx);
        assert!(intents.entries.is_empty());
        let h = s.health.lock().expect("health");
        assert!(
            h.last_error
                .as_deref()
                .expect("error recorded")
                .contains("missing token/price"),
            "got: {:?}",
            h.last_error
        );
    }

    /// The account view the host pushes is exactly what `bk.account()` reads.
    #[test]
    fn account_view_flows_to_lua() {
        let s = strategy("function bk_evaluate() return {} end");
        let state = s.state();
        {
            let mut st = state.lock().expect("state");
            st.account = Some(AccountView {
                id: "a".into(),
                name: "n".into(),
                market_type: "prediction".into(),
                balance: Some("10".into()),
                available: None,
                reserved: None,
            });
        }
        // The strategy reads it through the same snapshot.
        let st = state.lock().expect("state");
        assert_eq!(
            st.account.as_ref().expect("present").balance.as_deref(),
            Some("10")
        );
    }

    /// Poison from a runaway callback propagates into health and the one-shot
    /// alert (the core turns it into a single RISK_ALERT).
    #[test]
    fn poison_reaches_health_and_alert() {
        let mut s = strategy("function bk_evaluate() while true do end end");
        let ctx = RoundContext {
            round: RoundInfo {
                slot: 1,
                time_left_sec: 60,
                now_ms: 1_000,
            },
            markets: vec![],
        };
        let intents = s.evaluate(&ctx);
        assert!(intents.entries.is_empty());
        assert!(s.is_poisoned(), "poison flag not set after budget breach");
        let alert = s.take_poison_alert().expect("one alert");
        assert!(
            alert.contains("instruction budget exceeded"),
            "got: {alert}"
        );
        // Exactly once: the alert drains and never refills.
        assert!(s.take_poison_alert().is_none());
        let h = s.health.lock().expect("health");
        assert!(h.poisoned, "poison flag not set in health");
    }

    /// `bk.spot(asset)` returns the latest decimal-string spot price pushed via
    /// `on_spot`, case-insensitively, and `nil` for unseen assets.
    #[test]
    fn bk_spot_returns_latest_price_and_nil_for_unseen() {
        let mut s = strategy(
            "function bk_evaluate()                local btc = bk.spot('btc')                local eth = bk.spot('ETH')                if btc == nil or eth ~= nil then return {} end                return { entries = { { token = '0xup', price = '0.90', reason = btc } } }              end",
        );
        assert!(s.evaluate(&eval_ctx(1_000, 60)).entries.is_empty());
        s.on_spot("BTC", "91234.56", 2_000);
        let intents = s.evaluate(&eval_ctx(2_000, 60));
        assert_eq!(intents.entries.len(), 1);
        assert_eq!(intents.entries[0].reason, "91234.56");
    }

    /// `bk.spot(asset)` returns `nil` and `bk.spot_info(asset).fresh` becomes
    /// `false` once the spot sample ages past `spot_freshness_max_ms`.
    #[test]
    fn bk_spot_returns_nil_when_stale_beyond_freshness_budget() {
        let mut s = strategy(
            "function bk_evaluate()                local px = bk.spot('BTC')                local info = bk.spot_info('BTC')                if px ~= nil then                  return { entries = { { token = '0xup', price = '0.90', reason = 'fresh:' .. px } } }                end                if info ~= nil and info.fresh == false then                  return { entries = { { token = '0xup', price = '0.90', reason = 'stale:' .. info.price } } }                end                return {}              end",
        );
        s.set_spot_freshness_max_ms(Some(10_000));
        s.on_spot("BTC", "91000.00", 1_000);
        let fresh_intents = s.evaluate(&eval_ctx(5_000, 60));
        assert_eq!(fresh_intents.entries[0].reason, "fresh:91000.00");
        let stale_intents = s.evaluate(&eval_ctx(15_000, 50));
        assert_eq!(stale_intents.entries[0].reason, "stale:91000.00");
    }

    /// Regression: after `bk.round()` rolls to the next round (`time_left_sec`
    /// resets to 298s), a holding from an expired previous round must NEVER be
    /// passed to `bk_thesis_death` — otherwise a winning position awaiting
    /// settlement triggers a post-expiry `thesis_death_exit`.
    #[test]
    fn force_thesis_death_exits_skips_expired_and_rolled_over_holdings() {
        let mut s = strategy(
            "function bk_evaluate() return {} end\n\
             function bk_thesis_death(h)\n\
               local r = bk.round()\n\
               return r ~= nil and r.time_left_sec >= 25\n\
             end",
        );
        s.on_holdings(&[HoldingView {
            strategy: "early_impulse_5m_taker".into(),
            condition_id: "cond-old".into(),
            token_id: "tok-old-dn".into(),
            direction: "down".into(),
            shares: "5".into(),
            entry_price: "0.80".into(),
            round_slot: 1_798_131_600,
        }]);
        // Case 1: old market is still in `markets`, but `now_ms >= expires_at_ms`
        // while `round` has rolled over to the next 5m slot (`time_left_sec = 298`).
        let ctx_expired_market = RoundContext {
            round: RoundInfo {
                slot: 1_798_131_900,
                time_left_sec: 298,
                now_ms: 1_798_131_901_318,
            },
            markets: vec![blitzkrieg_strategy_api::MarketInfo {
                asset: "BTC".into(),
                condition_id: "cond-old".into(),
                up_token: "tok-old-up".into(),
                down_token: "tok-old-dn".into(),
                expires_at_ms: 1_798_131_900_000,
                slot: 1_798_131_600,
                round_duration_sec: 300,
                neg_risk: false,
                venue: "polymarket".into(),
            }],
        };
        let intents = s.evaluate(&ctx_expired_market);
        assert!(
            intents.exits.is_empty(),
            "expired holding must never trigger thesis_death_exit after round rollover: {:?}",
            intents.exits
        );

        // Case 2: old market already rolled out of `markets`, replaced by the new slot's market.
        let ctx_rolled_markets = RoundContext {
            round: RoundInfo {
                slot: 1_798_131_900,
                time_left_sec: 298,
                now_ms: 1_798_131_901_318,
            },
            markets: vec![blitzkrieg_strategy_api::MarketInfo {
                asset: "BTC".into(),
                condition_id: "cond-new".into(),
                up_token: "tok-new-up".into(),
                down_token: "tok-new-dn".into(),
                expires_at_ms: 1_798_132_200_000,
                slot: 1_798_131_900,
                round_duration_sec: 300,
                neg_risk: false,
                venue: "polymarket".into(),
            }],
        };
        let intents2 = s.evaluate(&ctx_rolled_markets);
        assert!(
            intents2.exits.is_empty(),
            "rolled-over holding from earlier slot must not trigger thesis_death_exit: {:?}",
            intents2.exits
        );
    }

    #[test]
    fn noop_callback_detection_skips_empty_callbacks_and_keeps_nonempty() {
        let empty_one_line = LuaStrategy::build(
            "noop_one_line".into(),
            "0.1.0".into(),
            vec![],
            "function bk_on_book(_u) end\nfunction bk_evaluate() return {} end",
        )
        .expect("build");
        assert!(!empty_one_line.has_on_book());

        let empty_multiline = LuaStrategy::build(
            "noop_multiline".into(),
            "0.1.0".into(),
            vec![],
            "function bk_on_book(_u)\n  -- intentionally empty\nend\nfunction bk_evaluate() return {} end",
        )
        .expect("build");
        assert!(!empty_multiline.has_on_book());

        let non_empty = LuaStrategy::build(
            "nonempty_cb".into(),
            "0.1.0".into(),
            vec![],
            "local n = 0\nfunction bk_on_book(_u)\n  n = n + 1\nend\nfunction bk_evaluate() return {} end",
        )
        .expect("build");
        assert!(non_empty.has_on_book());
    }

    #[test]
    fn bytecode_cache_hit_preserves_behavior_and_line_numbers() {
        let code = "function bk_on_book(_u) end\nfunction bk_evaluate()\n  return { entries = { { token = 't1', price = '0.55', reason = 'ok' } } }\nend";
        let mut s1 = LuaStrategy::build(
            "cache_test_strat_unique".into(),
            "0.1.0".into(),
            vec![],
            code,
        )
        .expect("build");
        assert!(crate::sandbox::bytecode_cache_contains(
            "cache_test_strat_unique",
            code
        ));
        assert!(!s1.has_on_book());

        // Second build hits the process-wide cache deterministically even under
        // parallel test execution.
        let mut s2 = LuaStrategy::build(
            "cache_test_strat_unique".into(),
            "0.1.0".into(),
            vec![],
            code,
        )
        .expect("build");
        assert!(crate::sandbox::bytecode_cache_contains(
            "cache_test_strat_unique",
            code
        ));
        assert!(
            !s2.has_on_book(),
            "cached bytecode must preserve line info for noop detection"
        );

        let ctx = RoundContext {
            round: RoundInfo {
                slot: 1,
                time_left_sec: 120,
                now_ms: 1000,
            },
            markets: vec![],
        };
        let i1 = s1.evaluate(&ctx);
        let i2 = s2.evaluate(&ctx);
        assert_eq!(i1.entries.len(), 1);
        assert_eq!(i1.entries.len(), i2.entries.len());
        assert_eq!(i1.entries[0].token, i2.entries[0].token);
        assert_eq!(i1.entries[0].price, i2.entries[0].price);
        assert_eq!(i1.entries[0].reason, i2.entries[0].reason);
    }

    #[test]
    fn evaluate_batch_matches_tick_by_tick_evaluate_shared() {
        let code = "local seq = 0\nfunction bk_evaluate()\n  seq = seq + 1\n  local r = bk.round()\n  if seq == 2 then\n    return { entries = { { token = 'tok_a', price = '0.62', reason = 'r' .. tostring(r.slot) } } }\n  end\n  return {}\nend";
        let mut s_shared =
            LuaStrategy::build("batch_parity_test".into(), "0.1.0".into(), vec![], code)
                .expect("build");
        let mut s_batch =
            LuaStrategy::build("batch_parity_test".into(), "0.1.0".into(), vec![], code)
                .expect("build");
        let markets: Arc<[blitzkrieg_strategy_api::MarketInfo]> = Arc::from([]);
        let book_a = Arc::new(BookUpdate {
            symbol: "tok_a".into(),
            asset: "BTC".into(),
            best_bid: Some("0.60".into()),
            best_ask: Some("0.62".into()),
            mid: Some("0.61".into()),
            timestamp_ms: 1000,
            ..Default::default()
        });
        let ticks = vec![
            SharedBatchTick {
                round: RoundInfo {
                    slot: 10,
                    time_left_sec: 200,
                    now_ms: 1000,
                },
                markets: Arc::clone(&markets),
                books: vec![(Arc::clone(&book_a), true)],
                holdings: vec![],
                unified: None,
                pairs: None,
                params_update: None,
            },
            SharedBatchTick {
                round: RoundInfo {
                    slot: 10,
                    time_left_sec: 199,
                    now_ms: 2000,
                },
                markets: Arc::clone(&markets),
                books: vec![(Arc::clone(&book_a), true)],
                holdings: vec![],
                unified: None,
                pairs: None,
                params_update: None,
            },
            SharedBatchTick {
                round: RoundInfo {
                    slot: 11,
                    time_left_sec: 299,
                    now_ms: 3000,
                },
                markets: Arc::clone(&markets),
                books: vec![(Arc::clone(&book_a), true)],
                holdings: vec![],
                unified: None,
                pairs: None,
                params_update: None,
            },
        ];

        let batch_out = s_batch.evaluate_batch(&ticks);
        assert_eq!(batch_out.len(), ticks.len());
        for (tick, got_batch) in ticks.iter().zip(batch_out.iter()) {
            let got_shared = s_shared.evaluate_shared(
                tick.round,
                Arc::clone(&tick.markets),
                &tick.books,
                &tick.holdings,
                None,
                tick.unified.clone(),
                tick.pairs.clone(),
                tick.params_update.clone(),
            );
            assert_eq!(got_batch.entries.len(), got_shared.entries.len());
            assert_eq!(got_batch.exits.len(), got_shared.exits.len());
            assert_eq!(got_batch.breaks.len(), got_shared.breaks.len());
            for (a, b) in got_batch.entries.iter().zip(got_shared.entries.iter()) {
                assert_eq!(a.token, b.token);
                assert_eq!(a.price, b.price);
                assert_eq!(a.reason, b.reason);
            }
        }
    }

    /// `bk.features(asset)` returns a read-only feature table case-insensitively,
    /// `nil` for unseen assets, refuses writes loudly, and reflects updates.
    #[test]
    fn bk_features_reads_readonly_and_updates_on_version_bump() {
        let mut s = strategy(
            "function bk_evaluate()\n\
               local missing = bk.features('SOL')\n\
               if missing ~= nil then return {} end\n\
               local f = bk.features('btc')\n\
               if f == nil then return {} end\n\
               local ok = pcall(function() f.atr_1m_bps = 999 end)\n\
               if ok then return {} end\n\
               if f.bar_count_1m >= 5 and f.iv_valid and f.book_mispricing_bps > 100 then\n\
                 return { entries = { { token = '0xup', price = '0.55', reason = 'feat:' .. tostring(f.bar_count_1m) } } }\n\
               end\n\
               return {}\n\
             end",
        );
        // Unseen initially.
        assert!(s.evaluate(&eval_ctx(1_000, 120)).entries.is_empty());

        let mut map = HashMap::new();
        map.insert(
            "BTC".to_string(),
            MarketFeatureView {
                bar_count_1m: 6,
                atr_1m_bps: 12.5,
                iv_valid: true,
                book_mispricing_bps: 250.0,
                ts_ms: 2_000,
                ..Default::default()
            },
        );
        s.on_features(&map);
        let intents = s.evaluate(&eval_ctx(2_000, 120));
        assert_eq!(intents.entries.len(), 1);
        assert_eq!(intents.entries[0].reason, "feat:6");

        // Update version: book_mispricing_bps drops below threshold -> no entry.
        map.get_mut("BTC").unwrap().book_mispricing_bps = 20.0;
        s.on_features(&map);
        assert!(s.evaluate(&eval_ctx(3_000, 119)).entries.is_empty());
    }
}
