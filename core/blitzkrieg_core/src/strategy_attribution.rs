//! Strategy conditional-slice `+EV` attribution and cross-strategy return-stream
//! correlation matrix (Medallion Audit Stage 3 · Round 2 / P1-1).
//!
//! # Cash-truth & statistical discipline
//!
//! - **Every dollar traces to a closed [`TradeRecord`]**: money totals stay in
//!   exact [`Decimal`]; `total_net_pnl_usd == verified_net_pnl_usd +
//!   unverified_net_pnl_usd` is an invariant on every strategy and slice.
//! - **Unverified (`source == "fallback"`) rows are first-class**: they are
//!   reported transparently as a subset of total PnL, never silently subtracted
//!   from totals, and **excluded** from both the `+EV` sample-size verdict and
//!   the cross-strategy return-stream correlation matrix so unconfirmed
//!   bookkeeping estimates can never manufacture a `+EV` badge or distort
//!   pairwise correlation.
//! - **Unknown is a first-class state**:
//!   - win rate delegates to [`Tally::win_rate`] (`None` when 0 decided trades);
//!   - conditional-slice `+EV` verdict is [`EvVerdict::InsufficientSample`] when
//!     `verified_trades < min_slice_trades`;
//!   - pairwise correlation is `None` with
//!     [`CorrelationStatus::InsufficientOverlap`] when two strategies share fewer
//!     than `min_overlap_buckets` active time buckets (never zero-padded into a
//!     fake `r = 0.0`), and [`CorrelationStatus::ZeroVariance`] when either
//!     series is constant.
//! - **Pseudo-diversification gate**: any strategy pair with verified return
//!   correlation `r > pseudo_diversified_threshold` (default `0.7`) is flagged
//!   [`CorrelationStatus::PseudoDiversified`] (`pseudo_diversified == true`).

use crate::metrics::Tally;
use crate::trade::TradeRecord;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Default wall-clock bucket width for return-stream alignment: 1 hour.
pub const DEFAULT_CORRELATION_BUCKET_MS: i64 = 3_600_000;
/// Default minimum verified trades required before assigning a `+EV` verdict.
pub const DEFAULT_MIN_SLICE_TRADES: u64 = 10;
/// Default minimum overlapping active buckets required to compute Pearson `r`.
pub const DEFAULT_MIN_OVERLAP_BUCKETS: usize = 5;
/// Default correlation threshold above which a pair is flagged pseudo-diversified.
pub const DEFAULT_PSEUDO_DIVERSIFIED_THRESHOLD: f64 = 0.7;

/// Provenance of the closed-trade input backing an attribution report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttributionDataSource {
    /// Caller-provided slice of `TradeRecord`s (offline analysis / tests).
    ProvidedSlice,
    /// Durable SQLite `trades` table via `TradeRead::load_trades`.
    SqliteTradeLog,
    /// In-memory `PositionBook::closed_positions` (only when `Core` has no `trade_log`).
    InMemoryClosedPositions,
}

/// Configuration for [`analyze_trades`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttributionConfig {
    /// Wall-clock bucket width in milliseconds (`> 0`) used to align strategy
    /// return streams for Pearson correlation.
    pub bucket_ms: i64,
    /// Minimum verified trades in a strategy or conditional slice before
    /// emitting [`EvVerdict::Positive`] or [`EvVerdict::NonPositive`].
    pub min_slice_trades: u64,
    /// Minimum overlapping active buckets where BOTH strategies have verified
    /// closed trades before computing Pearson `r`.
    pub min_overlap_buckets: usize,
    /// Strict lower bound (`r > threshold`) for flagging a strategy pair as
    /// pseudo-diversified (`0.0 <= threshold <= 1.0`).
    pub pseudo_diversified_threshold: f64,
}

impl Default for AttributionConfig {
    fn default() -> Self {
        Self {
            bucket_ms: DEFAULT_CORRELATION_BUCKET_MS,
            min_slice_trades: DEFAULT_MIN_SLICE_TRADES,
            min_overlap_buckets: DEFAULT_MIN_OVERLAP_BUCKETS,
            pseudo_diversified_threshold: DEFAULT_PSEUDO_DIVERSIFIED_THRESHOLD,
        }
    }
}

impl AttributionConfig {
    /// Validate configuration invariants. Rejects invalid knobs instead of
    /// silently substituting defaults.
    pub fn validate(&self) -> Result<(), String> {
        if self.bucket_ms <= 0 {
            return Err(format!(
                "bucket_ms must be positive, got {}",
                self.bucket_ms
            ));
        }
        if self.min_slice_trades == 0 {
            return Err("min_slice_trades must be >= 1".to_string());
        }
        if self.min_overlap_buckets < 2 {
            return Err(format!(
                "min_overlap_buckets must be >= 2 for Pearson correlation, got {}",
                self.min_overlap_buckets
            ));
        }
        if !self.pseudo_diversified_threshold.is_finite()
            || !(0.0..=1.0).contains(&self.pseudo_diversified_threshold)
        {
            return Err(format!(
                "pseudo_diversified_threshold must be finite in [0.0, 1.0], got {}",
                self.pseudo_diversified_threshold
            ));
        }
        Ok(())
    }
}

