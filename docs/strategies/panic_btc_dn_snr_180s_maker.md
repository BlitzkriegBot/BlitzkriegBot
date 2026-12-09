# `panic_btc_dn_snr_180s_maker` — Panic / Extreme Volatility BTC DN panic_snr Maker

- **智能路由状态 (Regime)**：Panic / Extreme Volatility
- **正交切片**：资产 `BTC` ｜ 方向 `DN` ｜ 价格 `0.72–0.85` ｜ 窗口 `180–275s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "BTC" and is_up == false and (snr >= 0.6 and s_open >= 10.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 55 | **90.9%** | 79.5% | **2.59** | +798 | $200 | +2.10σ |
| **Strict Blind (30%)** | 36 | **91.7%** | 79.2% | **2.89** | **+566** | $200 | **+1.84σ** |
| **27 天合计** | 91 | **91.2%** | — | — | **+1364** | — | — |
