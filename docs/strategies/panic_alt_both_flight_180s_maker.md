# `panic_alt_both_flight_180s_maker` — Panic / Extreme Volatility ALT BOTH panic_flight Maker

- **智能路由状态 (Regime)**：Panic / Extreme Volatility
- **正交切片**：资产 `ALT` ｜ 方向 `BOTH` ｜ 价格 `0.88–0.97` ｜ 窗口 `180–275s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if (asset == "SOL" or asset == "XRP") and (vol60 >= 30.0 and sr60 >= 3.0 and s_open >= 10.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 267 | **95.5%** | 92.1% | **1.85** | +1015 | $189 | +2.08σ |
| **Strict Blind (30%)** | 213 | **94.8%** | 91.6% | **1.70** | **+766** | $324 | **+1.71σ** |
| **27 天合计** | 480 | **95.2%** | — | — | **+1781** | — | — |
