# `elevated_maj_both_snr_150s_maker` — Elevated / High Volatility MAJ BOTH elev_snr Maker

- **智能路由状态 (Regime)**：Elevated / High Volatility
- **正交切片**：资产 `MAJ` ｜ 方向 `BOTH` ｜ 价格 `0.80–0.92` ｜ 窗口 `150–260s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if (asset == "BTC" or asset == "ETH") and (vol60 >= 20.0 and snr >= 0.6 and s_open >= 10.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 273 | **91.2%** | 86.8% | **1.58** | +1397 | $512 | +2.14σ |
| **Strict Blind (30%)** | 255 | **91.0%** | 86.7% | **1.55** | **+1255** | $419 | **+2.03σ** |
| **27 天合计** | 528 | **91.1%** | — | — | **+2652** | — | — |
