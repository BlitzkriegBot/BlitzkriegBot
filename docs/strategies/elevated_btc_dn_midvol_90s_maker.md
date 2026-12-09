# `elevated_btc_dn_midvol_90s_maker` — Elevated / High Volatility BTC DN elev_midvol Maker

- **智能路由状态 (Regime)**：Elevated / High Volatility
- **正交切片**：资产 `BTC` ｜ 方向 `DN` ｜ 价格 `0.88–0.97` ｜ 窗口 `90–240s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "BTC" and is_up == false and (vol60 >= 15.0 and vol60 <= 35.0 and s_open >= 8.0 and sr60 >= 2.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 361 | **95.0%** | 92.9% | **1.45** | +809 | $490 | +1.55σ |
| **Strict Blind (30%)** | 130 | **96.9%** | 92.8% | **2.48** | **+592** | $188 | **+1.82σ** |
| **27 天合计** | 491 | **95.5%** | — | — | **+1401** | — | — |
