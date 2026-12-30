//! Compact lossless binary replay corpus (`.bkbin`, format `BKBIN001`).
//!
//! Eliminates JSON parsing, decimal-string parsing, and repeated 78-byte token
//! ID copies on the replay hot path:
//! - Magic header: `b"BKBIN001"` (8 bytes).
//! - Inline append-only string intern table (`TAG_INTERN = 0`): first sighting
//!   of a `token_id` or `asset` writes `(id: u32, len: u16, utf8)`; subsequent
//!   events reference it by its 4-byte `u32` ID.
//! - Lossless compact `Decimal` (`scale: u8` + zigzag LEB128 `i128` mantissa),
//!   preserving exact scale and mantissa bit-for-bit while shrinking typical
//!   quote levels to 2–4 bytes.
//! - Rare complex variants (`RoundMarkets`, `UnifiedMapping`) carry length-
//!   prefixed JSON bytes so schema evolution stays automatic.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread::JoinHandle;

use blitzkrieg_market_api::Side;
use rust_decimal::Decimal;

use crate::events::{BatchBook, CashflowKind, DataEvent, event_at_ms};
use crate::market::CryptoMarket;
use crate::replay::{DataSource, ReplaySource, SourceStats, TimedEvent};

pub const BKBIN_MAGIC: &[u8; 8] = b"BKBIN001";
const IO_BUF_BYTES: usize = 256 * 1024;

const TAG_INTERN: u8 = 0;
const TAG_BOOK: u8 = 1;
const TAG_BOOKS: u8 = 2;
const TAG_TOP: u8 = 3;
const TAG_SPOT: u8 = 4;
const TAG_ROUND: u8 = 5;
const TAG_TRADE: u8 = 6;
const TAG_ROUND_END: u8 = 7;
const TAG_RESOLUTION: u8 = 8;
const TAG_CASHFLOW: u8 = 9;
const TAG_UNIFIED: u8 = 10;

/// Returns `true` if `path` has a `.bkbin` extension or starts with `BKBIN001`.
pub fn is_bkbin_file(path: &Path) -> bool {
    if path.extension().and_then(|e| e.to_str()) == Some("bkbin") {
        return true;
    }
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 8];
    f.read_exact(&mut magic).is_ok() && &magic == BKBIN_MAGIC
}

/// Statistics returned by [`convert_jsonl_to_bkbin`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BkBinConvertStats {
    pub events: u64,
    pub malformed_lines: u64,
    pub spot_events: u64,
    pub jsonl_bytes: u64,
    pub bkbin_bytes: u64,
}

/// Streaming writer for `.bkbin` replay corpora.
pub struct BkBinWriter<W: Write> {
    out: W,
    intern: HashMap<String, u32>,
    next_id: u32,
    events: u64,
    bytes: u64,
}

impl BkBinWriter<BufWriter<File>> {
    pub fn create(path: &Path) -> io::Result<Self> {
        let file = File::create(path)?;
        Self::new(BufWriter::with_capacity(IO_BUF_BYTES, file))
    }
}

impl<W: Write> BkBinWriter<W> {
    pub fn new(mut out: W) -> io::Result<Self> {
        out.write_all(BKBIN_MAGIC)?;
        Ok(Self {
            out,
            intern: HashMap::new(),
            next_id: 0,
            events: 0,
            bytes: BKBIN_MAGIC.len() as u64,
        })
    }

    pub fn events_written(&self) -> u64 {
        self.events
    }

