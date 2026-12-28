//! Layer 1: Hard Risk Kernel — deterministic risk arbitration & enforcement.
//!
//! Architectural invariants:
//! - Layer 1 (`HardRiskKernel`) owns non-bypassable deterministic risk bounds
//!   (KillSwitch, daily loss breaker, account freeze, mandatory floor stop,
//!   and exposure reduction).
//! - Layer 2 (`RiskDecision` from Shadow / Adaptive Risk Intelligence) is
//!   strictly advisory. Under **Monotonic Safety Clamp**, Layer 2 may tighten
//!   or accelerate risk reduction, but may NEVER cancel, delay, or relax a
//!   Layer 1 hard command (`P0`/`P1`).
//! - Mode-agnostic direct-to-Live design: zero Dry-only privileges and zero
//!   `Dry -> CanaryLive -> ProductionLive` transition forks. When enabled,
//!   Backtest, Dry, and Live execute the exact same arbitration path; emergency
//!   `Frozen` / `RolledBack` states deterministically fall back to Layer 1.
//! - P0-3: Unfinished exits are tracked as explicit [`ExitRiskState`] entries
//!   (`ExitPending -> PartiallyExiting -> ExitBlocked -> ReconciliationRequired`)
//!   so a single venue rejection never silently marks an exit complete.

use blitzkrieg_market_api::risk_decision::{
    ArbitratedRiskIntent, ExitRiskState, ExitUrgency, HardRiskCommand, RecommendedAction,
    RiskDecision, RiskDecisionError, RiskPriority, RiskReasonCode, arbitrate_risk_intents,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};

/// Default in-memory ring capacity for decision audit inspection.
const DEFAULT_DECISION_AUDIT_RING_CAP: usize = 512;

/// Mode-agnostic runtime control state for Layer 2 advisory decisions.
///
/// Never branches on Dry vs. Live: once SDARE is complete and wired, `Active`
/// executes identically across Backtest, Dry, and Live without any staging or
/// Canary fork.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdaptiveControlMode {
    /// Unified active mode (identical across Backtest, Dry, and Live).
    #[default]
    Active,
    /// Diagnostic audit-only observation (validates and audits Layer 2
    /// advisories without dispatching them; Layer 1 hard commands still run).
    ShadowAudit,
    /// Model frozen by operator or drift guard; falls back to deterministic Layer 1 rules.
    Frozen,
    /// Model rolled back; falls back to deterministic Layer 1 rules.
    RolledBack,
}

impl AdaptiveControlMode {
    /// True when Layer 2 advisory decisions are permitted to emit execution
    /// intents after passing Layer 1 validation and P0-2 priority arbitration.
    pub const fn allows_advisory_dispatch(self) -> bool {
        matches!(self, Self::Active)
    }
}

/// Deterministic Layer 1 state snapshot evaluated alongside any advisory
/// [`RiskDecision`] for a single position.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HardRiskSnapshot {
    pub account_id: String,
    pub position_id: String,
    pub instrument_id: String,
    pub kill_switch_active: bool,
    pub account_frozen: bool,
    pub daily_loss_tripped: bool,
    pub loss_breaker_halted: bool,
    /// True when the deterministic Layer 1 floor stop has been breached.
    pub hard_floor_stop_breached: bool,
    pub hard_stop_detail: Option<String>,
}

/// Outcome disposition recorded in [`DecisionAuditEntry`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionDisposition {
    /// Layer 1 hard command won arbitration (`P0` or `P1`).
    HardCommandEnforced,
    /// Layer 2 advisory passed validation and was accepted for execution.
    AdvisoryAccepted,
    /// Layer 2 advisory passed validation and was audited without dispatching
    /// (`ShadowAudit` / `Frozen` / `RolledBack`).
    AuditedOnly,
    /// Layer 2 advisory was rejected because its TTL had expired.
    RejectedExpired,
    /// Layer 2 advisory failed structural or anti-forged-confidence validation.
    RejectedInvalid,
}

