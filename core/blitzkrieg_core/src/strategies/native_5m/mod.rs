//! Opt-in native Rust dual-track implementations for all 18 canonical
//! Smart-Routing 5m strategies. Manifests (`tunables`, `modes`, declarations)
//! remain the single source of truth — loaded directly from each package's
//! `manifest.json` so parameter tuning stays unified between Lua and Rust.

pub mod common;
pub mod expansion;
pub mod kline_structure;
pub mod makers;
pub mod specialists;
pub mod takers;

use std::path::Path;

use blitzkrieg_strategy_api::{MANIFEST_API_VERSION, StrategyMode};

use crate::strategies::{EngineStrategy, GateExemptions};
use crate::strategy_engine::lua_loader::LuaManifest;

use expansion::{ExpansionKind, NativeExpansion5m};
use kline_structure::NativeKlineStructureEdgeMaker;
use makers::{MakerKind, NativeMaker5m};
use specialists::{NativeElevatedVolBreakoutMaker, NativeMinedPanicFlightWinner};
use takers::{NativeTaker5m, TakerKind};

pub struct LoadedNative5m {
    pub name: String,
    pub version: String,
    pub declared_modes: Vec<StrategyMode>,
    pub strategy: Box<dyn EngineStrategy>,
}

/// Returns `true` if `name` has a registered native Rust dual-track.
pub fn has_native_5m(name: &str) -> bool {
    matches!(
        name,
        "early_impulse_5m_taker"
            | "mid_band_impulse_5m_taker"
            | "btc_vol_breakout_5m_taker"
            | "sol_xrp_late_confirm_taker"
            | "mid_reversion_5m_taker"
            | "thin_book_spread_5m_maker"
            | "calm_drift_anchor_5m_maker"
            | "trend_pullback_5m_maker"
            | "hype_bnb_late_anchor_5m_maker"
            | "elevated_mid_surge_5m_maker"
            | "chop_reclaim_5m_maker"
            | "volatile_shock_fade_5m_maker"
            | "elevated_vol_breakout_maker"
            | "mined_panic_flight_winner_g1_1"
            | "eth_major_lag_5m_maker"
            | "late_lockin_5m_taker"
            | "btc_lead_alt_catchup_5m_taker"
            | "kline_structure_edge_5m_maker"
    )
}

