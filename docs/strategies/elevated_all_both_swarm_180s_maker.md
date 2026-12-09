# `elevated_all_both_swarm_180s_maker` — Elevated / High Volatility ALL BOTH elev_swarm Maker

- **智能路由状态 (Regime)**：Elevated / High Volatility
- **正交切片**：资产 `ALL` ｜ 方向 `BOTH` ｜ 价格 `0.72–0.85` ｜ 窗口 `180–275s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if (vol60 >= 18.0 and agree5 >= 3 and s_open >= 10.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 665 | **82.3%** | 79.3% | **1.21** | +2475 | $1005 | +1.88σ |
| **Strict Blind (30%)** | 534 | **82.0%** | 78.7% | **1.24** | **+2258** | $1037 | **+1.88σ** |
| **27 天合计** | 1199 | **82.2%** | — | — | **+4733** | — | — |
