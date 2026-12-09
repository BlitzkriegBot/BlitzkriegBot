# `late_fav_lockin_maker` — Multi-Asset 3/4-Swarm Mid-Late Lock-In Maker (v3)

- **适用状态 (Regime)**：Normal / Elevated (60-180s Left, 3/4-Asset Alignment)
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号（低自由度 `<= 3` 条件）**：`if agree5 >= 3 and s_open >= 10.0 then signal_ok = true end`
- **价格与时间窗口**：`min_px = 0.82`，`max_px = 0.95`，`time_left = 60–180s`

## 策略逻辑

Single-best-asset swarm lock-in: requires >= 3 of 4 major crypto assets moving >= 5 bps in the same direction plus >= 10 bps own open spot lead in 0.82-0.95.

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 1948 | **91.3%** | — | **1.22** | +$3,763 | — | — |
| **Strict Blind (30%)** | 1157 | **90.9%** | 89.4% | **1.19** | **+$1,947** | $625 | **+1.68σ** |