/// Conditional slicing dimension for per-strategy `+EV` attribution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SliceDimension {
    Asset,
    Direction,
    EntryPriceBucket,
    HoldTimeBucket,
    EntryRole,
    Venue,
    Source,
}

impl SliceDimension {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Asset => "asset",
            Self::Direction => "direction",
            Self::EntryPriceBucket => "entry_price_bucket",
            Self::HoldTimeBucket => "hold_time_bucket",
            Self::EntryRole => "entry_role",
            Self::Venue => "venue",
            Self::Source => "source",
        }
    }

    const ALL: [Self; 7] = [
        Self::Asset,
        Self::Direction,
        Self::EntryPriceBucket,
        Self::HoldTimeBucket,
        Self::EntryRole,
        Self::Venue,
        Self::Source,
    ];
}

/// First-class `+EV` status: small samples are explicitly `InsufficientSample`
/// ("unknown"), never coerced to positive or negative.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvVerdict {
    /// `verified_trades >= min_slice_trades` and `verified_net_pnl_usd > 0`.
    Positive,
    /// `verified_trades >= min_slice_trades` and `verified_net_pnl_usd <= 0`.
    NonPositive,
    /// `verified_trades < min_slice_trades`: sample too small to judge.
    InsufficientSample,
}

/// Aggregated performance metrics for a strategy or one of its conditional slices.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SliceMetrics {
    pub total_trades: u64,
    pub verified_trades: u64,
    pub unverified_trades: u64,
    pub tally: Tally,
    /// Single-source-of-truth win rate (`Tally::win_rate`), `None` if 0 decided.
    pub win_rate: Option<f64>,
    #[serde(with = "crate::decimal")]
    pub total_cost_usd: Decimal,
    #[serde(with = "crate::decimal")]
    pub total_gross_pnl_usd: Decimal,
    #[serde(with = "crate::decimal")]
    pub total_fees_usd: Decimal,
    #[serde(with = "crate::decimal")]
    pub total_net_pnl_usd: Decimal,
    #[serde(with = "crate::decimal")]
    pub verified_net_pnl_usd: Decimal,
    /// Subset of `total_net_pnl_usd` coming from `source == "fallback"` rows.
    /// Never subtracted from `total_net_pnl_usd`.
    #[serde(with = "crate::decimal")]
    pub unverified_net_pnl_usd: Decimal,
    #[serde(with = "crate::decimal::opt")]
    pub ev_per_trade_usd: Option<Decimal>,
    #[serde(with = "crate::decimal::opt")]
    pub verified_ev_per_trade_usd: Option<Decimal>,
    #[serde(with = "crate::decimal::opt")]
    pub ev_per_dollar_risked: Option<Decimal>,
    pub ev_verdict: EvVerdict,
}

/// One conditional slice `(dimension, slice_key)` under a strategy.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConditionalSliceReport {
    pub dimension: SliceDimension,
    pub slice_key: String,
    pub metrics: SliceMetrics,
}

/// Full attribution report for one strategy.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StrategyAttribution {
    pub strategy: String,
    pub overall: SliceMetrics,
    pub positive_ev_slices: usize,
    pub non_positive_ev_slices: usize,
    pub insufficient_sample_slices: usize,
    /// `true` when at least one conditional slice has sufficient verified
    /// sample and `NonPositive` EV (surfaces hidden bleeding slices).
    pub has_bleeding_slices: bool,
    pub slices: Vec<ConditionalSliceReport>,
}

/// Status of a pairwise cross-strategy correlation computation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CorrelationStatus {
    /// Pearson `r` computed and `r <= pseudo_diversified_threshold`.
    Computed,
    /// Pearson `r` computed and `r > pseudo_diversified_threshold`.
    PseudoDiversified,
    /// Fewer than `min_overlap_buckets` overlapping active buckets ("unknown").
    InsufficientOverlap,
    /// At least one strategy had zero variance across overlapping buckets ("unknown").
    ZeroVariance,
}

/// Pairwise correlation entry for `(strategy_a, strategy_b)` (`strategy_a < strategy_b`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StrategyPairCorrelation {
    pub strategy_a: String,
    pub strategy_b: String,
    pub buckets_a: usize,
    pub buckets_b: usize,
    pub overlap_buckets: usize,
    pub pearson_r: Option<f64>,
    pub status: CorrelationStatus,
    pub pseudo_diversified: bool,
}

