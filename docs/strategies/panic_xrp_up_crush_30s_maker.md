# `panic_xrp_up_crush_30s_maker` — Panic XRP UP crush Maker

- **智能路由状态 (Regime)**：Panic
- **正交切片**：资产 `XRP` ｜ 方向 `UP` ｜ 价格 `0.84–0.95` ｜ 窗口 `30–120s`（尾盘主力 1.0x）
- **执行模式**：0% 手续费 Maker 挂单入场 + 持有到期结算（`bk_thesis_death = false`），每轮单资产最优择优（Single-Best-Asset）
- **核心信号**：`if asset == "XRP" and is_up == true and (vol60 >= 30.0 and s_open >= 22.0 and sr60 >= 0.0) then signal_ok = true end`

## 27 天链上严格样本外回测（70% Train / 30% Strict Blind，$100/笔）

| 阶段 | 交易数 | 胜率 (WR) | 盈亏平衡 (BE) | 盈利因子 (PF) | 净收益 | 最大回撤 | 显著性 (z) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Train (70%)** | 29 | **96.5%** | 91.7% | **2.49** | +149 | $100 | +0.95σ |
| **Strict Blind (30%)** | 32 | **100.0%** | 91.5% | **99.90** | **+300** | $0 | **+1.72σ** |
| **27 天合计** | 61 | **98.4%** | — | — | **+449** | — | — |
