//! Free helper functions, small state records and tuning constants that
//! belong to the service kernel's order/placement/extension machinery,
//! moved verbatim from `service.rs` (pure code motion, no logic edits).
//! Visible to the service module only; `service.rs` re-exports the ones the
//! child test files reach with `pub use helpers::*;`.

use super::Core;
use crate::schema::Event;
use rust_decimal::Decimal;
use std::collections::HashMap;
use tokio::sync::mpsc;

/// The narrowed surface handed to an extension when it is enabled. It carries
/// only an event sink clone and a snapshot of strategy names — deliberately NOT
/// the signer, venue client, UDS socket, order manager or any internal state.
pub(super) struct CoreExtensionContext {
    pub(super) tx: Option<mpsc::UnboundedSender<Event>>,
    pub(super) strategies: Vec<String>,
}

impl crate::extension::ExtensionContext for CoreExtensionContext {
    fn emit(&self, event: Event) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(event);
        }
    }
    fn strategy_names(&self) -> Vec<String> {
        self.strategies.clone()
    }
    fn log(&self, message: &str) {
        tracing::info!(target: "extension", "{message}");
    }
}

/// Mode-isolated `account_settings` key for persisted quant runtime state
/// (`peak_equity`, `lifecycle_graveyard`, `fair_value_calibration`,
/// `realized_slippage`, `maker_markout`).
///
/// Keeping LIVE on dedicated `*.live` keys guarantees a prior DRY-run session
/// (e.g. `$1,000+` simulated bankroll, DRY probation/graveyard entries, or DRY
/// simulated friction/calibration) can NEVER poison a real LIVE wallet, while
/// DRY retains the existing unsuffixed keys for full backwards compatibility.
pub(crate) fn mode_scoped_setting_key(base: &str, mode: crate::model::Mode) -> String {
    match mode {
        crate::model::Mode::Live => format!("{base}.live"),
        crate::model::Mode::Dry | crate::model::Mode::ReadOnly => base.to_string(),
    }
}

/// Mode-isolated `account_settings` key for persisted drawdown high-water equity.
pub(crate) fn peak_equity_setting_key(mode: crate::model::Mode) -> &'static str {
    match mode {
        crate::model::Mode::Live => "quant.peak_equity_usd.live",
        crate::model::Mode::Dry | crate::model::Mode::ReadOnly => "quant.peak_equity_usd",
    }
}

/// Decimal → JSON number for the diagnostics payloads, matching the `crate::decimal`
/// wire convention (Node sees a plain number, not a string).
pub(super) fn dec_json(d: Decimal) -> serde_json::Value {
    use rust_decimal::prelude::ToPrimitive;
    serde_json::Value::from(d.to_f64().unwrap_or_default())
}

