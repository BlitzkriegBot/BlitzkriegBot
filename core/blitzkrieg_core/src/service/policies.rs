//! Mode-agnostic kernel policy bundle composed ONCE at boot from `CoreConfig`.
//!
//! Every trading-kernel subsystem (OME/Execution, Risk/Admission, Exits/Escalation,
//! Reconcile/Sweeps, Settlement/Accounting, Persistence/Lifecycle) reads these
//! zero-cost `Copy` capability structs instead of inspecting `Mode::Live`,
//! `Mode::Dry`, `Mode::ReadOnly`, or `settles_locally()`. Mode selection lives
//! strictly at the composition boundary (`assembly_boot.rs` / `blitzkrieg_launcher`).

use crate::model::Mode;
use crate::service::CoreConfig;
use rust_decimal::Decimal;

/// Execution backend selected once at composition time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionBackendKind {
    /// Defensive read-only backstop: refuses every order submission.
    RefuseAll,
    /// Local fill simulator: runs `FillModel` (latency/depth/TradeThrough) on
    /// submission and book ingest, and terminates cancels locally.
    LocalSimulator,
    /// Async external venue executor: leaves orders `Pending`, cancels as
    /// `CancelRequested`, wakes egress waiters, and honors venue overfills.
    ExternalVenue,
}

/// Execution-plane capabilities consumed by admission, ingest, and fill paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecutionPolicy {
    pub backend: ExecutionBackendKind,
    /// Reject zero-timestamp / unverified books during marketable book walks.
    pub require_book_timestamp: bool,
    /// Book uncapped excess shares when an external venue fill exceeds
    /// `order.size` (e.g. price-improved FAK BUY fills).
    pub book_venue_overfill: bool,
}

impl ExecutionPolicy {
    #[inline]
    pub const fn is_local_sim(self) -> bool {
        matches!(self.backend, ExecutionBackendKind::LocalSimulator)
    }

    #[inline]
    pub const fn is_external_venue(self) -> bool {
        matches!(self.backend, ExecutionBackendKind::ExternalVenue)
    }

    #[inline]
    pub const fn wakes_external_executor(self) -> bool {
        matches!(self.backend, ExecutionBackendKind::ExternalVenue)
    }

    #[inline]
    pub const fn terminates_cancel_locally(self) -> bool {
        !matches!(self.backend, ExecutionBackendKind::ExternalVenue)
    }

    /// True when unbound live orders restored from disk after a crash must be
    /// quarantined as `place_uncertain` instead of re-entering the live
    /// executor's pending view (an external venue without client-order-id
    /// idempotency may already have accepted the pre-crash POST).
    #[inline]
    pub const fn quarantines_unbound_orders_on_restart(self) -> bool {
        matches!(self.backend, ExecutionBackendKind::ExternalVenue)
    }
}

/// Risk-admission capabilities consumed by `admission/pipeline.rs` and `risk_filters.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdmissionPolicy {
    /// False for read-only observation boots (fail-closed pre-flight refusal).
    pub execution_enabled: bool,
    /// Require venue credentials to be loaded before evaluating strategies.
    pub enforce_venue_credentials: bool,
    /// Run pre-flight taker crossing-depth liquidity checks before submission.
    pub enforce_taker_liquidity_preflight: bool,
    /// Enforce market-making shadow gate even when no strategy engine is attached.
    pub enforce_mm_shadow_gate_without_engine: bool,
}

/// Minimum-lot floor skip rule when risk scaling compresses an entry below the
/// venue's minimum share lot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FloorSkipRule {
    /// Skip below floor only when an active severe risk throttle is engaged.
    SevereThrottleOnly,
    /// Also skip when soft non-drawdown scale drops to `<= 0.50`.
    SevereOrSoftHalf,
}