    pub fn bytes_written(&self) -> u64 {
        self.bytes
    }

    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        self.out.write_all(data)?;
        self.bytes += data.len() as u64;
        Ok(())
    }

    fn write_u8(&mut self, v: u8) -> io::Result<()> {
        self.write_all(&[v])
    }

    fn write_u16(&mut self, v: u16) -> io::Result<()> {
        self.write_all(&v.to_le_bytes())
    }

    fn write_u32(&mut self, v: u32) -> io::Result<()> {
        self.write_all(&v.to_le_bytes())
    }

    fn write_i64(&mut self, v: i64) -> io::Result<()> {
        self.write_all(&v.to_le_bytes())
    }

    fn write_dec(&mut self, d: Decimal) -> io::Result<()> {
        // Lossless compact encoding: 1-byte scale (0..=28) + zigzag LEB128 mantissa.
        // Typical book prices like 0.99 take 2 bytes instead of 16.
        self.write_u8(d.scale() as u8)?;
        let m = d.mantissa();
        let mut zz = ((m << 1) ^ (m >> 127)) as u128;
        let mut buf = [0u8; 19];
        let mut n = 0usize;
        loop {
            let mut b = (zz & 0x7f) as u8;
            zz >>= 7;
            if zz != 0 {
                b |= 0x80;
            }
            buf[n] = b;
            n += 1;
            if zz == 0 {
                break;
            }
        }
        self.write_all(&buf[..n])
    }

    fn write_opt_dec(&mut self, d: Option<Decimal>) -> io::Result<()> {
        match d {
            None => self.write_u8(0),
            Some(v) => {
                self.write_u8(1)?;
                self.write_dec(v)
            }
        }
    }

    fn intern_id(&mut self, s: &str) -> io::Result<u32> {
        if let Some(&id) = self.intern.get(s) {
            return Ok(id);
        }
        let len = u16::try_from(s.len()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "interned string > 65535 bytes")
        })?;
        let id = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "intern table overflow"))?;
        self.write_u8(TAG_INTERN)?;
        self.write_u32(id)?;
        self.write_u16(len)?;
        self.write_all(s.as_bytes())?;
        self.intern.insert(s.to_string(), id);
        Ok(id)
    }

    fn write_levels(&mut self, levels: &[(Decimal, Decimal)]) -> io::Result<()> {
        let len = u32::try_from(levels.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "level count overflow"))?;
        self.write_u32(len)?;
        for (p, s) in levels {
            self.write_dec(*p)?;
            self.write_dec(*s)?;
        }
        Ok(())
    }

    fn write_json_blob<T: serde::Serialize>(&mut self, val: &T) -> io::Result<()> {
        let json = serde_json::to_vec(val)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
        let len = u32::try_from(json.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "json blob overflow"))?;
        self.write_u32(len)?;
        self.write_all(&json)
    }

    pub fn write_event(&mut self, ev: &DataEvent) -> io::Result<()> {
        match ev {
            DataEvent::Book {
                token_id,
                bids,
                asks,
                now_ms,
            } => {
                let tid = self.intern_id(token_id)?;
                self.write_u8(TAG_BOOK)?;
                self.write_i64(*now_ms)?;
                self.write_u32(tid)?;
                self.write_levels(bids)?;
                self.write_levels(asks)?;
            }
            DataEvent::Books { books, now_ms } => {
                let mut ids = Vec::with_capacity(books.len());
                for (tok, _, _) in books {
                    ids.push(self.intern_id(tok)?);
                }
                let count = u32::try_from(books.len())
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "books overflow"))?;
                self.write_u8(TAG_BOOKS)?;
                self.write_i64(*now_ms)?;
                self.write_u32(count)?;
                for ((_, bids, asks), tid) in books.iter().zip(ids.into_iter()) {
                    self.write_u32(tid)?;
                    self.write_levels(bids)?;
                    self.write_levels(asks)?;
                }
            }
            DataEvent::TopOfBook {
                token_id,
                best_bid,
                best_ask,
                now_ms,
            } => {
                let tid = self.intern_id(token_id)?;
                self.write_u8(TAG_TOP)?;
                self.write_i64(*now_ms)?;
                self.write_u32(tid)?;
                self.write_opt_dec(*best_bid)?;
                self.write_opt_dec(*best_ask)?;
            }
            DataEvent::Spot {
                asset,
                price,
                now_ms,
                trade_time,
            } => {
                let aid = self.intern_id(asset)?;
                self.write_u8(TAG_SPOT)?;
                self.write_i64(*now_ms)?;
                self.write_u32(aid)?;
                self.write_dec(*price)?;
                match trade_time {
                    None => self.write_u8(0)?,
                    Some(t) => {
                        self.write_u8(1)?;
                        self.write_i64(*t)?;
                    }
                }
            }
            DataEvent::RoundMarkets { markets, now_ms } => {
                self.write_u8(TAG_ROUND)?;
                self.write_i64(*now_ms)?;
                self.write_json_blob(markets)?;
            }
            DataEvent::Trade {
                token_id,
                side,
                price,
                size,
                now_ms,
            } => {
                let tid = self.intern_id(token_id)?;
                self.write_u8(TAG_TRADE)?;
                self.write_i64(*now_ms)?;
                self.write_u32(tid)?;
                self.write_u8(match side {
                    Side::Buy => 0,
                    Side::Sell => 1,
                })?;
                self.write_dec(*price)?;
                self.write_dec(*size)?;
            }
            DataEvent::RoundEnd { now_ms } => {
                self.write_u8(TAG_ROUND_END)?;
                self.write_i64(*now_ms)?;
            }
            DataEvent::Resolution {
                condition_id,
                payouts,
                neg_risk,
                now_ms,
            } => {
                let cid = self.intern_id(condition_id)?;
                let mut pids = Vec::with_capacity(payouts.len());
                for (tok, _) in payouts {
                    pids.push(self.intern_id(tok)?);
                }
                let count = u32::try_from(payouts.len())
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "payouts overflow"))?;
                self.write_u8(TAG_RESOLUTION)?;
                self.write_i64(*now_ms)?;
                self.write_u32(cid)?;
                self.write_u8(u8::from(*neg_risk))?;
                self.write_u32(count)?;
                for ((_, pay), tid) in payouts.iter().zip(pids.into_iter()) {
                    self.write_u32(tid)?;
                    self.write_dec(*pay)?;
                }
            }
            DataEvent::Cashflow {
                which,
                amount_usd,
                now_ms,
            } => {
                self.write_u8(TAG_CASHFLOW)?;
                self.write_i64(*now_ms)?;
                self.write_u8(match which {
                    CashflowKind::Rebate => 0,
                    CashflowKind::Reward => 1,
                })?;
                self.write_dec(*amount_usd)?;
            }
            DataEvent::UnifiedMapping { event, now_ms } => {
                self.write_u8(TAG_UNIFIED)?;
                self.write_i64(*now_ms)?;
                self.write_json_blob(event)?;
            }
        }
        self.events += 1;
        Ok(())
    }

    pub fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

