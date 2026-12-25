//! Which clock stamps the L2 auth headers of trade-lane requests.
//!
//! With `use_server_time(true)` the SDK fetches `GET /time` before EVERY
//! authenticated request, so each place / cancel paid two serial round
//! trips. The trade lane now signs with the local clock, guarded: the
//! local-vs-venue offset is measured via `GET /time` probes (at boot and
//! periodically on [`CLOCK_PROBE_INTERVAL_MS`]), never from orderbook
//! mutation timestamps (`book.timestamp` reflects the last book change, which
//! naturally lags by seconds in quiet markets). Past [`MAX_LOCAL_SKEW_MS`]
//! the lane falls back to server time (the old behaviour) and says so; it
//! returns to the local clock when the offset comes back. Until the first
//! measurement it signs with server time.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

/// The largest local-vs-venue offset the local clock may sign with. The L2
/// header carries whole seconds; the `/time` probe resolves the offset only to
/// that second, so the bound leaves headroom on both sides.
pub const MAX_LOCAL_SKEW_MS: i64 = 2_000;

/// Interval between periodic `GET /time` probes in the REST book poller.
pub const CLOCK_PROBE_INTERVAL_MS: i64 = 300_000;

#[derive(Debug)]
pub struct ClockGuard {
    server_time: AtomicBool,
    last_offset_ms: AtomicI64,
    last_rtt_ms: AtomicI64,
}

impl ClockGuard {
    pub const fn new() -> Self {
        Self {
            server_time: AtomicBool::new(true),
            last_offset_ms: AtomicI64::new(i64::MIN),
            last_rtt_ms: AtomicI64::new(-1),
        }
    }

    /// Record one `/time` probe measurement (offset + HTTP RTT in ms).
    pub fn record_probe(&self, offset_ms: i64, rtt_ms: i64) {
        if rtt_ms >= 0 {
            self.last_rtt_ms.store(rtt_ms, Ordering::Relaxed);
        }
        self.record_offset_ms(offset_ms);
    }

    /// Record one local-minus-venue offset (ms). Logs every switch.
    pub fn record_offset_ms(&self, offset_ms: i64) {
        self.last_offset_ms.store(offset_ms, Ordering::Relaxed);
        let skewed = offset_ms.saturating_abs() > MAX_LOCAL_SKEW_MS;
        let was = self.server_time.swap(skewed, Ordering::Relaxed);
        if was != skewed {
            if skewed {
                tracing::warn!(
                    offset_ms,
                    max_ms = MAX_LOCAL_SKEW_MS,
                    "local clock off the venue's — trade lane signs with server time (GET /time per request)"
                );
            } else {
                tracing::info!(
                    offset_ms,
                    "local clock within bound — trade lane signs with the local clock"
                );
            }
        }
    }

    /// True while trade requests must sign with server time.
    pub fn use_server_time(&self) -> bool {
        self.server_time.load(Ordering::Relaxed)
    }

    /// The last recorded offset, `None` before the first measurement.
    pub fn last_offset_ms(&self) -> Option<i64> {
        let v = self.last_offset_ms.load(Ordering::Relaxed);
        (v != i64::MIN).then_some(v)
    }

    /// The last measured CLOB `/time` round-trip latency in ms, `None` before
    /// the first successful probe.
    pub fn last_rtt_ms(&self) -> Option<i64> {
        let v = self.last_rtt_ms.load(Ordering::Relaxed);
        (v >= 0).then_some(v)
    }
}

impl Default for ClockGuard {
    fn default() -> Self {
        Self::new()
    }
}

/// The process-wide guard: the book poller feeds it, the trade lane reads it.
pub static CLOCK_GUARD: ClockGuard = ClockGuard::new();

/// Offset from one `/time` probe: `server_s` (whole seconds) against the
/// midpoint of the local send/receive instants (ms). The second's own
/// truncation is centred out (+500 ms).
pub fn offset_from_server_time(local_sent_ms: i64, local_recv_ms: i64, server_s: i64) -> i64 {
    let mid = local_sent_ms + (local_recv_ms - local_sent_ms) / 2;
    mid - (server_s * 1000 + 500)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unmeasured_guard_signs_with_server_time() {
        let g = ClockGuard::new();
        assert!(g.use_server_time());
        assert_eq!(g.last_offset_ms(), None);
        assert_eq!(g.last_rtt_ms(), None);
    }

    #[test]
    fn record_probe_tracks_offset_and_rtt_ms() {
        let g = ClockGuard::new();
        g.record_probe(85, 290);
        assert!(!g.use_server_time());
        assert_eq!(g.last_offset_ms(), Some(85));
        assert_eq!(g.last_rtt_ms(), Some(290));
    }

    #[test]
    fn small_offset_uses_the_local_clock_large_one_falls_back() {
        let g = ClockGuard::new();
        g.record_offset_ms(120);
        assert!(!g.use_server_time());
        g.record_offset_ms(-(MAX_LOCAL_SKEW_MS + 1));
        assert!(g.use_server_time());
        g.record_offset_ms(MAX_LOCAL_SKEW_MS + 1);
        assert!(g.use_server_time());
        g.record_offset_ms(-300);
        assert!(!g.use_server_time());
        assert_eq!(g.last_offset_ms(), Some(-300));
    }

    #[test]
    fn boot_probe_offset_centres_the_rtt_and_the_second() {
        // Sent at ...000.000, received 200 ms later; venue says second 1000.
        assert_eq!(offset_from_server_time(1_000_000, 1_000_200, 1_000), -400);
        // A local clock 5 s ahead.
        assert_eq!(offset_from_server_time(1_005_400, 1_005_600, 1_000), 5_000);
    }
}
