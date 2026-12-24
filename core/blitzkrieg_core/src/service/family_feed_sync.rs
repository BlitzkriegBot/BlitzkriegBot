//! Keep [`crate::market::family_feed::FamilyFeedPlane`] in sync with the
//! account book, and expose the inspect / stamp helpers the host and the
//! `currentRounds` view use.

use super::Core;
use crate::market::family_feed::{FamilyFeedInspect, FamilyFeedPlane};

impl Core {
    /// Rebuild the plane from the configured account book. Venues with no
    /// account binding drop out (no placeholder, no subscription). Live
    /// refs are the union of every account's anchored family on its venue
    /// — two accounts on the same (venue, family) share one subscription.
    pub fn sync_family_feed_from_accounts(&self) {
        let mut users: Vec<(String, String, i64)> = self
            .accounts
            .account_list()
            .into_iter()
            .map(|a| {
                let dur = self
                    .config
                    .account_round_durations
                    .get(a.id.as_str())
                    .copied()
                    .unwrap_or_else(|| self.config.preferred_round_duration_for_venue(&a.venue));
                (format!("account:{}", a.id.as_str()), a.venue.clone(), dur)
            })
            .collect();
        // Cross-venue arb: ensure BOTH leg venues keep live orderbooks for the
        // union of both leg accounts' anchored round durations (e.g. when leg A
        // is kalshi@900s and leg B is polymarket@300s, polymarket also keeps
        // 900s live so the two venues share a tradable 900s pair).
        if let Some(arb) = &self.arb_leg_config {
            let dur_a = self
                .config
                .account_round_durations
                .get(arb.leg_a_account.as_str())
                .copied()
                .unwrap_or_else(|| {
                    self.config
                        .preferred_round_duration_for_venue(&arb.leg_a_venue)
                });
            let dur_b = self
                .config
                .account_round_durations
                .get(arb.leg_b_account.as_str())
                .copied()
                .unwrap_or_else(|| {
                    self.config
                        .preferred_round_duration_for_venue(&arb.leg_b_venue)
                });
            let mut arb_durs = vec![dur_a];
            if dur_b != dur_a {
                arb_durs.push(dur_b);
            }
            for dur in arb_durs {
                if !arb.leg_a_venue.is_empty() {
                    users.push((format!("arb:leg_a:{dur}"), arb.leg_a_venue.clone(), dur));
                }
                if !arb.leg_b_venue.is_empty() {
                    users.push((format!("arb:leg_b:{dur}"), arb.leg_b_venue.clone(), dur));
                }
            }
        }
        // Propagate `feed_source` consumer accounts/arb legs onto their
        // upstream source venue (e.g. `polysimulator -> polymarket`) so the
        // upstream discovery plan and live token subscription stay active even
        // when no account binds the source venue directly or when the consumer
        // runs a different round duration.
        let extra_source_users: Vec<(String, String, i64)> = users
            .iter()
            .filter_map(|(owner, venue, dur)| {
                self.config
                    .venue_feed_sources
                    .get(venue)
                    .map(|src| (format!("feed_source:{owner}"), src.clone(), *dur))
            })
            .collect();
        users.extend(extra_source_users);

        let venues: Vec<String> = users
            .iter()
            .map(|(_, v, _)| v.clone())
            .filter(|v| !v.is_empty())
            .collect();
        let mut plane = self.family_feed.lock().unwrap_or_else(|e| e.into_inner());
        plane.set_venues_with_accounts(venues);
        plane.rebuild_live_from_accounts(users);
    }

    pub fn family_feed(&self) -> std::sync::MutexGuard<'_, FamilyFeedPlane> {
        self.family_feed.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn family_feed_inspect(&self) -> FamilyFeedInspect {
        self.family_feed().inspect()
    }

    pub fn stamp_family_feed_books(&self, tokens: &[String], now_ms: i64) {
        self.family_feed().stamp_book_batch(tokens, now_ms);
    }

