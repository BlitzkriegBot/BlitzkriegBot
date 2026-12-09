# `calm_maj_both_agree4_20s_maker` — Normal / Calm MAJ BOTH calm_agree4 Maker

- **智能路由状态 (Regime)**：Normal / Calm
- **正交切片**：资产 `MAJ` ｜ 方向 `BOTH` ｜ 价格 `0.88–0.97` ｜ 窗口 `20–100s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if (asset == "BTC" or asset == "ETH") and (vol60 <= 30.0 and agree5 >= 4 and sr60 >= 1.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 163 | **97.5%** | 94.0% | **2.59** | +636 | $139 | +1.93σ |
| **Strict Blind (30%)** | 67 | **97.0%** | 93.6% | **2.28** | **+255** | $100 | **+1.13σ** |
| **27 天合计** | 230 | **97.4%** | — | — | **+892** | — | — |
