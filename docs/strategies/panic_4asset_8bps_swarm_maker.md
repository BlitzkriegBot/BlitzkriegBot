# `panic_4asset_8bps_swarm_maker` — Panic / Extreme Volatility SOL BOTH panic_dip Maker

- **智能路由状态 (Regime)**：Panic / Extreme Volatility
- **正交切片**：资产 `SOL` ｜ 方向 `BOTH` ｜ 价格 `0.85–0.96` ｜ 窗口 `45–160s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "SOL" and (drop_round >= 0.02 and s_open >= 10.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 62 | **98.4%** | 90.3% | **6.71** | +571 | $100 | +2.15σ |
| **Strict Blind (30%)** | 40 | **100.0%** | 90.3% | **99.90** | **+437** | $0 | **+2.08σ** |
| **27 天合计** | 102 | **99.0%** | — | — | **+1008** | — | — |
