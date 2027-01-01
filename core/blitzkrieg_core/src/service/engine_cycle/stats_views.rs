//! Diagnostics/stats readouts and view assembly (#780): pure move
//! from `service/engine_cycle`.

use super::*;
use crate::service::GLOBAL_KILL_ACCOUNT;

impl Core {
    /// Per-strategy accounting (P-1.1): open exposure (live) plus session order
    /// counters and realized PnL per registered strategy.
    ///
    /// PR H: one row per strategy NAME (a strategy assigned to two accounts is
    /// one strategy — the old per-scope fan-out produced duplicate rows the
    /// panel read as separate strategies). The row aggregates across scopes and
    /// carries `accounts`: the account ids that hold a live scope of this
    /// strategy, so the panel can slice to the active account. The
    /// `enabled` flag reads "any scope enabled" — a name is either globally
    /// togglable or per-scope from the assignment write, and both arrive here.
    ///
    /// 口径（issue 552 审计）：`enabled` 是 master-power 位（默认 scope 的
    /// 全局开关），**不是** (账户,策略) 复合键的真值 —— 复合真值在
    /// `accounts`（该策略有 live scope 的账户 = 启用集点名了它）。面板已
    /// 不直接消费该位（策略页按钮按账户 feature-detect）；Overview 的
    /// 「尚无启用策略」提示走同一复合口径。
    pub fn strategy_stats(&self) -> Vec<serde_json::Value> {
        let enabled = self.enabled_strategy_names();
        // The row set is the engine's registered names UNION every name that
        // already has accounting slices. A strategy whose scope was torn down
        // (or a test core without an engine) still owns its closed-trade
        // history — dropping the row would make realized PnL vanish from the
        // page mid-session.
        let mut names = self.strategy_names();
        // When no engine is attached (e.g. engine-less unit tests), fall back
        // to accounting keys so closed-trade slices remain visible. When an
        // engine IS attached, only include an uninstalled/deleted strategy name
        // if it still holds open exposure — deleted strategies with no open
        // positions must not linger as ghost rows (blank source, dead toggle)
        // in the Strategies list (their trade history remains in `trades`).
        let engine_attached = self.engine.is_some();
        for k in self.strategy_accounting.keys() {
            if let Some(name) = k.split('\u{1}').next()
                && !names.iter().any(|n| n == name)
                && (!engine_attached
                    || self
                        .positions
                        .open_positions()
                        .iter()
                        .any(|p| p.strategy == name))
            {
                names.push(name.to_string());
            }
        }
        names.sort();
        names.dedup();
        names
            .into_iter()
            .map(|name| {
                // Fold the (strategy, account) map across every scope of this
                // strategy: the row's counters are the strategy's TOTALS, and
                // `accounts` names the slices a per-account view can pick.
                // The set is the LIVE SCOPES (engine registry, the same
                // read `strategy.list` rows carry) UNION the accounting keys
                // (a torn-down scope's closed-trade history must keep its
                // attribution even after its scope is gone).
                let mut acc = StrategyAccounting::default();
                let prefix = format!("{name}\u{1}");
                let mut accounts: Vec<String> = self
                    .engine
                    .as_ref()
                    .map(|e| e.strategy_scopes(&name))
                    .unwrap_or_default();
                for k in self.strategy_accounting.keys() {
                    if let Some(a) = k.strip_prefix(&prefix)
                        && !accounts.iter().any(|v| v == a)
                    {
                        accounts.push(a.to_string());
                    }
                }
                accounts.sort();
                accounts.dedup();
                for a in &accounts {
                    if let Some(one) = self.strategy_accounting.get(&strategy_acc_key(&name, a)) {
                        acc.placed += one.placed;
                        acc.rejected += one.rejected;
                        acc.limit_rejected += one.limit_rejected;
                        acc.closed_trades += one.closed_trades;
                        acc.wins += one.wins;
                        acc.losses += one.losses;
                        acc.fees_usd += one.fees_usd;
                        acc.net_pnl_usd += one.net_pnl_usd;
                        for (cause, n) in &one.rejection_causes {
                            *acc.rejection_causes.entry(cause.clone()).or_default() += n;
                        }
                        for (round_key, net) in &one.round_net_pnl {
                            *acc.round_net_pnl
                                .entry(format!("{a}:{round_key}"))
                                .or_insert(Decimal::ZERO) += *net;
                        }
                    }
                }
                let (round_trades, round_wins, round_losses, round_flat, round_win_rate) =
                    acc.round_tally();
                let opens: Vec<&crate::position::OpenPosition> = self
                    .positions
                    .open_positions()
                    .iter()
                    .filter(|p| p.strategy == name)
                    .collect();
                let open_notional: Decimal = opens.iter().map(|p| p.cost_usd).sum();
                // Source: the live scope's provenance when one exists, else the
                // sticky package_sources entry (a torn-down scope's row keeps
                // naming where the package lives — the strategies page shows
                // every INSTALLED strategy, enabled or not).
                let source = self
                    .engine
                    .as_ref()
                    .map(|e| {
                        e.strategy_source(&name).map(|s| s.to_string()).or_else(|| {
                            e.scope_sources()
                                .into_iter()
                                .find(|(n, _)| n == &name)
                                .map(|(_, s)| s)
                        })
                    })
                    .unwrap_or_default()
                    .unwrap_or_default();
                // E2-a: the sizing actually in force for this strategy (its own
                // override clamped by the globals, else the globals) plus the
                // configured caps, so the report shows both quota and occupancy.
                let effective = self
                    .engine
                    .as_ref()
                    .map(|e| e.effective_sizing(&name))
                    .unwrap_or(crate::engine::EffectiveSizing {
                        size_usd: self.config.size_usd,
                        min_shares: self.config.min_shares,
                        max_shares: self.config.max_shares,
                        size_pct: self.config.size_pct,
                        strategy_scoped: false,
                        size_weight: None,
                    });
                let limit = self.config.strategy_limits.get(&name);
                // E2-b: what this strategy DECLARED it does not need, next to how
                // often a gate actually stopped it and how often an exemption let
                // a candidate through — so an opt-out is never invisible beside an
                // un-exempted strategy's rejections.
                let declared = self
                    .engine
                    .as_ref()
                    .and_then(|e| e.strategy_gate_exemptions(&name))
                    .unwrap_or_default();
                let tally = self
                    .engine
                    .as_ref()
                    .map(|e| e.gate_tally(&name))
                    .unwrap_or_default();
                let entry_budget = self
                    .engine
                    .as_ref()
                    .map(|e| e.entry_budget_usd(&name))
                    .unwrap_or(effective.size_usd);
                let effective_size_usd = if effective.size_pct > Decimal::ZERO {
                    entry_budget
                } else {
                    effective.size_usd
                };
                let mut row = serde_json::json!({
                    "name": name,
                    "enabled": enabled.contains(&name),
                    "source": source,
                    // PR H: the account scopes holding this strategy (sorted;
                    // empty = registered but assigned to no account).
                    "accounts": accounts,
                    "openPositions": opens.len(),
                    "openNotionalUsd": dec_json(open_notional),
                    // ── E2-a quota + effective sizing ──
                    "maxOpenPositions": limit.and_then(|l| l.max_open_positions),
                    "maxOpenNotionalUsd": limit
                        .and_then(|l| l.max_open_notional_usd)
                        .map(dec_json),
                    "sizingSource": if effective.strategy_scoped { "strategy" } else { "global" },
                    "effectiveSizeUsd": dec_json(effective_size_usd),
                    "effectiveMinShares": dec_json(effective.min_shares),
                    "effectiveMaxShares": dec_json(effective.max_shares),
                    "sizeWeight": effective.size_weight.map(dec_json),
                    // #202: the equity-relative budget in force for this leg and
                    // what it is worth on the CURRENT balance, so "how much will
                    // this account commit per entry?" is a number on the panel
                    // rather than a reading of the flags.
                    "effectiveSizePct": dec_json(effective.size_pct),
                    "entryBudgetUsd": dec_json(entry_budget),
                    // ── E2-b declared gate exemptions + per-strategy gate counts ──
                    "gateExemptions": declared.gates(),
                    // D-31: the declared `time_left_sec` floor, or null when the
                    // strategy left it to the kernel. Null is meaningful here —
                    // it says "this opt-out still stops at the global window".
                    "gateExemptionTimingFloorSec": declared.timing_min_time_left_sec,
                    "blockedTiming": tally.blocked_timing,
                    "blockedMomentum": tally.blocked_momentum,
                    "gateExemptedTiming": tally.exempted_timing,
                    "gateExemptedMomentum": tally.exempted_momentum,
                    "ordersPlaced": acc.placed,
                    "ordersRejected": acc.rejected,
                    "limitRejected": acc.limit_rejected,
                    // E9-c: cause → count; only counted buckets appear.
                    "rejectionCauses": if acc.rejection_causes.is_empty() {
                        serde_json::Value::Null
                    } else {
                        serde_json::json!(acc.rejection_causes)
                    },
                    "closedTrades": acc.closed_trades,
                    "wins": acc.wins,
                    "losses": acc.losses,
                    "roundTrades": round_trades,
                    "roundWins": round_wins,
                    "roundLosses": round_losses,
                    "roundFlat": round_flat,
                    "roundWinRate": round_win_rate,
                    "feesUsd": dec_json(acc.fees_usd),
                    "netPnlUsd": dec_json(acc.net_pnl_usd),
                });
                // 套利合计字段（契约）：仅「声明被受理」的行携带 —— RFC-645
                // A-1（决议②③）：套利面的裁判从名字比较改为声明驱动。受理
                // 谓词 = 该策略声明 consumes_pair_book_stats() 且声明
                // atomic_batch() 且配对簿里有它 owner_strategy 名下至少一条
                // 在册（非 Closed）条目，三者缺一 = 视为未声明（不附加
                // arb* 字段），并在声明在场却未被受理时 warn 一条（说明缺
                // 哪条腿）。M2 过渡期：名字恰好等于 ARB_STRATEGY 的行仍按
                // 旧名字分支受理（保留一个发布周期），命中时打一次性的
                // deprecation 告警；M3 删名字分支。双腿平仓各记在该策略的
                // (strategy, 各腿账户) 键下（`on_position_closed`），上面的
                // fold 已经是该策略的全口径合计，原样再报一遍专名字段，前端
                // 不必知道键形状；`arbActivePairs` 读配对簿的在册（非
                // Closed）配对数。未受理行不带这些键。
                // #1165 (L6 契约)：the arb face is evaluated for ENABLED
                // strategies only — a disabled row keeps its plain counters
                // (history never vanishes), but the acceptance verdict, the
                // rejection reason and the arb* fields stop being rebuilt
                // every cycle. A master-power-off arb can still be installed;
                // pre-#1165 it re-printed the declared-but-NOT-accepted WARN
                // per readout per cycle (live: 4+ lines per cycle).
                let arb_evaluated = enabled.contains(&name);
                let arb_accepted = if arb_evaluated {
                    self.engine
                        .as_ref()
                        .map(|e| e.pair_book_stats_accepted(&name, &self.pair_book))
                        .unwrap_or(false)
                } else {
                    false
                };
                // M2 deprecation bridge: the NAME branch (an exact
                // ARB_STRATEGY match) stays authoritative for one release
                // cycle. A row that rides the name instead of an accepted
                // declaration gets a one-shot (per process) deprecation warn;
                // a row whose declaration IS accepted rides the new path
                // silently.
                let name_bridge = arb_evaluated && name == ARB_STRATEGY && !arb_accepted;
                if name_bridge {
                    arb_name_branch_warn_once(&name);
                }
                if arb_accepted || name_bridge {
                    if let Some(reason) = self
                        .engine
                        .as_ref()
                        .and_then(|e| e.pair_book_stats_rejection_reason(&name, &self.pair_book))
                    {
                        // #189: the memo (and the log line) carry the ACCOUNT
                        // dimension. One package name runs as independent
                        // per-account scopes, so the same name can be
                        // unhappy on more than one account in the same
                        // cycle — warning once per name let the first
                        // account's verdict swallow every other account's
                        // line, and the operator read "only A is broken".
                        // The verdict predicate is name-keyed today (engine
                        // API), so every scope sees the same reason; that is
                        // exactly why the per-(account, name) memo is the
                        // right shape: it can never hide a scope, and when
                        // the predicate gains a per-account book the memo
                        // already has the dimension. Same-(account, strategy)
                        // repeats stay silent (the #1164 contract).
                        for account in accounts
                            .iter()
                            .map(|a| crate::model::AccountId::from(a.as_str()))
                        {
                            arb_declared_unaccepted_warn_on_change(&account, &name, reason);
                        }
                    }
                    row["arbNetPnlUsd"] = dec_json(acc.net_pnl_usd);
                    row["arbWins"] = serde_json::json!(acc.wins);
                    row["arbLosses"] = serde_json::json!(acc.losses);
                    row["arbClosedTrades"] = serde_json::json!(acc.closed_trades);
                    row["arbActivePairs"] =
                        serde_json::json!(self.pair_book.active_pairs_count(&name));
                }
                row
            })
            .collect()
    }

