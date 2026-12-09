# `calm_all_dn_ethlead_45s_maker` — Normal / Calm ALL DN calm_ethlead Maker

- **智能路由状态 (Regime)**：Normal / Calm
- **正交切片**：资产 `ALL` ｜ 方向 `DN` ｜ 价格 `0.88–0.97` ｜ 窗口 `45–160s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if is_up == false and (vol60 <= 30.0 and eth_sr60 >= 2.0 and s_open >= 6.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 718 | **95.3%** | 93.1% | **1.49** | +1671 | $466 | +2.28σ |
| **Strict Blind (30%)** | 224 | **96.4%** | 93.1% | **1.98** | **+786** | $194 | **+1.95σ** |
| **27 天合计** | 942 | **95.5%** | — | — | **+2457** | — | — |
