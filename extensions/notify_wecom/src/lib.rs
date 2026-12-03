//! Official WeCom / ServerChan [`NotifyPlugin`] with per-key anti-spam rate limiting.

use blitzkrieg_bk_contract::notify::{AlertLevel, NotifyPlugin, SystemAlertEvent};
use blitzkrieg_bk_contract::plugin::BoxFuture;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Default anti-spam cooldown per `(event_type, account_id, venue)` key (5 minutes).
pub const DEFAULT_COOLDOWN_SECS: u64 = 300;
const HTTP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub struct WeComConfig {
    pub webhook_url: String,
    pub cooldown: Duration,
    pub min_level: AlertLevel,
}

struct CooldownEntry {
    last_sent: Instant,
    suppressed: u64,
}

pub struct WeComNotifyPlugin {
    cfg: WeComConfig,
    client: reqwest::Client,
    limiter: Mutex<HashMap<String, CooldownEntry>>,
}

impl WeComNotifyPlugin {
    pub fn new(cfg: WeComConfig) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .timeout(HTTP_TIMEOUT)
            .build()
            .map_err(|e| format!("wecom http client init failed: {e}"))?;
        Ok(Self {
            cfg,
            client,
            limiter: Mutex::new(HashMap::new()),
        })
    }

    /// Build from environment (`BK_NOTIFY_WECOM_WEBHOOK_URL`).
    /// Supports both WeCom group robot webhooks and ServerChan URLs.
    pub fn from_env() -> Result<Option<Self>, String> {
        let url = std::env::var("BK_NOTIFY_WECOM_WEBHOOK_URL").unwrap_or_default();
        if url.trim().is_empty() {
            return Ok(None);
        }
        let cooldown_secs = std::env::var("BK_NOTIFY_COOLDOWN_SECS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_COOLDOWN_SECS);
        Self::new(WeComConfig {
            webhook_url: url.trim().to_string(),
            cooldown: Duration::from_secs(cooldown_secs),
            min_level: AlertLevel::Warn,
        })
        .map(Some)
    }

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

    pub fn build_payload(&self, event: &SystemAlertEvent, suppressed: u64) -> serde_json::Value {
        let scope = event.account_id.as_deref().unwrap_or("global");
        let venue = event.venue.as_deref().unwrap_or("-");
        let title = format!("[{:?}] {:?}", event.level, event.event_type);
        let mut body = format!(
            "{title}\naccount={scope} venue={venue}\n{}\nts={}",
            event.message, event.timestamp_ms
        );
        if suppressed > 0 {
            body.push_str(&format!(
                "\n(suppressed {suppressed} duplicate alerts during cooldown)"
            ));
        }
        if self.cfg.webhook_url.contains("ftqq") {
            serde_json::json!({
                "title": title,
                "desp": body,
            })
        } else {
            serde_json::json!({
                "msgtype": "text",
                "text": { "content": body },
            })
        }
    }
}

impl NotifyPlugin for WeComNotifyPlugin {
    fn name(&self) -> &str {
        "wecom"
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
            let payload = self.build_payload(event, suppressed);
            let resp = self
                .client
                .post(&self.cfg.webhook_url)
                .json(&payload)
                .send()
                .await
                .map_err(|e| format!("wecom webhook request failed: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!("wecom webhook returned HTTP {}", resp.status()));
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blitzkrieg_bk_contract::notify::AlertEventType;

    #[test]
    fn builds_wecom_and_serverchan_payloads_and_enforces_cooldown() {
        let ev = SystemAlertEvent {
            level: AlertLevel::Critical,
            event_type: AlertEventType::DbMismatch,
            account_id: Some("default".to_string()),
            venue: Some("polymarket".to_string()),
            message: "balance drift exceeds 5 USD".to_string(),
            timestamp_ms: 1_796_000_000_000,
        };

        let wecom = WeComNotifyPlugin::new(WeComConfig {
            webhook_url: "http://localhost/wecom".to_string(),
            cooldown: Duration::from_secs(DEFAULT_COOLDOWN_SECS),
            min_level: AlertLevel::Warn,
        })
        .expect("wecom init");
        let p1 = wecom.build_payload(&ev, 0);
        assert_eq!(p1["msgtype"], "text");
        assert!(
            p1["text"]["content"]
                .as_str()
                .unwrap()
                .contains("DbMismatch")
        );

        let sct = WeComNotifyPlugin::new(WeComConfig {
            webhook_url: "http://localhost/ftqq".to_string(),
            cooldown: Duration::from_secs(DEFAULT_COOLDOWN_SECS),
            min_level: AlertLevel::Warn,
        })
        .expect("sct init");
        let p2 = sct.build_payload(&ev, 2);
        assert!(p2["title"].as_str().unwrap().contains("Critical"));
        assert!(p2["desp"].as_str().unwrap().contains("suppressed 2"));

        let t0 = Instant::now();
        assert_eq!(
            wecom.acquire_slot("DbMismatch:default:polymarket", t0),
            Some(0)
        );
        assert_eq!(
            wecom.acquire_slot(
                "DbMismatch:default:polymarket",
                t0 + Duration::from_secs(60)
            ),
            None
        );
        assert_eq!(
            wecom.acquire_slot(
                "DbMismatch:default:polymarket",
                t0 + Duration::from_secs(300)
            ),
            Some(1)
        );
    }
}