/// Cross-strategy return-stream correlation matrix.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CorrelationMatrix {
    pub bucket_ms: i64,
    pub min_overlap_buckets: usize,
    pub pseudo_diversified_threshold: f64,
    pub strategies: Vec<String>,
    /// Number of `source == "fallback"` trades excluded from return-stream
    /// correlation so unverified estimates do not distort `r`.
    pub excluded_unverified_trades: u64,
    pub pairs: Vec<StrategyPairCorrelation>,
    /// Quick list of pairs with `status == CorrelationStatus::PseudoDiversified`.
    pub pseudo_diversified_pairs: Vec<StrategyPairCorrelation>,
}

/// Top-level Round 2 attribution & correlation report.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StrategyAttributionReport {
    pub data_source: AttributionDataSource,
    pub config: AttributionConfig,
    pub total_trades: u64,
    pub verified_trades: u64,
    pub unverified_trades: u64,
    pub strategies: Vec<StrategyAttribution>,
    pub correlation: CorrelationMatrix,
}

#[derive(Default)]
struct MetricsAcc {
    total_trades: u64,
    verified_trades: u64,
    unverified_trades: u64,
    wins: u64,
    losses: u64,
    flats: u64,
    total_cost_usd: Decimal,
    total_gross_pnl_usd: Decimal,
    total_fees_usd: Decimal,
    total_net_pnl_usd: Decimal,
    verified_net_pnl_usd: Decimal,
    unverified_net_pnl_usd: Decimal,
}

impl MetricsAcc {
    fn push(&mut self, t: &TradeRecord) {
        self.total_trades += 1;
        let is_unverified = is_unverified_trade(t);
        if is_unverified {
            self.unverified_trades += 1;
            self.unverified_net_pnl_usd += t.net_pnl_usd;
        } else {
            self.verified_trades += 1;
            self.verified_net_pnl_usd += t.net_pnl_usd;
        }
        match crate::metrics::Outcome::of_net(t.net_pnl_usd) {
            crate::metrics::Outcome::Win => self.wins += 1,
            crate::metrics::Outcome::Loss => self.losses += 1,
            crate::metrics::Outcome::Flat => self.flats += 1,
        }
        self.total_cost_usd += t.cost_usd;
        self.total_gross_pnl_usd += t.gross_pnl_usd;
        self.total_fees_usd += t.fees_usd;
        self.total_net_pnl_usd += t.net_pnl_usd;
    }

    fn finish(self, min_slice_trades: u64) -> SliceMetrics {
        let win_rate = Tally::win_rate_of(self.wins, self.losses);
        let tally = Tally {
            wins: u32::try_from(self.wins).unwrap_or(u32::MAX),
            losses: u32::try_from(self.losses).unwrap_or(u32::MAX),
            flats: u32::try_from(self.flats).unwrap_or(u32::MAX),
        };
        let ev_per_trade_usd = (self.total_trades > 0)
            .then(|| self.total_net_pnl_usd / Decimal::from(self.total_trades));
        let verified_ev_per_trade_usd = (self.verified_trades > 0)
            .then(|| self.verified_net_pnl_usd / Decimal::from(self.verified_trades));
        let ev_per_dollar_risked = (self.total_cost_usd > Decimal::ZERO)
            .then(|| self.total_net_pnl_usd / self.total_cost_usd);
        let ev_verdict = if self.verified_trades < min_slice_trades {
            EvVerdict::InsufficientSample
        } else if self.verified_net_pnl_usd > Decimal::ZERO {
            EvVerdict::Positive
        } else {
            EvVerdict::NonPositive
        };
        SliceMetrics {
            total_trades: self.total_trades,
            verified_trades: self.verified_trades,
            unverified_trades: self.unverified_trades,
            tally,
            win_rate,
            total_cost_usd: self.total_cost_usd,
            total_gross_pnl_usd: self.total_gross_pnl_usd,
            total_fees_usd: self.total_fees_usd,
            total_net_pnl_usd: self.total_net_pnl_usd,
            verified_net_pnl_usd: self.verified_net_pnl_usd,
            unverified_net_pnl_usd: self.unverified_net_pnl_usd,
            ev_per_trade_usd,
            verified_ev_per_trade_usd,
            ev_per_dollar_risked,
            ev_verdict,
        }
    }
}

fn is_unverified_trade(t: &TradeRecord) -> bool {
    let s = t.source.trim();
    s.eq_ignore_ascii_case("fallback") || s.eq_ignore_ascii_case("reconciled")
}

fn label_or_undeclared(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "undeclared".to_string()
    } else {
        trimmed.to_string()
    }
}

fn entry_price_bucket(price: Decimal) -> &'static str {
    let p25 = Decimal::new(25, 2);
    let p50 = Decimal::new(50, 2);
    let p75 = Decimal::new(75, 2);
    let p90 = Decimal::new(90, 2);
    if price < p25 {
        "<0.25"
    } else if price < p50 {
        "0.25-0.50"
    } else if price < p75 {
        "0.50-0.75"
    } else if price < p90 {
        "0.75-0.90"
    } else {
        ">=0.90"
    }
}

