//! In-kernel local ledger & reservation audit.
//!
//! Pure logic over a snapshot `Core` assembles from its own in-memory books:
//!
//!  1. `cash_identity`: `available + reserved == balance` and no unfunded
//!     reservation.
//!  2. `reservations_match_open_buys`: `reserved` equals the exact unfilled
//!     notional of live BUY orders and holds no stray reservation keys.
//!
//! External venue cash / trade-log identity / one-shot #921 realign-excuse
//! checks were removed: in live trading the venue balance is authoritative
//! (deposits, withdrawals, manual trades, fee/rebate differences, and
//! simulated-venue lag all move balance legitimately), and halting/freezing
//! accounts on venue-cash realigns caused live self-sabotage.

use crate::model::*;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// Tolerance for decimal rounding in local ledger/reservation checks.
pub const AUDIT_TOL_USD: Decimal = Decimal::from_parts(1, 0, 0, false, 4);

/// Cash snapshot fields serialized on `AuditReport` for wire compatibility.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct CashIdentity {
    #[serde(with = "crate::decimal")]
    pub balance: Decimal,
    #[serde(with = "crate::decimal")]
    pub realized: Decimal,
    #[serde(with = "crate::decimal")]
    pub spent: Decimal,
    #[serde(with = "crate::decimal")]
    pub received: Decimal,
    #[serde(default, with = "crate::decimal")]
    pub receivable: Decimal,
    #[serde(skip)]
    pub model_fees: Decimal,
}

/// Everything the pure local audit needs, assembled by `Core` from its own state.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AuditInput {
    pub now_ms: i64,
    pub live: bool,
    pub identity: CashIdentity,
    /// What the ledger's reservation table currently totals.
    pub reserved: Decimal,
    /// `available + reserved == balance` (structural, see `Ledger::is_balanced`).
    pub ledger_balanced: bool,
    /// Reserved notional the local balance does not cover.
    pub unfunded_reserved: Decimal,
    /// Σ `limit_price * remaining` over live BUY orders — what the reservation
    /// table must equal exactly (issue #181).
    pub open_buy_notional: Decimal,
    pub open_buys: usize,
    /// Reservation entries whose order is not a tracked live BUY: a hold nobody
    /// can release.
    pub stray_reservations: Vec<(OrderId, Decimal)>,
    pub open_positions: usize,
    pub seen_trades: u64,
}

/// One line of the audit: what was compared, against what, and by how much it
/// missed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditCheck {
    pub name: String,
    pub ok: bool,
    pub structural: bool,
    #[serde(with = "crate::decimal")]
    pub expected: Decimal,
    #[serde(with = "crate::decimal")]
    pub actual: Decimal,
    #[serde(with = "crate::decimal")]
    pub drift: Decimal,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub offenders: Vec<String>,
}

impl AuditCheck {
    fn new(
        name: &str,
        structural: bool,
        expected: Decimal,
        actual: Decimal,
        detail: String,
    ) -> Self {
        let drift = actual - expected;
        Self {
            name: name.to_string(),
            ok: drift.abs() <= AUDIT_TOL_USD,
            structural,
            expected,
            actual,
            drift,
            detail,
            offenders: Vec::new(),
        }
    }
}

/// The audit's verdict for one instant. Serializes straight into the audit JSONL
/// and into the panel's `engineStats.accountingAudit`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditReport {
    pub at_ms: i64,
    pub live: bool,
    pub ok: bool,
    pub structural_failure: bool,
    #[serde(with = "crate::decimal")]
    pub drift_usd: Decimal,
    pub halt_entries: bool,
    pub checks: Vec<AuditCheck>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<CashIdentity>,
    pub open_positions: usize,
    pub open_buys: usize,
    pub seen_trades: u64,
    pub note: String,
}

impl AuditReport {
    /// One-line summary for the log/panel.
    pub fn summary(&self) -> String {
        let failed: Vec<&str> = self
            .checks
            .iter()
            .filter(|c| !c.ok)
            .map(|c| c.name.as_str())
            .collect();
        if failed.is_empty() {
            format!(
                "ok balance={} reserved_open_buys={} open_positions={}",
                self.checks
                    .first()
                    .map(|c| c.actual.to_string())
                    .unwrap_or_default(),
                self.checks
                    .iter()
                    .find(|c| c.name == "reservations_match_open_buys")
                    .map(|c| c.expected.to_string())
                    .unwrap_or_default(),
                self.open_positions
            )
        } else {
            format!(
                "FAILED {} drift={} {}",
                failed.join(","),
                self.drift_usd,
                self.note
            )
        }
    }
}

/// Compare the core's local ledger and reservation invariants. Pure: no I/O,
/// no clocks, no mutation.
pub fn audit_accounting(input: &AuditInput, anchor: Option<&CashIdentity>) -> AuditReport {
    let id = &input.identity;
    let mut checks: Vec<AuditCheck> = Vec::with_capacity(2);

    // 1) The ledger's own cash identity. User withdrawals can legitimately
    // lower venue balance below resting reservations (`unfunded_reserved > 0`),
    // so report it for visibility without marking it a structural trading halt:
    // `available()` already floors at zero and naturally blocks unaffordable buys.
    // A broken/missing ledger with zero unfunded reservation remains structural.
    checks.push(AuditCheck {
        name: "cash_identity".into(),
        ok: input.ledger_balanced && input.unfunded_reserved <= AUDIT_TOL_USD,
        structural: !input.ledger_balanced && input.unfunded_reserved == Decimal::ZERO,
        expected: Decimal::ZERO,
        actual: input.unfunded_reserved,
        drift: input.unfunded_reserved,
        detail: format!(
            "available ({}) + reserved ({}) == balance ({}); unfunded {}",
            id.balance - input.reserved,
            input.reserved,
            id.balance,
            input.unfunded_reserved
        ),
        offenders: Vec::new(),
    });

    // 2) Every reservation equals the outstanding notional of a live BUY order.
    let mut reservation = AuditCheck::new(
        "reservations_match_open_buys",
        true,
        input.open_buy_notional,
        input.reserved,
        format!(
            "reserved must equal the unfilled notional of {} live BUY order(s)",
            input.open_buys
        ),
    );
    if !input.stray_reservations.is_empty() {
        reservation.ok = false;
        reservation.offenders = input
            .stray_reservations
            .iter()
            .map(|(id, v)| format!("{id}={v}"))
            .collect();
        reservation.detail = format!(
            "{} reservation(s) held for orders that are not live BUYs: {}",
            input.stray_reservations.len(),
            reservation.offenders.join(", ")
        );
    }
    checks.push(reservation);

    let drift_usd = checks
        .iter()
        .filter(|c| !c.ok)
        .map(|c| c.drift.abs())
        .max()
        .unwrap_or(Decimal::ZERO);
    let structural_failure = checks.iter().any(|c| !c.ok && c.structural);
    let ok = checks.iter().all(|c| c.ok);
    let note = if ok {
        format!(
            "balance={} reserved={} open_buys={} open_positions={}",
            id.balance, input.reserved, input.open_buys, input.open_positions
        )
    } else {
        checks
            .iter()
            .filter(|c| !c.ok)
            .map(|c| format!("{}: {} (drift {})", c.name, c.detail, c.drift))
            .collect::<Vec<_>>()
            .join(" | ")
    };
    AuditReport {
        at_ms: input.now_ms,
        live: input.live,
        ok,
        structural_failure,
        drift_usd,
        halt_entries: structural_failure,
        checks,
        anchor: anchor.copied(),
        open_positions: input.open_positions,
        open_buys: input.open_buys,
        seen_trades: input.seen_trades,
        note,
    }
}
