#![cfg(test)]

use super::*;

use crate::service::Core;
use blitzkrieg_market_api::net::now_ms;
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::Mutex as AsyncMutex;

// ── #353: the WebUI backtest surface, at the wire ────────────────────────

/// Like [`rpc`], but the caller holds the job registry — the six backtest
/// arms all front ONE shared registry, and a test pinning submission-time
/// validation must hand in the same instance (with its pinned dataset
/// root), not a fresh one per call.
#[allow(clippy::too_many_arguments)]
async fn rpc_jobs(
    core: &Arc<AsyncMutex<Core>>,
    registry: &crate::market::registry::MarketPluginRegistry,
    peer: &PeerAuth,
    jobs: &Arc<crate::backtest_jobs::BacktestJobs>,
    id: u32,
    method: &str,
    params: &str,
) -> Value {
    let line = format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"{method}","params":{params}}}"#);
    let update_state = Arc::new(crate::ipc::version::UpdateState::new(false, false));
    let host: Arc<dyn blitzkrieg_market_api::MarketHost> =
        Arc::new(crate::market::host::CoreHost::new(core.clone()));
    let data_plane = DataPlaneRuntime {
        feed_ws_enabled: false,
        discovery_enabled: false,
        discovery_assets: Vec::new(),
        discovery_round_duration_sec: 0,
        discovery_mounted: std::sync::Arc::new(std::sync::Mutex::new(Default::default())),
        soft_unloaded_polling_instances: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(
            0,
        )),
        feed_reuse: None,
        last_dropped_batches: std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::BTreeMap::new(),
        )),
    };
    let mut session = SessionState::default();
    serde_json::from_str(
        &handle_line(
            core,
            registry,
            line,
            peer,
            &update_state,
            jobs,
            &host,
            &data_plane,
            &mut session,
        )
        .await,
    )
    .expect("every reply is one JSON object")
}

/// The six arms are wired to the registry through the REAL entry point:
/// list answers the envelope, the read trio name unknown jobs, run/pull
/// validate at the wire (a refusal here is a JSON-RPC error with the
/// actionable message, and NO job exists behind it).
#[tokio::test]
async fn the_backtest_surface_answers_at_the_wire() {
    let (core, registry, peer) = hot_reload_fixture().await;
    let dir = std::env::temp_dir().join(format!("bk-ipc-jobs-{}-{}", std::process::id(), now_ms()));
    std::fs::create_dir_all(&dir).expect("scratch root");
    let jobs = Arc::new(crate::backtest_jobs::BacktestJobs::with_root(dir.clone()));

    // list: an empty root is a valid, empty envelope — not an error.
    let list = rpc_jobs(
        &core,
        &registry,
        &peer,
        &jobs,
        1,
        method::BACKTEST_ONCHAIN_LIST,
        "{}",
    )
    .await;
    assert!(list.get("error").is_none(), "list answers: {list}");
    assert!(list["result"]["datasets"].is_array(), "{list}");

    // run: an archive outside the dataset root is refused BY NAME at the
    // wire — and no job was created behind the refusal.
    let run = rpc_jobs(
        &core,
        &registry,
        &peer,
        &jobs,
        2,
        method::BACKTEST_RUN,
        r#"{"archive":"/etc/passwd"}"#,
    )
    .await;
    assert!(
        run["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("not a dataset")),
        "the refusal names the boundary: {run}"
    );

    // The read trio on a job id that never existed: named JSON-RPC errors.
    for (id, m) in [
        (3, method::BACKTEST_STATUS),
        (4, method::BACKTEST_RESULT),
        (5, method::BACKTEST_EXPORT),
    ] {
        let v = rpc_jobs(&core, &registry, &peer, &jobs, id, m, r#"{"id":"bt-9999"}"#).await;
        assert!(
            v["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("unknown job")),
            "{m} names the unknown job: {v}"
        );
    }

    // pull: a malformed wallet is refused with the actionable message.
    let pull = rpc_jobs(
        &core,
        &registry,
        &peer,
        &jobs,
        6,
        method::BACKTEST_ONCHAIN_PULL,
        r#"{"wallet":"0xabc","start":"2026-01-01","end":"2026-01-02"}"#,
    )
    .await;
    assert!(
        pull["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("0x")),
        "the refusal names the wallet shape: {pull}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn backtest_run_uses_active_display_account_exit_policy() {
    use rust_decimal_macros::dec;

    let (core, registry, peer) = hot_reload_fixture().await;
    {
        let mut c = core.lock().await;
        let custom = crate::exit_policy::ExitConfig {
            holder_stop_pct: dec!(53),
            stop_loss_pct: dec!(17),
            floor_stop_price: dec!(0.19),
            ..Default::default()
        };
        let display_id = c.accounts().display_id().to_string();
        c.config_mut()
            .positions
            .account_exit
            .insert(display_id, custom);
    }

    let dir = std::env::temp_dir().join(format!(
        "bk-ipc-exit-ssot-{}-{}",
        std::process::id(),
        now_ms()
    ));
    std::fs::create_dir_all(&dir).expect("scratch root");
    let archive_path = dir.join("sample.jsonl");
    let sample_event = serde_json::json!({
        "at": 1_700_000_000_000_i64,
        "event": {
            "type": "spot",
            "asset": "BTC",
            "price": "90000",
            "timestampMs": 1_700_000_000_000_i64
        }
    });
    std::fs::write(&archive_path, format!("{sample_event}\n")).expect("write archive");

    let jobs = Arc::new(crate::backtest_jobs::BacktestJobs::with_root(dir.clone()));
    let params = serde_json::json!({
        "archive": archive_path.to_string_lossy(),
        "mode": "mine",
        "strategies": [],
    })
    .to_string();
    let run = rpc_jobs(
        &core,
        &registry,
        &peer,
        &jobs,
        1,
        method::BACKTEST_RUN,
        &params,
    )
    .await;
    assert!(run.get("error").is_none(), "backtest.run accepted: {run}");
    let job_id = run["result"]["jobId"]
        .as_str()
        .expect("jobId returned")
        .to_string();

    // Poll until background blocking job finishes.
    let mut result_doc = None;
    for _ in 0..100 {
        let st = rpc_jobs(
            &core,
            &registry,
            &peer,
            &jobs,
            2,
            method::BACKTEST_STATUS,
            &format!(r#"{{"id":"{job_id}"}}"#),
        )
        .await;
        if st["result"]["state"] == "done" {
            result_doc = Some(st["result"]["result"].clone());
            break;
        }
        assert_ne!(st["result"]["state"], "failed", "job failed: {st}");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let doc = result_doc.expect("backtest job finished");
    let ep = &doc["report"]["exitPolicy"];
    assert_eq!(
        ep["holderStopPct"].as_f64(),
        Some(53.0),
        "report uses panel holderStopPct: {ep}"
    );
    assert_eq!(
        ep["stopLossPct"].as_f64(),
        Some(17.0),
        "report uses panel stopLossPct: {ep}"
    );
    assert_eq!(
        ep["floorStopPrice"].as_f64(),
        Some(0.19),
        "report uses panel floorStopPrice: {ep}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
