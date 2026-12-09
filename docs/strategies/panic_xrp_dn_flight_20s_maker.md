# `panic_xrp_dn_flight_20s_maker` — Panic XRP DN flight Maker

- **智能路由状态 (Regime)**：Panic
- **正交切片**：资产 `XRP` ｜ 方向 `DN` ｜ 价格 `0.82–0.95` ｜ 窗口 `20–105s`（尾盘主力 1.0x）
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "XRP" and is_up == false and (vol60 >= 28.0 and btc_open >= 15.0 and s_open >= 16.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 30 | **96.7%** | 89.8% | **3.36** | +236 | $100 | +1.24σ |
| **Strict Blind (30%)** | 32 | **96.9%** | 90.8% | **3.12** | **+212** | $100 | **+1.19σ** |
| **27 天合计** | 62 | **96.8%** | — | — | **+448** | — | — |
