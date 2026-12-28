use super::super::StoreApi;
use super::*;
use crate::risk::limits::LimitSource;
use rust_decimal_macros::dec;
use std::sync::atomic::{AtomicU64, Ordering};

static SEQ: AtomicU64 = AtomicU64::new(0);

/// A private on-disk store (the WAL/migration posture is part of the
/// contract under test — a `:memory:` file would skip both).
fn temp_store() -> (SqliteStore, std::path::PathBuf) {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("bk-sqlite-store-test-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = SqliteStore::open(dir.join("store.sqlite")).expect("temp store opens");
    (store, dir)
}

fn fields(pairs: &[(&str, &str)]) -> FieldChanges {
    pairs
        .iter()
        .map(|(f, v)| (f.to_string(), v.to_string()))
        .collect()
}

/// #1253: the reserved `defaults` selector is FK scaffolding — its row
/// carries the marker (fresh and healed), a real account's does not, and
/// the ensure stays idempotent across repeated calls.
#[test]
fn defaults_row_is_marked_reserved_not_unbound() {
    let (store, dir) = temp_store();
    store.ensure_account("defaults", None).unwrap();
    store.ensure_account("defaults", None).unwrap();
    store.ensure_account("paper", None).unwrap();
    let reason_of = |store: &SqliteStore, id: &str| -> Option<String> {
        store
            .risk
            .db()
            .with_connection(|conn| {
                conn.query_row(
                    "SELECT status_reason FROM accounts WHERE id = ?1",
                    rusqlite::params![id],
                    |r| r.get::<_, Option<String>>(0),
                )
            })
            .unwrap()
    };
    assert!(
        reason_of(&store, "defaults").is_some(),
        "the reserved selector's row carries the FK-scaffold marker (#1253)"
    );
    assert_eq!(
        reason_of(&store, "paper"),
        None,
        "a real account is never marked"
    );
    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

/// The risk-bounds round-trip: a field set merges onto the stored row,
/// a second set upserts (no duplicate row), and a sibling account never
/// sees the other's row.
#[test]
fn risk_bounds_round_trip_and_isolate_siblings() {
    let (store, dir) = temp_store();
    assert!(
        store
            .save_risk_bounds(Some("paper"), &fields(&[("maxPositionSize", "5")]))
            .unwrap()
    );
    let rows = store.risk.load_risk().unwrap();
    assert_eq!(rows["paper"].max_position_size.value(), dec!(5));
    assert_eq!(
        rows["paper"].max_position_size.source(),
        LimitSource::Env,
        "load_risk spells a stored row's source as env (the read face's \
             provenance label — the row has no source column)"
    );
    // A partial second write merges onto the stored row (the first value
    // survives — the merge is read-modify-write, not replace).
    store
        .save_risk_bounds(Some("paper"), &fields(&[("cooldownMinutes", "30")]))
        .unwrap();
    let rows = store.risk.load_risk().unwrap();
    assert_eq!(rows["paper"].max_position_size.value(), dec!(5));
    assert_eq!(rows["paper"].cooldown_minutes.value(), dec!(30));
    // The default-account face (None) is its own row.
    store
        .save_risk_bounds(None, &fields(&[("maxSingleLossUsd", "25")]))
        .unwrap();
    let rows = store.risk.load_risk().unwrap();
    assert_eq!(
        rows["default"].max_single_loss_usd.value(),
        dec!(25),
        "absent account = the process default"
    );
    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

/// The exit round-trip: the five cockpit fields land in the stored JSON
/// row, and a partial second write merges (the first values survive).
#[test]
fn exit_fields_round_trip_and_merge() {
    let (store, dir) = temp_store();
    store
        .save_exit(Some("paper"), &fields(&[("stopLossPct", "8")]))
        .unwrap();
    let rows = store.risk.load_exits().unwrap();
    assert_eq!(rows["paper"].stop_loss_pct, dec!(8));
    store
        .save_exit(
            Some("paper"),
            &fields(&[("takeProfitPct", "90"), ("trailingEnabled", "true")]),
        )
        .unwrap();
    let rows = store.risk.load_exits().unwrap();
    assert_eq!(rows["paper"].stop_loss_pct, dec!(8));
    assert_eq!(rows["paper"].take_profit_pct, dec!(90));
    assert!(rows["paper"].trailing_enabled);
    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

/// The settings family: policy sections sweep-then-write (a reset field
/// removes the row), the round duration upserts/clears, and both live in
/// `account_settings` under the env spelling the importer uses.
#[test]
fn policy_section_and_round_duration_land_in_settings() {
    let (store, dir) = temp_store();
    let state = BTreeMap::from([
        (
            "POLICY_BUDGET_RATIO_PAPER".to_string(),
            Some("0.25".to_string()),
        ),
        ("POLICY_MIN_BUDGET_USD_PAPER".to_string(), None),
    ]);
    store.save_policy_section("paper", &state).unwrap();
    let budget = store
        .risk
        .db()
        .with_connection(|conn| {
            crate::db::account_setting_get(conn, "paper", "POLICY_BUDGET_RATIO_PAPER")
        })
        .unwrap();
    assert_eq!(budget.as_deref(), Some("0.25"));
    // A None value is a sweep: the key is gone (inherit the globals).
    let swept = store
        .risk
        .db()
        .with_connection(|conn| {
            crate::db::account_setting_get(conn, "paper", "POLICY_MIN_BUDGET_USD_PAPER")
        })
        .unwrap();
    assert_eq!(swept, None);

    store
        .save_account_round_duration("paper", Some(300))
        .unwrap();
    let dur = store
        .risk
        .db()
        .with_connection(|conn| {
            crate::db::account_setting_get(conn, "paper", ROUND_DURATION_SETTING)
        })
        .unwrap();
    assert_eq!(dur.as_deref(), Some("300"));
    store.save_account_round_duration("paper", None).unwrap();
    let dur = store
        .risk
        .db()
        .with_connection(|conn| {
            crate::db::account_setting_get(conn, "paper", ROUND_DURATION_SETTING)
        })
        .unwrap();
    assert_eq!(dur, None, "the reset removes the key");
    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

/// The account-book family: the row updates carry the env grammar's
/// meaning (trading/status as columns, the strategies set as its row
/// set, rounds as the JSON array, the opening equity write-once), and
/// the remove sweep cascades.
#[test]
fn account_book_writes_round_trip_and_cascade() {
    let (store, dir) = temp_store();
    store.save_account_venue("paper", "kalshi").unwrap();
    store.save_account_trading("paper", false).unwrap();
    store
        .save_account_status("paper", &AccountStatus::Frozen)
        .unwrap();
    store
        .save_account_strategies("paper", &["spread_arb".to_string()])
        .unwrap();
    store.save_account_rounds("paper", &[900, 3600]).unwrap();
    store
        .save_account_opening_equity("paper", dec!(1234.5), 7)
        .unwrap();
    // Write-once: the second report is ignored.
    store
        .save_account_opening_equity("paper", dec!(999), 8)
        .unwrap();
    store.save_display_account("paper").unwrap();

    let (venue, trading, status, rounds_json, equity) = store.risk.db().with_connection(|conn| {
        let venue: String = conn
            .query_row("SELECT venue FROM accounts WHERE id = 'paper'", [], |r| {
                r.get(0)
            })
            .unwrap();
        let trading: i64 = conn
            .query_row(
                "SELECT trading_enabled FROM accounts WHERE id = 'paper'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let status: String = conn
            .query_row("SELECT status FROM accounts WHERE id = 'paper'", [], |r| {
                r.get(0)
            })
            .unwrap();
        let rounds_json: String = conn
            .query_row(
                "SELECT rounds_json FROM accounts WHERE id = 'paper'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let equity: Option<String> = conn
            .query_row(
                "SELECT opening_equity FROM accounts WHERE id = 'paper'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        (venue, trading, status, rounds_json, equity)
    });
    assert_eq!(venue, "kalshi");
    assert_eq!(trading, 0, "trading=false is a column value");
    assert_eq!(status, "frozen");
    assert_eq!(rounds_json, "[900,3600]");
    assert_eq!(
        equity.as_deref(),
        Some("1234.5"),
        "write-once kept the first"
    );

    let display: String = store
        .risk
        .db()
        .with_connection(|conn| crate::db::kernel_meta_get(conn, crate::db::META_DISPLAY_ACCOUNT))
        .unwrap()
        .unwrap();
    assert_eq!(display, "paper");

    let strategies: i64 = store
        .risk
        .db()
        .with_connection(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM strategy_assignments WHERE account_id = 'paper'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(strategies, 1);

    // The remove sweep cascades (risk / exit / settings / strategies /
    // credentials all ride the FK).
    store.remove_account("paper").unwrap();
    let left: i64 = store
        .risk
        .db()
        .with_connection(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM accounts WHERE id = 'paper'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(left, 0);
    // An unknown remove refuses by name.
    let err = store.remove_account("paper").unwrap_err();
    assert_eq!(err.code, CoreErrorCode::InvalidParams);
    assert!(err.message.contains("paper"), "{err}");
    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

/// #77 / DRE-12: save_positions mirrors the open-position book onto the
/// official schema — one `positions` row per position, upserted by
/// `(account_id, position_id)` (repeat saves stay one row), account ids
/// isolated, payloads deserialize back to an equal OpenPosition. Rows
/// that leave the open book are marked `open = 0`; an empty book closes
/// every open row and never deletes history.
#[test]
fn save_positions_mirrors_the_open_book() {
    use crate::account::AccountId;
    use crate::exit_policy::ExitState;
    use crate::model::{OrderRole, SignalDirection};
    use crate::position::CashFlows;

    let (store, dir) = temp_store();
    let now = crate::db::now_ms();
    let make = |id: &str, account: &str| OpenPosition {
        id: id.to_string(),
        strategy: "spread_arb".into(),
        asset: "BTC".into(),
        token_id: "tok".into(),
        condition_id: "cond".into(),
        entry_price: dec!(100),
        // #176: the typed observation state replaces the old
        // `current_price` / `prev_price` scalar pair.
        price_state: crate::price_state::PriceState::observed_bid(dec!(101), now),
        shares: dec!(10),
        cost_usd: dec!(1000),
        was_maker_entry: true,
        entry_fee_pct: dec!(5),
        entry_role: OrderRole::Pending,
        exit_role: OrderRole::Pending,
        direction: SignalDirection::Up,
        target_exit_price: None,
        entered_at_ms: now,
        expires_at_ms: now + 3_600_000,
        account_id: AccountId::from(account),
        venue: "kalshi".into(),
        partner_token_id: "partner".into(),
        last_book_ts: now,
        round_duration_sec: 0,
        round_slot: 0,
        state: ExitState::new(dec!(100), now),
        flows: CashFlows::default(),
        entry_thesis: None,
    };
    let a = make("a1", "alice");
    let b = make("a2", "bob");
    assert!(store.save_positions(&[a.clone(), b.clone()]).unwrap());

    let rows: Vec<(String, String, i64)> = store
        .risk
        .db()
        .with_connection(|conn| -> rusqlite::Result<Vec<(String, String, i64)>> {
            let mut stmt = conn.prepare(
                "SELECT position_id, account_id, open FROM positions ORDER BY position_id",
            )?;
            let rows: Vec<(String, String, i64)> = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .unwrap();
    assert_eq!(
        rows,
        vec![
            ("a1".to_string(), "alice".to_string(), 1),
            ("a2".to_string(), "bob".to_string(), 1)
        ],
        "exactly one official-schema row per position, both open"
    );

    // Idempotent re-save of a1 with a changed price: still one row per id,
    // the payload carries the new value.
    let mut a2 = a.clone();
    a2.price_state = crate::price_state::PriceState::observed_bid(dec!(150), now);
    assert!(store.save_positions(&[a2.clone()]).unwrap());
    let count: i64 = store
        .risk
        .db()
        .with_connection(|conn| conn.query_row("SELECT COUNT(*) FROM positions", [], |r| r.get(0)))
        .unwrap();
    assert_eq!(count, 2, "upsert by official key never duplicates");
    let rows_after: Vec<(String, String, i64)> = store
        .risk
        .db()
        .with_connection(|conn| -> rusqlite::Result<Vec<(String, String, i64)>> {
            let mut stmt = conn.prepare(
                "SELECT position_id, account_id, open FROM positions ORDER BY position_id",
            )?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .unwrap();
    assert_eq!(
        rows_after,
        vec![
            ("a1".to_string(), "alice".to_string(), 1),
            ("a2".to_string(), "bob".to_string(), 0)
        ],
        "bob left the open book and must be marked closed, not deleted"
    );
    let payload: String = store
        .risk
        .db()
        .with_connection(|conn| {
            conn.query_row(
                "SELECT payload_json FROM positions WHERE position_id = 'a1'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    let back: OpenPosition = serde_json::from_str(&payload).unwrap();
    assert_eq!(back.mark(), Some(dec!(150)));
    assert_eq!(back.account_id, AccountId::from("alice"));

    // An empty book: history stays, every previously open row is closed.
    assert!(store.save_positions(&[]).unwrap());
    let count: i64 = store
        .risk
        .db()
        .with_connection(|conn| conn.query_row("SELECT COUNT(*) FROM positions", [], |r| r.get(0)))
        .unwrap();
    assert_eq!(count, 2, "empty save must not delete existing rows");
    let still_open: i64 = store
        .risk
        .db()
        .with_connection(|conn| {
            conn.query_row("SELECT COUNT(*) FROM positions WHERE open != 0", [], |r| {
                r.get(0)
            })
        })
        .unwrap();
    assert_eq!(still_open, 0, "empty book marks every open row closed");

    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

/// Existing databases already carry the official `positions` schema
/// (`db/schema.rs`: account_id, position_id, payload_json, open,
/// updated_at_ms). The #77 writer must upsert those columns — it must
/// not invent a competing `id` / `payload` table. A historical closed
/// row stays in place (open=0) when the open book is mirrored.
#[test]
fn save_positions_works_on_an_existing_official_schema_database() {
    use crate::account::AccountId;
    use crate::exit_policy::ExitState;
    use crate::model::{OrderRole, SignalDirection};
    use crate::position::CashFlows;

    let (store, dir) = temp_store();
    store
            .risk
            .db()
            .with_connection(|conn| {
                conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS positions (
                      account_id    TEXT NOT NULL,
                      position_id   TEXT NOT NULL,
                      payload_json  TEXT NOT NULL,
                      open          INTEGER NOT NULL,
                      updated_at_ms INTEGER NOT NULL,
                      PRIMARY KEY (account_id, position_id)
                    );
                    CREATE INDEX IF NOT EXISTS idx_positions_account ON positions(account_id, open);",
                )
            })
            .unwrap();
    // A historical closed row must survive the mirror (never delete history).
    store
        .risk
        .db()
        .with_connection(|conn| {
            conn.execute(
                "INSERT INTO positions
                        (account_id, position_id, payload_json, open, updated_at_ms)
                     VALUES ('alice', 'old', '{}', 0, 1)",
                [],
            )
        })
        .unwrap();

    let now = crate::db::now_ms();
    let pos = OpenPosition {
        id: "a1".to_string(),
        strategy: "spread_arb".into(),
        asset: "BTC".into(),
        token_id: "tok".into(),
        condition_id: "cond".into(),
        entry_price: dec!(100),
        // #176: typed price-observation state (see the sibling fixture).
        price_state: crate::price_state::PriceState::observed_bid(dec!(101), now),
        shares: dec!(10),
        cost_usd: dec!(1000),
        was_maker_entry: true,
        entry_fee_pct: dec!(5),
        entry_role: OrderRole::Pending,
        exit_role: OrderRole::Pending,
        direction: SignalDirection::Up,
        target_exit_price: None,
        entered_at_ms: now,
        expires_at_ms: now + 3_600_000,
        account_id: AccountId::from("alice"),
        venue: "kalshi".into(),
        partner_token_id: "partner".into(),
        last_book_ts: now,
        round_duration_sec: 0,
        round_slot: 0,
        state: ExitState::new(dec!(100), now),
        flows: CashFlows::default(),
        entry_thesis: None,
    };
    assert!(store.save_positions(std::slice::from_ref(&pos)).unwrap());

    let rows: Vec<(String, String, i64)> = store
        .risk
        .db()
        .with_connection(|conn| -> rusqlite::Result<Vec<(String, String, i64)>> {
            let mut stmt = conn.prepare(
                "SELECT account_id, position_id, open FROM positions ORDER BY position_id",
            )?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .unwrap();
    assert_eq!(
        rows,
        vec![
            ("alice".to_string(), "a1".to_string(), 1),
            ("alice".to_string(), "old".to_string(), 0),
        ],
        "official columns, historical closed row preserved, new row open=1"
    );
    let payload: String = store
            .risk
            .db()
            .with_connection(|conn| {
                conn.query_row(
                    "SELECT payload_json FROM positions WHERE account_id = 'alice' AND position_id = 'a1'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap();
    let back: OpenPosition = serde_json::from_str(&payload).unwrap();
    assert_eq!(back.id, "a1");
    assert_eq!(back.account_id, AccountId::from("alice"));
    assert_eq!(back.mark(), Some(dec!(101)));

    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

/// The arb legs: the single-row upsert and the clear.
#[test]
fn arb_config_upserts_and_clears() {
    let (store, dir) = temp_store();
    store
        .save_arb_config(&CrossVenueArbConfig {
            leg_a_venue: "kalshi".into(),
            leg_a_account: "paper".into(),
            leg_b_venue: "polymarket".into(),
            leg_b_account: "paper".into(),
            pairs: vec!["BTC".into()],
            round_duration_sec: None,
        })
        .unwrap();
    let pairs_json: String = store
        .risk
        .db()
        .with_connection(|conn| {
            conn.query_row("SELECT pairs_json FROM arb_pairs WHERE id = 1", [], |r| {
                r.get(0)
            })
        })
        .unwrap();
    assert_eq!(pairs_json, "[\"BTC\"]");
    store.clear_arb_config().unwrap();
    let left: i64 = store
        .risk
        .db()
        .with_connection(|conn| conn.query_row("SELECT COUNT(*) FROM arb_pairs", [], |r| r.get(0)))
        .unwrap();
    assert_eq!(left, 0);
    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

/// put_setting: `Some(value)` upserts and reads back; `None` sweeps the
/// key (reads back as None = inherit the globals); and writing account A
/// never touches account B — the row lands under the AccountScope account,
/// never a guessed id (#1221/#1223 bug class).
#[test]
fn put_setting_upsert_sweep_and_account_isolation() {
    let (store, dir) = temp_store();
    let alice = crate::account::AccountId::from("alice");
    let bob = crate::account::AccountId::from("bob");

    assert!(
        matches!(
            store.put_setting(AccountScope::new(&alice), "round.duration_sec", Some("300")),
            Ok(WriteOutcome::Persisted)
        ),
        "put_setting(Some) must report Persisted"
    );
    let got = store
        .risk
        .db()
        .with_connection(|conn| crate::db::account_setting_get(conn, "alice", "round.duration_sec"))
        .unwrap();
    assert_eq!(got.as_deref(), Some("300"));

    // Repeat upsert overwrites (no duplicate row).
    store
        .put_setting(AccountScope::new(&alice), "round.duration_sec", Some("900"))
        .unwrap();
    let got = store
        .risk
        .db()
        .with_connection(|conn| crate::db::account_setting_get(conn, "alice", "round.duration_sec"))
        .unwrap();
    assert_eq!(got.as_deref(), Some("900"));

    // None sweeps the key: gone = inherit the globals.
    store
        .put_setting(AccountScope::new(&alice), "round.duration_sec", None)
        .unwrap();
    let got = store
        .risk
        .db()
        .with_connection(|conn| crate::db::account_setting_get(conn, "alice", "round.duration_sec"))
        .unwrap();
    assert_eq!(got, None, "swept key must read back as None");

    // Cross-account isolation: bob's write never resurrects/touches alice's row.
    store
        .put_setting(AccountScope::new(&bob), "round.duration_sec", Some("100"))
        .unwrap();
    let got_bob = store
        .risk
        .db()
        .with_connection(|conn| crate::db::account_setting_get(conn, "bob", "round.duration_sec"))
        .unwrap();
    assert_eq!(got_bob.as_deref(), Some("100"));
    let got_alice = store
        .risk
        .db()
        .with_connection(|conn| crate::db::account_setting_get(conn, "alice", "round.duration_sec"))
        .unwrap();
    assert_eq!(got_alice, None, "alice's row stays swept after bob's write");

    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

/// The credentials domain refuses with a typed error when the master key
/// is missing (操作者裁决 2026-11-14：写入面是加密的 kernel_meta 行；无键
/// 是诚实的 NotAuthenticated，绝不静默明文）。
#[test]
fn credentials_refuse_with_a_typed_error() {
    let _lock = crate::db::credentials::ENV_LOCK
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    // Deterministic: strip the var for the open + write, restore after.
    struct Restore(Option<String>);
    impl Drop for Restore {
        fn drop(&mut self) {
            unsafe {
                match &self.0 {
                    Some(v) => std::env::set_var(crate::db::credentials::MASTER_KEY_ENV, v),
                    None => std::env::remove_var(crate::db::credentials::MASTER_KEY_ENV),
                }
            }
        }
    }
    let saved = std::env::var(crate::db::credentials::MASTER_KEY_ENV).ok();
    unsafe { std::env::remove_var(crate::db::credentials::MASTER_KEY_ENV) };
    let _restore = Restore(saved);

    let (store, dir) = temp_store();
    let err = store
        .save_credentials(
            &BTreeMap::from([("KALSHI_API_KEY".to_string(), "k".to_string())]),
            &[],
        )
        .unwrap_err();
    assert_eq!(err.code, CoreErrorCode::NotAuthenticated);
    assert!(
        err.message.contains("BLITZKRIEG_DB_KEY"),
        "the refusal names the master key, never a value: {err}"
    );
    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

/// The open is the constructor: an unopenable path is an error (the
/// fail-closed posture — no store-without-a-database state exists).
#[test]
fn open_failure_is_an_error() {
    // A path whose parent is a regular FILE can never be created.
    let dir =
        std::env::temp_dir().join(format!("bk-sqlite-store-open-fail-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let blocker = dir.join("not-a-dir");
    std::fs::write(&blocker, b"x").unwrap();
    assert!(SqliteStore::open(blocker.join("store.sqlite")).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}
