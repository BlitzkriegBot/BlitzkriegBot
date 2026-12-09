# `panic_btc_both_flush_90s_maker` — Panic / Extreme Volatility BTC BOTH panic_flush Maker

- **智能路由状态 (Regime)**：Panic / Extreme Volatility
- **正交切片**：资产 `BTC` ｜ 方向 `BOTH` ｜ 价格 `0.85–0.96` ｜ 窗口 `90–240s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "BTC" and (vol60 >= 35.0 and s_open >= 20.0 and sr60 >= 0.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 153 | **96.7%** | 92.0% | **2.55** | +773 | $110 | +2.15σ |
| **Strict Blind (30%)** | 329 | **94.8%** | 91.2% | **1.78** | **+1318** | $200 | **+2.31σ** |
| **27 天合计** | 482 | **95.4%** | — | — | **+2090** | — | — |
