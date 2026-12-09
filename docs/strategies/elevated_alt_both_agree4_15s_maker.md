# `elevated_alt_both_agree4_15s_maker` — Elevated ALT BOTH agree4 Maker

- **智能路由状态 (Regime)**：Elevated
- **正交切片**：资产 `ALT` ｜ 方向 `BOTH` ｜ 价格 `0.82–0.95` ｜ 窗口 `15–45s`（尾盘主力 1.0x）
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if (asset == "SOL" or asset == "XRP") and (vol60 >= 18.0 and agree5 >= 4 and s_open >= 10.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 37 | **97.3%** | 90.3% | **3.87** | +287 | $100 | +1.44σ |
| **Strict Blind (30%)** | 20 | **100.0%** | 90.3% | **99.90** | **+219** | $0 | **+1.47σ** |
| **27 天合计** | 57 | **98.2%** | — | — | **+506** | — | — |