/// Auditable arbitration record linking a `RiskDecision` to Layer 1's verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct DecisionAuditEntry {
    pub evaluated_at_ms: i64,
    pub mode: AdaptiveControlMode,
    pub decision_id: Option<String>,
    pub audit_correlation_id: String,
    pub account_id: String,
    pub position_id: String,
    pub winning_priority: Option<RiskPriority>,
    pub disposition: DecisionDisposition,
    pub rejection_detail: Option<String>,
}

/// Result returned by [`HardRiskKernel::evaluate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelArbitrationResult {
    /// Actionable intent to forward to Layer 3 (`ExitExecutionController`), or
    /// `None` if no execution action should be dispatched.
    pub dispatch_intent: Option<ArbitratedRiskIntent>,
    /// Permanent audit entry describing the exact arbitration verdict.
    pub audit: DecisionAuditEntry,
}

/// Layer 1 Hard Risk Kernel facade.
#[derive(Debug, Clone)]
pub struct HardRiskKernel {
    mode: AdaptiveControlMode,
    exit_states: HashMap<String, ExitRiskState>,
    audit_ring: VecDeque<DecisionAuditEntry>,
    audit_ring_cap: usize,
    next_hard_cmd_seq: u64,
}

impl Default for HardRiskKernel {
    fn default() -> Self {
        Self::new(AdaptiveControlMode::Active)
    }
}

impl HardRiskKernel {
    pub fn new(mode: AdaptiveControlMode) -> Self {
        Self {
            mode,
            exit_states: HashMap::new(),
            audit_ring: VecDeque::with_capacity(DEFAULT_DECISION_AUDIT_RING_CAP),
            audit_ring_cap: DEFAULT_DECISION_AUDIT_RING_CAP,
            next_hard_cmd_seq: 1,
        }
    }

    pub const fn mode(&self) -> AdaptiveControlMode {
        self.mode
    }

    pub fn set_mode(&mut self, mode: AdaptiveControlMode) {
        self.mode = mode;
    }

    /// Current explicit exit risk state for `position_id` (P0-3).
    pub fn exit_risk_state(&self, position_id: &str) -> Option<ExitRiskState> {
        self.exit_states.get(position_id).copied()
    }

    /// Returns all positions currently holding unfinished exit risk exposure.
    pub fn open_exit_exposures(&self) -> Vec<(String, ExitRiskState)> {
        self.exit_states
            .iter()
            .filter(|(_, st)| st.is_open_risk_exposure())
            .map(|(k, v)| (k.clone(), *v))
            .collect()
    }

    /// Transitions `position_id` to `next` under P0-3 state-machine rules.
    ///
    /// Rejects illegal transitions (e.g., mutating an already `ExitCompleted`
    /// entry) so completed exits cannot silently reopen.
    pub fn transition_exit_state(
        &mut self,
        position_id: &str,
        next: ExitRiskState,
    ) -> Result<ExitRiskState, String> {
        match self.exit_states.get(position_id).copied() {
            None => {
                self.exit_states.insert(position_id.to_string(), next);
                Ok(next)
            }
            Some(current) if current.can_transition_to(next) => {
                self.exit_states.insert(position_id.to_string(), next);
                Ok(next)
            }
            Some(current) => Err(format!(
                "illegal exit risk state transition for `{position_id}`: {current} -> {next}"
            )),
        }
    }

    /// Recent arbitration audit entries (newest last).
    pub fn recent_audits(&self) -> &VecDeque<DecisionAuditEntry> {
        &self.audit_ring
    }

