# BlitzkriegBot 12-02 台账红旗只读取证报告（v0.4.5 第 0 步）

- **取证时间**：2026-12-05
- **取证范围**：只读检查本地 `data/blitzkrieg.sqlite`（URI `mode=ro`）、`data/orders/close-credentials.jsonl`、`data/ledger/*.jsonl`，以及 `core/blitzkrieg_core/src/` 对应源码路径。
- **取证原则**：仅基于实际落盘数据与当前源码得出结论；无法在本地磁盘复现的历史记录如实标明边界，不臆测、不粉饰。

---

## 红旗 1：`hft-536` 凭证断链 — **确认属实（CONFIRMED）**

- **数据证据**：
  - `blitzkrieg.sqlite` `positions` 表存在 `account_id = 'kalshi'`, `position_id = 'hft-536'`：`strategy = "sm_mid_mom_3725d52f"`, `tokenId = "KXSOL15M-26NOV302345-45"`, `entryPrice = 0.7400`, `shares = 10`, `costUsd = 7.4000`, `entryFeeUsd = 0.13468`, `priceState = {"kind":"unobserved"}`, `proceedsUsd = 0`, `soldShares = 0`。
  - `blitzkrieg.sqlite` `trades` 表存在对应闭仓记录：`mode = 'dry'`, `account_id = 'kalshi'`, `id = 'hft-536'`, `exitReason = "unverifiable_expiry"`, `source = "fallback"`, `priceSource = "unobserved"`, `exitPrice = 0.0`, `netPnlUsd = -7.53468`。
  - `data/orders/close-credentials.jsonl` 全量检索 `hft-536`：**命中 0 条**。
- **代码根因**：`run_expiry_fallback_sweep`（`core/blitzkrieg_core/src/service/settlement_orders/fallback.rs`）直接调用 `positions.close_priced(...)` 完成回退平仓，未经过平仓凭证落盘路径，导致该类闭仓在 `close-credentials.jsonl` 中无对应凭证记录。
- **处置动作**：在 v0.4.5 第 0 步统一收敛 `unverifiable_expiry` 为显式未知状态 + 保守 `0` 应收口径（`source = "fallback"`, `price_source = "unobserved"`）+ Critical 告警，由 `reconcile` 按真实资金流水回填。

---

## 红旗 2：`binary_threshold` + `unobserved` 把未知写成判决 — **确认属实（CONFIRMED）**

- **数据证据**：
  - `blitzkrieg.sqlite` 活跃 `trades`（303 条）：
    - `('dry', 'polysimulator', 'fallback', 'binary_threshold', 'unverifiable_expiry')`：22 笔，合计净利 `-$147.5000`
    - `('live', 'polysimulator', 'fallback', 'binary_threshold', 'unverifiable_expiry')`：3 笔，合计净利 `+$1.4584`
    - `('live', 'paper', 'fallback', 'unobserved', 'unverifiable_expiry')`：2 笔，合计净利 `-$536.5800`
    - `('dry', 'kalshi', 'fallback', 'unobserved', 'unverifiable_expiry')`：1 笔，合计净利 `-$7.5347`
  - `blitzkrieg.sqlite` `trades_archive`（1146 条）：另有 24 笔 `fallback` 闭仓（含 20 笔 `binary_threshold`、4 笔 `unobserved`）。
- **代码根因**：
  - `core/blitzkrieg_core/src/service/settlement_orders/fallback.rs` 在过期 10s 无交易所裁决时调用 `fallback_binary_price(&pos.price_state)`，将未获交易所确认的盘口报价按 `> 0.5 ? 1.0 : 0.0` 二值化（`binary_threshold`），并在默认 `UnverifiedExpiryPolicy::Cash` 下把推测出的 `1.0` 直接计入可交易现金（`credit_expiry_fallback_cash`）。
- **处置动作**：
  - `run_expiry_fallback_sweep` 收敛为**未知一等状态 + 零值保守入账**：不再把无交易所裁决的盘口阈值写成 `$1.00` 判决，统一以 `exit_price = 0`, `source = "fallback"`, `price_source = "unobserved"` 入账，通过 `UnverifiedExpiryPolicy::Receivable`（不直接铸造可交易现金）记入应收池并触发 Critical 告警，由 `reconcile` 用真实资金流水回填；不新增任何 fallback floor 参数。

---

## 红旗 3：`live` 现金不闭合 — **确认属实（代码层 CONFIRMED）**

- **代码根因**：
  - `core/blitzkrieg_core/src/reconcile/audit.rs:441-489` 与 `core/blitzkrieg_core/src/service/accounts/audit.rs:254-322` 在 `input.live == true` 时：
    1. 正向现金盈余（`diff > AUDIT_TOL_USD`）：直接置 `ok = true`、`reanchor_needed = true`，静默重锚而不停机；
    2. 负向现金缺口且存在估算费用（`diff < -AUDIT_TOL_USD && model_fees_delta > 0`）：同样置 `ok = true`、`reanchor_needed = true`，静默重锚（`re-anchored to venue cash without halting`）。
  - 这导致实盘出现非零现金差额时，系统静默抹平锚点而非 fail-closed。
- **处置动作**：
  - 在 `reconcile/audit.rs` 中将 `live` 模式下的 `trade_ledger_identity` 改为严格现金闭合（每轮结束权益 = 初始锚定权益 + Σ 真实成交/结算/费用流水）：任何超出 `AUDIT_TOL_USD` 的非零差额（不论正负、不论是否存在估算费用）均标记 `ok = false`、`structural = true`、`reanchor_needed = false`，触发 fail-closed 阻断新开仓并发送 `Event::RiskAlert` 告警，禁止静默抹平。

---

## 红旗 4：`journal realign` 35 条无口径 — **代码层确认属实；本地历史记录因 #941 迁移未留存**

- **数据证据**：
  - 当前本地 `data/blitzkrieg.sqlite`（`money_facts` 2921 条）与 `data/ledger/default.journal.dry.jsonl`、`probe.journal.dry.jsonl` 中当前 `realign` 命中 0 条——原因系 issue #941 双账本迁移删除了单文件时代 `<account>.journal.jsonl`，且 12-02 历史 live 流水位于迁移前/远端 VPS。
- **代码根因（CONFIRMED）**：
  - `core/blitzkrieg_core/src/ledger.rs:437` `Ledger::set_balance` 硬编码 `self.apply(JournalKind::Realign, target - self.balance, "venue")`，所有对账重设行均无原因分类、来源接口或上下文口径，审计时无法区分是启动首读、定期余额同步、还是异常补平。
- **处置动作**：
  - 为 `Ledger` 增加 `apply_venue_report_with_reason(balance, reason)`，强制每条 `JournalKind::Realign` 流水携带结构化口径（如 `venue:balance_sync:<venue>`），并在 `realign_venue_cash` 全链路透传；保留 `set_balance` 兼容旧单测但写入显式 `venue:unclassified_realign` 标记以便审计识别。
