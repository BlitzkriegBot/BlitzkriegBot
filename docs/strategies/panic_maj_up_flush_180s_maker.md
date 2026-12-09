# `panic_maj_up_flush_180s_maker` — Panic / Extreme Volatility MAJ UP panic_flush Maker

- **智能路由状态 (Regime)**：Panic / Extreme Volatility
- **正交切片**：资产 `MAJ` ｜ 方向 `UP` ｜ 价格 `0.85–0.96` ｜ 窗口 `180–275s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if (asset == "BTC" or asset == "ETH") and is_up == true and (vol60 >= 35.0 and s_open >= 20.0 and sr60 >= 0.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 71 | **97.2%** | 91.6% | **3.21** | +443 | $100 | +1.71σ |
| **Strict Blind (30%)** | 67 | **95.5%** | 90.3% | **2.32** | **+397** | $136 | **+1.45σ** |
| **27 天合计** | 138 | **96.4%** | — | — | **+839** | — | — |