/// Convert a JSONL replay archive into a lossless `.bkbin` binary corpus.
pub fn convert_jsonl_to_bkbin(src_path: &Path, dst_path: &Path) -> io::Result<BkBinConvertStats> {
    let jsonl_bytes = std::fs::metadata(src_path)?.len();
    let mut src = ReplaySource::open(src_path)?;
    let mut writer = BkBinWriter::create(dst_path)?;
    while let Some(te) = src.next_event() {
        writer.write_event(&te.event)?;
    }
    writer.flush()?;
    let st = src.stats();
    Ok(BkBinConvertStats {
        events: writer.events_written(),
        malformed_lines: st.malformed_lines,
        spot_events: st.spot_events,
        jsonl_bytes,
        bkbin_bytes: writer.bytes_written(),
    })
}

/// Streaming reader for `.bkbin` binary replay corpora.
pub struct BkBinSource {
    path: PathBuf,
    reader: BufReader<File>,
    intern: Vec<String>,
    scratch: Vec<u8>,
    events: u64,
    out_of_order: u64,
    spots: u64,
    last_at_ms: Option<i64>,
    eof: bool,
}

impl BkBinSource {
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        let mut reader = BufReader::with_capacity(IO_BUF_BYTES, file);
        let mut magic = [0u8; 8];
        reader.read_exact(&mut magic)?;
        if &magic != BKBIN_MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("bad bkbin magic header in {}", path.display()),
            ));
        }
        Ok(Self {
            path: path.to_path_buf(),
            reader,
            intern: Vec::with_capacity(1024),
            scratch: Vec::with_capacity(4096),
            events: 0,
            out_of_order: 0,
            spots: 0,
            last_at_ms: None,
            eof: false,
        })
    }

    fn read_tag(&mut self) -> io::Result<Option<u8>> {
        let mut b = [0u8; 1];
        match self.reader.read_exact(&mut b) {
            Ok(()) => Ok(Some(b[0])),
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn read_u8(&mut self) -> io::Result<u8> {
        let mut b = [0u8; 1];
        self.reader.read_exact(&mut b)?;
        Ok(b[0])
    }

    fn read_u16(&mut self) -> io::Result<u16> {
        let mut b = [0u8; 2];
        self.reader.read_exact(&mut b)?;
        Ok(u16::from_le_bytes(b))
    }

    fn read_u32(&mut self) -> io::Result<u32> {
        let mut b = [0u8; 4];
        self.reader.read_exact(&mut b)?;
        Ok(u32::from_le_bytes(b))
    }

    fn read_i64(&mut self) -> io::Result<i64> {
        let mut b = [0u8; 8];
        self.reader.read_exact(&mut b)?;
        Ok(i64::from_le_bytes(b))
    }

    fn read_dec(&mut self) -> io::Result<Decimal> {
        let scale = self.read_u8()? as u32;
        if scale > 28 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("decimal scale out of range: {scale}"),
            ));
        }
        let mut zz: u128 = 0;
        let mut shift: u32 = 0;
        loop {
            let b = self.read_u8()?;
            zz |= ((b & 0x7f) as u128) << shift;
            if b & 0x80 == 0 {
                break;
            }
            shift += 7;
            if shift > 126 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "decimal varint overflow",
                ));
            }
        }
        let m = ((zz >> 1) as i128) ^ (-((zz & 1) as i128));
        Ok(Decimal::from_i128_with_scale(m, scale))
    }

    fn read_opt_dec(&mut self) -> io::Result<Option<Decimal>> {
        match self.read_u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.read_dec()?)),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("bad opt_dec flag {other}"),
            )),
        }
    }

    fn lookup_intern(&self, id: u32) -> io::Result<String> {
        self.intern.get(id as usize).cloned().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unknown intern id {id}"),
            )
        })
    }

    fn read_levels(&mut self) -> io::Result<Vec<(Decimal, Decimal)>> {
        let count = self.read_u32()? as usize;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            let p = self.read_dec()?;
            let s = self.read_dec()?;
            out.push((p, s));
        }
        Ok(out)
    }

    fn read_json_blob<T: serde::de::DeserializeOwned>(&mut self) -> io::Result<T> {
        let len = self.read_u32()? as usize;
        self.scratch.resize(len, 0);
        self.reader.read_exact(&mut self.scratch)?;
        serde_json::from_slice(&self.scratch)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
    }

    fn read_next_event(&mut self) -> io::Result<Option<DataEvent>> {
        loop {
            let Some(tag) = self.read_tag()? else {
                return Ok(None);
            };
            if tag == TAG_INTERN {
                let id = self.read_u32()?;
                let len = self.read_u16()? as usize;
                self.scratch.resize(len, 0);
                self.reader.read_exact(&mut self.scratch)?;
                let s = std::str::from_utf8(&self.scratch)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?
                    .to_string();
                if id as usize != self.intern.len() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("non-sequential intern id {id} != {}", self.intern.len()),
                    ));
                }
                self.intern.push(s);
                continue;
            }
            let now_ms = self.read_i64()?;
            let ev = match tag {
                TAG_BOOK => {
                    let tid = self.read_u32()?;
                    let token_id = self.lookup_intern(tid)?;
                    let bids = self.read_levels()?;
                    let asks = self.read_levels()?;
                    DataEvent::Book {
                        token_id,
                        bids,
                        asks,
                        now_ms,
                    }
                }
                TAG_BOOKS => {
                    let count = self.read_u32()? as usize;
                    let mut books: Vec<BatchBook> = Vec::with_capacity(count);
                    for _ in 0..count {
                        let tid = self.read_u32()?;
                        let token_id = self.lookup_intern(tid)?;
                        let bids = self.read_levels()?;
                        let asks = self.read_levels()?;
                        books.push((token_id, bids, asks));
                    }
                    DataEvent::Books { books, now_ms }
                }
                TAG_TOP => {
                    let tid = self.read_u32()?;
                    let token_id = self.lookup_intern(tid)?;
                    let best_bid = self.read_opt_dec()?;
                    let best_ask = self.read_opt_dec()?;
                    DataEvent::TopOfBook {
                        token_id,
                        best_bid,
                        best_ask,
                        now_ms,
                    }
                }
                TAG_SPOT => {
                    let aid = self.read_u32()?;
                    let asset = self.lookup_intern(aid)?;
                    let price = self.read_dec()?;
                    let trade_time = match self.read_u8()? {
                        0 => None,
                        1 => Some(self.read_i64()?),
                        other => {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                format!("bad trade_time flag {other}"),
                            ));
                        }
                    };
                    DataEvent::Spot {
                        asset,
                        price,
                        now_ms,
                        trade_time,
                    }
                }
                TAG_ROUND => {
                    let markets: Vec<CryptoMarket> = self.read_json_blob()?;
                    DataEvent::RoundMarkets { markets, now_ms }
                }
                TAG_TRADE => {
                    let tid = self.read_u32()?;
                    let token_id = self.lookup_intern(tid)?;
                    let side = match self.read_u8()? {
                        0 => Side::Buy,
                        1 => Side::Sell,
                        other => {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                format!("bad trade side {other}"),
                            ));
                        }
                    };
                    let price = self.read_dec()?;
                    let size = self.read_dec()?;
                    DataEvent::Trade {
                        token_id,
                        side,
                        price,
                        size,
                        now_ms,
                    }
                }
                TAG_ROUND_END => DataEvent::RoundEnd { now_ms },
                TAG_RESOLUTION => {
                    let cid = self.read_u32()?;
                    let condition_id = self.lookup_intern(cid)?;
                    let neg_risk = self.read_u8()? != 0;
                    let count = self.read_u32()? as usize;
                    let mut payouts = Vec::with_capacity(count);
                    for _ in 0..count {
                        let tid = self.read_u32()?;
                        let tok = self.lookup_intern(tid)?;
                        let pay = self.read_dec()?;
                        payouts.push((tok, pay));
                    }
                    DataEvent::Resolution {
                        condition_id,
                        payouts,
                        neg_risk,
                        now_ms,
                    }
                }
                TAG_CASHFLOW => {
                    let which = match self.read_u8()? {
                        0 => CashflowKind::Rebate,
                        1 => CashflowKind::Reward,
                        other => {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                format!("bad cashflow kind {other}"),
                            ));
                        }
                    };
                    let amount_usd = self.read_dec()?;
                    DataEvent::Cashflow {
                        which,
                        amount_usd,
                        now_ms,
                    }
                }
                TAG_UNIFIED => {
                    let event: blitzkrieg_market_api::unified::UnifiedEvent =
                        self.read_json_blob()?;
                    DataEvent::UnifiedMapping { event, now_ms }
                }
                other => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("unknown bkbin tag {other}"),
                    ));
                }
            };
            return Ok(Some(ev));
        }
    }
}

