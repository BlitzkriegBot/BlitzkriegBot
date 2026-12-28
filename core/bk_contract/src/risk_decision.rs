//! Canonical contract for the Shadow-Driven Adaptive Risk Engine (SDARE).
//!
//! Enforces three non-negotiable architectural boundaries:
//! 1. **Decision vs. Execution Separation (P0-1)**: `RiskDecision` expresses
//!    risk intent only (whether to exit, how much exposure to reduce, urgency,
//!    and alpha/thesis health). It never embeds venue order types, Maker/Taker
//!    selection, limit prices, or slicing mechanics.
//! 2. **Strict Priority Arbitration (P0-2)**: Risk intents are arbitrated in
//!    strict deterministic order `P0 > P1 > P2 > P3 > P4 > P5`. Higher priority
//!    governs intent arbitration only; it never bypasses venue trading rules or
//!    guarantees fill execution.
//! 3. **Explicit Exit-Failure Risk States (P0-3)**: Unfinished exits remain
//!    explicit open risk exposure (`ExitPending`, `PartiallyExiting`,
//!    `ExitBlocked`, `ReconciliationRequired`) until confirmed complete.

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Deterministic arbitration priority for risk intents (P0-2).
///
/// Lower numeric rank means strictly higher precedence (`P0` is highest, `P5` is lowest).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskPriority {
    /// P0: KillSwitch or deterministic Hard Risk Kernel constraint.
    P0KillSwitchOrHardRisk = 0,
    /// P1: Mandatory exit or account risk reduction (cannot be cancelled by Shadow).
    P1MandatoryExitOrRiskReduction = 1,
    /// P2: Thesis Death advisory early exit.
    P2ThesisDeath = 2,
    /// P3: Adaptive Profit Protection advisory.
    P3AdaptiveProfitProtection = 3,
    /// P4: Standard strategy exit.
    P4StandardStrategyExit = 4,
    /// P5: Hold (lowest priority).
    P5Hold = 5,
}

impl RiskPriority {
    /// Numeric priority rank (`0` = highest, `5` = lowest).
    pub const fn rank(self) -> u8 {
        self as u8
    }

    /// True if `self` outranks `other`.
    pub const fn outranks(self, other: Self) -> bool {
        self.rank() < other.rank()
    }

    /// True when this priority belongs to Layer 1 hard/mandatory controls that
    /// Shadow advisory models must never cancel or relax.
    pub const fn is_hard_control(self) -> bool {
        matches!(
            self,
            Self::P0KillSwitchOrHardRisk | Self::P1MandatoryExitOrRiskReduction
        )
    }

    /// Stable wire/audit label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::P0KillSwitchOrHardRisk => "P0",
            Self::P1MandatoryExitOrRiskReduction => "P1",
            Self::P2ThesisDeath => "P2",
            Self::P3AdaptiveProfitProtection => "P3",
            Self::P4StandardStrategyExit => "P4",
            Self::P5Hold => "P5",
        }
    }
}

impl fmt::Display for RiskPriority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Origin category of a risk intent, mapped deterministically to [`RiskPriority`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskDecisionOrigin {
    HardRiskKernel,
    MandatoryRiskReduction,
    ThesisDeathDetector,
    AdaptiveProfitProtection,
    StandardStrategy,
    PassiveHold,
}

impl RiskDecisionOrigin {
    pub const fn priority(self) -> RiskPriority {
        match self {
            Self::HardRiskKernel => RiskPriority::P0KillSwitchOrHardRisk,
            Self::MandatoryRiskReduction => RiskPriority::P1MandatoryExitOrRiskReduction,
            Self::ThesisDeathDetector => RiskPriority::P2ThesisDeath,
            Self::AdaptiveProfitProtection => RiskPriority::P3AdaptiveProfitProtection,
            Self::StandardStrategy => RiskPriority::P4StandardStrategyExit,
            Self::PassiveHold => RiskPriority::P5Hold,
        }
    }
}

/// Independent lifecycle risk state for an exit intent (P0-3).
///
/// A rejected or partially filled exit is never treated as completed: every
/// non-terminal state remains explicit open risk exposure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitRiskState {
    /// Exit intent accepted and awaiting first execution slice.
    ExitPending,
    /// One or more partial fills confirmed; remaining exposure is still open.
    PartiallyExiting,
    /// Exit temporarily blocked (e.g., hollow book / venue reject / capability block);
    /// exposure remains explicitly open and monitored.
    ExitBlocked,
    /// Unknown order state, timeout exhaustion, or ledger mismatch; operator or
    /// automated reconciliation is required before clearing risk.
    ReconciliationRequired,
    /// Authoritative fills or settlement confirmed zero remaining exposure.
    ExitCompleted,
}

