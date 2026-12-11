//! Authoritative Stone backtest verifier (`blitzkrieg-core --engine --backtest`).
//!
//! Runs candidate strategies in parallel batches against the real historical corpus,
//! parses Stone's JSON report, enforces strict `+EV` acceptance thresholds, and
//! prunes any candidate that fails verification.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use tokio::process::Command;

fn default_min_t_stat() -> f64 {
    1.96
}

/// Acceptance criteria for promoting a mined strategy from candidate to verified `+EV`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcceptanceGate {
    pub min_trades: usize,
    pub min_net_pnl_usd: f64,
    pub min_ev_per_trade_usd: f64,
    pub min_profit_factor: f64,
    pub max_drawdown_usd: f64,
    /// Minimum per-trade PnL t-statistic (`mean / (std / sqrt(N))`); 1.96 = 95% two-sided CI.
    #[serde(default = "default_min_t_stat")]
    pub min_t_stat: f64,
}

impl Default for AcceptanceGate {
    fn default() -> Self {
        Self {
            min_trades: 30,
            min_net_pnl_usd: 0.01,
            min_ev_per_trade_usd: 0.005,
            min_profit_factor: 1.05,
            max_drawdown_usd: 50.0,
            min_t_stat: default_min_t_stat(),
        }
    }
}

/// Verified per-strategy metrics parsed verbatim from Stone's `--backtest-report` JSON.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoneMetrics {
    pub strategy: String,
    pub closed_trades: usize,
    pub wins: usize,
    pub losses: usize,
    pub win_rate_pct: f64,
    pub net_pnl_usd: f64,
    pub ev_per_trade_usd: f64,
    pub profit_factor: f64,
    pub max_drawdown_usd: f64,
    #[serde(default)]
    pub t_stat: f64,
    pub fees_usd: f64,
    pub orders_rejected: usize,
    pub passed_gate: bool,
    pub reject_reason: Option<String>,
}

/// Parse one Stone `--backtest-report` JSON file into per-strategy `StoneMetrics`.
pub fn parse_stone_report(report_path: &Path, gate: &AcceptanceGate) -> Result<Vec<StoneMetrics>> {
    let raw = fs::read_to_string(report_path)
        .with_context(|| format!("read stone report {}", report_path.display()))?;
    let v: Value = serde_json::from_str(&raw)?;

    let mut tl_by_s: HashMap<String, Vec<f64>> = HashMap::new();
    if let Some(lines) = v.get("tradeLines").and_then(|x| x.as_array()) {
        for t in lines {
            if let (Some(s), Some(pnl)) = (
                t.get("strategy").and_then(|x| x.as_str()),
                t.get("netPnlUsd").and_then(|x| x.as_f64()),
            ) {
                tl_by_s.entry(s.to_string()).or_default().push(pnl);
            }
        }
    }

    let mut out = Vec::new();
    if let Some(strats) = v.get("strategies").and_then(|x| x.as_array()) {
        for s in strats {
            if !s.get("enabled").and_then(|x| x.as_bool()).unwrap_or(false) {
                continue;
            }
            let name = s
                .get("name")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let closed = s.get("closedTrades").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
            let wins = s.get("wins").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
            let losses = s.get("losses").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
            let net = s.get("netPnlUsd").and_then(|x| x.as_f64()).unwrap_or(0.0);
            let fees = s.get("feesUsd").and_then(|x| x.as_f64()).unwrap_or(0.0);
            let rej = s
                .get("ordersRejected")
                .and_then(|x| x.as_u64())
                .unwrap_or(0) as usize;
            let wr = if closed > 0 {
                wins as f64 / closed as f64 * 100.0
            } else {
                0.0
            };
            let ev = if closed > 0 { net / closed as f64 } else { 0.0 };

            let pnls = tl_by_s.get(&name).map(|v| v.as_slice()).unwrap_or(&[]);
            let gp: f64 = pnls.iter().copied().filter(|x| *x > 0.0).sum();
            let gl: f64 = pnls
                .iter()
                .copied()
                .filter(|x| *x < 0.0)
                .map(f64::abs)
                .sum();
            let pf = if gl > 0.0 {
                gp / gl
            } else if gp > 0.0 {
                99.0
            } else {
                0.0
            };
            let mut eq = 0.0f64;
            let mut peak = 0.0f64;
            let mut dd = 0.0f64;
            for &x in pnls {
                eq += x;
                if eq > peak {
                    peak = eq;
                }
                if peak - eq > dd {
                    dd = peak - eq;
                }
            }

            let t_stat = if pnls.len() >= 2 {
                let n = pnls.len() as f64;
                let mean = pnls.iter().sum::<f64>() / n;
                let var = pnls.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (n - 1.0);
                let std = var.sqrt();
                if std > 1e-12 {
                    mean / (std / n.sqrt())
                } else if mean > 0.0 {
                    99.0
                } else {
                    0.0
                }
            } else {
                0.0
            };

            let reject_reason = if closed < gate.min_trades {
                Some(format!("trades {closed} < min {}", gate.min_trades))
            } else if net < gate.min_net_pnl_usd {
                Some(format!(
                    "net_pnl {net:+.3} < min {:.3}",
                    gate.min_net_pnl_usd
                ))
            } else if ev < gate.min_ev_per_trade_usd {
                Some(format!(
                    "ev {ev:+.4} < min {:.4}",
                    gate.min_ev_per_trade_usd
                ))
            } else if pf < gate.min_profit_factor {
                Some(format!("pf {pf:.2} < min {:.2}", gate.min_profit_factor))
            } else if dd > gate.max_drawdown_usd {
                Some(format!("max_dd {dd:.3} > max {:.3}", gate.max_drawdown_usd))
            } else if gate.min_t_stat > 0.0 && t_stat < gate.min_t_stat {
                Some(format!("t_stat {t_stat:.2} < min {:.2}", gate.min_t_stat))
            } else {
                None
            };

            out.push(StoneMetrics {
                strategy: name,
                closed_trades: closed,
                wins,
                losses,
                win_rate_pct: wr,
                net_pnl_usd: net,
                ev_per_trade_usd: ev,
                profit_factor: pf,
                max_drawdown_usd: dd,
                t_stat,
                fees_usd: fees,
                orders_rejected: rej,
                passed_gate: reject_reason.is_none(),
                reject_reason,
            });
        }
    }
    Ok(out)
}

