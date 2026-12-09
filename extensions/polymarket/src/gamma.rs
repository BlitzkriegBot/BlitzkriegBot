//! Gamma market parsing — the Polymarket-specific half of the old core scanner.
//!
//! Round *timing* math (slot, `round_state`, `can_trade`, clock offset) stays in
//! the core's `scanner.rs` because it is venue-agnostic; only slug construction
//! and Gamma JSON parsing live here.

use blitzkrieg_bk_contract::MarketResolution;
use chrono::{DateTime, Datelike, Timelike};
use rust_decimal::Decimal;
use std::collections::HashMap;
use std::str::FromStr;
use std::sync::{OnceLock, RwLock};

/// A resolved market's payouts sum to exactly 1 — the collateral is fully
/// accounted for between the outcomes. The tolerance leaves room for the last
/// prints of a half-cent while rejecting a payout vector that still describes a
/// market in doubt.
const RESOLUTION_SUM_TOLERANCE: Decimal = rust_decimal_macros::dec!(0.01);
/// A payout this close to 0 (or 1) is decisive on its own.
const DECISIVE_LOW: Decimal = rust_decimal_macros::dec!(0.01);
const DECISIVE_HIGH: Decimal = rust_decimal_macros::dec!(0.99);

/// UI / declaration label for a round family (5m/15m/1h/4h/daily).
/// The daily *slug token* is `1d`, not this string — see [`slug_epoch_daily`].
/// 5m/15m/1h/4h slug tokens match these labels.
pub fn duration_label(round_duration_sec: i64) -> Option<&'static str> {
    match round_duration_sec {
        300 => Some("5m"),
        900 => Some("15m"),
        3600 => Some("1h"),
        14400 => Some("4h"),
        86400 => Some("daily"),
        _ => None,
    }
}

/// Gamma slug for a round. `now_sec` must already include any clock offset
/// applied by the caller.
///
/// Live naming on the venue (verified against Gamma on 2026-11-21):
/// - **epoch family** (5m/15m/1h/4h): `{asset}-updown-{5m|15m|1h|4h}-{slotStart}`
///   where `slotStart` is the Unix timestamp of the UTC-aligned slot that
///   contains `now_sec`. 1h used to be an ET wall-clock name
///   (`bitcoin-up-or-down-october-23-2026-7am-et`); it now uses the same
///   epoch form as 5m/15m, e.g. `btc-updown-1h-1795230000`. NY's offset is
///   always a whole number of hours, so a UTC-hour slot is also an ET-hour
///   slot. Handled by [`slug_epoch`].
/// - **daily epoch** (`86400`): `{asset}-updown-1d-{etNoonStart}`. The
///   window is America/New_York noon-to-noon; the slug names the window
///   START, not UTC midnight. The slug token is `1d`, not the UI label
///   `"daily"` from [`duration_label`]. Handled by [`slug_epoch_daily`].
///
/// [`slug_et_hour`] / [`slug_et_daily`] keep the retired ET wall-clock
/// spellings for tests and historical fixtures; `slug_for` no longer
/// routes to them.
pub fn slug_for(asset: &str, round_duration_sec: i64, now_sec: i64) -> Option<String> {
    match round_duration_sec {
        86400 => slug_epoch_daily(asset, now_sec),
        _ => slug_epoch(asset, round_duration_sec, now_sec),
    }
}

/// Epoch-family slug (5m/15m/1h/4h), e.g. `btc-updown-1h-1795230000`.
/// The duration token is [`duration_label`] (`5m`/`15m`/`1h`/`4h`).
fn slug_epoch(asset: &str, round_duration_sec: i64, now_sec: i64) -> Option<String> {
    let label = duration_label(round_duration_sec)?;
    if round_duration_sec == 86400 {
        // Daily uses the `1d` token and an ET-noon anchor, not a 86400 UTC
        // modulus and not the UI label "daily".
        return None;
    }
    let slot_start = (now_sec / round_duration_sec) * round_duration_sec;
    Some(format!(
        "{}-updown-{}-{}",
        asset.to_lowercase(),
        label,
        slot_start
    ))
}

/// Daily epoch slug, e.g. `btc-updown-1d-1795194000`.
///
/// Anchor (pinned to live Gamma on 2026-11-21, and to several neighbouring
/// days): the most recent America/New_York *noon* that is `<= now_sec`.
/// `btc-updown-1d-1795194000` is "Bitcoin Up or Down on November 21?",
/// endDate 2026-11-21T17:00:00Z (12:00 EST). UTC midnight, ET midnight,
/// and UTC noon for the same calendar day all miss. A fixed UTC-5 offset
/// would coincide while EST lasts, then break at the next DST start;
/// the noon is taken from tzdata (chrono-tz), never from a written table.
/// Noon itself is never the NY DST fold or gap (those are at 02:00).
pub fn slug_epoch_daily(asset: &str, now_sec: i64) -> Option<String> {
    let start = blitzkrieg_bk_contract::et_noon_start_sec(now_sec)?;
    Some(format!("{}-updown-1d-{}", asset.to_lowercase(), start))
}

/// Ticker → the full asset name the ET-named slugs spell out. Verified live
/// against Gamma on 2026-10-23: `ethereum-up-or-down-october-23-2026-7am-et`,
/// `solana-up-or-down-october-23-2026-7am-et`, `xrp-up-or-down-october-23-2026-7am-et`
/// all HIT while BTC/ETH/SOL spell the coin name and XRP keeps its ticker
/// (DOGE is live on the venue too but is not a configured asset here). An
/// unknown ticker yields no slug rather than a guessed one.
fn et_asset_name(asset: &str) -> Option<&'static str> {
    match asset.to_ascii_uppercase().as_str() {
        "BTC" => Some("bitcoin"),
        "ETH" => Some("ethereum"),
        "SOL" => Some("solana"),
        "XRP" => Some("xrp"),
        _ => None,
    }
}

const MONTH_NAMES: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

