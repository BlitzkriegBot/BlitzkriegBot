//! Inventory ledger — local USDC reservation/release so the core never places
//! orders whose notional exceeds available collateral. Balances are periodically
//! reconciled against the venue (set_balance); P0 enforces the local gate, the
//! on-chain/REST reconciliation loop lands with P1.
//!
//! Every cash movement also lands in an append-only JOURNAL (the audit trail):
//! one [`JournalEntry`] per change, `amount` = the actual signed delta (negative
//! when a debit outruns the cash on hand). The balance itself is
//! still maintained incrementally — O(1), never a traversal — the journal is
//! the trail that makes the number explainable and boot-replayable. The
//! invariant the tests pin: `balance == Σ journal.amount` for a trail with
//! nothing evicted, every retained row chains (`row[i].balance_after` is what
//! `row[i+1]` moved from), and the LAST row's `balance_after` is always the
//! live balance. Reserve/release never touch `balance` and never journal.

use crate::model::{CoreError, CoreErrorCode, CoreResult, OrderId};
use blitzkrieg_market_api::net::now_ms;
use rust_decimal::Decimal;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;

/// The cash-movement kinds, one per place the balance actually changes.
/// Wire/file spelling is `snake_case`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JournalKind {
    /// Boot/seed placement (`dry_seed_balance`).
    Seed,
    /// A BUY fill's cash cost (or its rollback correction — the sign tells).
    BuyFill,
    /// A SELL fill's proceeds net of its venue fee (one cash event at the
    /// venue; the fee is inside the amount).
    SellFill,
    /// An entry-side cash fee (`charge_fee`).
    Fee,
    /// MERGE collateral confirmed on-chain ($1.00 per pair).
    Merge,
    /// A settled position's redemption payout confirmed on-chain.
    Redemption,
    /// #684 + operator decision 2026-11-27: an expired position settled at its
    /// observed pre-expiry binary quote (`UnverifiedExpiryPolicy::Cash`). Live
    /// trading continuously realigns against the venue wallet balance.
    ExpiryFallback,
    /// A wallet-level venue cash row (MAKER_REBATE / REWARD, #388).
    Cashflow,
    /// The venue-reported balance realigned the local book (live reconcile).
    Realign,
    /// `system.reset_trading` re-seeded the book (the trail keeps running —
    /// append-only evidence, never a truncation).
    Reset,
}

/// One cash movement: the audit-trail row and the boot-replay unit. Money is
/// serialized through `crate::decimal` (JSON **numbers** on the wire/file —
/// finite values as f64, ≤17 significant digits lossless; strings only for
/// non-finite values).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JournalEntry {
    pub at_ms: i64,
    pub kind: JournalKind,
    #[serde(with = "crate::decimal")]
    pub amount: Decimal,
    #[serde(with = "crate::decimal")]
    pub balance_after: Decimal,
    /// What moved the money: order id for fills, claim id for
    /// redemption/merge, `rebate`/`reward` for cashflow, `boot`/`reset` for
    /// the seed family, `venue` for a realign. Free text — never parsed.
    #[serde(rename = "ref")]
    pub ref_: String,
    /// #995: where a fee-carrying row's fee number came from — `model` when
    /// the fee was computed from the kernel's fee schedule and NO venue
    /// receipt confirmed it (the adapters' fill receipts carry no fee amount:
    /// polymarket's `TradeMessage` exposes only `fee_rate_bps`, a market
    /// config rate the venue reports as 0). Empty on every non-fee row and on
    /// rows written before the field existed (serde default — no migration).
    /// Reconciliation lists `model` rows separately instead of reading them
    /// as venue-verified cash.
    #[serde(default)]
    pub fee_source: String,
}

/// In-memory journal window per account. The FILE is the durable record; this
/// cap only bounds memory — eviction never rewrites the file.
pub(crate) const JOURNAL_CAP: usize = 10_000; // ponytail: fixed window, not unbounded — replay reads the file, not this

