//! `POST /books` with transport compression and a wire-byte meter.
//!
//! The order-book poll is the feed's only bulk download. The SDK's client
//! sends it uncompressed and hides the response size, so the poll loop uses
//! this small fetcher instead. It keeps the SDK's request and response types
//! and the SDK's default headers, and adds two things:
//!
//! * `Accept-Encoding: gzip`. The CLOB answers with `Content-Encoding: gzip`
//!   (an 8-token `POST /books` sample: 40,316 bytes plain, 7,026 gzipped).
//!   The body is inflated here; a venue that answers plain is read as plain.
//! * The body size as it came off the wire and after inflating, so the
//!   feed's bandwidth is a measured number instead of an estimate.
//!
//! Proxy handling is unchanged: like the SDK's own client, this one uses the
//! process environment's proxies. Automatic decompression is switched off on
//! the client (`no_gzip`) so the byte count stays the wire count even if
//! another crate turns reqwest's `gzip` feature on.

use polymarket_client_sdk_v2::clob::types::request::OrderBookSummaryRequest;
use polymarket_client_sdk_v2::clob::types::response::OrderBookSummaryResponse;
use reqwest::header::{
    ACCEPT, ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_TYPE, HeaderMap, HeaderValue, USER_AGENT,
};
use std::io::Read;

/// Why a poll produced no books.
#[derive(Debug)]
pub(crate) enum FetchError {
    /// The venue answered with a non-2xx status.
    Status { code: u16, body: String },
    /// The request did not complete (connect, TLS, reset, read).
    Transport(String),
    /// The body could not be inflated or did not parse as books.
    Decode(String),
}

impl FetchError {
    /// The venue's rate limiter refused the request (HTTP 429).
    pub(crate) fn is_rate_limited(&self) -> bool {
        matches!(self, FetchError::Status { code: 429, .. })
    }
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FetchError::Status { code, body } => {
                write!(f, "POST /books status {code}: {body}")
            }
            FetchError::Transport(e) => write!(f, "POST /books transport: {e}"),
            FetchError::Decode(e) => write!(f, "POST /books decode: {e}"),
        }
    }
}

/// One successful poll.
pub(crate) struct Fetched {
    pub books: Vec<OrderBookSummaryResponse>,
    /// Body bytes as received (compressed when the venue compressed).
    pub wire_bytes: u64,
    /// Body bytes after inflating (the JSON the parser read).
    pub decoded_bytes: u64,
}

/// A `POST /books` (+ `GET /time`) client. Cheap to rebuild: a fresh one is a
/// fresh connection pool, which is how the poll loop drops a wedged keep-alive.
pub(crate) struct BooksClient {
    http: reqwest::Client,
    url: String,
    time_url: String,
}

impl BooksClient {
    pub(crate) fn new(host: &str) -> Result<Self, String> {
        // The SDK's default headers, plus the compression offer.
        let mut headers = HeaderMap::new();
        headers.insert(USER_AGENT, HeaderValue::from_static("rs_clob_client"));
        headers.insert(ACCEPT, HeaderValue::from_static("*/*"));
        headers.insert("Connection", HeaderValue::from_static("keep-alive"));
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip"));
        let http = crate::proxy::apply_reqwest(reqwest::Client::builder())?
            .http1_only()
            .connect_timeout(std::time::Duration::from_secs(4))
            .timeout(std::time::Duration::from_secs(8))
            .pool_idle_timeout(std::time::Duration::from_secs(15))
            .tcp_keepalive(std::time::Duration::from_secs(15))
            .default_headers(headers)
            .no_gzip()
            .build()
            .map_err(|e| e.to_string())?;
        let base = reqwest::Url::parse(host).map_err(|e| format!("bad CLOB url {host}: {e}"))?;
        let url = base
            .join("books")
            .map_err(|e| format!("bad CLOB url {host}: {e}"))?;
        let time_url = base
            .join("time")
            .map_err(|e| format!("bad CLOB url {host}: {e}"))?;
        Ok(Self {
            http,
            url: url.to_string(),
            time_url: time_url.to_string(),
        })
    }

    /// Probe `GET /time` for the venue's integer Unix epoch seconds.
    pub(crate) async fn server_time(&self) -> Result<i64, FetchError> {
        let response = self
            .http
            .get(&self.time_url)
            .send()
            .await
            .map_err(|e| FetchError::Transport(e.to_string()))?;
        let status = response.status();
        let gzipped = response
            .headers()
            .get(CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("gzip"));
        let raw = response
            .bytes()
            .await
            .map_err(|e| FetchError::Transport(e.to_string()))?;
        if !status.is_success() {
            let text = if gzipped {
                inflate(&raw).unwrap_or_else(|_| raw.to_vec())
            } else {
                raw.to_vec()
            };
            return Err(FetchError::Status {
                code: status.as_u16(),
                body: String::from_utf8_lossy(&text).into_owned(),
            });
        }
        let body = if gzipped {
            inflate(&raw)?
        } else {
            raw.to_vec()
        };
        let text = String::from_utf8_lossy(&body);
        text.trim()
            .parse::<i64>()
            .map_err(|e| FetchError::Decode(format!("GET /time parse {text:?}: {e}")))
    }