    /// PR H: per-STRATEGY accounting for ONE account — the same counters as
    /// `strategy_stats`, folded over a single account's scopes only. The
    /// strategy page slices with this so a strategy that trades on two
    /// accounts does not print account B's PnL on account A's page.
    pub fn strategy_stats_for_account(&self, account: &str) -> Vec<serde_json::Value> {
        let mut rows = self.strategy_stats();
        // Per-scope counters of just this account, folded back over the row's
        // name — the shape stays identical to `strategy_stats` (the panel's
        // table code renders one shape), only the counter values differ.
        for row in &mut rows {
            let Some(name) = row.get("name").and_then(|v| v.as_str()).map(String::from) else {
                continue;
            };
            // Per-account enablement: the (account, strategy) enablement set
            // (account.list -> Account.strategies) is the only truth for "is
            // this strategy enabled on THIS account". The global master switch
            // (`enabled_strategy_names`) is process-wide and must not be
            // reported as per-account enabled — that was the split-brain where
            // a default account with 0 enabled strategies showed every
            // registered strategy as enabled via engine.stats.
            let account_enabled = self
                .accounts()
                .account(&crate::account::AccountId::from(account))
                .map(|a| a.strategies.iter().any(|s| s.as_str() == name))
                .unwrap_or(false);
            row["enabled"] = serde_json::json!(account_enabled);
            // The arb totals the GLOBAL row just carried (the arb unit's whole
            // fold across its leg accounts); read before any slice overwrites
            // the row, and re-attached below so every account's page shows the
            // arb unit's combined take — the legs' own slices stay per-account
            // in the plain counters. RFC-645 A-1: which rows carry the arb*
            // keys was decided by the acceptance predicate in `strategy_stats`
            // (declaration accepted, or the M2 name bridge) — the global row's
            // `arbNetPnlUsd` presence IS the verdict, so this read follows it
            // verbatim and the slice re-attachment cannot drift from the row
            // that produced it.
            let arb_totals = if row.get("arbNetPnlUsd").is_some() {
                Some((
                    row.get("arbNetPnlUsd").cloned().unwrap_or_default(),
                    row.get("arbWins").cloned().unwrap_or_default(),
                    row.get("arbLosses").cloned().unwrap_or_default(),
                    row.get("arbClosedTrades").cloned().unwrap_or_default(),
                    row.get("arbActivePairs").cloned().unwrap_or_default(),
                ))
            } else {
                None
            };
            let one = self
                .strategy_accounting
                .get(&strategy_acc_key(&name, account))
                .cloned()
                .unwrap_or_default();
            row["ordersPlaced"] = serde_json::json!(one.placed);
            row["ordersRejected"] = serde_json::json!(one.rejected);
            row["limitRejected"] = serde_json::json!(one.limit_rejected);
            row["rejectionCauses"] = if one.rejection_causes.is_empty() {
                serde_json::Value::Null
            } else {
                serde_json::json!(one.rejection_causes)
            };
            let (round_trades, round_wins, round_losses, round_flat, round_win_rate) =
                one.round_tally();
            row["closedTrades"] = serde_json::json!(one.closed_trades);
            row["wins"] = serde_json::json!(one.wins);
            row["losses"] = serde_json::json!(one.losses);
            row["roundTrades"] = serde_json::json!(round_trades);
            row["roundWins"] = serde_json::json!(round_wins);
            row["roundLosses"] = serde_json::json!(round_losses);
            row["roundFlat"] = serde_json::json!(round_flat);
            row["roundWinRate"] = serde_json::json!(round_win_rate);
            row["feesUsd"] = dec_json(one.fees_usd);
            row["netPnlUsd"] = dec_json(one.net_pnl_usd);
            // Gate counts follow the account too: the engine folds them per
            // (strategy, account), so this account's page never prints a
            // sibling account's blocked/exempted numbers.
            let tally = self
                .engine
                .as_ref()
                .map(|e| e.gate_tally_for_account(&name, account))
                .unwrap_or_default();
            row["blockedTiming"] = serde_json::json!(tally.blocked_timing);
            row["blockedMomentum"] = serde_json::json!(tally.blocked_momentum);
            row["gateExemptedTiming"] = serde_json::json!(tally.exempted_timing);
            row["gateExemptedMomentum"] = serde_json::json!(tally.exempted_momentum);
            // Open exposure: THIS account's slice of the strategy.
            let opens: Vec<&crate::position::OpenPosition> = self
                .positions
                .open_positions()
                .iter()
                .filter(|p| p.strategy == name && p.account_id.as_str() == account)
                .collect();
            row["openPositions"] = serde_json::json!(opens.len());
            row["openNotionalUsd"] = dec_json(opens.iter().map(|p| p.cost_usd).sum());
            // The arb unit's combined take rides EVERY account's page
            // (契约：无论面板选哪个账户，套利行显示套利单元合计收益).
            if let Some((net, wins, losses, closed, pairs)) = arb_totals {
                row["arbNetPnlUsd"] = net;
                row["arbWins"] = wins;
                row["arbLosses"] = losses;
                row["arbClosedTrades"] = closed;
                row["arbActivePairs"] = pairs;
            }
        }
        rows
    }

    /// Shared Fast-Path Pipeline latency telemetry handle.
    pub fn fastpath(&self) -> &std::sync::Arc<crate::fastpath::FastPathTelemetry> {
        &self.fastpath
    }

    /// Diagnostic snapshot: feed counters + engine trend/confirmed state.
    pub fn engine_stats(&self) -> serde_json::Value {
        self.engine_stats_at(now_ms())
    }

    /// E29 (§12.2): `kline.history` body — the aggregator's closed tail plus
    /// the still-growing bar as the last element. A core without an engine
    /// answers the empty list: the documented envelope for "no bars exist",
    /// exactly what the Wave-0 placeholder arm used to answer.
    pub fn kline_history(
        &self,
        symbol: &str,
        interval: crate::kline::KlineInterval,
        limit: usize,
    ) -> Vec<crate::kline::Kline> {
        self.engine
            .as_ref()
            .map(|e| e.kline_history(symbol, interval, limit))
            .unwrap_or_default()
    }

    /// E29: aggregation counters for the stats surface (§10.3: drops must be
    /// visible). Zeros when no engine is attached.
    pub fn kline_stats(&self) -> Option<crate::kline::AggregatorStats> {
        self.engine.as_ref().map(|e| e.kline_stats())
    }

