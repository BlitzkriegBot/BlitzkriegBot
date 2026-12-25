//! Official Weixin ClawBot (iLink Bot) [`NotifyPlugin`] with per-key anti-spam
//! rate limiting, automatic `context_token` refresh, and bidirectional chat support.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use blitzkrieg_bk_contract::notify::{
    AlertLevel, ChatReplyTarget, InboundChatMessage, NotifyPlugin, SystemAlertEvent,
};
use blitzkrieg_bk_contract::plugin::BoxFuture;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Default anti-spam cooldown per `(event_type, account_id, venue)` key (5 minutes).
pub const DEFAULT_COOLDOWN_SECS: u64 = 300;
/// Default Tencent iLink Bot API base URL.
pub const DEFAULT_API_BASE: &str = "https://ilinkai.weixin.qq.com";

const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const CHANNEL_VERSION: &str = "2.4.10";
// `(2 << 16) | (4 << 8) | 10 = 132106` matching `channel_version`.
const CLIENT_VERSION_HEADER: &str = "132106";

static UIN_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
pub struct ClawBotConfig {
    pub bot_token: String,
    pub user_id: String,
    pub base_url: String,
    pub context_token: Option<String>,
    pub cooldown: Duration,
    pub min_level: AlertLevel,
}

struct CooldownEntry {
    last_sent: Instant,
    suppressed: u64,
}

#[derive(Debug, Deserialize)]
struct GetUpdatesResponse {
    #[serde(default)]
    ret: i64,
    #[serde(default)]
    errcode: i64,
    #[serde(default)]
    get_updates_buf: Option<String>,
    #[serde(default)]
    msgs: Vec<InboundMsg>,
}

#[derive(Debug, Deserialize)]
struct InboundMsg {
    #[serde(default)]
    from_user_id: String,
    #[serde(default)]
    context_token: String,
    #[serde(default)]
    item_list: Vec<InboundItem>,
}

#[derive(Debug, Deserialize)]
struct InboundItem {
    #[serde(rename = "type", default)]
    item_type: i32,
    #[serde(default)]
    text_item: Option<InboundTextItem>,
}

#[derive(Debug, Deserialize)]
struct InboundTextItem {
    #[serde(default)]
    text: String,
}

#[derive(Debug, Deserialize)]
struct SendMessageResponse {
    #[serde(default)]
    ret: i64,
    #[serde(default)]
    errcode: i64,
    #[serde(default)]
    errmsg: Option<String>,
}

/// Generate a per-request `X-WECHAT-UIN` header value: base64-encoded decimal
/// string of a non-zero `u32` (required by the iLink Bot HTTP protocol).
pub fn wechat_uin_header() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let seq = UIN_SEQ.fetch_add(1, Ordering::Relaxed);
    let mixed = (nanos ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15)) as u32;
    let val = if mixed == 0 { 1 } else { mixed };
    BASE64_STANDARD.encode(val.to_string().as_bytes())
}

pub struct ClawBotNotifyPlugin {
    cfg: ClawBotConfig,
    client: reqwest::Client,
    limiter: Mutex<HashMap<String, CooldownEntry>>,
    cached_context_token: Mutex<Option<String>>,
    updates_buf: Mutex<String>,
    client_seq: AtomicU64,
}

impl ClawBotNotifyPlugin {
    pub fn new(mut cfg: ClawBotConfig) -> Result<Self, String> {
        cfg.bot_token = cfg.bot_token.trim().to_string();
        cfg.user_id = cfg.user_id.trim().to_string();
        cfg.base_url = cfg.base_url.trim().trim_end_matches('/').to_string();
        if cfg.base_url.is_empty() {
            cfg.base_url = DEFAULT_API_BASE.to_string();
        }
        if cfg.bot_token.is_empty() {
            return Err("clawbot bot_token is empty".to_string());
        }
        if cfg.user_id.is_empty() {
            return Err("clawbot user_id is empty".to_string());
        }
        let initial_ctx = cfg
            .context_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        cfg.context_token = initial_ctx.clone();

        let client = reqwest::Client::builder()
            .timeout(HTTP_TIMEOUT)
            .build()
            .map_err(|e| format!("clawbot http client init failed: {e}"))?;
        Ok(Self {
            cfg,
            client,
            limiter: Mutex::new(HashMap::new()),
            cached_context_token: Mutex::new(initial_ctx),
            updates_buf: Mutex::new(String::new()),
            client_seq: AtomicU64::new(1),
        })
    }

