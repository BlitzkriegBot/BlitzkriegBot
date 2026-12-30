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

| 市场状态（Regime） | 核心观测维度 | 路由动作（Smart Routing v3 · 现役 12 套正交 Maker/Taker 池，`user_layer/strategies_lua/`） |
| --- | --- | --- |
| **Normal（`normal_confidence`）** | 现货波动可控、买盘深度充足、置信度 ≥ 60% | 全量开放至 **Layer 2（单币现货微体制）× Layer 3（单 Token L2 盘口体制）**，由单一声明式 `STRATEGY_ROUTE_PROFILES` 按 `(Asset, Token)` 精准准入 |
| **Elevated（`low_liquidity`）** | 1h 波动 ≥ 2% 或 1m 急跌 ≥ 1%（美盘时段阈值收紧至 `0.70×`），或 Panic 恢复 300s 缓冲期 | **真正收窄策略池**：关闭高价负偏态、常规中段与薄盘策略，仅放行 3 套高波专精策略（`elevated_vol_breakout_maker`、`elevated_mid_surge_5m_maker`、`mined_panic_flight_winner_g1_1`），开仓规模 `0.50×`、同轮同向限额压至 `1` 笔 |
| **Panic（`extreme_panic`）** | BTC 1m/15m/1h/24h 跌幅触线（2%/3%/3.5%/7%），≥2 币同步 1m 闪崩 ≥2.5%，或 15s 内 ≥4 个非临期 token 买盘抽干 ≥85% | **Fail-closed 空池**：推荐 **0 套**策略，物理级切断全部非豁免新开仓并撤销未成交开仓买单；宏观安全不变量不可被下层覆盖 |
| **Unsure（`unsure`）** | 锚定现货缺失/过期超过 `60s`，置信度低于 `60%`，或 10s 流动性悬崖休眠 | **Fail-closed**：推荐 **0 套**策略，阻断全部新开仓（`size_scale = 0`），绝不强行选策略 |

## 二（续）、Smart Routing v3：单币现货微体制 × 单 Token L2 盘口体制

在 `Normal` 与 `Elevated` 宏观状态下，内核（`core/blitzkrieg_core/src/spot_panic/asset_regime.rs` 与 `policy.rs`）以零额外行情源、零热路径分配、Live/Dry/Backtest 100% 同路径执行两层精准路由，**彻底消除单币波动连坐全盘与毒盘误入**：

1. **Layer 2A · 单币归一化 3 分钟微波动（`AssetVolTier`，互不连坐）**：按币种基准波动 Beta 归一化（`BTC/BNB=1.00`、`ETH/SOL/XRP=1.15`、`DOGE/HYPE=1.30`），独立划分 `DeadCalm`（`< 8 bps`）、`Active`（`8..24 bps`）、`HighVol`（`24..180 bps`，60s 退级滞回）、`Shock`（`>= 180 bps` 或 1m ≥ 2.5%，仅熔断该单币）。DOGE/HYPE 高波不会误关平静的 BTC。
2. **Layer 2B · 单币 5 态互斥现货微形态（`AssetSpotRegime`）**：

| 单币现货形态 | 实时判定特征（基于本币现货 + BTC 锚） | 切换纪律与路由效果 |
| --- | --- | --- |
| **`TrendClean`（干净单边）** | 本币 60s 效率比 `ER >= 0.50`、`flips <= 1`、且 BTC 未强反向 | 2 确认 + 20s 驻留；放行顺势/脉冲/突破、回踩 Maker（`trend_pullback_5m_maker`）与宽点差 Maker 组，**禁止逆势抄底策略** |
| **`CalmRange`（温和均衡）** | 本币 `DeadCalm / Active`、`flips <= 1`、无剧烈单边 | 2 确认 + 20s 驻留；放行极低波/温和漂移 Maker（`calm_drift_anchor_5m_maker`）、点差/早盘/中段/温和反抽，**禁止高波专精策略** |
| **`VolExpansion`（有效高波扩张）** | 本币进入 `HighVol` 且 `ER >= 0.40`（有方向真突破） | 2 确认 + 30s 驻留；放行 3 套高波专精（`elevated_mid_surge_5m_maker`、`elevated_vol_breakout_maker`、`mined_panic_flight_winner_g1_1`），同轮同向限额 `1` 笔 |
| **`ChopWhipsaw`（拉锯洗盘 · 防御）** | 本币开盘锚翻转 `flips >= 2` 且 `ER < 0.35`，或 `HighVol` 下 `ER < 0.35` | **0 延迟立即抢占** + 30s 冷却；切断全部顺势突破与薄盘 Maker，**仅放行现货收复反抽双引擎（`chop_reclaim_5m_maker`、`mid_reversion_5m_taker`）** |
| **`LiquidityStress`（局部流动性抽干 · 防御）** | 本币关联非临期 Token 买盘深度骤降或单币 `Shock` | **0 延迟立即抢占** + 30s 冷却；**该币空池观望**，严禁任何策略（含 `thin_book_spread`）接飞刀 |

3. **Layer 3 · 单 Token L2 盘口体制门（`FastTokenRegime`）**：对目标买入 Token 实时追踪 `Range / TrendUp / TrendDown / Volatile / Unknown`——顺势、突破与薄盘策略**仅允许 `Range / TrendUp`，硬性拒绝 `Volatile / TrendDown / Unknown`**；逆势均值回归（`mid_reversion_5m_taker`）仅允许企稳的 `Range` 盘口，硬性拒绝落刀中的 `TrendDown`、`TrendUp` 与 `Volatile`。
4. **同轮跨币相关集中度与 L2 质量门**：同轮同向限额在 `Normal + TrendClean/CalmRange` 严格封顶 **2 笔**，在 `Elevated / VolExpansion / ChopWhipsaw` 收紧至 **1 笔**；叠加点差、resting bid 深度（`>= $15`）、Taker VWAP 冲击（`<= 2c`）与 Top-3 OBI 硬门。

现役策略清单与参数契约见 `core/blitzkrieg_core/src/spot_panic/policy.rs` 与 [策略库总览](/strategies/)。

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