/// Anchor rule for the 1h family, reverse-engineered from live Gamma data
/// (2026-10-23) and pinned by tests: the slug names the **ET clock hour
/// containing `now_sec`**, and the market's `endDate` is that hour's END as an
/// ET wall-clock boundary (`:00:00Z`) — live sample
/// `bitcoin-up-or-down-october-23-2026-7am-et` carries endDate
/// 2026-10-23T12:00:00Z (07:00 ET, EDT=UTC-4). The anchor is therefore derived
/// by converting to ET local time and NOT by an epoch modulus (which would
/// drift across DST). With `now_sec` anywhere inside 06:00–06:59 ET the market
/// is `bitcoin-up-or-down-october-23-2026-6am-et`.
///
/// The venue pre-lists hours ahead (at 07:28 ET the 8am..12pm ET markets were
/// already `active=true`), so the CURRENT hour's slug is what this returns —
/// discovery's `endDate <= now` expiry filter then drops past hours, and the
/// pre-listed future hours are simply not queried by this family's slug.
///
/// Hour is spelled on a 12-hour clock with no leading zero: 0 → 12am,
/// 12 → 12pm, 13 → 1pm (live samples `...-12am-et` endDate 05:00:00Z,
/// `...-12pm-et` endDate 17:00:00Z, `...-1pm-et` endDate 18:00:00Z). Date
/// segments carry the full year and unpadded single-digit days (live:
/// `october-3-2026-7am-et` HIT).
pub fn slug_et_hour(asset: &str, now_sec: i64) -> Option<String> {
    let name = et_asset_name(asset)?;
    let et = DateTime::from_timestamp(now_sec, 0)?.with_timezone(&chrono_tz::America::New_York);
    let hour12 = match et.hour() % 12 {
        0 => 12,
        h => h,
    };
    let meridiem = if et.hour() < 12 { "am" } else { "pm" };
    Some(format!(
        "{}-up-or-down-{}-{}-{}-{}{}-et",
        name,
        MONTH_NAMES[et.month0() as usize],
        et.day(),
        et.year(),
        // chrono's %l is space-padded; the venue spells 6am, not " 6am".
        hour12,
        meridiem,
    ))
}

/// Anchor rule for the daily family, reverse-engineered from live Gamma data
/// (2026-10-23) and pinned by tests: the slug names the **ET noon-to-noon
/// window that is currently trading**. The market resolves by comparing Binance
/// BTC/USDT's ET-noon close yesterday against ET-noon close today, so the
/// round rolls over at ET NOON, not ET midnight: a timestamp before 12:00 ET
/// belongs to that ET date's market, a timestamp from 12:00 ET on belongs to
/// the NEXT ET date's market. Live anchors (2026-10-23): at 07:28 ET the open
/// round is `bitcoin-up-or-down-on-october-23-2026` (endDate 2026-10-23T16:00:00Z
/// = noon EDT), and at 12:30 ET the next round
/// `bitcoin-up-or-down-on-october-24-2026` was already `active=true` with
/// endDate 2026-10-24T16:00:00Z — while `on-october-23` stayed open until its
/// noon end. A UTC date interpretation is wrong twice over: from 00:00–04:59
/// UTC (evening ET) the UTC date is already the next day, and from 16:00 UTC
/// (noon ET) the UTC date stays behind until 20:00 UTC.
pub fn slug_et_daily(asset: &str, now_sec: i64) -> Option<String> {
    let name = et_asset_name(asset)?;
    let et = DateTime::from_timestamp(now_sec, 0)?.with_timezone(&chrono_tz::America::New_York);
    // Roll the CALENDAR date, not the wall clock: +1 day on the naive date is
    // pure calendar arithmetic, immune to the DST gap/overlap entirely
    // (2026-11-01 is the fall-back day). Before noon ET the current ET date
    // trades; from noon ET on, tomorrow's (already pre-listed) market is live.
    let mut day = et.date_naive();
    if et.hour() >= 12 {
        day += chrono::Duration::days(1);
    }
    Some(format!(
        "{}-up-or-down-on-{}-{}-{}",
        name,
        MONTH_NAMES[day.month0() as usize],
        day.day(),
        day.year(),
    ))
}

/// The raw Gamma fields a resolution verdict needs. Passed by value rather than
/// as a live SDK market so the rule below is pure and testable without a network.
pub struct GammaResolutionInput<'a> {
    pub condition_id: &'a str,
    pub closed: bool,
    /// `umaResolutionStatus` as Gamma reports it: `resolved` once the oracle's
    /// answer is final, something else (or nothing) while it is not.
    pub uma_resolution_status: Option<&'a str>,
    /// Per-outcome redemption prices, in the market's own outcome order.
    pub outcome_prices: &'a [Decimal],
    /// The market's outcome tokens, in the same order as `outcome_prices`.
    pub clob_token_ids: &'a [String],
    pub neg_risk: bool,
    pub end_ms: i64,
}

/// Decide whether Gamma says this market has resolved, and what each of its
/// tokens is then worth per share.
///
/// `None` means "not resolved yet" — still trading, or closed without a final
/// payout vector. That is a normal answer the core keeps polling for, never an
/// error: settling on a guess would book cash the venue has not decided to pay.
///
/// The rule is deliberately conservative:
/// 1. `closed` — Polymarket stops a market when it resolves;
/// 2. one payout per outcome token (a vector that does not line up with the
///    market's tokens cannot be mapped to positions at all);
/// 3. the payouts sum to 1 (within [`RESOLUTION_SUM_TOLERANCE`]), i.e. the
///    collateral is fully accounted for between the outcomes;
/// 4. the answer is FINAL: either UMA says `resolved` — which also covers an
///    invalid resolution, paying 0.5 to every outcome, money that must still be
///    redeemed — or, when Gamma sends no status at all, the prices are decisive
///    (every payout within [`DECISIVE_LOW`] of 0 or 1).
pub fn resolution_from_market(input: &GammaResolutionInput<'_>) -> Option<MarketResolution> {
    if !input.closed {
        return None;
    }
    if input.clob_token_ids.is_empty() || input.clob_token_ids.len() != input.outcome_prices.len() {
        return None;
    }
    let sum = input
        .outcome_prices
        .iter()
        .fold(Decimal::ZERO, |acc, p| acc + *p);
    if (sum - Decimal::ONE).abs() > RESOLUTION_SUM_TOLERANCE {
        return None;
    }
    let status = input
        .uma_resolution_status
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let decisive = input
        .outcome_prices
        .iter()
        .all(|p| *p <= DECISIVE_LOW || *p >= DECISIVE_HIGH);
    if status != "resolved" && !(status.is_empty() && decisive) {
        return None;
    }
    Some(MarketResolution {
        condition_id: input.condition_id.to_string(),
        resolved: true,
        payouts: input
            .clob_token_ids
            .iter()
            .cloned()
            .zip(input.outcome_prices.iter().copied())
            .collect(),
        neg_risk: input.neg_risk,
        source: "gamma".to_string(),
    })
}

/// Holding system declared by Polymarket Gamma for a market.
///
/// Order signing MUST follow the market's explicit holding system (`version`),
/// never inferred solely from the presence of `positionIds`:
/// - `CtfToken`: legacy CTF / token markets -> `exchange_v2`, EIP-712 domain version `"2"`.
/// - `V2Position`: Protocol V2 position markets -> `exchange_v3`, EIP-712 domain version `"3"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PositionSystem {
    CtfToken,
    V2Position,
}