    /// Build from environment (`BK_NOTIFY_CLAWBOT_BOT_TOKEN`,
    /// `BK_NOTIFY_CLAWBOT_USER_ID`, optional `BK_NOTIFY_CLAWBOT_BASE_URL` and
    /// `BK_NOTIFY_CLAWBOT_CONTEXT_TOKEN`). Returns `Ok(None)` when credentials
    /// are not configured.
    pub fn from_env() -> Result<Option<Self>, String> {
        let bot_token = std::env::var("BK_NOTIFY_CLAWBOT_BOT_TOKEN").unwrap_or_default();
        let user_id = std::env::var("BK_NOTIFY_CLAWBOT_USER_ID").unwrap_or_default();
        if bot_token.trim().is_empty() || user_id.trim().is_empty() {
            return Ok(None);
        }
        let base_url = std::env::var("BK_NOTIFY_CLAWBOT_BASE_URL")
            .ok()
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_API_BASE.to_string());
        let context_token = std::env::var("BK_NOTIFY_CLAWBOT_CONTEXT_TOKEN")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let cooldown_secs = std::env::var("BK_NOTIFY_COOLDOWN_SECS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_COOLDOWN_SECS);
        Self::new(ClawBotConfig {
            bot_token,
            user_id,
            base_url,
            context_token,
            cooldown: Duration::from_secs(cooldown_secs),
            min_level: AlertLevel::Warn,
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
            _ => format!("[BlitzkriegBot {:?}] {:?}", event.level, event.event_type),
        };
        let mut out = format!(
            "{header}\n账户: {scope} | 交易所: {venue}\n{}\n时间戳: {}",
            event.message, event.timestamp_ms
        );
        if suppressed > 0 {
            out.push_str(&format!("\n（冷却期内已合并抑制 {suppressed} 条重复告警）"));
        }
        out
    }

    fn apply_headers(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        req.header("Content-Type", "application/json")
            .header("AuthorizationType", "ilink_bot_token")
            .header("Authorization", format!("Bearer {}", self.cfg.bot_token))
            .header("X-WECHAT-UIN", wechat_uin_header())
            .header("iLink-App-Id", "bot")
            .header("iLink-App-ClientVersion", CLIENT_VERSION_HEADER)
    }

    async fn fetch_updates_raw(&self, buf: &str) -> Result<GetUpdatesResponse, String> {
        let url = format!("{}/ilink/bot/getupdates", self.cfg.base_url);
        let payload = serde_json::json!({
            "get_updates_buf": buf,
            "base_info": { "channel_version": CHANNEL_VERSION },
        });
        let resp = self
            .apply_headers(self.client.post(&url))
            .json(&payload)
            .send()
            .await
            .map_err(|e| format!("clawbot getupdates failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!(
                "clawbot getupdates returned HTTP {}",
                resp.status()
            ));
        }
        let body = resp
            .text()
            .await
            .map_err(|e| format!("clawbot getupdates body read failed: {e}"))?;
        if body.trim().is_empty() {
            return Ok(GetUpdatesResponse {
                ret: 0,
                errcode: 0,
                get_updates_buf: None,
                msgs: Vec::new(),
            });
        }
        let parsed: GetUpdatesResponse = serde_json::from_str(&body)
            .map_err(|e| format!("clawbot getupdates parse failed: {e}"))?;
        if parsed.ret != 0 || parsed.errcode != 0 {
            return Err(format!(
                "clawbot getupdates error ret={} errcode={}",
                parsed.ret, parsed.errcode
            ));
        }
        Ok(parsed)
    }