    /// Synthesizes a deterministic Layer 1 `HardRiskCommand` when any hard
    /// constraint in `snapshot` requires immediate exit or entry freeze.
    fn synthesize_hard_command(
        &mut self,
        snapshot: &HardRiskSnapshot,
        now_ms: i64,
        correlation_id: &str,
    ) -> Option<HardRiskCommand> {
        let seq = self.next_hard_cmd_seq;
        if snapshot.hard_floor_stop_breached {
            self.next_hard_cmd_seq += 1;
            return Some(HardRiskCommand {
                command_id: format!("hard-cmd-{seq}"),
                audit_correlation_id: correlation_id.to_string(),
                account_id: snapshot.account_id.clone(),
                position_id: Some(snapshot.position_id.clone()),
                instrument_id: Some(snapshot.instrument_id.clone()),
                priority: RiskPriority::P1MandatoryExitOrRiskReduction,
                issued_at_ms: now_ms,
                action: RecommendedAction::ExitPosition {
                    urgency: ExitUrgency::Critical,
                },
                reason_code: RiskReasonCode::HardFloorStopBreached,
                detail: snapshot
                    .hard_stop_detail
                    .clone()
                    .unwrap_or_else(|| "deterministic hard floor stop breached".into()),
            });
        }

        if snapshot.kill_switch_active {
            self.next_hard_cmd_seq += 1;
            return Some(HardRiskCommand {
                command_id: format!("hard-cmd-{seq}"),
                audit_correlation_id: correlation_id.to_string(),
                account_id: snapshot.account_id.clone(),
                position_id: Some(snapshot.position_id.clone()),
                instrument_id: Some(snapshot.instrument_id.clone()),
                priority: RiskPriority::P0KillSwitchOrHardRisk,
                issued_at_ms: now_ms,
                action: RecommendedAction::FreezeNewEntries {
                    reason: "kill switch active".into(),
                },
                reason_code: RiskReasonCode::KillSwitchActive,
                detail: "global kill switch engaged".into(),
            });
        }

        if snapshot.daily_loss_tripped {
            self.next_hard_cmd_seq += 1;
            return Some(HardRiskCommand {
                command_id: format!("hard-cmd-{seq}"),
                audit_correlation_id: correlation_id.to_string(),
                account_id: snapshot.account_id.clone(),
                position_id: Some(snapshot.position_id.clone()),
                instrument_id: Some(snapshot.instrument_id.clone()),
                priority: RiskPriority::P0KillSwitchOrHardRisk,
                issued_at_ms: now_ms,
                action: RecommendedAction::FreezeNewEntries {
                    reason: "daily loss limit breached".into(),
                },
                reason_code: RiskReasonCode::DailyLossLimitBreached,
                detail: "daily loss gate tripped".into(),
            });
        }

        None
    }

