# `elevated_all_dn_snr_30s_maker` — Elevated ALL DN snr Maker

- **智能路由状态 (Regime)**：Elevated
- **正交切片**：资产 `ALL` ｜ 方向 `DN` ｜ 价格 `0.84–0.95` ｜ 窗口 `30–90s`（尾盘主力 1.0x）
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if is_up == false and (vol60 >= 18.0 and snr >= 0.65 and s_open >= 12.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 32 | **96.9%** | 91.0% | **3.15** | +215 | $100 | +1.16σ |
| **Strict Blind (30%)** | 12 | **100.0%** | 92.2% | **99.90** | **+102** | $0 | **+1.01σ** |
| **27 天合计** | 44 | **97.7%** | — | — | **+317** | — | — |