fn hold_time_bucket(hold_sec: i64) -> &'static str {
    if hold_sec < 0 {
        "unknown"
    } else if hold_sec <= 30 {
        "<=30s"
    } else if hold_sec <= 180 {
        "31-180s"
    } else if hold_sec <= 600 {
        "181-600s"
    } else {
        ">600s"
    }
}

fn slice_key_for(t: &TradeRecord, dim: SliceDimension) -> String {
    match dim {
        SliceDimension::Asset => label_or_undeclared(&t.asset),
        SliceDimension::Direction => label_or_undeclared(&t.direction),
        SliceDimension::EntryPriceBucket => entry_price_bucket(t.entry_price).to_string(),
        SliceDimension::HoldTimeBucket => hold_time_bucket(t.hold_time_sec).to_string(),
        SliceDimension::EntryRole => {
            if t.was_maker_entry {
                "maker_entry".to_string()
            } else {
                "taker_entry".to_string()
            }
        }
        SliceDimension::Venue => label_or_undeclared(&t.venue),
        SliceDimension::Source => label_or_undeclared(&t.source),
    }
}

/// Analyze closed trades into per-strategy conditional-slice `+EV` attribution
/// and a cross-strategy return-stream correlation matrix.
///
/// Pure and deterministic: no I/O, no SQL, no mutation.
pub fn analyze_trades(
    trades: &[TradeRecord],
    cfg: &AttributionConfig,
) -> Result<StrategyAttributionReport, String> {
    analyze_trades_with_source(trades, cfg, AttributionDataSource::ProvidedSlice)
}

/// Same as [`analyze_trades`], tagging the report with its explicit
/// [`AttributionDataSource`] provenance.
pub fn analyze_trades_with_source(
    trades: &[TradeRecord],
    cfg: &AttributionConfig,
    data_source: AttributionDataSource,
) -> Result<StrategyAttributionReport, String> {
    cfg.validate()?;

    let mut per_strategy_overall: BTreeMap<String, MetricsAcc> = BTreeMap::new();
    let mut per_strategy_slices: BTreeMap<String, BTreeMap<(SliceDimension, String), MetricsAcc>> =
        BTreeMap::new();
    // Strategy -> (bucket_id -> verified net PnL in Decimal)
    let mut bucket_returns: BTreeMap<String, BTreeMap<i64, Decimal>> = BTreeMap::new();

    let mut total_trades = 0u64;
    let mut verified_trades = 0u64;
    let mut unverified_trades = 0u64;

    for t in trades {
        total_trades += 1;
        let strategy = label_or_undeclared(&t.strategy);

        per_strategy_overall
            .entry(strategy.clone())
            .or_default()
            .push(t);

        let slice_map = per_strategy_slices.entry(strategy.clone()).or_default();
        for dim in SliceDimension::ALL {
            let key = slice_key_for(t, dim);
            slice_map.entry((dim, key)).or_default().push(t);
        }

        if is_unverified_trade(t) {
            unverified_trades += 1;
        } else {
            verified_trades += 1;
            let bucket_id = t.exit_time.div_euclid(cfg.bucket_ms);
            *bucket_returns
                .entry(strategy)
                .or_default()
                .entry(bucket_id)
                .or_insert(Decimal::ZERO) += t.net_pnl_usd;
        }
    }

    let mut strategy_reports = Vec::with_capacity(per_strategy_overall.len());
    let strategy_names: Vec<String> = per_strategy_overall.keys().cloned().collect();

    for (strategy, overall_acc) in per_strategy_overall {
        let overall = overall_acc.finish(cfg.min_slice_trades);
        let mut slices = Vec::new();
        let mut positive_ev_slices = 0usize;
        let mut non_positive_ev_slices = 0usize;
        let mut insufficient_sample_slices = 0usize;

        if let Some(slice_map) = per_strategy_slices.remove(&strategy) {
            for ((dimension, slice_key), acc) in slice_map {
                let metrics = acc.finish(cfg.min_slice_trades);
                match metrics.ev_verdict {
                    EvVerdict::Positive => positive_ev_slices += 1,
                    EvVerdict::NonPositive => non_positive_ev_slices += 1,
                    EvVerdict::InsufficientSample => insufficient_sample_slices += 1,
                }
                slices.push(ConditionalSliceReport {
                    dimension,
                    slice_key,
                    metrics,
                });
            }
        }

        strategy_reports.push(StrategyAttribution {
            strategy,
            overall,
            positive_ev_slices,
            non_positive_ev_slices,
            insufficient_sample_slices,
            has_bleeding_slices: non_positive_ev_slices > 0,
            slices,
        });
    }

    let correlation =
        compute_correlation_matrix(&strategy_names, &bucket_returns, unverified_trades, cfg);

    Ok(StrategyAttributionReport {
        data_source,
        config: cfg.clone(),
        total_trades,
        verified_trades,
        unverified_trades,
        strategies: strategy_reports,
        correlation,
    })
}