#[derive(Debug, Clone, Default)]
pub struct Ledger {
    /// Last venue-reported cash balance (gross, before local reservations).
    balance: Decimal,
    /// Notional reserved per resting BUY order.
    reservations: HashMap<OrderId, Decimal>,
    /// The cash-movement audit trail, oldest → newest, capped at
    /// [`JOURNAL_CAP`]. Rows also append to [`Self::journal_path`] when the
    /// deployment persists one.
    journal: VecDeque<JournalEntry>,
    /// issue 723: in-memory monotonic count of every row this ledger has EVER
    /// appended (boot replay anchors it to the loaded row count). The window's
    /// LENGTH stops growing at [`JOURNAL_CAP`] — a cursor keyed on length goes
    /// blind at that boundary — so the venue evidence window addresses rows by
    /// their GLOBAL seq = `journal_total − window_len + index` instead (see
    /// [`Self::journal_seq_basis`]). Not serialized: the JournalEntry shape
    /// and the journal.jsonl contract are untouched.
    journal_total: u64,
    /// 现金真值锚点（操作员裁决 2026-11-08：账本流水=唯一真相）：本账本
    /// 历史累计 Seed 入金（boot 播种 + `account.create` 铸造）。**只是入金
    /// 流水**，不是净利公式的减数——净利的唯一口径见
    /// [`crate::schema::AccountView::cumulative_net_pnl`]：
    /// `balance − opening_equity`。issue #181 前本行文档把
    /// `balance − seeded_total` 写成「净利账本口径」，在多次 `fund()` 或
    /// 期初权益与累计入金不等（LIVE 按 venue 权益开盘）的账上会给出与
    /// SSOT 不同的数。`apply_tagged` 在 Seed 类行上累加，`replay_journal`
    /// 从全量文件行重建（窗口淘汰不影响：文件是 append-only 全史）。
    /// 不序列化——journal 行形状与合同不动。
    seeded_total: Decimal,
    /// Where journal rows append — per-mode since issue 941
    /// (`data/ledger/<account>.journal.live.jsonl` trading,
    /// `<account>.journal.dry.jsonl` locally-settling; the pre-941
    /// `<account>.journal.jsonl` spelling is the deleted single-file era,
    /// never written again).
    /// `None` = memory-only (backtester, in-process tests): nothing is
    /// written or replayed.
    journal_path: Option<PathBuf>,
    /// issue 749: a VENUE reported this book's cash. Distinct from the
    /// balance itself (a seed, a replay, a local funding call all move the
    /// number without the venue ever speaking) and from
    /// `CredentialKeys::loaded` (an account may never declare the env names
    /// the plugin actually signs with). The live balance projection keys on
    /// THIS fact: confirmed venue money is shown, everything else is not.
    /// Deliberately not serialized and not replayed — the first venue report
    /// after a boot re-establishes it, which is the honest answer for the gap.
    venue_reported: bool,
    /// latched true on any journal append or reset rewrite failure so callers
    /// can detect durability loss and fail closed.
    journal_write_failed: bool,
    /// Cumulative unverified model-estimated fees charged on this book since
    /// boot/reset (receipt-confirmed fees do not increment this counter).
    model_fees_charged: Decimal,
}

/// The ONE net-PnL formula, `balance − opening_equity`, as a pure function.
///
/// It lives here — on the ledger, not in an IPC handler — because two handlers
/// project the same account (`ledger.balance` and `account.list`) and both must
/// answer with the same number. It used to be duplicated: `misc.rs` fed the
/// venue-projected balance, `accounts/mod.rs` fed the RAW balance, so an
/// unfunded live book reported `−opening_equity` on one card and a stale
/// positive on the account row, on the same screen. One function, one input
/// rule: callers pass the balance they are ALREADY showing.
///
/// `reserved` is deliberately absent from the signature: `balance` is venue
/// cash gross of local reservations (`available + reserved == balance`), so
/// adding it back is the `balance + reserved − oe` double-count #1063 fixed.
/// `None` when `opening_equity` is unknown — never derived from trade folding.
pub fn cumulative_net_pnl(balance: Decimal, opening_equity: Option<Decimal>) -> Option<Decimal> {
    opening_equity.map(|oe| balance - oe)
}

/// DRY / ReadOnly opening equity (single source of truth shared by
/// `ledger.balance` and `account.list`).
///
/// When a dry cash journal was replayed or reset (`Reset`/`Seed`) at a seed
/// different from the current process's `--seed-balance` (e.g. account reset to
/// `$1,000`, later restarted with default `--seed-balance 10000`), the journal's
/// `seeded_total()` holds the true principal (`$1,000`). Using
/// `dry_seed_balance` instead produces a phantom `-$9,000` net PnL. Prefer
/// `ledger.seeded_total()` whenever it is positive; fall back to
/// `dry_seed_balance` only when the book has no seed/reset row yet.
pub fn dry_opening_equity(ledger: &Ledger, dry_seed_balance: Decimal) -> Decimal {
    let seeded = ledger.seeded_total();
    if seeded > Decimal::ZERO {
        seeded
    } else {
        dry_seed_balance
    }
}

impl Ledger {
    pub fn new() -> Self {
        Self::default()
    }

    /// #277: returns true if any durable journal append or rewrite failed.
    pub fn journal_write_failed(&self) -> bool {
        self.journal_write_failed
    }