/// Feed/decision counters for P4 observability.
#[derive(Debug, Default, Clone)]
pub(super) struct CoreStats {
    pub(super) books: u64,
    pub(super) tops: u64,
    pub(super) spots: u64,
    pub(super) rounds: u64,
    /// #377 (治 #2): archive verdict events replayed into the core — the
    /// count of on-chain resolutions that came from the stream instead of
    /// the dry ladder.
    pub(super) resolutions: u64,
    /// #388: wallet-level cash rows credited from the stream (MAKER_REBATE /
    /// REWARD ledger rows), and the exact USD total each kind paid. The row
    /// count and the totals travel together so a report can reconcile the
    /// credit against the ledger it built.
    pub(super) cashflow_rebates: u64,
    pub(super) cashflow_rewards: u64,
    pub(super) cashflow_rebates_usd: Decimal,
    pub(super) cashflow_rewards_usd: Decimal,
    /// Modeled maker rebate credited on MAKER fills (`model_maker_rebate`;
    /// almach REPORT §5 失真点 5). Separate from `cashflow_rebates_usd` — that
    /// counts the corpus's REAL MAKER_REBATE rows, this counts the fill-level
    /// pool-share approximation — so a report can show both without either
    /// implying the other.
    pub(super) modeled_maker_rebate_usd: Decimal,
    /// #427: confirmed cross-venue mapping rows replayed from the stream —
    /// the corpus-completeness anchor for the cross-venue strategies (a
    /// corpus that lost its `unified` rows reports zero instead of replaying
    /// "successfully" blind).
    pub(super) unified_mappings: u64,
    pub(super) evaluations: u64,
    /// Cycles that actually called the strategies' `evaluate` (Lua). Equals
    /// `evaluations` on the every-tick path; the event-driven live path and
    /// the replay fast path skip quiet cycles. Host diagnostic only.
    pub(super) lua_evaluations: u64,
    pub(super) signals: u64,
    pub(super) place_rejected: u64,
    /// Entries rejected by a configured per-strategy cap (P-1.1).
    pub(super) strategy_limit_rejected: u64,
    /// Orders the LIVE venue refused (place path), session-scoped.
    pub(super) venue_rejected: u64,
    /// #406: entry intents refused fail-closed for a non-positive price
    /// (a prediction market has no legal quote <= 0; the ticket's sizing,
    /// policy and physics paths all divide by the price). Session-scoped.
    pub(super) illegal_price_rejected: u64,
    /// Per-account signal and rejection counters so multi-account panels can
    /// slice decisions by account without mixing sibling venues.
    pub(super) by_account: std::collections::BTreeMap<String, AccountCoreStats>,
    /// Read-only entry admission & execution funnel counters.
    pub(super) funnel: AdmissionFunnelStats,
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

/// Read-only entry admission and resting-maker lifecycle counters inside [`CoreStats`].
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AdmissionFunnelStats {
    pub(super) entry_attempts: u64,
    pub(super) rejected_stage1_preflight: u64,
    pub(super) rejected_stage2_account_venue: u64,
    pub(super) rejected_stage3_risk_route: u64,
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub(super) rejected_stage3_alpha_route: u64,
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub(super) rejected_stage3_risk_engine: u64,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub(super) alpha_reject_by_code: std::collections::BTreeMap<String, u64>,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub(super) risk_reject_by_code: std::collections::BTreeMap<String, u64>,
    pub(super) rejected_stage4_liquidity: u64,
    pub(super) rejected_stage5_submit: u64,
    pub(super) entry_replayed: u64,
    pub(super) entry_submitted_rejected: u64,
    pub(super) entry_admitted: u64,
    pub(super) entry_maker_fills: u64,
    pub(super) entry_taker_fills: u64,
    pub(super) maker_cancel_stale_ttl: u64,
    pub(super) maker_cancel_adverse_drift: u64,
    pub(super) maker_cancel_quote_fade: u64,
    #[serde(skip)]
    pub(super) funnel_summary_ticks: u64,
}

impl AdmissionFunnelStats {
    pub(super) fn record_stage3_rejection(
        &mut self,
        origin: crate::engine_split::EngineOrigin,
        code: String,
    ) {
        self.rejected_stage3_risk_route += 1;
        match origin {
            crate::engine_split::EngineOrigin::AlphaEngine => {
                self.rejected_stage3_alpha_route += 1;
                *self.alpha_reject_by_code.entry(code).or_insert(0) += 1;
            }
            crate::engine_split::EngineOrigin::RiskEngine => {
                self.rejected_stage3_risk_engine += 1;
                *self.risk_reject_by_code.entry(code).or_insert(0) += 1;
            }
        }
    }
}

/// Per-account decision & rejection counters inside [`CoreStats`].
#[derive(Debug, Default, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AccountCoreStats {
    pub(super) signals: u64,
    pub(super) place_rejected: u64,
    pub(super) strategy_limit_rejected: u64,
    pub(super) venue_rejected: u64,
    pub(super) illegal_price_rejected: u64,
}

impl CoreStats {
    pub(super) fn note_signal(&mut self, account_id: impl AsRef<str>) {
        self.signals += 1;
        self.by_account
            .entry(account_id.as_ref().to_string())
            .or_default()
            .signals += 1;
    }