    /// The same snapshot as of an explicit instant. The token lists are sorted:
    /// their source is a `HashSet`, whose iteration order is randomised per
    /// process, and a report that shuffles between runs cannot be diffed.
    pub fn engine_stats_at(&self, as_of_ms: i64) -> serde_json::Value {
        // P0 #670: fd 配额使用率——EMFILE 自旋（accept 刷日志写满磁盘）的
        // 前夜观测。只在本次 stats 求值时算一次（面板轮询频率），不在数据/
        // 订单路径上。open/usagePct 在 macOS 上为 null（无 procfs），
        // critical 随之恒 false。
        // Cache fd_usage() with a 5s TTL so frequent UI `engine.stats` polls
        // do not scan `/proc/self/fd` while holding `core.lock()`.
        let probe_fd = {
            static FD_CACHE: std::sync::OnceLock<
                std::sync::Mutex<(i64, Option<crate::probe::FdUsage>)>,
            > = std::sync::OnceLock::new();
            let cache = FD_CACHE.get_or_init(|| std::sync::Mutex::new((0, None)));
            let mut guard = cache.lock().unwrap_or_else(|p| p.into_inner());
            if guard.0 == 0 || as_of_ms.saturating_sub(guard.0) >= 5_000 {
                guard.1 = crate::probe::fd_usage();
                guard.0 = as_of_ms;
            }
            guard.1.clone()
        };
        let probe_fd_json = serde_json::json!({
            "soft": probe_fd.as_ref().map(|u| u.soft),
            "hard": probe_fd.as_ref().map(|u| u.hard),
            "open": probe_fd.as_ref().and_then(|u| u.open),
            "usagePct": probe_fd.as_ref().and_then(|u| u.usage_pct()),
            "critical": probe_fd.as_ref().is_some_and(|u| u.critical()),
        });
        // #1057 阻断3：全局熔断单点化 — tradingFrozen 只读 GLOBAL_KILL_ACCOUNT
        // 闸门（与 accountGates 同一真相源），不再独立读 risk.is_killed()。
        // unfreeze global 同时会 risk.resume()，两边保持一致。
        let trading_frozen = {
            let kill_gate = self.account_gate(GLOBAL_KILL_ACCOUNT);
            let active = kill_gate
                .is_some_and(|g| g.blocked && g.expires_at_ms.is_none_or(|exp| as_of_ms < exp));
            match kill_gate.filter(|_| active) {
                Some(g) => serde_json::json!({ "active": true, "reason": g.reason }),
                None => serde_json::json!({ "active": false }),
            }
        };
        let mut confirmed = self
            .engine
            .as_ref()
            .map(|e| e.confirmed_tokens().into_iter().collect::<Vec<_>>())
            .unwrap_or_default();
        confirmed.sort();
        let mut confirmed_detail = self
            .engine
            .as_ref()
            .map(|e| e.confirmed_diagnostics(as_of_ms))
            .unwrap_or_default();
        confirmed_detail.sort_by(|a, b| a["token"].as_str().cmp(&b["token"].as_str()));
        let blocked = self
            .engine
            .as_ref()
            .map(|e| {
                // Per-strategy attribution (E2-b / #27): the totals stay global,
                // and `byStrategy` names whose candidates each block belonged to.
                let mut by_strategy = serde_json::Map::new();
                for name in self.strategy_names() {
                    let t = e.gate_tally(&name);
                    if t.blocked_timing == 0 && t.blocked_momentum == 0 {
                        continue;
                    }
                    by_strategy.insert(
                        name,
                        serde_json::json!({
                            "timing": t.blocked_timing,
                            "momentum": t.blocked_momentum,
                        }),
                    );
                }
                let declared: Vec<serde_json::Value> = e
                    .declared_gate_exemptions()
                    .into_iter()
                    .map(|(name, x)| {
                        // D-31: name the remaining-time floor beside the gates, so
                        // "which opt-outs reach into the closing window" is
                        // answerable from the stats snapshot alone.
                        let mut v = serde_json::json!({ "strategy": name, "gates": x.gates() });
                        if let Some(n) = x.timing_min_time_left_sec {
                            v["timingFloorSec"] = serde_json::json!(n);
                        }
                        v
                    })
                    .collect();
                serde_json::json!({
                    "timing": e.blocked_timing_count(),
                    "momentum": e.blocked_momentum_count(),
                    "byStrategy": by_strategy,
                    "declaredExemptions": declared,
                })
            })
            .unwrap_or(serde_json::Value::Null);
        serde_json::json!({
            "books": self.stats.books,
            "tops": self.stats.tops,
            "spots": self.stats.spots,
            "rounds": self.stats.rounds,
            // #1274 / #277: JSONL append failure count + structured durability
            // fault status. When any persistence carrier (ledger journal, order
            // log, applied-fill idempotency log) latches a write failure, new
            // entries are refused fail-closed with `RiskRejected` while exits
            // keep flowing.
            "jsonlWriteFailures": crate::jsonl::append_failures(),
            "persistenceFault": self.persistence_fault_stats_json(),
            // issue #1199 R2: is the OPEN database an empty one? `true` = the
            // store is open and carries NO data (zero `account_risk` rows, no
            // `import_v1` marker) — the panel's reads and writes are landing
            // in a fresh file, the fact the boot WARN names. `false` covers
            // every other state: a database with data, an imported-but-empty
            // one (the marker says the importer ran), and the env-fallback
            // core with no store at all (there is no database to be empty —
            // the probe must not invent one). An older core omits the key;
            // the panel reads absence as "no claim".
            "dbEmpty": self.account_risk_db_is_empty(),
            // #377 (治 #2): archive verdict events replayed into the core —
            // settlements that came from the stream instead of the dry ladder.
            "resolutions": self.stats.resolutions,
            // #388: wallet-level cash rows credited from the stream — the
            // count and exact USD total per kind, so a report reconciles the
            // credit against the ledger it built.
            "cashflowRebates": self.stats.cashflow_rebates,
            "cashflowRewards": self.stats.cashflow_rewards,
            "cashflowRebatesUsd": dec_json(self.stats.cashflow_rebates_usd),
            "cashflowRewardsUsd": dec_json(self.stats.cashflow_rewards_usd),
            "evaluations": self.stats.evaluations,
            "funnel": self.funnel_view(),
            "diagnostics": self.diagnostics_view(self.accounts.display_id(), as_of_ms),
            "signals": self.stats.signals,
            "placeRejected": self.stats.place_rejected,
            "strategyLimitRejected": self.stats.strategy_limit_rejected,
            "venueRejected": self.stats.venue_rejected,
            "illegalPriceRejected": self.stats.illegal_price_rejected,
            "byAccount": &self.stats.by_account,
            // #180: the ONE panel-visible error slot — structured (code + when +
            // what), written by every internal refusal path, and read by the
            // panel's error banner. `code` is the same `CoreErrorCode`
            // vocabulary a rejected RPC carries in `data.coreCode`, so a client
            // that knows how to branch on one knows how to branch on the other.
            "lastError": match &self.last_error {
                Some(e) => serde_json::json!({
                    "tsMs": e.ts_ms,
                    "code": e.code,
                    "message": e.message,
                }),
                None => serde_json::Value::Null,
            },
            // Legacy spelling of the same record, kept because the shipped panel
            // (ui/webapp/webui/src/pages/Overview.vue) reads this key for its
            // "last trading error" banner. Same record, one writer, one
            // timestamp — never a second, staler copy. The message is rendered
            // exactly as this key always rendered it (`<code>: <message>`), so a
            // consumer that parsed the old string keeps working; `lastError`
            // above is the structured form to migrate to.
            "lastVenueError": match &self.last_error {
                Some(e) => serde_json::json!({
                    "tsMs": e.ts_ms,
                    "message": e.legacy_message(),
                }),
                None => serde_json::Value::Null,
            },
            // E31-b: how close the reconcile sweep is to freezing trading. The
            // counter is the missing half of the last error — the error says a
            // sweep failed, the counter says how many in a row, and the threshold
            // says when the freeze lands. Read-only: nothing here sets either
            // value, and the sweep's own success still resets the streak
            // (`Core::reconcile`). Exposed because the transition itself is only
            // reachable from a market plugin, so this is the only way an outside
            // observer (panel, gate) can see the kernel's own threshold.
            "reconcile": {
                "consecutiveSweepFailures": self.freeze_book.consecutive_sweep_failures,
                "freezeThreshold": SWEEP_FAILURE_FREEZE,
            },
            "selfCheck": match &self.last_self_check {
                Some(r) => serde_json::json!({
                    "ok": r.ok,
                    "tsMs": r.ts_ms,
                    "items": r.items.iter().map(|i| serde_json::json!({
                        "name": i.name, "ok": i.ok, "detail": i.detail,
                    })).collect::<Vec<_>>(),
                }),
                None => serde_json::Value::Null,
            },
            // #1057 阻断3：全局熔断单点化 — tradingFrozen 只读 GLOBAL_KILL_ACCOUNT
            // 闸门（与 accountGates 同一真相源），不再独立读 risk.is_killed()。
            // unfreeze global 同时会 risk.resume()，两边保持一致。值在函数
            // 开头（宏外部）已计算为 `trading_frozen`。
            "tradingFrozen": trading_frozen,
            // #1045: the single in-memory entry gate per account
            // (blocked / reason / reasonKind / sinceMs / expiresAtMs / actor).
            // Pure in-memory, a restart starts clean; expired DailyLoss gates
            // are dropped from stats entirely rather than shown as stale
            // blocked=false rows.
            "accountGates": self
                .account_gates()
                .iter()
                .filter(|(_, g)| g.expires_at_ms.is_none_or(|expires| as_of_ms < expires))
                .map(|(id, g)| {
                    // #1045 BLOCK-3: report the EFFECTIVE blocked state (expired
                    // DailyLoss gates read as not-blocked), not the stale stored
                    // `g.blocked`, so a gate that expired at UTC day roll shows
                    // blocked=false while entries are in fact allowed.
                    let effectively_blocked = self.account_gate_blocked(id, as_of_ms);
                    serde_json::json!({
                        "account": id.as_str(),
                        "blocked": effectively_blocked,
                        "reason": g.reason,
                        "reasonKind": g.reason_kind,
                        "sinceMs": g.since_ms,
                        "expiresAtMs": g.expires_at_ms,
                        "actor": g.actor,
                    })
                })
                .collect::<Vec<_>>(),
            // In-kernel accounting audit (issue #189): the latest verdict, so the
            // panel shows what the kernel itself concluded about the books.
            "accountingAudit": self.accounting_audit_view(),
            // #173: the day's realized-loss budget as the panel reads it —
            // visible even when healthy, so "is the breaker armed, and against
            // what cap?" is answerable without grepping the startup log.
            // The daily budget is PER-ACCOUNT (2026-10-25 verdict): the card
            // mirrors the DISPLAY account's day (the panel follows the account
            // everywhere since #592), and carries every account's day beside it
            // so no book's freeze is invisible.
            "dailyLoss": {
                "account": self.accounts.display_id(),
                "dayIndex": self.positions.daily_state_for(self.accounts.display_id()).day_index,
                "realizedPnlUsd": self
                    .positions
                    .daily_pnl_for(self.accounts.display_id()),
                "limitUsd": self
                    .positions
                    .effective_daily_loss_limit_for_public(self.accounts.display_id()),
                "openingEquityUsd": self
                    .positions
                    .daily_state_for(self.accounts.display_id())
                    .opening_equity_usd,
                // P1 #235: WHICH book that base belongs to ("dry"/"live", null
                // when the day predates the field). The cap is only as
                // meaningful as the account it is a share of, and the panel
                // used to show a self-consistent pair of numbers from two
                // different books.
                "equityBasis": self
                    .positions
                    .daily_state_for(self.accounts.display_id())
                    .equity_basis,
                "tripped": self
                    .positions
                    .daily_loss_tripped_for(self.accounts.display_id()),
                "trippedAtMs": self
                    .positions
                    .daily_state_for(self.accounts.display_id())
                    .tripped_at_ms,
                "anyTripped": self
                    .positions
                    .daily_states()
                    .values()
                    .any(|s| s.tripped),
                "accounts": self
                    .positions
                    .daily_states()
                    .iter()
                    .map(|(id, s)| {
                        // 下一 UTC 日零点：DailyLoss 闸门在此自动到期、恢复入场权限
                        //（daily_loss_gate.rs 同一公式），面板直接读，不做前端估算。
                        let reset_at_ms =
                            s.day_index.map(|d| (d + 1) * crate::position::DAY_MS);
                        serde_json::json!({
                            "account": id.as_str(),
                            "realizedPnlUsd": s.realized_pnl_usd,
                            "tripped": s.tripped,
                            "dayIndex": s.day_index,
                            "resetAtMs": reset_at_ms,
                        })
                    })
                    .collect::<Vec<_>>(),
                // #177: protective stops the wick guard withheld — "should have
                // triggered" is a number on the panel, not a silent no-op.
                "suppressedStops": self.positions.suppressed_stop_count(),
            },
            // #205: how stale a book may be before the engine stops pricing off
            // it — the value that actually gates entries, read off the engine
            // that applies it (a backtest can configure its own). "How long
            // after the feed goes quiet does the bot stop trading?" is a runtime
            // question and must be answerable from the panel.
            "orderbookFreshness": self.orderbook_freshness_view(),
            // P0 #202: what ONE order can commit on THIS account. The ceiling is
            // read off the kernel's own knobs — no ticket can hold more than
            // `max_shares` (every leg is clamped to it) or pay over `max_price`
            // a share, and when the equity-relative cap is armed the
            // `balance × k` bound applies on top. `scripts/risk-sizing-check.mjs`
            // asserts exactly the last line of this block on a live dry core.
            "sizing": self.sizing_view(),
            // #190: the pending-close exit-reason table — how many reasons are
            // held against the bound, and what the two clean-up paths removed.
            // `orphaned` must read 0: an entry whose position is gone is the
            // ghost reason the table used to accumulate.
            "exitReasons": self.exit_reasons_view(),
            // Settlement & redemption (issue #175): settled-but-unredeemed claims
            // are money the chain still owes, and this is where the panel sees
            // them — the same outlet as everything else, no new event type.
            "settlement": self.settlement_view(as_of_ms),
            "blocked": blocked,
            "confirmed": confirmed,
            "confirmedDetail": confirmed_detail,
            "strategies": self.strategy_stats(),
            "archive": self
                .event_archive
                .as_ref()
                .map(|a| serde_json::to_value(a.status()).unwrap_or(serde_json::Value::Null))
                .unwrap_or(serde_json::Value::Null),
            // E29 (§12.2/§10.3): the K-line aggregator's counters — drops MUST
            // be visible (§10.3), and this is where an outside observer sees
            // them. `droppedOutOfOrder` counts discarded late ticks,
            // `noDataBars` counts silently skipped empty buckets. Null when no
            // engine is attached (same posture as `archive`).
            "kline": self
                .kline_stats()
                .map(|s| serde_json::to_value(s).unwrap_or(serde_json::Value::Null))
                .unwrap_or(serde_json::Value::Null),
            // 环境差异排查探针（任务二 1-3）：时钟偏差 / 数据流断流 / spot
            // 失效的观测面。字段名即契约（tests/env_probes.rs 钉死）：
            // * ntp: 上次 SNTP 测量（offsetMs/skewRed/失败计数）
            // * tickHealth: 最近 10s 汇总（窗口 tick 数/零 tick token/最长
            //   静默/断流 warn 计数）
            // * spot: 停更监控（最近更新时刻/停更时长/warn 计数）
            // * fd: P0 #670 的 fd 配额使用率（函数开头算好的 probe_fd_json）。
            "probe": serde_json::json!({
                "ntp": {
                    "synced": self.probe_health.probe_ntp.last_offset_ms.is_some(),
                    "offsetMs": self.probe_health.probe_ntp.last_offset_ms,
                    "skewRed": self.probe_health.probe_ntp.skew_red(),
                    "failures": self.probe_health.probe_ntp.failures,
                    "lastCheckMs": self.probe_health.probe_ntp.last_check_ms,
                },
                "tickHealth": {
                    // 进行中的窗口计数（实时）。汇总不立刻清零：值被
                    // capture 留档，下一个非汇总 tick 才重新计数——
                    // 汇总瞬间读 stats 必须还能看到刚结束的窗口。
                    "windowTicks": self.probe_health.probe_ticks.window_ticks,
                    "zeroTickTokens": self.probe_health.probe_last_zero,
                    "maxSilenceMs": self.probe_health.probe_last_max_silence_ms,
                    "streamBreakWarnings": self.probe_health.probe_ticks.stream_break_warnings,
                    "lastSummaryMs": self.probe_health.probe_ticks.last_summary_ms,
                },
                "spot": {
                    "lastSeenMs": self.probe_health.probe_spot.last_seen_ms,
                    "staleMs": self.probe_health.probe_last_spot_stale_ms,
                    "staleWarnings": self.probe_health.probe_spot.stale_warnings,
                },
                "fd": probe_fd_json,
            }),
        })
    }

    /// Read-only end-to-end entry funnel view: market arrival → engine
    /// evaluation & strategy calls → pre-order gates → 5-stage admission
    /// pipeline → fills and resting-maker guard cancellations.
    pub(crate) fn funnel_view(&self) -> serde_json::Value {
        let engine = self
            .engine
            .as_ref()
            .map(|e| serde_json::to_value(e.funnel_stats()).unwrap_or(serde_json::Value::Null))
            .unwrap_or(serde_json::Value::Null);
        serde_json::json!({
            "luaEvaluations": self.stats.lua_evaluations,
            "engine": engine,
            "admission": &self.stats.funnel,
        })
    }