/// Parameters for a batched Stone backtest verification run.
pub struct StoneVerifyJob<'a> {
    pub blitzkrieg_bin: &'a Path,
    pub corpus_path: &'a Path,
    pub lua_strategy_dir: &'a Path,
    pub candidate_names: &'a [String],
    pub round_sec: i64,
    pub tick_ms: u64,
    pub batch_size: usize,
    pub report_dir: &'a Path,
    pub gate: &'a AcceptanceGate,
}

/// Run real Stone backtests in parallel batches for the given candidate strategy names.
pub async fn verify_candidates_with_stone(job: &StoneVerifyJob<'_>) -> Result<Vec<StoneMetrics>> {
    fs::create_dir_all(job.report_dir)?;
    let bsize = job.batch_size.max(1);
    let mut handles = Vec::new();

    for (bi, chunk) in job.candidate_names.chunks(bsize).enumerate() {
        let bin = job.blitzkrieg_bin.to_path_buf();
        let corpus = job.corpus_path.to_path_buf();
        let ldir = job.lua_strategy_dir.to_path_buf();
        let report_path: PathBuf = job.report_dir.join(format!("stone-batch-{bi}.json"));
        let names: Vec<String> = chunk.to_vec();
        let round_sec = job.round_sec;
        let tick_ms = job.tick_ms;

        handles.push(tokio::spawn(async move {
            let mut cmd = Command::new(&bin);
            cmd.arg("--engine")
                .arg("--round-sec")
                .arg(round_sec.to_string())
                .arg("--backtest")
                .arg(&corpus)
                .arg("--backtest-fast")
                .arg("--backtest-tick-ms")
                .arg(tick_ms.to_string())
                .arg("--fill-model")
                .arg("l2-strict")
                .arg("--max-positions")
                .arg("40")
                .arg("--max-positions-per-asset")
                .arg("15")
                .arg("--max-daily-loss")
                .arg("10000")
                .arg("--max-daily-loss-pct")
                .arg("100")
                .arg("--lua-strategy-dir")
                .arg(&ldir);
            for s in &names {
                cmd.arg("--enable-strategy").arg(s);
            }
            cmd.arg("--backtest-report").arg(&report_path);

            let output = cmd
                .output()
                .await
                .with_context(|| format!("spawn blitzkrieg-core batch {bi}"))?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                anyhow::bail!(
                    "Stone batch {bi} exited with {}: {}",
                    output.status,
                    stderr.chars().take(400).collect::<String>()
                );
            }
            Ok::<PathBuf, anyhow::Error>(report_path)
        }));
    }

    let mut all_metrics = Vec::new();
    for h in handles {
        let report_path = h.await??;
        let mut batch_metrics = parse_stone_report(&report_path, job.gate)?;
        all_metrics.append(&mut batch_metrics);
    }
    all_metrics.sort_by(|a, b| {
        b.net_pnl_usd
            .partial_cmp(&a.net_pnl_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    Ok(all_metrics)
}

/// Remove emitted candidate directories that failed Stone `+EV` verification.
pub fn prune_failed_candidates(
    lua_strategy_dir: &Path,
    metrics: &[StoneMetrics],
) -> Result<Vec<String>> {
    let mut pruned = Vec::new();
    for m in metrics {
        if !m.passed_gate {
            let p = lua_strategy_dir.join(&m.strategy);
            if p.is_dir() {
                fs::remove_dir_all(&p)?;
                pruned.push(m.strategy.clone());
            }
        }
    }
    Ok(pruned)
}
