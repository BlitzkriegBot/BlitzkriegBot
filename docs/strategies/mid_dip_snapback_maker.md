# `mid_dip_snapback_maker` — Normal / Calm ALL DN calm_lockin Maker

- **智能路由状态 (Regime)**：Normal / Calm
- **正交切片**：资产 `ALL` ｜ 方向 `DN` ｜ 价格 `0.80–0.92` ｜ 窗口 `15–65s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if is_up == false and (vol60 <= 30.0 and sr60 >= 0.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 387 | **90.4%** | 86.6% | **1.48** | +1760 | $457 | +2.20σ |
| **Strict Blind (30%)** | 151 | **93.4%** | 87.2% | **2.08** | **+1083** | $313 | **+2.29σ** |
| **27 天合计** | 538 | **91.3%** | — | — | **+2843** | — | — |
