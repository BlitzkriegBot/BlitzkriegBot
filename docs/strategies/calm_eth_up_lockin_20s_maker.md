# `calm_eth_up_lockin_20s_maker` — Normal / Calm ETH UP calm_lockin Maker

- **智能路由状态 (Regime)**：Normal / Calm
- **正交切片**：资产 `ETH` ｜ 方向 `UP` ｜ 价格 `0.85–0.96` ｜ 窗口 `20–100s`
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "ETH" and is_up == true and (vol60 <= 30.0 and sr60 >= 0.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 230 | **94.3%** | 91.7% | **1.52** | +677 | $228 | +1.46σ |
| **Strict Blind (30%)** | 72 | **95.8%** | 91.2% | **2.22** | **+365** | $164 | **+1.39σ** |
| **27 天合计** | 302 | **94.7%** | — | — | **+1042** | — | — |