impl ExitRiskState {
    /// True whenever the position still carries unclosed risk exposure.
    pub const fn is_open_risk_exposure(self) -> bool {
        !matches!(self, Self::ExitCompleted)
    }

    /// True if `self -> next` is a valid monotonic/recovery transition.
    pub const fn can_transition_to(self, next: Self) -> bool {
        match (self, next) {
            (Self::ExitCompleted, _) => false,
            (a, b) if a as u8 == b as u8 => true,
            (
                Self::ExitPending,
                Self::PartiallyExiting
                | Self::ExitBlocked
                | Self::ReconciliationRequired
                | Self::ExitCompleted,
            ) => true,
            (
                Self::PartiallyExiting,
                Self::ExitBlocked | Self::ReconciliationRequired | Self::ExitCompleted,
            ) => true,
            (
                Self::ExitBlocked,
                Self::ExitPending
                | Self::PartiallyExiting
                | Self::ReconciliationRequired
                | Self::ExitCompleted,
            ) => true,
            (
                Self::ReconciliationRequired,
                Self::ExitPending
                | Self::PartiallyExiting
                | Self::ExitBlocked
                | Self::ExitCompleted,
            ) => true,
            _ => false,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ExitPending => "exit_pending",
            Self::PartiallyExiting => "partially_exiting",
            Self::ExitBlocked => "exit_blocked",
            Self::ReconciliationRequired => "reconciliation_required",
            Self::ExitCompleted => "exit_completed",
        }
    }
}

impl fmt::Display for ExitRiskState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Four-state thesis health assessment.
///
/// `Unknown` must never be silently treated as `ThesisAlive`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThesisHealthState {
    ThesisAlive,
    ThesisWeakening,
    ThesisDead,
    Unknown,
}

impl ThesisHealthState {
    pub const fn is_confirmed_alive(self) -> bool {
        matches!(self, Self::ThesisAlive)
    }
}

/// Risk-layer exit urgency (P0-1: no Maker/Taker or venue order-type leakage).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitUrgency {
    Normal,
    Elevated,
    Critical,
}

/// Scope for [`RecommendedAction::CancelOpenOrders`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderCancelScope {
    PositionOnly,
    InstrumentOnly,
    StrategyOnly,
    AccountAll,
}

/// Structured reference to the market snapshot consumed by the risk model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct MarketStateRef {
    pub regime: String,
    pub book_ts_ms: i64,
    pub input_snapshot_hash: String,
    /// False whenever critical inputs (orderbook, spot feed, or thesis state)
    /// are missing or stale; forbids emitting a non-`None` confidence score.
    pub data_complete: bool,
    pub thesis_state: ThesisHealthState,
}

/// Structured audit reason codes for risk decisions.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskReasonCode {
    HardFloorStopBreached,
    DailyLossLimitBreached,
    KillSwitchActive,
    LossBreakerTriggered,
    AccountFrozen,
    OrderbookImbalanceVanished,
    SpotLeadReversed,
    LiquidityDeteriorated,
    PriceImpactExceeded,
    RegimeShifted,
    AlphaDecayDetected,
    ThesisInvalidated,
    ProfitProtectionTriggered,
    TimeToExpiryCompression,
    MissingCriticalData,
    ModelTimeoutFallback,
    Custom(String),
}

/// Risk-layer recommended action (P0-1: strictly advisory, zero execution details).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum RecommendedAction {
    Hold,
    ReducePosition {
        /// Positive whole-share exposure reduction target.
        target_reduce_shares: Decimal,
        urgency: ExitUrgency,
    },
    ExitPosition {
        urgency: ExitUrgency,
    },
    CancelOpenOrders {
        scope: OrderCancelScope,
    },
    SuspendStrategy {
        strategy_id: String,
        cooldown_sec: i64,
    },
    FreezeNewEntries {
        reason: String,
    },
}

impl RecommendedAction {
    pub const fn is_hold(&self) -> bool {
        matches!(self, Self::Hold)
    }

    pub const fn is_exposure_reducing(&self) -> bool {
        matches!(
            self,
            Self::ReducePosition { .. } | Self::ExitPosition { .. }
        )
    }
}

/// Validation failure returned by [`RiskDecision::validate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RiskDecisionError {
    EmptyField(&'static str),
    InvalidValidityWindow {
        observed_at_ms: i64,
        valid_until_ms: i64,
    },
    Expired {
        now_ms: i64,
        valid_until_ms: i64,
    },
    ForgedConfidenceOnMissingData,
    ScoreOutOfRange {
        field: &'static str,
        value: Decimal,
    },
    NegativeExitCost(Decimal),
    InvalidReduceQuantity(Decimal),
    MissingReasonCodes,
}

