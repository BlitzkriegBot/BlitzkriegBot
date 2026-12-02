//! Non-blocking bounded alert dispatcher bridging the trading kernel to
//! external [`NotifyPlugin`] implementations.
//!
//! The hot trading path calls [`NotifyDispatcher::emit`], which uses
//! `try_send` on a bounded channel (`256` slots) and never awaits network I/O
//! or blocks the engine lock.

use blitzkrieg_market_api::{NotifyPlugin, SystemAlertEvent};
use std::sync::Arc;
use tokio::sync::mpsc;

const DEFAULT_QUEUE_CAP: usize = 256;

/// Asynchronous, bounded notification broadcaster owned by [`crate::service::Core`].
pub struct NotifyDispatcher {
    tx: Option<mpsc::Sender<SystemAlertEvent>>,
}

impl std::fmt::Debug for NotifyDispatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NotifyDispatcher")
            .field("active", &self.tx.is_some())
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
        Self { tx: None }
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
        let (tx, mut rx) = mpsc::channel::<SystemAlertEvent>(cap.max(1));
        tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                for plugin in &plugins {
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
        Self { tx: Some(tx) }
    }

    /// Enqueue an alert without ever blocking the caller.
    /// Returns `true` when queued, `false` when inactive or dropped due to backpressure.
    pub fn emit(&self, event: SystemAlertEvent) -> bool {
        let Some(tx) = &self.tx else {
            return false;
        };
        match tx.try_send(event) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(ev)) => {
                tracing::warn!(
                    event_type = ?ev.event_type,
                    level = ?ev.level,
                    "notify dispatcher queue full; dropping alert to protect trading hot path"
                );
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blitzkrieg_market_api::{AlertEventType, AlertLevel, BoxFuture};
    use std::sync::Mutex;

    struct RecordingPlugin {
        min: AlertLevel,
        seen: Arc<Mutex<Vec<SystemAlertEvent>>>,
    }

    impl NotifyPlugin for RecordingPlugin {
        fn name(&self) -> &str {
            "recording"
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
        let disp = NotifyDispatcher { tx: Some(tx) };
        let ev = SystemAlertEvent {
            level: AlertLevel::Warn,
            event_type: AlertEventType::WsDisconnected,
            account_id: None,
            venue: Some("polymarket".into()),
            message: "stream silent".into(),
            timestamp_ms: 10,
        };
        assert!(disp.emit(ev.clone()));
        assert!(!disp.emit(ev));
    }
}
