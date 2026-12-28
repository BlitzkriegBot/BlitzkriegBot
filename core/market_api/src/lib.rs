//! `blitzkrieg-market-api` — the market-plugin contract.
//!
//! Market-agnostic domain DTOs plus the software seam that lets a specific venue
//! (Polymarket, Binance, …) live in its own crate while the trading core stays
//! venue-free. This crate deliberately has **no internal dependencies**, so both
//! `blitzkrieg-core` and every `extensions/*` crate can depend on it without
//! forming a Cargo dependency cycle.
//!
//! Since issue #840 (Wave 1) the types and traits below live canonically in
//! `blitzkrieg-bk-contract`; this crate re-exports every old path unchanged
//! (`pub use blitzkrieg_bk_contract::…`), so consumers compile untouched with a
//! single definition behind them. What remains implemented HERE is the unified
//! mapping ledger (`std::fs` persistence is implementation, not contract) —
//! re-exported into the `unified` facade so
//! `blitzkrieg_market_api::unified::ledger` keeps resolving.

pub use blitzkrieg_bk_contract::account;
pub use blitzkrieg_bk_contract::decimal;
pub use blitzkrieg_bk_contract::event_api;
pub use blitzkrieg_bk_contract::execution_api;
pub use blitzkrieg_bk_contract::fee;
pub use blitzkrieg_bk_contract::kline;
pub use blitzkrieg_bk_contract::market_data_api;
pub use blitzkrieg_bk_contract::modes;
pub use blitzkrieg_bk_contract::net;
pub use blitzkrieg_bk_contract::notify;
pub use blitzkrieg_bk_contract::plugin;
pub use blitzkrieg_bk_contract::risk_api;
pub use blitzkrieg_bk_contract::risk_decision;
pub use blitzkrieg_bk_contract::saas;
pub use blitzkrieg_bk_contract::strategy_api;
pub use blitzkrieg_bk_contract::tenant;
pub use blitzkrieg_bk_contract::thesis;
pub use blitzkrieg_bk_contract::types;
pub use blitzkrieg_bk_contract::unified_execution;

pub mod unified;

pub use blitzkrieg_bk_contract::account::{AccountId, DEFAULT_ACCOUNT_ID, default_account_id};
pub use blitzkrieg_bk_contract::fee::{FeeModel, FeeRole};
pub use blitzkrieg_bk_contract::kline::{Kline, KlineInterval};
pub use blitzkrieg_bk_contract::modes::{
    MarketCapabilities, MarketMode, MarketStructure, ModeError, StrategyMode, mode_wire_json,
    modes_payload_json, parse_strategy_modes,
};
pub use blitzkrieg_bk_contract::notify::{
    AlertEventType, AlertLevel, ChatReplyTarget, InboundChatMessage, NotifyPlugin, SystemAlertEvent,
};
pub use blitzkrieg_bk_contract::plugin::{
    BoxFuture, DataFamilyPlan, DataFeed, MarketDiscovery, MarketHost, MarketPlugin, OrderExecutor,
    PollUrgency, SubscriptionControl,
};
pub use blitzkrieg_bk_contract::types::*;
pub use unified::{HedgeVerdict, UnifiedEvent};

pub use blitzkrieg_bk_contract::{et_noon_end_sec, et_noon_start_sec};
