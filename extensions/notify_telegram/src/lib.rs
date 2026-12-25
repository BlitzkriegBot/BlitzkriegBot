//! Official Telegram Bot [`NotifyPlugin`] built on [`teloxide_core::Bot`] with
//! per-key anti-spam rate limiting and bidirectional interactive chat support.

use blitzkrieg_bk_contract::notify::{
    AlertLevel, ChatReplyTarget, InboundChatMessage, NotifyPlugin, SystemAlertEvent,
};
use blitzkrieg_bk_contract::plugin::BoxFuture;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use teloxide_core::Bot;
use teloxide_core::payloads::{GetUpdatesSetters, SendMessageSetters};
use teloxide_core::requests::{Request, Requester};
use teloxide_core::types::{ChatId, LinkPreviewOptions, Recipient, UpdateKind};
use url::Url;

/// Default anti-spam cooldown per `(event_type, account_id, venue)` key (5 minutes).
pub const DEFAULT_COOLDOWN_SECS: u64 = 300;
const DEFAULT_API_BASE: &str = "https://api.telegram.org";

#[derive(Debug, Clone)]
pub struct TelegramConfig {
    pub bot_token: String,
    pub chat_id: String,
    pub cooldown: Duration,
    pub min_level: AlertLevel,
    pub api_base: String,
}

struct CooldownEntry {
    last_sent: Instant,
    suppressed: u64,
}

pub struct TelegramNotifyPlugin {
    cfg: TelegramConfig,
    bot: Bot,
    recipient: Recipient,
    limiter: Mutex<HashMap<String, CooldownEntry>>,
    next_update_offset: Mutex<Option<i32>>,
}

fn parse_recipient(raw: &str) -> Result<Recipient, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("telegram chat_id is empty".to_string());
    }
    if let Ok(id) = trimmed.parse::<i64>() {
        Ok(Recipient::Id(ChatId(id)))
    } else {
        Ok(Recipient::ChannelUsername(trimmed.to_string()))
    }
}

fn disabled_link_preview() -> LinkPreviewOptions {
    LinkPreviewOptions {
        is_disabled: true,
        url: None,
        prefer_small_media: false,
        prefer_large_media: false,
        show_above_text: false,
    }
}

impl TelegramNotifyPlugin {
    pub fn new(mut cfg: TelegramConfig) -> Result<Self, String> {
        cfg.bot_token = cfg.bot_token.trim().to_string();
        cfg.chat_id = cfg.chat_id.trim().to_string();
        cfg.api_base = cfg.api_base.trim().trim_end_matches('/').to_string();
        if cfg.bot_token.is_empty() {
            return Err("telegram bot_token is empty".to_string());
        }
        let recipient = parse_recipient(&cfg.chat_id)?;
        let mut bot = Bot::new(cfg.bot_token.clone());
        if !cfg.api_base.is_empty() && cfg.api_base != DEFAULT_API_BASE {
            let api_url = Url::parse(&cfg.api_base)
                .map_err(|e| format!("invalid telegram api_base url: {e}"))?;
            bot = bot.set_api_url(api_url);
        }
        Ok(Self {
            cfg,
            bot,
            recipient,
            limiter: Mutex::new(HashMap::new()),
            next_update_offset: Mutex::new(None),
        })
    }

    /// Build from environment (`BK_NOTIFY_TELEGRAM_BOT_TOKEN` and `BK_NOTIFY_TELEGRAM_CHAT_ID`).
    /// Returns `Ok(None)` when credentials are not configured.
    pub fn from_env() -> Result<Option<Self>, String> {
        let token = std::env::var("BK_NOTIFY_TELEGRAM_BOT_TOKEN").unwrap_or_default();
        let chat_id = std::env::var("BK_NOTIFY_TELEGRAM_CHAT_ID").unwrap_or_default();
        if token.trim().is_empty() || chat_id.trim().is_empty() {
            return Ok(None);
        }
        let cooldown_secs = std::env::var("BK_NOTIFY_COOLDOWN_SECS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_COOLDOWN_SECS);
        let api_base = std::env::var("BK_NOTIFY_TELEGRAM_API_BASE")
            .ok()
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_API_BASE.to_string());
        Self::new(TelegramConfig {
            bot_token: token.trim().to_string(),
            chat_id: chat_id.trim().to_string(),
            cooldown: Duration::from_secs(cooldown_secs),
            min_level: AlertLevel::Warn,
            api_base,
        })
        .map(Some)
    }

