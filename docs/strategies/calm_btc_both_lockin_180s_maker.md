# `calm_btc_both_lockin_180s_maker` — Normal / Calm BTC BOTH calm_lockin Maker

- **智能路由状态 (Regime)**：Normal / Calm
- **正交切片**：资产 `BTC` ｜ 方向 `BOTH` ｜ 价格 `0.88–0.97` ｜ 窗口 `180–275s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "BTC" and (vol60 <= 30.0 and sr60 >= 0.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 269 | **94.8%** | 91.5% | **1.69** | +972 | $176 | +1.92σ |
| **Strict Blind (30%)** | 81 | **96.3%** | 91.5% | **2.40** | **+421** | $100 | **+1.54σ** |
| **27 天合计** | 350 | **95.1%** | — | — | **+1392** | — | — |