    /// Attach the durable journal file. Boot-replay only — a ledger that
    /// already holds rows keeps them (the replay path fills this itself).
    pub(crate) fn set_journal_path(&mut self, path: PathBuf) {
        self.journal_path = Some(path);
    }

    /// Boot replay: adopt rows loaded from the durable file and restore the
    /// opening balance from the LAST row's `balance_after` — O(1), never a
    /// summing traversal. Only the newest [`JOURNAL_CAP`] rows stay in memory.
    pub(crate) fn replay_journal(&mut self, rows: Vec<JournalEntry>) {
        self.journal.clear();
        // 现金真值锚点从全量文件行重建（append-only 全史，窗口淘汰不缺页）。
        // issue #1026：以最后一个 Reset 行为分界，该行 amount 是新世代的
        // 本金锚（绝对目标值），只累加其后的 Seed 行；重置前的旧 Seed 行
        // 不计入当前世代本金。无 Reset 行时保持原有行为（累加全部 Seed 行）。
        let mut seeded_total: Decimal = Decimal::ZERO;
        for row in &rows {
            match row.kind {
                JournalKind::Reset => {
                    seeded_total = row.amount; // 绝对目标值，覆盖旧锚
                }
                JournalKind::Seed => {
                    seeded_total += row.amount;
                }
                _ => {}
            }
        }
        self.seeded_total = seeded_total;
        for row in rows {
            if self.journal.len() == JOURNAL_CAP {
                self.journal.pop_front();
            }
            self.journal.push_back(row);
        }
        // issue 723: a replayed ledger's row seqs start at what it loaded —
        // the previous process's counters do not follow the rows across boots.
        self.journal_total = self.journal.len() as u64;
        if let Some(last) = self.journal.back() {
            self.balance = last.balance_after;
        }
    }

    /// The global row-seq basis (issue 723): `(rows_ever_appended,
    /// window_len)`. A retained row's global seq = `total − len + index` —
    /// strictly increasing with append order and immune to the eviction that
    /// freezes `len` at [`JOURNAL_CAP`]. In-memory only (see the field doc).
    pub(crate) fn journal_seq_basis(&self) -> (u64, usize) {
        (self.journal_total, self.journal.len())
    }

    /// The ONE entry every balance change goes through. `requested` is the
    /// arithmetic delta and the recorded `amount` is that same delta — there is
    /// no floor left between them, so `Σ amounts == balance` holds for any
    /// sequence, negative balances included.
    ///
    /// #178: cash is booked VERBATIM, including negative. A venue that reports
    /// a negative balance (blown account, clawback, insolvent book) is stating
    /// a fact about our money, and a floor in the ledger would replace that
    /// fact with a friendlier one. The floor this function used to apply was
    /// the ledger half of the `#969` / `5d75f58a` family: it made the book look
    /// better than the venue said it was, always in the same direction. The
    /// "never commit more than you have" constraint belongs to the BUDGET
    /// ([`Self::available`]), not to the record of what happened.
    fn apply(&mut self, kind: JournalKind, requested: Decimal, ref_: &str) -> Decimal {
        self.apply_tagged(kind, requested, ref_, "")
    }

    /// [`Self::apply`] with a fee-provenance tag: `fee_source = "model"` marks
    /// the row's fee as a fee-SCHEDULE computation no venue receipt confirmed
    /// (#995). Non-fee callers go through `apply`, which tags empty.
    fn apply_tagged(
        &mut self,
        kind: JournalKind,
        requested: Decimal,
        ref_: &str,
        fee_source: &str,
    ) -> Decimal {
        let new_balance = self.balance + requested;
        let amount = new_balance - self.balance;
        self.balance = new_balance;
        if kind == JournalKind::Seed && amount != Decimal::ZERO {
            self.seeded_total += amount;
        }
        if amount != Decimal::ZERO {
            let entry = JournalEntry {
                at_ms: now_ms(),
                kind,
                amount,
                balance_after: self.balance,
                ref_: ref_.to_string(),
                fee_source: fee_source.to_string(),
            };
            if let Some(path) = self.journal_path.clone()
                && !crate::jsonl::append(&path, &entry)
            {
                self.journal_write_failed = true;
                tracing::error!(
                    path = %path.display(),
                    "ledger journal append failed — durability fault latched"
                );
            }
            if self.journal.len() == JOURNAL_CAP {
                self.journal.pop_front();
            }
            self.journal.push_back(entry);
            self.journal_total += 1;
        }
        amount
    }

