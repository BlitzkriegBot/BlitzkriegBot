//! Async non-blocking batch sink for Shadow Evolution 2.0 episode telemetry.
//!
//! Designed for low-spec VPS hosts (2C2G): the hot tick path only performs a
//! non-blocking `try_send` into a bounded channel (`CAP = 256`), dropping on
//! backpressure rather than stalling WebSocket ingestion. A single background
//! thread batches writes every 10 seconds (or 32 episodes) into daily rotated
//! files (`episodes-YYYYMMDD.jsonl`).

use crate::shadow_evolution::episode::ShadowEpisode;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::time::{Duration, Instant};

const CHANNEL_CAP: usize = 256;
const BATCH_FLUSH_COUNT: usize = 32;
const BATCH_FLUSH_INTERVAL: Duration = Duration::from_secs(10);

/// Non-blocking handle to the background episode batch writer.
pub struct EpisodeSink {
    tx: Option<SyncSender<ShadowEpisode>>,
}

impl EpisodeSink {
    pub fn disabled() -> Self {
        Self { tx: None }
    }

    pub fn spawn(audit_dir: impl AsRef<Path>) -> Self {
        let dir = audit_dir.as_ref().to_path_buf();
        let (tx, rx) = mpsc::sync_channel::<ShadowEpisode>(CHANNEL_CAP);
        let _ = std::thread::Builder::new()
            .name("bk-episode-sink".into())
            .spawn(move || writer_loop(dir, rx));
        Self { tx: Some(tx) }
    }

    /// Non-blocking enqueue; drops cleanly if the channel is full.
    pub fn send(&self, ep: ShadowEpisode) {
        if let Some(tx) = &self.tx {
            let _ = tx.try_send(ep);
        }
    }
}

fn writer_loop(dir: PathBuf, rx: mpsc::Receiver<ShadowEpisode>) {
    let mut buf: Vec<ShadowEpisode> = Vec::with_capacity(BATCH_FLUSH_COUNT);
    let mut last_flush = Instant::now();
    loop {
        let wait = BATCH_FLUSH_INTERVAL.saturating_sub(last_flush.elapsed());
        match rx.recv_timeout(wait) {
            Ok(ep) => {
                buf.push(ep);
                if buf.len() >= BATCH_FLUSH_COUNT {
                    flush_batch(&dir, &mut buf);
                    last_flush = Instant::now();
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                if !buf.is_empty() {
                    flush_batch(&dir, &mut buf);
                }
                last_flush = Instant::now();
            }
            Err(RecvTimeoutError::Disconnected) => {
                if !buf.is_empty() {
                    flush_batch(&dir, &mut buf);
                }
                break;
            }
        }
    }
}

fn flush_batch(dir: &Path, buf: &mut Vec<ShadowEpisode>) {
    if buf.is_empty() {
        return;
    }
    if std::fs::create_dir_all(dir).is_err() {
        buf.clear();
        return;
    }
    let day_tag = buf
        .last()
        .and_then(|e| crate::data_source::utc_stamp(e.timestamp_ms))
        .map(|s| s.chars().take(8).collect::<String>())
        .unwrap_or_else(|| "latest".into());
    let path = dir.join(format!("episodes-{day_tag}.jsonl"));
    let Ok(file) = OpenOptions::new().create(true).append(true).open(&path) else {
        buf.clear();
        return;
    };
    let mut writer = BufWriter::new(file);
    for ep in buf.drain(..) {
        if let Ok(line) = serde_json::to_string(&ep) {
            let _ = writer.write_all(line.as_bytes());
            let _ = writer.write_all(b"\n");
        }
    }
    let _ = writer.flush();
}
