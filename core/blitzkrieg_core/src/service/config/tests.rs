//! Config tests: share band, market plugin resolution and the issue-#176
//! unverified-expiry policy spelling.

use super::CoreConfig;
use super::{PolicyParseError, UnverifiedExpiryPolicy};
use rust_decimal::Decimal;

/// Operator decision 2026-12-06 (v0.4.5 P0, superseding 2026-11-27):
/// `receivable` is the default unverified-expiry settlement policy, while
/// `cash` remains available via explicit env opt-in. Unknown spellings are
/// still refused fail-closed.
#[test]
fn unverified_expiry_policy_parses_cash_and_receivable_and_defaults_to_receivable() {
    assert_eq!(
        UnverifiedExpiryPolicy::parse("cash").unwrap(),
        UnverifiedExpiryPolicy::Cash
    );
    assert_eq!(
        UnverifiedExpiryPolicy::parse("  CASH ").unwrap(),
        UnverifiedExpiryPolicy::Cash
    );
    assert_eq!(
        UnverifiedExpiryPolicy::parse("receivable").unwrap(),
        UnverifiedExpiryPolicy::Receivable
    );
    assert_eq!(
        UnverifiedExpiryPolicy::parse("cashflow").unwrap_err(),
        PolicyParseError::Unknown("cashflow".to_string())
    );
    assert_eq!(
        UnverifiedExpiryPolicy::default(),
        UnverifiedExpiryPolicy::Receivable
    );
    assert_eq!(UnverifiedExpiryPolicy::default().as_str(), "receivable");
}

/// Issue #1189 (PR-D): the account row wins; a missing row falls back to
/// the global band.
#[test]
fn share_band_for_account_rows_win() {
    let mut config = CoreConfig::default();
    config
        .account_min_shares
        .insert("A".to_string(), Decimal::from(10));
    config
        .account_max_shares
        .insert("A".to_string(), Decimal::from(20));
    config
        .account_min_shares
        .insert("B".to_string(), Decimal::from(5));
    config
        .account_max_shares
        .insert("B".to_string(), Decimal::from(50));
    assert_eq!(
        config.share_band_for("A"),
        (Decimal::from(10), Decimal::from(20))
    );
    assert_eq!(
        config.share_band_for("B"),
        (Decimal::from(5), Decimal::from(50))
    );
    // No row for C: the global band stands.
    assert_eq!(
        config.share_band_for("C"),
        (config.min_shares, config.max_shares)
    );
}

/// Issue #1189 (PR-D): the account row wins; a missing row falls back to
/// the caller-supplied fallback.
#[test]
fn market_plugin_for_account_rows_win() {
    let mut config = CoreConfig::default();
    config
        .account_market_plugins
        .insert("A".to_string(), "polymarket".to_string());
    config
        .account_market_plugins
        .insert("B".to_string(), "kalshi".to_string());
    assert_eq!(config.market_plugin_for("A", "fallback"), "polymarket");
    assert_eq!(config.market_plugin_for("B", "fallback"), "kalshi");
    // No row for C: the fallback stands.
    assert_eq!(config.market_plugin_for("C", "fallback"), "fallback");
}

/// Issue #1189 (PR-D): empty maps resolve every account to the global
/// band — the historical single-account behaviour, byte for byte.
#[test]
fn share_band_for_empty_map_matches_global() {
    let config = CoreConfig::default();
    assert_eq!(
        config.share_band_for("any"),
        (config.min_shares, config.max_shares)
    );
    assert!(config.account_min_shares.is_empty());
    assert!(config.account_max_shares.is_empty());
    assert!(config.account_market_plugins.is_empty());
}

#[test]
fn preferred_round_duration_for_venue_prefers_300_without_locking_non_5m_venues() {
    let mut config = CoreConfig::default();
    assert_eq!(config.default_round_duration_sec, 300);
    config
        .venue_supported_round_secs
        .insert("polymarket".into(), vec![300, 900, 3600, 86400]);
    config
        .venue_supported_round_secs
        .insert("kalshi".into(), vec![900]);

    assert_eq!(config.preferred_round_duration_for_venue("polymarket"), 300);
    assert_eq!(config.preferred_round_duration_for_venue("kalshi"), 900);
    // Venues without a fixed round table (predictfun) use the preferred 300s.
    assert_eq!(config.preferred_round_duration_for_venue("predictfun"), 300);
    assert_eq!(config.preferred_round_duration_for_venue(""), 300);
}

