# `panic_all_dn_flush_150s_maker` — Panic / Extreme Volatility ALL DN panic_flush Maker

- **智能路由状态 (Regime)**：Panic / Extreme Volatility
- **正交切片**：资产 `ALL` ｜ 方向 `DN` ｜ 价格 `0.80–0.92` ｜ 窗口 `150–260s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if is_up == false and (vol60 >= 35.0 and s_open >= 20.0 and sr60 >= 0.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 173 | **91.9%** | 87.2% | **1.65** | +912 | $278 | +1.85σ |
| **Strict Blind (30%)** | 244 | **90.6%** | 87.1% | **1.42** | **+974** | $290 | **+1.61σ** |
| **27 天合计** | 417 | **91.1%** | — | — | **+1887** | — | — |