impl DataSource for BkBinSource {
    fn next_event(&mut self) -> Option<TimedEvent> {
        if self.eof {
            return None;
        }
        match self.read_next_event() {
            Ok(Some(event)) => {
                if matches!(event, DataEvent::Spot { .. }) {
                    self.spots += 1;
                }
                let at_ms = event_at_ms(&event);
                if let Some(prev) = self.last_at_ms
                    && at_ms < prev
                {
                    self.out_of_order += 1;
                }
                self.last_at_ms = Some(at_ms.max(self.last_at_ms.unwrap_or(at_ms)));
                self.events += 1;
                Some(TimedEvent { at_ms, event })
            }
            Ok(None) => {
                self.eof = true;
                None
            }
            Err(e) => {
                tracing::warn!(error = %e, path = %self.path.display(), "bkbin source: read failed");
                self.eof = true;
                None
            }
        }
    }

    fn describe(&self) -> String {
        format!("bkbin {}", self.path.display())
    }

    fn stats(&self) -> SourceStats {
        SourceStats {
            events: self.events,
            malformed_lines: 0,
            out_of_order_events: self.out_of_order,
            spot_events: self.spots,
        }
    }
}

/// Bounded background prefetch wrapper over any `Send` [`DataSource`].
/// Batches 64 events per channel send to amortize synchronization overhead.
pub struct PrefetchSource {
    rx: mpsc::Receiver<Vec<TimedEvent>>,
    stats_rx: mpsc::Receiver<SourceStats>,
    handle: Option<JoinHandle<()>>,
    batch: std::vec::IntoIter<TimedEvent>,
    label: String,
    final_stats: SourceStats,
    done: bool,
}