impl PositionSystem {
    /// Classify strictly from Gamma's explicit `version` field.
    /// Only `"v2"` (case-insensitive) selects V2 Position / Exchange V3.
    pub fn from_gamma_version(version: Option<&str>) -> Self {
        match version.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("v2") => Self::V2Position,
            _ => Self::CtfToken,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::CtfToken => "ctf_token(v2)",
            Self::V2Position => "v2_position(v3)",
        }
    }
}

const POSITION_SYSTEM_CACHE_MAX: usize = 4096;
static POSITION_SYSTEMS: OnceLock<RwLock<HashMap<String, PositionSystem>>> = OnceLock::new();

fn position_system_cache() -> &'static RwLock<HashMap<String, PositionSystem>> {
    POSITION_SYSTEMS.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Record the holding system for a discovered token/position ID.
pub fn register_position_system(token_id: &str, system: PositionSystem) {
    let key = token_id.trim();
    if key.is_empty() {
        return;
    }
    if let Ok(mut map) = position_system_cache().write() {
        if map.len() >= POSITION_SYSTEM_CACHE_MAX && !map.contains_key(key) {
            map.clear();
        }
        map.insert(key.to_string(), system);
    }
}

/// Look up the cached holding system for a token/position ID.
pub fn lookup_position_system(token_id: &str) -> Option<PositionSystem> {
    position_system_cache()
        .read()
        .ok()
        .and_then(|map| map.get(token_id.trim()).copied())
}

/// Parse a Gamma field that may arrive either as a JSON array of strings
/// (e.g. `["123", "456"]`) or as a JSON-encoded string (e.g. `"[\"123\", \"456\"]"`).
fn parse_string_list(v: Option<&serde_json::Value>) -> Vec<String> {
    let Some(v) = v else {
        return Vec::new();
    };
    match v {
        serde_json::Value::Array(arr) => arr
            .iter()
            .filter_map(|item| match item {
                serde_json::Value::String(s) => Some(s.clone()),
                serde_json::Value::Number(n) => Some(n.to_string()),
                _ => None,
            })
            .collect(),
        serde_json::Value::String(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Vec::new();
            }
            match serde_json::from_str::<Vec<serde_json::Value>>(trimmed) {
                Ok(arr) => arr
                    .into_iter()
                    .filter_map(|item| match item {
                        serde_json::Value::String(s) => Some(s),
                        serde_json::Value::Number(n) => Some(n.to_string()),
                        _ => None,
                    })
                    .collect(),
                Err(_) => Vec::new(),
            }
        }
        _ => Vec::new(),
    }
}

/// Raw Gamma `/markets` row supporting both Protocol V1 (`clobTokenIds`) and
/// Protocol V2 (`version: "v2"`, `positionIds`, `resolutionStatus`).
#[derive(Debug, Clone)]
pub struct GammaMarketRecord {
    pub condition_id: Option<String>,
    pub question_id: Option<String>,
    pub question: Option<String>,
    pub version: Option<String>,
    pub closed: Option<bool>,
    pub active: Option<bool>,
    pub neg_risk: Option<bool>,
    pub end_date: Option<String>,
    pub outcomes: Vec<String>,
    pub outcome_prices: Vec<String>,
    pub clob_token_ids: Vec<String>,
    pub position_ids: Vec<String>,
    pub uma_resolution_status: Option<String>,
    pub resolution_status: Option<String>,
}

impl GammaMarketRecord {
    pub fn from_value(v: &serde_json::Value) -> Self {
        let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(ToString::to_string);
        let b = |k: &str| v.get(k).and_then(|x| x.as_bool());
        Self {
            condition_id: s("conditionId"),
            question_id: s("questionId"),
            question: s("question"),
            version: s("version"),
            closed: b("closed"),
            active: b("active"),
            neg_risk: b("negRisk"),
            end_date: s("endDate"),
            outcomes: parse_string_list(v.get("outcomes")),
            outcome_prices: parse_string_list(v.get("outcomePrices")),
            clob_token_ids: parse_string_list(v.get("clobTokenIds")),
            position_ids: parse_string_list(v.get("positionIds")),
            uma_resolution_status: s("umaResolutionStatus"),
            resolution_status: s("resolutionStatus"),
        }
    }

    /// Explicit holding system from Gamma's `version` field.
    pub fn position_system(&self) -> PositionSystem {
        PositionSystem::from_gamma_version(self.version.as_deref())
    }

    /// Trading outcome IDs selected strictly by the market's holding system:
    /// `positionIds` for V2 markets, `clobTokenIds` for legacy CTF markets.
    pub fn trading_ids(&self) -> &[String] {
        match self.position_system() {
            PositionSystem::V2Position if !self.position_ids.is_empty() => &self.position_ids,
            _ => &self.clob_token_ids,
        }
    }

    pub fn parsed_outcome_prices(&self) -> Vec<Decimal> {
        self.outcome_prices
            .iter()
            .filter_map(|s| Decimal::from_str(s.trim()).ok())
            .collect()
    }

    /// Effective final-resolution status across both Protocol V2
    /// (`resolutionStatus`) and legacy UMA (`umaResolutionStatus`).
    pub fn effective_resolution_status(&self) -> Option<&str> {
        if self.position_system() == PositionSystem::V2Position
            && let Some(s) = self
                .resolution_status
                .as_deref()
                .filter(|s| !s.trim().is_empty())
        {
            return Some(s);
        }
        self.uma_resolution_status
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                self.resolution_status
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
            })
    }

    pub fn end_ms(&self) -> i64 {
        self.end_date
            .as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.timestamp_millis())
            .unwrap_or(0)
    }
}

/// Build a shared reqwest client configured with the extension's proxy settings.
/// Forces HTTP/1.1 (`http1_only`) so concurrent per-asset Gamma queries do not
/// share a single HTTP/2 stream that suffers head-of-line blocking or silent
/// NAT half-open stalls on high-latency VPS links.
pub fn build_gamma_http() -> anyhow::Result<reqwest::Client> {
    crate::proxy::apply_reqwest(
        reqwest::Client::builder()
            .http1_only()
            .connect_timeout(std::time::Duration::from_secs(5))
            .timeout(std::time::Duration::from_secs(10))
            .pool_idle_timeout(std::time::Duration::from_secs(15))
            .tcp_keepalive(std::time::Duration::from_secs(15)),
    )
    .map_err(|e| anyhow::anyhow!("gamma http client: {e}"))?
    .build()
    .map_err(|e| anyhow::anyhow!("gamma http client: {e}"))
}