    pub(crate) async fn order_books(
        &self,
        requests: &[OrderBookSummaryRequest],
    ) -> Result<Fetched, FetchError> {
        let response = self
            .http
            .post(&self.url)
            .json(requests)
            .send()
            .await
            .map_err(|e| FetchError::Transport(e.to_string()))?;
        let status = response.status();
        let gzipped = response
            .headers()
            .get(CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("gzip"));
        let raw = response
            .bytes()
            .await
            .map_err(|e| FetchError::Transport(e.to_string()))?;
        let wire_bytes = raw.len() as u64;
        if !status.is_success() {
            // The status is the error; an unreadable error body must not mask it.
            let text = if gzipped {
                inflate(&raw).unwrap_or_else(|_| raw.to_vec())
            } else {
                raw.to_vec()
            };
            return Err(FetchError::Status {
                code: status.as_u16(),
                body: String::from_utf8_lossy(&text).into_owned(),
            });
        }
        let body = if gzipped {
            inflate(&raw)?
        } else {
            raw.to_vec()
        };
        let decoded_bytes = body.len() as u64;
        let books = serde_json::from_slice::<Vec<OrderBookSummaryResponse>>(&body)
            .map_err(|e| FetchError::Decode(e.to_string()))?;
        Ok(Fetched {
            books,
            wire_bytes,
            decoded_bytes,
        })
    }
}

fn inflate(raw: &[u8]) -> Result<Vec<u8>, FetchError> {
    let mut out = Vec::with_capacity(raw.len().saturating_mul(6));
    flate2::read::GzDecoder::new(raw)
        .read_to_end(&mut out)
        .map_err(|e| FetchError::Decode(format!("gzip: {e}")))?;
    Ok(out)
}

/// Rolling bandwidth tally for one poll loop.
///
/// Reported once per [`BandwidthMeter::REPORT_EVERY_MS`] as one log line, so
/// the meter itself adds a line a minute, not a line a poll.
pub(crate) struct BandwidthMeter {
    label: &'static str,
    window_start_ms: i64,
    polls: u64,
    wire: u64,
    decoded: u64,
    total_wire: u64,
}

impl BandwidthMeter {
    pub(crate) const REPORT_EVERY_MS: i64 = 60_000;

    pub(crate) fn new(label: &'static str, now_ms: i64) -> Self {
        Self {
            label,
            window_start_ms: now_ms,
            polls: 0,
            wire: 0,
            decoded: 0,
            total_wire: 0,
        }
    }

    /// Count one poll; returns the report line when a window has closed.
    pub(crate) fn record(&mut self, wire: u64, decoded: u64, now_ms: i64) -> Option<String> {
        self.polls += 1;
        self.wire += wire;
        self.decoded += decoded;
        self.total_wire += wire;
        let elapsed = now_ms - self.window_start_ms;
        if elapsed < Self::REPORT_EVERY_MS {
            return None;
        }
        let per_day = self.wire.saturating_mul(86_400_000) / elapsed.max(1) as u64;
        let line = format!(
            "poly rest bandwidth feed={} window_ms={elapsed} polls={} wire_bytes={} \
             decoded_bytes={} est_wire_bytes_per_day={per_day} total_wire_bytes={}",
            self.label, self.polls, self.wire, self.decoded, self.total_wire
        );
        self.window_start_ms = now_ms;
        self.polls = 0;
        self.wire = 0;
        self.decoded = 0;
        Some(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_meter_reports_once_per_window_and_keeps_the_running_total() {
        let mut m = BandwidthMeter::new("live", 0);
        assert_eq!(m.record(1_000, 5_000, 10_000), None);
        assert_eq!(m.record(1_000, 5_000, 30_000), None);
        let line = m.record(1_000, 5_000, 60_000).expect("window closed");
        assert_eq!(
            line,
            "poly rest bandwidth feed=live window_ms=60000 polls=3 wire_bytes=3000 \
             decoded_bytes=15000 est_wire_bytes_per_day=4320000 total_wire_bytes=3000"
        );
        assert_eq!(m.record(500, 900, 70_000), None, "a new window started");
        let line = m.record(500, 900, 120_000).expect("second window");
        assert!(line.contains("polls=2 wire_bytes=1000"), "{line}");
        assert!(line.contains("total_wire_bytes=4000"), "{line}");
    }

    #[test]
    fn a_429_is_the_only_rate_limit() {
        let limited = FetchError::Status {
            code: 429,
            body: String::new(),
        };
        let other = FetchError::Status {
            code: 503,
            body: String::new(),
        };
        assert!(limited.is_rate_limited());
        assert!(!other.is_rate_limited());
        assert!(!FetchError::Transport("reset".into()).is_rate_limited());
    }

    #[test]
    fn the_books_url_joins_with_or_without_a_trailing_slash() {
        let a = BooksClient::new("http://127.0.0.1:9").unwrap();
        let b = BooksClient::new("http://127.0.0.1:9/").unwrap();
        assert_eq!(a.url, "http://127.0.0.1:9/books");
        assert_eq!(b.url, "http://127.0.0.1:9/books");
    }

    #[test]
    fn a_corrupt_gzip_body_is_a_decode_error() {
        let e = inflate(b"not gzip").unwrap_err();
        assert!(matches!(e, FetchError::Decode(_)), "{e}");
    }
}
