//! Polymarket Nex matching-engine adapter & seamless cutover routing layer.

use crate::gamma::PositionSystem;
use blitzkrieg_bk_contract::{CoreError, CoreErrorCode, Side};

pub const DEFAULT_MAINNET_CHAIN_ID: u64 = 137;
pub const DEFAULT_NEX_SANDBOX_CHAIN_ID: u64 = 80002;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PolymarketEngineProfile {
    #[default]
    Clob,
    Nex,
    NexSandbox,
}

impl PolymarketEngineProfile {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("nex") | Some("nex_prod") | Some("nex-prod") => Self::Nex,
            Some("nex_sandbox") | Some("nex-sandbox") | Some("sandbox") | Some("amoy") => {
                Self::NexSandbox
            }
            _ => Self::Clob,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Clob => "clob",
            Self::Nex => "nex",
            Self::NexSandbox => "nex_sandbox",
        }
    }

    pub fn default_chain_id(self) -> u64 {
        match self {
            Self::Clob | Self::Nex => DEFAULT_MAINNET_CHAIN_ID,
            Self::NexSandbox => DEFAULT_NEX_SANDBOX_CHAIN_ID,
        }
    }

    pub fn is_nex_family(self) -> bool {
        matches!(self, Self::Nex | Self::NexSandbox)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolymarketEndpoints {
    pub profile: PolymarketEngineProfile,
    pub clob_url: String,
    pub gamma_url: String,
    pub ws_url: String,
    pub chain_id: u64,
}

pub trait PolymarketOrderRouter: Send + Sync {
    fn profile(&self) -> PolymarketEngineProfile;
    fn endpoints(&self) -> &PolymarketEndpoints;
    fn default_position_system(&self) -> PositionSystem;
    fn check_order_allowed(&self, side: Side) -> Result<(), CoreError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NexVenueState {
    Normal,
    MaintenanceHalt,
    CloseOnlyWindow,
}

pub fn classify_nex_error(raw: &str) -> NexVenueState {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("close-only")
        || lower.contains("close_only")
        || lower.contains("reduce-only")
        || lower.contains("reduce_only")
    {
        return NexVenueState::CloseOnlyWindow;
    }
    if lower.contains("maintenance")
        || lower.contains("engine_migrating")
        || lower.contains("market_halted")
        || lower.contains("trading_halted")
        || lower.contains("503 service unavailable")
    {
        return NexVenueState::MaintenanceHalt;
    }
    NexVenueState::Normal
}

fn non_empty_env<F>(get: &F, key: &str) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    get(key)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn truthy_env<F>(get: &F, key: &str) -> bool
where
    F: Fn(&str) -> Option<String>,
{
    matches!(
        get(key).map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "true" | "yes" | "on")
    )
}

pub fn resolve_endpoints_with<F>(get: F) -> PolymarketEndpoints
where
    F: Fn(&str) -> Option<String>,
{
    let profile = PolymarketEngineProfile::parse(get("POLYMARKET_ENGINE").as_deref());

    let clob_url = if profile.is_nex_family() {
        non_empty_env(&get, "POLYMARKET_NEX_CLOB_URL")
            .or_else(|| non_empty_env(&get, "CLOB_API_URL"))
    } else {
        non_empty_env(&get, "CLOB_API_URL")
    }
    .unwrap_or_else(|| crate::venue::DEFAULT_CLOB_URL.to_string());

    let gamma_url = if profile.is_nex_family() {
        non_empty_env(&get, "POLYMARKET_NEX_GAMMA_URL")
            .or_else(|| non_empty_env(&get, "POLYMARKET_GAMMA_URL"))
            .or_else(|| non_empty_env(&get, "GAMMA_API_URL"))
    } else {
        non_empty_env(&get, "POLYMARKET_GAMMA_URL").or_else(|| non_empty_env(&get, "GAMMA_API_URL"))
    }
    .unwrap_or_else(|| crate::venue::GAMMA_URL.to_string());

    let ws_url = if profile.is_nex_family() {
        non_empty_env(&get, "POLYMARKET_NEX_WS_URL")
            .or_else(|| non_empty_env(&get, "POLYMARKET_WS_URL"))
    } else {
        non_empty_env(&get, "POLYMARKET_WS_URL")
    }
    .unwrap_or_else(|| crate::venue::DEFAULT_WS_URL.to_string());

    let chain_id = non_empty_env(&get, "POLYMARKET_CHAIN_ID")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or_else(|| profile.default_chain_id());

    PolymarketEndpoints {
        profile,
        clob_url,
        gamma_url,
        ws_url,
        chain_id,
    }
}

pub fn resolve_endpoints() -> PolymarketEndpoints {
    resolve_endpoints_with(|k| std::env::var(k).ok())
}

#[derive(Debug, Clone)]
pub struct NexEngineAdapter {
    endpoints: PolymarketEndpoints,
    close_only: bool,
    force_position_v2: bool,
}

impl NexEngineAdapter {
    pub fn from_env_with<F>(get: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let close_only = truthy_env(&get, "POLYMARKET_CLOSE_ONLY");
        let force_position_v2 = truthy_env(&get, "POLYMARKET_FORCE_POSITION_V2");
        let endpoints = resolve_endpoints_with(get);
        Self {
            endpoints,
            close_only,
            force_position_v2,
        }
    }

    pub fn from_env() -> Self {
        Self::from_env_with(|k| std::env::var(k).ok())
    }

    pub fn is_close_only(&self) -> bool {
        self.close_only
    }

    /// Like [`PolymarketOrderRouter::check_order_allowed`], but exempts
    /// synthetic hedge-exit BUY orders (`exit-hedge:*`) so close-only mode
    /// never traps losing positions when direct bid liquidity is empty.
    pub fn check_order_allowed_with_key(
        &self,
        side: Side,
        internal_key: &str,
    ) -> Result<(), CoreError> {
        let is_hedge_exit = internal_key.starts_with("exit-hedge:")
            || internal_key.starts_with("exit-hedge-maker:")
            || internal_key.starts_with("exit-hedge-escape:");
        if self.close_only && matches!(side, Side::Buy) && !is_hedge_exit {
            return Err(CoreError::new(
                CoreErrorCode::VenueError,
                "polymarket close-only mode active (POLYMARKET_CLOSE_ONLY=1): blocking new BUY entry while allowing SELL and hedge exits",
            ));
        }
        Ok(())
    }
}

impl PolymarketOrderRouter for NexEngineAdapter {
    fn profile(&self) -> PolymarketEngineProfile {
        self.endpoints.profile
    }

    fn endpoints(&self) -> &PolymarketEndpoints {
        &self.endpoints
    }

    fn default_position_system(&self) -> PositionSystem {
        if self.force_position_v2 {
            PositionSystem::V2Position
        } else {
            PositionSystem::CtfToken
        }
    }

    fn check_order_allowed(&self, side: Side) -> Result<(), CoreError> {
        if self.close_only && matches!(side, Side::Buy) {
            return Err(CoreError::new(
                CoreErrorCode::VenueError,
                "polymarket close-only mode active (POLYMARKET_CLOSE_ONLY=1): blocking new BUY entry while allowing SELL exits",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env_map(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        move |k: &str| map.get(k).cloned()
    }

    #[test]
    fn default_profile_preserves_legacy_clob_endpoints_and_ignores_nex_overrides() {
        let ep = resolve_endpoints_with(env_map(&[(
            "POLYMARKET_NEX_CLOB_URL",
            "https://clob.example",
        )]));
        assert_eq!(ep.profile, PolymarketEngineProfile::Clob);
        assert_eq!(ep.clob_url, crate::venue::DEFAULT_CLOB_URL);
        assert_eq!(ep.gamma_url, crate::venue::GAMMA_URL);
        assert_eq!(ep.ws_url, crate::venue::DEFAULT_WS_URL);
        assert_eq!(ep.chain_id, DEFAULT_MAINNET_CHAIN_ID);
    }

    #[test]
    fn nex_profile_prefers_nex_urls_and_falls_back_to_standard_overrides() {
        let ep = resolve_endpoints_with(env_map(&[
            ("POLYMARKET_ENGINE", "nex"),
            ("POLYMARKET_NEX_CLOB_URL", "https://clob.example"),
            ("POLYMARKET_GAMMA_URL", "https://gamma.example"),
            ("POLYMARKET_NEX_WS_URL", "wss://ws.example"),
        ]));
        assert_eq!(ep.profile, PolymarketEngineProfile::Nex);
        assert_eq!(ep.clob_url, "https://clob.example");
        assert_eq!(ep.gamma_url, "https://gamma.example");
        assert_eq!(ep.ws_url, "wss://ws.example");
        assert_eq!(ep.chain_id, DEFAULT_MAINNET_CHAIN_ID);
    }

    #[test]
    fn nex_sandbox_defaults_to_amoy_chain_id_and_allows_override() {
        let ep = resolve_endpoints_with(env_map(&[("POLYMARKET_ENGINE", "nex_sandbox")]));
        assert_eq!(ep.profile, PolymarketEngineProfile::NexSandbox);
        assert_eq!(ep.chain_id, DEFAULT_NEX_SANDBOX_CHAIN_ID);

        let ep2 = resolve_endpoints_with(env_map(&[
            ("POLYMARKET_ENGINE", "nex_sandbox"),
            ("POLYMARKET_CHAIN_ID", "137"),
        ]));
        assert_eq!(ep2.chain_id, 137);
    }

    #[test]
    fn close_only_mode_blocks_entries_but_always_allows_exits() {
        let adapter = NexEngineAdapter::from_env_with(env_map(&[
            ("POLYMARKET_ENGINE", "nex"),
            ("POLYMARKET_CLOSE_ONLY", "1"),
            ("POLYMARKET_FORCE_POSITION_V2", "true"),
        ]));
        assert!(adapter.is_close_only());
        assert_eq!(
            adapter.default_position_system(),
            PositionSystem::V2Position
        );
        assert!(adapter.check_order_allowed(Side::Buy).is_err());
        assert!(adapter.check_order_allowed(Side::Sell).is_ok());
    }

    #[test]
    fn classify_nex_error_distinguishes_close_only_and_maintenance() {
        assert_eq!(
            classify_nex_error("400 Bad Request: engine in close-only mode"),
            NexVenueState::CloseOnlyWindow
        );
        assert_eq!(
            classify_nex_error("503 Service Unavailable: scheduled maintenance"),
            NexVenueState::MaintenanceHalt
        );
        assert_eq!(
            classify_nex_error("insufficient balance"),
            NexVenueState::Normal
        );
    }
}