impl PrefetchSource {
    const BATCH_SIZE: usize = 64;
    const CHANNEL_CAP: usize = 64;

    pub fn spawn(mut inner: Box<dyn DataSource + Send>) -> Self {
        let label = inner.describe();
        let (tx, rx) = mpsc::sync_channel::<Vec<TimedEvent>>(Self::CHANNEL_CAP);
        let (stats_tx, stats_rx) = mpsc::sync_channel::<SourceStats>(1);
        let handle = std::thread::Builder::new()
            .name("bk-replay-prefetch".to_string())
            .spawn(move || {
                let mut buf = Vec::with_capacity(Self::BATCH_SIZE);
                while let Some(ev) = inner.next_event() {
                    buf.push(ev);
                    if buf.len() >= Self::BATCH_SIZE {
                        let chunk =
                            std::mem::replace(&mut buf, Vec::with_capacity(Self::BATCH_SIZE));
                        if tx.send(chunk).is_err() {
                            break;
                        }
                    }
                }
                if !buf.is_empty() {
                    let _ = tx.send(buf);
                }
                let _ = stats_tx.send(inner.stats());
            })
            .ok();
        Self {
            rx,
            stats_rx,
            handle,
            batch: Vec::new().into_iter(),
            label,
            final_stats: SourceStats::default(),
            done: false,
        }
    }
}