#[test]
fn current_rounds_view_shows_kalshi_900s_and_predictfun_long_dated_markets_under_5m_default() {
    use crate::account::{Account, AccountLedgers, AccountStatus};
    use crate::engine::{DataEvent, Engine};
    use crate::model::{AccountId, CryptoMarket};
    use crate::service::Core;
    use rust_decimal_macros::dec;

    let mut cfg = CoreConfig::default();
    assert_eq!(cfg.default_round_duration_sec, 300);
    cfg.venue_supported_round_secs
        .insert("kalshi".into(), vec![900]);

    let now = 1_796_400_000_000i64;
    let make_acct = |id: &str, venue: &str| Account {
        id: AccountId::from(id),
        name: id.into(),
        market_type: blitzkrieg_market_api::MarketType::Prediction,
        status: AccountStatus::Active,
        credential_keys: Default::default(),
        venue: venue.into(),
        trading_enabled: true,
        strategies: Vec::new(),
        rounds: Vec::new(),
        assets: Vec::new(),
        opening_equity: None,
        updated_at_ms: now,
    };
    let book = AccountLedgers::new(
        vec![
            make_acct("kalshi_acct", "kalshi"),
            make_acct("predict_acct", "predictfun"),
        ],
        AccountId::from("kalshi_acct"),
    );
    let mut core = Core::with_account_book(cfg.clone(), book);
    core.enable_engine(Engine::new(cfg.engine_config()));

    // Kalshi 15m market (expires in 600s) + PredictFun long-dated market (expires in 6h)
    core.engine_on_data(
        DataEvent::RoundMarkets {
            markets: vec![
                CryptoMarket {
                    asset: "BTC".into(),
                    condition_id: "KXBTC15M-1".into(),
                    question_id: "KXBTC15M-1".into(),
                    up_token_id: "KXBTC15M-1".into(),
                    down_token_id: "KXBTC15M-1:no".into(),
                    up_price: dec!(0.55),
                    down_price: dec!(0.45),
                    expires_at_ms: now + 600_000,
                    round_slot: (now + 600_000) / 1000 / 900,
                    round_duration_sec: 900,
                    archive_verdict: false,
                    venue: "kalshi".into(),
                    neg_risk: false,
                    question: "BTC up in 15m?".into(),
                },
                CryptoMarket {
                    asset: "BTC".into(),
                    condition_id: "PF-BTC-1".into(),
                    question_id: "PF-BTC-1".into(),
                    up_token_id: "pf-up".into(),
                    down_token_id: "pf-dn".into(),
                    up_price: dec!(0.62),
                    down_price: dec!(0.38),
                    expires_at_ms: now + 6 * 3_600_000,
                    round_slot: (now + 6 * 3_600_000) / 1000 / 300,
                    round_duration_sec: 300,
                    archive_verdict: false,
                    venue: "predictfun".into(),
                    neg_risk: false,
                    question: "Will Bitcoin close above $100k?".into(),
                },
            ],
            now_ms: now,
        },
        now,
    );

    let rounds = core.current_rounds_view(now);
    let kalshi = rounds
        .iter()
        .find(|r| r.account_id == "kalshi_acct")
        .expect("kalshi currentRound present");
    assert_eq!(kalshi.duration_sec, 900);
    assert_eq!(kalshi.prices.len(), 1, "kalshi BTC market must render");
    assert_eq!(kalshi.prices[0].asset, "BTC");
    assert_eq!(kalshi.prices[0].venue, "kalshi");

    let predict = rounds
        .iter()
        .find(|r| r.account_id == "predict_acct")
        .expect("predictfun currentRound present");
    assert_eq!(
        predict.prices.len(),
        1,
        "predictfun long-dated binary market must not be dropped by 2x5m cap"
    );
    assert_eq!(predict.prices[0].asset, "BTC");
    assert_eq!(predict.prices[0].venue, "predictfun");

    // FamilyFeedPlane must also mark kalshi@900 live so Kalshi orderbook feed subscribes.
    let plane = core.family_feed_inspect();
    assert!(
        plane
            .live_families
            .iter()
            .any(|f| f.venue == "kalshi" && f.duration_sec == 900),
        "kalshi@900 must be live in FamilyFeedPlane, got: {:?}",
        plane.live_families
    );

    // Core::account_round_duration must resolve Kalshi to 900s (never locked to 300s).
    assert_eq!(core.account_round_duration("kalshi_acct"), 900);
    assert_eq!(core.account_round_duration("predict_acct"), 300);

    // Setting an unsupported 300s on a Kalshi account must be rejected.
    let mut cfg_set = CoreConfig {
        allowed_round_secs: vec![300, 900],
        ..Default::default()
    };
    cfg_set
        .venue_supported_round_secs
        .insert("kalshi".into(), vec![900]);
    let mut core_set = Core::with_account_book(
        cfg_set,
        AccountLedgers::new(
            vec![make_acct("kalshi_acct", "kalshi")],
            AccountId::from("kalshi_acct"),
        ),
    );
    let readout = crate::service::round_duration_readout(&core_set);
    assert_eq!(readout.per_account.get("kalshi_acct").copied(), Some(900));
    assert!(!readout.persisted);
    let err = core_set
        .apply_round_duration_set(
            &crate::schema::SetRoundDurationParams {
                account_id: "kalshi_acct".into(),
                duration_sec: Some(300),
                reset: false,
                reason: None,
            },
            "test",
            now,
        )
        .expect_err("kalshi must reject unsupported 300s");
    assert!(err.message.contains("not supported by venue `kalshi`"));

    // Resetting a Kalshi account returns Kalshi's preferred 900s, never 300s.
    let reset_res = core_set
        .apply_round_duration_set(
            &crate::schema::SetRoundDurationParams {
                account_id: "kalshi_acct".into(),
                duration_sec: None,
                reset: true,
                reason: None,
            },
            "test",
            now,
        )
        .expect("reset succeeds");
    assert_eq!(reset_res.next_session_sec, 900);
}

