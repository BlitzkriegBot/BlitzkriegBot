//! Shadow Evolution 2.0 — Holographic Microstructure & Episode Telemetry.
//!
//! Records structured trade & near-miss episodes with entry microstructure
//! features (OBI, spread, mid, spot basis, time left, host latency quantiles),
//! lifecycle excursions (MFE/MAE), and multi-delay counterfactual book
//! snapshots (`+50ms` to `+5000ms`) so the online price model can quantify
//! latency-induced Alpha decay.

use super::latency::{LatencyRegime, LatencySnapshot};
use crate::model::OrderbookSnapshot;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

/// Standard counterfactual delay horizons (milliseconds) sampled after signal.
pub const DELAY_HORIZONS_MS: [i64; 6] = [50, 150, 300, 600, 1500, 5000];
const MAX_PENDING_EPISODES: usize = 128;
const MAX_RECENT_EPISODES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EpisodeKind {
    Shadow,
    Live,
    NearMiss,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DelayHorizonSnapshot {
    pub delay_ms: i64,
    #[serde(with = "crate::decimal")]
    pub mid: Decimal,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<String>,
}

/// One structured microstructure & outcome episode.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShadowEpisode {
    pub timestamp_ms: i64,
    pub kind: EpisodeKind,
    pub strategy: String,
    pub variant_id: String,
    pub token_id: String,
    #[serde(with = "crate::decimal")]
    pub entry_price: Decimal,
    #[serde(with = "crate::decimal")]
    pub exit_price: Decimal,
    #[serde(with = "crate::decimal")]
    pub net_pnl: Decimal,
    pub hold_sec: i64,
    /// Top-5 orderbook imbalance in [-1, 1].
    #[serde(with = "crate::decimal")]
    pub obi: Decimal,
    #[serde(with = "crate::decimal")]
    pub spread: Decimal,
    #[serde(with = "crate::decimal")]
    pub mid_at_signal: Decimal,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spot_price: Option<String>,
    pub time_left_sec: i64,
    pub latency_p50_ms: i64,
    pub latency_p90_ms: i64,
    pub latency_regime: LatencyRegime,
    /// Max favorable excursion (best bid - entry) observed during hold.
    #[serde(with = "crate::decimal")]
    pub mfe: Decimal,
    /// Max adverse excursion (worst bid - entry) observed during hold.
    #[serde(with = "crate::decimal")]
    pub mae: Decimal,
    /// Multi-delay counterfactual snapshots sampled after signal creation.
    pub horizons: Vec<DelayHorizonSnapshot>,
}

/// Top-N orderbook imbalance: `(bid_vol - ask_vol) / (bid_vol + ask_vol)`.
pub fn compute_obi(book: &OrderbookSnapshot) -> Decimal {
    let bid_vol: Decimal = book.bids.iter().take(5).map(|(_, s)| *s).sum();
    let ask_vol: Decimal = book.asks.iter().take(5).map(|(_, s)| *s).sum();
    let total = bid_vol + ask_vol;
    if total <= Decimal::ZERO {
        Decimal::ZERO
    } else {
        (bid_vol - ask_vol) / total
    }
}

struct PendingHorizonTrack {
    episode: ShadowEpisode,
    next_horizon_idx: usize,
}

/// Tracks open horizon samplers, stores recent finalized episodes in memory for
/// online price modeling, and dispatches finalized episodes to the non-blocking
/// async batch sink (`store::episode_sink::EpisodeSink`).
pub struct EpisodeRecorder {
    audit_dir: PathBuf,
    enabled: bool,
    sink: crate::store::episode_sink::EpisodeSink,
    pending: Vec<PendingHorizonTrack>,
    recent: VecDeque<ShadowEpisode>,
}

