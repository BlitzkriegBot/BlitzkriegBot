//! The process-wide log filter and its self-report (#184).
//!
//! `EnvFilter::from_default_env()` with no `RUST_LOG` in the environment keeps
//! only ERROR. A production run is started by `scripts/upgrade.sh` as
//! `nohup … run` with stderr redirected to a run log, so the log existed but the
//! lines that would explain an incident — warn-level near misses, info-level
//! decisions, the error-level breadcrumbs this crate emits — were filtered out
//! before they were ever written, while the run looked perfectly healthy.
//!
//! So: the shipped default is INFO, an explicit `RUST_LOG` still wins outright
//! (the operator's escape hatch to DEBUG, unchanged), and the effective level is
//! echoed at startup — a run log must answer "what was this process configured
//! to record?" without anyone having to guess.
//!
//! One spelling of the rule, used by the subscriber in `main` and by the boot
//! banner in [`crate::ipc::server`], so the two cannot disagree about the level
//! the process is actually running.

use tracing::level_filters::LevelFilter;
use tracing_subscriber::EnvFilter;

/// The level a run records when `RUST_LOG` says nothing.
pub const DEFAULT_LEVEL: LevelFilter = LevelFilter::INFO;

/// Default filter directives when `RUST_LOG` is unset: INFO globally, while
/// per-tick strategy decision logs (`target: "strategy"`) stay quiet until
/// WARN so the CLI does not flood with repeated policy or gate rejections. An
/// explicit `RUST_LOG` (such as `RUST_LOG=info,strategy=info`) still wins.
pub const DEFAULT_DIRECTIVES: &str = "info,strategy=warn";

/// The filter this process logs through: `RUST_LOG` when set, else
/// [`DEFAULT_DIRECTIVES`].
///
/// `parse_lossy` ignores a malformed directive instead of failing: a typo in
/// an environment variable must not stop a trading process from booting.
pub fn log_filter() -> EnvFilter {
    match std::env::var("RUST_LOG") {
        Ok(v) if !v.trim().is_empty() => EnvFilter::builder()
            .with_default_directive(DEFAULT_LEVEL.into())
            .parse_lossy(v),
        _ => EnvFilter::builder()
            .with_default_directive(DEFAULT_LEVEL.into())
            .parse_lossy(DEFAULT_DIRECTIVES),
    }
}

/// Where the effective level came from, for the startup echo.
pub fn level_source() -> &'static str {
    match std::env::var("RUST_LOG") {
        Ok(v) if !v.trim().is_empty() => "RUST_LOG",
        _ => "default",
    }
}

/// The effective level as a lower-case word (`info`, `debug`, …): the highest
/// level any directive in the filter enables, or `off` when it enables nothing.
pub fn effective_level() -> String {
    effective_level_of(&log_filter())
}

fn effective_level_of(filter: &EnvFilter) -> String {
    // `Filter` is generic over the subscriber type; `Registry` is the subscriber
    // this process uses (`fmt().with_env_filter(...)`), and `EnvFilter` implements
    // it for every subscriber, so the choice only pins inference.
    let hint =
        tracing_subscriber::layer::Filter::<tracing_subscriber::Registry>::max_level_hint(filter);
    match hint {
        Some(level) if level != LevelFilter::OFF => level.to_string().to_ascii_lowercase(),
        _ => "off".to_string(),
    }
}

/// Bounded non-blocking writer for `tracing_subscriber`: hot-path threads
/// push formatted log lines into a bounded `sync_channel` (`try_send`, never
/// blocking on `write(2)` to stderr) while a single background thread drains
/// them to stderr. Drops on overflow rather than stalling trading.
#[derive(Clone)]
pub struct NonBlockingStderr {
    tx: std::sync::mpsc::SyncSender<Vec<u8>>,
}

/// Per-event buffer flushed on drop into the background writer channel.
pub struct NonBlockingStderrGuard {
    tx: std::sync::mpsc::SyncSender<Vec<u8>>,
    buf: Vec<u8>,
}

