# `panic_xrp_up_flush_90s_maker` — Panic / Extreme Volatility XRP UP panic_flush Maker

- **智能路由状态 (Regime)**：Panic / Extreme Volatility
- **正交切片**：资产 `XRP` ｜ 方向 `UP` ｜ 价格 `0.88–0.97` ｜ 窗口 `90–240s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "XRP" and is_up == true and (vol60 >= 35.0 and s_open >= 20.0 and sr60 >= 0.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 130 | **97.7%** | 94.1% | **2.71** | +512 | $189 | +1.74σ |
| **Strict Blind (30%)** | 144 | **96.5%** | 93.0% | **2.12** | **+559** | $292 | **+1.67σ** |
| **27 天合计** | 274 | **97.1%** | — | — | **+1070** | — | — |
