# `elevated_alt_up_snr_20s_maker` — Elevated ALT UP snr Maker

- **智能路由状态 (Regime)**：Elevated
- **正交切片**：资产 `ALT` ｜ 方向 `UP` ｜ 价格 `0.78–0.92` ｜ 窗口 `20–105s`（尾盘主力 1.0x）
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if (asset == "SOL" or asset == "XRP") and is_up == true and (vol60 >= 18.0 and snr >= 0.65 and s_open >= 12.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 37 | **91.9%** | 85.8% | **1.91** | +273 | $100 | +1.05σ |
| **Strict Blind (30%)** | 22 | **100.0%** | 87.0% | **99.90** | **+332** | $0 | **+1.81σ** |
| **27 天合计** | 59 | **94.9%** | — | — | **+605** | — | — |
