# `panic_all_dn_snr_90s_maker` — Panic / Extreme Volatility ALL DN panic_snr Maker

- **智能路由状态 (Regime)**：Panic / Extreme Volatility
- **正交切片**：资产 `ALL` ｜ 方向 `DN` ｜ 价格 `0.88–0.97` ｜ 窗口 `90–240s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if is_up == false and (snr >= 0.6 and s_open >= 10.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 987 | **94.5%** | 93.0% | **1.30** | +1602 | $328 | +1.86σ |
| **Strict Blind (30%)** | 469 | **94.7%** | 92.9% | **1.36** | **+905** | $292 | **+1.50σ** |
| **27 天合计** | 1456 | **94.6%** | — | — | **+2507** | — | — |