impl fmt::Display for RiskDecisionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyField(field) => write!(f, "risk decision field `{field}` must not be empty"),
            Self::InvalidValidityWindow {
                observed_at_ms,
                valid_until_ms,
            } => write!(
                f,
                "valid_until_ms ({valid_until_ms}) < observed_at_ms ({observed_at_ms})"
            ),
            Self::Expired {
                now_ms,
                valid_until_ms,
            } => write!(
                f,
                "risk decision expired: now_ms ({now_ms}) > valid_until_ms ({valid_until_ms})"
            ),
            Self::ForgedConfidenceOnMissingData => write!(
                f,
                "risk decision must not emit confidence when critical market data is incomplete"
            ),
            Self::ScoreOutOfRange { field, value } => {
                write!(f, "risk decision score `{field}` out of [0, 1]: {value}")
            }
            Self::NegativeExitCost(cost) => {
                write!(f, "expected_exit_cost must be >= 0, got {cost}")
            }
            Self::InvalidReduceQuantity(qty) => {
                write!(
                    f,
                    "ReducePosition target_reduce_shares must be a positive whole integer, got {qty}"
                )
            }
            Self::MissingReasonCodes => write!(f, "risk decision must include >= 1 reason_code"),
        }
    }
}

impl std::error::Error for RiskDecisionError {}

/// Layer 2 advisory risk decision produced by Shadow / Adaptive Risk Intelligence.
///
/// Explicitly distinct from [`HardRiskCommand`] (Layer 1 deterministic command)
/// and `ExecutionReport` (Layer 3 authoritative execution fact).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct RiskDecision {
    pub decision_id: String,
    pub audit_correlation_id: String,
    pub account_id: String,
    pub position_id: String,
    pub strategy_id: String,
    pub instrument_id: String,
    pub origin: RiskDecisionOrigin,
    pub market_state: MarketStateRef,
    pub model_version: String,
    pub observed_at_ms: i64,
    pub valid_until_ms: i64,
    /// Must be `None` when `market_state.data_complete == false`.
    pub confidence: Option<Decimal>,
    pub risk_score: Decimal,
    pub alpha_decay_score: Decimal,
    pub liquidity_score: Decimal,
    pub expected_exit_cost: Decimal,
    pub recommended_action: RecommendedAction,
    pub reason_codes: Vec<RiskReasonCode>,
}

impl RiskDecision {
    /// Effective priority of this advisory decision under P0-2.
    pub fn priority(&self) -> RiskPriority {
        if self.recommended_action.is_hold() {
            RiskPriority::P5Hold
        } else {
            self.origin.priority()
        }
    }

    /// True if `now_ms` has passed `valid_until_ms`.
    pub const fn is_expired(&self, now_ms: i64) -> bool {
        now_ms > self.valid_until_ms
    }

    /// Validates structural integrity, TTL freshness, score bounds, integer
    /// reduction quantity, and anti-forged-confidence invariants.
    pub fn validate(&self, now_ms: i64) -> Result<(), RiskDecisionError> {
        for (name, val) in [
            ("decision_id", self.decision_id.as_str()),
            ("audit_correlation_id", self.audit_correlation_id.as_str()),
            ("account_id", self.account_id.as_str()),
            ("position_id", self.position_id.as_str()),
            ("strategy_id", self.strategy_id.as_str()),
            ("instrument_id", self.instrument_id.as_str()),
            ("model_version", self.model_version.as_str()),
            (
                "market_state.input_snapshot_hash",
                self.market_state.input_snapshot_hash.as_str(),
            ),
        ] {
            if val.trim().is_empty() {
                return Err(RiskDecisionError::EmptyField(name));
            }
        }

        if self.valid_until_ms < self.observed_at_ms {
            return Err(RiskDecisionError::InvalidValidityWindow {
                observed_at_ms: self.observed_at_ms,
                valid_until_ms: self.valid_until_ms,
            });
        }

        if self.is_expired(now_ms) {
            return Err(RiskDecisionError::Expired {
                now_ms,
                valid_until_ms: self.valid_until_ms,
            });
        }

        if !self.market_state.data_complete && self.confidence.is_some() {
            return Err(RiskDecisionError::ForgedConfidenceOnMissingData);
        }

        let zero = Decimal::ZERO;
        let one = Decimal::ONE;

        if let Some(conf) = self.confidence
            && (conf < zero || conf > one)
        {
            return Err(RiskDecisionError::ScoreOutOfRange {
                field: "confidence",
                value: conf,
            });
        }

        for (field, value) in [
            ("risk_score", self.risk_score),
            ("alpha_decay_score", self.alpha_decay_score),
            ("liquidity_score", self.liquidity_score),
        ] {
            if value < zero || value > one {
                return Err(RiskDecisionError::ScoreOutOfRange { field, value });
            }
        }

        if self.expected_exit_cost < zero {
            return Err(RiskDecisionError::NegativeExitCost(self.expected_exit_cost));
        }

        if let RecommendedAction::ReducePosition {
            target_reduce_shares,
            ..
        } = &self.recommended_action
            && (*target_reduce_shares <= zero || !target_reduce_shares.fract().is_zero())
        {
            return Err(RiskDecisionError::InvalidReduceQuantity(
                *target_reduce_shares,
            ));
        }

        if self.reason_codes.is_empty() {
            return Err(RiskDecisionError::MissingReasonCodes);
        }

        Ok(())
    }
}