    /// Deterministic end-to-end live/dry zero-trade & rejection diagnostics
    /// for one account, consumed by WebUI (`LiveDiagnosticsCard.vue` and
    /// `HftPage.vue`) and `scripts/diagnose.mjs`. Strictly separates safe
    /// configuration remediation (`L2_CONFIRM`) from hard risk/funding gates
    /// (`L3_BLOCKED`, never auto-bypassed).
    pub fn diagnostics_view(&self, account_id: &str, as_of_ms: i64) -> serde_json::Value {
        let acct_id = crate::model::AccountId::from(account_id);
        let acct = self.accounts.account(&acct_id);
        let venue = acct.map(|a| a.venue.clone()).unwrap_or_default();
        let trading_enabled = acct.is_some_and(|a| a.trading_enabled);
        let trading_assets = acct.map(|a| a.assets.clone()).unwrap_or_default();
        let enabled_strategies = acct.map(|a| a.strategies.clone()).unwrap_or_default();
        let auto_route = self.spot_panic_guard.auto_route_enabled();
        let (min_shares, max_shares) = self.config.share_band_for(account_id);
        let size_pct = self
            .config
            .account_size_pct
            .get(account_id)
            .copied()
            .unwrap_or(self.config.size_pct);
        let max_slip = self.config.effective_max_slippage_tolerance(account_id);
        let close_only = self.config.effective_close_only(account_id);
        let (round_duration_sec, round_duration_source) =
            match self.config.account_round_durations.get(account_id).copied() {
                Some(sec) => (sec, "account_sql"),
                None => (
                    self.config.default_round_duration_sec,
                    self.config.round_duration_source,
                ),
            };
        let open_positions = self
            .positions
            .open_positions()
            .iter()
            .filter(|p| p.account_id.as_str() == account_id)
            .count();

        let mut items: Vec<serde_json::Value> = Vec::new();
        let push_item = |items: &mut Vec<serde_json::Value>,
                         code: &str,
                         layer: &str,
                         severity: &str,
                         title: &str,
                         detail: String,
                         fix: Option<(&str, &str)>| {
            let fix_json = fix.map(|(kind, label)| {
                serde_json::json!({
                    "kind": kind,
                    "label": label,
                    "safeLevel": "L2_CONFIRM",
                })
            });
            items.push(serde_json::json!({
                "code": code,
                "layer": layer,
                "severity": severity,
                "title": title,
                "detail": detail,
                "fixAction": fix_json,
            }));
        };

        // 1. Hard risk / durability blockers (L3: never auto-bypassed).
        let kill_gate = self.account_gate(GLOBAL_KILL_ACCOUNT);
        if kill_gate.is_some_and(|g| g.blocked && g.expires_at_ms.is_none_or(|exp| as_of_ms < exp))
        {
            let reason = kill_gate
                .map(|g| g.reason.clone())
                .unwrap_or_else(|| "已冻结新开仓".to_string());
            push_item(
                &mut items,
                "global_kill_switch",
                "risk",
                "blocker",
                "全局急停开关已触发",
                reason,
                None,
            );
        }

        let audit_view = self.accounting_audit_view();
        if audit_view
            .get("halted")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        {
            let summary = audit_view
                .get("summary")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("本地账本不变量对账异常")
                .to_string();
            push_item(
                &mut items,
                "accounting_audit_halted",
                "ledger",
                "blocker",
                "本地账本审计已暂停开仓",
                summary,
                None,
            );
        }

        let jsonl_failures = crate::jsonl::append_failures();
        if jsonl_failures > 0 {
            push_item(
                &mut items,
                "persistence_fault",
                "storage",
                "blocker",
                "持久化落盘故障",
                format!("累计 {jsonl_failures} 次 JSONL 写失败，内核已 fail-closed 暂停开仓"),
                None,
            );
        }

        if self.account_gate_blocked(account_id, as_of_ms) {
            let reason = self
                .account_gate(account_id)
                .map(|g| g.reason.clone())
                .unwrap_or_else(|| "账户门禁拦截新开仓".to_string());
            push_item(
                &mut items,
                "account_gate_blocked",
                "risk",
                "blocker",
                "账户风控门禁已拦截",
                reason,
                None,
            );
        }

        // 2. Account operational posture (L2 safe config fixes).
        if acct.is_some() && !trading_enabled {
            push_item(
                &mut items,
                "account_trading_disabled",
                "account",
                "blocker",
                "账户交易开关已关闭",
                format!("账户 `{account_id}` 的 trading_enabled=false，所有新开仓被拒绝"),
                Some(("enable_trading", "开启账户交易开关")),
            );
        }

        if close_only {
            push_item(
                &mut items,
                "account_close_only",
                "account",
                "blocker",
                "账户处于只平不开（Close-Only）模式",
                format!("账户 `{account_id}` 启用了 runtime.close_only，只允许平仓退出"),
                Some(("disable_close_only", "关闭只平不开模式")),
            );
        }

        if self.account_risk_db.is_some() && acct.is_some() && trading_assets.is_empty() {
            push_item(
                &mut items,
                "empty_trading_assets",
                "config",
                "blocker",
                "交易币对集合为空",
                "当前账户未配置交易币对，行情发现与现货订阅均保持空闲（0 信号）".to_string(),
                Some(("seed_default_assets", "一键勾选全部 7 币对")),
            );
        }

        // 3. LIVE-mode readiness & balance diagnostics (L3 hard checks + safe small-equity remediation).
        let effective_floor = min_shares.max(Decimal::from(5));
        let ledger_snap = self.accounts.ledger_of(&acct_id).ok();
        let venue_reported = ledger_snap.is_some_and(|l| l.venue_reported());
        let cash_balance = ledger_snap.map(|l| l.balance()).unwrap_or(Decimal::ZERO);
        let cash_available = ledger_snap.map(|l| l.available()).unwrap_or(Decimal::ZERO);
        let account_equity = self.account_total_equity(&acct_id);
        let opening_equity = acct.and_then(|a| a.opening_equity);
        let size_pct_skips = self
            .engine
            .as_ref()
            .map(|e| e.size_pct_skip_count())
            .unwrap_or(0);

        if self.policies.execution.is_external_venue() {
            if let Some(sc) = self.last_self_check.as_ref()
                && !sc.ok
            {
                let failed_items: Vec<String> = sc
                    .items
                    .iter()
                    .filter(|i| !i.ok)
                    .map(|i| format!("{}: {}", i.name, i.detail))
                    .collect();
                let detail = if failed_items.is_empty() {
                    "交易所启动自检未通过，实盘开仓已暂停".to_string()
                } else {
                    format!("交易所实盘自检失败：{}", failed_items.join("；"))
                };
                push_item(
                    &mut items,
                    "live_self_check_failed",
                    "account",
                    "blocker",
                    "实盘交易所自检未通过",
                    detail,
                    None,
                );
            }
            let creds_loaded = self.is_account_credentials_loaded(account_id);
            if acct.is_some() && !creds_loaded && !venue_reported {
                push_item(
                    &mut items,
                    "live_credentials_missing",
                    "account",
                    "blocker",
                    "实盘凭证未加载",
                    format!(
                        "账户 `{account_id}` 处于 LIVE 模式但未检测到已加载的交易所凭证，无法签名下单，请在插件/凭证配置中检查私钥与 API 密钥"
                    ),
                    None,
                );
            } else if !venue_reported {
                push_item(
                    &mut items,
                    "live_balance_unreported",
                    "account",
                    "blocker",
                    "实盘钱包余额尚未同步",
                    "尚未收到交易所真实 USDC 余额回报，请检查代理连通性、API 认证或合约授权（Allowance）".to_string(),
                    None,
                );
            } else {
                let min_lot_floor_usd = effective_floor * rust_decimal_macros::dec!(0.90);
                if cash_available < min_lot_floor_usd && open_positions == 0 {
                    push_item(
                        &mut items,
                        "live_balance_below_venue_min",
                        "sizing",
                        "blocker",
                        "实盘可用余额低于交易所最低下单门槛",
                        format!(
                            "当前可用余额 ${cash_available:.2}，低于最低 {effective_floor} 股所需约 ${min_lot_floor_usd:.2}，无法构造合法实盘订单"
                        ),
                        None,
                    );
                }
                if cash_balance > Decimal::ZERO
                    && opening_equity.is_some_and(|oe| oe <= Decimal::ZERO)
                {
                    push_item(
                        &mut items,
                        "live_opening_equity_zero",
                        "ledger",
                        "warn",
                        "期初本金锚点为 0（等待下拍余额同步自动校准）",
                        format!(
                            "当前余额 ${cash_balance:.2} 但期初本金记录为 0，内核将在下一次余额同步时自动校准为当前真实本金"
                        ),
                        None,
                    );
                }
            }
        }

        // 3b. Share-band & small-equity sizing deadlock checks.
        let min_lot_92_usd = effective_floor * rust_decimal_macros::dec!(0.92);
        if size_pct > Decimal::ZERO && account_equity > Decimal::ZERO {
            let budget_usd = account_equity * size_pct / Decimal::ONE_HUNDRED;
            if budget_usd < min_lot_92_usd {
                let fix = if account_equity >= rust_decimal_macros::dec!(18.50) {
                    Some((
                        "fix_small_equity_sizing",
                        "一键适配小资金定寸（25% 权益 + $6 单笔硬顶）",
                    ))
                } else {
                    None
                };
                push_item(
                    &mut items,
                    "live_small_equity_sizing_deadlock",
                    "sizing",
                    "blocker",
                    "小资金按比例定寸低于最低 5 股门槛（静默跳过）",
                    format!(
                        "当前账户权益 ${account_equity:.2} × 单笔占比 {size_pct}% = 预算 ${budget_usd:.2} < 最低 {effective_floor} 股成本约 ${min_lot_92_usd:.2}（已静默跳过 {size_pct_skips} 次信号）；{}",
                        if fix.is_some() {
                            "可点击一键适配为 25% 权益 + $6 单笔硬顶以安全满足最低 5 股门槛"
                        } else {
                            "建议充值至 $20 以上或按最低 5 股成本调整单笔权益占比"
                        }
                    ),
                    fix,
                );
            }
        }

        if max_shares > Decimal::ZERO && max_shares < min_shares {
            push_item(
                &mut items,
                "share_band_invalid",
                "sizing",
                "blocker",
                "最大份额小于最小份额",
                format!("max_shares={max_shares} < min_shares={min_shares}，无法构造合法订单"),
                Some((
                    "fix_share_band",
                    "一键修复仓位参数（min_shares=5，max_shares=100000，25% 权益）",
                )),
            );
        } else if auto_route && max_shares > Decimal::ZERO {
            let high_px_scaled = max_shares * rust_decimal_macros::dec!(0.30);
            if high_px_scaled < effective_floor {
                push_item(
                    &mut items,
                    "share_band_deadlock",
                    "sizing",
                    "blocker",
                    "最大股数上限过小，触发高价带缩仓死锁",
                    format!(
                        "max_shares={max_shares} 经智能路由高价带缩仓（0.30x）后仅 {high_px_scaled:.2} 股 < 最低门槛 {effective_floor} 股（且 BK_SIZE_PCT={size_pct}%），0.85+ 信号会被定寸阶段静默丢弃"
                    ),
                    Some((
                        "fix_share_band",
                        "一键解除死锁（min_shares=5，max_shares=100000，25% 权益）",
                    )),
                );
            }
        }

        // 3c. Drawdown high-water throttle visibility: surface when peak equity
        // is actively compressing order size (`dd_scale < 1.0`) so small-equity
        // LIVE accounts never silently deadlock on stale or post-withdrawal peaks.
        if account_equity > Decimal::ZERO
            && let Some(&peak_eq) = self.account_peak_equity.get(account_id)
            && peak_eq > account_equity
        {
            let dd_scale = crate::fair_value::drawdown_size_scale(peak_eq, account_equity);
            if dd_scale < Decimal::ONE {
                let dd_pct = ((peak_eq - account_equity) * Decimal::ONE_HUNDRED) / peak_eq;
                let sev = "warn";
                push_item(
                    &mut items,
                    "drawdown_throttle_active",
                    "sizing",
                    sev,
                    "回撤缩仓正在压缩开仓份额",
                    format!(
                        "当前权益 ${account_equity:.2} 低于记录高点 ${peak_eq:.2}（回撤 {dd_pct:.1}%），回撤系数 dd_scale={dd_scale}；若为提现或旧模拟盘残留高点，请重置高点或补充资金"
                    ),
                    None,
                );
            }
        }

        // 4. Round-family mismatch check (especially fatal on LowSpec soft-unload).
        let has_5m_strategies = enabled_strategies.iter().any(|s| {
            s.contains("_5m_")
                || s == "sol_xrp_late_confirm_taker"
                || s == "mined_panic_flight_winner_g1_1"
                || s == "elevated_vol_breakout_maker"
        });
        if round_duration_sec != 300 && (has_5m_strategies || auto_route) {
            let sev = if self.config.low_spec_mode {
                "blocker"
            } else {
                "warn"
            };
            let fix = if open_positions == 0 {
                Some(("switch_round_5m", "一键切换至 5m（300s）轮次"))
            } else {
                None
            };
            let source_label = match round_duration_source {
                "account_sql" => "账户配置",
                "flag" => "启动参数",
                "env" => "环境变量",
                "default" => "系统默认",
                other => other,
            };
            push_item(
                &mut items,
                "round_family_mismatch",
                "config",
                sev,
                "轮次周期与 5m 策略家族不匹配",
                format!(
                    "当前轮次为 {}s（来源: {source_label}），但活跃策略面向 5m（300s）市场{}；{}",
                    round_duration_sec,
                    if self.config.low_spec_mode {
                        "，且 VPS 低配模式会软卸载非锚定 5m 市场"
                    } else {
                        ""
                    },
                    if open_positions > 0 {
                        format!("当前有 {open_positions} 笔持仓，请先平仓后在行情页切至 5m")
                    } else {
                        "可在行情页或点击按钮切至 5m".to_string()
                    }
                ),
                fix,
            );
        }

        // 5. Strategy activation check.
        let ef = self.engine.as_ref().map(|e| e.funnel_stats());
        let zero_active_cycles = ef.as_ref().map_or(0, |x| x.zero_active_strategy_cycles);
        if !auto_route && enabled_strategies.is_empty() {
            push_item(
                &mut items,
                "zero_active_strategies",
                "strategy",
                "blocker",
                "未启用任何策略且智能路由已关闭",
                format!(
                    "账户 `{account_id}` 启用策略数为 0（累计 {zero_active_cycles} 次空评估周期），不会产生任何信号"
                ),
                Some(("enable_auto_route", "一键开启智能路由")),
            );
        }

        // 6. Market data & spot feed health (L3/Infra: observe & report).
        let window_ticks = self.probe_health.probe_last_window_ticks;
        let zero_tick_tokens = self.probe_health.probe_last_zero.len();
        if self.stats.books == 0 && self.stats.rounds > 0 {
            push_item(
                &mut items,
                "feed_books_empty",
                "feed",
                "blocker",
                "尚未收到盘口订单簿数据",
                "已发现轮次市场但 books=0，请检查交易所 WebSocket 连通性或代理配置".to_string(),
                None,
            );
        } else if window_ticks == 0 && zero_tick_tokens > 0 {
            push_item(
                &mut items,
                "feed_books_silent",
                "feed",
                "warn",
                "当前窗口无盘口更新",
                format!("窗口内 0 ticks（{zero_tick_tokens} 个零 tick token），行情流可能正在重连"),
                None,
            );
        }

        let spot_stale_ms = self.probe_health.probe_last_spot_stale_ms;
        if self.stats.books > 0 && self.stats.spots == 0 {
            push_item(
                &mut items,
                "feed_spot_missing",
                "feed",
                "blocker",
                "现货流无数据（spots=0）",
                "已有盘口但未收到任何现货价格，现货驱动型 5m 策略将全部 0 信号；请检查 Binance 现货 WS 是否被地理 451 拦截或代理设置".to_string(),
                None,
            );
        } else if let Some(stale) = spot_stale_ms
            && stale >= crate::probe::SPOT_STALE_WARN_MS
        {
            push_item(
                &mut items,
                "feed_spot_stale",
                "feed",
                "warn",
                "现货行情停更",
                format!("现货已静默 {stale} ms，超过告警阈值，现货信号可能失效"),
                None,
            );
        }

        // 7. Rejection storm check & top causes aggregation.
        let mut cause_rows: Vec<(String, String, u64)> = Vec::new();
        for (raw_key, acc) in &self.strategy_accounting {
            let Some((strat, acct_key)) = raw_key.split_once('\u{1}') else {
                continue;
            };
            if acct_key != account_id {
                continue;
            }
            for (cause, &cnt) in &acc.rejection_causes {
                if cnt > 0 {
                    cause_rows.push((cause.clone(), strat.to_string(), cnt));
                }
            }
        }
        cause_rows.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
        let top_rejection_causes: Vec<serde_json::Value> = cause_rows
            .iter()
            .take(8)
            .map(|(cause, strat, cnt)| {
                serde_json::json!({
                    "cause": cause,
                    "strategy": strat,
                    "count": cnt,
                })
            })
            .collect();

        let af = &self.stats.funnel;
        let total_stage_rej = af.rejected_stage1_preflight
            + af.rejected_stage2_account_venue
            + af.rejected_stage3_risk_route
            + af.rejected_stage4_liquidity
            + af.rejected_stage5_submit
            + af.entry_submitted_rejected;
        if af.entry_attempts >= 3 && af.entry_admitted == 0 && total_stage_rej > 0 {
            let top_hint = cause_rows
                .first()
                .map(|(c, s, n)| format!("最高频原因：{c}（{s}，{n} 次）"))
                .unwrap_or_else(|| "请查看最近错误与 5 阶段拦截计数".to_string());
            push_item(
                &mut items,
                "high_rejection_rate",
                "admission",
                "warn",
                "入场信号 100% 被拒单",
                format!(
                    "累计尝试下单 {} 次，已受理 0 次，拒单 {} 次（S1预检={} S2账户={} S3风控路由={}(Alpha={} Risk={}) S4流动性={} S5提交={}）；{top_hint}",
                    af.entry_attempts,
                    total_stage_rej,
                    af.rejected_stage1_preflight,
                    af.rejected_stage2_account_venue,
                    af.rejected_stage3_risk_route,
                    af.rejected_stage3_alpha_route,
                    af.rejected_stage3_risk_engine,
                    af.rejected_stage4_liquidity,
                    af.rejected_stage5_submit,
                ),
                None,
            );
        }

        // 7b. Rolling 1-hour execution latency & venue rejection telemetry
        // (derived from OME order history for this account).
        let window_cutoff_ms = as_of_ms.saturating_sub(3_600_000);
        let mut recent_orders = 0u64;
        let mut recent_entries = 0u64;
        let mut recent_filled = 0u64;
        let mut recent_rejected = 0u64;
        let mut recent_entry_rejected = 0u64;
        let mut place_latencies_ms: Vec<i64> = Vec::new();
        let mut order_reject_counts: std::collections::BTreeMap<String, u64> =
            std::collections::BTreeMap::new();
        for o in self.ome.all() {
            if o.account_id.as_str() != account_id || o.submitted_at_ms < window_cutoff_ms {
                continue;
            }
            recent_orders += 1;
            let is_exit = crate::risk::is_close_intent(&o.internal_key) || o.side == Side::Sell;
            if !is_exit {
                recent_entries += 1;
            }
            match o.status {
                crate::model::OrderStatus::Filled | crate::model::OrderStatus::PartiallyFilled => {
                    recent_filled += 1;
                }
                crate::model::OrderStatus::Rejected => {
                    recent_rejected += 1;
                    if !is_exit {
                        recent_entry_rejected += 1;
                    }
                    let reason = o
                        .rejected_reason
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("unknown")
                        .to_string();
                    *order_reject_counts.entry(reason).or_insert(0) += 1;
                }
                _ => {}
            }
            if o.updated_at_ms > o.submitted_at_ms
                && matches!(
                    o.status,
                    crate::model::OrderStatus::Filled
                        | crate::model::OrderStatus::Rejected
                        | crate::model::OrderStatus::PartiallyFilled
                )
            {
                let dt = o.updated_at_ms.saturating_sub(o.submitted_at_ms);
                // Exclude multi-second resting maker fills when measuring
                // immediate Taker/place round-trip latency.
                if o.mode == crate::model::FillPolicy::Taker || dt <= 5_000 {
                    place_latencies_ms.push(dt);
                }
            }
        }
        place_latencies_ms.sort_unstable();
        let percentile = |vals: &[i64], pct: usize| -> Option<i64> {
            if vals.is_empty() {
                return None;
            }
            let idx = ((vals.len().saturating_sub(1)) * pct) / 100;
            Some(vals[idx])
        };
        let place_latency_p50_ms = percentile(&place_latencies_ms, 50);
        let place_latency_p95_ms = percentile(&place_latencies_ms, 95);
        let recent_reject_rate_pct = if recent_entries > 0 {
            (recent_entry_rejected as f64 / recent_entries as f64) * 100.0
        } else {
            0.0
        };
        let mut order_reject_vec: Vec<(String, u64)> = order_reject_counts.into_iter().collect();
        order_reject_vec.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let top_order_reject_reasons: Vec<serde_json::Value> = order_reject_vec
            .iter()
            .take(5)
            .map(|(reason, cnt)| serde_json::json!({ "reason": reason, "count": cnt }))
            .collect();

        if recent_entries >= 3 && recent_reject_rate_pct >= 40.0 {
            let top_reason = order_reject_vec
                .first()
                .map(|(r, n)| format!("{r}（{n} 次）"))
                .unwrap_or_else(|| "未知原因".to_string());
            push_item(
                &mut items,
                "live_high_venue_reject_rate",
                "execution",
                "warn",
                "近 1 小时交易所拒单率偏高",
                format!(
                    "近 1 小时入场发单 {recent_entries} 笔中被拒 {recent_entry_rejected} 笔（拒单率 {recent_reject_rate_pct:.0}%）；最高频原因：{top_reason}"
                ),
                None,
            );
        }
        if self.policies.execution.is_external_venue()
            && place_latencies_ms.len() >= 2
            && let Some(p95) = place_latency_p95_ms
            && p95 >= 450
        {
            let p50 = place_latency_p50_ms.unwrap_or(p95);
            push_item(
                &mut items,
                "live_place_latency_elevated",
                "execution",
                "warn",
                "实盘下单延迟偏高（> 450ms）",
                format!(
                    "近 1 小时实盘下单耗时 P50={p50}ms / P95={p95}ms，偏高延迟会导致 5m 突破 FAK 拒单率上升，请检查代理链路或时钟校准"
                ),
                None,
            );
        }
        if auto_route && !trading_assets.is_empty() {
            let default_7 = crate::risk::account_store::default_trading_assets();
            let missing: Vec<String> = default_7
                .into_iter()
                .filter(|a| !trading_assets.iter().any(|cur| cur.eq_ignore_ascii_case(a)))
                .collect();
            if !missing.is_empty() {
                push_item(
                    &mut items,
                    "trading_assets_incomplete",
                    "config",
                    "warn",
                    "智能路由订阅币对未覆盖默认 7 币池",
                    format!(
                        "当前仅订阅 {} 个币种，缺少 {}；若需与完整 7 币高频策略池对齐，请在交易币对弹窗勾选补齐",
                        trading_assets.len(),
                        missing.join("/")
                    ),
                    None,
                );
            }
        }

        let blocker_count = items
            .iter()
            .filter(|i| i.get("severity").and_then(serde_json::Value::as_str) == Some("blocker"))
            .count();
        let warn_count = items
            .iter()
            .filter(|i| i.get("severity").and_then(serde_json::Value::as_str) == Some("warn"))
            .count();
        let status = if blocker_count > 0 {
            "blocked"
        } else if warn_count > 0 {
            "warn"
        } else {
            "ok"
        };
        let summary = items
            .first()
            .and_then(|i| {
                let t = i.get("title")?.as_str()?;
                let d = i.get("detail")?.as_str()?;
                Some(format!("{t}：{d}"))
            })
            .unwrap_or_else(|| "行情流、仓位配置、策略路由与风控门禁均正常".to_string());

        serde_json::json!({
            "accountId": account_id,
            "hostProfile": if self.config.low_spec_mode { "low_spec" } else { "standard" },
            "mode": format!("{:?}", self.config.mode).to_ascii_lowercase(),
            "status": status,
            "blockerCount": blocker_count,
            "warnCount": warn_count,
            "summary": summary,
            "items": items,
            "topRejectionCauses": top_rejection_causes,
            "executionTelemetry": {
                "recentOrderCount": recent_orders,
                "recentEntryCount": recent_entries,
                "recentFilledCount": recent_filled,
                "recentRejectedCount": recent_rejected,
                "recentEntryRejectedCount": recent_entry_rejected,
                "recentRejectRatePct": (recent_reject_rate_pct * 10.0).round() / 10.0,
                "placeLatencyP50Ms": place_latency_p50_ms,
                "placeLatencyP95Ms": place_latency_p95_ms,
                "topOrderRejectReasons": top_order_reject_reasons,
                "fillModel": {
                    "isIdentity": self.config.fill_model.is_identity(),
                    "takerLatencyMs": self.config.fill_model.taker_latency_ms,
                    "takerRttMs": self.config.fill_model.taker_rtt_ms,
                    "makerLatencyMs": self.config.fill_model.maker_latency_ms,
                    "makerFillRule": self.config.fill_model.maker_fill_rule.as_str(),
                    "makerDepthShareBps": self.config.fill_model.maker_depth_share_bps,
                },
            },
            "configSnapshot": {
                "venue": venue,
                "tradingEnabled": trading_enabled,
                "autoRoute": auto_route,
                "roundDurationSec": round_duration_sec,
                "roundDurationSource": round_duration_source,
                "tradingAssets": trading_assets,
                "enabledStrategiesCount": enabled_strategies.len(),
                "minShares": min_shares.to_string(),
                "maxShares": max_shares.to_string(),
                "sizePct": size_pct.to_string(),
                "maxSlippageTolerance": max_slip.to_string(),
                "closeOnly": close_only,
                "openPositions": open_positions,
            }
        })
    }

