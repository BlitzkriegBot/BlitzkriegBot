# `elevated_alt_both_mom_15s_maker` — Elevated ALT BOTH mom Maker

- **智能路由状态 (Regime)**：Elevated
- **正交切片**：资产 `ALT` ｜ 方向 `BOTH` ｜ 价格 `0.80–0.92` ｜ 窗口 `15–90s`（尾盘主力 1.0x）
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if (asset == "SOL" or asset == "XRP") and (vol60 >= 20.0 and s_open >= 15.0 and sr60 >= 4.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 40 | **95.0%** | 86.4% | **3.01** | +403 | $100 | +1.58σ |
| **Strict Blind (30%)** | 31 | **100.0%** | 88.4% | **99.90** | **+411** | $0 | **+2.02σ** |
| **27 天合计** | 71 | **97.2%** | — | — | **+814** | — | — |
