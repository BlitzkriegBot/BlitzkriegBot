//! Gateway process supervisor & state reader for the standalone
//! `blitzkrieg-strategy-miner` plugin.
//!
//! Exposes three authenticated HTTP routes on `WebServer`:
//!   - `GET  /api/strategy-miner/status`
//!   - `POST /api/strategy-miner/run`
//!   - `POST /api/strategy-miner/stop`
//!
//! No trading logic lives here: it only launches/stops the standalone miner
//! process with bounded parameters and reads its JSON reports + genealogy.

use super::*;
use serde::Deserialize;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Default)]
pub(super) struct StrategyMinerSupervisor {
    child: Option<Child>,
    started_at_ms: Option<i64>,
    last_exit_code: Option<i32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunParams {
    max_candidates: Option<usize>,
    max_per_regime: Option<usize>,
    min_trades: Option<usize>,
    min_ev: Option<f64>,
    min_pf: Option<f64>,
    max_dd: Option<f64>,
    auto_enable: Option<bool>,
    enable_shadow_evolution: Option<bool>,
    loop_interval_sec: Option<u64>,
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn state_dir() -> PathBuf {
    std::env::var("BLITZKRIEG_MINER_STATE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("data/strategy_miner"))
}

fn resolve_miner_binary() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("BLITZKRIEG_MINER_BIN") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("blitzkrieg-strategy-miner"));
        }
    }
    candidates.push(PathBuf::from("target/release/blitzkrieg-strategy-miner"));
    candidates.push(PathBuf::from("target/debug/blitzkrieg-strategy-miner"));
    for c in candidates {
        if c.is_file() {
            return Some(c);
        }
    }
    None
}

fn resolve_core_binary() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sib = dir.join("blitzkrieg-core");
            if sib.is_file() {
                return sib;
            }
        }
    }
    let rel = PathBuf::from("target/release/blitzkrieg-core");
    if rel.is_file() {
        return rel;
    }
    PathBuf::from("target/debug/blitzkrieg-core")
}

fn read_genealogy_json(dir: &Path) -> serde_json::Value {
    let raw = fs::read_to_string(dir.join("genealogy.json")).ok();
    let parsed: Option<serde_json::Value> = raw.and_then(|s| serde_json::from_str(&s).ok());
    let Some(v) = parsed else {
        return serde_json::json!({
            "totalCycles": 0,
            "lastCycleTsMs": 0,
            "champions": [],
        });
    };
    let total_cycles = v.get("total_cycles").and_then(|x| x.as_u64()).unwrap_or(0);
    let last_ts = v
        .get("last_cycle_ts_ms")
        .and_then(|x| x.as_i64())
        .unwrap_or(0);
    let mut champions = Vec::new();
    if let Some(map) = v.get("champions").and_then(|x| x.as_object()) {
        for (id, rec) in map {
            let g = rec.get("genome");
            champions.push(serde_json::json!({
                "id": id,
                "title": g.and_then(|x| x.get("title")).and_then(|x| x.as_str()).unwrap_or(id),
                "regime": g.and_then(|x| x.get("regime")).and_then(|x| x.as_str()).unwrap_or("unknown"),
                "generation": g.and_then(|x| x.get("generation")).and_then(|x| x.as_u64()).unwrap_or(0),
                "parentId": g.and_then(|x| x.get("parent_id")).and_then(|x| x.as_str()),
                "mutationNote": g.and_then(|x| x.get("mutation_note")).and_then(|x| x.as_str()).unwrap_or(""),
                "stoneTrades": rec.get("stone_trades").and_then(|x| x.as_u64()).unwrap_or(0),
                "stoneWins": rec.get("stone_wins").and_then(|x| x.as_u64()).unwrap_or(0),
                "stoneNetPnlUsd": rec.get("stone_net_pnl_usd").and_then(|x| x.as_f64()).unwrap_or(0.0),
                "stoneEvUsd": rec.get("stone_ev_usd").and_then(|x| x.as_f64()).unwrap_or(0.0),
                "stoneProfitFactor": rec.get("stone_profit_factor").and_then(|x| x.as_f64()).unwrap_or(0.0),
                "stoneMaxDdUsd": rec.get("stone_max_dd_usd").and_then(|x| x.as_f64()).unwrap_or(0.0),
                "promotedAtMs": rec.get("promoted_at_ms").and_then(|x| x.as_i64()).unwrap_or(0),
            }));
        }
    }
    champions.sort_by(|a, b| {
        let pa = a
            .get("stoneNetPnlUsd")
            .and_then(|x| x.as_f64())
            .unwrap_or(0.0);
        let pb = b
            .get("stoneNetPnlUsd")
            .and_then(|x| x.as_f64())
            .unwrap_or(0.0);
        pb.partial_cmp(&pa).unwrap_or(std::cmp::Ordering::Equal)
    });
    serde_json::json!({
        "totalCycles": total_cycles,
        "lastCycleTsMs": last_ts,
        "champions": champions,
    })
}