/// Position-sizing and high-water-mark capabilities consumed by `evaluate.rs` and `closing.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SizingPolicy {
    /// Only ratchet `account_peak_equity` when the account holds no open
    /// positions (prevents double-counting before external venue cash sync).
    pub ratchet_peak_only_when_flat: bool,
    pub floor_skip_rule: FloorSkipRule,
    pub warn_on_floor_skip: bool,
}

/// Entry-escalation chase limits consumed by `exits/maintenance.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EscalationPolicy {
    /// Default opening-entry chase slippage cap when `max_slippage_tolerance == 0`.
    pub default_entry_chase_slip_cap: Option<Decimal>,
}

/// Venue-level structural capabilities consumed by `exit_jobs.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VenueCapabilityPolicy {
    /// Whether NegRisk UP+DOWN pairs may be auto-merged into `$1.00` collateral.
    pub supports_negrisk_auto_merge: bool,
}

/// Reconciliation and expiry-sweep timing policy consumed by `reconcile/ghosts.rs`,
/// `accounts/sweeps.rs`, and `freeze.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconcilePolicy {
    /// Grace window for a single live order when venue reports empty `open_order_ids`.
    pub single_order_empty_open_grace_ms: i64,
    /// Grace window for a partially-filled order absent from venue `open_order_ids`.
    pub partial_fill_ghost_grace_ms: i64,
    /// Queue a defensive venue `DELETE` before terminalizing non-cancel-requested ghosts.
    pub defensive_venue_cancel_on_ghost: bool,
    /// Cancel bound orders asynchronously on round expiry instead of force-closing locally.
    pub async_venue_cancel_on_expiry: bool,
    /// Defer unbound/uncertain orders past expiry for this window before force-closing.
    pub defer_unbound_expiry_ms: i64,
    /// Emit alert-only warnings on local-vs-venue cash drift (never halts trading).
    pub alert_on_venue_balance_drift: bool,
}

/// Cash-truth authority selected once at composition time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CashAuthority {
    /// Local ledger owns cash truth: seeds new/reset accounts from `seed_balance`
    /// and credits local expiry fallback / simulated redemption payouts.
    LocalBook { seed_balance: Decimal },
    /// External venue owns cash truth: venue balance sync realigns free cash,
    /// anchors write-once `opening_equity`, feeds ghost-fill detection, and
    /// self-heals flat-book `account_peak_equity`.
    VenueSync,
}

impl CashAuthority {
    #[inline]
    pub const fn credits_settlement_locally(self) -> bool {
        matches!(self, CashAuthority::LocalBook { .. })
    }

    #[inline]
    pub const fn is_venue_synced(self) -> bool {
        matches!(self, CashAuthority::VenueSync)
    }

    #[inline]
    pub const fn local_seed_balance(self) -> Decimal {
        match self {
            CashAuthority::LocalBook { seed_balance } => seed_balance,
            CashAuthority::VenueSync => Decimal::ZERO,
        }
    }
}

/// Local settlement simulator controls consumed by `settlement.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettlementDriverPolicy {
    /// Drive resolution, redemption, and merge simulation locally.
    pub drive_locally: bool,
    /// Fault-injection counter for simulated redemption retries (`0` = disabled).
    pub sim_redeem_fail_attempts: u32,
    /// Fault-injection flag marking simulated redemptions as manual-claim.
    pub sim_redeem_manual_flag: bool,
}

/// Position-snapshot durability level after authoritative fills / closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PositionDurability {
    AsyncBuffered,
    SyncAfterFill,
}

/// Persistence and identifier namespace policy consumed by `orders.rs`,
/// `accounts/reconcile.rs`, `accounts/persist.rs`, `trading_reset.rs`, and `freeze.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PersistencePolicy {
    pub position_durability: PositionDurability,
    pub use_live_journal_namespace: bool,
    pub order_id_prefix: &'static str,
    pub peak_equity_key: &'static str,
}

