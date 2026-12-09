# `calm_all_dn_agree4_15s_maker` — Normal / Calm ALL DN calm_agree4 Maker

- **智能路由状态 (Regime)**：Normal / Calm
- **正交切片**：资产 `ALL` ｜ 方向 `DN` ｜ 价格 `0.85–0.96` ｜ 窗口 `15–65s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if is_up == false and (vol60 <= 30.0 and agree5 >= 4 and sr60 >= 1.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 74 | **97.3%** | 92.1% | **3.13** | +426 | $162 | +1.65σ |
| **Strict Blind (30%)** | 23 | **100.0%** | 92.4% | **99.90** | **+192** | $0 | **+1.38σ** |
| **27 天合计** | 97 | **97.9%** | — | — | **+618** | — | — |
