#![cfg(test)]

use super::*;
use std::collections::BTreeMap;

fn scratch_dir(label: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("bk-cred-loaded-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

#[test]
fn venue_bound_account_without_explicit_keys_reports_venue_credentials_readiness() {
    let var_a = "BK_TEST_LIVE_CRED_PK_1";
    let var_b = "BK_TEST_LIVE_CRED_FUNDER_1";
    unsafe {
        std::env::remove_var(var_a);
        std::env::remove_var(var_b);
    }

    let mut credential_vars = BTreeMap::new();
    credential_vars.insert(
        "polymarket".to_string(),
        vec![var_a.to_string(), var_b.to_string()],
    );

    let book = crate::account::AccountLedgers::single_default(1_000);
    let core = Core::with_account_book(
        CoreConfig {
            mode: Mode::Live,
            credential_vars,
            trade_log_path: None,
            order_log_path: None,
            position_log_path: None,
            ..Default::default()
        },
        book,
    );

    // Neither var set -> false.
    let views = core.account_views(1_000);
    assert!(!views[0].credentials_loaded);

    // Only one of two required vars set -> still false.
    unsafe {
        std::env::set_var(var_a, "dummy-pk");
    }
    let views = core.account_views(1_000);
    assert!(!views[0].credentials_loaded);

    // Both required vars set -> true without needing an account_credentials row.
    unsafe {
        std::env::set_var(var_b, "dummy-funder");
    }
    let views = core.account_views(1_000);
    assert!(views[0].credentials_loaded);

    unsafe {
        std::env::remove_var(var_a);
        std::env::remove_var(var_b);
    }
}

#[test]
fn ledger_book_from_rows_probes_env_instead_of_hardcoding_loaded_true() {
    let dir = scratch_dir("sql-probe");
    let db_path = dir.join("store.sqlite");
    let var = "BK_TEST_SQL_CRED_KEY_1";
    unsafe {
        std::env::remove_var(var);
    }

    // Seed an account and its explicit credential env-var name in SQLite.
    {
        let store = crate::store::SqliteStore::open(&db_path).expect("open sqlite store");
        store
            .risk_db()
            .save_account_row(&crate::risk::account_store::AccountRow {
                id: "sim-acct".to_string(),
                name: "Sim".to_string(),
                market_type: "prediction".to_string(),
                status: "active".to_string(),
                venue: "polysimulator".to_string(),
                trading_enabled: true,
                rounds_json: "[]".to_string(),
                opening_equity: None,
                updated_at_ms: 1_000,
            })
            .expect("save account row");
        store
            .risk_db()
            .save_credential_names(
                "sim-acct",
                &crate::account::CredentialKeys {
                    api_key_env: Some(var.to_string()),
                    secret_env: None,
                    passphrase_env: None,
                    private_key_env: None,
                    loaded: false,
                },
            )
            .expect("save credential names");
    }

    // Env var absent -> must probe false, never hardcoded true.
    let core_missing = Core::with_account_book(
        CoreConfig {
            mode: Mode::Live,
            db_path: Some(db_path.clone()),
            trade_log_path: None,
            order_log_path: None,
            position_log_path: None,
            ..Default::default()
        },
        crate::account::AccountLedgers::single_default(1_000),
    );
    let views_missing = core_missing.account_views(1_000);
    let sim_missing = views_missing
        .iter()
        .find(|v| v.id == "sim-acct")
        .expect("sim-acct loaded from sqlite");
    assert!(!sim_missing.credentials_loaded);
    drop(core_missing);

    // Env var present -> must probe true.
    unsafe {
        std::env::set_var(var, "dummy-api-key");
    }
    let core_present = Core::with_account_book(
        CoreConfig {
            mode: Mode::Live,
            db_path: Some(db_path),
            trade_log_path: None,
            order_log_path: None,
            position_log_path: None,
            ..Default::default()
        },
        crate::account::AccountLedgers::single_default(1_000),
    );
    let views_present = core_present.account_views(1_000);
    let sim_present = views_present
        .iter()
        .find(|v| v.id == "sim-acct")
        .expect("sim-acct loaded from sqlite");
    assert!(sim_present.credentials_loaded);

    unsafe {
        std::env::remove_var(var);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn refresh_account_credential_probes_tracks_runtime_env_updates() {
    let var = "BK_TEST_REFRESH_CRED_KEY_1";
    unsafe {
        std::env::remove_var(var);
    }

    let book = crate::account::AccountLedgers::new(
        vec![crate::account::Account {
            id: crate::account::AccountId::from("sim-acct"),
            name: "Sim".into(),
            market_type: blitzkrieg_market_api::MarketType::Prediction,
            status: crate::account::AccountStatus::Active,
            credential_keys: crate::account::CredentialKeys {
                api_key_env: Some(var.to_string()),
                secret_env: None,
                passphrase_env: None,
                private_key_env: None,
                loaded: false,
            },
            venue: "polysimulator".into(),
            trading_enabled: true,
            strategies: Vec::new(),
            rounds: Vec::new(),
            assets: Vec::new(),
            opening_equity: None,
            updated_at_ms: 1_000,
        }],
        crate::account::AccountId::from("sim-acct"),
    );

    let mut core = Core::with_account_book(
        CoreConfig {
            mode: Mode::Live,
            trade_log_path: None,
            order_log_path: None,
            position_log_path: None,
            ..Default::default()
        },
        book,
    );
    assert!(!core.account_views(1_000)[0].credentials_loaded);

    unsafe {
        std::env::set_var(var, "runtime-key");
    }
    core.refresh_account_credential_probes();
    assert!(core.account_views(1_000)[0].credentials_loaded);

    unsafe {
        std::env::remove_var(var);
    }
    core.refresh_account_credential_probes();
    assert!(!core.account_views(1_000)[0].credentials_loaded);
}