    pub(super) fn note_place_rejected(&mut self, account_id: impl AsRef<str>) {
        self.place_rejected += 1;
        self.by_account
            .entry(account_id.as_ref().to_string())
            .or_default()
            .place_rejected += 1;
    }

    pub(super) fn note_illegal_price_rejected(&mut self, account_id: impl AsRef<str>) {
        self.place_rejected += 1;
        self.illegal_price_rejected += 1;
        let acc = self
            .by_account
            .entry(account_id.as_ref().to_string())
            .or_default();
        acc.place_rejected += 1;
        acc.illegal_price_rejected += 1;
    }

    pub(super) fn note_strategy_limit_rejected(&mut self, account_id: impl AsRef<str>) {
        self.strategy_limit_rejected += 1;
        self.by_account
            .entry(account_id.as_ref().to_string())
            .or_default()
            .strategy_limit_rejected += 1;
    }

    pub(super) fn note_venue_rejected(&mut self, account_id: impl AsRef<str>) {
        self.venue_rejected += 1;
        self.by_account
            .entry(account_id.as_ref().to_string())
            .or_default()
            .venue_rejected += 1;
    }
}

/// Backoff bookkeeping for one placement intent. Backoff is exponential from
/// [`REJECT_BACKOFF_BASE_MS`], capped at [`REJECT_BACKOFF_MAX_MS`]; after
/// [`MAX_PLACE_ATTEMPTS`] consecutive venue refusals the intent is no longer
/// retried at all, and if the refusals are consecutive engine-wide the trading
/// freeze trips (see `note_venue_rejection`).
#[derive(Debug, Default, Clone)]
pub(super) struct RejectCooldown {
    pub(super) attempts: u32,
    pub(super) next_ok_ms: i64,
    pub(super) last_error: String,
    /// The "abandoned after N rejections" alert for this intent was emitted.
    pub(super) alerted: bool,
}

/// Base spacing between retries of a venue-rejected intent.
pub(super) const REJECT_BACKOFF_BASE_MS: i64 = 2_000;
/// Retry spacing ceiling.
pub(super) const REJECT_BACKOFF_MAX_MS: i64 = 30_000;
/// Attempts of ONE intent after which it stops being retried until a
/// successful placement or a restart clears the cooldown. A closing intent is
/// exempt from the cap (its backoff still applies): the position it closes is
/// unhedged exposure, and walking away leaves naked residual on the venue —
/// the "position never closes" failure class.
pub(super) const MAX_PLACE_ATTEMPTS: u32 = 8;
/// Consecutive venue refusals that freeze trading (kill switch).
pub(super) const FREEZE_ON_REJECTS: u32 = 5;
/// Consecutive failed reconciliation sweeps that freeze trading (E31-b): a
/// blind sweep is the failure mode that lets ghosts and orphans accumulate.
pub(super) const SWEEP_FAILURE_FREEZE: u32 = 3;
/// 冻结自愈防抖：an AUTO-frozen account is lifted only after THIS long, on
/// every path (`auto_lift_if_venue_healthy`, #867) — a successful reconcile
/// sweep or a venue ack. The flash outage that caused the freeze has to stay
/// quiet for ten minutes before the kernel trusts it again (真线 2026-10-28:
/// 断网恢复后 sweep 曾长期无处落地，冻结白挂数小时). Closes keep flowing
/// during the window; new entries do not.
pub(super) const FREEZE_AUTO_LIFT_MIN_MS: i64 = 600_000;
/// A benign close-intent rejection (Insufficient position) backoff-retried
/// THIS many times in a row (≈15–20 min under the exponential curve) before
/// the kernel shouts once: the venue's book and ours have diverged on one
/// position, and only a reconcile sweep (or a human) can close the gap.
pub(super) const BENIGN_CLOSE_DIVERGENCE_ATTEMPTS: u32 = 40;

