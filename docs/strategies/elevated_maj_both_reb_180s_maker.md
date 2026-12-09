# `elevated_maj_both_reb_180s_maker` — Elevated / High Volatility MAJ BOTH elev_reb Maker

- **智能路由状态 (Regime)**：Elevated / High Volatility
- **正交切片**：资产 `MAJ` ｜ 方向 `BOTH` ｜ 价格 `0.82–0.94` ｜ 窗口 `180–275s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if (asset == "BTC" or asset == "ETH") and (vol60 >= 20.0 and rebound_round >= 0.10 and sr60 >= 2.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 474 | **91.3%** | 87.9% | **1.46** | +1900 | $284 | +2.31σ |
| **Strict Blind (30%)** | 353 | **90.4%** | 87.5% | **1.34** | **+1165** | $563 | **+1.65σ** |
| **27 天合计** | 827 | **90.9%** | — | — | **+3065** | — | — |
