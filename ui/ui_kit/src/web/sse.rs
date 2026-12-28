//! Server-sent events: one shared snapshot broadcaster for live panel updates.
//!
//!   GET /api/events   → `text/event-stream`, authorized like every /api route
//!
//! All connected browser tabs share a single background poller (`SseHub`) that
//! polls the kernel once per `BK_SSE_TICK_MS` (default 1000 ms, min 250 ms),
//! serializes `render_json` once, and wakes connected streams only when the
//! FNV-1a hash changes. When the last subscriber disconnects, the poller exits
//! so an idle VPS pays zero SSE polling CPU.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Condvar;
use std::time::{Duration, Instant};

/// Default shared SSE poll interval (ms) on standard hosts.
pub const DEFAULT_SSE_TICK_MS: u64 = 1_000;
/// Default shared SSE poll interval (ms) on low-spec hosts (<= 2 vCPU).
pub const LOW_SPEC_SSE_TICK_MS: u64 = 2_500;
const MIN_SSE_TICK_MS: u64 = 250;

#[cfg(test)]
pub(super) fn resolve_sse_tick_ms(raw: Option<&str>) -> u64 {
    resolve_sse_tick_ms_for(raw, false)
}

pub(super) fn resolve_sse_tick_ms_for(raw: Option<&str>, low_spec: bool) -> u64 {
    let default_ms = if low_spec {
        LOW_SPEC_SSE_TICK_MS
    } else {
        DEFAULT_SSE_TICK_MS
    };
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<u64>().ok())
        .map(|ms| ms.max(MIN_SSE_TICK_MS))
        .unwrap_or(default_ms)
}

pub(super) fn host_is_low_spec() -> bool {
    std::thread::available_parallelism()
        .map(|n| n.get() <= 2)
        .unwrap_or(false)
}

#[derive(Default)]
struct HubState {
    subscribers: usize,
    poller_running: bool,
    seq: u64,
    hash: u64,
    doc: Arc<String>,
    last_snap: Option<UiSnapshot>,
    last_lifecycle: Option<LifecycleView>,
    updated_at: Option<Instant>,
}

/// Shared SSE snapshot broadcaster owned by `WebServer`.
pub(super) struct SseHub {
    state: Mutex<HubState>,
    changed: Condvar,
}

impl SseHub {
    pub(super) fn new() -> Self {
        Self {
            state: Mutex::new(HubState::default()),
            changed: Condvar::new(),
        }
    }

    /// Register a subscriber and ensure the single shared poller is running.
    fn subscribe(
        self: &Arc<Self>,
        snapshot_src: Arc<Mutex<IpcClient>>,
        dispatcher: Option<Arc<Mutex<Dispatcher>>>,
        trade_limit: usize,
    ) {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.subscribers += 1;
        if !st.poller_running {
            st.poller_running = true;
            let hub = Arc::clone(self);
            let tick = Duration::from_millis(resolve_sse_tick_ms_for(
                std::env::var("BK_SSE_TICK_MS").ok().as_deref(),
                host_is_low_spec(),
            ));
            if let Err(e) = std::thread::Builder::new()
                .name("ui-sse-poller".into())
                .spawn(move || {
                    hub.run_poller(snapshot_src, dispatcher, trade_limit, tick);
                })
            {
                st.poller_running = false;
                eprintln!("ui_kit sse: failed to spawn poller thread: {e}");
            }
        }
    }

    fn unsubscribe(&self) {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.subscribers = st.subscribers.saturating_sub(1);
        self.changed.notify_all();
    }

    fn run_poller(
        &self,
        snapshot_src: Arc<Mutex<IpcClient>>,
        dispatcher: Option<Arc<Mutex<Dispatcher>>>,
        trade_limit: usize,
        tick: Duration,
    ) {
        loop {
            {
                let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                if st.subscribers == 0 {
                    st.poller_running = false;
                    return;
                }
            }
            let (snap, lifecycle, doc) = {
                let snap = {
                    let mut c = snapshot_src.lock().unwrap_or_else(|p| p.into_inner());
                    c.snapshot(trade_limit)
                };
                let lifecycle = dispatcher.as_ref().and_then(|d| {
                    let mut d = d.lock().ok()?;
                    d.pump();
                    let health = d.health();
                    Some(LifecycleView {
                        enabled: d.lifecycle_enabled(),
                        managed: health.managed,
                        pid: health.pid,
                        socket: d.socket_path().to_string(),
                        restarts: health.restarts,
                        restart_given_up: health.restart_given_up,
                        last_exit: health.last_exit.as_ref().map(LifecycleExit::from),
                        give_up: health.alert.as_ref().map(LifecycleGiveUp::from),
                    })
                });
                let doc = render_json(&snap, lifecycle.as_ref());
                (snap, lifecycle, doc)
            };
            let hash = fnv1a(&doc);
            {
                let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                st.last_snap = Some(snap);
                st.last_lifecycle = lifecycle;
                st.updated_at = Some(Instant::now());
                if st.seq == 0 || st.hash != hash {
                    st.hash = hash;
                    st.doc = Arc::new(doc);
                    st.seq = st.seq.wrapping_add(1).max(1);
                    self.changed.notify_all();
                }
                if st.subscribers == 0 {
                    st.poller_running = false;
                    return;
                }
            }
            std::thread::sleep(tick);
        }
    }