fn compute_correlation_matrix(
    strategy_names: &[String],
    bucket_returns: &BTreeMap<String, BTreeMap<i64, Decimal>>,
    excluded_unverified_trades: u64,
    cfg: &AttributionConfig,
) -> CorrelationMatrix {
    let mut pairs = Vec::new();
    let mut pseudo_diversified_pairs = Vec::new();

    for i in 0..strategy_names.len() {
        for j in (i + 1)..strategy_names.len() {
            let a = &strategy_names[i];
            let b = &strategy_names[j];
            let map_a = bucket_returns.get(a);
            let map_b = bucket_returns.get(b);
            let buckets_a = map_a.map_or(0, BTreeMap::len);
            let buckets_b = map_b.map_or(0, BTreeMap::len);

            let mut aligned: Vec<(f64, f64)> = Vec::new();
            if let (Some(ma), Some(mb)) = (map_a, map_b) {
                for (bucket_id, pnl_a) in ma {
                    if let Some(pnl_b) = mb.get(bucket_id) {
                        let xa = pnl_a.to_f64().unwrap_or(0.0);
                        let xb = pnl_b.to_f64().unwrap_or(0.0);
                        aligned.push((xa, xb));
                    }
                }
            }

            let overlap_buckets = aligned.len();
            let (pearson_r, status, pseudo_diversified) =
                if overlap_buckets < cfg.min_overlap_buckets {
                    (None, CorrelationStatus::InsufficientOverlap, false)
                } else {
                    match pearson_correlation(&aligned) {
                        Some(r) => {
                            let is_pseudo = r > cfg.pseudo_diversified_threshold;
                            let status = if is_pseudo {
                                CorrelationStatus::PseudoDiversified
                            } else {
                                CorrelationStatus::Computed
                            };
                            (Some(r), status, is_pseudo)
                        }
                        None => (None, CorrelationStatus::ZeroVariance, false),
                    }
                };

            let pair = StrategyPairCorrelation {
                strategy_a: a.clone(),
                strategy_b: b.clone(),
                buckets_a,
                buckets_b,
                overlap_buckets,
                pearson_r,
                status,
                pseudo_diversified,
            };
            if pair.pseudo_diversified {
                pseudo_diversified_pairs.push(pair.clone());
            }
            pairs.push(pair);
        }
    }

    CorrelationMatrix {
        bucket_ms: cfg.bucket_ms,
        min_overlap_buckets: cfg.min_overlap_buckets,
        pseudo_diversified_threshold: cfg.pseudo_diversified_threshold,
        strategies: strategy_names.to_vec(),
        excluded_unverified_trades,
        pairs,
        pseudo_diversified_pairs,
    }
}

/// Pearson correlation coefficient over `pairs`. Returns `None` if fewer than 2
/// samples or if either series has zero variance.
fn pearson_correlation(pairs: &[(f64, f64)]) -> Option<f64> {
    let n = pairs.len();
    if n < 2 {
        return None;
    }
    let nf = n as f64;
    let mean_x = pairs.iter().map(|(x, _)| *x).sum::<f64>() / nf;
    let mean_y = pairs.iter().map(|(_, y)| *y).sum::<f64>() / nf;

    let mut cov = 0.0;
    let mut var_x = 0.0;
    let mut var_y = 0.0;
    for &(x, y) in pairs {
        let dx = x - mean_x;
        let dy = y - mean_y;
        cov += dx * dy;
        var_x += dx * dx;
        var_y += dy * dy;
    }

    const EPS: f64 = 1e-18;
    if var_x <= EPS || var_y <= EPS {
        return None;
    }
    let denom = var_x.sqrt() * var_y.sqrt();
    if !denom.is_finite() || denom <= EPS {
        return None;
    }
    Some((cov / denom).clamp(-1.0, 1.0))
}