/// #462: how long a place-timeout order may sit pending with no venue evidence
/// (no id bound, no fold, nothing) before the reconciliation sweep retires it
/// and releases the reservation. Clears the bridge's 5 s sweep cadence plus a
/// slow POST's place timeout, so a merely-slow placement is never raced.
pub(super) const PLACE_TIMEOUT_VERDICT_MS: i64 = 30_000;
/// A passing accounting audit is written to the audit log this often, so the log
/// proves the check RAN and not merely that it never failed (issue #189).
pub(super) const AUDIT_HEARTBEAT_MS: i64 = 600_000;

/// A placement intent that CLOSES exposure (an automated exit, a strategy
/// close, a flatten or a residual backstop) rather than opening one.
///
/// The predicate itself lives in [`crate::risk`]: the risk gate has to grant a
/// closing intent the same exemption the retry policy does, and two copies of
/// "what counts as closing" is how the escape hatch gets locked again (P0 #174).
pub(super) fn is_close_intent(internal_key: &str) -> bool {
    crate::risk::is_close_intent(internal_key)
}

/// The internal key of an automated exit job for one open position.
///
/// 账户↔venue 解耦: the key carries the position's ACCOUNT segment so two
/// accounts' exit ladders on the SAME token never collide in the
/// place-cooldown/dedup map (a default leg's close backoff must never pause
/// paper's). An empty `suffix` (the residual backstop) keeps the trailing
/// colon off; a `default` position's key gains no account segment at all —
/// the historical single-book spelling is byte-identical, which the replay
/// baseline compares.
pub(super) fn exit_intent_key(
    prefix: &str,
    pos: &crate::position::OpenPosition,
    suffix: &str,
) -> String {
    let account = pos.account_id.as_str();
    if account == crate::account::default_account_id().as_str() {
        if suffix.is_empty() {
            format!("{prefix}:{}", pos.token_id)
        } else {
            format!("{prefix}:{}:{suffix}", pos.token_id)
        }
    } else if suffix.is_empty() {
        format!("{prefix}:{}:{account}", pos.token_id)
    } else {
        format!("{prefix}:{}:{suffix}:{account}", pos.token_id)
    }
}

/// Short retry spacing for close intents that missed a moving book (FAK/FOK
/// no-match): a protective exit on a 5m/15m binary market must never sleep for
/// 30s while the position collapses toward zero.
pub(super) const CLOSE_BOOK_MISS_BACKOFF_MS: i64 = 500;
pub(super) const CLOSE_BOOK_MISS_BACKOFF_MAX_MS: i64 = 1_000;

pub(super) fn reject_backoff_ms(attempts: u32) -> i64 {
    // 2s, 4s, 8s, 16s, 30s, 30s… — quick escape for a transient refusal,
    // bounded patience for a persistent one.
    let ms = REJECT_BACKOFF_BASE_MS.saturating_mul(1 << (attempts.saturating_sub(1)).min(4));
    ms.min(REJECT_BACKOFF_MAX_MS)
}

pub(super) fn close_book_miss_backoff_ms(attempts: u32) -> i64 {
    let ms = CLOSE_BOOK_MISS_BACKOFF_MS.saturating_mul(if attempts <= 1 { 1 } else { 2 });
    ms.min(CLOSE_BOOK_MISS_BACKOFF_MAX_MS)
}

/// 冻结自愈（2026-10-28 真线事故）：did the venue say the position we tried
/// to close is ALREADY GONE? The canonical text is polymarket CLOB's
/// "Insufficient position for limit sell order" — the honest refusal an exit
/// POST draws when the timed-out sell actually FILLED. Matched lowercase on
/// the stable stem, so wording drift around it is tolerated.
pub(super) fn is_position_already_gone(rejection_message: &str) -> bool {
    rejection_message
        .to_lowercase()
        .contains("insufficient position")
}