    /// Read-only audit view, oldest → newest (at most the retained window).
    pub fn journal_snapshot(&self) -> Vec<JournalEntry> {
        self.journal.iter().cloned().collect()
    }

    /// Seed/refresh the book at boot (`seed_all`). kind = `Seed`.
    pub fn seed(&mut self, balance: Decimal) {
        let target = balance.max(Decimal::ZERO);
        self.apply(JournalKind::Seed, target - self.balance, "boot");
    }

    /// Fund a runtime-minted account (`account.create` on a locally-settling
    /// core). kind = `Seed` — a boot fact at heart — but the journal ref
    /// spells the minting verb, so the trail distinguishes "boot funded this"
    /// from "the operator minted the account later and it got the same seed".
    /// A zero amount records nothing (a zero seed on a zero book is a no-op).
    pub fn fund(&mut self, amount: Decimal, ref_: &str) {
        self.apply(JournalKind::Seed, amount.max(Decimal::ZERO), ref_);
    }

    pub fn balance(&self) -> Decimal {
        self.balance
    }

    /// Cumulative model-estimated fees charged on this ledger (excludes
    /// venue-receipt fees).
    pub fn model_fees_charged(&self) -> Decimal {
        self.model_fees_charged
    }

    /// 历史累计 Seed 入金（入金流水，审计用）。**不是**净利公式的减数：
    /// 净利 SSOT 是 `balance − opening_equity`（issue #181）。
    pub fn seeded_total(&self) -> Decimal {
        self.seeded_total
    }

    pub fn reserved(&self) -> Decimal {
        self.reservations
            .values()
            .copied()
            .fold(Decimal::ZERO, |a, b| a + b)
    }

    /// Collateral free to commit to new BUY orders.
    ///
    /// This is the BUDGET, and a budget cannot be negative — you cannot spend
    /// more than nothing. #178 is the reason the floor lives HERE and nowhere
    /// else: "never commit more than you have" is a constraint on the next
    /// action, not on the record of the past. [`Self::balance`] is allowed to
    /// be negative because a venue reporting a blown account is stating a fact.
    pub fn available(&self) -> Decimal {
        (self.balance - self.reserved()).max(Decimal::ZERO)
    }

    /// Reserve notional for a resting BUY (price * size). Idempotent per order.
    pub fn reserve(&mut self, order_id: &str, notional: Decimal) -> CoreResult<()> {
        if notional < Decimal::ZERO {
            return Err(CoreError::new(
                CoreErrorCode::InvalidParams,
                "negative notional",
            ));
        }
        if self.reservations.contains_key(order_id) {
            return Ok(());
        }
        if notional > self.available() {
            return Err(CoreError::new(
                CoreErrorCode::InsufficientFunds,
                format!(
                    "reserve {notional} exceeds available {} (balance {}, reserved {})",
                    self.available(),
                    self.balance,
                    self.reserved()
                ),
            ));
        }
        self.reservations.insert(order_id.to_string(), notional);
        Ok(())
    }

    /// Release a BUY reservation on cancel/reject/expiry.
    pub fn release(&mut self, order_id: &str) -> Decimal {
        self.reservations.remove(order_id).unwrap_or(Decimal::ZERO)
    }

    /// What this order holds right now — a READ-ONLY peek, no journal row and
    /// no table change.
    ///
    /// #184 needs it for the pre-flight half of a terminal transition: the
    /// release must be provably exact BEFORE the terminal row and its evidence
    /// are written, otherwise a mismatch aborts half-way and leaves exactly
    /// the artefact the audit halts on (a terminal order whose reservation
    /// never left). [`Ledger::release`] stays the only mutator.
    pub fn held(&self, order_id: &str) -> Decimal {
        self.reservations
            .get(order_id)
            .copied()
            .unwrap_or(Decimal::ZERO)
    }

    /// Realign the book to the venue's last report — kind = `Realign` when the
    /// number moved, a silent no-op when it did not (the periodic free-cash
    /// sync would otherwise flood the trail with zero rows).
    ///
    /// #178: a negative target is booked VERBATIM. Two decades of "a balance
    /// can't be negative" is exactly the belief that hid a blown account: the
    /// venue said −N and the book said 0, and the difference was absorbed by
    /// nobody. The number is recorded as reported, the journal row carries the
    /// true signed delta, and it is `available()` — the spending budget — that
    /// stays non-negative.
    pub fn set_balance(&mut self, balance: Decimal) {
        let target = balance;
        self.apply(JournalKind::Realign, target - self.balance, "venue");
    }