/// Human-readable Markdown report for operator review and audit trails.
pub fn render_markdown(report: &StrategyAttributionReport) -> String {
    let mut md = String::new();
    md.push_str("# Strategy Attribution & Return-Stream Correlation\n\n");
    md.push_str(&format!(
        "Trades: {} total ({} verified, {} unverified fallback) · bucket={}ms · min_slice={} · min_overlap={} · pseudo_diversified_r>{:.2}\n\n",
        report.total_trades,
        report.verified_trades,
        report.unverified_trades,
        report.config.bucket_ms,
        report.config.min_slice_trades,
        report.config.min_overlap_buckets,
        report.config.pseudo_diversified_threshold,
    ));

    md.push_str("## Strategy Summary\n\n");
    md.push_str("| strategy | verified / total | win rate | verified net PnL | unverified net PnL | verified EV/trade | verdict | bleeding slices |\n");
    md.push_str("|---|---|---|---|---|---|---|---|\n");
    for s in &report.strategies {
        let wr = s
            .overall
            .win_rate
            .map(|w| format!("{:.2}%", w * 100.0))
            .unwrap_or_else(|| "unknown".to_string());
        let ev = s
            .overall
            .verified_ev_per_trade_usd
            .map(|d| format!("{d:.4}"))
            .unwrap_or_else(|| "unknown".to_string());
        md.push_str(&format!(
            "| `{}` | {} / {} | {} | {} | {} | {} | {:?} | {} |\n",
            s.strategy,
            s.overall.verified_trades,
            s.overall.total_trades,
            wr,
            s.overall.verified_net_pnl_usd,
            s.overall.unverified_net_pnl_usd,
            ev,
            s.overall.ev_verdict,
            s.non_positive_ev_slices,
        ));
    }

    md.push_str("\n## Cross-Strategy Return Correlation\n\n");
    if report.correlation.pairs.is_empty() {
        md.push_str("Fewer than 2 strategies in sample — no pairwise correlations.\n");
    } else {
        md.push_str("| pair | overlap buckets | pearson r | status |\n");
        md.push_str("|---|---|---|---|\n");
        for p in &report.correlation.pairs {
            let r_str = p
                .pearson_r
                .map(|r| format!("{r:.4}"))
                .unwrap_or_else(|| "unknown".to_string());
            let status_str = match p.status {
                CorrelationStatus::PseudoDiversified => "pseudo_diversified",
                CorrelationStatus::Computed => "ok",
                CorrelationStatus::InsufficientOverlap => "insufficient_overlap (unknown)",
                CorrelationStatus::ZeroVariance => "zero_variance (unknown)",
            };
            md.push_str(&format!(
                "| `{}` × `{}` | {} | {} | {} |\n",
                p.strategy_a, p.strategy_b, p.overlap_buckets, r_str, status_str
            ));
        }
    }
    md
}

#[cfg(test)]
mod tests {
    use super::*;
    use blitzkrieg_market_api::default_account_id;
    use rust_decimal_macros::dec;

    #[allow(clippy::too_many_arguments)]
    fn sample_trade(
        id: &str,
        strategy: &str,
        asset: &str,
        direction: &str,
        entry_price: Decimal,
        net_pnl_usd: Decimal,
        exit_time: i64,
        source: &str,
    ) -> TradeRecord {
        let fees = dec!(0.05);
        TradeRecord {
            id: id.into(),
            strategy: strategy.into(),
            asset: asset.into(),
            direction: direction.into(),
            token_id: format!("tok-{id}"),
            condition_id: format!("cond-{id}"),
            account_id: default_account_id(),
            entry_price,
            exit_price: entry_price + dec!(0.05),
            shares: dec!(10),
            cost_usd: dec!(5),
            gross_pnl_usd: net_pnl_usd + fees,
            entry_fee_pct: Decimal::ZERO,
            exit_fee_pct: dec!(1),
            fees_usd: fees,
            net_pnl_usd,
            net_pnl_pct: net_pnl_usd * dec!(20),
            hold_time_sec: 120,
            entry_time: exit_time - 120_000,
            exit_time,
            exit_reason: "take_profit".into(),
            was_maker_entry: true,
            was_maker_exit: false,
            market_price_at_entry: entry_price,
            market_price_at_exit: entry_price + dec!(0.05),
            high_pnl_pct: dec!(10),
            low_pnl_pct: dec!(-2),
            venue: "polymarket".into(),
            source: source.into(),
            original_fallback_price: None,
            price_source: String::new(),
            fallback_dust_shares: None,
        }
    }

