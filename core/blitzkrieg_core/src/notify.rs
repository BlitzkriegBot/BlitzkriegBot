//! Non-blocking bounded alert dispatcher bridging the trading kernel to
//! external [`NotifyPlugin`] implementations.
//!
//! The hot trading path calls [`NotifyDispatcher::emit`], which uses
//! `try_send` on a bounded channel (`256` slots) and never awaits network I/O
//! or blocks the engine lock.

use blitzkrieg_market_api::{
    AlertEventType, AlertLevel, ChatReplyTarget, NotifyPlugin, SystemAlertEvent,
};
use serde::Serialize;
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::{Mutex as AsyncMutex, mpsc};

const RECENT_ALERTS_CAP: usize = 50;
const DEFAULT_SUMMARY_INTERVAL_SECS: u64 = 3600;

const DEFAULT_QUEUE_CAP: usize = 256;
pub const DEFAULT_COOLDOWN_SECS: u64 = 300;

/// The `account_settings` account the process-global channel config lives under.
/// The writer (`notify.set`) and the boot reader must spell it identically, or
/// the restore reads a different row and the saved config silently disappears
/// on restart. One constant, both sides.
///
/// This is the reserved `defaults` selector, not a real account: it is the
/// process-global settings scope the store already keeps for the policy
/// sections, and boot deliberately does not materialize it into the account
/// book. Writing here therefore cannot invent a phantom trading account.
pub const NOTIFY_SETTINGS_ACCOUNT: &str = crate::store::DEFAULTS_ACCOUNT_ID;

/// Durable `account_settings` key names for the notify channel config.
///
/// The token keys double as the process-env names that the encrypted
/// `kernel_meta.credential.*` rows are injected under, so the writer and the
/// boot restore share one spelling here instead of two drifting literals.
pub mod setting_keys {
    pub const PLUGINS: &str = "BK_NOTIFY_PLUGINS";
    pub const COOLDOWN_SECS: &str = "BK_NOTIFY_COOLDOWN_SECS";
    pub const TELEGRAM_CHAT_ID: &str = "BK_NOTIFY_TELEGRAM_CHAT_ID";
    pub const TELEGRAM_BOT_TOKEN: &str = "BK_NOTIFY_TELEGRAM_BOT_TOKEN";
    pub const CLAWBOT_BOT_TOKEN: &str = "BK_NOTIFY_CLAWBOT_BOT_TOKEN";
    pub const CLAWBOT_USER_ID: &str = "BK_NOTIFY_CLAWBOT_USER_ID";
    pub const CLAWBOT_BASE_URL: &str = "BK_NOTIFY_CLAWBOT_BASE_URL";
    pub const CLAWBOT_CONTEXT_TOKEN: &str = "BK_NOTIFY_CLAWBOT_CONTEXT_TOKEN";
}

/// Runtime notification channel configuration owned by the dispatcher.
/// Secret fields (`telegram_bot_token`, `clawbot_bot_token`,
/// `clawbot_context_token`) are kept in memory solely for building plugin
/// instances and are never serialized in status views.
#[derive(Debug, Clone)]
pub struct NotifyConfigState {
    pub enabled_plugins: Vec<String>,
    pub cooldown_secs: u64,
    pub telegram_bot_token: Option<String>,
    pub telegram_chat_id: Option<String>,
    pub clawbot_bot_token: Option<String>,
    pub clawbot_user_id: Option<String>,
    pub clawbot_base_url: Option<String>,
    pub clawbot_context_token: Option<String>,
}

impl Default for NotifyConfigState {
    fn default() -> Self {
        Self {
            enabled_plugins: Vec::new(),
            cooldown_secs: DEFAULT_COOLDOWN_SECS,
            telegram_bot_token: None,
            telegram_chat_id: None,
            clawbot_bot_token: None,
            clawbot_user_id: None,
            clawbot_base_url: None,
            clawbot_context_token: None,
        }
    }
}

/// Partial update payload applied by `notify.set`.
#[derive(Debug, Clone, Default)]
pub struct NotifyConfigUpdate {
    pub enabled_plugins: Option<Vec<String>>,
    pub cooldown_secs: Option<u64>,
    pub telegram_bot_token: Option<String>,
    pub clear_telegram_bot_token: bool,
    pub telegram_chat_id: Option<String>,
    pub clawbot_bot_token: Option<String>,
    pub clear_clawbot_bot_token: bool,
    pub clawbot_user_id: Option<String>,
    pub clawbot_base_url: Option<String>,
    pub clawbot_context_token: Option<String>,
    pub clear_clawbot_context_token: bool,
}

