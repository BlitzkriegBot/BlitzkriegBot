# `panic_sol_both_crush_20s_maker` — Panic SOL BOTH crush Maker

- **智能路由状态 (Regime)**：Panic
- **正交切片**：资产 `SOL` ｜ 方向 `BOTH` ｜ 价格 `0.80–0.94` ｜ 窗口 `20–105s`（尾盘主力 1.0x）
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "SOL" and (vol60 >= 30.0 and s_open >= 22.0 and sr60 >= 0.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 40 | **97.5%** | 88.9% | **4.93** | +393 | $100 | +1.73σ |
| **Strict Blind (30%)** | 32 | **96.9%** | 89.8% | **3.58** | **+258** | $100 | **+1.32σ** |
| **27 天合计** | 72 | **97.2%** | — | — | **+651** | — | — |