/// Complete zero-cost `Copy` policy bundle embedded on `Core`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KernelPolicies {
    pub execution: ExecutionPolicy,
    pub admission: AdmissionPolicy,
    pub sizing: SizingPolicy,
    pub escalation: EscalationPolicy,
    pub venue_caps: VenueCapabilityPolicy,
    pub reconcile: ReconcilePolicy,
    pub cash_authority: CashAuthority,
    pub settlement: SettlementDriverPolicy,
    pub persistence: PersistencePolicy,
}

impl KernelPolicies {
    /// Compose the entire kernel policy bundle ONCE from `CoreConfig` at boot.
    /// This is the single composition-boundary translation from `Mode` into
    /// orthogonal capabilities so no kernel subsystem inspects `Mode`.
    ///
    /// **HARD INVARIANT — ZERO DRY-ONLY PRIVILEGES OR RELAXED TRADING RULES**:
    /// Dry and Live MUST share 100% identical trading rules across admission,
    /// liquidity preflight, sizing, floor skips, escalation slip caps, and
    /// protective partial exits. `Mode` may ONLY select physical execution
    /// transport and settlement mechanics (`LocalSimulator` vs `ExternalVenue`,
    /// `LocalBook` vs `VenueSync`, venue reconcile grace periods, and on-chain
    /// merge support). Never add a Dry-only exemption or relaxed rule here.
    pub fn from_config(cfg: &CoreConfig) -> Self {
        let is_live = cfg.mode == Mode::Live;
        let settles_locally = cfg.mode.settles_locally();
        let backend = match cfg.mode {
            Mode::ReadOnly => ExecutionBackendKind::RefuseAll,
            Mode::Dry => ExecutionBackendKind::LocalSimulator,
            Mode::Live => ExecutionBackendKind::ExternalVenue,
        };
        let cash_authority = if settles_locally {
            CashAuthority::LocalBook {
                seed_balance: cfg.dry_seed_balance,
            }
        } else {
            CashAuthority::VenueSync
        };
        Self {
            execution: ExecutionPolicy {
                backend,
                require_book_timestamp: !settles_locally,
                book_venue_overfill: true,
            },
            admission: AdmissionPolicy {
                execution_enabled: !cfg.mode.readonly(),
                enforce_venue_credentials: cfg.mode.may_trade(),
                enforce_taker_liquidity_preflight: true,
                enforce_mm_shadow_gate_without_engine: true,
            },
            sizing: SizingPolicy {
                ratchet_peak_only_when_flat: true,
                floor_skip_rule: FloorSkipRule::SevereThrottleOnly,
                warn_on_floor_skip: true,
            },
            escalation: EscalationPolicy {
                default_entry_chase_slip_cap: Some(Decimal::new(8, 2)),
            },
            venue_caps: VenueCapabilityPolicy {
                supports_negrisk_auto_merge: settles_locally,
            },
            reconcile: ReconcilePolicy {
                single_order_empty_open_grace_ms: if is_live { 15_000 } else { 0 },
                partial_fill_ghost_grace_ms: if is_live { 10_000 } else { 0 },
                defensive_venue_cancel_on_ghost: is_live,
                async_venue_cancel_on_expiry: !settles_locally,
                defer_unbound_expiry_ms: if !settles_locally { 60_000 } else { 0 },
                alert_on_venue_balance_drift: is_live,
            },
            cash_authority,
            settlement: SettlementDriverPolicy {
                drive_locally: settles_locally,
                sim_redeem_fail_attempts: cfg.dry_redeem_fail,
                sim_redeem_manual_flag: cfg.dry_redeem_manual,
            },
            persistence: PersistencePolicy {
                position_durability: if !settles_locally {
                    PositionDurability::SyncAfterFill
                } else {
                    PositionDurability::AsyncBuffered
                },
                use_live_journal_namespace: cfg.mode.may_trade(),
                order_id_prefix: match cfg.mode {
                    Mode::Live => "live",
                    Mode::ReadOnly => "readonly",
                    Mode::Dry => "dry",
                },
                peak_equity_key: crate::service::peak_equity_setting_key(cfg.mode),
            },
        }
    }
}