    async fn fetch_context_token(&self) -> Result<Option<String>, String> {
        let parsed = self.fetch_updates_raw("").await?;
        let matched = parsed
            .msgs
            .iter()
            .rev()
            .find(|m| m.from_user_id == self.cfg.user_id && !m.context_token.trim().is_empty())
            .or_else(|| {
                parsed
                    .msgs
                    .iter()
                    .rev()
                    .find(|m| !m.context_token.trim().is_empty())
            })
            .map(|m| m.context_token.trim().to_string());
        if let Some(ref tok) = matched {
            let mut guard = self
                .cached_context_token
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            *guard = Some(tok.clone());
        }
        Ok(matched)
    }

    async fn resolve_context_token(&self) -> Result<String, String> {
        {
            let guard = self
                .cached_context_token
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if let Some(tok) = guard.as_deref().filter(|s| !s.is_empty()) {
                return Ok(tok.to_string());
            }
        }
        if let Some(tok) = self.fetch_context_token().await? {
            return Ok(tok);
        }
        Err(
            "clawbot 缺少 context_token：请先在微信中向该 ClawBot 发送任意一条消息以建立会话，或在设置中填写 Context Token"
                .to_string(),
        )
    }

    async fn post_text_message(
        &self,
        to_user_id: &str,
        text: &str,
        context_token: &str,
    ) -> Result<(), String> {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let seq = self.client_seq.fetch_add(1, Ordering::Relaxed);
        let client_id = format!("blitzkrieg:{now_ms}-{seq}");

        let url = format!("{}/ilink/bot/sendmessage", self.cfg.base_url);
        let payload = serde_json::json!({
            "msg": {
                "from_user_id": "",
                "to_user_id": to_user_id,
                "client_id": client_id,
                "message_type": 2,
                "message_state": 2,
                "context_token": context_token,
                "item_list": [{
                    "type": 1,
                    "text_item": { "text": text }
                }]
            },
            "base_info": { "channel_version": CHANNEL_VERSION }
        });

        let resp = self
            .apply_headers(self.client.post(&url))
            .json(&payload)
            .send()
            .await
            .map_err(|e| format!("clawbot sendmessage failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!(
                "clawbot sendmessage returned HTTP {}",
                resp.status()
            ));
        }
        let body = resp
            .text()
            .await
            .map_err(|e| format!("clawbot sendmessage body read failed: {e}"))?;
        if body.trim().is_empty() {
            return Ok(());
        }
        let parsed: SendMessageResponse = serde_json::from_str(&body)
            .map_err(|e| format!("clawbot sendmessage parse failed: {e}"))?;
        if parsed.ret != 0 || parsed.errcode != 0 {
            let msg = parsed.errmsg.unwrap_or_default();
            return Err(format!(
                "clawbot sendmessage error ret={} errcode={} {msg}",
                parsed.ret, parsed.errcode
            ));
        }
        Ok(())
    }
}