    #[test]
    fn conditional_slices_surface_bleeding_slice_and_preserve_unverified_subset() {
        let mut trades = Vec::new();
        let base_t = 1_700_000_000_000i64;
        // 4 verified BTC wins (+2 each = +8)
        for i in 0..4 {
            trades.push(sample_trade(
                &format!("btc-{i}"),
                "alpha",
                "BTC",
                "up",
                dec!(0.40),
                dec!(2.0),
                base_t + i * 60_000,
                "venue",
            ));
        }
        // 4 verified ETH losses (-1 each = -4)
        for i in 0..4 {
            trades.push(sample_trade(
                &format!("eth-{i}"),
                "alpha",
                "ETH",
                "down",
                dec!(0.60),
                dec!(-1.0),
                base_t + (10 + i) * 60_000,
                "venue",
            ));
        }
        // 1 flat verified SOL trade (must not enter win-rate denominator)
        trades.push(sample_trade(
            "sol-flat",
            "alpha",
            "SOL",
            "up",
            dec!(0.80),
            Decimal::ZERO,
            base_t + 20 * 60_000,
            "venue",
        ));
        // 2 unverified fallback BTC trades (+5 each = +10) — preserved in total_net_pnl_usd,
        // tracked separately in unverified_net_pnl_usd, excluded from verified_trades.
        for i in 0..2 {
            trades.push(sample_trade(
                &format!("fb-{i}"),
                "alpha",
                "BTC",
                "up",
                dec!(0.40),
                dec!(5.0),
                base_t + (30 + i) * 60_000,
                "fallback",
            ));
        }

        let cfg = AttributionConfig {
            min_slice_trades: 4,
            ..AttributionConfig::default()
        };
        let report = analyze_trades(&trades, &cfg).unwrap();
        assert_eq!(report.total_trades, 11);
        assert_eq!(report.verified_trades, 9);
        assert_eq!(report.unverified_trades, 2);

        let alpha = &report.strategies[0];
        assert_eq!(alpha.strategy, "alpha");
        // Invariant: total == verified + unverified
        assert_eq!(alpha.overall.total_net_pnl_usd, dec!(14.0));
        assert_eq!(alpha.overall.verified_net_pnl_usd, dec!(4.0));
        assert_eq!(alpha.overall.unverified_net_pnl_usd, dec!(10.0));
        assert_eq!(
            alpha.overall.total_net_pnl_usd,
            alpha.overall.verified_net_pnl_usd + alpha.overall.unverified_net_pnl_usd
        );
        // Tally: 6 wins (4 BTC + 2 fallback), 4 losses, 1 flat => 6/10 = 0.6
        assert_eq!(alpha.overall.tally.wins, 6);
        assert_eq!(alpha.overall.tally.losses, 4);
        assert_eq!(alpha.overall.tally.flats, 1);
        assert_eq!(alpha.overall.win_rate, Some(0.6));
        assert_eq!(alpha.overall.ev_verdict, EvVerdict::Positive);
        assert!(alpha.has_bleeding_slices);

        // BTC slice: 4 verified (+8) + 2 unverified (+10) -> Positive
        let btc_slice = alpha
            .slices
            .iter()
            .find(|s| s.dimension == SliceDimension::Asset && s.slice_key == "BTC")
            .unwrap();
        assert_eq!(btc_slice.metrics.verified_trades, 4);
        assert_eq!(btc_slice.metrics.unverified_trades, 2);
        assert_eq!(btc_slice.metrics.verified_net_pnl_usd, dec!(8.0));
        assert_eq!(btc_slice.metrics.unverified_net_pnl_usd, dec!(10.0));
        assert_eq!(btc_slice.metrics.ev_verdict, EvVerdict::Positive);

        // ETH slice: 4 verified (-4) -> NonPositive (bleeding slice!)
        let eth_slice = alpha
            .slices
            .iter()
            .find(|s| s.dimension == SliceDimension::Asset && s.slice_key == "ETH")
            .unwrap();
        assert_eq!(eth_slice.metrics.verified_trades, 4);
        assert_eq!(eth_slice.metrics.verified_net_pnl_usd, dec!(-4.0));
        assert_eq!(eth_slice.metrics.ev_verdict, EvVerdict::NonPositive);

        // SOL slice: 1 verified flat -> InsufficientSample, win_rate = None
        let sol_slice = alpha
            .slices
            .iter()
            .find(|s| s.dimension == SliceDimension::Asset && s.slice_key == "SOL")
            .unwrap();
        assert_eq!(sol_slice.metrics.ev_verdict, EvVerdict::InsufficientSample);
        assert_eq!(sol_slice.metrics.win_rate, None);
    }