impl EpisodeRecorder {
    pub fn new(audit_dir: impl AsRef<Path>, enabled: bool) -> Self {
        let dir = audit_dir.as_ref().to_path_buf();
        let sink = if enabled {
            crate::store::episode_sink::EpisodeSink::spawn(&dir)
        } else {
            crate::store::episode_sink::EpisodeSink::disabled()
        };
        Self {
            audit_dir: dir,
            enabled,
            sink,
            pending: Vec::new(),
            recent: VecDeque::new(),
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        if self.enabled == enabled {
            return;
        }
        self.enabled = enabled;
        self.sink = if enabled {
            crate::store::episode_sink::EpisodeSink::spawn(&self.audit_dir)
        } else {
            crate::store::episode_sink::EpisodeSink::disabled()
        };
    }

    /// Begin tracking post-signal delay horizons for an episode.
    pub fn start_episode(&mut self, episode: ShadowEpisode) {
        if self.pending.len() >= MAX_PENDING_EPISODES {
            let dropped = self.pending.remove(0);
            self.finalize(dropped.episode);
        }
        self.pending.push(PendingHorizonTrack {
            episode,
            next_horizon_idx: 0,
        });
    }

    /// Record an already-complete episode (e.g. closed shadow trade) directly.
    pub fn record_closed(&mut self, episode: ShadowEpisode) {
        self.finalize(episode);
    }

    /// Advance multi-delay counterfactual horizon sampling on every book tick.
    /// Returns any episodes that completed all horizons on this tick.
    pub fn on_book(
        &mut self,
        token_id: &str,
        book: &OrderbookSnapshot,
        now_ms: i64,
    ) -> Vec<ShadowEpisode> {
        let mut completed = Vec::new();
        let mut i = 0;
        while i < self.pending.len() {
            let track = &mut self.pending[i];
            let elapsed = now_ms - track.episode.timestamp_ms;
            if track.episode.token_id == token_id {
                while track.next_horizon_idx < DELAY_HORIZONS_MS.len() {
                    let target = DELAY_HORIZONS_MS[track.next_horizon_idx];
                    if elapsed >= target {
                        track.episode.horizons.push(DelayHorizonSnapshot {
                            delay_ms: target,
                            mid: book.mid_price,
                            bid: (book.best_bid > Decimal::ZERO).then(|| book.best_bid.to_string()),
                            ask: (book.best_ask > Decimal::ZERO).then(|| book.best_ask.to_string()),
                        });
                        track.next_horizon_idx += 1;
                    } else {
                        break;
                    }
                }
            }
            let max_horizon = *DELAY_HORIZONS_MS.last().unwrap_or(&5000);
            if track.next_horizon_idx >= DELAY_HORIZONS_MS.len() || elapsed > max_horizon + 2_000 {
                let done = self.pending.swap_remove(i);
                self.finalize(done.episode.clone());
                completed.push(done.episode);
            } else {
                i += 1;
            }
        }
        completed
    }

    pub fn recent(&self) -> &VecDeque<ShadowEpisode> {
        &self.recent
    }

    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    fn finalize(&mut self, ep: ShadowEpisode) {
        if self.enabled {
            self.sink.send(ep.clone());
        }
        if self.recent.len() >= MAX_RECENT_EPISODES {
            self.recent.pop_front();
        }
        self.recent.push_back(ep);
    }
}

/// Helper to build a baseline/variant episode snapshot from current book & latency.
#[allow(clippy::too_many_arguments)]
pub fn build_episode(
    timestamp_ms: i64,
    kind: EpisodeKind,
    strategy: &str,
    variant_id: &str,
    token_id: &str,
    entry_price: Decimal,
    exit_price: Decimal,
    net_pnl: Decimal,
    hold_sec: i64,
    book: Option<&OrderbookSnapshot>,
    spot_price: Option<Decimal>,
    time_left_sec: i64,
    latency: LatencySnapshot,
    latency_regime: LatencyRegime,
    mfe: Decimal,
    mae: Decimal,
) -> ShadowEpisode {
    let (obi, spread, mid) = match book {
        Some(b) => {
            let sp = if b.best_ask > Decimal::ZERO && b.best_bid > Decimal::ZERO {
                (b.best_ask - b.best_bid).max(Decimal::ZERO)
            } else {
                Decimal::ZERO
            };
            (compute_obi(b), sp, b.mid_price)
        }
        None => (Decimal::ZERO, Decimal::ZERO, entry_price),
    };
    ShadowEpisode {
        timestamp_ms,
        kind,
        strategy: strategy.to_string(),
        variant_id: variant_id.to_string(),
        token_id: token_id.to_string(),
        entry_price,
        exit_price,
        net_pnl,
        hold_sec,
        obi,
        spread,
        mid_at_signal: mid,
        spot_price: spot_price.map(|p| p.to_string()),
        time_left_sec,
        latency_p50_ms: latency.effective_exec_delay_ms,
        latency_p90_ms: latency.ws_lag_p90_ms + latency.order_rtt_p90_ms / 2,
        latency_regime,
        mfe,
        mae,
        horizons: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn recorder_samples_multi_delay_horizons_and_finalizes() {
        let dir = std::env::temp_dir().join(format!("bk-ep-{}", std::process::id()));
        let mut rec = EpisodeRecorder::new(&dir, false);
        let b0 = OrderbookSnapshot::from_levels(
            "t1",
            vec![(dec!(0.49), dec!(80))],
            vec![(dec!(0.51), dec!(20))],
            1000,
        );
        let ep = build_episode(
            1000,
            EpisodeKind::Shadow,
            "s",
            "baseline",
            "t1",
            dec!(0.51),
            dec!(0.55),
            dec!(0.4),
            12,
            Some(&b0),
            None,
            600,
            LatencySnapshot::default(),
            LatencyRegime::Low,
            dec!(0.05),
            dec!(-0.01),
        );
        assert_eq!(ep.obi, dec!(0.6));
        rec.start_episode(ep);

        let b1 = OrderbookSnapshot::from_levels(
            "t1",
            vec![(dec!(0.52), dec!(50))],
            vec![(dec!(0.54), dec!(50))],
            6500,
        );
        let done = rec.on_book("t1", &b1, 6500);
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].horizons.len(), DELAY_HORIZONS_MS.len());
        assert_eq!(rec.recent().len(), 1);
    }
}
