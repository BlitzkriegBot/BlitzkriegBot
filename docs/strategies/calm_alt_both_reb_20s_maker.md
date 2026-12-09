# `calm_alt_both_reb_20s_maker` — Normal / Calm ALT BOTH calm_reb Maker

- **智能路由状态 (Regime)**：Normal / Calm
- **正交切片**：资产 `ALT` ｜ 方向 `BOTH` ｜ 价格 `0.75–0.88` ｜ 窗口 `20–100s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if (asset == "SOL" or asset == "XRP") and (vol60 <= 30.0 and rebound_round >= 0.08 and sr60 >= 2.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 383 | **84.1%** | 81.7% | **1.19** | +1130 | $861 | +1.20σ |
| **Strict Blind (30%)** | 163 | **86.5%** | 82.0% | **1.40** | **+875** | $360 | **+1.49σ** |
| **27 天合计** | 546 | **84.8%** | — | — | **+2005** | — | — |
