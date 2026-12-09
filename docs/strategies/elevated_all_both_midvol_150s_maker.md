# `elevated_all_both_midvol_150s_maker` — Elevated / High Volatility ALL BOTH elev_midvol Maker

- **智能路由状态 (Regime)**：Elevated / High Volatility
- **正交切片**：资产 `ALL` ｜ 方向 `BOTH` ｜ 价格 `0.88–0.97` ｜ 窗口 `150–260s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if (vol60 >= 15.0 and vol60 <= 35.0 and s_open >= 8.0 and sr60 >= 2.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 1378 | **94.0%** | 92.2% | **1.35** | +2847 | $484 | +2.60σ |
| **Strict Blind (30%)** | 486 | **93.6%** | 91.7% | **1.33** | **+1009** | $372 | **+1.54σ** |
| **27 天合计** | 1864 | **93.9%** | — | — | **+3856** | — | — |
