#![cfg(test)]

use super::*;

use crate::account::{AccountId, AccountStatus};
use crate::model::Mode;
use crate::service::{Core, CoreConfig};
use blitzkrieg_market_api::net::now_ms;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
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

struct CountingExecutor {
    starts: Arc<AtomicUsize>,
}

impl blitzkrieg_market_api::OrderExecutor for CountingExecutor {
    fn name(&self) -> &str {
        "counting-executor"
    }

    fn start<'a>(
        &'a self,
        _host: Arc<dyn blitzkrieg_market_api::MarketHost>,
        _config: blitzkrieg_market_api::ExecutorConfig,
    ) -> blitzkrieg_market_api::BoxFuture<'a, Result<(), blitzkrieg_market_api::CoreError>> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }
}

struct CountingCredPlugin {
    name: &'static str,
    cred_env: &'static [&'static str],
    executor: CountingExecutor,
}

impl blitzkrieg_market_api::MarketPlugin for CountingCredPlugin {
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
) -> (
    Arc<AsyncMutex<Core>>,
    std::path::PathBuf,
    std::path::PathBuf,
) {
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "bk-live-exec-mount-{dir_tag}-{}-{}",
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
    let cfg = CoreConfig {
        mode: Mode::Live,
        db_path: Some(db_path.clone()),
        trade_log_path: None,
        order_log_path: None,
        position_log_path: None,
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
        // SAFETY: restores the master key before releasing ENV_LOCK.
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
async fn live_executor_defers_mount_without_credentials_then_hot_mounts_on_credentials_set() {
    const KEY: &str = "BK_TEST_DEFER_MOUNT_API_KEY";
    let _restore = EnvVarRestore::clear(KEY);

    let (core, dir, db_path) = live_store_core("defer");
    let starts = Arc::new(AtomicUsize::new(0));
    let registry = crate::market::registry::MarketPluginRegistry::new();
    registry.register(Box::new(CountingCredPlugin {
        name: "simvenue",
        cred_env: &[KEY],
        executor: CountingExecutor {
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

    // Step 1: account.create runs before the venue's API key is saved.
    let created = rpc_with_subs(
        &core,
        &registry,
        &peer,
        &mut session,
        r#"{"jsonrpc":"2.0","id":1,"method":"account.create","params":{"id":"simvenue","venue":"simvenue"}}"#
            .to_string(),
    )
    .await;
    assert!(created.get("error").is_none(), "create ok: {created}");
    assert_eq!(
        starts.load(Ordering::SeqCst),
        0,
        "executor must not start before required credentials exist"
    );
    assert!(
        !live_executors
            .mounted
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains_key("simvenue"),
        "missing credentials must not poison mounted map"
    );

    // Step 2: market.credentials.set writes the key and triggers hot-mount.
    let cred_set = rpc_with_subs(
        &core,
        &registry,
        &peer,
        &mut session,
        format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"market.credentials.set","params":{{"plugin":"simvenue","vars":{{"{KEY}":"secret-token"}}}}}}"#
        ),
    )
    .await;
    assert!(cred_set.get("error").is_none(), "cred set ok: {cred_set}");
    assert_eq!(
        starts.load(Ordering::SeqCst),
        1,
        "executor must hot-mount immediately once required credentials are written"
    );
    let first_shutdown = live_executors
        .mounted
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get("simvenue")
        .map(|(_, s)| Arc::clone(s))
        .expect("mounted map must record successful start");

    // Step 3: rotating credentials signals shutdown on the old executor and hot-restarts.
    let cred_set_again = rpc_with_subs(
        &core,
        &registry,
        &peer,
        &mut session,
        format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"market.credentials.set","params":{{"plugin":"simvenue","vars":{{"{KEY}":"secret-token-2"}}}}}}"#
        ),
    )
    .await;
    assert!(
        cred_set_again.get("error").is_none(),
        "second cred set ok: {cred_set_again}"
    );
    assert!(
        first_shutdown.load(Ordering::SeqCst),
        "rotating credentials must signal cooperative shutdown on the previous executor"
    );
    assert_eq!(
        starts.load(Ordering::SeqCst),
        2,
        "rotating credentials must hot-restart the executor with the updated credentials"
    );

    // Step 4: account.remove purges the venue's credentials when no other account uses it.
    let removed = rpc_with_subs(
        &core,
        &registry,
        &peer,
        &mut session,
        r#"{"jsonrpc":"2.0","id":4,"method":"account.remove","params":{"id":"simvenue"}}"#
            .to_string(),
    )
    .await;
    assert!(removed.get("error").is_none(), "remove ok: {removed}");
    assert!(
        std::env::var(KEY).is_err(),
        "process env credential must be removed after deleting the last bound account"
    );
    let status = rpc_with_subs(
        &core,
        &registry,
        &peer,
        &mut session,
        r#"{"jsonrpc":"2.0","id":5,"method":"market.credentials.status","params":{}}"#.to_string(),
    )
    .await;
    let rows = status["result"]["rows"].as_array().expect("rows");
    let row = rows
        .iter()
        .find(|r| r["plugin"] == "simvenue")
        .expect("simvenue status row");
    assert_eq!(row["ready"], serde_json::json!(false));
    assert_eq!(row["resolvedVars"], serde_json::json!([]));

    let db = crate::risk::account_store::AccountRiskDb::open(&db_path).expect("open db");
    let stored = db
        .load_kernel_meta_by_prefix(crate::risk::account_store::CREDENTIAL_META_PREFIX)
        .expect("load credential meta");
    assert!(
        !stored
            .iter()
            .any(|(k, _)| k.ends_with(&format!(".{KEY}")) || k.ends_with(KEY)),
        "encrypted DB row must be purged on account removal: {stored:?}"
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn account_remove_keeps_credentials_while_sibling_account_still_binds_venue() {
    const KEY: &str = "BK_TEST_SHARED_VENUE_PURGE_KEY";
    let _restore = EnvVarRestore::clear(KEY);

    let (core, dir, _db_path) = live_store_core("shared-venue");
    let starts = Arc::new(AtomicUsize::new(0));
    let registry = crate::market::registry::MarketPluginRegistry::new();
    registry.register(Box::new(CountingCredPlugin {
        name: "sharedvenue",
        cred_env: &[KEY],
        executor: CountingExecutor {
            starts: Arc::clone(&starts),
        },
    }));

    let peer = PeerAuth::SameUid { uid: own_uid() };
    let mut session = SessionState::default();

    for id in ["acct_a", "acct_b"] {
        let res = rpc_with_subs(
            &core,
            &registry,
            &peer,
            &mut session,
            format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"account.create","params":{{"id":"{id}","venue":"sharedvenue"}}}}"#
            ),
        )
        .await;
        assert!(res.get("error").is_none(), "create {id}: {res}");
    }

    let set = rpc_with_subs(
        &core,
        &registry,
        &peer,
        &mut session,
        format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"market.credentials.set","params":{{"plugin":"sharedvenue","vars":{{"{KEY}":"keep-until-last"}}}}}}"#
        ),
    )
    .await;
    assert!(set.get("error").is_none(), "cred set: {set}");

    // Removing one sibling leaves credentials intact for the remaining account.
    let rm_a = rpc_with_subs(
        &core,
        &registry,
        &peer,
        &mut session,
        r#"{"jsonrpc":"2.0","id":3,"method":"account.remove","params":{"id":"acct_a"}}"#
            .to_string(),
    )
    .await;
    assert!(rm_a.get("error").is_none(), "remove acct_a: {rm_a}");
    assert_eq!(
        std::env::var(KEY).ok().as_deref(),
        Some("keep-until-last"),
        "credentials must survive while another account still binds the venue"
    );

    // Removing the last bound account purges the credentials.
    let rm_b = rpc_with_subs(
        &core,
        &registry,
        &peer,
        &mut session,
        r#"{"jsonrpc":"2.0","id":4,"method":"account.remove","params":{"id":"acct_b"}}"#
            .to_string(),
    )
    .await;
    assert!(rm_b.get("error").is_none(), "remove acct_b: {rm_b}");
    assert!(
        std::env::var(KEY).is_err(),
        "credentials must be purged after the last account bound to that venue is removed"
    );

    let _ = std::fs::remove_dir_all(dir);
}