impl DataSource for PrefetchSource {
    fn next_event(&mut self) -> Option<TimedEvent> {
        if let Some(ev) = self.batch.next() {
            return Some(ev);
        }
        if self.done {
            return None;
        }
        match self.rx.recv() {
            Ok(vec) => {
                self.batch = vec.into_iter();
                self.batch.next()
            }
            Err(_) => {
                self.done = true;
                if let Some(h) = self.handle.take() {
                    let _ = h.join();
                }
                if let Ok(st) = self.stats_rx.try_recv() {
                    self.final_stats = st;
                }
                None
            }
        }
    }

    fn describe(&self) -> String {
        self.label.clone()
    }

    fn stats(&self) -> SourceStats {
        if let Ok(st) = self.stats_rx.try_recv() {
            return st;
        }
        self.final_stats.clone()
    }
}

impl Drop for PrefetchSource {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{event_from_json, event_from_json_str, event_to_json};
    use rust_decimal_macros::dec;

    fn sample_events(now: i64) -> Vec<DataEvent> {
        use blitzkrieg_market_api::unified::{
            EventStatus, ListingStatus, PlatformListing, SettlementSource, UnifiedEvent, Venue,
        };
        let mut listings = std::collections::BTreeMap::new();
        listings.insert(
            Venue::Polymarket,
            PlatformListing {
                venue: Venue::Polymarket,
                condition_id: "0xpm".into(),
                up_token_id: "0xpm-up".into(),
                down_token_id: "0xpm-dn".into(),
                asset: Some("BTC".into()),
                title: "BTC Up or Down".into(),
                settlement_rules: "rule".into(),
                settlement_source: SettlementSource::Chainlink,
                expires_at_ms: now + 300_000,
                status: ListingStatus::Active,
            },
        );
        vec![
            DataEvent::RoundMarkets {
                markets: vec![CryptoMarket {
                    asset: "BTC".into(),
                    condition_id: "0xcond".into(),
                    question_id: "0xq".into(),
                    up_token_id: "up".into(),
                    down_token_id: "down".into(),
                    up_price: dec!(0.55),
                    down_price: dec!(0.45),
                    expires_at_ms: now + 300_000,
                    round_slot: now / 300_000,
                    round_duration_sec: 300,
                    archive_verdict: false,
                    venue: "polymarket".into(),
                    neg_risk: false,
                    question: "BTC Up or Down".into(),
                }],
                now_ms: now,
            },
            DataEvent::Book {
                token_id: "up".into(),
                bids: vec![
                    (dec!(0.43), dec!(4.444444444444444444)),
                    (dec!(0.42), dec!(100)),
                ],
                asks: vec![(dec!(0.45), dec!(12.5))],
                now_ms: now + 1,
            },
            DataEvent::Books {
                books: vec![
                    (
                        "batch-up".into(),
                        vec![(dec!(0.51), dec!(50.25))],
                        vec![(dec!(0.53), dec!(30.5))],
                    ),
                    ("batch-down".into(), vec![], vec![]),
                ],
                now_ms: now + 2,
            },
            DataEvent::TopOfBook {
                token_id: "up".into(),
                best_bid: Some(dec!(0.44)),
                best_ask: None,
                now_ms: now + 3,
            },
            DataEvent::Spot {
                asset: "BTC".into(),
                price: dec!(62850.123456789),
                now_ms: now + 4,
                trade_time: Some(now + 3),
            },
            DataEvent::Trade {
                token_id: "up".into(),
                side: Side::Buy,
                price: dec!(0.55),
                size: dec!(10.5),
                now_ms: now + 5,
            },
            DataEvent::RoundEnd { now_ms: now + 6 },
            DataEvent::Resolution {
                condition_id: "0xcond".into(),
                payouts: vec![("up".into(), dec!(1)), ("down".into(), dec!(0.000000001))],
                neg_risk: true,
                now_ms: now + 7,
            },
            DataEvent::Cashflow {
                which: CashflowKind::Rebate,
                amount_usd: dec!(331.2175),
                now_ms: now + 8,
            },
            DataEvent::UnifiedMapping {
                event: UnifiedEvent {
                    id: "evt-1".into(),
                    title: "BTC Up or Down".into(),
                    settlement_rules: "rule".into(),
                    settlement_source: SettlementSource::Chainlink,
                    listings,
                    discrepancies: vec![],
                    status: EventStatus::Paired,
                },
                now_ms: now + 9,
            },
            // Out-of-order spot to verify out_of_order_events counter.
            DataEvent::Spot {
                asset: "ETH".into(),
                price: dec!(3200.50),
                now_ms: now + 1,
                trade_time: None,
            },
        ]
    }

