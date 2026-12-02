//! Dynamic NotifyPlugin mounting from environment (`BK_NOTIFY_PLUGINS`).
//!
//! Only the composition root (`blitzkrieg-launcher`) links concrete notification
//! extensions; `blitzkrieg-core` depends solely on the `NotifyPlugin` trait.

use blitzkrieg_core::notify::NotifyDispatcher;
use blitzkrieg_market_api::NotifyPlugin;
use std::sync::Arc;

/// Parse `BK_NOTIFY_PLUGINS` (comma-separated: `telegram,wecom`) and mount all
/// enabled notification plugins into one bounded asynchronous dispatcher.
pub fn load_notify_dispatcher_from_env() -> Arc<NotifyDispatcher> {
    let raw = std::env::var("BK_NOTIFY_PLUGINS").unwrap_or_default();
    let enabled: Vec<String> = raw
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if enabled.is_empty() {
        return Arc::new(NotifyDispatcher::noop());
    }

    let mut plugins: Vec<Arc<dyn NotifyPlugin>> = Vec::new();
    for name in enabled {
        match name.as_str() {
            "telegram" => match blitzkrieg_notify_telegram::TelegramNotifyPlugin::from_env() {
                Ok(Some(p)) => {
                    tracing::info!("notify plugin mounted: telegram");
                    plugins.push(Arc::new(p));
                }
                Ok(None) => {
                    tracing::warn!(
                        "BK_NOTIFY_PLUGINS includes `telegram` but token/chat_id is unset; skipping"
                    );
                }
                Err(e) => {
                    tracing::warn!(error = %e, "failed to initialize telegram notify plugin");
                }
            },
            "wecom" | "serverchan" => {
                match blitzkrieg_notify_wecom::WeComNotifyPlugin::from_env() {
                    Ok(Some(p)) => {
                        tracing::info!("notify plugin mounted: wecom");
                        plugins.push(Arc::new(p));
                    }
                    Ok(None) => {
                        tracing::warn!(
                            "BK_NOTIFY_PLUGINS includes `wecom` but BK_NOTIFY_WECOM_WEBHOOK_URL is unset; skipping"
                        );
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "failed to initialize wecom notify plugin");
                    }
                }
            }
            other => {
                tracing::warn!(plugin = %other, "unknown notify plugin in BK_NOTIFY_PLUGINS; ignoring");
            }
        }
    }

    Arc::new(NotifyDispatcher::spawn(plugins))
}