    /// Rate-limit check per deduplication key.
    /// Returns `Some(suppressed_count)` when delivery is allowed, or `None` when suppressed.
    pub fn acquire_slot(&self, key: &str, now: Instant) -> Option<u64> {
        let mut map = self.limiter.lock().unwrap_or_else(|p| p.into_inner());
        match map.get_mut(key) {
            Some(entry) if now.duration_since(entry.last_sent) < self.cfg.cooldown => {
                entry.suppressed = entry.suppressed.saturating_add(1);
                None
            }
            Some(entry) => {
                let prev = entry.suppressed;
                entry.last_sent = now;
                entry.suppressed = 0;
                Some(prev)
            }
            None => {
                map.insert(
                    key.to_string(),
                    CooldownEntry {
                        last_sent: now,
                        suppressed: 0,
                    },
                );
                Some(0)
            }
        }
    }

    pub fn format_text(event: &SystemAlertEvent, suppressed: u64) -> String {
        let scope = event.account_id.as_deref().unwrap_or("global");
        let venue = event.venue.as_deref().unwrap_or("-");
        let header = match event.event_type {
            blitzkrieg_bk_contract::notify::AlertEventType::OrderPlaced => {
                "[BlitzkriegBot] 下单通知".to_string()
            }
            blitzkrieg_bk_contract::notify::AlertEventType::PositionClosed => {
                "[BlitzkriegBot] 平仓通知".to_string()
            }
            _ => format!("[{:?}] {:?}", event.level, event.event_type),
        };
        let mut out = format!(
            "{header}\naccount={scope} venue={venue}\n{}\nts={}",
            event.message, event.timestamp_ms
        );
        if suppressed > 0 {
            out.push_str(&format!(
                "\n(suppressed {suppressed} duplicate alerts during cooldown)"
            ));
        }
        out
    }

    fn matches_configured_chat(&self, chat_id: ChatId, username: Option<&str>) -> bool {
        match &self.recipient {
            Recipient::Id(expected) => *expected == chat_id,
            Recipient::ChannelUsername(expected) => {
                let norm = expected.trim_start_matches('@');
                username.is_some_and(|u| u.eq_ignore_ascii_case(norm))
            }
        }
    }
}

impl NotifyPlugin for TelegramNotifyPlugin {
    fn name(&self) -> &str {
        "telegram"
    }

    fn min_level(&self) -> AlertLevel {
        self.cfg.min_level
    }