    fn assert_event_eq(a: &DataEvent, b: &DataEvent) {
        assert_eq!(
            event_to_json(a),
            event_to_json(b),
            "decoded event mismatch:\nleft={a:?}\nright={b:?}"
        );
    }

    #[test]
    fn event_from_json_str_matches_event_from_json_for_all_variants() {
        for ev in sample_events(1_700_000_000_000) {
            let line = serde_json::to_string(&event_to_json(&ev)).expect("encode");
            let v: serde_json::Value = serde_json::from_str(&line).expect("value");
            let slow = event_from_json(&v).expect("slow parse");
            let fast = event_from_json_str(&line).expect("fast parse");
            assert_event_eq(&slow, &fast);
        }
        // Scientific decimal and numeric decimal edge cases fall back cleanly.
        let sci = r#"{"at":10,"k":"spot","s":"BTC","p":"1e-4"}"#;
        assert_event_eq(
            &event_from_json(&serde_json::from_str(sci).unwrap()).unwrap(),
            &event_from_json_str(sci).unwrap(),
        );
        let num = r#"{"at":11,"k":"spot","s":"BTC","p":60000.5}"#;
        assert_event_eq(
            &event_from_json(&serde_json::from_str(num).unwrap()).unwrap(),
            &event_from_json_str(num).unwrap(),
        );
        // Malformed lines fail loudly.
        assert!(event_from_json_str("not json").is_err());
        assert!(event_from_json_str(r#"{"at":1,"k":"spot"}"#).is_err());
        assert!(event_from_json_str(r#"{"at":1,"k":"unknown"}"#).is_err());
    }

    #[test]
    fn bkbin_round_trip_preserves_all_variants_and_stats() {
        let dir = std::env::temp_dir().join(format!("bk-bkbin-rt-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let jsonl = dir.join("sample.jsonl");
        let bkbin = dir.join("sample.bkbin");

        let events = sample_events(1_700_000_000_000);
        let mut raw = String::new();
        for ev in &events {
            raw.push_str(&serde_json::to_string(&event_to_json(ev)).unwrap());
            raw.push('\n');
        }
        std::fs::write(&jsonl, raw).unwrap();

        let conv = convert_jsonl_to_bkbin(&jsonl, &bkbin).expect("convert");
        assert_eq!(conv.events, events.len() as u64);
        assert_eq!(conv.malformed_lines, 0);
        assert_eq!(conv.spot_events, 2);
        assert!(is_bkbin_file(&bkbin));

        // Direct BkBinSource read.
        let mut src = BkBinSource::open(&bkbin).expect("open bkbin");
        let mut got = Vec::new();
        while let Some(te) = src.next_event() {
            got.push(te.event);
        }
        assert_eq!(got.len(), events.len());
        for (a, b) in events.iter().zip(got.iter()) {
            assert_event_eq(a, b);
        }
        let st = src.stats();
        assert_eq!(st.events, events.len() as u64);
        assert_eq!(st.spot_events, 2);
        assert_eq!(st.out_of_order_events, 1);

        // PrefetchSource read.
        let mut pf = PrefetchSource::spawn(Box::new(BkBinSource::open(&bkbin).expect("open")));
        let mut got_pf = Vec::new();
        while let Some(te) = pf.next_event() {
            got_pf.push(te.event);
        }
        assert_eq!(got_pf.len(), events.len());
        for (a, b) in events.iter().zip(got_pf.iter()) {
            assert_event_eq(a, b);
        }
        let st_pf = pf.stats();
        assert_eq!(st_pf.events, events.len() as u64);
        assert_eq!(st_pf.spot_events, 2);
        assert_eq!(st_pf.out_of_order_events, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
