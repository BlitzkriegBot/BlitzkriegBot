# `calm_sol_dn_dual_20s_maker` — Normal / Calm SOL DN dual Maker

- **智能路由状态 (Regime)**：Normal / Calm
- **正交切片**：资产 `SOL` ｜ 方向 `DN` ｜ 价格 `0.84–0.95` ｜ 窗口 `20–105s`（尾盘主力 1.0x）
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "SOL" and is_up == false and (vol60 <= 30.0 and btc_sr60 >= 3.0 and eth_sr60 >= 3.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 121 | **95.0%** | 90.2% | **2.08** | +649 | $151 | +1.78σ |
| **Strict Blind (30%)** | 46 | **100.0%** | 90.0% | **99.90** | **+519** | $0 | **+2.26σ** |
| **27 天合计** | 167 | **96.4%** | — | — | **+1168** | — | — |
