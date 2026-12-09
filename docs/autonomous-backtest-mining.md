# 全自动 27 天回测与正期望策略挖掘

BlitzkriegBot 内置了一套完全自动化、零未来函数、端到端可复现的链上研究管线，覆盖**高速链上数据增量拉取 → 全量 70/30 样本外回测与克隆检测 → 正期望高胜率策略自动挖掘**三个环节。

## 1. 管线架构与脚本清单

| 阶段 | 脚本路径 | 核心职责 |
| --- | --- | --- |
| **数据采集** | `scripts/onchain-30d-incremental.py` | 30-slug 批量 Gamma API（`&closed=true`）+ 32 并发 `requests.Session` 长连接 CLOB 历史拉取 + Binance 1m 现货增量同步，配合 `scripts/install-autonomous-pull.sh` 每小时自动滚存 |
| **回测与克隆审计** | `scripts/backtest-audit-27d.py` | 对 `user_layer/strategies_lua/` 全部策略执行严格时间序 **70% Train / 30% Strict Blind** 零前视回测，并计算盲测两两 **Jaccard 交易重叠度**，自动拦截同质化克隆 |
| **正期望策略挖掘** | `scripts/mine-positive-ev-27d.py` | 在 8 大微结构原型族中自动网格挖掘低自由度（`<= 3` 核心条件）、单轮单资产择优（Single-Best-Asset）、严格样本外正期望且正交的候选策略 |

## 2. 一键运行命令

```bash
# 1) 增量更新最近 27~30 天链上 Polymarket 5m CLOB + Binance 1m 现货数据
python3 scripts/onchain-30d-incremental.py --days 27 --workers 32 --max-new 35000

# 2) （可选）安装 macOS LaunchAgent 每小时后台自动滚存数据
bash scripts/install-autonomous-pull.sh

# 3) 对当前仓库全部策略执行 27 天 70/30 严格盲测与零克隆审计
python3 scripts/backtest-audit-27d.py --clone-threshold 0.55

# 4) 自动挖掘新的高胜率正期望正交候选策略
python3 scripts/mine-positive-ev-27d.py --min-wr 80 --min-pf 1.18 --min-z 1.0 --max-jaccard 0.45
```

## 3. 严格准入门槛（硬性红线）

任何 5m Maker 策略要进入并留在仓库中，必须**同时**满足以下 6 项硬性验收标准：

1. **零前视严格样本外**：按时间顺序严格切分前 70% 为训练集（Train）、后 30% 为盲测集（Strict Blind），现货特征仅使用上一根已收盘 1m K 线，杜绝任何未来函数。
2. **双阶段高胜率**：训练集胜率 `>= 80%` **且** 盲测集胜率 `>= 80%`（当前 14 个精英策略盲测胜率均在 **85.3%–93.6%**）。
3. **严格正期望与盈利因子**：盲测 `WR > BE`、`Net > 0`、`PF >= 1.18`、`z >= +1.0σ`（双样本均为正期望，拒绝只在训练集好看的过拟合策略）。
4. **低自由度防过拟合**：核心信号条件数 `<= 3`，仅使用明确的市场微结构变量（开盘现货偏移、1m 动量、3m 波动率、轮内回撤/反弹、BTC/ETH 领涨、信噪比 SNR、四币共振）。
5. **零同质化克隆**：任意两策略在盲测集上的 `(slot, asset)` 交易集合 Jaccard 重叠度 `< 0.45`（当前 14 策略 91 组两两配对最高仅为 **0.40**）。
6. **0% Maker 持有到期**：全部保留 `bk_thesis_death(_pos, _ctx) return false`，不支付 Taker 止损费，单轮单资产择优（Single-Best-Asset）消除四币同时爆雷的 4 倍相关性尾部风险。

## 4. 36 策略零相似性正交重构结论（12 Normal / 12 Elevated / 12 Panic + 4 Core = 40）

基于 **26,770 个链上 5m 市场（7,389 个独立 5m 轮次，完整覆盖 27.00 天）** + **38,926 根 Binance 1m 现货 K 线 × 4 资产（BTC/ETH/SOL/XRP）**的审计与六维正交切分（单资产 × 方向 × 波动率状态 × 互斥时间窗 × 价格分层 × 微结构信号）：

- **彻底清除全部同质化克隆**：原 64 策略中存在 21 策略巨型克隆簇与多个 1.00 重合克隆，现已全部淘汰并重构为 **36 个零相似性 5m Maker 策略（Normal 12 + Elevated 12 + Panic 12）+ 4 个核心专用架构策略 = 40 个策略**，直接接入 `spot_panic` 智能路由。
- **极低重叠度硬证明**：36 个策略在 30% 严格盲测集上全部 **630 组两两配对最高 Jaccard 重叠度仅为 `0.150`**，其中 **367/630 组（58.3%）重叠度严格为 `0.000`**。
- **100% 样本外高胜率正期望**：全部 36 个 5m Maker 策略在 30% 严格盲测集上 **36/36 全部达标**，盲测胜率 **84.5%–100.0%**（4 个策略盲测 100% 零亏损），盲测盈利因子 **PF >= 1.20**，显著性 **z = +1.00σ 至 +2.94σ**。
- 完整 36+4 策略榜单与逐策略参数详见 [策略库总览 (40)](/strategies/)。