/// Attempt to construct the native Rust dual-track for a canonical package
/// directory. Returns `None` for custom/non-canonical packages so the caller
/// falls back seamlessly to `load_lua_package`.
pub fn try_load_native_5m_package(
    dir: &Path,
    account_id: &str,
) -> Option<Result<LoadedNative5m, String>> {
    let manifest_path = dir.join("manifest.json");
    let raw = std::fs::read_to_string(&manifest_path).ok()?;
    let manifest: LuaManifest = serde_json::from_str(&raw).ok()?;
    if !has_native_5m(&manifest.name) {
        return None;
    }

    Some((|| {
        if manifest.api != MANIFEST_API_VERSION {
            return Err(format!(
                "manifest api {} unsupported (this kernel speaks {MANIFEST_API_VERSION})",
                manifest.api
            ));
        }
        let dir_name = dir
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        if manifest.name.is_empty() || manifest.name != dir_name {
            return Err(format!(
                "directory name `{dir_name}` does not match manifest name `{}`",
                manifest.name
            ));
        }
        let declared_modes = match &manifest.modes {
            None => Vec::new(),
            Some(value) => {
                let payload = serde_json::json!({ "modes": value }).to_string();
                blitzkrieg_strategy_api::modes::parse_strategy_modes(&payload)
                    .map_err(|e| format!("manifest modes invalid: {e}"))?
            }
        };
        let exemptions = GateExemptions {
            timing: manifest.gate_exemptions.timing,
            momentum: manifest.gate_exemptions.momentum,
            timing_min_time_left_sec: manifest.gate_exemptions.timing_min_time_left_sec,
        };
        let defaults = manifest.tunables.defaults();
        let string_names = manifest.tunables.string_names();
        let knob_specs =
            crate::strategy_engine::lua_loader::specs_from_tunables(&manifest.tunables);
        let name = manifest.name.clone();
        let acct = account_id.to_string();

        let strategy: Box<dyn EngineStrategy> = match name.as_str() {
            "early_impulse_5m_taker" => Box::new(NativeTaker5m::new(
                name.clone(),
                TakerKind::EarlyImpulse,
                acct,
                manifest.holds_to_settlement,
                manifest.entry_maker,
                manifest.atomic_batch,
                manifest.trailing_exit,
                exemptions,
                defaults,
                string_names,
                knob_specs,
            )),
            "mid_band_impulse_5m_taker" => Box::new(NativeTaker5m::new(
                name.clone(),
                TakerKind::MidBandImpulse,
                acct,
                manifest.holds_to_settlement,
                manifest.entry_maker,
                manifest.atomic_batch,
                manifest.trailing_exit,
                exemptions,
                defaults,
                string_names,
                knob_specs,
            )),
            "btc_vol_breakout_5m_taker" => Box::new(NativeTaker5m::new(
                name.clone(),
                TakerKind::BtcVolBreakout,
                acct,
                manifest.holds_to_settlement,
                manifest.entry_maker,
                manifest.atomic_batch,
                manifest.trailing_exit,
                exemptions,
                defaults,
                string_names,
                knob_specs,
            )),
            "sol_xrp_late_confirm_taker" => Box::new(NativeTaker5m::new(
                name.clone(),
                TakerKind::SolXrpLateConfirm,
                acct,
                manifest.holds_to_settlement,
                manifest.entry_maker,
                manifest.atomic_batch,
                manifest.trailing_exit,
                exemptions,
                defaults,
                string_names,
                knob_specs,
            )),
            "mid_reversion_5m_taker" => Box::new(NativeTaker5m::new(
                name.clone(),
                TakerKind::MidReversion,
                acct,
                manifest.holds_to_settlement,
                manifest.entry_maker,
                manifest.atomic_batch,
                manifest.trailing_exit,
                exemptions,
                defaults,
                string_names,
                knob_specs,
            )),
            "thin_book_spread_5m_maker" => Box::new(NativeMaker5m::new(
                name.clone(),
                MakerKind::ThinBookSpread,
                acct,
                manifest.holds_to_settlement,
                manifest.entry_maker,
                manifest.atomic_batch,
                manifest.trailing_exit,
                exemptions,
                defaults,
                string_names,
                knob_specs,
            )),
            "calm_drift_anchor_5m_maker" => Box::new(NativeMaker5m::new(
                name.clone(),
                MakerKind::CalmDriftAnchor,
                acct,
                manifest.holds_to_settlement,
                manifest.entry_maker,
                manifest.atomic_batch,
                manifest.trailing_exit,
                exemptions,
                defaults,
                string_names,
                knob_specs,
            )),
            "trend_pullback_5m_maker" => Box::new(NativeMaker5m::new(
                name.clone(),
                MakerKind::TrendPullback,
                acct,
                manifest.holds_to_settlement,
                manifest.entry_maker,
                manifest.atomic_batch,
                manifest.trailing_exit,
                exemptions,
                defaults,
                string_names,
                knob_specs,
            )),
            "hype_bnb_late_anchor_5m_maker" => Box::new(NativeMaker5m::new(
                name.clone(),
                MakerKind::HypeBnbLateAnchor,
                acct,
                manifest.holds_to_settlement,
                manifest.entry_maker,
                manifest.atomic_batch,
                manifest.trailing_exit,
                exemptions,
                defaults,
                string_names,
                knob_specs,
            )),
            "elevated_mid_surge_5m_maker" => Box::new(NativeMaker5m::new(
                name.clone(),
                MakerKind::ElevatedMidSurge,
                acct,
                manifest.holds_to_settlement,
                manifest.entry_maker,
                manifest.atomic_batch,
                manifest.trailing_exit,
                exemptions,
                defaults,
                string_names,
                knob_specs,
            )),
            "chop_reclaim_5m_maker" => Box::new(NativeMaker5m::new(
                name.clone(),
                MakerKind::ChopReclaim,
                acct,
                manifest.holds_to_settlement,
                manifest.entry_maker,
                manifest.atomic_batch,
                manifest.trailing_exit,
                exemptions,
                defaults,
                string_names,
                knob_specs,
            )),
            "volatile_shock_fade_5m_maker" => Box::new(NativeMaker5m::new(
                name.clone(),
                MakerKind::VolatileShockFade,
                acct,
                manifest.holds_to_settlement,
                manifest.entry_maker,
                manifest.atomic_batch,
                manifest.trailing_exit,
                exemptions,
                defaults,
                string_names,
                knob_specs,
            )),
            "elevated_vol_breakout_maker" => Box::new(NativeElevatedVolBreakoutMaker::new(
                name.clone(),
                acct,
                manifest.holds_to_settlement,
                manifest.entry_maker,
                manifest.atomic_batch,
                manifest.trailing_exit,
                exemptions,
                defaults,
                string_names,
                knob_specs,
            )),
            "mined_panic_flight_winner_g1_1" => Box::new(NativeMinedPanicFlightWinner::new(
                name.clone(),
                acct,
                manifest.holds_to_settlement,
                manifest.entry_maker,
                manifest.atomic_batch,
                manifest.trailing_exit,
                exemptions,
                defaults,
                string_names,
                knob_specs,
            )),
            "eth_major_lag_5m_maker" => Box::new(NativeExpansion5m::new(
                name.clone(),
                ExpansionKind::EthMajorLagMaker,
                acct,
                manifest.holds_to_settlement,
                manifest.entry_maker,
                manifest.atomic_batch,
                manifest.trailing_exit,
                exemptions,
                defaults,
                string_names,
                knob_specs,
            )),
            "late_lockin_5m_taker" => Box::new(NativeExpansion5m::new(
                name.clone(),
                ExpansionKind::LateLockinTaker,
                acct,
                manifest.holds_to_settlement,
                manifest.entry_maker,
                manifest.atomic_batch,
                manifest.trailing_exit,
                exemptions,
                defaults,
                string_names,
                knob_specs,
            )),
            "btc_lead_alt_catchup_5m_taker" => Box::new(NativeExpansion5m::new(
                name.clone(),
                ExpansionKind::BtcLeadAltCatchupTaker,
                acct,
                manifest.holds_to_settlement,
                manifest.entry_maker,
                manifest.atomic_batch,
                manifest.trailing_exit,
                exemptions,
                defaults,
                string_names,
                knob_specs,
            )),
            "kline_structure_edge_5m_maker" => Box::new(NativeKlineStructureEdgeMaker::new(
                name.clone(),
                acct,
                manifest.holds_to_settlement,
                manifest.entry_maker,
                manifest.atomic_batch,
                manifest.trailing_exit,
                exemptions,
                defaults,
                string_names,
                knob_specs,
            )),
            _ => unreachable!("guarded by has_native_5m"),
        };

        Ok(LoadedNative5m {
            name,
            version: manifest.version,
            declared_modes,
            strategy,
        })
    })())
}
