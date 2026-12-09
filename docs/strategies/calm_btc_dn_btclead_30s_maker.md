# `calm_btc_dn_btclead_30s_maker` — Normal / Calm BTC DN btclead Maker

- **智能路由状态 (Regime)**：Normal / Calm
- **正交切片**：资产 `BTC` ｜ 方向 `DN` ｜ 价格 `0.88–0.97` ｜ 窗口 `30–90s`（尾盘主力 1.0x）
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "BTC" and is_up == false and (vol60 <= 28.0 and btc_open >= 10.0 and s_open >= 8.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 27 | **100.0%** | 94.4% | **99.90** | +162 | $0 | +1.26σ |
| **Strict Blind (30%)** | 18 | **100.0%** | 93.6% | **99.90** | **+125** | $0 | **+1.11σ** |
| **27 天合计** | 45 | **100.0%** | — | — | **+287** | — | — |
