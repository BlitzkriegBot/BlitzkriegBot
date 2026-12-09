# `elevated_sol_up_midvol_20s_maker` — Elevated SOL UP midvol Maker

- **智能路由状态 (Regime)**：Elevated
- **正交切片**：资产 `SOL` ｜ 方向 `UP` ｜ 价格 `0.82–0.95` ｜ 窗口 `20–105s`（尾盘主力 1.0x）
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "SOL" and is_up == true and (vol60 >= 22.0 and vol60 <= 55.0 and s_open >= 14.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 74 | **94.6%** | 90.4% | **1.91** | +364 | $156 | +1.22σ |
| **Strict Blind (30%)** | 31 | **100.0%** | 90.1% | **99.90** | **+348** | $0 | **+1.85σ** |
| **27 天合计** | 105 | **96.2%** | — | — | **+712** | — | — |