impl NonBlockingStderr {
    /// Spawn the background stderr drain thread with a bounded queue.
    pub fn spawn(capacity: usize) -> Self {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(capacity.max(64));
        let _ = std::thread::Builder::new()
            .name("bk-log-writer".into())
            .spawn(move || {
                use std::io::Write as _;
                // Never hold `std::io::stderr().lock()` across `rx.recv()`: any
                // `eprintln!` on the main or worker threads acquires the same
                // global stderr mutex and would deadlock forever when the
                // channel is idle.
                while let Ok(bytes) = rx.recv() {
                    let stderr = std::io::stderr();
                    let mut handle = stderr.lock();
                    let _ = handle.write_all(&bytes);
                    while let Ok(more) = rx.try_recv() {
                        let _ = handle.write_all(&more);
                    }
                    let _ = handle.flush();
                }
            });
        Self { tx }
    }
}

impl std::io::Write for NonBlockingStderrGuard {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if !self.buf.is_empty() {
            let chunk = std::mem::take(&mut self.buf);
            let _ = self.tx.try_send(chunk);
        }
        Ok(())
    }
}

impl Drop for NonBlockingStderrGuard {
    fn drop(&mut self) {
        if !self.buf.is_empty() {
            let chunk = std::mem::take(&mut self.buf);
            let _ = self.tx.try_send(chunk);
        }
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for NonBlockingStderr {
    type Writer = NonBlockingStderrGuard;

    fn make_writer(&'a self) -> Self::Writer {
        NonBlockingStderrGuard {
            tx: self.tx.clone(),
            buf: Vec::with_capacity(256),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tracing_subscriber::fmt::MakeWriter;

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    struct CaptureWriter(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for CaptureWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for Capture {
        type Writer = CaptureWriter;
        fn make_writer(&'a self) -> Self::Writer {
            CaptureWriter(self.0.clone())
        }
    }

    #[test]
    fn the_shipped_default_is_info() {
        assert_eq!(DEFAULT_LEVEL, LevelFilter::INFO);
        let filter = EnvFilter::builder()
            .with_default_directive(DEFAULT_LEVEL.into())
            .parse_lossy(DEFAULT_DIRECTIVES);
        assert_eq!(effective_level_of(&filter), "info");
        // A directive that only raises the ceiling is reported as the ceiling.
        let verbose = EnvFilter::builder()
            .with_default_directive(DEFAULT_LEVEL.into())
            .parse_lossy("blitzkrieg_core=debug");
        assert_eq!(effective_level_of(&verbose), "debug");
        // And "off" is reported as off rather than as an empty string.
        let silent = EnvFilter::builder().parse_lossy("off");
        assert_eq!(effective_level_of(&silent), "off");
    }

    #[test]
    fn default_filter_quiets_strategy_info_but_keeps_warn_and_other_info() {
        let cap = Capture::default();
        let filter = EnvFilter::builder()
            .with_default_directive(DEFAULT_LEVEL.into())
            .parse_lossy(DEFAULT_DIRECTIVES);
        let sub = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(cap.clone())
            .with_ansi(false)
            .finish();
        tracing::subscriber::with_default(sub, || {
            tracing::info!(target: "strategy", "entry rejected: noisy per-tick spam");
            tracing::warn!(target: "strategy", "strategy warning survives");
            tracing::info!(target: "other", "general info survives");
        });
        let text = String::from_utf8(cap.0.lock().unwrap().clone()).unwrap();
        assert!(
            !text.contains("noisy per-tick spam"),
            "default filter must silence INFO strategy logs, got: {text}"
        );
        assert!(
            text.contains("strategy warning survives"),
            "default filter must keep WARN strategy logs, got: {text}"
        );
        assert!(
            text.contains("general info survives"),
            "default filter must keep general INFO logs, got: {text}"
        );
    }

    #[test]
    fn non_blocking_stderr_does_not_deadlock_eprintln_when_idle() {
        let writer = NonBlockingStderr::spawn(64);
        // Let the background thread enter `rx.recv()`.
        std::thread::sleep(std::time::Duration::from_millis(30));
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            // Acquiring stderr lock via eprintln! must not block on the idle
            // background writer thread.
            eprintln!("non_blocking_stderr_does_not_deadlock_eprintln_when_idle probe");
            let _ = done_tx.send(());
        });
        done_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("eprintln! deadlocked against NonBlockingStderr background thread");
        drop(writer);
    }
}