    /// P0 #202 — "how much can any ONE order commit on this account, right
    /// now?", answered from the kernel's own knobs so the panel (and the sizing
    /// gate) never re-derive it from the source:
    ///
    /// * `shareBandUsd` = `max_shares × max_price`: the widest ticket the
    ///   engine's own clamp allows, valued at the risk gate's own price ceiling.
    ///   This is the bound that existed before #202, and on the live 4.8 USDC
    ///   account it is 10.00 USD — 208% of the book.
    /// * `sizeBudgetUsd` (#202, when `size_pct > 0`) = `equity × pct%`.
    /// * `equityCapUsd` (#202, when the relative cap is armed) = `equity × k%`,
    ///   the bound the risk gate REJECTS over.
    /// * `worstCaseOrderUsd` = the tightest of the three. Closing intents are
    ///   exempt from the equity cap by design (`closes_exposure`), and a close
    ///   is bounded by the position it reduces — never by these knobs — so the
    ///   number describes NEW exposure, which is what "max possible loss on one
    ///   order" means for a binary-market BUY (the whole notional can go to 0).
    pub(super) fn sizing_view(&self) -> serde_json::Value {
        // E28: the sizing view describes the ACTIVE account's book (the panel
        // is a per-session view of the session's account, §9.5).
        let equity = self.accounts.active_ledger().balance();
        let globals = self.engine.as_ref().map(|e| e.global_sizing()).unwrap_or(
            crate::engine::EffectiveSizing {
                size_usd: self.config.size_usd,
                min_shares: self.config.min_shares,
                max_shares: self.config.max_shares,
                size_pct: self.config.size_pct,
                strategy_scoped: false,
                size_weight: None,
            },
        );
        let risk = self.risk.config();
        let share_band = globals.max_shares.max(Decimal::ZERO) * risk.max_price.max(Decimal::ZERO);
        let able = equity > Decimal::ZERO;
        let size_budget = (globals.size_pct > Decimal::ZERO && able)
            .then(|| equity * globals.size_pct / Decimal::ONE_HUNDRED);
        let equity_cap = (risk.max_order_notional_pct > Decimal::ZERO && able)
            .then(|| equity * risk.max_order_notional_pct / Decimal::ONE_HUNDRED);
        let mut worst = share_band;
        if let Some(b) = size_budget {
            worst = worst.min(b);
        }
        if let Some(c) = equity_cap {
            worst = worst.min(c);
        }
        let active_id = self.accounts.active_id().as_str();
        let active_cap = self.risk.per_order_cap(active_id).unwrap_or(Decimal::ZERO);
        serde_json::json!({
            "equityUsd": dec_json(equity),
            "minShares": dec_json(globals.min_shares),
            "maxShares": dec_json(globals.max_shares),
            "maxPrice": dec_json(risk.max_price),
            "shareBandUsd": dec_json(share_band),
            "sizePct": dec_json(globals.size_pct),
            "sizeBudgetUsd": size_budget.map(dec_json),
            "maxOrderNotionalUsd": dec_json(active_cap),
            "maxOrderNotionalPct": dec_json(risk.max_order_notional_pct),
            "equityCapUsd": equity_cap.map(dec_json),
            "worstCaseOrderUsd": dec_json(worst),
            "worstCasePctOfEquity": if able {
                dec_json(worst / equity * Decimal::ONE_HUNDRED)
            } else {
                serde_json::Value::Null
            },
            // The escape hatch, stated where the bounds are: a close/reduce is
            // never judged by the equity cap, so a bound that would trap a
            // position cannot be read off this block either (#174/#202).
            "closesExemptFromEquityCap": true,
            "sizePctSkippedSignals": self
                .engine
                .as_ref()
                .map(|e| e.size_pct_skip_count())
                .unwrap_or(0),
        })
    }