impl NotifyPlugin for ClawBotNotifyPlugin {
    fn name(&self) -> &str {
        "clawbot"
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
            let context_token = self.resolve_context_token().await?;
            let text = Self::format_text(event, suppressed);
            self.post_text_message(&self.cfg.user_id, &text, &context_token)
                .await
        })
    }

    fn poll_messages<'a>(&'a self) -> BoxFuture<'a, Result<Vec<InboundChatMessage>, String>> {
        Box::pin(async move {
            let cur_buf = {
                let guard = self.updates_buf.lock().unwrap_or_else(|p| p.into_inner());
                guard.clone()
            };
            let parsed = self.fetch_updates_raw(&cur_buf).await?;
            if let Some(next_buf) = parsed.get_updates_buf
                && !next_buf.is_empty()
            {
                let mut guard = self.updates_buf.lock().unwrap_or_else(|p| p.into_inner());
                *guard = next_buf;
            }

            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            let mut out = Vec::new();
            for msg in parsed.msgs {
                if msg.from_user_id != self.cfg.user_id {
                    continue;
                }
                let ctx = msg.context_token.trim().to_string();
                if !ctx.is_empty() {
                    let mut guard = self
                        .cached_context_token
                        .lock()
                        .unwrap_or_else(|p| p.into_inner());
                    *guard = Some(ctx.clone());
                }
                let text = msg
                    .item_list
                    .iter()
                    .filter(|item| item.item_type == 1)
                    .filter_map(|item| item.text_item.as_ref())
                    .map(|ti| ti.text.trim())
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
                if text.is_empty() {
                    continue;
                }
                out.push(InboundChatMessage {
                    channel: "clawbot".to_string(),
                    chat_id: msg.from_user_id.clone(),
                    sender_id: msg.from_user_id,
                    text,
                    reply_token: if ctx.is_empty() { None } else { Some(ctx) },
                    timestamp_ms: now_ms,
                });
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
            let ctx = match target
                .reply_token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(tok) => tok.to_string(),
                None => self.resolve_context_token().await?,
            };
            let to_user = if target.chat_id.trim().is_empty() {
                self.cfg.user_id.as_str()
            } else {
                target.chat_id.trim()
            };
            self.post_text_message(to_user, text, &ctx).await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blitzkrieg_bk_contract::notify::AlertEventType;

    fn test_plugin(cooldown_secs: u64) -> ClawBotNotifyPlugin {
        ClawBotNotifyPlugin::new(ClawBotConfig {
            bot_token: "test-bot-token".to_string(),
            user_id: "user@im.wechat".to_string(),
            base_url: DEFAULT_API_BASE.to_string(),
            context_token: Some("ctx-token-1".to_string()),
            cooldown: Duration::from_secs(cooldown_secs),
            min_level: AlertLevel::Warn,
        })
        .expect("plugin init")
    }

    #[test]
    fn rate_limiter_suppresses_duplicates_within_five_minutes() {
        let plugin = test_plugin(DEFAULT_COOLDOWN_SECS);
        let t0 = Instant::now();
        let key = "AccountAutoFrozen:live-1:polymarket";

        assert_eq!(plugin.acquire_slot(key, t0), Some(0));
        assert_eq!(plugin.acquire_slot(key, t0 + Duration::from_secs(60)), None);
        assert_eq!(
            plugin.acquire_slot(key, t0 + Duration::from_secs(300)),
            Some(1)
        );
    }

    #[test]
    fn wechat_uin_header_is_valid_base64_decimal() {
        let encoded = wechat_uin_header();
        let raw = BASE64_STANDARD
            .decode(encoded.as_bytes())
            .expect("valid base64");
        let text = String::from_utf8(raw).expect("valid utf8");
        let num: u32 = text.parse().expect("decimal u32");
        assert!(num > 0);
    }

    #[test]
    fn formatted_alert_contains_scope_and_suppressed_footer() {
        let ev = SystemAlertEvent {
            level: AlertLevel::Critical,
            event_type: AlertEventType::LossBreaker,
            account_id: Some("live-1".to_string()),
            venue: Some("polymarket".to_string()),
            message: "daily loss breaker tripped".to_string(),
            timestamp_ms: 1_796_000_000_000,
        };
        let text = ClawBotNotifyPlugin::format_text(&ev, 2);
        assert!(text.contains("BlitzkriegBot Critical"));
        assert!(text.contains("live-1"));
        assert!(text.contains("合并抑制 2 条重复告警"));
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
        let placed_text = ClawBotNotifyPlugin::format_text(&placed, 0);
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
        let closed_text = ClawBotNotifyPlugin::format_text(&closed, 0);
        assert!(closed_text.contains("[BlitzkriegBot] 平仓通知"));
        assert!(closed_text.contains("平仓 BTC UP"));
    }
}
