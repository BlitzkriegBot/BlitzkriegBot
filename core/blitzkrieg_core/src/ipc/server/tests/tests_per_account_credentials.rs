#![cfg(test)]

use super::*;

use crate::account::{AccountId, AccountStatus};
use crate::model::Mode;
use crate::service::{Core, CoreConfig};
use blitzkrieg_market_api::net::now_ms;
use rust_decimal_macros::dec;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio::sync::Mutex as AsyncMutex;

const TEST_DB_KEY_B64: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

struct EnvVarRestore {
    key: &'static str,
    prev: Option<String>,
}

impl EnvVarRestore {
    fn clear(key: &'static str) -> Self {
        let prev = std::env::var(key).ok();
        // SAFETY: test-private unique environment variable name.
        unsafe { std::env::remove_var(key) };
        Self { key, prev }
    }
}

impl Drop for EnvVarRestore {
    fn drop(&mut self) {
        // SAFETY: restores the test-private environment variable on drop.
        unsafe {
            match &self.prev {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }
}

#[derive(Clone)]
struct RecordedStart {
    account_id: String,
    api_key: Option<String>,
    shutdown: Option<Arc<AtomicBool>>,
    host: Arc<dyn blitzkrieg_market_api::MarketHost>,
}

struct RecordingExecutor {
    key_name: &'static str,
    starts: Arc<std::sync::Mutex<Vec<RecordedStart>>>,
}

impl blitzkrieg_market_api::OrderExecutor for RecordingExecutor {
    fn name(&self) -> &str {
        "recording-per-account-executor"
    }

    fn start<'a>(
        &'a self,
        host: Arc<dyn blitzkrieg_market_api::MarketHost>,
        config: blitzkrieg_market_api::ExecutorConfig,
    ) -> blitzkrieg_market_api::BoxFuture<'a, Result<(), blitzkrieg_market_api::CoreError>> {
        let rec = RecordedStart {
            account_id: config.account_id.clone(),
            api_key: config.credential(self.key_name),
            shutdown: config.shutdown.clone(),
            host,
        };
        self.starts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(rec);
        Box::pin(async { Ok(()) })
    }
}

struct RecordingCredPlugin {
    name: &'static str,
    cred_env: &'static [&'static str],
    executor: RecordingExecutor,
}

impl blitzkrieg_market_api::MarketPlugin for RecordingCredPlugin {
    fn name(&self) -> &str {
        self.name
    }
    fn required_credential_env(&self) -> &[&str] {
        self.cred_env
    }
    fn market_type(&self) -> blitzkrieg_market_api::MarketType {
        blitzkrieg_market_api::MarketType::Prediction
    }
    fn executor(&self) -> Option<&dyn blitzkrieg_market_api::OrderExecutor> {
        Some(&self.executor)
    }
}

fn live_store_core(
    dir_tag: &str,
    venue: &str,
    key_name: &str,
) -> (
    Arc<AsyncMutex<Core>>,
    std::path::PathBuf,
    std::path::PathBuf,
) {
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "bk-per-acct-creds-{dir_tag}-{}-{}",
        std::process::id(),
        CALLS.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let db_path = dir.join("store.sqlite");
    let now = now_ms();
    let book = crate::account::AccountLedgers::new(
        vec![crate::account::Account {
            id: AccountId::from("default"),
            name: "main".into(),
            market_type: blitzkrieg_market_api::MarketType::Prediction,
            status: AccountStatus::Active,
            credential_keys: crate::account::CredentialKeys::default(),
            venue: String::new(),
            trading_enabled: true,
            strategies: Vec::new(),
            rounds: Vec::new(),
            assets: Vec::new(),
            opening_equity: None,
            updated_at_ms: now,
        }],
        AccountId::from("default"),
    );
    let mut credential_vars = std::collections::BTreeMap::new();
    credential_vars.insert(venue.to_string(), vec![key_name.to_string()]);
    let cfg = CoreConfig {
        mode: Mode::Live,
        db_path: Some(db_path.clone()),
        trade_log_path: None,
        order_log_path: None,
        position_log_path: None,
        credential_vars,
        ..Default::default()
    };
    let core = {
        let _guard = crate::db::credentials::ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let prev = std::env::var(crate::db::credentials::MASTER_KEY_ENV).ok();
        // SAFETY: serialized under ENV_LOCK while SqliteStore::open reads the master key.
        unsafe { std::env::set_var(crate::db::credentials::MASTER_KEY_ENV, TEST_DB_KEY_B64) };
        let c = Core::with_account_book(cfg, book);
        // SAFETY: restores master key before releasing ENV_LOCK.
        unsafe {
            match prev {
                Some(v) => std::env::set_var(crate::db::credentials::MASTER_KEY_ENV, v),
                None => std::env::remove_var(crate::db::credentials::MASTER_KEY_ENV),
            }
        }
        c
    };
    (Arc::new(AsyncMutex::new(core)), dir, db_path)
}

