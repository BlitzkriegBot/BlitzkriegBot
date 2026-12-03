//! Dynamic NotifyPlugin mounting and hot-reload factory from environment
//! (`BK_NOTIFY_PLUGINS`) and runtime Settings UI updates.
//!
//! Only the composition root (`blitzkrieg-launcher`) links concrete notification
//! extensions; `blitzkrieg-core` depends solely on the `NotifyPlugin` trait.

use blitzkrieg_core::notify::{
    DEFAULT_COOLDOWN_SECS, NotifyConfigState, NotifyDispatcher, NotifyReloader,
};
use blitzkrieg_market_api::{AlertLevel, NotifyPlugin};
use std::sync::Arc;
use std::time::Duration;

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn build_plugins_from_state(cfg: &NotifyConfigState) -> Vec<Arc<dyn NotifyPlugin>> {
    let cooldown = Duration::from_secs(cfg.cooldown_secs.max(5));
    let mut plugins: Vec<Arc<dyn NotifyPlugin>> = Vec::new();

    for name in &cfg.enabled_plugins {
        match name.as_str() {
            "telegram" => {
                if let (Some(bot_token), Some(chat_id)) = (
                    cfg.telegram_bot_token.as_deref().filter(|s| !s.is_empty()),
                    cfg.telegram_chat_id.as_deref().filter(|s| !s.is_empty()),
                ) {
                    let api_base = env_non_empty("BK_NOTIFY_TELEGRAM_API_BASE")
                        .unwrap_or_else(|| "https://api.telegram.org".to_string());
                    let tg_cfg = blitzkrieg_notify_telegram::TelegramConfig {
                        bot_token: bot_token.to_string(),
                        chat_id: chat_id.to_string(),
                        cooldown,
                        min_level: AlertLevel::Warn,
                        api_base,
                    };
                    match blitzkrieg_notify_telegram::TelegramNotifyPlugin::new(tg_cfg) {
                        Ok(p) => {
                            tracing::info!("notify plugin mounted: telegram");
                            plugins.push(Arc::new(p));
                        }
                        Err(e) => {
                            tracing::warn!(error = %e, "failed to initialize telegram notify plugin");
                        }
                    }
                } else {
                    tracing::warn!(
                        "notify config enables `telegram` but token/chat_id is unset; skipping"
                    );
                }
            }
            "wecom" | "serverchan" => {
                if let Some(webhook_url) =
                    cfg.wecom_webhook_url.as_deref().filter(|s| !s.is_empty())
                {
                    let wc_cfg = blitzkrieg_notify_wecom::WeComConfig {
                        webhook_url: webhook_url.to_string(),
                        cooldown,
                        min_level: AlertLevel::Warn,
                    };
                    match blitzkrieg_notify_wecom::WeComNotifyPlugin::new(wc_cfg) {
                        Ok(p) => {
                            tracing::info!("notify plugin mounted: wecom");
                            plugins.push(Arc::new(p));
                        }
                        Err(e) => {
                            tracing::warn!(error = %e, "failed to initialize wecom notify plugin");
                        }
                    }
                } else {
                    tracing::warn!(
                        "notify config enables `wecom` but webhook URL is unset; skipping"
                    );
                }
            }
            other => {
                tracing::warn!(plugin = %other, "unknown notify plugin in config; ignoring");
            }
        }
    }
    plugins
}

/// Parse `BK_NOTIFY_PLUGINS` (comma-separated: `telegram,wecom`) and mount all
/// enabled notification plugins into one hot-reloadable asynchronous dispatcher.
pub fn load_notify_dispatcher_from_env() -> Arc<NotifyDispatcher> {
    let raw = std::env::var("BK_NOTIFY_PLUGINS").unwrap_or_default();
    let enabled_plugins: Vec<String> = raw
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let cooldown_secs = std::env::var("BK_NOTIFY_COOLDOWN_SECS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(DEFAULT_COOLDOWN_SECS);
    let initial = NotifyConfigState {
        enabled_plugins,
        cooldown_secs,
        telegram_bot_token: env_non_empty("BK_NOTIFY_TELEGRAM_BOT_TOKEN"),
        telegram_chat_id: env_non_empty("BK_NOTIFY_TELEGRAM_CHAT_ID"),
        wecom_webhook_url: env_non_empty("BK_NOTIFY_WECOM_WEBHOOK_URL")
            .or_else(|| env_non_empty("BK_NOTIFY_SERVERCHAN_WEBHOOK_URL")),
    };
    let reloader: NotifyReloader = Arc::new(build_plugins_from_state);
    Arc::new(NotifyDispatcher::spawn_with_reloader(initial, reloader))
}