    /// The latest accounting audit as the panel reads it. `null` until the first
    /// audit runs (the audit interval has not elapsed, or it is disabled).
    pub fn accounting_audit_view(&self) -> serde_json::Value {
        let mut v = match self.audit.report.as_ref() {
            Some(r) => serde_json::to_value(r).unwrap_or(serde_json::Value::Null),
            None => serde_json::json!({ "ok": true, "note": "audit not run yet" }),
        };
        // Wire contract keys retained for panel compatibility; accounting audit
        // is strictly alert-only and never halts entries.
        v["halted"] = serde_json::json!(false);
        v["haltReason"] = serde_json::json!("");
        v["runs"] = serde_json::json!(self.audit.runs);
        v["failures"] = serde_json::json!(self.audit.failures);
        v["anchored"] = serde_json::json!(false);
        let active_account = self.accounts.active_id().as_str().to_string();
        v["receivableUsd"] = dec_json(self.settlement.receivable_usd_for(&active_account));
        v["mergeReceivableUsd"] =
            dec_json(self.settlement.merge_receivable_usd_for(&active_account));
        v["summary"] = serde_json::json!(
            self.audit
                .report
                .as_ref()
                .map(|r| r.summary())
                .unwrap_or_default()
        );
        v["positiveSurplusAbsorbed"] = serde_json::json!({
            "count": 0u64,
            "consecutive": 0u32,
            "totalUsd": 0.0,
            "lastUsd": 0.0,
            "lastAtMs": 0i64,
            "byAccount": {},
        });
        v
    }

    /// Snapshot the current round for the UI.
    pub fn round_view(&self) -> Option<RoundView> {
        let engine = self.engine.as_ref()?;
        let now = now_ms();
        let r = engine.scanner().round_state(now);
        let can_trade = engine.scanner().can_trade(now).is_ok();
        // One price card per ASSET: a round may carry several markets for the
        // same asset (strike ladders), and the panel keys the cards by asset —
        // duplicates there are rendered as repeated cards with colliding keys.
        let mut market_prices: Vec<MarketPriceView> = Vec::new();
        for m in &r.markets {
            if market_prices.iter().any(|p| p.asset == m.asset) {
                continue;
            }
            let up_book = engine.book_snapshot(&m.up_token_id);
            let down_book = engine.book_snapshot(&m.down_token_id);
            let (up, down, unreliable) = crate::service::reliable_pair_prices(
                up_book.as_ref(),
                down_book.as_ref(),
                m.up_price,
                m.down_price,
            );
            market_prices.push(MarketPriceView {
                asset: m.asset.clone(),
                up,
                down,
                source: if unreliable {
                    "unreliable".to_string()
                } else {
                    String::new()
                },
            });
        }
        Some(RoundView {
            slot: r.slot,
            age_sec: r.age_sec,
            time_left_sec: r.time_left_sec,
            markets: r.markets.len(),
            can_trade,
            market_prices,
        })
    }

    /// Read-only depth view for the UI (`engine.books`, E8-c 盘口深度).
    ///
    /// Reads `Core.books` — the mirror that every ingest path updates (Node
    /// `books.snapshot` bridge and the Rust-native feed alike), and the same
    /// store the exit path values open positions from — so the view can never
    /// contradict what trading actually saw. Levels and metrics come from
    /// `OrderbookSnapshot::from_levels`, the same builder the strategy layer
    /// consumes. Purely observational: no locks beyond the core's own, no side
    /// effects. An absent round or an unknown token simply yields nothing.
    ///
    /// #560 的 slot 过滤 + (venue, asset) 唯一化在这里同样适用：快照装配层
    /// 只修了 `engine.round` 面，`engine.books` 是第二个逐市场平铺的数据源
    /// ——slot 边界附近相邻两轮（当前+1 与当前+2）并存于 scanner，盘口
    /// 深度卡每资产出现两行、选择器按 (venue,asset) 撞重复 key。与
    /// `engine.round` 同判据：到期 slot = 当前 slot + 1（正在交易的一轮），
    /// round_slot == 0（老语料 serde default）照旧放行；再先到先得唯一化。
    /// 判定钟由调用方传入（`round_state` / `slot_at` 同风格）：窗口边
    /// 界附近「喂入轮恰好是视图当下认定的 trading slot」是真实链路里插件
    /// 5s 轮询自带的性质，测试要精确钉住这个关系就不能赌宿主墙钟不翻格。
    ///
    /// E2（多族读面）：过滤谓词是 scanner 的共用纯函数
    /// `is_live_round_row` —— 每行按自己的 (venue, duration) 族钟判定
    /// 「到期 slot = 该族当前 slot + 1」，`engine.round` 行情行（ipc/server）
    /// 与本视图同谓词。老语料（round_slot == 0）无条件放行，单族部署下
    /// 族钟 ≡ 全局网格（偏移 0、行声明 ≡ cfg），判定与升级前「全局网格
    /// slot + 1」逐位一致。
    ///
    /// 选族（多族同 (venue,asset)）也收归同一入口
    /// [`crate::scanner::Scanner::live_round_rows`]：深度行与行情卡必须指向
    /// 同一族，否则同一页上「盘口在刷、行情卡不动」。
    pub fn books_view(&self, max_levels: usize, now: i64) -> Vec<AssetBooksView> {
        let Some(engine) = self.engine.as_ref() else {
            return Vec::new();
        };
        let scanner = engine.scanner();
        // RFC-661 M3: natural rows only. The dual-key table holds every
        // venue's OWN (venue, token) rows (M1), so the round-state sweep IS
        // the whole display.
        let rows: Vec<AssetBooksView> = scanner
            .live_round_rows(now)
            .into_iter()
            .map(|m| AssetBooksView {
                venue: m.venue.clone(),
                asset: m.asset.clone(),
                duration_sec: if m.round_duration_sec > 0 {
                    m.round_duration_sec
                } else {
                    scanner.round_duration_sec()
                },
                up_token_id: m.up_token_id.clone(),
                down_token_id: m.down_token_id.clone(),
                up: Self::book_side_view(&self.books, &m.up_token_id, max_levels),
                down: Self::book_side_view(&self.books, &m.down_token_id, max_levels),
            })
            .collect();
        rows
    }