    /// issue 749: apply a VENUE's reported cash balance, recording that the
    /// number came from the venue. [`Self::set_balance`] moves the number
    /// without that claim (boot seed, local funding, reset) — the two are not
    /// interchangeable, because only a venue report makes a live balance
    /// something the panel may show.
    pub fn apply_venue_report(&mut self, balance: Decimal) {
        // Explicit provenance reason on JournalKind::Realign (v0.4.5 P0).
        self.apply_venue_report_with_reason(balance, "venue:balance_sync");
    }

    /// issue 749: whether a venue has reported this book's cash since the
    /// last reset (see [`Self::apply_venue_report`]).
    pub fn venue_reported(&self) -> bool {
        self.venue_reported
    }

    /// Set a BUY order's outstanding commitment to exactly `remaining_notional`
    /// (= `limit_price * (size - filled_size)`, zero when nothing is left).
    ///
    /// Unlike [`Ledger::reserve`] this is a SET, not a gated add, and it is the
    /// single mechanism that keeps the reservation table equal to the order's
    /// real outstanding commitment (issue #181):
    ///  - after every applied fill (shrinks it by the filled notional, so a
    ///    price-improved fill leaves no residue behind);
    ///  - on the terminal transition (zero, driving the entry out of the table);
    ///  - at startup for orders re-adopted from the order log, where the local
    ///    table was just rebuilt from disk and must not start empty while real
    ///    orders rest at the venue.
    ///
    /// It never refuses: a refusal would silently UNDER-reserve and let the next
    /// entry over-commit, which is the failure this exists to prevent. The
    /// accounting audit reports the over-commit if the target exceeds what the
    /// local cash can cover. Returns the previous value.
    pub fn sync_buy_reservation(&mut self, order_id: &str, remaining_notional: Decimal) -> Decimal {
        let target = remaining_notional.max(Decimal::ZERO);
        let prev = self.reservations.remove(order_id).unwrap_or(Decimal::ZERO);
        if target > Decimal::ZERO {
            self.reservations.insert(order_id.to_string(), target);
        }
        prev
    }

    /// Settle a BUY fill EXACTLY: release the notional the filled shares had
    /// reserved and spend the cash they actually cost.
    ///
    /// The two are not the same number. A resting BUY reserved
    /// `limit_price * size` up front, so `filled` shares release
    /// `limit_price * filled` — while the cash that leaves is the EXECUTION price
    /// actually paid. Under the old `min(reserved, cost)` draw the difference
    /// (a price improvement of `(limit − execution) * filled`) stayed in the
    /// table forever once the order reached `Filled`: no cancel/reject path runs
    /// for a filled order, so nothing ever released it and `available()` bled
    /// down for the rest of the session (issue #181).
    ///
    /// The release is clamped to what is actually held, so a fill for an order
    /// with no local reservation (an order re-adopted from the venue, or a SELL
    /// rollback passing zero) is harmless. Returns the notional released.
    pub fn settle_buy_fill(
        &mut self,
        order_id: &str,
        cost_usd: Decimal,
        reserved_released: Decimal,
    ) -> Decimal {
        let held = self
            .reservations
            .get(order_id)
            .copied()
            .unwrap_or(Decimal::ZERO);
        let draw = reserved_released.max(Decimal::ZERO).min(held);
        if draw > Decimal::ZERO {
            let left = held - draw;
            if left > Decimal::ZERO {
                self.reservations.insert(order_id.to_string(), left);
            } else {
                self.reservations.remove(order_id);
            }
        } else if reserved_released > held {
            // Either the order was never reserved locally (a venue-only order)
            // or the reservation table drifted. Say so: the audit compares the
            // table against the OME's live BUY commitments.
            tracing::debug!(
                order = %order_id,
                requested = %reserved_released,
                held = %held,
                "buy settlement released more than was reserved"
            );
        }
        // One journal row for the whole fill: the cash that actually left, net
        // of nothing (the entry fee arrives separately through `charge_fee`).
        self.apply(JournalKind::BuyFill, -cost_usd, order_id);
        draw
    }

    /// Whether the reservation table is fully funded by the book: every live
    /// BUY commitment fits under the cash the venue last reported.
    ///
    /// This used to be spelled `available() + reserved() == balance`, which is
    /// the same predicate for a non-negative book but is NOT one for a negative
    /// one: `available()` is floored at zero (a budget cannot be negative), so
    /// a negative book could never satisfy the sum and the identity reported a
    /// structural failure on an empty order book. #178 makes the definition
    /// state what the check actually means — nothing over-committed — instead
    /// of restating an arithmetic that only holds above zero.
    pub fn is_balanced(&self) -> bool {
        self.unfunded_reserved() == Decimal::ZERO
    }

