# `panic_btc_up_vrev_45s_maker` — Panic / Extreme Volatility BTC UP panic_vrev Maker

- **智能路由状态 (Regime)**：Panic / Extreme Volatility
- **正交切片**：资产 `BTC` ｜ 方向 `UP` ｜ 价格 `0.82–0.94` ｜ 窗口 `45–160s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "BTC" and is_up == true and (rebound_round >= 0.10 and sr60 >= 2.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 362 | **91.7%** | 88.4% | **1.46** | +1382 | $552 | +1.95σ |
| **Strict Blind (30%)** | 209 | **91.9%** | 88.4% | **1.48** | **+808** | $235 | **+1.56σ** |
| **27 天合计** | 571 | **91.8%** | — | — | **+2190** | — | — |