    #[test]
    fn correlation_flags_pseudo_diversified_above_0_7_and_marks_disjoint_as_unknown() {
        let bucket = 3_600_000i64;
        let base = 1_700_000_000_000i64;
        // 6 aligned hourly buckets
        let series_a = [dec!(1), dec!(-2), dec!(3), dec!(-1), dec!(4), dec!(2)];
        // series_b moves almost identically to series_a (r > 0.99 -> pseudo_diversified)
        let series_b = [dec!(2), dec!(-4), dec!(6), dec!(-2), dec!(8), dec!(4)];
        // series_c moves opposite to series_a (r = -1.0 -> not pseudo_diversified)
        let series_c = [dec!(-1), dec!(2), dec!(-3), dec!(1), dec!(-4), dec!(-2)];
        // series_d is constant across overlapping buckets -> ZeroVariance
        let series_d = [dec!(1), dec!(1), dec!(1), dec!(1), dec!(1), dec!(1)];

        let mut trades = Vec::new();
        for (idx, (((&a, &b), &c), &d)) in series_a
            .iter()
            .zip(series_b.iter())
            .zip(series_c.iter())
            .zip(series_d.iter())
            .enumerate()
        {
            let ts = base + (idx as i64) * bucket + 1_000;
            trades.push(sample_trade(
                &format!("a-{idx}"),
                "strat_a",
                "BTC",
                "up",
                dec!(0.50),
                a,
                ts,
                "venue",
            ));
            trades.push(sample_trade(
                &format!("b-{idx}"),
                "strat_b",
                "ETH",
                "up",
                dec!(0.50),
                b,
                ts,
                "venue",
            ));
            trades.push(sample_trade(
                &format!("c-{idx}"),
                "strat_c",
                "SOL",
                "down",
                dec!(0.50),
                c,
                ts,
                "venue",
            ));
            trades.push(sample_trade(
                &format!("d-{idx}"),
                "strat_d",
                "BTC",
                "up",
                dec!(0.50),
                d,
                ts,
                "venue",
            ));
        }

        // strat_e trades in completely disjoint buckets -> InsufficientOverlap (never fake 0.0)
        for idx in 0..6 {
            let ts = base + (100 + idx as i64) * bucket + 1_000;
            trades.push(sample_trade(
                &format!("e-{idx}"),
                "strat_e",
                "BTC",
                "up",
                dec!(0.50),
                dec!(1),
                ts,
                "venue",
            ));
        }

        let cfg = AttributionConfig::default();
        let report = analyze_trades(&trades, &cfg).unwrap();

        let find_pair = |x: &str, y: &str| {
            report
                .correlation
                .pairs
                .iter()
                .find(|p| p.strategy_a == x && p.strategy_b == y)
                .expect("pair must exist")
        };

        let ab = find_pair("strat_a", "strat_b");
        assert_eq!(ab.status, CorrelationStatus::PseudoDiversified);
        assert!(ab.pseudo_diversified);
        assert!(ab.pearson_r.unwrap() > 0.999);

        let ac = find_pair("strat_a", "strat_c");
        assert_eq!(ac.status, CorrelationStatus::Computed);
        assert!(!ac.pseudo_diversified);
        assert!(ac.pearson_r.unwrap() < -0.999);

        let ad = find_pair("strat_a", "strat_d");
        assert_eq!(ad.status, CorrelationStatus::ZeroVariance);
        assert_eq!(ad.pearson_r, None);
        assert!(!ad.pseudo_diversified);

        let ae = find_pair("strat_a", "strat_e");
        assert_eq!(ae.status, CorrelationStatus::InsufficientOverlap);
        assert_eq!(ae.overlap_buckets, 0);
        assert_eq!(ae.pearson_r, None);
        assert!(!ae.pseudo_diversified);

        assert_eq!(report.correlation.pseudo_diversified_pairs.len(), 1);
        assert_eq!(
            report.correlation.pseudo_diversified_pairs[0].strategy_a,
            "strat_a"
        );
        assert_eq!(
            report.correlation.pseudo_diversified_pairs[0].strategy_b,
            "strat_b"
        );

        let md = render_markdown(&report);
        assert!(md.contains("pseudo_diversified"));
        assert!(md.contains("insufficient_overlap (unknown)"));
        assert!(md.contains("zero_variance (unknown)"));
    }

    #[test]
    fn unverified_fallback_trades_are_excluded_from_correlation_and_ev_sample_threshold() {
        let bucket = 3_600_000i64;
        let base = 1_700_000_000_000i64;
        let mut trades = Vec::new();
        // 10 fallback trades for strat_a & strat_b in identical buckets:
        // must NOT trigger Positive EV verdict and must NOT produce a correlation.
        for idx in 0..10 {
            let ts = base + (idx as i64) * bucket + 500;
            let pnl = Decimal::from((idx as i64) + 1);
            trades.push(sample_trade(
                &format!("fa-{idx}"),
                "strat_a",
                "BTC",
                "up",
                dec!(0.50),
                pnl,
                ts,
                "fallback",
            ));
            trades.push(sample_trade(
                &format!("fb-{idx}"),
                "strat_b",
                "BTC",
                "up",
                dec!(0.50),
                pnl,
                ts,
                "fallback",
            ));
        }
        let cfg = AttributionConfig {
            min_slice_trades: 5,
            min_overlap_buckets: 5,
            ..AttributionConfig::default()
        };
        let report = analyze_trades(&trades, &cfg).unwrap();
        assert_eq!(report.verified_trades, 0);
        assert_eq!(report.unverified_trades, 20);
        assert_eq!(report.correlation.excluded_unverified_trades, 20);
        for s in &report.strategies {
            assert_eq!(s.overall.ev_verdict, EvVerdict::InsufficientSample);
            assert_eq!(s.overall.verified_ev_per_trade_usd, None);
            assert_eq!(s.overall.verified_net_pnl_usd, Decimal::ZERO);
            assert!(s.overall.unverified_net_pnl_usd > Decimal::ZERO);
        }
        assert_eq!(report.correlation.pairs.len(), 1);
        assert_eq!(
            report.correlation.pairs[0].status,
            CorrelationStatus::InsufficientOverlap
        );
        assert_eq!(report.correlation.pairs[0].pearson_r, None);
    }

    #[test]
    fn invalid_config_is_rejected_not_silently_defaulted() {
        let bad_bucket = AttributionConfig {
            bucket_ms: 0,
            ..AttributionConfig::default()
        };
        assert!(analyze_trades(&[], &bad_bucket).is_err());

        let bad_overlap = AttributionConfig {
            min_overlap_buckets: 1,
            ..AttributionConfig::default()
        };
        assert!(analyze_trades(&[], &bad_overlap).is_err());

        let bad_threshold = AttributionConfig {
            pseudo_diversified_threshold: 1.5,
            ..AttributionConfig::default()
        };
        assert!(analyze_trades(&[], &bad_threshold).is_err());
    }
}
