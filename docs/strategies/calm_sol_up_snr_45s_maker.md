# `calm_sol_up_snr_45s_maker` — Normal / Calm SOL UP calm_snr Maker

- **智能路由状态 (Regime)**：Normal / Calm
- **正交切片**：资产 `SOL` ｜ 方向 `UP` ｜ 价格 `0.78–0.90` ｜ 窗口 `45–160s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "SOL" and is_up == true and (vol60 <= 30.0 and snr >= 0.6 and s_open >= 8.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 94 | **90.4%** | 85.3% | **1.61** | +552 | $180 | +1.40σ |
| **Strict Blind (30%)** | 37 | **91.9%** | 84.8% | **2.02** | **+305** | $144 | **+1.20σ** |
| **27 天合计** | 131 | **90.8%** | — | — | **+857** | — | — |