#[test]
fn polysimulator_only_deployment_keeps_polymarket_upstream_configured_and_live() {
    use crate::account::{Account, AccountLedgers, AccountStatus};
    use crate::model::AccountId;
    use crate::service::Core;

    let now = 1_796_400_000_000i64;
    let make_acct = |id: &str, venue: &str| Account {
        id: AccountId::from(id),
        name: id.into(),
        market_type: blitzkrieg_market_api::MarketType::Prediction,
        status: AccountStatus::Active,
        credential_keys: Default::default(),
        venue: venue.into(),
        trading_enabled: true,
        strategies: Vec::new(),
        rounds: Vec::new(),
        assets: Vec::new(),
        opening_equity: None,
        updated_at_ms: now,
    };

    // Case 1: PolySimulator-only account (no account bound to polymarket).
    let mut cfg = CoreConfig::default();
    cfg.venue_feed_sources
        .insert("polysimulator".into(), "polymarket".into());
    cfg.venue_supported_round_secs
        .insert("polymarket".into(), vec![300, 900, 3600, 86400]);
    cfg.venue_supported_round_secs
        .insert("polysimulator".into(), vec![300, 900, 3600, 86400]);
    let core = Core::with_account_book(
        cfg.clone(),
        AccountLedgers::new(
            vec![make_acct("polysim_acct", "polysimulator")],
            AccountId::from("polysim_acct"),
        ),
    );
    let plane = core.family_feed_inspect();
    assert!(
        plane.venues_with_accounts.iter().any(|v| v == "polymarket"),
        "upstream polymarket must be configured when only polysimulator has an account, got {:?}",
        plane.venues_with_accounts
    );
    assert!(
        plane
            .live_families
            .iter()
            .any(|f| f.venue == "polymarket" && f.duration_sec == 300),
        "polymarket@300 must be live for polysimulator-only deployment, got {:?}",
        plane.live_families
    );

    // Case 2: Mixed deployment where polymarket runs 300s and polysimulator runs 900s.
    let mut cfg_mixed = cfg;
    cfg_mixed
        .account_round_durations
        .insert("polysim_acct".into(), 900);
    let core_mixed = Core::with_account_book(
        cfg_mixed,
        AccountLedgers::new(
            vec![
                make_acct("poly_acct", "polymarket"),
                make_acct("polysim_acct", "polysimulator"),
            ],
            AccountId::from("polysim_acct"),
        ),
    );
    let plane_mixed = core_mixed.family_feed_inspect();
    assert!(
        plane_mixed
            .live_families
            .iter()
            .any(|f| f.venue == "polymarket" && f.duration_sec == 300),
        "polymarket@300 must stay live"
    );
    assert!(
        plane_mixed
            .live_families
            .iter()
            .any(|f| f.venue == "polymarket" && f.duration_sec == 900),
        "polymarket@900 must also be live to feed polysimulator@900, got {:?}",
        plane_mixed.live_families
    );
}

#[test]
fn default_core_config_keeps_ledger_paths_none_for_in_memory_isolation() {
    let cfg = CoreConfig::default();
    assert!(
        cfg.trade_log_path.is_none(),
        "CoreConfig::default().trade_log_path must be None so parallel tests do not share cwd data/"
    );
    assert!(
        cfg.order_log_path.is_none(),
        "CoreConfig::default().order_log_path must be None so parallel tests do not race on orders.jsonl"
    );
    assert!(
        cfg.position_log_path.is_none(),
        "CoreConfig::default().position_log_path must be None so parallel tests do not share positions.jsonl"
    );
}
