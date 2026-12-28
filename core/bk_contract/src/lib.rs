//! `blitzkrieg-bk-contract` — the canonical market-plugin contract (issue #840,
//! Wave 1).
//!
//! This crate owns the types and traits that cross the market-plugin boundary;
//! `blitzkrieg_market_api` re-exports them unchanged (`pub use
//! blitzkrieg_bk_contract::…`), so every existing import path keeps compiling
//! with one single definition behind it. The crate is deliberately a leaf:
//! deps = serde/serde_json/rust_decimal plus chrono/chrono-tz for the
//! shared America/New_York noon daily window, no internal dependencies, and
//! nothing here performs I/O — the unified mapping ledger's std::fs
//! persistence stays in `blitzkrieg-market-api` under
//! `blitzkrieg_market_api::unified::ledger`.
//!
//! The module tree mirrors the old `blitzkrieg_market_api` layout verbatim, so
//! doc links inside the files that moved (`super::matching::…`,
//! `crate::net::…`) resolve exactly as they did before the move.

pub mod account;
pub mod decimal;
pub mod et_noon;
pub mod event_api;
pub mod execution_api;
pub mod fee;
pub mod kline;
pub mod market_data_api;
pub mod modes;
pub mod net;
pub mod notify;
pub mod plugin;
pub mod risk_api;
pub mod risk_decision;
pub mod saas;
pub mod strategy_api;
pub mod tenant;
pub mod thesis;
pub mod tool;
pub mod types;
pub mod unified;
pub mod unified_execution;

pub use account::{AccountId, DEFAULT_ACCOUNT_ID, default_account_id};
pub use fee::{FeeModel, FeeRole};
pub use kline::{Kline, KlineInterval};
pub use modes::{MarketCapabilities, MarketMode, MarketStructure, ModeError};
pub use notify::{AlertEventType, AlertLevel, NotifyPlugin, SystemAlertEvent};
pub use plugin::{
    BoxFuture, DataFamilyPlan, DataFeed, MarketDiscovery, MarketHost, MarketPlugin, OrderExecutor,
    PollUrgency, SubscriptionControl,
};
pub use saas::{
    NoopSaasHook, SAAS_HOOK_API_VERSION, SaasExtensionHook, TenantEntitlement, UsageSnapshot,
};
pub use tenant::{
    ContractError, ContractErrorCode, DEFAULT_LOCAL_TENANT_ID, IdempotencyScope, TenantFeatures,
    TenantId, TenantScope, default_local_tenant_id,
};
pub use tool::{
    ToolActionSpec, ToolCapability, ToolCategory, ToolContext, ToolHealth, ToolInvokeRequest,
    ToolInvokeResponse, ToolPlugin, ToolPluginInfo, ToolPluginRegistry,
};
pub use types::*;
pub use unified::{HedgeVerdict, UnifiedEvent};

pub use et_noon::{et_noon_end_sec, et_noon_start_sec};
