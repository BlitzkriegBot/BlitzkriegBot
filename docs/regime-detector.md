---
title: 市场状态感知器（Regime Detector）
description: 结合极端崩盘实证，解析 Spot Panic & Liquidity Drain Guard 如何在恐慌市自动熔断动量开仓，并在信心恢复后平滑路由策略。
outline: [2, 3]
---

# 市场状态感知器（Regime Detector）

> **“不在恐慌市里捡钢镚，因为那是带血的刀片。”**

## 一、为什么单一动量策略会在崩盘中瞬间失效

在正常信心市（`Normal_Confidence`）中，诸如 `late_favorite`、`whale_follow` 等动量与尾盘胜率策略赚的是**市场共识的确定性**——价格一旦建立方向，流动性提供者会持续托底，盘口深度厚实且滑点可控。

但在极端崩盘行情中（例如 BTC 1 分钟暴跌超过 2%，全市场做市商瞬间撤单），市场微结构会发生质变：

1. **流动性真空**：买盘深度在毫秒级被抽干，原本 1 tick 的点差骤扩至 5–15 tick。
2. **逆向选择激增**：你的限价单只会在价格继续雪崩时成交，而在价格反弹时永远踏空。
3. **延迟放大致命伤**：在剧烈单边下跌中，250ms 的网络延迟足以让预期入场价变成接盘价。

**结论**：没有任何一套静态策略能够同时在平稳牛市和极端恐慌市保持正期望。系统必须先看懂大盘所处的宏观状态（Regime），再决定是否允许策略开仓。

## 二、状态机与触发指标

内核内置的 **Spot Panic & Liquidity Drain Guard**（`core/blitzkrieg_core/src/spot_panic.rs`）在每一个行情 Tick 上以零分配、微秒级开销持续计算市场状态：

```mermaid
stateDiagram-v2
    [*] --> Normal_Confidence
    Normal_Confidence --> Low_Liquidity : 盘口深度衰减 / 1h 波动 >= 2%
    Normal_Confidence --> Extreme_Panic : BTC 1m 急跌 >= 2% 或买盘瞬间抽干
    Normal_Confidence --> Unsure : 现货过期 (>60s) 或置信度 < 60%
    Low_Liquidity --> Extreme_Panic : 现货恐慌叠加流动性枯竭
    Extreme_Panic --> Low_Liquidity : 现货止跌且冷却窗期满
    Low_Liquidity --> Normal_Confidence : 深度与点差回归平稳阈值
    Unsure --> Normal_Confidence : 现货恢复新鲜且置信度回升
```

| 市场状态（Regime） | 核心观测维度 | 64 策略池路由动作（`user_layer/strategies_lua/`） |
| --- | --- | --- |
| **Normal（`normal_confidence`）** | 现货波动可控、买盘深度充足、置信度 ≥ 60% | 推荐 **28 套**（可用池 **29 套**），涵盖 `late_favorite`、`consensus_favorite`、`whale_follow` 及 25 套 0% Maker 稳态策略 |
| **Elevated（`low_liquidity`）** | 1h 波动 ≥ 2% 或 1m 急跌 ≥ 1%，但未触发恐慌红线 | 推荐 **22 套**（可用池 **23 套**，含 16 套 `elevated_*_maker`）；非豁免策略开仓规模自动按 `0.50×` 缩放 |
| **Panic（`extreme_panic`）** | BTC 1m/15m/1h/24h 跌幅触线，或 15s 内 ≥2 个非临期 token 买盘抽干 ≥70%（到期前 `< 45s` 自动豁免防误熔断） | **物理级切断非豁免策略新开仓**，仅放行 **19 套**全豁免 `panic_*_maker` 恐慌策略 |
| **Unsure（`unsure`，v0.4.5 新增）** | 锚定现货缺失/过期超过 `60s`，或置信度低于 `60%` | **Fail-closed**：推荐 **0 套**策略，阻断全部新开仓（`size_scale = 0`），绝不强行选策略 |

完整 64 套开源策略包清单与 Stone 5m 回测复现方式见 [西蒙斯策略挖掘引擎与 64 策略池](/strategy-miner#6-64-套开源策略包路径与正确复现前提)。

## 三、平滑切换：只禁新开仓，绝不干涉平仓

自动路由引擎遵循一条不可违背的安全红线：**只管控入场（Admission），绝不阻断出场（Exit）**。

- 当 `Regime Detector` 判定进入 `Extreme_Panic` 时，`admission.rs` 立即拒绝所有受限策略的新开仓 `OrderIntent`，并记录清晰的审计拒绝原因。
- 已经持有的仓位仍由 `exits.rs`、`LossBreaker` 与 `thesis_death` 持续守护，止损、时间止损与强制平仓通道 100% 畅通。
- 自动路由仅负责“开启 / 休眠 / 切换”策略，**永远无法绕过 `LossBreaker`、单笔名义上限与账户资金风控**。

## 四、策略自动路由控制面

用户无需手动编写脚本即可在 WebUI 与 IPC 层实时掌控市场状态与自动路由：

- **WebUI 顶部状态卡**：在策略页顶部实时展示当前 Regime（绿-正常 / 黄-低流动性 / 红-极端恐慌）、现货 1m 波动、盘口深度健康度以及当前自动路由决策，支持一键开关。
- **IPC 契约接口**：
  - `strategy.auto_route.status`（只读）：查询当前市场状态、恐慌原因、活跃策略集与影子引擎推荐组合。
  - `strategy.auto_route.set`（写）：热切换自动路由开关，立即生效且无需重启内核。

## 五、相关文档

- [现货恐慌熔断与高频剥头皮策略](/spot-panic-and-scalping) —— 五套适配高波与盘口失衡的高频剥头皮策略详解
- [影子进化引擎 2.0](/shadow-evolution) —— 后台影子孪生如何为不同 Regime 赛马选优
- [市场状态机附录](/MARKET_REGIME) —— 历史状态机参数参考