/// How long a resting `maker_then_taker` order waits before the taker leg
/// replaces it — or `None` when it must NEVER escalate.
///
/// Three-valued on purpose, and the third value is why this is a function:
/// `0` means "use the configured default" (the long-standing meaning, kept for
/// every caller that passes nothing), a positive value is the clock itself, and
/// a NEGATIVE value is the operator's off switch — `--entry-maker-timeout-ms -1`
/// makes the entry a pure maker that rests until it fills or its round ends.
///
/// Without the negative branch there was no way to run a maker-only entry: `0`
/// fell back to the default and any large positive value merely postponed the
/// escalation past the round, which is the worst of both (the clock still fires
/// on a stale, one-sided book — see the `marketable_walk` guard below).
pub(super) fn escalation_delay_ms(explicit_ms: i64, default_ms: i64) -> Option<i64> {
    let delay = if explicit_ms == 0 {
        default_ms
    } else {
        explicit_ms
    };
    (delay > 0).then_some(delay)
}

/// Session-scoped per-strategy aggregates (P-1.1 accounting), keyed
/// (strategy, account) since PR H — see `strategy_acc_key`.
#[derive(Debug, Default, Clone)]
pub(super) struct StrategyAccounting {
    pub(super) placed: u64,
    pub(super) rejected: u64,
    pub(super) limit_rejected: u64,
    /// E9-c: rejection-cause buckets for this strategy. The cause label is the
    /// machine-parseable part (see `classify_rejection`), so an operator can
    /// see WHY entries bounced without grep-ing logs. Only counted buckets are
    /// serialized (empty map → absent from the row).
    pub(super) rejection_causes: std::collections::BTreeMap<String, u64>,
    pub(super) closed_trades: u64,
    pub(super) wins: u64,
    pub(super) losses: u64,
    pub(super) fees_usd: Decimal,
    pub(super) net_pnl_usd: Decimal,
    /// Net PnL aggregated per unique market condition (or unique trade id when
    /// `condition_id` is empty) so partial `merge` micro-fills collapse into
    /// one true round outcome rather than inflating per-leg win counts.
    pub(super) round_net_pnl: std::collections::HashMap<String, Decimal>,
}

impl StrategyAccounting {
    /// Accumulate one closed leg into its round-level net PnL bucket.
    pub(super) fn record_round_pnl(
        &mut self,
        condition_id: &str,
        trade_id: &str,
        net_pnl_usd: Decimal,
    ) {
        let key = if !condition_id.is_empty() {
            condition_id.to_string()
        } else if !trade_id.is_empty() {
            format!("trade:{trade_id}")
        } else {
            format!("leg:{}", self.closed_trades)
        };
        *self.round_net_pnl.entry(key).or_insert(Decimal::ZERO) += net_pnl_usd;
    }

    /// True round-level `(round_trades, round_wins, round_losses, round_flat, round_win_rate)`
    /// computed through the single `metrics::Outcome` / `metrics::Tally` contract.
    pub(super) fn round_tally(&self) -> (u64, u64, u64, u64, f64) {
        let mut wins = 0u64;
        let mut losses = 0u64;
        let mut flat = 0u64;
        for net in self.round_net_pnl.values() {
            match crate::metrics::Outcome::of_net(*net) {
                crate::metrics::Outcome::Win => wins += 1,
                crate::metrics::Outcome::Loss => losses += 1,
                crate::metrics::Outcome::Flat => flat += 1,
            }
        }
        let total = wins + losses + flat;
        let win_rate = crate::metrics::Tally::win_rate_of(wins, losses).unwrap_or(0.0);
        (total, wins, losses, flat, win_rate)
    }
}

/// The `strategy_accounting` map key for one (strategy, account) scope. The
/// `\u{1}` separator cannot appear in a strategy name (manifest names are
/// identifier-like), so the pair is unambiguous; the default account keeps
/// the same shape as every other account — `strategy_stats` folds the
/// account dimension out for single-name reads, so no legacy spelling is
/// preserved anywhere.
pub(super) fn strategy_acc_key(strategy: &str, account: &str) -> String {
    format!("{strategy}\u{1}{account}")
}

/// The ONE cross-venue arbitrage strategy's package name. Single-instance by
/// contract: the ACCOUNT_ARB_* env rows carry exactly one arb leg config,
/// so the arb totals on the stats rows ARE the arb unit's totals.
/// ponytail: 平台化多套利实例留待真有第二个实例再谈。
pub(crate) const ARB_STRATEGY: &str = "cross_venue_arb";

