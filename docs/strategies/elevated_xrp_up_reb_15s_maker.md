# `elevated_xrp_up_reb_15s_maker` — Elevated / High Volatility XRP UP elev_reb Maker

- **智能路由状态 (Regime)**：Elevated / High Volatility
- **正交切片**：资产 `XRP` ｜ 方向 `UP` ｜ 价格 `0.85–0.96` ｜ 窗口 `15–65s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "XRP" and is_up == true and (vol60 >= 20.0 and rebound_round >= 0.10 and sr60 >= 2.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 47 | **95.7%** | 91.6% | **2.08** | +216 | $200 | +1.03σ |
| **Strict Blind (30%)** | 31 | **96.8%** | 91.8% | **2.70** | **+170** | $100 | **+1.00σ** |
| **27 天合计** | 78 | **96.2%** | — | — | **+386** | — | — |