    /// Record a discovered batch onto the plane and stamp only inactive
    /// tokens as `snapshot`. Live tokens keep their last live stamp so a
    /// discovery poll cannot relabel a high-freq mid as a placeholder.
    pub fn note_family_feed_markets(&self, markets: &[crate::model::CryptoMarket], now_ms: i64) {
        use std::collections::{HashMap, HashSet};
        let mut groups: HashMap<(String, i64), (Vec<String>, Vec<String>)> = HashMap::new();
        let mut stamp_tokens = Vec::new();
        for m in markets {
            if m.venue.is_empty() || m.round_duration_sec <= 0 {
                continue;
            }
            let e = groups
                .entry((m.venue.clone(), m.round_duration_sec))
                .or_default();
            e.0.push(m.asset.clone());
            e.1.push(m.up_token_id.clone());
            e.1.push(m.down_token_id.clone());
            stamp_tokens.push(m.up_token_id.clone());
            stamp_tokens.push(m.down_token_id.clone());
        }
        let mut plane = self.family_feed();
        for ((venue, dur), (assets, tokens)) in groups {
            plane.replace_family_tokens(&venue, dur, assets, tokens);
            plane.mark_placeholder_refreshed(&venue, dur, now_ms);
        }
        let live: HashSet<String> = plane.live_tokens().into_iter().collect();
        let snap: Vec<String> = stamp_tokens
            .into_iter()
            .filter(|t| !live.contains(t))
            .collect();
        plane.stamp_snapshot(&snap, now_ms);
    }

    /// Resolve the live asset universe that market discovery for `venue` should
    /// poll. SQLite `account_settings.trading_assets` is the ONLY source: the
    /// union of every account bound to `venue` (or to a consumer venue whose
    /// `feed_source == venue`, or unbound), plus any `arb_leg_config.pairs`
    /// whose leg uses `venue`. CLI / `.env` asset lists never reach this
    /// function. An empty result means "nothing selected": discovery polls
    /// nothing until the operator ticks assets in WebUI.
    pub fn effective_discovery_assets(&self, venue: &str) -> Vec<String> {
        fn push_unique(out: &mut Vec<String>, raw: &str) {
            let upper = raw.trim().to_ascii_uppercase();
            if !upper.is_empty() && !out.iter().any(|existing| existing == &upper) {
                out.push(upper);
            }
        }

        let mut out: Vec<String> = Vec::new();
        let venue_matches = |acct_venue: &str| -> bool {
            acct_venue.is_empty()
                || acct_venue == venue
                || self
                    .config
                    .venue_feed_sources
                    .get(acct_venue)
                    .is_some_and(|src| src == venue)
        };

        for acct in self.accounts.account_list() {
            if !venue_matches(&acct.venue) {
                continue;
            }
            for a in &acct.assets {
                push_unique(&mut out, a);
            }
        }

        if let Some(arb) = &self.arb_leg_config
            && (venue_matches(&arb.leg_a_venue) || venue_matches(&arb.leg_b_venue))
        {
            for p in &arb.pairs {
                push_unique(&mut out, p);
            }
        }

        out
    }

    /// Resolve the live spot-feed asset universe (`binance_spot` / `chainlink`).
    /// Derived solely from every account's SQLite `trading_assets` plus any
    /// configured `arb_leg_config.pairs` so spot subscriptions follow operator
    /// pair selection dynamically without any hardcoded coin list.
    pub fn effective_spot_assets(&self) -> Vec<String> {
        fn push_unique(out: &mut Vec<String>, raw: &str) {
            let upper = raw.trim().to_ascii_uppercase();
            if !upper.is_empty() && !out.iter().any(|existing| existing == &upper) {
                out.push(upper);
            }
        }
        let mut out: Vec<String> = Vec::new();
        for acct in self.accounts.account_list() {
            for a in &acct.assets {
                push_unique(&mut out, a);
            }
        }
        if let Some(arb) = &self.arb_leg_config {
            for p in &arb.pairs {
                push_unique(&mut out, p);
            }
        }
        out
    }

    /// Log each account's SQLite trading-asset posture on durable boot so an
    /// empty selection is never silent and never silently replaced by CLI/env.
    pub(super) fn warn_empty_trading_assets_on_boot(&self) {
        if self.account_risk_db.is_none() {
            return;
        }
        for acc in self.accounts.account_list() {
            if acc.assets.is_empty() {
                tracing::warn!(
                    target: "risk",
                    account = %acc.id,
                    "trading_assets is empty in SQLite — discovery stays idle for this \
                     account until assets are ticked in WebUI (SQLite is the only source)"
                );
            } else {
                tracing::info!(
                    target: "risk",
                    account = %acc.id,
                    assets = ?acc.assets,
                    "trading_assets loaded (source=sql)"
                );
            }
        }
    }
}

#[cfg(test)]
mod discovery_assets_tests {
    use super::*;
    use crate::account::{Account, AccountId, AccountStatus, CredentialKeys};
    use crate::service::CoreConfig;
    use blitzkrieg_market_api::MarketType;