/// RFC-645 M2 deprecation warn, ONE-shot per process: the stats row's arb
/// surface rode the NAME branch (an exact `ARB_STRATEGY` match) instead of an
/// accepted `consumes_pair_book_stats` declaration. The name branch is kept
/// for exactly one release cycle (决议⑤) and removed in M3 — this log line is
/// the operator's pointer to the migration before that happens. Not per-tick
/// noise: `strategy_stats` is a read path, and the once-cell collapses every
/// later hit to nothing.
pub(super) fn arb_name_branch_warn_once(strategy: &str) {
    static WARNED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    if WARNED.get().is_none() {
        // get_or_init runs the closure at most once even under races; the
        // warn rides inside it so a lost race prints nothing either.
        WARNED.get_or_init(|| {
            tracing::warn!(
                strategy = strategy,
                "strategy.stats arb* fields served via the DEPRECATED name branch \
                 (exact ARB_STRATEGY match) — declare consumes_pair_book_stats (trait \
                 default method) instead; the name branch is removed next release cycle (RFC-645 M3)"
            );
        });
    }
}

/// #1165 (L6 契约)：the declared-but-NOT-accepted warn, rate-limited to the
/// verdict — one line per (ACCOUNT, strategy) per DISTINCT reason CHANGE.
/// `strategy_stats` is a read path re-built every cycle (and from several
/// readouts per cycle); the same missing-leg verdict must not re-print per
/// cycle (live: 4+ WARN lines per cycle). The memo keeps the LAST warned
/// reason per (account, strategy) cell: a repeat of the current verdict is
/// silence, a CHANGED verdict prints once (the operator is told on first
/// sight and on every actual flip — #1164 acceptance: 首次 + 状态变化各一条).
///
/// #189: the ACCOUNT dimension is real, not decoration — one package name
/// runs as independent per-account scopes (own Lua state, own book, own
/// account), so two accounts can hold different verdicts for the same
/// strategy at the same time. A name-only memo let account A's warned reason
/// suppress account B's DIFFERENT verdict (or its first-sight line entirely)
/// — the operator then read "only account A is unhappy". The pair
/// `(AccountId, strategy)` preserves the same-account dedup byte-for-byte:
/// one account repeating its own verdict still prints once.
pub(super) fn arb_declared_unaccepted_warn_on_change(
    account: &crate::account::AccountId,
    strategy: &str,
    reason: &str,
) {
    type Memo = std::sync::Mutex<std::collections::HashMap<(String, String), String>>;
    static LAST: std::sync::OnceLock<Memo> = std::sync::OnceLock::new();
    let map = LAST.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    if let Ok(mut m) = map.lock() {
        let key = (account.as_str().to_string(), strategy.to_string());
        let fresh = m.get(&key).map(|r| r != reason).unwrap_or(true);
        if fresh {
            tracing::warn!(
                account = account.as_str(),
                strategy = strategy,
                reason = reason,
                "consumes_pair_book_stats declared but NOT accepted — the arb* face \
                 rides the deprecated name branch (ARB_STRATEGY match) or is omitted \
                 entirely; a pair consumer must also declare atomic_batch and hold at \
                 least one live PairBook entry"
            );
            m.insert(key, reason.to_string());
        }
    }
}

/// RFC #541 挂钩 B (c)：one declared-atomic strategy's cycle leg, captured by
/// value so the judges can read `&self` while the wholesale rejection mutates
/// the token list (the borrow split `arb_precheck_filter` lives inside).
#[derive(Clone)]
pub(super) struct CycleLeg {
    pub(super) internal_key: String,
    pub(super) token: String,
    pub(super) account: String,
    pub(super) notional: Decimal,
}