/// Deterministic Layer 1 command issued by the Hard Risk Kernel.
///
/// Explicitly distinct from advisory [`RiskDecision`] and authoritative
/// `ExecutionReport`. Even P0/P1 commands remain subject to venue trading rules
/// and capability checks at Layer 3.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct HardRiskCommand {
    pub command_id: String,
    pub audit_correlation_id: String,
    pub account_id: String,
    pub position_id: Option<String>,
    pub instrument_id: Option<String>,
    pub priority: RiskPriority,
    pub issued_at_ms: i64,
    pub action: RecommendedAction,
    pub reason_code: RiskReasonCode,
    pub detail: String,
}

/// Winner of deterministic P0-2 priority arbitration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "winner_kind", rename_all = "snake_case")]
pub enum ArbitratedRiskIntent {
    HardCommand(HardRiskCommand),
    AdvisoryDecision(RiskDecision),
}

impl ArbitratedRiskIntent {
    pub fn priority(&self) -> RiskPriority {
        match self {
            Self::HardCommand(cmd) => cmd.priority,
            Self::AdvisoryDecision(dec) => dec.priority(),
        }
    }

    pub fn audit_correlation_id(&self) -> &str {
        match self {
            Self::HardCommand(cmd) => &cmd.audit_correlation_id,
            Self::AdvisoryDecision(dec) => &dec.audit_correlation_id,
        }
    }

    pub fn action(&self) -> &RecommendedAction {
        match self {
            Self::HardCommand(cmd) => &cmd.action,
            Self::AdvisoryDecision(dec) => &dec.recommended_action,
        }
    }
}