/// Channel secrets read back from the process environment after the encrypted
/// `kernel_meta.credential.*` rows were injected at boot.
///
/// Kept out of [`NotifyConfigState`]'s serializable surface and out of
/// `account_settings` on purpose: only [`setting_keys`]' token spellings are
/// persisted, and they are persisted encrypted through
/// `StoreApi::save_credentials`, never as a plain setting value.
#[derive(Debug, Default, Clone)]
pub struct NotifySecrets {
    pub telegram_bot_token: Option<String>,
    pub clawbot_bot_token: Option<String>,
    pub clawbot_context_token: Option<String>,
}

impl NotifySecrets {
    /// Read the secret spellings from the process environment. Call this AFTER
    /// credential injection, so a DB-stored secret shadows the env fallback.
    /// Empty / whitespace-only values count as absent.
    pub fn from_process_env() -> Self {
        fn non_empty(key: &str) -> Option<String> {
            std::env::var(key)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        }
        Self {
            telegram_bot_token: non_empty(setting_keys::TELEGRAM_BOT_TOKEN),
            clawbot_bot_token: non_empty(setting_keys::CLAWBOT_BOT_TOKEN),
            clawbot_context_token: non_empty(setting_keys::CLAWBOT_CONTEXT_TOKEN),
        }
    }
}

/// Build the partial update that restores what an operator saved via
/// `notify.set`.
///
/// `None` = the account carries no notify key at all, so the env-derived boot
/// config is left untouched (first boot, or a deployment that never opened the
/// Settings page). Every key that IS present is authoritative — including an
/// empty value, which is how the writer spells an explicit clear. That is what
/// keeps "channel disabled in the UI" disabled after a restart instead of
/// falling back to a stale `BK_NOTIFY_*` env value.
pub fn notify_config_update_from_settings(
    settings: &BTreeMap<String, String>,
    secrets: &NotifySecrets,
) -> Option<NotifyConfigUpdate> {
    let tracked = [
        setting_keys::PLUGINS,
        setting_keys::COOLDOWN_SECS,
        setting_keys::TELEGRAM_CHAT_ID,
        setting_keys::CLAWBOT_USER_ID,
        setting_keys::CLAWBOT_BASE_URL,
    ];
    if !tracked.iter().any(|key| settings.contains_key(*key)) {
        return None;
    }

    let mut update = NotifyConfigUpdate::default();

    if let Some(raw) = settings.get(setting_keys::PLUGINS) {
        // An empty persisted list is a real value ("no channels"), not absent.
        update.enabled_plugins = Some(
            raw.split(',')
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .collect(),
        );
    }
    if let Some(raw) = settings.get(setting_keys::COOLDOWN_SECS) {
        match raw.trim().parse::<u64>() {
            Ok(secs) => update.cooldown_secs = Some(secs),
            // Never invent a value here: an unreadable persisted number keeps
            // the env-derived boot value and warns, rather than silently
            // resetting a number the operator typed.
            Err(_) => tracing::warn!(
                value = %raw,
                "persisted notify cooldown is not an integer; keeping the boot value"
            ),
        }
    }
    if let Some(raw) = settings.get(setting_keys::TELEGRAM_CHAT_ID) {
        update.telegram_chat_id = Some(raw.clone());
    }
    if let Some(raw) = settings.get(setting_keys::CLAWBOT_USER_ID) {
        update.clawbot_user_id = Some(raw.clone());
    }
    if let Some(raw) = settings.get(setting_keys::CLAWBOT_BASE_URL) {
        update.clawbot_base_url = Some(raw.clone());
    }

    update.telegram_bot_token = secrets.telegram_bot_token.clone();
    update.clawbot_bot_token = secrets.clawbot_bot_token.clone();
    update.clawbot_context_token = secrets.clawbot_context_token.clone();

    Some(update)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TelegramChannelStatus {
    pub enabled: bool,
    pub token_set: bool,
    pub chat_id: Option<String>,
    pub mounted: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClawBotChannelStatus {
    pub enabled: bool,
    pub token_set: bool,
    pub user_id: Option<String>,
    pub base_url: Option<String>,
    pub context_token_set: bool,
    pub mounted: bool,
}

/// Credential-free status view returned by `notify.status` and `notify.set`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotifyStatusView {
    pub active: bool,
    pub hot_reload_supported: bool,
    pub mounted_plugins: Vec<String>,
    pub enabled_plugins: Vec<String>,
    pub cooldown_secs: u64,
    pub telegram: TelegramChannelStatus,
    pub clawbot: ClawBotChannelStatus,
}

/// Composition-root callback that builds concrete [`NotifyPlugin`] instances
/// from [`NotifyConfigState`] without coupling `blitzkrieg-core` to extensions.
pub type NotifyReloader =
    Arc<dyn Fn(&NotifyConfigState) -> Vec<Arc<dyn NotifyPlugin>> + Send + Sync>;

fn normalize_plugin_names(names: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for raw in names {
        let norm = match raw.trim().to_ascii_lowercase().as_str() {
            "telegram" => "telegram",
            "clawbot" | "weixin" | "wechat" => "clawbot",
            _ => continue,
        };
        if !out.iter().any(|s| s == norm) {
            out.push(norm.to_string());
        }
    }
    out
}

/// Asynchronous, bounded notification broadcaster owned by [`crate::service::Core`].
pub struct NotifyDispatcher {
    tx: Option<mpsc::Sender<SystemAlertEvent>>,
    plugins: Arc<RwLock<Vec<Arc<dyn NotifyPlugin>>>>,
    config: Arc<RwLock<NotifyConfigState>>,
    reloader: Option<NotifyReloader>,
    bot_poller_started: AtomicBool,
    recent_alerts: Arc<RwLock<VecDeque<SystemAlertEvent>>>,
    dropped_alerts: Arc<AtomicU64>,
}

impl std::fmt::Debug for NotifyDispatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NotifyDispatcher")
            .field("active", &self.tx.is_some())
            .field("hot_reload_supported", &self.reloader.is_some())
            .finish()
    }
}