    /// Per-account current venue round — the single source of truth for the
    /// panel market section. Duration is the account's own anchor (per-account
    /// override, else the process default grid the kernel actually runs).
    /// Prices and books are that family's live rows only. `start_ms`/`end_ms`
    /// come from the venue window (slug start + observed end), so a daily
    /// DST 23h/25h span is published honestly and the panel never divides
    /// a 5m countdown by the process-default 15m scalar.
    pub fn current_rounds_view(&self, now: i64) -> Vec<crate::service::CurrentRoundView> {
        use crate::service::{CurrentRoundPriceView, CurrentRoundView};

        let Some(engine) = self.engine.as_ref() else {
            return Vec::new();
        };
        let scanner = engine.scanner();

        let mut out = Vec::new();
        for acct in self.accounts.account_list() {
            let account_id = acct.id.as_str().to_string();
            let venue = acct.venue.clone();
            let duration_sec = self
                .config
                .account_round_durations
                .get(&account_id)
                .copied()
                .unwrap_or_else(|| self.config.preferred_round_duration_for_venue(&venue));
            if duration_sec <= 0 {
                continue;
            }
            let clock_venue = if venue.is_empty() {
                crate::scanner::DEFAULT_VENUE
            } else {
                venue.as_str()
            };
            let t = scanner.round_timing_for(clock_venue, duration_sec, now);
            // Prefer the venue's observed close. Daily windows are
            // America/New_York noon-to-noon (the same instant
            // `slug_epoch_daily` uses). When no close has been observed,
            // daily still uses that ET-noon computation — never a
            // UTC-midnight 86400 grid, which would invent a fake round id
            // (L1–L6). If tzdata cannot name the noon, the window is
            // published as unknown (zeros) rather than a stand-in.
            // 5m/15m/1h keep the UTC-aligned slot grid when no close is in.
            let (start_ms, end_ms, round_id) =
                family_window(duration_sec, now, t.expires_at_ms, t.slot);
            let time_left_sec = if end_ms > now {
                (end_ms - now) / 1000
            } else {
                0
            };
            let age_sec = if start_ms > 0 && now > start_ms {
                (now - start_ms) / 1000
            } else {
                0
            };

            // Prefer the soonest still-open expiry in this family, not the
            // UTC `slot + 1` live-row predicate. A Polymarket daily close at
            // America/New_York noon sets a venue clock offset that makes
            // `round_slot == t.slot + 1` miss the trading row, which would
            // leave currentRound with a correct clock but empty prices.
            // Next-tier rows expire later, so "soonest future end per asset"
            // keeps the window being traded. The 2× family-length cap matches
            // discovery's "this is a round, not a strike ladder" guard.
            let venue_rows: Vec<&crate::model::CryptoMarket> = scanner
                .markets()
                .iter()
                .filter(|m| {
                    let d = if m.round_duration_sec > 0 {
                        m.round_duration_sec
                    } else {
                        scanner.round_duration_sec()
                    };
                    if d != duration_sec {
                        return false;
                    }
                    if !venue.is_empty() && m.venue != venue {
                        return false;
                    }
                    m.expires_at_ms > now
                })
                .collect();
            let mut candidates: Vec<&crate::model::CryptoMarket> = venue_rows
                .iter()
                .copied()
                .filter(|m| m.expires_at_ms - now <= 2 * duration_sec * 1000)
                .collect();
            if candidates.is_empty() {
                candidates = venue_rows;
            }
            candidates.sort_by_key(|m| m.expires_at_ms);
            let mut seen_assets = std::collections::HashSet::new();
            let family: Vec<crate::model::CryptoMarket> = candidates
                .into_iter()
                .filter(|m| seen_assets.insert(m.asset.clone()))
                .cloned()
                .collect();

            let can_trade = family
                .iter()
                .any(|m| scanner.can_trade_reason_for(m, now).is_ok());

            let prices: Vec<CurrentRoundPriceView> = {
                let plane = self.family_feed();
                family
                    .iter()
                    .map(|m| {
                        let up_book = engine.book_snapshot(&m.up_token_id);
                        let down_book = engine.book_snapshot(&m.down_token_id);
                        let (up, down, unreliable) = crate::service::reliable_pair_prices(
                            up_book.as_ref(),
                            down_book.as_ref(),
                            m.up_price,
                            m.down_price,
                        );
                        let (mut source, fetched_at_ms) = card_freshness(
                            plane.freshness(&m.up_token_id),
                            plane.freshness(&m.down_token_id),
                        );
                        if unreliable {
                            // Never label a phantom or zero mid `live`.
                            source = "unreliable".to_string();
                        }
                        CurrentRoundPriceView {
                            asset: m.asset.clone(),
                            venue: m.venue.clone(),
                            duration_sec,
                            up,
                            down,
                            up_token_id: m.up_token_id.clone(),
                            down_token_id: m.down_token_id.clone(),
                            condition_id: m.condition_id.clone(),
                            source,
                            fetched_at_ms,
                        }
                    })
                    .collect()
            };

            let books: Vec<crate::service::AssetBooksView> = family
                .iter()
                .map(|m| crate::service::AssetBooksView {
                    venue: m.venue.clone(),
                    asset: m.asset.clone(),
                    duration_sec,
                    up_token_id: m.up_token_id.clone(),
                    down_token_id: m.down_token_id.clone(),
                    up: Self::book_side_view(&self.books, &m.up_token_id, 15),
                    down: Self::book_side_view(&self.books, &m.down_token_id, 15),
                })
                .collect();

            out.push(CurrentRoundView {
                account_id,
                venue,
                duration_sec,
                slot: t.slot,
                round_id,
                start_ms,
                end_ms,
                age_sec,
                time_left_sec,
                can_trade,
                prices,
                books,
            });
        }
        out
    }

    pub(super) fn book_side_view(
        books: &HashMap<TokenId, Book>,
        token_id: &str,
        max_levels: usize,
    ) -> BookSideView {
        let Some(b) = books.get(token_id) else {
            return BookSideView::empty();
        };
        if b.bids.is_empty() && b.asks.is_empty() {
            return BookSideView::empty();
        }
        let s = OrderbookSnapshot::from_levels(
            token_id.to_string(),
            b.bids.clone(),
            b.asks.clone(),
            now_ms(),
        );
        let level = |(p, q): &(Decimal, Decimal)| BookLevelView {
            price: *p,
            size: *q,
        };
        BookSideView {
            bids: s.bids.iter().take(max_levels).map(level).collect(),
            asks: s.asks.iter().take(max_levels).map(level).collect(),
            best_bid: Some(s.best_bid).filter(|p| *p > Decimal::ZERO),
            best_ask: Some(s.best_ask).filter(|p| *p < Decimal::ONE),
            mid_price: s.reliable_mid(),
            obi: Some(s.obi),
            spread: Some(s.spread),
            spread_pct: Some(s.spread_pct),
        }
    }

    /// Open positions enriched for the UI (unrealised PnL uses the current price
    /// we track; the book tick updates it on every check).
    pub fn position_views(&self, now_ms: i64) -> Vec<crate::schema::PositionView> {
        use crate::exit_policy::pnl_pct;
        self.positions
            .open_positions()
            .iter()
            .map(|p| crate::schema::PositionView {
                id: p.id.clone(),
                asset: p.asset.clone(),
                direction: p.direction.as_str().to_string(),
                strategy: p.strategy.clone(),
                token_id: p.token_id.clone(),
                // E28 (§9.2): the account the position settles into — a field
                // read, and the row the panel filters per account.
                account_id: p.account_id.as_str().to_string(),
                // #427: the Venue column — a field read off the position.
                venue: p.venue.clone(),
                entry_price: p.entry_price,
                // Issue #176: the panel's mark. An unobserved position renders
                // `0` in `current_price` AND `mark_observed: false` — never the
                // entry price, which would draw a fake flat line for a token
                // nobody has quoted. The flag is what lets the panel tell "no
                // quote" from "quoted at zero"; without it the 0 sentinel was
                // indistinguishable from a price and got folded into money sums
                // as a total loss.
                current_price: p.mark_or_zero(),
                mark_observed: p.mark().is_some(),
                shares: p.shares,
                unrealized_pct: p
                    .mark()
                    .map(|m| pnl_pct(m, p.entry_price))
                    .unwrap_or(Decimal::ZERO),
                high_pnl_pct: p.high_pnl_pct(),
                was_maker_entry: p.was_maker_entry,
                entered_at_ms: p.entered_at_ms,
                expires_at_ms: p.expires_at_ms,
                remaining_sec: (p.expires_at_ms - now_ms) / 1000,
                // Slot matching for the panel's expiry judgment — same
                // grid coordinate the orders tab already carries.
                round_slot: p.round_slot,
                // The position's OWN family duration (three-state fallback
                // resolved exactly as the force-close gate resolves it), so
                // the panel's per-row slot arithmetic uses the family clock
                // the kernel judges with — not the page's identity-venue
                // duration, which is a different family under multi-family
                // deployment (issue 733).
                round_duration_sec: p.effective_round_duration_sec(
                    None,
                    self.account_round_duration(p.account_id.as_str()),
                ),
                // Cash actually moved on this position, so an external monitor
                // can check the ledger identity without waiting for a flat book.
                // `entry_cost_usd` is the TOTAL entry notional (what left the
                // ledger); `cost_usd` is only the basis still held, so it is the
                // former the identity must sum.
                entry_cost_usd: p.flows.entry_cost_usd,
                cost_usd: p.cost_usd,
                entry_fee_usd: p.flows.entry_fee_usd,
                proceeds_usd: p.flows.proceeds_usd,
                exit_fee_usd: p.flows.exit_fee_usd,
            })
            .collect()
    }
}

/// Start, end, and venue round id for one family at `now`.
///
/// Daily (`86400`) is always the ET-noon window (observed close if it
/// falls in that window, otherwise the tzdata noon). It must never use
/// `venue_round_id(slot, 86400)`, which is UTC midnight. If tzdata cannot
/// name the noon, the window is unknown (zeros), never a stand-in.
fn family_window(duration_sec: i64, now: i64, observed_end_ms: i64, slot: i64) -> (i64, i64, i64) {
    use crate::round_id::{VENUE_TS_FLOOR, venue_round_id};
    use blitzkrieg_market_api::{et_noon_end_sec, et_noon_start_sec};

    if duration_sec == 86_400 {
        let now_sec = now / 1000;
        let anchor_sec = if observed_end_ms > now {
            now_sec
        } else if observed_end_ms > 0 {
            (observed_end_ms / 1000).saturating_sub(1)
        } else {
            now_sec
        };
        let Some(start) = et_noon_start_sec(anchor_sec) else {
            return (0, 0, 0);
        };
        let start_ms = start.saturating_mul(1000);
        // A close taken from the scanner's UTC 86400 grid is not a venue
        // observation (it is midnight UTC). Ignore it and use the ET-noon
        // close; otherwise a missing live daily market would publish a
        // fake window (L1–L6). A real Polymarket daily close is ET noon,
        // which is never 00:00 UTC.
        let end_ms = if observed_end_ms > start_ms && observed_end_ms % 86_400_000 != 0 {
            observed_end_ms
        } else {
            et_noon_end_sec(anchor_sec)
                .map(|e| e.saturating_mul(1000))
                .unwrap_or(0)
        };
        if end_ms > start_ms {
            (start_ms, end_ms, start)
        } else {
            (0, 0, 0)
        }
    } else {
        let end_ms = if observed_end_ms > 0 {
            observed_end_ms
        } else {
            0
        };
        let start_ms = if end_ms > 0 && duration_sec > 0 {
            end_ms.saturating_sub(duration_sec.saturating_mul(1000))
        } else {
            let grid_id = venue_round_id(slot, duration_sec);
            if grid_id >= VENUE_TS_FLOOR {
                grid_id.saturating_mul(1000)
            } else {
                0
            }
        };
        let end_ms = if end_ms > start_ms {
            end_ms
        } else if start_ms > 0 {
            start_ms.saturating_add(duration_sec.saturating_mul(1000))
        } else {
            observed_end_ms
        };
        let round_id = if start_ms / 1000 >= VENUE_TS_FLOOR {
            start_ms / 1000
        } else {
            venue_round_id(slot, duration_sec)
        };
        (start_ms, end_ms, round_id)
    }
}

/// A card is `live` only when every stamped leg is live. Mixed or
/// snapshot legs stay `snapshot` so a placeholder mid is never passed
/// off as a live quote (L1–L6). Missing stamps stay empty, not invented.
/// Quote quality (a wide stub mid) is applied by the caller, which
/// may override the source to `unreliable`.
fn card_freshness(
    up: Option<&crate::market::family_feed::PriceFreshness>,
    down: Option<&crate::market::family_feed::PriceFreshness>,
) -> (String, i64) {
    use crate::market::family_feed::PriceSource;
    let legs: Vec<&crate::market::family_feed::PriceFreshness> =
        [up, down].into_iter().flatten().collect();
    if legs.is_empty() {
        return (String::new(), 0);
    }
    let all_live = legs.iter().all(|f| f.source == PriceSource::Live);
    let source = if all_live {
        PriceSource::Live
    } else {
        PriceSource::Snapshot
    };
    let fetched = legs.iter().map(|f| f.fetched_at_ms).min().unwrap_or(0);
    (source.as_str().to_string(), fetched)
}

#[cfg(test)]
mod diagnostics_view_tests {
    use super::*;
    use crate::service::CoreConfig;
    use rust_decimal_macros::dec;