/// RFC #541 挂钩 B (c)：one declared-atomic strategy's cycle legs grouped by
/// the account each spends — `(account_id, [(internal_key, notional)])`,
/// request order preserved within an account, sorted by account id so the
/// pot sweep is deterministic. The per-account pot dimension reads exactly
/// these shares: under the v2 dual-leg stamp a pair may span two accounts,
/// and each leg's notional is judged against the pot of the account it
/// spends (no pot is charged for legs it does not own).
pub(super) fn per_account_shares(legs: &[CycleLeg]) -> Vec<(&str, Vec<(String, Decimal)>)> {
    let mut order: Vec<&str> = Vec::new();
    let mut groups: HashMap<&str, Vec<(String, Decimal)>> = HashMap::new();
    for leg in legs {
        let acct = leg.account.as_str();
        if !groups.contains_key(acct) {
            order.push(acct);
        }
        groups
            .entry(acct)
            .or_default()
            .push((leg.internal_key.clone(), leg.notional));
    }
    order.sort_unstable();
    order.dedup();
    order
        .into_iter()
        .map(|acct| {
            let share = groups.remove(acct).unwrap_or_default();
            (acct, share)
        })
        .collect()
}

/// The commit body shared by `virtual_batch_commit`: the borrow split (core
/// facts read first, the book mutated after) cannot be expressed inside one
/// `&mut self` method without re-borrowing, so it lives as a free function.
pub(super) fn virtual_batch_commit_impl(
    core: &mut Core,
    account_id: &str,
    strategy: &str,
    batch: &[(String, Decimal)],
) -> Result<(), String> {
    if !core.virtual_accounts.governed(account_id, strategy) {
        return Ok(());
    }
    let committed: Decimal = core
        .positions
        .open_positions()
        .iter()
        .filter(|p| p.account_id.as_str() == account_id && p.strategy == strategy)
        .map(|p| p.cost_usd)
        .sum();
    core.virtual_accounts
        .reserve_batch(account_id, strategy, batch, committed)
}

/// Whole-share ticket for the execution-policy budget cap: `floor(budget / price)`.
///
/// `None` means the division overflowed. A tiny positive price (e.g. `1e-28`)
/// passes the `price <= ZERO` guard yet `Decimal::div` overflows and PANICS
/// (#779) — the entry path must refuse instead of killing the trading task.
/// Callers treat `None` as "no order": an absurd ticket is not a trade.
pub(super) fn budget_to_shares(budget_usd: Decimal, price: Decimal) -> Option<Decimal> {
    budget_usd
        .checked_div(price)
        .map(blitzkrieg_market_api::unified_execution::floor_binary_shares)
}