    fn send_alert<'a>(&'a self, event: &'a SystemAlertEvent) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if event.level < self.cfg.min_level {
                return Ok(());
            }
            let suppressed = if event.event_type.is_trade_execution() {
                0
            } else {
                let key = event.dedup_key();
                let Some(s) = self.acquire_slot(&key, Instant::now()) else {
                    return Ok(());
                };
                s
            };
            let text = Self::format_text(event, suppressed);
            self.bot
                .send_message(self.recipient.clone(), text)
                .link_preview_options(disabled_link_preview())
                .send()
                .await
                .map(|_| ())
                .map_err(|e| format!("teloxide send_message failed: {e}"))
        })
    }

    fn poll_messages<'a>(&'a self) -> BoxFuture<'a, Result<Vec<InboundChatMessage>, String>> {
        Box::pin(async move {
            let offset = {
                let guard = self
                    .next_update_offset
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                *guard
            };
            let mut req = self.bot.get_updates().timeout(0);
            if let Some(off) = offset {
                req = req.offset(off);
            }
            let updates = req
                .send()
                .await
                .map_err(|e| format!("teloxide get_updates failed: {e}"))?;

            let mut max_seen: Option<i32> = None;
            let mut out = Vec::new();
            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);

            for upd in updates {
                let next_off = (upd.id.0 as i32).saturating_add(1);
                max_seen = Some(max_seen.map_or(next_off, |prev| prev.max(next_off)));
                let UpdateKind::Message(msg) = upd.kind else {
                    continue;
                };
                if !self.matches_configured_chat(msg.chat.id, msg.chat.username()) {
                    continue;
                }
                let Some(text) = msg.text().map(str::trim).filter(|s| !s.is_empty()) else {
                    continue;
                };
                let sender_id = msg
                    .from
                    .as_ref()
                    .map(|u| u.id.0.to_string())
                    .unwrap_or_else(|| msg.chat.id.0.to_string());
                out.push(InboundChatMessage {
                    channel: "telegram".to_string(),
                    chat_id: msg.chat.id.0.to_string(),
                    sender_id,
                    text: text.to_string(),
                    reply_token: None,
                    timestamp_ms: now_ms,
                });
            }

            if let Some(next_off) = max_seen {
                let mut guard = self
                    .next_update_offset
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                *guard = Some(next_off);
            }
            Ok(out)
        })
    }

    fn send_reply<'a>(
        &'a self,
        target: &'a ChatReplyTarget,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let recipient =
                parse_recipient(&target.chat_id).unwrap_or_else(|_| self.recipient.clone());
            self.bot
                .send_message(recipient, text.to_string())
                .link_preview_options(disabled_link_preview())
                .send()
                .await
                .map(|_| ())
                .map_err(|e| format!("teloxide send_reply failed: {e}"))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blitzkrieg_bk_contract::notify::AlertEventType;

    fn test_plugin(cooldown_secs: u64) -> TelegramNotifyPlugin {
        TelegramNotifyPlugin::new(TelegramConfig {
            bot_token: "123456:test-token".to_string(),
            chat_id: "-10012345".to_string(),
            cooldown: Duration::from_secs(cooldown_secs),
            min_level: AlertLevel::Warn,
            api_base: DEFAULT_API_BASE.to_string(),
        })
        .expect("plugin init")
    }

    #[test]
    fn parse_recipient_handles_numeric_chat_id_and_channel_username() {
        assert_eq!(
            parse_recipient("-10012345").unwrap(),
            Recipient::Id(ChatId(-10012345))
        );
        assert_eq!(
            parse_recipient("@my_alerts_channel").unwrap(),
            Recipient::ChannelUsername("@my_alerts_channel".to_string())
        );
        assert!(parse_recipient("   ").is_err());
    }

    #[test]
    fn allowlist_matches_only_configured_chat() {
        let plugin = test_plugin(DEFAULT_COOLDOWN_SECS);
        assert!(plugin.matches_configured_chat(ChatId(-10012345), None));
        assert!(!plugin.matches_configured_chat(ChatId(999999), None));
    }

    #[test]
    fn rate_limiter_suppresses_duplicates_within_five_minutes_and_reports_count() {
        let plugin = test_plugin(DEFAULT_COOLDOWN_SECS);
        let t0 = Instant::now();
        let key = "WsDisconnected:*:polymarket";

        assert_eq!(plugin.acquire_slot(key, t0), Some(0));
        assert_eq!(plugin.acquire_slot(key, t0 + Duration::from_secs(10)), None);
        assert_eq!(
            plugin.acquire_slot(key, t0 + Duration::from_secs(299)),
            None
        );
        assert_eq!(
            plugin.acquire_slot("LossBreaker:default:*", t0 + Duration::from_secs(10)),
            Some(0)
        );
        assert_eq!(
            plugin.acquire_slot(key, t0 + Duration::from_secs(300)),
            Some(2)
        );
    }

    #[test]
    fn formatted_alert_contains_scope_and_suppressed_footer() {
        let ev = SystemAlertEvent {
            level: AlertLevel::Critical,
            event_type: AlertEventType::UnverifiableExpiry,
            account_id: Some("live-1".to_string()),
            venue: Some("polymarket".to_string()),
            message: "unverifiable settlement exposure detected".to_string(),
            timestamp_ms: 1_796_000_000_000,
        };
        let text = TelegramNotifyPlugin::format_text(&ev, 3);
        assert!(text.contains("Critical"));
        assert!(text.contains("account=live-1"));
        assert!(text.contains("suppressed 3 duplicate alerts"));
    }

    #[test]
    fn trade_execution_events_use_readable_titles() {
        let placed = SystemAlertEvent {
            level: AlertLevel::Warn,
            event_type: AlertEventType::OrderPlaced,
            account_id: Some("default".to_string()),
            venue: Some("polymarket".to_string()),
            message: "买入 BTC UP | 价格: $0.80 × 24.37 股".to_string(),
            timestamp_ms: 1_796_000_000_001,
        };
        let placed_text = TelegramNotifyPlugin::format_text(&placed, 0);
        assert!(placed_text.contains("[BlitzkriegBot] 下单通知"));
        assert!(placed_text.contains("买入 BTC UP"));

        let closed = SystemAlertEvent {
            level: AlertLevel::Warn,
            event_type: AlertEventType::PositionClosed,
            account_id: Some("default".to_string()),
            venue: Some("polymarket".to_string()),
            message: "平仓 BTC UP | 净盈亏: +$4.80".to_string(),
            timestamp_ms: 1_796_000_000_002,
        };
        let closed_text = TelegramNotifyPlugin::format_text(&closed, 0);
        assert!(closed_text.contains("[BlitzkriegBot] 平仓通知"));
        assert!(closed_text.contains("平仓 BTC UP"));
    }
}