    #[test]
    fn diagnostics_detects_vps_share_band_deadlock_and_clears_when_fixed() {
        let mut cfg = CoreConfig {
            min_shares: dec!(5),
            max_shares: dec!(10),
            size_pct: Decimal::ZERO,
            low_spec_mode: true,
            ..Default::default()
        };
        cfg.default_round_duration_sec = 300;
        let mut core = Core::new(cfg);
        core.accounts
            .set_assets(
                &crate::model::default_account_id(),
                crate::risk::account_store::default_trading_assets(),
                1,
            )
            .unwrap();
        core.spot_panic_guard.set_auto_route(true);

        let diag = core.diagnostics_view("default", 1_000_000);
        assert_eq!(diag["status"], "blocked");
        assert_eq!(diag["hostProfile"], "low_spec");
        let items = diag["items"].as_array().expect("items");
        let deadlock = items
            .iter()
            .find(|i| i["code"] == "share_band_deadlock")
            .expect("must detect max_shares=10 * 0.30 < min_shares=5 deadlock");
        assert_eq!(deadlock["fixAction"]["kind"], "fix_share_band");
        assert_eq!(deadlock["fixAction"]["safeLevel"], "L2_CONFIRM");

        // After lifting max_shares to 100000, the deadlock blocker disappears.
        // Filter out process-global `persistence_fault` which sibling parallel
        // JSONL fault-injection tests can bump in the same `cargo test` binary.
        core.config.max_shares = dec!(100_000);
        core.config.size_pct = dec!(10);
        let fixed = core.diagnostics_view("default", 1_000_001);
        let remaining: Vec<&str> = fixed["items"]
            .as_array()
            .expect("items")
            .iter()
            .filter_map(|i| i["code"].as_str())
            .filter(|code| *code != "persistence_fault")
            .collect();
        assert!(
            remaining.is_empty(),
            "deadlock must clear after lifting max_shares; remaining: {remaining:?}"
        );
    }

    #[test]
    fn diagnostics_detects_round_family_mismatch_and_zero_strategies() {
        let mut cfg = CoreConfig {
            min_shares: dec!(5),
            max_shares: dec!(100_000),
            low_spec_mode: true,
            ..Default::default()
        };
        cfg.default_round_duration_sec = 900;
        let mut core = Core::new(cfg);
        core.spot_panic_guard.set_auto_route(false);

        let diag = core.diagnostics_view("default", 1_000_000);
        let items = diag["items"].as_array().expect("items");
        assert!(
            items.iter().any(|i| i["code"] == "zero_active_strategies"),
            "must flag auto_route=false + 0 strategies: {items:?}"
        );
        core.spot_panic_guard.set_auto_route(true);
        let diag2 = core.diagnostics_view("default", 1_000_001);
        let items2 = diag2["items"].as_array().expect("items");
        let mismatch = items2
            .iter()
            .find(|i| i["code"] == "round_family_mismatch")
            .expect("must flag 900s round mismatch under LowSpec auto_route");
        assert_eq!(mismatch["severity"], "blocker");
        assert_eq!(mismatch["fixAction"]["kind"], "switch_round_5m");
    }

    #[test]
    fn live_opening_equity_never_latches_zero_and_self_heals_principal() {
        let mut cfg = CoreConfig {
            mode: Mode::Live,
            ..Default::default()
        };
        cfg.default_round_duration_sec = 300;
        let mut core = Core::new(cfg);

        // Initial $0 balance sync must NOT lock opening_equity = 0.
        core.realign_venue_cash("polymarket", Decimal::ZERO);
        assert_eq!(
            core.accounts
                .account(&crate::model::default_account_id())
                .and_then(|a| a.opening_equity),
            None
        );

        // First positive deposit/sync ($20.97) anchors opening_equity = 20.97 -> PnL = 0.00.
        core.fold_venue_free("polymarket", dec!(20.97));
        let views = core.account_views(1_000_000);
        assert_eq!(views[0].balance, dec!(20.97));
        assert_eq!(views[0].cumulative_net_pnl, Some(Decimal::ZERO));

        // Simulate legacy corrupted opening_equity = Some(0) in SQLite: next fold auto-heals!
        core.accounts
            .account_mut(&crate::model::default_account_id())
            .unwrap()
            .opening_equity = Some(Decimal::ZERO);
        core.fold_venue_free("polymarket", dec!(20.97));
        let healed = core.account_views(1_000_001);
        assert_eq!(
            healed[0].cumulative_net_pnl,
            Some(Decimal::ZERO),
            "corrupted zero opening_equity must auto-heal to venue balance so principal is not phantom PnL"
        );
    }

    #[test]
    fn live_diagnostics_detects_small_equity_sizing_deadlock_and_offers_safe_fix() {
        let mut cfg = CoreConfig {
            mode: Mode::Live,
            min_shares: dec!(5),
            max_shares: dec!(100_000),
            size_pct: dec!(10),
            low_spec_mode: true,
            ..Default::default()
        };
        cfg.default_round_duration_sec = 300;
        let mut core = Core::new(cfg);
        core.accounts
            .set_assets(
                &crate::model::default_account_id(),
                crate::risk::account_store::default_trading_assets(),
                1,
            )
            .unwrap();
        core.spot_panic_guard.set_auto_route(true);

        // Before balance sync -> live_credentials_missing or live_balance_unreported blocker.
        let pre = core.diagnostics_view("default", 1_000_000);
        let pre_items = pre["items"].as_array().expect("items");
        assert!(
            pre_items
                .iter()
                .any(|i| i["code"] == "live_credentials_missing"
                    || i["code"] == "live_balance_unreported"),
            "must flag unreported live balance before first sync: {pre_items:?}"
        );

        // Sync $20.97 real wallet balance -> 10% = $2.10 < $4.60 min lot -> small equity deadlock!
        core.fold_venue_free("polymarket", dec!(20.97));
        let diag = core.diagnostics_view("default", 1_000_001);
        let items = diag["items"].as_array().expect("items");
        let small_eq = items
            .iter()
            .find(|i| i["code"] == "live_small_equity_sizing_deadlock")
            .expect("must detect $20.97 * 10% < 5-share floor deadlock");
        assert_eq!(small_eq["severity"], "blocker");
        assert_eq!(small_eq["fixAction"]["kind"], "fix_small_equity_sizing");
        assert_eq!(small_eq["fixAction"]["safeLevel"], "L2_CONFIRM");

        // After applying 25% sizing ($5.24 >= $4.60), the deadlock clears.
        core.config.size_pct = dec!(25);
        let fixed = core.diagnostics_view("default", 1_000_002);
        let fixed_items = fixed["items"].as_array().expect("items");
        assert!(
            !fixed_items
                .iter()
                .any(|i| i["code"] == "live_small_equity_sizing_deadlock"),
            "small-equity deadlock must clear after 25% sizing: {fixed_items:?}"
        );
    }

    #[test]
    fn live_boot_ignores_dry_peak_equity_setting_and_surfaces_drawdown_throttle() {
        let dir = std::env::temp_dir().join(format!(
            "bk-live-dd-iso-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let db_path = dir.join("live-dd-isolation.sqlite");

        // Simulate a prior DRY session persisting a $1,130.36 high-water equity
        // and a DRY-mode retired/probation strategy lifecycle entry.
        let store = crate::store::SqliteStore::open(&db_path).expect("open sqlite store");
        let default_id = crate::model::default_account_id();
        let default_scope = crate::store::AccountScope::new(&default_id);
        crate::store::StoreApi::put_setting(
            &store,
            default_scope,
            "quant.peak_equity_usd",
            Some("1130.36"),
        )
        .expect("seed dry peak");
        let mut dry_reg = crate::lifecycle_gate::StrategyLifecycleRegistry::new(
            crate::lifecycle_gate::LifecycleGateConfig::default(),
        );
        dry_reg.blacklist_strategy(
            "custom_dry_loser",
            Some("dry_mode_test_retire"),
            1_700_000_000_000,
        );
        let dry_lc = dry_reg.export_persistence_state();
        crate::store::StoreApi::put_setting(
            &store,
            default_scope,
            crate::lifecycle_gate::LIFECYCLE_PERSISTENCE_SETTING,
            Some(&serde_json::to_string(&dry_lc).expect("serialize dry lc")),
        )
        .expect("seed dry lifecycle");
        drop(store);

        // Boot a LIVE core against the same SQLite DB with a $20.96 real wallet.
        let mut live_core = Core::new(CoreConfig {
            mode: Mode::Live,
            trade_log_path: None,
            order_log_path: None,
            position_log_path: None,
            ..Default::default()
        });
        live_core.accounts.seed_all(dec!(20.96));
        live_core
            .open_account_risk_db(&db_path)
            .expect("open live risk db");
        assert!(
            !live_core.account_peak_equity.contains_key("default"),
            "LIVE mode must ignore DRY quant.peak_equity_usd rather than inheriting phantom 98% drawdown"
        );
        assert_eq!(
            live_core
                .lifecycle_registry
                .active_size_scale("custom_dry_loser"),
            Decimal::ONE,
            "LIVE mode must not inherit DRY-mode Retired graveyard state"
        );

        // When LIVE genuinely has a high-water peak above current equity, diagnostics surfaces it.
        live_core
            .account_peak_equity
            .insert("default".to_string(), dec!(100.00));
        let diag = live_core.diagnostics_view("default", 1_000_000);
        let items = diag["items"].as_array().expect("items array");
        let dd_item = items
            .iter()
            .find(|i| i["code"] == "drawdown_throttle_active")
            .expect("active drawdown throttle must surface in diagnostics");
        assert_eq!(
            dd_item["severity"], "warn",
            "drawdown_throttle_active must be warn, never blocker: {dd_item:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn diagnostics_surfaces_high_venue_reject_rate_elevated_latency_and_missing_assets() {
        let mut cfg = CoreConfig {
            mode: Mode::Live,
            trade_log_path: None,
            order_log_path: None,
            position_log_path: None,
            ..Default::default()
        };
        cfg.default_round_duration_sec = 300;
        let mut core = Core::new(cfg);
        core.accounts.seed_all(dec!(100));
        core.accounts
            .set_assets(
                &crate::model::default_account_id(),
                vec!["BTC".into(), "ETH".into(), "SOL".into(), "XRP".into()],
                1,
            )
            .unwrap();
        core.spot_panic_guard.set_auto_route(true);

        // Place 3 LIVE entry orders and reject 2 of them after 520ms/610ms.
        let base_ms = 1_000_000i64;
        for (idx, dt_ms, reject) in [(1, 520, true), (2, 540, false), (3, 610, true)] {
            let req = crate::model::OrderRequest {
                token_id: format!("tok-{idx}"),
                condition_id: format!("cond-{idx}"),
                side: Side::Buy,
                mode: crate::model::FillPolicy::Taker,
                price: dec!(0.80),
                size: dec!(5),
                internal_key: format!("btc_vol_breakout_5m_taker:BTC:up:{idx}"),
                strategy: "btc_vol_breakout_5m_taker".into(),
                asset: "BTC".into(),
                direction: "up".into(),
                round_slot: idx,
                account_id: crate::model::default_account_id(),
            };
            let (oid, _) = core.place(req, 0, base_ms + idx * 10_000).unwrap();
            if reject {
                let err = crate::model::CoreError::new(
                    crate::model::CoreErrorCode::WouldCross,
                    "venue request failed",
                )
                .with_raw("no orders found to match with FAK order");
                core.reject_live_result(&oid, Some(err), base_ms + idx * 10_000 + dt_ms)
                    .unwrap();
            } else {
                core.bind_venue(&oid, format!("v-{idx}"), base_ms + idx * 10_000 + 50)
                    .unwrap();
                core.ingest_fill(
                    crate::model::Fill {
                        order_id: oid,
                        trade_id: Some(format!("t-{idx}")),
                        token_id: format!("tok-{idx}"),
                        side: Side::Buy,
                        price: dec!(0.80),
                        size: dec!(5),
                        status: crate::model::FillStatus::Confirmed,
                        ts_ms: base_ms + idx * 10_000 + dt_ms,
                        tx_hash: None,
                        maker: Some(false),
                        account_id: crate::model::default_account_id(),
                        venue_fee_usd: None,
                    },
                    base_ms + idx * 10_000 + dt_ms,
                )
                .unwrap();
            }
        }

        let diag = core.diagnostics_view("default", base_ms + 60_000);
        let items = diag["items"].as_array().expect("items");
        assert!(
            items
                .iter()
                .any(|i| i["code"] == "live_high_venue_reject_rate"),
            "must warn on 67% recent venue reject rate: {items:?}"
        );
        assert!(
            items
                .iter()
                .any(|i| i["code"] == "live_place_latency_elevated"),
            "must warn on >=450ms P95 live place latency: {items:?}"
        );
        assert!(
            items
                .iter()
                .any(|i| i["code"] == "trading_assets_incomplete"),
            "must warn when auto_route subscribes only 4 of 7 default assets: {items:?}"
        );
        assert_eq!(diag["executionTelemetry"]["recentEntryCount"], 3);
        assert_eq!(diag["executionTelemetry"]["recentEntryRejectedCount"], 2);
        assert!(
            diag["executionTelemetry"]["placeLatencyP95Ms"]
                .as_i64()
                .unwrap_or(0)
                >= 540
        );
    }
}