    /// Return the most recent SSE-polled snapshot if it is fresher than `max_age`,
    /// letting `GET /api/snapshot` answer without contending on `snapshot_src`.
    pub(super) fn cached_snapshot(
        &self,
        max_age: Duration,
    ) -> Option<(UiSnapshot, Option<LifecycleView>)> {
        let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let updated = st.updated_at?;
        if updated.elapsed() <= max_age {
            let snap = st.last_snap.clone()?;
            Some((snap, st.last_lifecycle.clone()))
        } else {
            None
        }
    }

    /// Wait until a newer snapshot sequence arrives or `timeout` elapses.
    fn wait_next(&self, last_seq: u64, timeout: Duration) -> Option<(u64, u64, Arc<String>)> {
        let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if st.seq != 0 && st.seq != last_seq {
            return Some((st.seq, st.hash, Arc::clone(&st.doc)));
        }
        let (st, _) = self
            .changed
            .wait_timeout(st, timeout)
            .unwrap_or_else(|p| p.into_inner());
        if st.seq != 0 && st.seq != last_seq {
            Some((st.seq, st.hash, Arc::clone(&st.doc)))
        } else {
            None
        }
    }
}

/// Serve one SSE connection. Called from the route table after the auth gate
/// has passed; writes the response head and attaches the stream to the shared
/// `SseHub` broadcaster.
pub(super) fn serve_events(server: &WebServer, stream: TcpStream) {
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_nodelay(true);
    let closed = Arc::new(AtomicBool::new(false));
    let mut out = match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
    if out
        .write_all(
            b"HTTP/1.1 200 OK\r\n\
              Content-Type: text/event-stream\r\n\
              Cache-Control: no-store\r\n\
              Connection: close\r\n\
              \r\n",
        )
        .is_err()
    {
        return;
    }
    let _ = out.flush();

    let hub = Arc::clone(&server.sse_hub);
    hub.subscribe(
        server.snapshot_src.clone(),
        server.dispatcher.clone(),
        server.trade_limit,
    );
    let writer_closed = Arc::clone(&closed);
    let writer_hub = Arc::clone(&hub);
    let spawn_res = std::thread::Builder::new()
        .name("ui-sse-writer".into())
        .spawn(move || {
            let _ = out.write_all(b"retry: 3000\r\n\r\n");
            let _ = out.flush();
            let mut last_seq: u64 = 0;
            let mut last_hash: u64 = 0;
            let mut last_ping = Instant::now();
            while !writer_closed.load(Ordering::Relaxed) {
                if let Some((seq, hash, doc)) =
                    writer_hub.wait_next(last_seq, Duration::from_secs(1))
                {
                    last_seq = seq;
                    if hash != last_hash {
                        last_hash = hash;
                        let frame = format!("event: snapshot\r\ndata: {doc}\r\n\r\n");
                        if out.write_all(frame.as_bytes()).is_err() || out.flush().is_err() {
                            break;
                        }
                    }
                }
                if last_ping.elapsed() >= Duration::from_secs(15) {
                    last_ping = Instant::now();
                    if out.write_all(b": ping\r\n\r\n").is_err() || out.flush().is_err() {
                        break;
                    }
                }
            }
            writer_closed.store(true, Ordering::Relaxed);
            writer_hub.unsubscribe();
        });
    if let Err(e) = spawn_res {
        eprintln!("ui_kit sse: failed to spawn writer thread: {e}");
        hub.unsubscribe();
        return;
    }

    let mut reader = BufReader::new(stream);
    let mut sink = String::new();
    loop {
        match reader.read_line(&mut sink) {
            Ok(0) | Err(_) => break,
            Ok(_) => sink.clear(),
        }
    }
    closed.store(true, Ordering::Relaxed);
    server.sse_hub.changed.notify_all();
}

/// FNV-1a: change detection for the ticker.
fn fnv1a(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv1a_is_order_sensitive_and_stable() {
        let a = fnv1a("{\"connected\":true}");
        let b = fnv1a("{\"connected\":false}");
        let a2 = fnv1a("{\"connected\":true}");
        assert_ne!(a, b);
        assert_eq!(a, a2);
    }

    #[test]
    fn sse_tick_defaults_to_one_second_and_clamps_floor() {
        assert_eq!(resolve_sse_tick_ms(None), 1_000);
        assert_eq!(resolve_sse_tick_ms(Some("")), 1_000);
        assert_eq!(resolve_sse_tick_ms(Some("50")), 250);
        assert_eq!(resolve_sse_tick_ms(Some("2000")), 2_000);
        assert_eq!(resolve_sse_tick_ms_for(None, true), LOW_SPEC_SSE_TICK_MS);
        assert_eq!(resolve_sse_tick_ms_for(Some("1500"), true), 1_500);
    }

    #[test]
    fn cached_snapshot_returns_fresh_and_drops_expired() {
        let hub = SseHub::new();
        assert!(hub.cached_snapshot(Duration::from_secs(5)).is_none());
        {
            let mut st = hub.state.lock().unwrap();
            st.last_snap = Some(UiSnapshot::default());
            st.updated_at = Some(Instant::now());
        }
        assert!(hub.cached_snapshot(Duration::from_secs(5)).is_some());
        assert!(hub.cached_snapshot(Duration::ZERO).is_none());
    }
}
