//! Background clock-skew probe against Polymarket CLOB `/time`.

use super::REQUEST_TIMEOUT_MS;
use blitzkrieg_bk_contract::net::now_ms;
use std::time::Duration;

/// Periodically probe `GET /time` on the CLOB host to keep [`crate::clock_guard::CLOCK_GUARD`]
/// calibrated against true venue wall-clock time, independent of quiet orderbook
/// mutation timestamps (`book.timestamp`).
pub(super) async fn clock_probe_loop(host: String) {
    let client = match crate::books_fetch::BooksClient::new(&host) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e, "clock probe client init failed");
            return;
        }
    };
    let interval = Duration::from_millis(crate::clock_guard::CLOCK_PROBE_INTERVAL_MS as u64);
    loop {
        let sent_ms = now_ms();
        match tokio::time::timeout(
            Duration::from_millis(REQUEST_TIMEOUT_MS),
            client.server_time(),
        )
        .await
        {
            Ok(Ok(server_s)) => {
                let recv_ms = now_ms();
                let rtt_ms = recv_ms.saturating_sub(sent_ms).max(0);
                let offset =
                    crate::clock_guard::offset_from_server_time(sent_ms, recv_ms, server_s);
                crate::clock_guard::CLOCK_GUARD.record_probe(offset, rtt_ms);
            }
            Ok(Err(e)) => {
                tracing::debug!(error = %e, "periodic /time clock probe failed");
            }
            Err(_) => {
                tracing::debug!(
                    timeout_ms = REQUEST_TIMEOUT_MS,
                    "periodic /time clock probe timed out"
                );
            }
        }
        tokio::time::sleep(interval).await;
    }
}