impl Default for NotifyDispatcher {
    fn default() -> Self {
        Self::noop()
    }
}

impl NotifyDispatcher {
    /// Inert dispatcher that drops all alerts without spawning any background task.
    pub fn noop() -> Self {
        Self {
            tx: None,
            plugins: Arc::new(RwLock::new(Vec::new())),
            config: Arc::new(RwLock::new(NotifyConfigState::default())),
            reloader: None,
            bot_poller_started: AtomicBool::new(false),
            recent_alerts: Arc::new(RwLock::new(VecDeque::with_capacity(RECENT_ALERTS_CAP))),
            dropped_alerts: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Spawn a background worker that fans out queued alerts to `plugins`.
    /// When `plugins` is empty, returns [`Self::noop`] without spawning a task.
    pub fn spawn(plugins: Vec<Arc<dyn NotifyPlugin>>) -> Self {
        Self::spawn_with_capacity(plugins, DEFAULT_QUEUE_CAP)
    }

    pub fn spawn_with_capacity(plugins: Vec<Arc<dyn NotifyPlugin>>, cap: usize) -> Self {
        if plugins.is_empty() {
            return Self::noop();
        }
        let enabled_plugins: Vec<String> = plugins.iter().map(|p| p.name().to_string()).collect();
        let cfg = NotifyConfigState {
            enabled_plugins,
            ..NotifyConfigState::default()
        };
        let plugins_arc = Arc::new(RwLock::new(plugins));
        let tx = Self::spawn_worker(Arc::clone(&plugins_arc), cap);
        Self {
            tx: Some(tx),
            plugins: plugins_arc,
            config: Arc::new(RwLock::new(cfg)),
            reloader: None,
            bot_poller_started: AtomicBool::new(false),
            recent_alerts: Arc::new(RwLock::new(VecDeque::with_capacity(RECENT_ALERTS_CAP))),
            dropped_alerts: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Spawn a hot-reloadable dispatcher backed by a composition-root reloader.
    /// Always spawns the bounded worker so enabling channels at runtime from the
    /// Settings UI takes effect immediately without restarting the kernel.
    pub fn spawn_with_reloader(initial: NotifyConfigState, reloader: NotifyReloader) -> Self {
        let mut initial = initial;
        initial.enabled_plugins = normalize_plugin_names(initial.enabled_plugins);
        let initial_plugins = (reloader)(&initial);
        let plugins_arc = Arc::new(RwLock::new(initial_plugins));
        let tx = Self::spawn_worker(Arc::clone(&plugins_arc), DEFAULT_QUEUE_CAP);
        Self {
            tx: Some(tx),
            plugins: plugins_arc,
            config: Arc::new(RwLock::new(initial)),
            reloader: Some(reloader),
            bot_poller_started: AtomicBool::new(false),
            recent_alerts: Arc::new(RwLock::new(VecDeque::with_capacity(RECENT_ALERTS_CAP))),
            dropped_alerts: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Idempotently spawn the background interactive bot poller that polls all
    /// mounted bidirectional [`NotifyPlugin`] channels and routes inbound
    /// commands through [`crate::notify_bot::handle_inbound_message`].
    pub fn spawn_bot_poller(&self, core: Arc<AsyncMutex<crate::service::Core>>) {
        if self.bot_poller_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let plugins_arc = Arc::clone(&self.plugins);

        // Periodic trade & PnL digest (default every 1h; set
        // BK_NOTIFY_SUMMARY_INTERVAL_SECS=0 to disable). Only pushes when
        // closed trade count advances so idle windows stay quiet.
        let summary_interval_secs = std::env::var("BK_NOTIFY_SUMMARY_INTERVAL_SECS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_SUMMARY_INTERVAL_SECS);
        if summary_interval_secs > 0 {
            let summary_core = Arc::clone(&core);
            let summary_plugins = Arc::clone(&self.plugins);
            tokio::spawn(async move {
                let interval = Duration::from_secs(summary_interval_secs.max(60));
                let mut last_total_trades: u64 = {
                    let guard = summary_core.lock().await;
                    guard.trade_summary(None)["totalTrades"]
                        .as_u64()
                        .unwrap_or(0)
                };
                let mut idle_intervals: u64 = 0;
                const HEARTBEAT_IDLE_INTERVALS: u64 = 6;
                loop {
                    tokio::time::sleep(interval).await;
                    let has_plugins = summary_plugins
                        .read()
                        .map(|g| !g.is_empty())
                        .unwrap_or(false);
                    if !has_plugins {
                        continue;
                    }
                    let (total, wins, win_rate, net_pnl, balance, open_cnt, disp) = {
                        let guard = summary_core.lock().await;
                        let s = guard.trade_summary(None);
                        (
                            s["totalTrades"].as_u64().unwrap_or(0),
                            s["wins"].as_u64().unwrap_or(0),
                            s["winRate"].as_f64().unwrap_or(0.0),
                            s["attributedNetPnl"].as_f64().unwrap_or(0.0),
                            guard.ledger().balance().round_dp(2),
                            guard.positions().open_positions().len(),
                            guard.notify_dispatcher(),
                        )
                    };
                    let now_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as i64)
                        .unwrap_or(0);
                    if total <= last_total_trades {
                        idle_intervals = idle_intervals.saturating_add(1);
                        if idle_intervals >= HEARTBEAT_IDLE_INTERVALS {
                            idle_intervals = 0;
                            let dropped = disp.dropped_alerts();
                            disp.emit(SystemAlertEvent {
                                level: AlertLevel::Info,
                                event_type: AlertEventType::Custom("Heartbeat".into()),
                                account_id: None,
                                venue: None,
                                message: format!(
                                    "运行心跳：连续 {HEARTBEAT_IDLE_INTERVALS} 个汇总周期无新增平仓，内核正常运行，当前余额 ${balance}，在途持仓 {open_cnt} 笔，累计丢弃告警 {dropped} 条。"
                                ),
                                timestamp_ms: now_ms,
                            });
                        }
                        continue;
                    }
                    idle_intervals = 0;
                    let delta = total.saturating_sub(last_total_trades);
                    last_total_trades = total;
                    disp.emit(SystemAlertEvent {
                        level: AlertLevel::Warn,
                        event_type: AlertEventType::Custom("PeriodicSummary".into()),
                        account_id: None,
                        venue: None,
                        message: format!(
                            "定时汇总：本周期新增平仓 {delta} 笔，累计 {total} 笔（胜 {wins}，胜率 {win_rate:.1}%），累计净盈亏 ${net_pnl:+.2}，当前余额 ${balance}，在途持仓 {open_cnt} 笔。"
                        ),
                        timestamp_ms: now_ms,
                    });
                }
            });
        }
        tokio::spawn(async move {
            loop {
                let snapshot: Vec<Arc<dyn NotifyPlugin>> = plugins_arc
                    .read()
                    .map(|guard| guard.clone())
                    .unwrap_or_default();
                if snapshot.is_empty() {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    continue;
                }
                let mut join_set = tokio::task::JoinSet::new();
                for plugin in snapshot {
                    let core_ref = Arc::clone(&core);
                    join_set.spawn(async move {
                        let inbound = match plugin.poll_messages().await {
                            Ok(msgs) => msgs,
                            Err(err) => {
                                if err.contains("timed out") || err.contains("timeout") {
                                    tracing::debug!(
                                        plugin = plugin.name(),
                                        error = %err,
                                        "notify bot poll timed out"
                                    );
                                } else {
                                    tracing::warn!(
                                        plugin = plugin.name(),
                                        error = %err,
                                        "notify bot poll failed"
                                    );
                                }
                                return;
                            }
                        };
                        for msg in inbound {
                            let reply =
                                crate::notify_bot::handle_inbound_message(&core_ref, &msg).await;
                            let target = ChatReplyTarget {
                                chat_id: msg.chat_id,
                                reply_token: msg.reply_token,
                            };
                            if let Err(err) = plugin.send_reply(&target, &reply).await {
                                tracing::warn!(
                                    plugin = plugin.name(),
                                    error = %err,
                                    "notify bot reply failed"
                                );
                            }
                        }
                    });
                }
                while join_set.join_next().await.is_some() {}
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
    }

    fn spawn_worker(
        plugins_arc: Arc<RwLock<Vec<Arc<dyn NotifyPlugin>>>>,
        cap: usize,
    ) -> mpsc::Sender<SystemAlertEvent> {
        let (tx, mut rx) = mpsc::channel::<SystemAlertEvent>(cap.max(1));
        tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                let snapshot: Vec<Arc<dyn NotifyPlugin>> = plugins_arc
                    .read()
                    .map(|guard| guard.clone())
                    .unwrap_or_default();
                for plugin in &snapshot {
                    if event.level < plugin.min_level() {
                        continue;
                    }
                    if let Err(err) = plugin.send_alert(&event).await {
                        tracing::warn!(
                            plugin = plugin.name(),
                            event_type = ?event.event_type,
                            error = %err,
                            "notify plugin delivery failed"
                        );
                    }
                }
            }
        });
        tx
    }

    /// Enqueue an alert without ever blocking the caller.
    /// Returns `true` when queued, `false` when inactive or dropped due to backpressure.
    pub fn emit(&self, event: SystemAlertEvent) -> bool {
        if let Ok(mut buf) = self.recent_alerts.write() {
            if buf.len() >= RECENT_ALERTS_CAP {
                buf.pop_front();
            }
            buf.push_back(event.clone());
        }
        let Some(tx) = &self.tx else {
            return false;
        };
        match tx.try_send(event) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(ev)) => {
                let dropped = self.dropped_alerts.fetch_add(1, Ordering::Relaxed) + 1;
                tracing::warn!(
                    event_type = ?ev.event_type,
                    level = ?ev.level,
                    dropped_total = dropped,
                    "notify dispatcher queue full; dropping alert to protect trading hot path"
                );
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }

    /// Total alerts dropped due to bounded-queue backpressure since startup.
    pub fn dropped_alerts(&self) -> u64 {
        self.dropped_alerts.load(Ordering::Relaxed)
    }

    /// Return up to `limit` most recent alerts in newest-first order for `/logs`.
    pub fn recent_alerts(&self, limit: usize) -> Vec<SystemAlertEvent> {
        let cap = limit.clamp(1, RECENT_ALERTS_CAP);
        self.recent_alerts
            .read()
            .map(|buf| buf.iter().rev().take(cap).cloned().collect())
            .unwrap_or_default()
    }

    /// Credential-free status snapshot for `notify.status` and Settings UI.
    pub fn status(&self) -> NotifyStatusView {
        let cfg = self.config.read().map(|g| g.clone()).unwrap_or_default();
        let mounted_plugins: Vec<String> = self
            .plugins
            .read()
            .map(|g| g.iter().map(|p| p.name().to_string()).collect())
            .unwrap_or_default();
        let tg_enabled = cfg.enabled_plugins.iter().any(|s| s == "telegram");
        let cb_enabled = cfg.enabled_plugins.iter().any(|s| s == "clawbot");
        let tg_mounted = mounted_plugins.iter().any(|s| s == "telegram");
        let cb_mounted = mounted_plugins.iter().any(|s| s == "clawbot");
        NotifyStatusView {
            active: self.tx.is_some() && !mounted_plugins.is_empty(),
            hot_reload_supported: self.reloader.is_some(),
            mounted_plugins,
            enabled_plugins: cfg.enabled_plugins,
            cooldown_secs: cfg.cooldown_secs,
            telegram: TelegramChannelStatus {
                enabled: tg_enabled,
                token_set: cfg
                    .telegram_bot_token
                    .as_deref()
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false),
                chat_id: cfg.telegram_chat_id.filter(|s| !s.trim().is_empty()),
                mounted: tg_mounted,
            },
            clawbot: ClawBotChannelStatus {
                enabled: cb_enabled,
                token_set: cfg
                    .clawbot_bot_token
                    .as_deref()
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false),
                user_id: cfg.clawbot_user_id.filter(|s| !s.trim().is_empty()),
                base_url: cfg.clawbot_base_url.filter(|s| !s.trim().is_empty()),
                context_token_set: cfg
                    .clawbot_context_token
                    .as_deref()
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false),
                mounted: cb_mounted,
            },
        }
    }

    /// Apply a runtime configuration update and hot-reload mounted plugins when
    /// a composition-root reloader is wired.
    pub fn apply_config(&self, update: NotifyConfigUpdate) -> NotifyStatusView {
        let next_cfg = {
            let mut guard = self.config.write().unwrap_or_else(|e| e.into_inner());
            if let Some(list) = update.enabled_plugins {
                guard.enabled_plugins = normalize_plugin_names(list);
            }
            if let Some(secs) = update.cooldown_secs {
                guard.cooldown_secs = secs.clamp(5, 86_400);
            }
            if update.clear_telegram_bot_token {
                guard.telegram_bot_token = None;
            } else if let Some(tok) = update.telegram_bot_token {
                let trimmed = tok.trim().to_string();
                if !trimmed.is_empty() {
                    guard.telegram_bot_token = Some(trimmed);
                }
            }
            if let Some(chat_id) = update.telegram_chat_id {
                let trimmed = chat_id.trim().to_string();
                guard.telegram_chat_id = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed)
                };
            }
            if update.clear_clawbot_bot_token {
                guard.clawbot_bot_token = None;
            } else if let Some(tok) = update.clawbot_bot_token {
                let trimmed = tok.trim().to_string();
                if !trimmed.is_empty() {
                    guard.clawbot_bot_token = Some(trimmed);
                }
            }
            if let Some(user_id) = update.clawbot_user_id {
                let trimmed = user_id.trim().to_string();
                guard.clawbot_user_id = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed)
                };
            }
            if let Some(base_url) = update.clawbot_base_url {
                let trimmed = base_url.trim().trim_end_matches('/').to_string();
                guard.clawbot_base_url = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed)
                };
            }
            if update.clear_clawbot_context_token {
                guard.clawbot_context_token = None;
            } else if let Some(tok) = update.clawbot_context_token {
                let trimmed = tok.trim().to_string();
                if !trimmed.is_empty() {
                    guard.clawbot_context_token = Some(trimmed);
                }
            }
            guard.clone()
        };

        if let Some(reloader) = &self.reloader {
            let next_plugins = (reloader)(&next_cfg);
            let mut pguard = self.plugins.write().unwrap_or_else(|e| e.into_inner());
            *pguard = next_plugins;
        }
        self.status()
    }

    /// Synchronously deliver a test alert to all currently mounted plugins so
    /// the operator gets immediate connectivity feedback in the Settings UI.
    pub async fn send_test_alert(&self, message: Option<String>) -> Result<Vec<String>, String> {
        let snapshot: Vec<Arc<dyn NotifyPlugin>> =
            self.plugins.read().map(|g| g.clone()).unwrap_or_default();
        if snapshot.is_empty() {
            return Err("当前没有已挂载的通知通道，请先启用并填写对应配置后保存".into());
        }
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let msg = message
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "BlitzkriegBot 测试告警：通知通道连通正常".into());
        let event = SystemAlertEvent {
            level: AlertLevel::Critical,
            event_type: AlertEventType::Custom("TestAlert".into()),
            account_id: None,
            venue: None,
            message: msg,
            timestamp_ms: now_ms,
        };
        let mut delivered = Vec::new();
        let mut errors = Vec::new();
        for plugin in &snapshot {
            match plugin.send_alert(&event).await {
                Ok(()) => delivered.push(plugin.name().to_string()),
                Err(err) => errors.push(format!("{}: {err}", plugin.name())),
            }
        }
        if delivered.is_empty() {
            return Err(errors.join("; "));
        }
        if !errors.is_empty() {
            return Err(format!(
                "部分通道成功 ({})，失败: {}",
                delivered.join(", "),
                errors.join("; ")
            ));
        }
        Ok(delivered)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blitzkrieg_market_api::{AlertEventType, AlertLevel, BoxFuture};
    use std::sync::Mutex;

    struct RecordingPlugin {
        plugin_name: &'static str,
        min: AlertLevel,
        seen: Arc<Mutex<Vec<SystemAlertEvent>>>,
    }

    impl NotifyPlugin for RecordingPlugin {
        fn name(&self) -> &str {
            self.plugin_name
        }

        fn min_level(&self) -> AlertLevel {
            self.min
        }

        fn send_alert<'a>(
            &'a self,
            event: &'a SystemAlertEvent,
        ) -> BoxFuture<'a, Result<(), String>> {
            let seen = Arc::clone(&self.seen);
            let ev = event.clone();
            Box::pin(async move {
                seen.lock().unwrap().push(ev);
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn dispatcher_routes_alerts_respecting_min_level_without_blocking() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let plugin: Arc<dyn NotifyPlugin> = Arc::new(RecordingPlugin {
            plugin_name: "recording",
            min: AlertLevel::Warn,
            seen: Arc::clone(&seen),
        });
        let disp = NotifyDispatcher::spawn(vec![plugin]);

        assert!(disp.emit(SystemAlertEvent {
            level: AlertLevel::Info,
            event_type: AlertEventType::Custom("boot".into()),
            account_id: None,
            venue: None,
            message: "ignored below min_level".into(),
            timestamp_ms: 1,
        }));
        assert!(disp.emit(SystemAlertEvent {
            level: AlertLevel::Critical,
            event_type: AlertEventType::LossBreaker,
            account_id: Some("default".into()),
            venue: None,
            message: "breaker tripped".into(),
            timestamp_ms: 2,
        }));

        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let recorded = seen.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].event_type, AlertEventType::LossBreaker);
    }

    #[test]
    fn dispatcher_drops_gracefully_when_bounded_queue_is_full() {
        let (tx, _rx) = mpsc::channel::<SystemAlertEvent>(1);
        let disp = NotifyDispatcher {
            tx: Some(tx),
            plugins: Arc::new(RwLock::new(Vec::new())),
            config: Arc::new(RwLock::new(NotifyConfigState::default())),
            reloader: None,
            bot_poller_started: AtomicBool::new(false),
            recent_alerts: Arc::new(RwLock::new(VecDeque::with_capacity(RECENT_ALERTS_CAP))),
            dropped_alerts: Arc::new(AtomicU64::new(0)),
        };
        let ev = SystemAlertEvent {
            level: AlertLevel::Critical,
            event_type: AlertEventType::WsDisconnected,
            account_id: None,
            venue: Some("polymarket".into()),
            message: "ws stall".into(),
            timestamp_ms: 10,
        };
        assert!(disp.emit(ev.clone()));
        assert!(!disp.emit(ev));
        assert_eq!(disp.dropped_alerts(), 1);
    }

    #[tokio::test]
    async fn hot_reload_updates_status_without_exposing_secrets_and_delivers_test_alert() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_clone = Arc::clone(&seen);
        let reloader: NotifyReloader = Arc::new(move |cfg| {
            let mut list: Vec<Arc<dyn NotifyPlugin>> = Vec::new();
            if cfg.enabled_plugins.iter().any(|s| s == "telegram")
                && cfg.telegram_bot_token.is_some()
                && cfg.telegram_chat_id.is_some()
            {
                list.push(Arc::new(RecordingPlugin {
                    plugin_name: "telegram",
                    min: AlertLevel::Warn,
                    seen: Arc::clone(&seen_clone),
                }));
            }
            list
        });

        let disp = NotifyDispatcher::spawn_with_reloader(NotifyConfigState::default(), reloader);
        let before = disp.status();
        assert!(!before.active);
        assert!(before.hot_reload_supported);
        assert!(before.mounted_plugins.is_empty());

        let after = disp.apply_config(NotifyConfigUpdate {
            enabled_plugins: Some(vec!["telegram".into()]),
            cooldown_secs: Some(120),
            telegram_bot_token: Some("secret-bot-token-value".into()),
            telegram_chat_id: Some("-10012345".into()),
            ..Default::default()
        });
        assert!(after.active);
        assert_eq!(after.cooldown_secs, 120);
        assert!(after.telegram.enabled);
        assert!(after.telegram.token_set);
        assert!(after.telegram.mounted);
        assert_eq!(after.telegram.chat_id.as_deref(), Some("-10012345"));

        // Verify serialized status never leaks the secret token.
        let json = serde_json::to_string(&after).unwrap();
        assert!(!json.contains("secret-bot-token-value"));

        let delivered = disp.send_test_alert(Some("hello".into())).await.unwrap();
        assert_eq!(delivered, vec!["telegram"]);
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    fn reloader_mounting_telegram(seen: Arc<Mutex<Vec<SystemAlertEvent>>>) -> NotifyReloader {
        Arc::new(move |cfg| {
            if cfg.enabled_plugins.iter().any(|s| s == "telegram")
                && cfg.telegram_bot_token.is_some()
                && cfg.telegram_chat_id.is_some()
            {
                vec![Arc::new(RecordingPlugin {
                    plugin_name: "telegram",
                    min: AlertLevel::Warn,
                    seen: Arc::clone(&seen),
                }) as Arc<dyn NotifyPlugin>]
            } else {
                Vec::new()
            }
        })
    }

    #[tokio::test]
    async fn persisted_settings_restore_a_saved_channel_on_boot() {
        let mut settings = BTreeMap::new();
        settings.insert(setting_keys::PLUGINS.to_string(), "telegram".to_string());
        settings.insert(setting_keys::COOLDOWN_SECS.to_string(), "45".to_string());
        settings.insert(
            setting_keys::TELEGRAM_CHAT_ID.to_string(),
            "-10012345".to_string(),
        );
        let secrets = NotifySecrets {
            // Injected from the encrypted credential rows before the restore.
            telegram_bot_token: Some("restored-token".to_string()),
            ..Default::default()
        };

        let update = notify_config_update_from_settings(&settings, &secrets)
            .expect("a saved notify config must yield an update");
        assert_eq!(update.enabled_plugins, Some(vec!["telegram".to_string()]));
        assert_eq!(update.cooldown_secs, Some(45));

        let seen = Arc::new(Mutex::new(Vec::new()));
        let disp = NotifyDispatcher::spawn_with_reloader(
            NotifyConfigState::default(),
            reloader_mounting_telegram(Arc::clone(&seen)),
        );
        let status = disp.apply_config(update);
        assert_eq!(status.enabled_plugins, vec!["telegram".to_string()]);
        assert_eq!(status.cooldown_secs, 45);
        assert!(status.telegram.mounted);
        assert_eq!(status.telegram.chat_id.as_deref(), Some("-10012345"));
    }

    #[test]
    fn no_persisted_notify_keys_leaves_env_config_untouched() {
        let settings = BTreeMap::new();
        assert!(notify_config_update_from_settings(&settings, &NotifySecrets::default()).is_none());
    }

    #[tokio::test]
    async fn explicit_empty_settings_override_stale_env_values_after_restart() {
        // The writer stores "" for a cleared channel so the row is authoritative;
        // absent text must not resurrect a channel from BK_NOTIFY_* env.
        let mut settings = BTreeMap::new();
        settings.insert(setting_keys::PLUGINS.to_string(), String::new());
        settings.insert(setting_keys::TELEGRAM_CHAT_ID.to_string(), String::new());

        let update = notify_config_update_from_settings(&settings, &NotifySecrets::default())
            .expect("present-but-empty keys are a saved config");
        assert_eq!(update.enabled_plugins, Some(Vec::<String>::new()));

        let seen = Arc::new(Mutex::new(Vec::new()));
        let env_like = NotifyConfigState {
            enabled_plugins: vec!["telegram".to_string()],
            telegram_bot_token: Some("stale-env-token".to_string()),
            telegram_chat_id: Some("-100stale".to_string()),
            ..NotifyConfigState::default()
        };
        let disp = NotifyDispatcher::spawn_with_reloader(
            env_like,
            reloader_mounting_telegram(Arc::clone(&seen)),
        );
        assert!(!disp.status().mounted_plugins.is_empty());

        let status = disp.apply_config(update);
        assert!(status.enabled_plugins.is_empty());
        assert!(status.mounted_plugins.is_empty());
        assert!(status.telegram.chat_id.is_none());
    }

    #[test]
    fn unreadable_persisted_cooldown_keeps_the_boot_value() {
        let mut settings = BTreeMap::new();
        settings.insert(
            setting_keys::COOLDOWN_SECS.to_string(),
            "not-a-number".to_string(),
        );
        let update = notify_config_update_from_settings(&settings, &NotifySecrets::default())
            .expect("the cooldown key is present");
        assert_eq!(update.cooldown_secs, None);
    }

    #[tokio::test]
    async fn core_emits_order_placed_and_position_closed_notifications() {
        use crate::model::{FillPolicy, Mode, OrderRequest, Side, default_account_id};
        use crate::service::{Core, CoreConfig};
        use rust_decimal_macros::dec;

        let seen = Arc::new(Mutex::new(Vec::new()));
        let plugin: Arc<dyn NotifyPlugin> = Arc::new(RecordingPlugin {
            plugin_name: "recording",
            min: AlertLevel::Warn,
            seen: Arc::clone(&seen),
        });
        let disp = Arc::new(NotifyDispatcher::spawn(vec![plugin]));

        let mut core = Core::new(CoreConfig {
            mode: Mode::Dry,
            dry_seed_balance: dec!(500),
            trade_log_path: None,
            order_log_path: None,
            position_log_path: None,
            ..Default::default()
        });
        core.set_balance(dec!(500));
        core.set_notify_dispatcher(Arc::clone(&disp));

        let now_ms = 1_700_000_200_000_i64;
        core.book_snapshot(
            "tok-notify-btc",
            vec![(dec!(0.54), dec!(100))],
            vec![(dec!(0.56), dec!(100))],
            now_ms,
        );
        core.place(
            OrderRequest {
                strategy: "late_drift_5m_maker".into(),
                asset: "BTC".into(),
                direction: "up".into(),
                token_id: "tok-notify-btc".into(),
                condition_id: "cond-notify-btc".into(),
                side: Side::Buy,
                price: dec!(0.56),
                size: dec!(20),
                mode: FillPolicy::Taker,
                internal_key: "notify-buy-1".into(),
                round_slot: 100,
                account_id: default_account_id(),
            },
            0,
            now_ms,
        )
        .expect("buy fills");

        core.place(
            OrderRequest {
                strategy: "late_drift_5m_maker".into(),
                asset: "BTC".into(),
                direction: "up".into(),
                token_id: "tok-notify-btc".into(),
                condition_id: "cond-notify-btc".into(),
                side: Side::Sell,
                price: dec!(0.54),
                size: dec!(20),
                mode: FillPolicy::Taker,
                internal_key: "close:notify-sell-1".into(),
                round_slot: 100,
                account_id: default_account_id(),
            },
            0,
            now_ms + 5_000,
        )
        .expect("sell closes position");

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let recorded = seen.lock().unwrap();
        let placed: Vec<_> = recorded
            .iter()
            .filter(|e| e.event_type == AlertEventType::OrderPlaced)
            .collect();
        let closed: Vec<_> = recorded
            .iter()
            .filter(|e| e.event_type == AlertEventType::PositionClosed)
            .collect();
        assert_eq!(placed.len(), 2, "expected buy + sell OrderPlaced alerts");
        assert!(placed[0].message.contains("买入 BTC UP"));
        assert!(placed[1].message.contains("卖出 BTC UP"));
        assert_eq!(closed.len(), 1, "expected 1 PositionClosed alert");
        assert!(closed[0].message.contains("平仓 BTC UP"));
    }
}