/// E9-c: classify a rejection message into a stable bucket label. Messages
/// come from `Risk::check`, `breaker.is_halted`, `positions.can_open`,
/// `strategy_limit_ok` and the ledger/OME reserve paths — matched by their
/// canonical prefixes so wording tweaks elsewhere stay visible: anything
/// unrecognized falls into a `other:<len-capped text>` bucket rather than
/// being silently lumped with a wrong cause.
pub(super) fn classify_rejection(err: &crate::model::CoreError) -> String {
    let msg = &err.message;
    let code_label = |c: crate::model::CoreErrorCode| {
        use crate::model::CoreErrorCode as E;
        match c {
            E::KillSwitchActive => "killswitch".to_string(),
            E::RiskRejected => "risk".to_string(),
            E::InsufficientFunds => "ledger.reserve".to_string(),
            E::WouldCross | E::InvalidTickSize | E::InvalidSize => "ome".to_string(),
            _ => "other".to_string(),
        }
    };

    if msg.contains("breaker active until") {
        "risk:breaker".to_string()
    } else if msg.starts_with("Max positions")
        || msg.starts_with("Already in")
        || msg.starts_with("Daily loss limit")
    {
        format!(
            "positions.{}",
            msg.split_whitespace()
                .take(2)
                .collect::<Vec<_>>()
                .join("_")
                .to_lowercase()
        )
    } else if msg.starts_with("SL cooldown") || msg.starts_with("Exit cooldown") {
        "positions.exitCooldown".to_string()
    } else if msg.starts_with("Loss cooldown") || msg.starts_with("Asset cooldown") {
        "positions.lossCooldown".to_string()
    } else if msg.contains("position cap") || msg.contains("notional cap") {
        "limit.cap".to_string()
    } else if msg.contains("in rejection cooldown") {
        // A local backoff pause after a venue refusal — the placement was
        // NOT re-attempted at all, which is a different bucket from a
        // genuine refusal (and must not inflate it).
        "venue.cooldown".to_string()
    } else if msg.starts_with("notional") && msg.contains("exceeds per-order cap") {
        "risk.perOrderCap".to_string()
    } else if msg.contains("outside") && msg.contains("price band") {
        "risk.priceBand".to_string()
    } else if msg.contains("max_single_loss_usd") || msg.contains("max_position_size") {
        // Issue #965: the systemic caps' Gate-2 refusal carries the bound's
        // own name in its detail (`judge_entry`'s wording) — bucket it under
        // the same family the per-order cap uses, so a chaos run's "why"
        // answer names the cap that bit instead of an other.other shrug.
        "risk.accountLimit".to_string()
    } else if msg.starts_with("accounting audit halted") {
        "risk.auditHalt".to_string()
    } else if msg.contains("persistence fault") {
        "risk.persistenceFault".to_string()
    } else if msg.starts_with("entry slippage guard") {
        "risk.slippageGuard".to_string()
    } else if msg.starts_with("same_direction_round_cap") {
        "risk.sameDirCap".to_string()
    } else if msg.starts_with("high_vol_entry_price_cap") {
        "risk.highVolPriceCap".to_string()
    } else if msg.starts_with("latency_decay_negative_edge") {
        "ome.latencyDecay".to_string()
    } else if msg.starts_with("toxic_flow_ask_surge") {
        "ome.toxicFlow".to_string()
    } else if msg.starts_with("no_ask_liquidity_at_limit")
        || msg.starts_with("no_bid_liquidity_at_limit")
    {
        "ome.noLiquidity".to_string()
    } else if msg.starts_with("adverse_book_collapse") {
        "ome.adverseCollapse".to_string()
    } else if msg.starts_with("smart_route_asymmetric_tail") {
        "risk.srTailCap".to_string()
    } else if msg.starts_with("smart_route_wide_spread") {
        "risk.srWideSpread".to_string()
    } else if msg.starts_with("smart_route_short_reversal") {
        "risk.srShortReversal".to_string()
    } else if msg.starts_with("smart_route_weak_momentum") {
        "risk.srWeakMomentum".to_string()
    } else if msg.starts_with("smart_route_l2_") {
        "risk.srL2Quality".to_string()
    } else if msg.starts_with("smart_route_whipsaw_chop") {
        "risk.srWhipsawChop".to_string()
    } else if msg.starts_with("smart_route_zero_consensus") {
        "risk.srZeroConsensus".to_string()
    } else if msg.starts_with("smart_route_condition_dedup") {
        "risk.srCondDedup".to_string()
    } else if msg.starts_with("smart_route_entry_price_cap") {
        "risk.srPriceCap".to_string()
    } else if msg.starts_with("smart_route_macro_regime") {
        "risk.srMacroRegime".to_string()
    } else if msg.starts_with("smart_route_asset_stress") {
        "risk.srAssetStress".to_string()
    } else if msg.starts_with("smart_route_asset_vol_tier") {
        "risk.srAssetVolTier".to_string()
    } else if msg.starts_with("smart_route_asset_regime") {
        "risk.srAssetRegime".to_string()
    } else if msg.starts_with("smart_route_token_regime") {
        "risk.srTokenRegime".to_string()
    } else if msg.starts_with("smart_route_excluded_strategy") {
        "risk.srExcluded".to_string()
    } else if msg.starts_with("spot_panic_halt") || msg.starts_with("spot_regime_unsure") {
        "risk.spotPanic".to_string()
    } else if msg.starts_with("asset_spot_spike_halt") {
        "risk.assetSpike".to_string()
    } else if msg.starts_with("fair_value_") {
        "risk.fairValue".to_string()
    } else if msg.starts_with("cold_start_warmup") {
        "risk.coldStart".to_string()
    } else {
        format!("{}.{}", code_label(err.code), "other")
    }
}