    /// Reserved notional the local balance does not cover (zero when balanced).
    ///
    /// A negative book funds NOTHING: the fundable amount is `max(balance, 0)`,
    /// not `balance`. Without that floor the subtraction goes the wrong way —
    /// a −100 book with an empty reservation table would report 100 of unfunded
    /// orders that do not exist.
    pub fn unfunded_reserved(&self) -> Decimal {
        (self.reserved() - self.balance.max(Decimal::ZERO)).max(Decimal::ZERO)
    }

    /// Every live reservation, sorted by order id — the audit's view of what the
    /// ledger thinks is outstanding.
    pub fn reservations_snapshot(&self) -> Vec<(OrderId, Decimal)> {
        let mut v: Vec<(OrderId, Decimal)> = self
            .reservations
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }

    /// Settle a SELL fill: add proceeds, minus the venue trading fee charged
    /// on the way out. Without the fee the cash ledger credits the full
    /// notional and the cash view drifts above the realized-net view the trade
    /// records use. One journal row (kind = `SellFill`): the venue pays the
    /// notional and takes its fee in the same cash event, so the row's
    /// `amount` is the net.
    ///
    /// #995: the fee is the KERNEL SCHEDULE's number, not a venue receipt's —
    /// the row is tagged `fee_source = "model"` so reconciliation can list
    /// model-charged fees separately.
    pub fn settle_sell_fill(&mut self, proceeds: Decimal, fee_usd: Decimal) {
        if fee_usd > Decimal::ZERO {
            self.model_fees_charged += fee_usd;
        }
        self.apply_tagged(JournalKind::SellFill, proceeds - fee_usd, "sell", "model");
    }

    /// Charge an entry-side cash fee (buy fills pay it on top of the cost).
    /// kind = `Fee`.
    ///
    /// The fee is the kernel schedule's number, not a venue receipt's — the
    /// row is tagged `fee_source = "model"` so reconciliation can list
    /// model-charged fees separately.
    pub fn charge_fee(&mut self, fee_usd: Decimal) {
        if fee_usd > Decimal::ZERO {
            self.model_fees_charged += fee_usd;
        }
        self.apply_tagged(JournalKind::Fee, -fee_usd, "entry fee", "model");
    }

    /// Charge a BUY fill fee whose authoritative value came from a venue
    /// receipt: books the model estimate plus any receipt-vs-model delta row
    /// (`fee_source = "receipt"`), matching `settle_sell_fill_from_receipt`.
    pub fn charge_fee_from_receipt(&mut self, receipt_fee_usd: Decimal, model_fee_usd: Decimal) {
        self.apply_tagged(JournalKind::Fee, -model_fee_usd, "entry fee", "model");
        if receipt_fee_usd != model_fee_usd {
            self.apply_tagged(
                JournalKind::Fee,
                -(receipt_fee_usd - model_fee_usd),
                "receipt fee correction (venue receipt vs model)",
                "receipt",
            );
        }
    }

    /// #995 acceptance 4 — settle a SELL fill whose fee comes from the VENUE
    /// RECEIPT. Two rows, arithmetic that never double-counts: the fill's own
    /// row nets the MODEL fee (`fee_source = "model"`, exactly as
    /// [`Self::settle_sell_fill`] books it), then a correction row moves the
    /// receipt-vs-model difference (`fee_source = "receipt"`, the venue's
    /// verdict on the model's number). Net cash = `proceeds − receipt_fee` —
    /// the receipt's truth — and the difference stands alone in the journal
    /// for reconciliation to list. Equal fees append the fill row only.
    ///
    /// No current adapter produces receipt fees (the receipts carry no fee
    /// amount — see [`JournalEntry::fee_source`]); this is the shared choke
    /// point a wired receipt books through, so the reconciliation semantics
    /// are fixed before the first receipt arrives.
    pub fn settle_sell_fill_from_receipt(
        &mut self,
        proceeds: Decimal,
        receipt_fee_usd: Decimal,
        model_fee_usd: Decimal,
    ) {
        self.apply_tagged(
            JournalKind::SellFill,
            proceeds - model_fee_usd,
            "sell",
            "model",
        );
        if receipt_fee_usd != model_fee_usd {
            self.apply_tagged(
                JournalKind::Fee,
                -(receipt_fee_usd - model_fee_usd),
                "receipt fee correction (venue receipt vs model)",
                "receipt",
            );
        }
    }

