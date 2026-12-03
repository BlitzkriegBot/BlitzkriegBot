use super::prelude::*;
use crate::notify::{NOTIFY_SETTINGS_ACCOUNT, NotifyConfigUpdate, setting_keys};
use crate::schema::*;
use crate::store::AccountScope;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::time::Duration;

const DEFAULT_CLAWBOT_API_BASE: &str = "https://ilinkai.weixin.qq.com";

#[derive(Debug, Deserialize)]
struct ClawBotQrResponse {
    #[serde(default)]
    qrcode: String,
    #[serde(default)]
    qrcode_img_content: String,
}

#[derive(Debug, Deserialize)]
struct ClawBotQrStatusResponse {
    #[serde(default)]
    status: String,
    #[serde(default)]
    bot_token: Option<String>,
    #[serde(default)]
    ilink_bot_id: Option<String>,
    #[serde(default)]
    ilink_user_id: Option<String>,
    #[serde(default)]
    baseurl: Option<String>,
}

fn resolve_clawbot_base_url(raw: Option<&str>) -> String {
    raw.map(str::trim)
        .map(|s| s.trim_end_matches('/'))
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_CLAWBOT_API_BASE)
        .to_string()
}

fn encode_query_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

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
            let clawbot_bot_token = params
                .get("clawbotBotToken")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let clear_clawbot_bot_token = params
                .get("clearClawbotBotToken")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let clawbot_user_id = params
                .get("clawbotUserId")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let clawbot_base_url = params
                .get("clawbotBaseUrl")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let clawbot_context_token = params
                .get("clawbotContextToken")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let clear_clawbot_context_token = params
                .get("clearClawbotContextToken")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            let update = NotifyConfigUpdate {
                enabled_plugins,
                cooldown_secs,
                telegram_bot_token: telegram_bot_token.clone(),
                clear_telegram_bot_token,
                telegram_chat_id,
                clawbot_bot_token: clawbot_bot_token.clone(),
                clear_clawbot_bot_token,
                clawbot_user_id,
                clawbot_base_url,
                clawbot_context_token: clawbot_context_token.clone(),
                clear_clawbot_context_token,
            };

            let (status, persisted, persist_note) = {
                let guard = core.lock().await;
                let dispatcher = guard.notify_dispatcher();
                let status = dispatcher.apply_config(update);

                let mut persisted = false;
                let mut persist_note: Option<String> = None;

                if let Some(store) = guard.store.as_deref() {
                    let default_acc =
                        blitzkrieg_market_api::AccountId::from(NOTIFY_SETTINGS_ACCOUNT);
                    let scope = AccountScope::new(&default_acc);
                    let plugins_val = status.enabled_plugins.join(",");
                    let cooldown_val = status.cooldown_secs.to_string();
                    let settings_res = store
                        // Empty values are stored, not deleted: "" is the
                        // durable spelling of an explicit clear, so the boot
                        // restore can override a stale BK_NOTIFY_* env value
                        // instead of resurrecting a channel the operator turned
                        // off.
                        .put_setting(scope, setting_keys::PLUGINS, Some(plugins_val.as_str()))
                        .and_then(|_| {
                            store.put_setting(
                                scope,
                                setting_keys::COOLDOWN_SECS,
                                Some(cooldown_val.as_str()),
                            )
                        })
                        .and_then(|_| {
                            store.put_setting(
                                scope,
                                setting_keys::TELEGRAM_CHAT_ID,
                                Some(status.telegram.chat_id.as_deref().unwrap_or("")),
                            )
                        })
                        .and_then(|_| {
                            store.put_setting(
                                scope,
                                setting_keys::CLAWBOT_USER_ID,
                                Some(status.clawbot.user_id.as_deref().unwrap_or("")),
                            )
                        })
                        .and_then(|_| {
                            store.put_setting(
                                scope,
                                setting_keys::CLAWBOT_BASE_URL,
                                Some(status.clawbot.base_url.as_deref().unwrap_or("")),
                            )
                        });

                    let mut secret_vars = BTreeMap::new();
                    let mut reset_keys: Vec<&str> = Vec::new();
                    if clear_telegram_bot_token {
                        reset_keys.push(setting_keys::TELEGRAM_BOT_TOKEN);
                    } else if let Some(tok) = telegram_bot_token
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        secret_vars.insert(
                            setting_keys::TELEGRAM_BOT_TOKEN.to_string(),
                            tok.to_string(),
                        );
                    }
                    if clear_clawbot_bot_token {
                        reset_keys.push(setting_keys::CLAWBOT_BOT_TOKEN);
                    } else if let Some(tok) = clawbot_bot_token
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        secret_vars
                            .insert(setting_keys::CLAWBOT_BOT_TOKEN.to_string(), tok.to_string());
                    }
                    if clear_clawbot_context_token {
                        reset_keys.push(setting_keys::CLAWBOT_CONTEXT_TOKEN);
                    } else if let Some(tok) = clawbot_context_token
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        secret_vars.insert(
                            setting_keys::CLAWBOT_CONTEXT_TOKEN.to_string(),
                            tok.to_string(),
                        );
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
        method::NOTIFY_CLAWBOT_QR => {
            let base_url = resolve_clawbot_base_url(params.get("baseUrl").and_then(|v| v.as_str()));
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .map_err(|e| (-32000, format!("初始化 ClawBot HTTP 客户端失败: {e}"), None))?;
            let url = format!("{base_url}/ilink/bot/get_bot_qrcode?bot_type=3");
            let resp = client
                .get(&url)
                .send()
                .await
                .map_err(|e| (-32000, format!("获取微信 ClawBot 二维码失败: {e}"), None))?;
            if !resp.status().is_success() {
                return Err((
                    -32000,
                    format!("微信 ClawBot 返回 HTTP {}", resp.status()),
                    None,
                ));
            }
            let body: ClawBotQrResponse = resp
                .json()
                .await
                .map_err(|e| (-32000, format!("解析二维码响应失败: {e}"), None))?;
            if body.qrcode.trim().is_empty() || body.qrcode_img_content.trim().is_empty() {
                return Err((-32000, "微信 ClawBot 未返回有效二维码内容".into(), None));
            }
            Ok(serde_json::json!({
                "version": crate::schema::PROTOCOL_VERSION,
                "qrcode": body.qrcode,
                "qrcodeImgContent": body.qrcode_img_content,
                "baseUrl": base_url,
            }))
        }
        method::NOTIFY_CLAWBOT_QR_STATUS => {
            let qrcode = params
                .get("qrcode")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| (-32602, "缺少 qrcode 参数".into(), None))?;
            let base_url = resolve_clawbot_base_url(params.get("baseUrl").and_then(|v| v.as_str()));
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(38))
                .build()
                .map_err(|e| (-32000, format!("初始化 ClawBot HTTP 客户端失败: {e}"), None))?;
            let encoded_qr = encode_query_component(qrcode);
            let url = format!("{base_url}/ilink/bot/get_qrcode_status?qrcode={encoded_qr}");
            let resp = client
                .get(&url)
                .header("iLink-App-ClientVersion", "1")
                .send()
                .await
                .map_err(|e| (-32000, format!("查询扫码状态失败: {e}"), None))?;
            if !resp.status().is_success() {
                return Err((
                    -32000,
                    format!("查询扫码状态返回 HTTP {}", resp.status()),
                    None,
                ));
            }
            let parsed: ClawBotQrStatusResponse = resp
                .json()
                .await
                .map_err(|e| (-32000, format!("解析扫码状态失败: {e}"), None))?;

            let login_status = parsed.status.trim().to_string();
            if login_status == "confirmed" {
                let bot_token = parsed
                    .bot_token
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .ok_or_else(|| (-32000, "扫码已确认但未返回 bot_token".into(), None))?;
                let user_id = parsed
                    .ilink_user_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .ok_or_else(|| (-32000, "扫码已确认但未返回 ilink_user_id".into(), None))?;
                let final_base_url =
                    resolve_clawbot_base_url(parsed.baseurl.as_deref().or(Some(base_url.as_str())));

                let (status, persisted, persist_note) = {
                    let guard = core.lock().await;
                    let dispatcher = guard.notify_dispatcher();
                    let mut enabled = dispatcher.status().enabled_plugins;
                    if !enabled.iter().any(|s| s == "clawbot") {
                        enabled.push("clawbot".to_string());
                    }
                    let update = NotifyConfigUpdate {
                        enabled_plugins: Some(enabled),
                        clawbot_bot_token: Some(bot_token.clone()),
                        clawbot_user_id: Some(user_id.clone()),
                        clawbot_base_url: Some(final_base_url.clone()),
                        ..Default::default()
                    };
                    let status = dispatcher.apply_config(update);

                    let mut persisted = false;
                    let mut persist_note: Option<String> = None;
                    if let Some(store) = guard.store.as_deref() {
                        let default_acc =
                            blitzkrieg_market_api::AccountId::from(NOTIFY_SETTINGS_ACCOUNT);
                        let scope = AccountScope::new(&default_acc);
                        let plugins_val = status.enabled_plugins.join(",");
                        let settings_res = store
                            .put_setting(scope, setting_keys::PLUGINS, Some(plugins_val.as_str()))
                            .and_then(|_| {
                                store.put_setting(
                                    scope,
                                    setting_keys::CLAWBOT_USER_ID,
                                    Some(user_id.as_str()),
                                )
                            })
                            .and_then(|_| {
                                store.put_setting(
                                    scope,
                                    setting_keys::CLAWBOT_BASE_URL,
                                    Some(final_base_url.as_str()),
                                )
                            });
                        let mut secret_vars = BTreeMap::new();
                        secret_vars.insert(setting_keys::CLAWBOT_BOT_TOKEN.to_string(), bot_token);
                        let cred_res = store.save_credentials(&secret_vars, &[]);
                        match (settings_res, cred_res) {
                            (Ok(_), Ok(())) => persisted = true,
                            (Err(e), _) | (_, Err(e)) => {
                                persist_note = Some(format!(
                                    "微信 ClawBot 已挂载生效，但加密持久化未完成（{}）",
                                    e.message
                                ));
                            }
                        }
                    } else {
                        persist_note = Some("当前进程未挂载数据库，配置仅在本进程热生效".into());
                    }
                    (status, persisted, persist_note)
                };

                return Ok(serde_json::json!({
                    "version": crate::schema::PROTOCOL_VERSION,
                    "loginStatus": "confirmed",
                    "botId": parsed.ilink_bot_id,
                    "userId": user_id,
                    "baseUrl": final_base_url,
                    "status": status,
                    "persisted": persisted,
                    "persistNote": persist_note,
                }));
            }

            Ok(serde_json::json!({
                "version": crate::schema::PROTOCOL_VERSION,
                "loginStatus": login_status,
            }))
        }
        _ => unreachable!("notify handler called with a verb of another family"),
    }
}
