//! External notification plugin contract.
//!
//! Keeps the core trading kernel strictly free of messaging SDKs and HTTP
//! transports: the kernel only emits [`SystemAlertEvent`] values to registered
//! [`NotifyPlugin`] implementations living under `extensions/notify_*`.

use crate::plugin::BoxFuture;
use serde::{Deserialize, Serialize};

/// Severity tier for system-level operational and risk alerts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AlertLevel {
    Info,
    Warn,
    Critical,
}

/// Standardized kernel alert categories routed to external notification plugins.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertEventType {
    LossBreaker,
    AccountAutoFrozen,
    WsDisconnected,
    UnverifiableExpiry,
    AbnormalClose,
    DbMismatch,
    SlippageRejected,
    WatchdogTripped,
    OrderPlaced,
    PositionClosed,
    Custom(String),
}

impl AlertEventType {
    /// Trade execution lifecycle events (order placements and position closes)
    /// bypass anti-spam alert cooldowns so every trade is reported promptly.
    pub fn is_trade_execution(&self) -> bool {
        matches!(self, Self::OrderPlaced | Self::PositionClosed)
    }
}

/// Immutable alert payload emitted by the core kernel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemAlertEvent {
    pub level: AlertLevel,
    pub event_type: AlertEventType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub venue: Option<String>,
    pub message: String,
    pub timestamp_ms: i64,
}

impl SystemAlertEvent {
    /// Stable deduplication key used by rate limiters (anti-spam window).
    pub fn dedup_key(&self) -> String {
        format!(
            "{:?}:{}:{}",
            self.event_type,
            self.account_id.as_deref().unwrap_or("*"),
            self.venue.as_deref().unwrap_or("*"),
        )
    }
}

/// Normalized inbound user message polled from any bidirectional [`NotifyPlugin`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InboundChatMessage {
    pub channel: String,
    pub chat_id: String,
    pub sender_id: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_token: Option<String>,
    pub timestamp_ms: i64,
}

/// Target envelope for sending a direct reply back to an inbound user message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatReplyTarget {
    pub chat_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_token: Option<String>,
}

/// External notification plugin contract.
/// Implementations must live outside `blitzkrieg_core`.
pub trait NotifyPlugin: Send + Sync {
    /// Stable plugin identifier (e.g. `"telegram"`, `"clawbot"`).
    fn name(&self) -> &str;

    /// Minimum alert level this plugin subscribes to (defaults to `Warn`).
    fn min_level(&self) -> AlertLevel {
        AlertLevel::Warn
    }

    /// Deliver one alert asynchronously. Implementations must enforce a bounded
    /// timeout and return `Err(reason)` on failure without panicking.
    fn send_alert<'a>(&'a self, event: &'a SystemAlertEvent) -> BoxFuture<'a, Result<(), String>>;

    /// Poll for new inbound user messages from this channel.
    /// Plugins must enforce their configured sender/chat allowlist before
    /// returning messages. Default is a no-op for one-way alert-only plugins.
    fn poll_messages<'a>(&'a self) -> BoxFuture<'a, Result<Vec<InboundChatMessage>, String>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Deliver a direct text reply back to a user message on this channel.
    /// Default returns an error for one-way alert-only plugins.
    fn send_reply<'a>(
        &'a self,
        _target: &'a ChatReplyTarget,
        _text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Err("direct reply not supported by this notify plugin".to_string()) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alert_level_ordering_and_dedup_key_are_stable() {
        assert!(AlertLevel::Info < AlertLevel::Warn);
        assert!(AlertLevel::Warn < AlertLevel::Critical);

        let ev = SystemAlertEvent {
            level: AlertLevel::Critical,
            event_type: AlertEventType::LossBreaker,
            account_id: Some("acct-a".to_string()),
            venue: Some("polymarket".to_string()),
            message: "daily loss breaker tripped".to_string(),
            timestamp_ms: 1_796_000_000_000,
        };
        assert_eq!(ev.dedup_key(), "LossBreaker:acct-a:polymarket");
        assert!(!ev.event_type.is_trade_execution());

        let json = serde_json::to_string(&ev).expect("serialize alert event");
        let back: SystemAlertEvent = serde_json::from_str(&json).expect("deserialize alert event");
        assert_eq!(back, ev);

        assert!(AlertEventType::OrderPlaced.is_trade_execution());
        assert!(AlertEventType::PositionClosed.is_trade_execution());
        let trade_ev = SystemAlertEvent {
            level: AlertLevel::Warn,
            event_type: AlertEventType::OrderPlaced,
            account_id: Some("default".to_string()),
            venue: Some("polymarket".to_string()),
            message: "order placed".to_string(),
            timestamp_ms: 1_796_000_000_123,
        };
        let trade_json = serde_json::to_string(&trade_ev).expect("serialize trade alert");
        assert!(trade_json.contains("order_placed"));
        let trade_back: SystemAlertEvent =
            serde_json::from_str(&trade_json).expect("deserialize trade alert");
        assert_eq!(trade_back, trade_ev);
    }
}