    /// Credit collateral redeemed on-chain (issue #175): the payout of a settled
    /// position moving out of the receivable and into spendable cash. Called
    /// exactly once per claim — the settlement book's durable journal is the
    /// idempotency guard, so a replayed redemption result cannot credit twice.
    /// kind = `Redemption`, `ref` = the claim id.
    pub fn credit_redemption(&mut self, payout_usd: Decimal, claim_id: &str) {
        if payout_usd <= Decimal::ZERO {
            return;
        }
        self.apply(JournalKind::Redemption, payout_usd, claim_id);
    }

    /// Issue #991 — redeem a fallback receivable at VENUE TRUTH. Two rows,
    /// the #998 arithmetic that never double-counts: the claim's own row
    /// credits the BOOKED (fallback-estimated) amount — exactly what the
    /// receivable carried — then a correction row moves the venue-vs-booked
    /// delta when the venue's number differs (the `ref` names the position,
    /// so the correction stands alone in the journal for reconciliation to
    /// list, the way a `fee_source = "receipt"` row does). Equal amounts
    /// append the redemption row only — a ZERO-DELTA redemption books no
    /// correction row, because a correction of nothing is not a fact and an
    /// empty correction section must mean "no venue disagreement ever
    /// observed", not "we forgot to check". Net cash = venue truth.
    pub fn credit_redemption_with_correction(
        &mut self,
        booked_usd: Decimal,
        venue_usd: Decimal,
        position_id: &str,
    ) {
        self.credit_redemption(booked_usd, position_id);
        if venue_usd != booked_usd {
            self.apply(
                JournalKind::Redemption,
                venue_usd - booked_usd,
                &format!(
                    "fallback redemption correction (venue truth vs fallback estimate) {position_id}"
                ),
            );
        }
    }

    /// Credit the fallback notional (`exit_price × dust_shares`) of an expired
    /// position directly into spendable cash under `UnverifiedExpiryPolicy::Cash`.
    /// kind = `ExpiryFallback`, `ref` = the position id.
    pub fn credit_expiry_fallback(&mut self, amount_usd: Decimal, position_id: &str) {
        if amount_usd <= Decimal::ZERO {
            return;
        }
        self.apply(JournalKind::ExpiryFallback, amount_usd, position_id);
    }

    /// Credit the collateral of MERGED share-pairs (task 2.2): one complete
    /// UP+DOWN pair of a condition merges on-chain into $1.00 of USDC — the
    /// collection channel of pair-discount arbitrage (@almach: 12,570 merges,
    /// zero sells). `pairs` counts share-pairs; each credits $1.00. Idempotence
    /// lives upstream: the merged shares leave the position book in the same
    /// transaction, so a replayed merge finds no pair to burn. kind = `Merge`,
    /// `ref` = the claim id.
    pub fn credit_merge(&mut self, pairs: Decimal, claim_id: &str) {
        if pairs <= Decimal::ZERO {
            return;
        }
        self.apply(JournalKind::Merge, pairs, claim_id);
    }

    /// #388: credit one wallet-level venue cash payment (a MAKER_REBATE or
    /// REWARD ledger row) — cash that arrived OUTSIDE any fill, redemption or
    /// merge. It rides the archive stream at the row's own timestamp and
    /// credits the active account exactly once per row. A zero/negative row
    /// is a no-op: the venue does not claw cash back through these rows, and
    /// a phantom debit would corrupt the cash identity the audit reconciles.
    /// kind = `Cashflow`, `ref` = `rebate` / `reward`.
    pub fn credit_cashflow(&mut self, amount_usd: Decimal, which: &str) {
        if amount_usd <= Decimal::ZERO {
            return;
        }
        self.apply(JournalKind::Cashflow, amount_usd, which);
    }

    /// `system.reset_trading` re-seed (or a deployer's explicit re-seed): the
    /// balance returns to the configured seed and the trail records the gap as
    /// one `Reset` row — append-only evidence, never a truncation (a Live core
    /// refuses a reset outright; a Dry/ReadOnly wipe leaves the audit trail).
    /// kind = `Reset`, `ref` = `reset`.
    pub fn reset_to_seed(&mut self, seed: Decimal) {
        self.venue_reported = false;
        self.model_fees_charged = Decimal::ZERO;
        let target = seed.max(Decimal::ZERO);
        self.apply(JournalKind::Reset, target - self.balance, "reset");
    }

