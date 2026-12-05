---
title: 0.4.5 发布说明
description: BlitzkriegBot 0.4.5 发布说明：度量与选拔层（现金闭合/归因/相关性/Unsure体制/统计晋升退役）、西蒙斯策略挖掘引擎与 64 策略全兼容智能路由池。
outline: [2, 3]
---

# BlitzkriegBot v0.4.5 发布说明

> 版本号：`0.4.5`（仓库根目录 `Cargo.toml`）

0.4.5 是 **度量与选拔层 + 西蒙斯（Simons）策略挖掘引擎闭环** 版本（覆盖 PR #530–#535）。本版让系统真正获得“自己评判自己”的能力：所有数字可追溯至真实成交/结算/资金流水（追不到即显式标为“未知”），同时将智能路由兼容策略池扩充至 **64 / 64 全兼容**。`DRY_RUN` 出厂默认仍是 `true`。

## 1. P0 账本还账：未知显式化与 live 严格现金闭合（PR #535）

- **12-02 台账红旗复核**：在独立工作树只读取证并产出书面结论（`docs/audit-2026-12-02-red-flags.md`），逐条核验 `hft-536` 凭证断链、`binary_threshold+unobserved`、live 现金闭合与 35 条无口径 `JournalKind::Realign`。
- **消除 `unverifiable` 伪判决（2026-12-06 运营裁决，正式覆盖 2026-11-27 `Cash` 裁决）**：彻底移除 `fallback.rs` 与 `settlement.rs`（`force_close`）上的 `fallback_binary_price` 二值化价格伪造路径；出厂默认策略正式收敛为 `UnverifiedExpiryPolicy::Receivable`（`Cash` 仅保留显式环境变量 opt-in，不新增任何 fallback floor 参数）。所有未验证到期统一以 `source = "fallback"`、`price_source = "unobserved"`、保守 `$0` 入账并登记待回填应收记录，等待 `reconcile` 按场内真实资金流水回填，禁止未确认估值形成可支用现金。
- **live 严格现金闭合**：收紧 `reconcile/audit.rs` 与 `service/accounts/mod.rs`，每轮结束权益与真实流水差额非零时一律 fail-closed（阻断新开仓并告警），禁止静默抹平；`Ledger::apply_venue_report_with_reason` 为每条 `JournalKind::Realign` 写入显式来源口径。

## 2. 策略归因基建与相关性矩阵（PR #535）

- **唯一 EV 真值源（`attribution::compute_strategy_ev`）**：按策略维度拆分成交、费用、可追溯滑点（缺失参考价时显式 `None` 即“未知”）、结算收益 vs 盘中平仓收益、净 EV/笔、经验 P99 单笔亏损与逐笔 `trades.id` 溯源链。
- **滚动相关性矩阵与只读 IPC（`strategy.attribution`）**：在 ≥200 笔滚动窗口上计算策略间 UTC 日收益 Pearson 相关性，相关系数 `r > 0.70` 的策略对自动标注为 `pseudoDiversified`（**伪分散**），并通过只读 IPC `strategy.attribution` 暴露给面板与报告。

## 3. 体制分类器显式不确定性（`Unsure`）与战绩审计（PR #535）

- **`SpotPanicLevel::Unsure` 一等状态**：体制分类器输出置信度，低置信度分支进入独立的 `Unsure` 状态并执行 fail-closed（降敞口、只平不开、禁止硬选策略）。
- **历史分笔回放审计（`regime_classifier_audit`）**：回放历史现货分笔统计 `correct_rate`、`unsure_rate`、误判为 Normal 的回撤代价（`false_normal_cost_bps`）与误判为 Panic 的机会成本（`false_panic_opportunity_cost_bps`）。

## 4. 统计晋升 / 退役自动门（PR #535）

- **`lifecycle_gate` 自动门**：复用唯一 EV 真值源与确定性 95% Bootstrap CI：
  - 新策略准入默认 `probation` 状态（小仓位系数 `0.25`），不达标不转正；
  - 自动晋升要求样本量达标 + 真实成本 95% Bootstrap 下界 > 0 + 回撤惩罚后得分 > 0 + 零未对账 `fallback` 交易；
  - 滚动 EV 破线或回撤超阈值自动退役并生成不可变归档记录（`ArchivedStrategyRecord`）；
  - 运营者覆盖（`OperatorGateOverride::apply_tighten_only`）严格只严不松，结构上禁止手工绕过统计门。

## 5. 西蒙斯（Simons）策略挖掘引擎 & 64 策略全兼容智能路由池（PR #530–#534）

- **64 / 64 全兼容智能路由池**：基于西蒙斯 / 文艺复兴方法论（50/50 时序 Train/Val 样本外双正、0% Maker 费率 + `@almach` 持有至结算、多体制低重叠配额），将 `SpotPanicGuard::managed_strategies()` 扩充至 **64** 个策略（**Normal 28** / **Elevated 22** / **Panic 19 全豁免**）。
- **彻底清理负期望与不兼容策略**：永久删除 14 个负期望策略及 `kline_probe`、`twap_sniper`，并将 6 个旧回归夹具移出 `user_layer/strategies_lua/` 至 `core/blitzkrieg_core/tests/fixtures/strategies_lua/`，使生产策略目录 **100%（64/64）兼容智能路由**。
- **纯 `@almach` 结算优先风控默认与到期免误熔断**：关闭持有到期策略的默认强制止损与移动止盈回撤误杀（PR #532），到期前 `< 45s` 自动豁免 `bid_depth_vacuum` 误触发恐慌熔断（PR #530）。

## 验证范围与未测项

- **已验证**：`fast_gates` 9/9 全绿（含 `store-layer-check` 0 new、`cargo fmt --check`、`clippy -D warnings`）、`cargo test -p blitzkrieg-core` 全绿、`lua-decimal-check` 与 `thesis-death-check` 64 包全绿。
- **未测项**：端到端实盘资金（Polymarket / Kalshi 真实账户）上的 live 现金闭合断路与 `reconcile` 回填复现尚未在真实资金环境下执行，不以 DRY 结果冒充 live 验收。

更细的逐条记录见 [更新日志 0.4.5](/changelog#v0.4.5)。