#[tokio::test]
async fn two_accounts_same_venue_isolated_credentials_balances_hot_rotation_and_purge() {
    const VENUE: &str = "multivenue";
    const KEY: &str = "BK_TEST_MULTI_ACCT_API_KEY";
    let _restore = EnvVarRestore::clear(KEY);

    let (core, dir, db_path) = live_store_core("same-venue", VENUE, KEY);
    let starts = Arc::new(std::sync::Mutex::new(Vec::<RecordedStart>::new()));
    let registry = crate::market::registry::MarketPluginRegistry::new();
    registry.register(Box::new(RecordingCredPlugin {
        name: VENUE,
        cred_env: &[KEY],
        executor: RecordingExecutor {
            key_name: KEY,
            starts: Arc::clone(&starts),
        },
    }));

    let peer = PeerAuth::SameUid { uid: own_uid() };
    let live_executors = LiveExecutorRuntime {
        may_trade: true,
        markets: Vec::new(),
        concrete_host: Some(crate::market::host::CoreHost::new(core.clone())),
        mounted: Default::default(),
        mounting: Default::default(),
    };
    let mut session = SessionState {
        live_executors: live_executors.clone(),
        ..SessionState::default()
    };

    // 1. Create two accounts on the SAME venue before saving any credentials.
    for aid in ["poly_a", "poly_b"] {
        let res = rpc_with_subs(
            &core,
            &registry,
            &peer,
            &mut session,
            format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"account.create","params":{{"id":"{aid}","venue":"{VENUE}"}}}}"#
            ),
        )
        .await;
        assert!(res.get("error").is_none(), "create {aid}: {res}");
    }
    assert_eq!(
        starts.lock().unwrap().len(),
        0,
        "neither executor should start before its own credentials are set"
    );

    // 2. Configure poly_a credentials only: must NOT pollute process env or poly_b.
    let set_a = rpc_with_subs(
        &core,
        &registry,
        &peer,
        &mut session,
        format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"market.credentials.set","params":{{"plugin":"{VENUE}","accountId":"poly_a","vars":{{"{KEY}":"alpha-secret"}}}}}}"#
        ),
    )
    .await;
    assert!(set_a.get("error").is_none(), "set poly_a: {set_a}");
    assert!(
        std::env::var(KEY).is_err(),
        "per-account credentials must not leak into process-global env"
    );

    let st_a = rpc_with_subs(
        &core,
        &registry,
        &peer,
        &mut session,
        r#"{"jsonrpc":"2.0","id":3,"method":"market.credentials.status","params":{"accountId":"poly_a"}}"#
            .to_string(),
    )
    .await;
    let st_b = rpc_with_subs(
        &core,
        &registry,
        &peer,
        &mut session,
        r#"{"jsonrpc":"2.0","id":4,"method":"market.credentials.status","params":{"accountId":"poly_b"}}"#
            .to_string(),
    )
    .await;
    assert_eq!(st_a["result"]["rows"][0]["ready"], serde_json::json!(true));
    assert_eq!(st_b["result"]["rows"][0]["ready"], serde_json::json!(false));

    {
        let c = core.lock().await;
        let views = c.account_views(now_ms());
        let va = views.iter().find(|v| v.id == "poly_a").expect("poly_a");
        let vb = views.iter().find(|v| v.id == "poly_b").expect("poly_b");
        assert!(va.credentials_loaded);
        assert!(!vb.credentials_loaded);
    }

    // 3. Configure poly_b credentials with a distinct secret; both executors run in isolation.
    let set_b = rpc_with_subs(
        &core,
        &registry,
        &peer,
        &mut session,
        format!(
            r#"{{"jsonrpc":"2.0","id":5,"method":"market.credentials.set","params":{{"plugin":"{VENUE}","accountId":"poly_b","vars":{{"{KEY}":"beta-secret"}}}}}}"#
        ),
    )
    .await;
    assert!(set_b.get("error").is_none(), "set poly_b: {set_b}");

    let (rec_a1, rec_b1) = {
        let g = starts.lock().unwrap();
        assert_eq!(g.len(), 2, "each account must spawn its own executor");
        (g[0].clone(), g[1].clone())
    };
    assert_eq!(rec_a1.account_id, "poly_a");
    assert_eq!(rec_a1.api_key.as_deref(), Some("alpha-secret"));
    assert_eq!(rec_b1.account_id, "poly_b");
    assert_eq!(rec_b1.api_key.as_deref(), Some("beta-secret"));

    // 4. Each executor's balance report lands strictly on its own account ledger.
    rec_a1.host.seed_balance(VENUE, dec!(123.45)).await;
    rec_b1.host.seed_balance(VENUE, dec!(987.65)).await;
    {
        let c = core.lock().await;
        assert_eq!(
            c.accounts()
                .ledger_of(&AccountId::from("poly_a"))
                .unwrap()
                .balance(),
            dec!(123.45)
        );
        assert_eq!(
            c.accounts()
                .ledger_of(&AccountId::from("poly_b"))
                .unwrap()
                .balance(),
            dec!(987.65)
        );
    }

    // 5. Hot-rotating poly_a's API key shuts down poly_a's old executor and starts a fresh one
    //    without disturbing poly_b.
    let rot_a = rpc_with_subs(
        &core,
        &registry,
        &peer,
        &mut session,
        format!(
            r#"{{"jsonrpc":"2.0","id":6,"method":"market.credentials.set","params":{{"plugin":"{VENUE}","accountId":"poly_a","vars":{{"{KEY}":"alpha-secret-v2"}}}}}}"#
        ),
    )
    .await;
    assert!(rot_a.get("error").is_none(), "rotate poly_a: {rot_a}");
    assert!(
        rec_a1.shutdown.as_ref().unwrap().load(Ordering::Acquire),
        "old poly_a executor must receive shutdown signal on credential rotation"
    );
    assert!(
        !rec_b1.shutdown.as_ref().unwrap().load(Ordering::Acquire),
        "sibling poly_b executor must remain running when poly_a rotates"
    );
    let rec_a2 = {
        let g = starts.lock().unwrap();
        assert_eq!(g.len(), 3);
        g[2].clone()
    };
    assert_eq!(rec_a2.account_id, "poly_a");
    assert_eq!(rec_a2.api_key.as_deref(), Some("alpha-secret-v2"));
    assert!(!rec_a2.shutdown.as_ref().unwrap().load(Ordering::Acquire));

    // 6. Removing poly_a stops poly_a's executor and purges ONLY poly_a's DB rows,
    //    leaving poly_b running and configured.
    let rm_a = rpc_with_subs(
        &core,
        &registry,
        &peer,
        &mut session,
        r#"{"jsonrpc":"2.0","id":7,"method":"account.remove","params":{"id":"poly_a"}}"#
            .to_string(),
    )
    .await;
    assert!(rm_a.get("error").is_none(), "remove poly_a: {rm_a}");
    assert!(
        rec_a2.shutdown.as_ref().unwrap().load(Ordering::Acquire),
        "poly_a executor must stop on account.remove"
    );
    assert!(
        !rec_b1.shutdown.as_ref().unwrap().load(Ordering::Acquire),
        "poly_b executor must stay alive when poly_a is removed"
    );

    let db = crate::risk::account_store::AccountRiskDb::open(&db_path).expect("open db");
    let a_rows = db
        .load_kernel_meta_by_prefix("account_credential.poly_a.")
        .expect("load a rows");
    let b_rows = db
        .load_kernel_meta_by_prefix("account_credential.poly_b.")
        .expect("load b rows");
    assert!(a_rows.is_empty(), "poly_a DB credentials must be purged");
    assert_eq!(b_rows.len(), 1, "poly_b DB credentials must remain intact");

    // 7. Recreating poly_a starts cleanly unconfigured (never shows stale credentials).
    let recreate_a = rpc_with_subs(
        &core,
        &registry,
        &peer,
        &mut session,
        format!(
            r#"{{"jsonrpc":"2.0","id":8,"method":"account.create","params":{{"id":"poly_a","venue":"{VENUE}"}}}}"#
        ),
    )
    .await;
    assert!(
        recreate_a.get("error").is_none(),
        "recreate poly_a: {recreate_a}"
    );
    let st_a_fresh = rpc_with_subs(
        &core,
        &registry,
        &peer,
        &mut session,
        r#"{"jsonrpc":"2.0","id":9,"method":"market.credentials.status","params":{"accountId":"poly_a"}}"#
            .to_string(),
    )
    .await;
    assert_eq!(
        st_a_fresh["result"]["rows"][0]["ready"],
        serde_json::json!(false)
    );
    assert_eq!(
        st_a_fresh["result"]["rows"][0]["resolvedVars"],
        serde_json::json!([])
    );

    let _ = std::fs::remove_dir_all(dir);
}
