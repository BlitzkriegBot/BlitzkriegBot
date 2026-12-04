# 现货恐慌熔断、策略自动路由与高频剥头皮策略指南

面向极端崩盘（如 BTC 单日 -10% 级连环爆仓）与 12·14 Polymarket 5.6ms 极速撤单时代，BlitzkriegBot 在内核与策略层新增了三大能力：

1. **市场状态感知与恐慌熔断器（`SpotPanicGuard` / Regime Detector）**
2. **按账户独立的策略自动路由（Dynamic Router）与策略页顶部“自动选择合适策略进行交易”卡片**
3. **极端恐慌尾部反抽策略（`panic_tail_scalp`）**

## 一、市场状态感知器与自动熔断（`SpotPanicGuard`）

内核实时监控两类正交的市场压力信号，并计算 **0–100 信心指数（Confidence Index）**：

| 状态 | 触发条件（默认值） | 内核动作 |
| :--- | :--- | :--- |
| **正常信心（`normal_confidence`）** | 现货与盘口深度平稳 | 策略全额正常开仓；影子引擎 2.0 后台持续练兵 |
| **低流动性 / 高波动（`low_liquidity`）** | BTC 1m 跌 ≥ 1.0% 或 1h 波动 ≥ 2.0% | 非豁免策略新开仓规模自动缩减至 `50%`（`BK_SPOT_PANIC_ELEVATED_SCALE`） |
| **极端恐慌（`extreme_panic`）** | BTC 1m 跌 ≥ 2.0%、15m 跌 ≥ 3.0%、1h 跌 ≥ 3.5%、24h 跌 ≥ 7.0%，或 15 秒内 ≥ 2 个活跃 Token 顶三档买盘深度骤降 ≥ 70% | 1. 硬拦截所有非豁免策略新开仓（`spot_panic_halt`）<br>2. 一键撤销非豁免策略的未成交开仓 BUY 挂单<br>3. 冻结影子引擎自动晋升（继续录 `episodes.jsonl` 珍贵崩盘样本）<br>4. 触发 `Critical` 系统告警通知<br>5. **绝不阻断任何平仓、止损与结算卖单** |

### `.env` 配置项（全部只读，出厂默认启用）

```dotenv
BK_SPOT_PANIC_ENABLED=true
BK_SPOT_PANIC_ANCHOR_ASSET=BTC
BK_SPOT_PANIC_1M_DROP_PCT=2.0
BK_SPOT_PANIC_15M_DROP_PCT=3.0
BK_SPOT_PANIC_1H_DROP_PCT=3.5
BK_SPOT_PANIC_24H_DROP_PCT=7.0
BK_SPOT_PANIC_ELEVATED_1H_MOVE_PCT=2.0
BK_SPOT_PANIC_ELEVATED_SCALE=0.50
BK_SPOT_PANIC_BID_DRAIN_PCT=70.0
BK_SPOT_PANIC_DRAIN_TOKENS=2
BK_SPOT_PANIC_COOLDOWN_SECS=300
BK_SPOT_PANIC_EXEMPT_STRATEGIES=panic_tail_scalp
```

## 二、WebUI 策略页“自动选择合适策略进行交易”卡片

在策略页顶部可以直接看到：
- **市场状态徽标**（绿 / 黄 / 红）与 **信心指数（0–100）**；
- **按账户独立开关**（通过 `strategy.auto_route.set` 写入 SQLite `account_settings`，默认关闭，不影响其它账户）；
- **当前行情适配策略**（常态/高波动推荐持仓结算正期望策略 `late_favorite`、`consensus_favorite`、`whale_follow`，极端恐慌仅保留 `panic_tail_scalp`）与**影子榜（后台最强变体）**。

## 三、极端恐慌尾部策略（`panic_tail_scalp`）

位于 `user_layer/strategies_lua/panic_tail_scalp`，默认不自动启用，建议先在 `dry` 模式配合影子引擎 2.0 观察：

- **`panic_tail_scalp`**（恐慌尾部廉价期权剥头皮）：反做 `late_favorite`，高波动期在 `0.10–0.22` 低价区间捕捉现货止跌收脚反弹，`+60%` 止盈 / `-35%` 硬止损 / `90s` 时间止损，默认在 `Panic Mode` 豁免。
- 注：早期中价位高频剥头皮策略（`obi_micro_reversion`、`gamma_spread_scalp`、`open_anchor_scalp`、`spot_lead_scalp`）在 Polymarket 官方 `0.07 * p * (1 - p)` 费率曲线下结构性负期望，已下线移除。