    fn mk_account(id: &str, venue: &str, assets: Vec<&str>) -> Account {
        Account {
            id: AccountId::from(id),
            name: id.to_string(),
            market_type: MarketType::Prediction,
            status: AccountStatus::Active,
            credential_keys: CredentialKeys::default(),
            venue: venue.to_string(),
            trading_enabled: true,
            strategies: Vec::new(),
            rounds: Vec::new(),
            assets: assets.into_iter().map(str::to_string).collect(),
            opening_equity: None,
            updated_at_ms: 0,
        }
    }

    #[test]
    fn account_explicit_assets_override_narrow_boot_config() {
        let cfg = CoreConfig {
            assets: vec!["BTC".into(), "ETH".into()],
            ..Default::default()
        };
        let mut core = Core::new(cfg);
        core.accounts
            .set_venue(&AccountId::from("default"), "polymarket", 1)
            .unwrap();
        core.accounts
            .set_assets(
                &AccountId::from("default"),
                vec!["BTC".into(), "ETH".into(), "SOL".into(), "XRP".into()],
                1,
            )
            .unwrap();
        assert_eq!(
            core.effective_discovery_assets("polymarket"),
            vec!["BTC", "ETH", "SOL", "XRP"]
        );
    }

    #[test]
    fn feed_source_consumer_assets_propagate_to_upstream_venue() {
        let mut cfg = CoreConfig {
            assets: vec!["BTC".into(), "ETH".into()],
            ..Default::default()
        };
        cfg.venue_feed_sources
            .insert("polysimulator".into(), "polymarket".into());
        let mut core = Core::new(cfg);
        core.accounts
            .set_venue(&AccountId::from("default"), "polymarket", 1)
            .unwrap();
        core.accounts
            .set_assets(&AccountId::from("default"), vec!["BTC".into()], 1)
            .unwrap();
        core.accounts
            .insert(mk_account("sim1", "polysimulator", vec!["sol", "xrp"]))
            .unwrap();
        assert_eq!(
            core.effective_discovery_assets("polymarket"),
            vec!["BTC", "SOL", "XRP"]
        );
    }

    #[test]
    fn empty_account_assets_discover_nothing_and_ignore_config_assets() {
        let cfg = CoreConfig {
            assets: vec!["DOGE".into(), "AVAX".into()],
            ..Default::default()
        };
        let mut core = Core::new(cfg);
        core.accounts
            .set_venue(&AccountId::from("default"), "polymarket", 1)
            .unwrap();
        assert!(core.effective_discovery_assets("polymarket").is_empty());
    }

    #[test]
    fn db_boot_seeds_seven_pair_defaults_and_ignores_legacy_config_assets() {
        let dir = std::env::temp_dir().join(format!("bk-sql-assets-only-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("t.sqlite");
        let cfg = CoreConfig {
            assets: vec!["AVAX".into(), "LINK".into()],
            db_path: Some(db.clone()),
            ..Default::default()
        };
        let core = Core::new(cfg);
        let id = AccountId::from("default");
        let expected = crate::risk::account_store::default_trading_assets();
        assert_eq!(
            core.accounts.account(&id).unwrap().assets,
            expected,
            "fresh DB boot must default to all 7 trading pairs and ignore legacy CLI/env config.assets"
        );
        assert_eq!(core.effective_discovery_assets("polymarket"), expected);
        assert_eq!(core.effective_spot_assets(), expected);
        let rows = core
            .account_risk_db
            .clone()
            .unwrap()
            .load_settings()
            .unwrap();
        assert_eq!(
            rows.get("default")
                .and_then(|m| m.get(crate::risk::account_store::TRADING_ASSETS_SETTING))
                .map(String::as_str),
            Some("[\"BTC\",\"ETH\",\"SOL\",\"XRP\",\"DOGE\",\"BNB\",\"HYPE\"]"),
            "default 7-pair trading_assets must be persisted in SQLite"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn effective_spot_assets_follows_account_trading_assets_without_hardcoded_defaults() {
        let mut core = Core::new(CoreConfig::default());
        assert!(
            core.effective_spot_assets().is_empty(),
            "store-less core with no account assets must not leak hardcoded spot coins"
        );
        core.accounts
            .set_assets(
                &AccountId::from("default"),
                vec!["btc".into(), "ETH".into()],
                1,
            )
            .expect("set_assets");
        assert_eq!(
            core.effective_spot_assets(),
            vec!["BTC", "ETH"],
            "spot feed must mirror selected trading assets only"
        );
        core.accounts
            .set_assets(
                &AccountId::from("default"),
                vec!["BTC".into(), "ETH".into(), "DOGE".into(), "HYPE".into()],
                2,
            )
            .expect("expand set_assets");
        assert_eq!(
            core.effective_spot_assets(),
            vec!["BTC", "ETH", "DOGE", "HYPE"]
        );
    }
}
