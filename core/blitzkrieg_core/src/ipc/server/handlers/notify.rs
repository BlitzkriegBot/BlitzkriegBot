use super::prelude::*;
use crate::notify::NotifyConfigUpdate;
use crate::schema::*;
use crate::store::AccountScope;
use std::collections::BTreeMap;

const KEY_NOTIFY_PLUGINS: &str = "BK_NOTIFY_PLUGINS";
const KEY_NOTIFY_COOLDOWN: &str = "BK_NOTIFY_COOLDOWN_SECS";
const KEY_TG_CHAT_ID: &str = "BK_NOTIFY_TELEGRAM_CHAT_ID";
const KEY_TG_TOKEN: &str = "BK_NOTIFY_TELEGRAM_BOT_TOKEN";
const KEY_WECOM_WEBHOOK: &str = "BK_NOTIFY_WECOM_WEBHOOK_URL";

pub(crate) async fn handle_notify(
    method: &str,
    core: &Arc<AsyncMutex<Core>>,
    params: Value,
) -> Result<Value, (i32, String, Option<ErrorData>)> {
    match method {
        method::NOTIFY_STATUS => {
            let dispatcher = core.lock().await.notify_dispatcher();
            let status = dispatcher.status();
            Ok(serde_json::json!({
                "version": crate::schema::PROTOCOL_VERSION,
                "status": status,
            }))
        }
        method::NOTIFY_SET => {
            let enabled_plugins =
                params
                    .get("enabledPlugins")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect::<Vec<_>>()
                    });
            let cooldown_secs = params.get("cooldownSecs").and_then(|v| v.as_u64());
            let telegram_bot_token = params
                .get("telegramBotToken")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let clear_telegram_bot_token = params
                .get("clearTelegramBotToken")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let telegram_chat_id = params
                .get("telegramChatId")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let wecom_webhook_url = params
                .get("wecomWebhookUrl")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let clear_wecom_webhook_url = params
                .get("clearWecomWebhookUrl")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            let update = NotifyConfigUpdate {
                enabled_plugins,
                cooldown_secs,
                telegram_bot_token: telegram_bot_token.clone(),
                clear_telegram_bot_token,
                telegram_chat_id: telegram_chat_id.clone(),
                wecom_webhook_url: wecom_webhook_url.clone(),
                clear_wecom_webhook_url,
            };

            let (status, persisted, persist_note) = {
                let guard = core.lock().await;
                let dispatcher = guard.notify_dispatcher();
                let status = dispatcher.apply_config(update);

                let mut persisted = false;
                let mut persist_note: Option<String> = None;

                if let Some(store) = guard.store.as_deref() {
                    let default_acc = blitzkrieg_market_api::AccountId::from("default");
                    let scope = AccountScope::new(&default_acc);
                    let plugins_val = status.enabled_plugins.join(",");
                    let cooldown_val = status.cooldown_secs.to_string();
                    let settings_res = store
                        .put_setting(
                            scope,
                            KEY_NOTIFY_PLUGINS,
                            if plugins_val.is_empty() {
                                None
                            } else {
                                Some(plugins_val.as_str())
                            },
                        )
                        .and_then(|_| {
                            store.put_setting(
                                scope,
                                KEY_NOTIFY_COOLDOWN,
                                Some(cooldown_val.as_str()),
                            )
                        })
                        .and_then(|_| {
                            store.put_setting(
                                scope,
                                KEY_TG_CHAT_ID,
                                status.telegram.chat_id.as_deref(),
                            )
                        });

                    let mut secret_vars = BTreeMap::new();
                    let mut reset_keys: Vec<&str> = Vec::new();
                    if clear_telegram_bot_token {
                        reset_keys.push(KEY_TG_TOKEN);
                    } else if let Some(tok) = telegram_bot_token
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        secret_vars.insert(KEY_TG_TOKEN.to_string(), tok.to_string());
                    }
                    if clear_wecom_webhook_url {
                        reset_keys.push(KEY_WECOM_WEBHOOK);
                    } else if let Some(url) = wecom_webhook_url
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        secret_vars.insert(KEY_WECOM_WEBHOOK.to_string(), url.to_string());
                    }

                    let cred_res = if !secret_vars.is_empty() || !reset_keys.is_empty() {
                        store.save_credentials(&secret_vars, &reset_keys)
                    } else {
                        Ok(())
                    };

                    match (settings_res, cred_res) {
                        (Ok(_), Ok(())) => {
                            persisted = true;
                        }
                        (Err(e), _) | (_, Err(e)) => {
                            persist_note = Some(format!(
                                "当前进程已热更新生效，但加密持久化未完成（{}）",
                                e.message
                            ));
                        }
                    }
                } else {
                    persist_note = Some("当前进程未挂载数据库，配置仅在本进程热生效".into());
                }

                (status, persisted, persist_note)
            };

            Ok(serde_json::json!({
                "version": crate::schema::PROTOCOL_VERSION,
                "status": status,
                "persisted": persisted,
                "persistNote": persist_note,
            }))
        }
        method::NOTIFY_TEST => {
            let message = params
                .get("message")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let dispatcher = core.lock().await.notify_dispatcher();
            match dispatcher.send_test_alert(message).await {
                Ok(delivered) => Ok(serde_json::json!({
                    "version": crate::schema::PROTOCOL_VERSION,
                    "delivered": delivered,
                    "count": delivered.len(),
                })),
                Err(reason) => Err((-32000, reason, None)),
            }
        }
        _ => unreachable!("notify handler called with a verb of another family"),
    }
}