    /// issue 561 账户维重置原语：把这本账簿「翻新」为一次刚落地的重置 ——
    /// 余额回种子、BUY 预留表清空、cash journal 收缩为恰好一行 `Reset` 行
    /// （balanceAfter = 种子）。三条理由钉死这个语义（缺一不可）：
    ///
    /// 1. boot 回放以「末行 balance_after」恢复开局余额，且任意账户有
    ///    journal 就整表跳过 seed_all —— 留下旧流水（即使末行是 Reset 行）
    ///    意味着每次重启都把 pre-reset 的全部成交流水带回内存 trail，操作
    ///    者在 account.journal 里还能读到已被重置抹掉的交易；重写成单行后
    ///    回放 == 种子，与 ResetTradingResult 自检断言逐字一致。
    /// 2. 不能截成空文件：同簿多账户部署里其他账户仍有 journal，
    ///    `any_journal_on_disk` 依旧为真，被清账户重启时既不回放也不
    ///    seed，余额落到 0。单行 Reset 行让该账户在任何 boot 组合下都
    ///    自恢复到种子。
    /// 3. Reset 行（不是无行）保留「环境被重置」这一审计事实：append-only
    ///    语义在账户维收缩为「重写为重置时刻的单行快照」，而非抹除痕迹。
    ///
    /// 返回 false 仅当磁盘重写失败（内存态照常翻新 —— 内存是权威，调用方
    /// 决定是否告警），与 `jsonl::rewrite_atomic` 的契约一致。
    pub fn reset_account_to_seed(&mut self, seed: Decimal) -> bool {
        let target = seed.max(Decimal::ZERO);
        let entry = JournalEntry {
            at_ms: now_ms(),
            kind: JournalKind::Reset,
            amount: target,
            balance_after: target,
            ref_: "reset".to_string(),
            fee_source: String::new(),
        };
        // #277 disk-first: persist the reset snapshot BEFORE mutating in-memory
        // balance/journal so a disk failure never leaves memory diverged from disk.
        if let Some(path) = self.journal_path.clone() {
            match serde_json::to_vec(&entry) {
                Ok(mut bytes) => {
                    bytes.push(b'\n');
                    if !crate::jsonl::rewrite_atomic(&path, &bytes) {
                        self.journal_write_failed = true;
                        tracing::error!(
                            path = %path.display(),
                            "account journal rewrite failed — aborting in-memory reset so disk and memory stay consistent"
                        );
                        return false;
                    }
                }
                Err(e) => {
                    self.journal_write_failed = true;
                    tracing::error!(error = %e, "account journal reset serialization failed");
                    return false;
                }
            }
        }
        self.reservations.clear();
        self.balance = target;
        self.journal.clear();
        self.seeded_total = target;
        self.venue_reported = false;
        self.model_fees_charged = Decimal::ZERO;
        self.journal_total += 1;
        self.journal.push_back(entry);
        true
    }

    /// 账户退役（`account.remove`）的 journal 收尾：删掉该账户的磁盘流水
    /// 文件并清空内存 trail。为什么删文件而不是留 tombstone —— 同名 id 的
    /// 下一次 `account.create` 是一个**新身份的新账本**，不是老账户的续弦；
    /// 留着旧文件，boot 的 `attach_journals` 会把上一世的成交流水整表回放
    /// 进新账本（生产 kalshi 实锤：6 次 建户→删户 循环叠出 6 笔幽灵
    /// `seed@account.create`，Σamount 比真实余额多出整整 5000 —— 流水卡
    /// 与任何账户都对不上的根因）。内存 trail 同步清空：账户都没了，trail
    /// 也不该再占窗口。文件不存在（本就无 journal 的账户）是合法 no-op。
    /// 返回 false 仅当删除失败（调用方决定是否告警）—— 删除失败比重写失
    /// 败更糟（旧文件会复活），所以调用方在 false 时拒绝整个 remove。
    pub fn retire_journal_file(&mut self) -> bool {
        self.journal.clear();
        self.venue_reported = false;
        self.model_fees_charged = Decimal::ZERO;
        match self.journal_path.clone() {
            Some(path) => match std::fs::remove_file(&path) {
                Ok(()) => true,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
                Err(e) => {
                    tracing::warn!(
                        path = %path.display(),
                        error = %e,
                        "account remove: journal file delete failed — the \
                         stale trail would resurrect at the next boot"
                    );
                    false
                }
            },
            None => true,
        }
    }
}

impl Ledger {
    /// v0.4.5 P0: apply a VENUE's reported cash balance with an explicit,
    /// auditable provenance reason written into `JournalEntry::ref_` (e.g.
    /// `venue:balance_sync:polymarket`) so no `JournalKind::Realign` row is
    /// left without an accounting classification.
    pub fn apply_venue_report_with_reason(&mut self, balance: Decimal, reason: &str) {
        self.venue_reported = true;
        let label = if reason.trim().is_empty() {
            "venue:balance_sync"
        } else {
            reason.trim()
        };
        self.apply(JournalKind::Realign, balance - self.balance, label);
    }
}

#[cfg(test)]
mod tests;
