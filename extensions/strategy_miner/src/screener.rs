//! Fast in-memory empirical pre-screener for StrategyGenomes over ParsedCorpus.
//! Screens hundreds of candidate genomes in milliseconds before expensive
//! Stone backtest verification.

use crate::corpus::{MicroSnapshot, ParsedCorpus};
use crate::genome::{AssetFilter, MarketRegime, StrategyGenome};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScreenMetrics {
    pub genome_id: String,
    pub regime: MarketRegime,
    pub trades: usize,
    pub wins: usize,
    pub win_rate_pct: f64,
    pub net_pnl_usd: f64,
    pub ev_per_trade_usd: f64,
    pub profit_factor: f64,
    pub max_drawdown_usd: f64,
}

/// Evaluate whether a single microstructure snapshot triggers a genome's entry.
pub fn matches_genome(g: &StrategyGenome, s: &MicroSnapshot) -> bool {
    if s.time_left_sec < g.min_time_left as f64 || s.time_left_sec > g.max_time_left as f64 {
        return false;
    }
    if s.best_bid < g.min_px || s.best_bid > g.max_px {
        return false;
    }
    let spread = s.best_ask - s.best_bid;
    if spread < 0.0 || spread > g.max_spread {
        return false;
    }
    match g.asset_filter {
        AssetFilter::Any => {}
        AssetFilter::BtcOnly => {
            if s.asset != "BTC" {
                return false;
            }
        }
        AssetFilter::EthOnly => {
            if s.asset != "ETH" {
                return false;
            }
        }
        AssetFilter::SolOnly => {
            if s.asset != "SOL" {
                return false;
            }
        }
        AssetFilter::BtcOrEth => {
            if s.asset != "BTC" && s.asset != "ETH" {
                return false;
            }
        }
        AssetFilter::AltsOnly => {
            if s.asset == "BTC" {
                return false;
            }
        }
    }
    if let Some(v) = g.min_vol60_bps {
        if s.vol60_bps < v {
            return false;
        }
    }
    if let Some(v) = g.max_vol60_bps {
        if s.vol60_bps > v {
            return false;
        }
    }
    if let Some(v) = g.min_sr5_bps {
        if s.sr5_bps < v {
            return false;
        }
    }
    if let Some(v) = g.min_sr15_bps {
        if s.sr15_bps < v {
            return false;
        }
    }
    if let Some(v) = g.min_sr30_bps {
        if s.sr30_bps < v {
            return false;
        }
    }
    if let Some(v) = g.min_s_open_bps {
        if s.s_open_bps < v {
            return false;
        }
    }
    if let Some(v) = g.min_drop25 {
        if s.drop25 < v {
            return false;
        }
    }
    if let Some(v) = g.max_range25 {
        if s.range25 <= 0.0 || s.range25 > v {
            return false;
        }
    }
    if let Some(v) = g.min_above_mean25 {
        if s.mid < s.avg25 + v {
            return false;
        }
    }
    if let Some(v) = g.min_obi {
        if s.obi < v {
            return false;
        }
    }
    if let Some(v) = g.min_btc_sr15_bps {
        if s.btc_sr15_bps < v {
            return false;
        }
    }
    if let Some(v) = g.min_eth_sr15_bps {
        if s.eth_sr15_bps < v {
            return false;
        }
    }
    if let Some(v) = g.min_sol_sr15_bps {
        if s.sol_sr15_bps < v {
            return false;
        }
    }
    if let Some(v) = g.min_btc_open_bps {
        if s.btc_open_bps < v {
            return false;
        }
    }
    if let Some(v) = g.min_alt_outperform_bps {
        if (s.sr15_bps - s.btc_sr15_bps) < v {
            return false;
        }
    }
    if let Some(v) = g.min_aligned_fav_cnt {
        if s.aligned_fav_cnt < v {
            return false;
        }
    }
    true
}

/// Score one genome over the parsed corpus (pure 0%-fee Maker + Hold-to-Settlement, 10 shares).
pub fn screen_genome(g: &StrategyGenome, corpus: &ParsedCorpus, shares: f64) -> ScreenMetrics {
    let mut seen_cond: HashSet<&str> = HashSet::new();
    let mut trades = 0usize;
    let mut wins = 0usize;
    let mut gross_profit = 0.0f64;
    let mut gross_loss = 0.0f64;
    let mut equity = 0.0f64;
    let mut peak = 0.0f64;
    let mut max_dd = 0.0f64;

    for snap in &corpus.snapshots {
        if seen_cond.contains(snap.condition_id.as_str()) {
            continue;
        }
        let Some(&outcome) = corpus.outcomes.get(&snap.token_id) else {
            continue;
        };
        if matches_genome(g, snap) {
            seen_cond.insert(snap.condition_id.as_str());
            trades += 1;
            let pnl = shares * (outcome - snap.best_bid);
            if outcome > 0.5 {
                wins += 1;
            }
            if pnl >= 0.0 {
                gross_profit += pnl;
            } else {
                gross_loss += pnl.abs();
            }
            equity += pnl;
            if equity > peak {
                peak = equity;
            }
            if peak - equity > max_dd {
                max_dd = peak - equity;
            }
        }
    }

    let net_pnl = gross_profit - gross_loss;
    let ev = if trades > 0 {
        net_pnl / trades as f64
    } else {
        0.0
    };
    let wr = if trades > 0 {
        wins as f64 / trades as f64 * 100.0
    } else {
        0.0
    };
    let pf = if gross_loss > 0.0 {
        gross_profit / gross_loss
    } else if gross_profit > 0.0 {
        99.0
    } else {
        0.0
    };

    ScreenMetrics {
        genome_id: g.id.clone(),
        regime: g.regime,
        trades,
        wins,
        win_rate_pct: wr,
        net_pnl_usd: net_pnl,
        ev_per_trade_usd: ev,
        profit_factor: pf,
        max_drawdown_usd: max_dd,
    }
}

/// Select a regime-diverse top-N subset of `+EV` screened genomes for Stone verification.
pub fn select_diverse_candidates(
    genomes: &[StrategyGenome],
    corpus: &ParsedCorpus,
    min_trades: usize,
    min_ev: f64,
    max_per_regime: usize,
    max_total: usize,
) -> Vec<(StrategyGenome, ScreenMetrics)> {
    let mut scored: Vec<(StrategyGenome, ScreenMetrics)> = genomes
        .iter()
        .map(|g| (g.clone(), screen_genome(g, corpus, 10.0)))
        .filter(|(_, m)| {
            m.trades >= min_trades && m.net_pnl_usd > 0.0 && m.ev_per_trade_usd >= min_ev
        })
        .collect();

    scored.sort_by(|a, b| {
        b.1.net_pnl_usd
            .partial_cmp(&a.1.net_pnl_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut per_regime: BTreeMap<MarketRegime, usize> = BTreeMap::new();
    let mut picked = Vec::new();
    for item in scored {
        if picked.len() >= max_total {
            break;
        }
        let count = per_regime.entry(item.0.regime).or_insert(0);
        if *count < max_per_regime {
            *count += 1;
            picked.push(item);
        }
    }
    picked
}
