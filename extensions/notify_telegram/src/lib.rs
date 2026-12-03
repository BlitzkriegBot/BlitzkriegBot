//! Official Telegram Bot [`NotifyPlugin`] with per-key anti-spam rate limiting.

use blitzkrieg_bk_contract::notify::{AlertLevel, NotifyPlugin, SystemAlertEvent};
use blitzkrieg_bk_contract::plugin::BoxFuture;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Default anti-spam cooldown per `(event_type, account_id, venue)` key (5 minutes).
pub const DEFAULT_COOLDOWN_SECS: u64 = 300;
const HTTP_TIMEOUT: Duration = Duration::from_secs(5);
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
    client: reqwest::Client,
    limiter: Mutex<HashMap<String, CooldownEntry>>,
}

impl TelegramNotifyPlugin {
    pub fn new(cfg: TelegramConfig) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .timeout(HTTP_TIMEOUT)
            .build()
            .map_err(|e| format!("telegram http client init failed: {e}"))?;
        Ok(Self {
            cfg,
            client,
            limiter: Mutex::new(HashMap::new()),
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
        let mut out = format!(
            "[{:?}] {:?}\naccount={scope} venue={venue}\n{}\nts={}",
            event.level, event.event_type, event.message, event.timestamp_ms
        );
        if suppressed > 0 {
            out.push_str(&format!(
                "\n(suppressed {suppressed} duplicate alerts during cooldown)"
            ));
        }
        out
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
            let key = event.dedup_key();
            let Some(suppressed) = self.acquire_slot(&key, Instant::now()) else {
                return Ok(());
            };
            let url = format!(
                "{}/bot{}/sendMessage",
                self.cfg.api_base, self.cfg.bot_token
            );
            let payload = serde_json::json!({
                "chat_id": self.cfg.chat_id,
                "text": Self::format_text(event, suppressed),
                "disable_web_page_preview": true,
            });
            let resp = self
                .client
                .post(&url)
                .json(&payload)
                .send()
                .await
                .map_err(|e| format!("telegram request failed: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!("telegram api returned HTTP {}", resp.status()));
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blitzkrieg_bk_contract::notify::AlertEventType;

    fn test_plugin(cooldown_secs: u64) -> TelegramNotifyPlugin {
        TelegramNotifyPlugin::new(TelegramConfig {
            bot_token: "test-token".to_string(),
            chat_id: "12345".to_string(),
            cooldown: Duration::from_secs(cooldown_secs),
            min_level: AlertLevel::Warn,
            api_base: DEFAULT_API_BASE.to_string(),
        })
        .expect("plugin init")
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
        // Different event key is independent and allowed immediately.
        assert_eq!(
            plugin.acquire_slot("LossBreaker:default:*", t0 + Duration::from_secs(10)),
            Some(0)
        );
        // After cooldown expires, delivery resumes and reports 2 suppressed events.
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
}