    /// Evaluates an optional Layer 2 advisory [`RiskDecision`] against the
    /// deterministic Layer 1 [`HardRiskSnapshot`] at `now_ms`.
    ///
    /// Guarantees:
    /// - Expired or malformed advisory decisions are rejected cleanly and
    ///   never suppress a triggered Layer 1 hard command.
    /// - `P0`/`P1` hard commands always take precedence over `P2`–`P5`
    ///   advisories (including Shadow `Hold`).
    /// - In `ShadowAudit` / `Frozen` / `RolledBack` states, validated Layer 2
    ///   advisories are audited without dispatching execution orders, while
    ///   Layer 1 hard commands still enforce deterministically.
    pub fn evaluate(
        &mut self,
        snapshot: &HardRiskSnapshot,
        advisory: Option<RiskDecision>,
        now_ms: i64,
    ) -> KernelArbitrationResult {
        let correlation_id = advisory
            .as_ref()
            .map(|d| d.audit_correlation_id.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("hard-{}-{}", snapshot.position_id, now_ms));

        let decision_id = advisory.as_ref().map(|d| d.decision_id.clone());
        let hard_cmd = self.synthesize_hard_command(snapshot, now_ms, &correlation_id);

        // Validate advisory if present.
        let mut advisory_rejection: Option<(DecisionDisposition, String)> = None;
        let valid_advisory = match advisory {
            None => None,
            Some(dec) => match dec.validate(now_ms) {
                Ok(()) => Some(dec),
                Err(err @ RiskDecisionError::Expired { .. }) => {
                    advisory_rejection =
                        Some((DecisionDisposition::RejectedExpired, err.to_string()));
                    None
                }
                Err(err) => {
                    advisory_rejection =
                        Some((DecisionDisposition::RejectedInvalid, err.to_string()));
                    None
                }
            },
        };

        // P0-2 deterministic arbitration.
        let winner = arbitrate_risk_intents(hard_cmd, valid_advisory);

        let (dispatch_intent, disposition, winning_priority, rejection_detail) = match winner {
            Some(ArbitratedRiskIntent::HardCommand(cmd)) => {
                let prio = cmd.priority;
                if cmd.action.is_exposure_reducing() {
                    let _ = self
                        .transition_exit_state(&snapshot.position_id, ExitRiskState::ExitPending);
                }
                (
                    Some(ArbitratedRiskIntent::HardCommand(cmd)),
                    DecisionDisposition::HardCommandEnforced,
                    Some(prio),
                    advisory_rejection.map(|(_, msg)| msg),
                )
            }
            Some(ArbitratedRiskIntent::AdvisoryDecision(dec)) => {
                let prio = dec.priority();
                if self.mode.allows_advisory_dispatch() {
                    if dec.recommended_action.is_exposure_reducing() {
                        let _ = self.transition_exit_state(
                            &snapshot.position_id,
                            ExitRiskState::ExitPending,
                        );
                    }
                    (
                        Some(ArbitratedRiskIntent::AdvisoryDecision(dec)),
                        DecisionDisposition::AdvisoryAccepted,
                        Some(prio),
                        None,
                    )
                } else {
                    (None, DecisionDisposition::AuditedOnly, Some(prio), None)
                }
            }
            None => {
                let (disp, msg) = advisory_rejection.unwrap_or((
                    DecisionDisposition::AuditedOnly,
                    "no active risk intent".into(),
                ));
                (None, disp, None, Some(msg))
            }
        };

        let audit = DecisionAuditEntry {
            evaluated_at_ms: now_ms,
            mode: self.mode,
            decision_id,
            audit_correlation_id: correlation_id,
            account_id: snapshot.account_id.clone(),
            position_id: snapshot.position_id.clone(),
            winning_priority,
            disposition,
            rejection_detail,
        };

        if self.audit_ring.len() >= self.audit_ring_cap {
            self.audit_ring.pop_front();
        }
        self.audit_ring.push_back(audit.clone());

        KernelArbitrationResult {
            dispatch_intent,
            audit,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blitzkrieg_market_api::risk_decision::{
        MarketStateRef, RiskDecisionOrigin, ThesisHealthState,
    };
    use rust_decimal_macros::dec;

    fn base_snapshot() -> HardRiskSnapshot {
        HardRiskSnapshot {
            account_id: "acct-1".into(),
            position_id: "pos-71".into(),
            instrument_id: "tok-btc-up".into(),
            ..Default::default()
        }
    }

    fn advisory_exit(valid_until_ms: i64) -> RiskDecision {
        RiskDecision {
            decision_id: "dec-42".into(),
            audit_correlation_id: "corr-42".into(),
            account_id: "acct-1".into(),
            position_id: "pos-71".into(),
            strategy_id: "early_impulse_5m_taker".into(),
            instrument_id: "tok-btc-up".into(),
            origin: RiskDecisionOrigin::ThesisDeathDetector,
            market_state: MarketStateRef {
                regime: "trend_shock".into(),
                book_ts_ms: 10_000,
                input_snapshot_hash: "snap-1".into(),
                data_complete: true,
                thesis_state: ThesisHealthState::ThesisDead,
            },
            model_version: "sdare-1.0".into(),
            observed_at_ms: 10_000,
            valid_until_ms,
            confidence: Some(dec!(0.80)),
            risk_score: dec!(0.88),
            alpha_decay_score: dec!(0.92),
            liquidity_score: dec!(0.45),
            expected_exit_cost: dec!(0.01),
            recommended_action: RecommendedAction::ExitPosition {
                urgency: ExitUrgency::Elevated,
            },
            reason_codes: vec![RiskReasonCode::ThesisInvalidated],
        }
    }

    #[test]
    fn active_default_dispatches_validated_advisory_and_frozen_falls_back_to_audit_only() {
        let mut kernel = HardRiskKernel::default();
        assert_eq!(kernel.mode(), AdaptiveControlMode::Active);

        let res = kernel.evaluate(&base_snapshot(), Some(advisory_exit(12_000)), 11_000);
        assert!(res.dispatch_intent.is_some());
        assert_eq!(res.audit.disposition, DecisionDisposition::AdvisoryAccepted);
        assert_eq!(
            res.audit.winning_priority,
            Some(RiskPriority::P2ThesisDeath)
        );
        assert_eq!(
            kernel.exit_risk_state("pos-71"),
            Some(ExitRiskState::ExitPending)
        );

        // Emergency freeze stops Layer 2 dispatch while preserving Layer 1 audit & hard stops.
        let mut frozen = HardRiskKernel::new(AdaptiveControlMode::Frozen);
        let frozen_res = frozen.evaluate(&base_snapshot(), Some(advisory_exit(12_000)), 11_000);
        assert!(frozen_res.dispatch_intent.is_none());
        assert_eq!(
            frozen_res.audit.disposition,
            DecisionDisposition::AuditedOnly
        );
        assert_eq!(frozen.exit_risk_state("pos-71"), None);
    }

    #[test]
    fn hard_floor_stop_cannot_be_cancelled_by_shadow_hold_or_expired_model() {
        let mut kernel = HardRiskKernel::default();
        let mut snap = base_snapshot();
        snap.hard_floor_stop_breached = true;

        // Shadow Hold must never suppress P1 mandatory hard stop.
        let mut hold = advisory_exit(12_000);
        hold.recommended_action = RecommendedAction::Hold;
        let res = kernel.evaluate(&snap, Some(hold), 11_000);
        assert_eq!(
            res.audit.disposition,
            DecisionDisposition::HardCommandEnforced
        );
        assert_eq!(
            res.audit.winning_priority,
            Some(RiskPriority::P1MandatoryExitOrRiskReduction)
        );
        assert!(matches!(
            res.dispatch_intent,
            Some(ArbitratedRiskIntent::HardCommand(_))
        ));
        assert_eq!(
            kernel.exit_risk_state("pos-71"),
            Some(ExitRiskState::ExitPending)
        );

        // Expired advisory must also leave P1 hard stop completely intact.
        let res2 = kernel.evaluate(&snap, Some(advisory_exit(10_500)), 11_000);
        assert_eq!(
            res2.audit.disposition,
            DecisionDisposition::HardCommandEnforced
        );
        assert!(res2.audit.rejection_detail.is_some());
    }

    #[test]
    fn expired_or_forged_confidence_advisory_is_rejected() {
        let mut kernel = HardRiskKernel::default();
        let snap = base_snapshot();

        let expired = kernel.evaluate(&snap, Some(advisory_exit(10_500)), 11_000);
        assert!(expired.dispatch_intent.is_none());
        assert_eq!(
            expired.audit.disposition,
            DecisionDisposition::RejectedExpired
        );

        let mut forged = advisory_exit(12_000);
        forged.market_state.data_complete = false;
        let invalid = kernel.evaluate(&snap, Some(forged), 11_000);
        assert!(invalid.dispatch_intent.is_none());
        assert_eq!(
            invalid.audit.disposition,
            DecisionDisposition::RejectedInvalid
        );
    }

    #[test]
    fn exit_risk_state_tracks_partial_blocked_reconciliation_lifecycle() {
        let mut kernel = HardRiskKernel::default();
        let res = kernel.evaluate(&base_snapshot(), Some(advisory_exit(12_000)), 11_000);
        assert_eq!(res.audit.disposition, DecisionDisposition::AdvisoryAccepted);
        assert_eq!(
            kernel.exit_risk_state("pos-71"),
            Some(ExitRiskState::ExitPending)
        );

        kernel
            .transition_exit_state("pos-71", ExitRiskState::PartiallyExiting)
            .unwrap();
        kernel
            .transition_exit_state("pos-71", ExitRiskState::ExitBlocked)
            .unwrap();
        assert_eq!(kernel.open_exit_exposures().len(), 1);

        kernel
            .transition_exit_state("pos-71", ExitRiskState::ReconciliationRequired)
            .unwrap();
        assert_eq!(kernel.open_exit_exposures().len(), 1);

        kernel
            .transition_exit_state("pos-71", ExitRiskState::ExitCompleted)
            .unwrap();
        assert!(kernel.open_exit_exposures().is_empty());

        // Completed exit cannot silently reopen.
        assert!(
            kernel
                .transition_exit_state("pos-71", ExitRiskState::ExitPending)
                .is_err()
        );
    }
}