/// Deterministic P0-2 arbitration between an optional Layer 1 hard command and
/// an optional validated Layer 2 advisory decision.
///
/// Rules:
/// - A P0/P1 `HardRiskCommand` ALWAYS wins over any P2–P5 `RiskDecision`.
/// - In particular, a Shadow `Hold` (`P5`) can never cancel or override a
///   hard/mandatory exit (`P0`/`P1`).
/// - Among two intents of equal priority, Layer 1 `HardCommand` wins.
pub fn arbitrate_risk_intents(
    hard_command: Option<HardRiskCommand>,
    advisory: Option<RiskDecision>,
) -> Option<ArbitratedRiskIntent> {
    match (hard_command, advisory) {
        (Some(hard), Some(adv)) => {
            if hard.priority.rank() <= adv.priority().rank() {
                Some(ArbitratedRiskIntent::HardCommand(hard))
            } else {
                Some(ArbitratedRiskIntent::AdvisoryDecision(adv))
            }
        }
        (Some(hard), None) => Some(ArbitratedRiskIntent::HardCommand(hard)),
        (None, Some(adv)) => Some(ArbitratedRiskIntent::AdvisoryDecision(adv)),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        Decimal::from_str_exact(s).expect("valid test decimal")
    }

    fn sample_decision() -> RiskDecision {
        RiskDecision {
            decision_id: "dec-001".into(),
            audit_correlation_id: "corr-001".into(),
            account_id: "acct-1".into(),
            position_id: "pos-1".into(),
            strategy_id: "early_impulse_5m_taker".into(),
            instrument_id: "tok-btc-up".into(),
            origin: RiskDecisionOrigin::ThesisDeathDetector,
            market_state: MarketStateRef {
                regime: "trend_shock".into(),
                book_ts_ms: 10_000,
                input_snapshot_hash: "sha256:abc123".into(),
                data_complete: true,
                thesis_state: ThesisHealthState::ThesisDead,
            },
            model_version: "sdare-v1.0.0".into(),
            observed_at_ms: 10_000,
            valid_until_ms: 12_000,
            confidence: Some(d("0.85")),
            risk_score: d("0.90"),
            alpha_decay_score: d("0.95"),
            liquidity_score: d("0.40"),
            expected_exit_cost: d("0.015"),
            recommended_action: RecommendedAction::ExitPosition {
                urgency: ExitUrgency::Critical,
            },
            reason_codes: vec![RiskReasonCode::ThesisInvalidated],
        }
    }

    #[test]
    fn valid_decision_passes_and_maps_priority() {
        let dec = sample_decision();
        assert_eq!(dec.validate(11_000), Ok(()));
        assert_eq!(dec.priority(), RiskPriority::P2ThesisDeath);
    }

    #[test]
    fn expired_decision_is_rejected() {
        let dec = sample_decision();
        assert_eq!(
            dec.validate(12_001),
            Err(RiskDecisionError::Expired {
                now_ms: 12_001,
                valid_until_ms: 12_000,
            })
        );
    }

    #[test]
    fn missing_data_forbids_forged_confidence() {
        let mut dec = sample_decision();
        dec.market_state.data_complete = false;
        dec.market_state.thesis_state = ThesisHealthState::Unknown;
        assert_eq!(
            dec.validate(10_500),
            Err(RiskDecisionError::ForgedConfidenceOnMissingData)
        );
        dec.confidence = None;
        assert_eq!(dec.validate(10_500), Ok(()));
        assert!(!dec.market_state.thesis_state.is_confirmed_alive());
    }

    #[test]
    fn reduce_position_enforces_positive_whole_integer_shares() {
        let mut dec = sample_decision();
        dec.recommended_action = RecommendedAction::ReducePosition {
            target_reduce_shares: d("12.5"),
            urgency: ExitUrgency::Elevated,
        };
        assert_eq!(
            dec.validate(10_500),
            Err(RiskDecisionError::InvalidReduceQuantity(d("12.5")))
        );
        dec.recommended_action = RecommendedAction::ReducePosition {
            target_reduce_shares: d("12"),
            urgency: ExitUrgency::Elevated,
        };
        assert_eq!(dec.validate(10_500), Ok(()));
    }

    #[test]
    fn p0_and_p1_always_outrank_shadow_hold_and_advisories() {
        let mut shadow_hold = sample_decision();
        shadow_hold.recommended_action = RecommendedAction::Hold;
        assert_eq!(shadow_hold.priority(), RiskPriority::P5Hold);

        let hard = HardRiskCommand {
            command_id: "hard-001".into(),
            audit_correlation_id: "corr-hard-001".into(),
            account_id: "acct-1".into(),
            position_id: Some("pos-1".into()),
            instrument_id: Some("tok-btc-up".into()),
            priority: RiskPriority::P1MandatoryExitOrRiskReduction,
            issued_at_ms: 10_500,
            action: RecommendedAction::ExitPosition {
                urgency: ExitUrgency::Critical,
            },
            reason_code: RiskReasonCode::HardFloorStopBreached,
            detail: "hard floor stop triggered".into(),
        };

        let winner = arbitrate_risk_intents(Some(hard.clone()), Some(shadow_hold)).unwrap();
        assert_eq!(winner, ArbitratedRiskIntent::HardCommand(hard));
    }

    #[test]
    fn exit_risk_state_keeps_unfinished_exits_as_open_risk_exposure() {
        assert!(ExitRiskState::ExitPending.is_open_risk_exposure());
        assert!(ExitRiskState::PartiallyExiting.is_open_risk_exposure());
        assert!(ExitRiskState::ExitBlocked.is_open_risk_exposure());
        assert!(ExitRiskState::ReconciliationRequired.is_open_risk_exposure());
        assert!(!ExitRiskState::ExitCompleted.is_open_risk_exposure());

        assert!(ExitRiskState::ExitPending.can_transition_to(ExitRiskState::PartiallyExiting));
        assert!(ExitRiskState::PartiallyExiting.can_transition_to(ExitRiskState::ExitBlocked));
        assert!(
            ExitRiskState::ExitBlocked.can_transition_to(ExitRiskState::ReconciliationRequired)
        );
        assert!(
            ExitRiskState::ReconciliationRequired.can_transition_to(ExitRiskState::ExitCompleted)
        );
        assert!(!ExitRiskState::ExitCompleted.can_transition_to(ExitRiskState::ExitPending));
    }
}
