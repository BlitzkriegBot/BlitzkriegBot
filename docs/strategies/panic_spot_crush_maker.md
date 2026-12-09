# `panic_spot_crush_maker` — Panic / Extreme Volatility ALL UP panic_dip Maker

- **智能路由状态 (Regime)**：Panic / Extreme Volatility
- **正交切片**：资产 `ALL` ｜ 方向 `UP` ｜ 价格 `0.85–0.96` ｜ 窗口 `150–260s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if is_up == true and (drop_round >= 0.02 and s_open >= 10.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 41 | **97.6%** | 88.6% | **5.16** | +416 | $100 | +1.81σ |
| **Strict Blind (30%)** | 30 | **100.0%** | 88.2% | **99.90** | **+406** | $0 | **+2.01σ** |
| **27 天合计** | 71 | **98.6%** | — | — | **+822** | — | — |
