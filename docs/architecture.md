---
title: TradingOS 架构总览
description: 用微内核架构图拆解 ome-song 微内核、stone 回测引擎、PonyYiDan UI、StoreApi 与 NotifyPlugin 的物理隔离与零策略设计。
outline: [2, 3]
---

# TradingOS 架构总览

> **原则：策略可以换，市场可以换，交易内核保持稳定。dry、backtest 与 live 永远运行同一份 Rust 内核、同一套风控与同一本账。**

BlitzkriegBot 采用**微内核 + 插件化**架构。核心进程不绑定任何具体交易所，也不内置任何写死的交易策略，所有扩展点通过强类型契约与沙箱边界严格隔离。

## 一、微内核全景架构图

```mermaid
flowchart TB
    subgraph UI["PonyYiDan 交互与运维层"]
        WebUI["WebUI (Vue 3 + TS)"]
        TUI["Rust TUI / CLI"]
        HTTP["本机 HTTP 网关"]
    end

    subgraph Sandbox["策略与进化沙箱（零直连交易所）"]
        Lua["Lua / Blueprint 策略包"]
        CABI["C ABI v2 原生策略"]
        Shadow["Shadow Evolution 2.0 影子引擎"]
    end

    subgraph Kernel["ome-song Rust 微内核（核心锁原子执行）"]
        Regime["Regime Detector 市场状态感知器"]
        Risk["RiskGate & LossBreaker 四道物理安全锁"]
        OME["OME 订单与撮合引擎"]
        Ledger["AccountLedgers 多账户物理隔离账本"]
    end

    subgraph Storage["持久化与通知外设"]
        Store["StoreApi (SQLite WAL 事务)"]
        Notify["NotifyPlugin (Telegram / 微信 ClawBot)"]
    end

    subgraph Venues["MarketPlugin 市场插件层 / 回测底座"]
        Poly["Polymarket"]
        Kalshi["Kalshi / PredictFun"]
        Stone["stone 回测与历史盘口重放引擎"]
    end

    WebUI --> HTTP
    TUI --> Kernel
    HTTP -->|Unix Domain Socket JSON-RPC| Kernel

    Lua -->|OrderIntent| Risk
    CABI -->|OrderIntent| Risk
    Shadow -.->|ArcSwap 零锁热参| Lua

    Regime -->|开仓门禁| Risk
    Risk --> OME
    OME --> Ledger
    Ledger -->|原子落盘| Store
    Risk -->|风控/回撤告警| Notify

    OME <--> Poly
    OME <--> Kalshi
    OME <--> Stone
```

## 二、五大核心子系统职责边界

| 子系统 | 角色定位 | 核心纪律（禁止越界） |
| --- | --- | --- |
| **`ome-song` 微内核** | 订单生命周期、风控闸门、多账户账本、市场状态感知与 UDS JSON-RPC 调度 | **零策略内核**：出厂不内置硬编码策略，热路径无 GC、无阻塞 I/O，参数读取走 `ArcSwap` 零锁路径 |
| **`stone` 回测引擎** | 历史盘口重放、250ms+ 延迟与滑点穿透、样本外验真 | 复用实盘同一套内核、策略包与费率曲线，杜绝“回测一套逻辑、实盘另一套代码” |
| **`PonyYiDan` UI** | Vue 3 WebUI、纯 Rust TUI 与本机 HTTP 网关 | 纯只读快照展示 + 显式 RPC 指令下发，绝不自建平行账本，不接触私钥明文 |
| **`StoreApi`** | 账户配置、订单成交、风控参数与加密凭据持久化 | 统一收口于 SQLite 事务与 WAL 日志，状态变更遵循“先落盘后生效”的原子一致性 |
| **`NotifyPlugin`** | 异常回撤、熔断触发、影子进化提案与实盘成交通知 | 独立异步通道（Telegram / 微信 ClawBot），通知超时或故障绝不阻塞实盘撮合热路径 |

更底层的 crate 划分、依赖方向门禁与模块目录见 [内核架构说明](/rust-core/ARCHITECTURE)。

## 三、物理级隔离与原子执行

1. **多账户物理隔离**：单进程可同时托管多个独立账户，每个账户拥有独立的 `AccountLedger` 账本、独立的风控限额与冻结闸门，以及独立的场地绑定（跨账户平仓在内核级被硬拒绝）。
2. **零策略内核与沙箱防爆**：所有 Lua 策略在受限内存与指令预算沙箱中执行，文件入口经 `manifest.json` SHA-256 校验；策略崩溃或越界仅隔离该策略实例，绝不拖垮内核与其他账户。
3. **决策与下单的原子性**：内核以核心锁保护“盘口摄入 → 策略评估 → 风控核验 → 订单路由”的原子节拍，而落盘、审计与通知全部卸载至后台异步队列，详见 [延迟与带宽](/latency-and-bandwidth) 与 [异步落盘与崩溃窗口](/perf/async-persistence)。

## 四、一条订单的完整热路径

1. **行情摄入**：场地插件将 L2 盘口快照与现货价格推送至内核；`Regime Detector` 同步更新当前市场状态。
2. **意图生成**：已启用的策略包读取只读上下文，产出标准化的 `OrderIntent`（禁止包含私自止损覆盖键）。
3. **四道物理闸门**：`RiskGate` 依次校验账户状态、单笔/组合名义上限、日亏熔断与市场恐慌状态；任何一条不满足立即拒绝并写入 `intents.jsonl` 审计日志。
4. **撮合与记账**：通过闸门的订单由 `OME` 路由至对应场地插件（或在 `stone` 回测中进入延迟队列撮合），成交回报实时更新 `AccountLedger` 并经 `StoreApi` 事务落盘。

## 五、三套对外契约 API

| 契约接口 | 面向角色 | 权威文档 |
| --- | --- | --- |
| **BlitzkriegStrategy API** | 编写交易策略（Lua / Blueprint / Rust C ABI v2） | [策略编写指南](/rust-core/STRATEGY_GUIDE) |
| **BlitzkriegExtension API** | 接入新交易所、数据源或通知插件 | [扩展开发指南](/rust-core/EXTENSION_GUIDE) |
| **BlitzkriegUIKit & IPC** | 面板、TUI 与外部自动化控制 | [面板与 API](/panel-and-api)、[内核接口契约](/rust-core/INTERFACES) |

## 六、延伸阅读

- [像文艺复兴一样交易](/renaissance-philosophy)
- [多账户与隔离](/accounts)
- [账本与风控](/risk-and-ledger)
- [功能与验证范围](/FEATURES)