async fn fetch_gamma_markets_query(
    http: &reqwest::Client,
    base_url: &str,
    query_key: &str,
    query_val: &str,
) -> anyhow::Result<Vec<GammaMarketRecord>> {
    let url = format!("{}/markets", base_url.trim_end_matches('/'));
    let resp = http
        .get(&url)
        .query(&[(query_key, query_val)])
        .send()
        .await?;
    if !resp.status().is_success() {
        anyhow::bail!(
            "gamma {url}?{query_key}={query_val} returned {}",
            resp.status()
        );
    }
    let rows: Vec<serde_json::Value> = resp.json().await?;
    Ok(rows.iter().map(GammaMarketRecord::from_value).collect())
}

pub async fn fetch_gamma_markets_by_slug(
    http: &reqwest::Client,
    base_url: &str,
    slug: &str,
) -> anyhow::Result<Vec<GammaMarketRecord>> {
    fetch_gamma_markets_query(http, base_url, "slug", slug).await
}

pub async fn fetch_gamma_markets_by_condition(
    http: &reqwest::Client,
    base_url: &str,
    condition_id: &str,
) -> anyhow::Result<Vec<GammaMarketRecord>> {
    fetch_gamma_markets_query(http, base_url, "condition_ids", condition_id).await
}

/// On-demand fallback when `sdk_place` encounters a token/position ID not yet
/// present in the discovery cache (e.g. closing a restored position right after
/// restart). Queries Gamma by `position_ids` then `clob_token_ids` and caches
/// the resolved holding system.
pub async fn resolve_position_system_on_demand(
    http: &reqwest::Client,
    base_url: &str,
    token_id: &str,
) -> Option<PositionSystem> {
    for key in ["position_ids", "clob_token_ids"] {
        if let Ok(rows) = fetch_gamma_markets_query(http, base_url, key, token_id).await {
            for row in rows {
                let system = row.position_system();
                if row.trading_ids().iter().any(|id| id == token_id)
                    || row.position_ids.iter().any(|id| id == token_id)
                    || row.clob_token_ids.iter().any(|id| id == token_id)
                {
                    register_position_system(token_id, system);
                    return Some(system);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn tokens(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    fn input<'a>(
        closed: bool,
        status: Option<&'a str>,
        prices: &'a [Decimal],
        ids: &'a [String],
    ) -> GammaResolutionInput<'a> {
        GammaResolutionInput {
            condition_id: "0xcond",
            closed,
            uma_resolution_status: status,
            outcome_prices: prices,
            clob_token_ids: ids,
            neg_risk: false,
            end_ms: 1_770_935_700_000,
        }
    }

    #[test]
    fn a_resolved_market_pays_its_winning_token_one() {
        let ids = tokens(&["111", "222"]);
        let prices = [dec!(1), dec!(0)];
        let r = resolution_from_market(&input(true, Some("resolved"), &prices, &ids)).unwrap();
        assert_eq!(r.condition_id, "0xcond");
        assert!(r.resolved);
        assert_eq!(r.source, "gamma");
        assert_eq!(r.payouts[0], ("111".to_string(), dec!(1)));
        assert_eq!(r.payouts[1], ("222".to_string(), dec!(0)));
        assert_eq!(r.payout_per_share("222"), Some(Decimal::ZERO));
        assert_eq!(r.payout_per_share("nope"), None);
        assert_eq!(r.winning_token().map(String::as_str), Some("111"));
    }

    #[test]
    fn v2_market_selects_position_ids_and_v2_position_system() {
        let raw = r#"{
            "conditionId": "0xabc",
            "version": "v2",
            "closed": false,
            "active": true,
            "outcomes": ["Up", "Down"],
            "outcomePrices": ["0.65", "0.35"],
            "clobTokenIds": "[\"100\", \"200\"]",
            "positionIds": ["9001", "9002"],
            "resolutionStatus": "resolved"
        }"#;
        let val: serde_json::Value = serde_json::from_str(raw).unwrap();
        let rec = GammaMarketRecord::from_value(&val);
        assert_eq!(rec.position_system(), PositionSystem::V2Position);
        assert_eq!(rec.trading_ids(), &["9001".to_string(), "9002".to_string()]);
        assert_eq!(rec.effective_resolution_status(), Some("resolved"));
    }

    #[test]
    fn v1_market_does_not_infer_v2_from_position_ids_alone() {
        let raw = r#"{
            "conditionId": "0xdef",
            "version": "v1",
            "closed": false,
            "active": true,
            "outcomes": "[\"Up\", \"Down\"]",
            "outcomePrices": "[\"0.50\", \"0.50\"]",
            "clobTokenIds": "[\"100\", \"200\"]",
            "positionIds": ["9001", "9002"]
        }"#;
        let val: serde_json::Value = serde_json::from_str(raw).unwrap();
        let rec = GammaMarketRecord::from_value(&val);
        assert_eq!(rec.position_system(), PositionSystem::CtfToken);
        assert_eq!(rec.trading_ids(), &["100".to_string(), "200".to_string()]);
    }

    #[test]
    fn position_system_cache_roundtrip() {
        let id = "777888999000111";
        register_position_system(id, PositionSystem::V2Position);
        assert_eq!(lookup_position_system(id), Some(PositionSystem::V2Position));
        register_position_system(id, PositionSystem::CtfToken);
        assert_eq!(lookup_position_system(id), Some(PositionSystem::CtfToken));
    }

    /// An UMA INVALID resolution pays half a dollar to each outcome. That is
    /// still money in the wallet, so it must settle rather than be discarded.
    #[test]
    fn an_invalid_resolution_pays_half_to_every_outcome() {
        let ids = tokens(&["111", "222"]);
        let prices = [dec!(0.5), dec!(0.5)];
        let r = resolution_from_market(&input(true, Some("resolved"), &prices, &ids)).unwrap();
        assert_eq!(r.payout_per_share("111"), Some(dec!(0.5)));
        assert_eq!(r.payout_per_share("222"), Some(dec!(0.5)));
    }

    #[test]
    fn a_market_that_is_still_trading_is_not_a_resolution() {
        let ids = tokens(&["111", "222"]);
        let prices = [dec!(0.5), dec!(0.5)];
        assert!(resolution_from_market(&input(false, None, &prices, &ids)).is_none());
        let decisive = [dec!(1), dec!(0)];
        assert!(
            resolution_from_market(&input(false, Some("resolved"), &decisive, &ids)).is_none(),
            "closed is what stops a position from settling twice"
        );
    }

    #[test]
    fn a_resolution_still_under_challenge_keeps_polling() {
        let ids = tokens(&["111", "222"]);
        let prices = [dec!(1), dec!(0)];
        for status in ["proposed", "disputed", ""] {
            let status = if status.is_empty() {
                None
            } else {
                Some(status)
            };
            // No status at all falls back to the decisive-price rule, which the
            // prices here satisfy; an explicit non-final status does not.
            let got = resolution_from_market(&input(true, status, &prices, &ids));
            assert_eq!(got.is_some(), status.is_none(), "status {status:?}");
        }
        let ambiguous = [dec!(0.6), dec!(0.4)];
        assert!(
            resolution_from_market(&input(true, None, &ambiguous, &ids)).is_none(),
            "without a status, only a decisive price vector settles"
        );
    }

    #[test]
    fn a_payout_vector_that_does_not_sum_to_one_is_not_a_resolution() {
        let ids = tokens(&["111", "222"]);
        let prices = [dec!(0.9), dec!(0.9)];
        assert!(resolution_from_market(&input(true, Some("resolved"), &prices, &ids)).is_none());
    }

    #[test]
    fn a_payout_vector_that_does_not_match_the_tokens_is_ignored() {
        let ids = tokens(&["111", "222"]);
        let prices = [dec!(1), dec!(0), dec!(0)];
        assert!(resolution_from_market(&input(true, Some("resolved"), &prices, &ids)).is_none());
        let none: Vec<String> = Vec::new();
        let one = [dec!(1)];
        assert!(resolution_from_market(&input(true, Some("resolved"), &one, &none)).is_none());
    }

    #[test]
    fn slug_matches_expected_pattern() {
        let now = 1_770_935_712i64;
        let slug = slug_for("BTC", 300, now).unwrap();
        assert!(slug.starts_with("btc-updown-5m-"));
        let ts: i64 = slug.rsplit('-').next().unwrap().parse().unwrap();
        assert_eq!(ts % 300, 0);
    }

    // ── ET 命名族（1h/daily）────────────────────────────────────────────
    // 每条期望值都逐字取自 Gamma 真线（2026-10-23 抓取，GET
    // /markets?slug=<期望值> 命中，endDate 与注释一致；侦查全录在 PR 正文）。
    // 时间戳换算：now_sec 为 UTC epoch 秒，ET = UTC-4（EDT，10-23 当日）。

    /// 真线样本：2026-10-23 06:59:59 ET（UTC 10:59:59）轮内任意时刻 → 6am 轮
    /// `bitcoin-up-or-down-october-23-2026-6am-et`（endDate 2026-10-23T11:00:00Z，
    /// GET ?slug=...&closed=true 命中）；07:00:00 ET（UTC 11:00:00）整起翻到
    /// 7am 轮（closed=false 真线命中，endDate 2026-10-23T12:00:00Z）。
    /// 小时轮锚点贴 ET 墙钟，UTC 整点 11:00Z 即 ET 07:00 轮界。
    #[test]
    fn et_hour_slug_matches_live_samples_oct23() {
        // 2026-10-23T10:59:59Z = 06:59:59 EDT —— 6am 轮的最后一秒
        let six_am = 1_792_753_199i64;
        assert_eq!(
            slug_et_hour("BTC", six_am).as_deref(),
            Some("bitcoin-up-or-down-october-23-2026-6am-et")
        );
        // 2026-10-23T11:00:00Z = 07:00:00 EDT —— 翻到 7am 轮（真线当前轮）
        let seven_am = 1_792_753_200i64;
        assert_eq!(
            slug_et_hour("BTC", seven_am).as_deref(),
            Some("bitcoin-up-or-down-october-23-2026-7am-et")
        );
        assert_eq!(
            slug_et_hour("btc", seven_am).as_deref(),
            Some("bitcoin-up-or-down-october-23-2026-7am-et")
        );
    }

    /// 四资产 × 1h 的真线拼写（7am 轮，2026-10-23 抓取，全部 closed=false 命中，
    /// endDate 均为 2026-10-23T12:00:00Z）：BTC/ETH/SOL 用全名，XRP 保留 ticker。
    #[test]
    fn et_hour_slug_asset_names_match_live_samples() {
        let now = 1_792_754_891i64; // 2026-10-23T11:28:11Z = 07:28 EDT（抓取时刻）
        assert_eq!(
            slug_et_hour("ETH", now).as_deref(),
            Some("ethereum-up-or-down-october-23-2026-7am-et")
        );
        assert_eq!(
            slug_et_hour("SOL", now).as_deref(),
            Some("solana-up-or-down-october-23-2026-7am-et")
        );
        assert_eq!(
            slug_et_hour("XRP", now).as_deref(),
            Some("xrp-up-or-down-october-23-2026-7am-et")
        );
    }

    /// 12 小时制拼写钉死（全部 closed=true 真线命中，2026-10-22/23 样本）：
    /// 12am → endDate 05:00:00Z、1pm → 18:00:00Z、11pm → 次日 04:00:00Z、
    /// 12pm → 17:00:00Z。12 → "12"（不归 0），0 → "12am"。
    #[test]
    fn et_hour_slug_uses_12_hour_clock_from_live_samples() {
        // 2026-10-22T04:30:00Z = 00:30 EDT 属于 12am 轮（00:00–00:59 ET，endDate 05:00Z）
        let twelve_am = 1_792_643_400i64;
        assert_eq!(
            slug_et_hour("BTC", twelve_am).as_deref(),
            Some("bitcoin-up-or-down-october-22-2026-12am-et")
        );
        // 2026-10-22T17:30:00Z = 13:30 EDT → 1pm 轮（endDate 18:00Z）
        let one_pm = 1_792_690_200i64;
        assert_eq!(
            slug_et_hour("BTC", one_pm).as_deref(),
            Some("bitcoin-up-or-down-october-22-2026-1pm-et")
        );
        // 2026-10-23T03:30:00Z = 23:30 EDT（10-22）→ 11pm 轮，日期段是 ET 日 10-22
        //（endDate 2026-10-23T04:00:00Z）
        let eleven_pm = 1_792_726_200i64;
        assert_eq!(
            slug_et_hour("BTC", eleven_pm).as_deref(),
            Some("bitcoin-up-or-down-october-22-2026-11pm-et")
        );
        // 2026-10-23T16:30:00Z = 12:30 EDT → 12pm 轮（endDate 17:00Z）
        let twelve_pm = 1_792_773_000i64;
        assert_eq!(
            slug_et_hour("BTC", twelve_pm).as_deref(),
            Some("bitcoin-up-or-down-october-23-2026-12pm-et")
        );
    }

    /// 单数日期真线样本（closed=true 命中）：october-3、october-13 均不带前导零；
    /// 锚点沿用「ET 当前墙钟小时」规则（october-3-2026-7am-et endDate
    /// 2026-10-03T12:00:00Z、october-13-2026-7am-et endDate 2026-10-13T12:00:00Z）。
    #[test]
    fn et_hour_slug_single_digit_days_match_live_samples() {
        // 2026-10-03T11:30:00Z = 07:30 EDT → 7am 轮
        let oct3 = 1_791_027_000i64;
        assert_eq!(
            slug_et_hour("BTC", oct3).as_deref(),
            Some("bitcoin-up-or-down-october-3-2026-7am-et")
        );
        // 2026-10-13T11:30:00Z = 07:30 EDT → 7am 轮
        let oct13 = 1_791_891_000i64;
        assert_eq!(
            slug_et_hour("BTC", oct13).as_deref(),
            Some("bitcoin-up-or-down-october-13-2026-7am-et")
        );
    }

    /// 真线侦查发现场馆预挂未来数小时（07:28 ET 时 8am–12pm 已 active）：
    /// 本函数返回当前 ET 小时的 slug，过期轮靠 discovery 的 endDate<=now 过滤
    /// 淘汰，预挂轮不会被错误拼入（拼写只认当前墙钟小时）。
    #[test]
    fn et_hour_slug_returns_current_hour_not_pre_listed_future() {
        // 2026-10-23T11:28:11Z = 07:28 EDT：真线上 8am–12pm 已 active，但
        // 7am 轮才是当前轮。
        let now = 1_792_754_891i64;
        assert_eq!(
            slug_et_hour("BTC", now).as_deref(),
            Some("bitcoin-up-or-down-october-23-2026-7am-et")
        );
    }

    /// 真线样本（2026-10-23 抓取，closed=false 命中）：07:28 ET 时当日 daily 轮
    /// `bitcoin-up-or-down-on-october-23-2026`（endDate 2026-10-23T16:00:00Z，
    /// 即正午 EDT）。正午前 ET 时刻全部落到当日市场；四资产同拼写规则。
    #[test]
    fn et_daily_slug_matches_live_sample_oct23() {
        // 2026-10-23T11:28:11Z = 07:28 EDT（抓取时刻）
        assert_eq!(
            slug_et_daily("BTC", 1_792_754_891).as_deref(),
            Some("bitcoin-up-or-down-on-october-23-2026")
        );
        assert_eq!(
            slug_et_daily("ETH", 1_792_754_891).as_deref(),
            Some("ethereum-up-or-down-on-october-23-2026")
        );
        assert_eq!(
            slug_et_daily("SOL", 1_792_754_891).as_deref(),
            Some("solana-up-or-down-on-october-23-2026")
        );
        assert_eq!(
            slug_et_daily("XRP", 1_792_754_891).as_deref(),
            Some("xrp-up-or-down-on-october-23-2026")
        );
        // ET 午夜后（2026-10-23T04:30:00Z = 00:30 EDT）仍是 10-23 的轮。
        assert_eq!(
            slug_et_daily("BTC", 1_792_729_800).as_deref(),
            Some("bitcoin-up-or-down-on-october-23-2026")
        );
    }

    /// 锚点规则钉子（真线 2026-10-23：12:30 ET 时 on-october-24 已 active、
    /// endDate 2026-10-24T16:00:00Z；on-october-23 持续到 16:00Z 才关）：
    /// daily 轮在 ET 正午翻转——12:00 ET 起拼**明日**，不是 ET 日历日。
    #[test]
    fn et_daily_slug_rolls_at_et_noon() {
        // 2026-10-23T15:59:59Z = 11:59:59 EDT —— 正午前最后一秒，仍是 10-23 的轮
        assert_eq!(
            slug_et_daily("BTC", 1_792_771_199).as_deref(),
            Some("bitcoin-up-or-down-on-october-23-2026")
        );
        // 2026-10-23T16:00:00Z = 12:00 EDT 整 —— 翻到 10-24 的轮（真线已预挂
        // active，endDate 2026-10-24T16:00:00Z）
        assert_eq!(
            slug_et_daily("BTC", 1_792_771_200).as_deref(),
            Some("bitcoin-up-or-down-on-october-24-2026")
        );
        // 13:00 EDT（2026-10-23T17:00:00Z）—— 深入「明日」侧
        assert_eq!(
            slug_et_daily("BTC", 1_792_774_800).as_deref(),
            Some("bitcoin-up-or-down-on-october-24-2026")
        );
    }

    /// UTC 日期 ≠ ET 日期的双重钉子：ET 23:30（次日 UTC 03:30）已过 ET 正午
    /// → 拼次日（ET 正午规则压过「ET 日历日」直觉）；ET 12:30（UTC 16:30）
    /// UTC 日期还没翻但 daily 已翻明日；daily 单数日期真线样本 on-october-3 /
    /// on-october-13（closed=true 命中）。
    #[test]
    fn et_daily_slug_uses_et_date_not_utc_date() {
        // 2026-10-24T03:30:00Z = 2026-10-23 23:30 EDT：UTC 日期是 10-24、ET
        // 是 10-23，但 23:30 已过 ET 正午 → 拼明日的 10-24 轮（正午规则，
        // 不是 ET 日历日规则）。
        assert_eq!(
            slug_et_daily("BTC", 1_792_812_600).as_deref(),
            Some("bitcoin-up-or-down-on-october-24-2026")
        );
        // 2026-10-23T16:30:00Z = 12:30 EDT：UTC 日期还是 10-23，但已过 ET
        // 正午 → 10-24 的轮（与上面互为镜像：两侧都压过 UTC/日历直觉）。
        assert_eq!(
            slug_et_daily("BTC", 1_792_773_000).as_deref(),
            Some("bitcoin-up-or-down-on-october-24-2026")
        );
        // 单数日期（正午前）：2026-10-03T15:30:00Z = 11:30 EDT → on-october-3
        //（真线 on-october-3-2026 endDate 2026-10-03T16:00:00Z）
        assert_eq!(
            slug_et_daily("BTC", 1_791_041_400).as_deref(),
            Some("bitcoin-up-or-down-on-october-3-2026")
        );
        // 2026-10-13T15:30:00Z = 11:30 EDT → on-october-13
        assert_eq!(
            slug_et_daily("BTC", 1_791_905_400).as_deref(),
            Some("bitcoin-up-or-down-on-october-13-2026")
        );
    }

    /// 未知 ticker 在已退役的 ET 族必须拿不到 slug（宁缺勿猜）；epoch 族
    /// （含现役 1h / daily）按 ticker 小写拼进去，不拦。
    #[test]
    fn et_family_rejects_unknown_tickers_but_epoch_family_keeps_them() {
        assert_eq!(slug_et_hour("DOGE", 1_792_754_891), None);
        assert_eq!(slug_et_daily("DOGE", 1_792_754_891), None);
        assert!(slug_for("doge", 300, 1_792_754_891).is_some());
        assert!(slug_for("doge", 900, 1_792_754_891).is_some());
        assert!(slug_for("doge", 3600, 1_792_754_891).is_some());
        assert!(slug_for("doge", 14400, 1_792_754_891).is_some());
        assert!(slug_for("doge", 86400, 1_792_754_891).is_some());
    }

    /// DST 边界（America/New_York 2026-11-01 02:00 EDT → 01:00 EST，UTC 切换
    /// 时刻 06:00Z）。1h 锚点贴 ET 墙钟：EDT 尾段与 EST 头段的两个 01:xx ET
    /// 都要拼出 1am 轮（墙钟小时语义），UTC 偏移从 -4 平滑变 -5。
    #[test]
    fn et_hour_slug_handles_dst_fall_back() {
        // 2026-11-01T05:30:00Z = 01:30 ET（EDT，UTC-4，回拨前）→ 1am 轮
        assert_eq!(
            slug_et_hour("BTC", 1_793_511_000).as_deref(),
            Some("bitcoin-up-or-down-november-1-2026-1am-et")
        );
        // 2026-11-01T06:30:00Z = 01:30 ET（EST，UTC-5，回拨后重复的 01:30）→
        // 仍拼 1am 轮：贴墙钟，不是 UTC 小时模。
        assert_eq!(
            slug_et_hour("BTC", 1_793_514_600).as_deref(),
            Some("bitcoin-up-or-down-november-1-2026-1am-et")
        );
        // 回拨前最后一小时 00:30 EDT（2026-11-01T04:30:00Z）→ 12am 轮；
        // 回拨后第一小时 02:30 EST（07:30Z）→ 2am 轮。
        assert_eq!(
            slug_et_hour("BTC", 1_793_507_400).as_deref(),
            Some("bitcoin-up-or-down-november-1-2026-12am-et")
        );
        assert_eq!(
            slug_et_hour("BTC", 1_793_518_200).as_deref(),
            Some("bitcoin-up-or-down-november-1-2026-2am-et")
        );
        // 切换前一日 10-31（EDT 最后一天）：2026-10-31T17:30:00Z = 13:30 EDT → 1pm
        assert_eq!(
            slug_et_hour("BTC", 1_793_467_800).as_deref(),
            Some("bitcoin-up-or-down-october-31-2026-1pm-et")
        );
        // 11-02（EST 第一天整日）：2026-11-02T11:30:00Z = 06:30 EST → 6am
        assert_eq!(
            slug_et_hour("BTC", 1_793_619_000).as_deref(),
            Some("bitcoin-up-or-down-november-2-2026-6am-et")
        );
    }

    /// DST 边界：daily 以 ET 正午翻转。11-01 23:30 EST（UTC 04:30，已是 11-02
    /// UTC 日期）未过 ET 正午 → 仍 11-01 的轮；11-01 12:30 EST（UTC 17:30）→
    /// 11-02 的轮；11-02 12:30 EST → 11-03 的轮。正午翻转在 DST 切换日依然
    /// 成立（tzdata 承担偏移，无手写表；2026-11-01 即切换日）。
    #[test]
    fn et_daily_slug_rolls_at_et_noon_across_dst() {
        // 2026-11-01T17:30:00Z = 12:30 EST → 翻到 11-2
        assert_eq!(
            slug_et_daily("BTC", 1_793_554_200).as_deref(),
            Some("bitcoin-up-or-down-on-november-2-2026")
        );
        // 2026-11-01T04:30:00Z = 2026-11-01 00:30 EDT（切换前）：00:30 ET < 12:00
        // → 11-1 的轮
        assert_eq!(
            slug_et_daily("BTC", 1_793_507_400).as_deref(),
            Some("bitcoin-up-or-down-on-november-1-2026")
        );
        // 2026-11-02T04:30:00Z = 2026-11-01 23:30 EST：UTC 日期已是 11-02、
        // ET 是 11-01，但 23:30 已过 ET 正午 → 拼次日 11-2 的轮（正午规则在
        // DST 切换日依然成立）。
        assert_eq!(
            slug_et_daily("BTC", 1_793_593_800).as_deref(),
            Some("bitcoin-up-or-down-on-november-2-2026")
        );
        // 2026-11-02T17:30:00Z = 12:30 EST → 11-3 的轮（tzdata 正常推进月份）
        assert_eq!(
            slug_et_daily("BTC", 1_793_640_600).as_deref(),
            Some("bitcoin-up-or-down-on-november-3-2026")
        );
    }

    /// epoch 家族逐字节回归：5m/15m/4h 的 slug 与改动前完全一致（含原测试
    /// `slug_matches_expected_pattern` 的样本）；2026-10-23 当日真线命中
    /// btc-updown-4h-1792742400 / btc-updown-5m-1792756200 /
    /// btc-updown-15m-1792755900（抓取时刻 2026-10-23T11:29 UTC）。
    #[test]
    fn epoch_family_bytes_unchanged() {
        assert_eq!(
            slug_for("BTC", 300, 1_770_935_712).as_deref(),
            Some("btc-updown-5m-1770935700")
        );
        // 15m 样本时间戳必须在 900 网格上（1777093500 % 900 == 600 不在网格，
        // 原为伪造样本；1777093571 的真实所属槽是 1777093200）
        assert_eq!(
            slug_for("btc", 900, 1_777_093_571).as_deref(),
            Some("btc-updown-15m-1777093200")
        );
        // 真线当前 4h 槽（2026-10-23T08:00:00Z 起，endDate 12:00Z）
        assert_eq!(
            slug_for("BTC", 14400, 1_792_742_401).as_deref(),
            Some("btc-updown-4h-1792742400")
        );
        // 真线当前 5m/15m 槽（抓取时刻 2026-10-23T11:29 UTC）
        assert_eq!(
            slug_for("BTC", 300, 1_792_756_299).as_deref(),
            Some("btc-updown-5m-1792756200")
        );
        assert_eq!(
            slug_for("BTC", 900, 1_792_756_299).as_deref(),
            Some("btc-updown-15m-1792755900")
        );
        assert_eq!(slug_for("BTC", 1234, 0), None);
    }

    // ── 现役 epoch 族（1h / daily，2026-11-21 Gamma 真线）──────────────────
    // 期望值逐字取自 GET /markets?slug=... 命中；测试本身不访问网络。

    /// 真线当前 1h：`btc-updown-1h-1795230000`（Bitcoin Up or Down -
    /// November 20, 10:00PM-11:00PM ET，endDate 2026-11-21T04:00:00Z）。
    /// 槽起点是包含 now 的 UTC 整点（也是 ET 整点）。四资产全部命中。
    #[test]
    fn hour_epoch_slug_matches_live_nov20() {
        // 2026-11-21T03:00:00Z = 2026-11-20 22:00 EST
        let start = 1_795_230_000i64;
        assert_eq!(
            slug_for("BTC", 3600, start).as_deref(),
            Some("btc-updown-1h-1795230000")
        );
        // 轮内最后一秒仍是同一槽。
        assert_eq!(
            slug_for("BTC", 3600, start + 3_599).as_deref(),
            Some("btc-updown-1h-1795230000")
        );
        assert_eq!(
            slug_for("btc", 3600, start).as_deref(),
            Some("btc-updown-1h-1795230000")
        );
        assert_eq!(
            slug_for("ETH", 3600, start).as_deref(),
            Some("eth-updown-1h-1795230000")
        );
        assert_eq!(
            slug_for("SOL", 3600, start).as_deref(),
            Some("sol-updown-1h-1795230000")
        );
        assert_eq!(
            slug_for("XRP", 3600, start).as_deref(),
            Some("xrp-updown-1h-1795230000")
        );
        // 下一整点翻槽（真线已预挂 11:00PM–12:00AM ET）。
        assert_eq!(
            slug_for("BTC", 3600, start + 3_600).as_deref(),
            Some("btc-updown-1h-1795233600")
        );
    }

    /// 1h 槽按 UTC 整点对齐。NY 偏移永远是整小时，所以 DST 回拨日的两个
    /// 01:xx ET 分别落在两个 UTC 整点上（05:00Z EDT / 06:00Z EST），不会
    /// 像旧 ET 墙钟拼写那样叠成同一个 slug。
    #[test]
    fn hour_epoch_slug_aligns_to_utc_hour_across_dst_fall_back() {
        // 2026-11-01T05:30:00Z = 01:30 EDT（回拨前）→ 05:00Z 槽
        assert_eq!(
            slug_for("BTC", 3600, 1_793_511_000).as_deref(),
            Some("btc-updown-1h-1793509200")
        );
        // 2026-11-01T06:30:00Z = 01:30 EST（回拨后）→ 06:00Z 槽
        assert_eq!(
            slug_for("BTC", 3600, 1_793_514_600).as_deref(),
            Some("btc-updown-1h-1793512800")
        );
    }

    /// 真线当前 daily：`btc-updown-1d-1795194000`（Bitcoin Up or Down on
    /// November 21?，endDate 2026-11-21T17:00:00Z = 12:00 EST）。锚点是
    /// 窗口 START（ET 正午），不是 UTC 零点。四资产全部命中。
    #[test]
    fn daily_epoch_slug_matches_live_nov20() {
        // 2026-11-20T17:00:00Z = 12:00 EST —— 窗口打开
        let start = 1_795_194_000i64;
        assert_eq!(
            slug_for("BTC", 86400, start).as_deref(),
            Some("btc-updown-1d-1795194000")
        );
        // 正午前最后一秒仍属上一窗（11-19 12:00 EST）。
        assert_eq!(
            slug_for("BTC", 86400, start - 1).as_deref(),
            Some("btc-updown-1d-1795107600")
        );
        // 窗口内（22:33 EST 量级）与窗口末秒仍是同一 slug。
        assert_eq!(
            slug_for("BTC", 86400, 1_795_230_000).as_deref(),
            Some("btc-updown-1d-1795194000")
        );
        let next = 1_795_280_400i64; // 2026-11-21T17:00:00Z = 12:00 EST
        assert_eq!(
            slug_for("BTC", 86400, next - 1).as_deref(),
            Some("btc-updown-1d-1795194000")
        );
        // 正午整翻到下一窗（真线已预挂 on November 22）。
        assert_eq!(
            slug_for("BTC", 86400, next).as_deref(),
            Some("btc-updown-1d-1795280400")
        );
        assert_eq!(
            slug_for("ETH", 86400, start).as_deref(),
            Some("eth-updown-1d-1795194000")
        );
        assert_eq!(
            slug_for("SOL", 86400, start).as_deref(),
            Some("sol-updown-1d-1795194000")
        );
        assert_eq!(
            slug_for("XRP", 86400, start).as_deref(),
            Some("xrp-updown-1d-1795194000")
        );
        assert_eq!(
            slug_for("btc", 86400, start).as_deref(),
            Some("btc-updown-1d-1795194000")
        );
    }

    /// daily 锚点是 ET 正午，不是 UTC 零点 / ET 零点 / UTC 正午。同一天这
    /// 三个错误锚点在 2026-11-20 的 Gamma 上都未命中。
    #[test]
    fn daily_epoch_slug_rejects_midnight_and_utc_noon_anchors() {
        // 2026-11-20 22:33 EST 落在 11-20 12:00 EST 开始的窗口。
        let now = 1_795_230_000i64;
        assert_eq!(
            slug_for("BTC", 86400, now).as_deref(),
            Some("btc-updown-1d-1795194000")
        );
        let slug = slug_for("BTC", 86400, now).unwrap();
        assert!(
            !slug.ends_with("1795132800"),
            "must not be UTC midnight Nov 20"
        );
        assert!(
            !slug.ends_with("1795219200"),
            "must not be UTC midnight Nov 21"
        );
        assert!(
            !slug.ends_with("1795150800"),
            "must not be ET midnight Nov 20"
        );
        assert!(!slug.ends_with("1795176000"), "must not be UTC noon Nov 20");
    }

    /// DST 下 noon-to-noon 不是 86400 秒：回拨日 25 小时，拨快日 23 小时。
    /// 时间戳由 tzdata 算出，不手写偏移。这些历史窗口在新 slug 格式下
    /// 未必仍挂在 Gamma 上；本测试只钉生成规则。
    #[test]
    fn daily_epoch_slug_noon_to_noon_length_follows_dst() {
        // 2026-11-01 00:30 EDT（回拨前）→ 窗口起点 10-31 12:00 EDT
        assert_eq!(
            slug_for("BTC", 86400, 1_793_507_400).as_deref(),
            Some("btc-updown-1d-1793462400")
        );
        // 2026-11-01 11:59:59 EST 仍是同一窗；12:00 EST 翻到 11-01 正午
        assert_eq!(
            slug_for("BTC", 86400, 1_793_552_399).as_deref(),
            Some("btc-updown-1d-1793462400")
        );
        assert_eq!(
            slug_for("BTC", 86400, 1_793_552_400).as_deref(),
            Some("btc-updown-1d-1793552400")
        );
        // 回拨日正午到正午 = 25 小时
        assert_eq!(1_793_552_400 - 1_793_462_400, 90_000);
        // 2026-03-08 拨快日：03-07 12:00 EST → 03-08 12:00 EDT = 23 小时
        let spring_before_noon = 1_772_985_600i64 - 1; // 03-08 12:00 EDT 前一秒
        assert_eq!(
            slug_for("BTC", 86400, spring_before_noon).as_deref(),
            Some("btc-updown-1d-1772902800")
        );
        assert_eq!(
            slug_for("BTC", 86400, 1_772_985_600).as_deref(),
            Some("btc-updown-1d-1772985600")
        );
        assert_eq!(1_772_985_600 - 1_772_902_800, 82_800);
    }
}