fn read_latest_cycle_json(dir: &Path) -> serde_json::Value {
    let Ok(entries) = fs::read_dir(dir) else {
        return serde_json::Value::Null;
    };
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for e in entries.flatten() {
        let p = e.path();
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with("cycle-") && name.ends_with(".json") {
            if let Ok(mt) = e.metadata().and_then(|m| m.modified()) {
                if best.as_ref().map(|(b, _)| mt > *b).unwrap_or(true) {
                    best = Some((mt, p));
                }
            }
        }
    }
    let Some((_, path)) = best else {
        return serde_json::Value::Null;
    };
    let Ok(raw) = fs::read_to_string(path) else {
        return serde_json::Value::Null;
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return serde_json::Value::Null;
    };
    let stone_verified: Vec<serde_json::Value> = v
        .get("stone_verified")
        .and_then(|x| x.as_array())
        .map(|arr| {
            arr.iter()
                .map(|m| {
                    serde_json::json!({
                        "strategy": m.get("strategy").and_then(|x| x.as_str()).unwrap_or(""),
                        "closedTrades": m.get("closed_trades").and_then(|x| x.as_u64()).unwrap_or(0),
                        "wins": m.get("wins").and_then(|x| x.as_u64()).unwrap_or(0),
                        "winRatePct": m.get("win_rate_pct").and_then(|x| x.as_f64()).unwrap_or(0.0),
                        "netPnlUsd": m.get("net_pnl_usd").and_then(|x| x.as_f64()).unwrap_or(0.0),
                        "evPerTradeUsd": m.get("ev_per_trade_usd").and_then(|x| x.as_f64()).unwrap_or(0.0),
                        "profitFactor": m.get("profit_factor").and_then(|x| x.as_f64()).unwrap_or(0.0),
                        "maxDrawdownUsd": m.get("max_drawdown_usd").and_then(|x| x.as_f64()).unwrap_or(0.0),
                        "passedGate": m.get("passed_gate").and_then(|x| x.as_bool()).unwrap_or(false),
                        "rejectReason": m.get("reject_reason").and_then(|x| x.as_str()),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let ipc_reg = v.get("ipc_registration").and_then(|r| {
        if r.is_null() {
            None
        } else {
            Some(serde_json::json!({
                "packagesReloaded": r.get("packages_reloaded").and_then(|x| x.as_bool()).unwrap_or(false),
                "enabledStrategies": r.get("enabled_strategies").cloned().unwrap_or_else(|| serde_json::json!([])),
                "shadowEvolutionActivated": r.get("shadow_evolution_activated").and_then(|x| x.as_bool()).unwrap_or(false),
            }))
        }
    });

    let cp = v.get("corpus_profile");
    serde_json::json!({
        "cycleSeq": v.get("cycle_seq").and_then(|x| x.as_u64()).unwrap_or(0),
        "timestampMs": v.get("timestamp_ms").and_then(|x| x.as_i64()).unwrap_or(0),
        "genomesEvaluated": v.get("genomes_evaluated").and_then(|x| x.as_u64()).unwrap_or(0),
        "promotedWinners": v.get("promoted_winners").cloned().unwrap_or_else(|| serde_json::json!([])),
        "prunedCandidates": v.get("pruned_candidates").cloned().unwrap_or_else(|| serde_json::json!([])),
        "corpusProfile": {
            "rounds": cp.and_then(|x| x.get("rounds")).and_then(|x| x.as_u64()).unwrap_or(0),
            "tokens": cp.and_then(|x| x.get("tokens")).and_then(|x| x.as_u64()).unwrap_or(0),
            "snapshots": cp.and_then(|x| x.get("snapshots")).and_then(|x| x.as_u64()).unwrap_or(0),
            "regimeTicks": cp.and_then(|x| x.get("regime_ticks")).cloned().unwrap_or_else(|| serde_json::json!({})),
        },
        "stoneVerified": stone_verified,
        "ipcRegistration": ipc_reg,
    })
}

fn read_log_tail(dir: &Path, max_lines: usize) -> Vec<String> {
    let Ok(raw) = fs::read_to_string(dir.join("miner.log")) else {
        return Vec::new();
    };
    let lines: Vec<String> = raw.lines().map(String::from).collect();
    if lines.len() <= max_lines {
        lines
    } else {
        lines[lines.len() - max_lines..].to_vec()
    }
}

impl StrategyMinerSupervisor {
    fn poll_child(&mut self) -> (bool, Option<u32>) {
        if let Some(child) = self.child.as_mut() {
            match child.try_wait() {
                Ok(Some(status)) => {
                    self.last_exit_code = status.code();
                    self.child = None;
                    (false, None)
                }
                Ok(None) => (true, Some(child.id())),
                Err(_) => {
                    self.child = None;
                    (false, None)
                }
            }
        } else {
            (false, None)
        }
    }

    pub(super) fn status_value(&mut self) -> serde_json::Value {
        let (running, pid) = self.poll_child();
        let dir = state_dir();
        let bin = resolve_miner_binary();
        serde_json::json!({
            "running": running,
            "pid": pid,
            "startedAtMs": self.started_at_ms,
            "lastExitCode": self.last_exit_code,
            "binaryAvailable": bin.is_some(),
            "binaryPath": bin.as_ref().map(|p| p.display().to_string()),
            "genealogy": read_genealogy_json(&dir),
            "lastCycle": read_latest_cycle_json(&dir),
            "logTail": read_log_tail(&dir, 60),
        })
    }

    pub(super) fn start(
        &mut self,
        body: &str,
        socket_path: Option<String>,
    ) -> Result<(u32, serde_json::Value), (u16, String)> {
        let (running, pid) = self.poll_child();
        if running {
            return Err((
                409,
                format!("strategy miner already running (pid {})", pid.unwrap_or(0)),
            ));
        }
        let params: RunParams = if body.trim().is_empty() {
            RunParams::default()
        } else {
            serde_json::from_str(body).map_err(|e| (400, format!("invalid params: {e}")))?
        };
        let bin = resolve_miner_binary().ok_or_else(|| {
            (
                400,
                "blitzkrieg-strategy-miner binary not found; run `cargo build --release --bin blitzkrieg-strategy-miner`".to_string(),
            )
        })?;
        let dir = state_dir();
        let _ = fs::create_dir_all(&dir);
        let log_file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(dir.join("miner.log"))
            .map_err(|e| (500, format!("open miner.log: {e}")))?;
        let log_err = log_file
            .try_clone()
            .map_err(|e| (500, format!("clone miner.log fd: {e}")))?;

        let mut cmd = Command::new(&bin);
        cmd.arg("--archive-dir")
            .arg("data/archive")
            .arg("--lua-strategy-dir")
            .arg("user_layer/strategies_lua")
            .arg("--blitzkrieg-bin")
            .arg(resolve_core_binary())
            .arg("--state-dir")
            .arg(&dir)
            .arg("--max-candidates")
            .arg(params.max_candidates.unwrap_or(24).clamp(4, 48).to_string())
            .arg("--max-per-regime")
            .arg(params.max_per_regime.unwrap_or(4).clamp(1, 8).to_string())
            .arg("--min-trades")
            .arg(params.min_trades.unwrap_or(3).clamp(1, 50).to_string())
            .arg("--min-ev")
            .arg(format!(
                "{:.4}",
                params.min_ev.unwrap_or(0.01).clamp(0.0, 5.0)
            ))
            .arg("--min-pf")
            .arg(format!(
                "{:.2}",
                params.min_pf.unwrap_or(1.10).clamp(1.0, 10.0)
            ))
            .arg("--max-dd")
            .arg(format!(
                "{:.2}",
                params.max_dd.unwrap_or(50.0).clamp(1.0, 500.0)
            ));

        if let Some(sock) = socket_path {
            if !sock.is_empty() {
                cmd.arg("--socket").arg(sock);
            }
        }
        if params.auto_enable.unwrap_or(false) {
            cmd.arg("--auto-enable");
        }
        if params.enable_shadow_evolution.unwrap_or(false) {
            cmd.arg("--enable-shadow-evolution");
        }
        if let Some(sec) = params.loop_interval_sec {
            if sec > 0 {
                cmd.arg("--loop-interval-sec").arg(sec.max(300).to_string());
            }
        }

        cmd.stdout(Stdio::from(log_file))
            .stderr(Stdio::from(log_err));

        let child = cmd
            .spawn()
            .map_err(|e| (500, format!("spawn blitzkrieg-strategy-miner: {e}")))?;
        let pid = child.id();
        self.child = Some(child);
        self.started_at_ms = Some(now_epoch_ms());
        self.last_exit_code = None;
        let status = self.status_value();
        Ok((pid, status))
    }

    pub(super) fn stop(&mut self) -> (bool, serde_json::Value) {
        let stopped = if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
            true
        } else {
            false
        };
        let status = self.status_value();
        (stopped, status)
    }
}

impl WebServer {
    pub(super) fn strategy_miner_status(&self) -> (u16, &'static str, Vec<u8>) {
        let doc = match self.strategy_miner.lock() {
            Ok(mut m) => m.status_value(),
            Err(_) => serde_json::json!({ "error": "strategy miner supervisor poisoned" }),
        };
        (200, "application/json", doc.to_string().into_bytes())
    }

    pub(super) fn strategy_miner_run(&self, body: &str) -> (u16, &'static str, Vec<u8>) {
        let sock = self
            .dispatcher
            .as_ref()
            .and_then(|d| d.lock().ok().map(|dp| dp.socket_path().to_string()));
        match self.strategy_miner.lock() {
            Ok(mut m) => match m.start(body, sock) {
                Ok((pid, status)) => (
                    200,
                    "application/json",
                    serde_json::json!({
                        "started": true,
                        "pid": pid,
                        "status": status,
                    })
                    .to_string()
                    .into_bytes(),
                ),
                Err((code, msg)) => (
                    code,
                    "application/json",
                    serde_json::json!({ "error": msg }).to_string().into_bytes(),
                ),
            },
            Err(_) => (
                500,
                "application/json",
                serde_json::json!({ "error": "strategy miner supervisor poisoned" })
                    .to_string()
                    .into_bytes(),
            ),
        }
    }

    pub(super) fn strategy_miner_stop(&self) -> (u16, &'static str, Vec<u8>) {
        let doc = match self.strategy_miner.lock() {
            Ok(mut m) => {
                let (stopped, status) = m.stop();
                serde_json::json!({ "stopped": stopped, "status": status })
            }
            Err(_) => serde_json::json!({ "error": "strategy miner supervisor poisoned" }),
        };
        (200, "application/json", doc.to_string().into_bytes())
    }

    /// Read-only registry list + live readiness probes for all canonical
    /// `bk_contract::ToolPlugin` tools (`GET /api/tool-plugins`).
    pub(super) fn tool_plugins_list(&self) -> (u16, &'static str, Vec<u8>) {
        let checked_at_ms = now_epoch_ms();
        let version = env!("CARGO_PKG_VERSION");

        let miner_bin = resolve_miner_binary();
        let lua_dir = PathBuf::from("user_layer/strategies_lua");
        let miner_healthy = miner_bin.is_some() || lua_dir.exists();
        let miner_detail = match (&miner_bin, lua_dir.exists()) {
            (Some(b), true) => format!("ready (binary: {})", b.display()),
            (Some(b), false) => format!("binary found ({}), lua strategy dir missing", b.display()),
            (None, true) => {
                "lua strategy dir ready; build blitzkrieg-strategy-miner to enable one-click mining"
                    .to_string()
            }
            (None, false) => {
                "blitzkrieg-strategy-miner binary and lua strategy dir not found".to_string()
            }
        };

        let onchain_bin = resolve_named_binary("BLITZKRIEG_ONCHAIN_PULL_BIN", "onchain-pull");
        let onchain_dir = PathBuf::from("data/onchain");
        let onchain_detail = match (&onchain_bin, onchain_dir.exists()) {
            (Some(b), true) => format!("ready (binary: {}, dataset dir present)", b.display()),
            (Some(b), false) => format!(
                "ready (binary: {}, dataset dir will be created on first pull)",
                b.display()
            ),
            (None, true) => format!("dataset dir ready ({})", onchain_dir.display()),
            (None, false) => "ready (dataset dir will be created on first pull)".to_string(),
        };

        let tools = serde_json::json!([
            {
                "name": "strategy_miner",
                "version": version,
                "category": "strategy_mining",
                "summary": "Autonomous regime-aware strategy mining, Stone +EV backtest verification, and Shadow Evolution / Smart Trading IPC closed-loop plugin.",
                "capabilities": [
                    "one_shot",
                    "background_daemon",
                    "kernel_ipc_closed_loop",
                    "reads_archive",
                    "writes_strategies"
                ],
                "actions": ["status", "seeds", "screen", "mine"],
                "enabled": true,
                "binaryAvailable": miner_bin.is_some(),
                "binaryPath": miner_bin.as_ref().map(|p| p.display().to_string()),
                "health": {
                    "healthy": miner_healthy,
                    "detail": miner_detail,
                    "checkedAtMs": checked_at_ms
                }
            },
            {
                "name": "onchain_pull",
                "version": version,
                "category": "data_acquisition",
                "summary": "Polymarket Data/Gamma/CLOB on-chain history puller and backtest JSONL converter.",
                "capabilities": [
                    "one_shot",
                    "reads_archive",
                    "network_io"
                ],
                "actions": ["list", "pull"],
                "enabled": true,
                "binaryAvailable": onchain_bin.is_some(),
                "binaryPath": onchain_bin.as_ref().map(|p| p.display().to_string()),
                "health": {
                    "healthy": true,
                    "detail": onchain_detail,
                    "checkedAtMs": checked_at_ms
                }
            }
        ]);

        let doc = serde_json::json!({ "tools": tools });
        (200, "application/json", doc.to_string().into_bytes())
    }
}

fn resolve_named_binary(env_var: &str, bin_name: &str) -> Option<PathBuf> {
    if let Ok(p) = std::env::var(env_var) {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join(bin_name));
        }
    }
    candidates.push(PathBuf::from(format!("target/release/{bin_name}")));
    candidates.push(PathBuf::from(format!("target/debug/{bin_name}")));
    candidates.into_iter().find(|c| c.is_file())
}
