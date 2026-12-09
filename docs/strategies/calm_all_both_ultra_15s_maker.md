# `calm_all_both_ultra_15s_maker` — Normal / Calm ALL BOTH calm_ultra Maker

- **智能路由状态 (Regime)**：Normal / Calm
- **正交切片**：资产 `ALL` ｜ 方向 `BOTH` ｜ 价格 `0.78–0.90` ｜ 窗口 `15–65s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if (vol60 <= 18.0 and s_open >= 4.0 and sr60 >= 1.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 176 | **93.8%** | 85.2% | **2.62** | +1778 | $200 | +3.18σ |
| **Strict Blind (30%)** | 32 | **93.8%** | 85.2% | **2.60** | **+319** | $110 | **+1.36σ** |
| **27 天合计** | 208 | **93.8%** | — | — | **+2097** | — | — |
