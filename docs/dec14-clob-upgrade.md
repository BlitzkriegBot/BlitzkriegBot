# 12 月 14 日 Polymarket 撮合引擎升级应对手册

2026 年 12 月 14 日 Polymarket CLOB 升级后，撤单 p99.9 延迟从 1,815ms 压降至 5.6ms、随机 2 秒延迟尖峰消失，且无破坏性 API 变更。这意味着依赖“狙击做市商卡顿报价”的高延迟脚本不会报错崩溃，而是会静默遭遇逆向选择（Adverse Selection）并持续失血。

本文档说明 BlitzkriegBot 针对本次微观结构相变的内核防护机制、策略延迟分层与切流前后的操作步骤。

## 1. 策略延迟敏感度分层

请根据部署节点的网络延迟（使用 `blitzkrieg --net-check` 实测）对策略分层运行，避免在远距离 $5 VPS 上硬跑拼延迟策略：

| 分层 | 适用策略 | 特征与 12/14 后表现 | 建议部署节点 |
| :--- | :--- | :--- | :--- |
| **Tier A：延迟敏感 / 5.6ms 撤单受益型** | `market_maker`、`postonly_pair`、`maker_pair`、`flash_arb`、`twap_sniper`、`spread_arb`（高频参数） | 强依赖撮合与撤单 RTT；做市类策略可反向利用 5.6ms 撤单保护挂单，但若主机 RTT 过高会被低延迟对手收割 | 迁至离 Polymarket CLOB 最近的低延迟机房（P90 RTT < 80ms，`LatencyRegime::Low`） |
| **Tier B：低配 VPS 友好 / 非拼手速型** | `pair_discount_arb`、`cross_venue_arb`、`consensus_favorite`、`late_favorite`、`whale_follow`、`smart_money_reverse`、`hot_side_momentum`、`fresh_breakout`、`kelly_coin`、`oracle_ruler` | 靠结构性定价、跨所价差、概率尾盘或链上聪明钱逻辑获利，不与 5.6ms 做市商抢单 | 可继续稳定运行于 $5 低配 VPS（配合影子引擎 2.0 延迟感知撮合 + 5120 MB `data/` 循环配额） |

### 实测主机真实延迟

切流前先在目标主机执行网络探针，确认真实 RTT 分布：

```bash
blitzkrieg --net-check
```

影子引擎 2.0 会在运行期持续采样 WS Lag 与 Order RTT 的 P50/P90/P99，并自动归类为 `Low (<80ms)` / `Medium (80–250ms)` / `High (>250ms)`，同时通过 EW-RLS 在线漂移模型按 P90 延迟动态提高安全边际。

## 2. 维护窗口只撤不建保护闸（美东 10–11 AM）

针对升级期间的 5 个美东上午 10:00–11:00 维护窗口，内核提供 `BK_MAINTENANCE_WINDOWS` 保护闸：

* **PreDrain（默认窗口前 300 秒）**：自动拒绝新开仓买单，并主动撤销所有在途开仓挂单（平仓/止损卖单永不阻塞）。
* **InWindow（维护时段内）**：维持开仓阻断，防止在断流或半恢复期挂出孤儿单。
* **PostCooldown（默认窗口后 60 秒）**：等待恢复后盘口深度稳定再放开新开仓。

在 `.env` 中按实际公告日期填入维护窗口（支持 `Z`、`-05:00`、`ET`/`EST`、`EDT`，多个窗口用逗号分隔）：

```dotenv
# 示例：美东 10:00–11:00 维护窗口（按实际公告日期填写）
BK_MAINTENANCE_WINDOWS=2026-12-14T10:00-05:00/2026-12-14T11:00-05:00
BK_MAINTENANCE_PRE_DRAIN_SECS=300
BK_MAINTENANCE_POST_COOLDOWN_SECS=60
```

## 3. Sim-to-Real 漂移与有毒成交（Toxic Fill）急停告警

无破坏性 API 变更的最大风险是“不报错但持续吃到有毒成交”。内核 `CalibrationTracker` 现已同步监控三项指标：

1. **Sim-to-Real 胜率偏离**（实盘与影子基准胜率差超过 25 个百分点）
2. **有毒成交率（Toxic Fill Rate）**（成交后即刻大幅逆向波动的占比超限）
3. **成交率骤降（Fill-Rate Collapse）**（实盘成交率跌破阈值）

一旦触发任一阈值，内核自动暂停进化并向外发出 `RiskAlert` 与 `SystemAlertEvent` 告警，避免继续在旧参数下静默失血。

## 4. 12 月 14 日切流后重置微观结构分界（Epoch Reset）

升级前的影子轨迹（`episodes.jsonl`）、EW-RLS 漂移权重与 UCB1 探索记忆全部来自“旧 2 秒卡顿时代”。切流完成后，在 `.env` 中设置新的分界标识并重启内核：

```dotenv
BK_SHADOW_EPOCH=2026-12-14-clob-v2
```

内核检测到 `epoch` 变化后，会自动清空旧 EW-RLS 权重、重置各策略 UCB1 臂统计与校准滑窗，并以当前主机真实延迟重新搭建影子变体集（Lock 0–3 不可变风控脊柱保持原样不受影响）。建议切流后先观察 24–48 小时让影子引擎在新盘口动力学下完成收敛。

## 5. 执行链路压榨、反接盘风控与 4-Token 流量核算

### 网络层长连接与 `TCP_NODELAY`

[extensions/polymarket/src/proxy.rs](../extensions/polymarket/src/proxy.rs) 统一为所有 Polymarket HTTP 客户端开启：

* `tcp_nodelay(true)`：禁用 Nagle 算法，撤单与下单包零等待直出。
* `tcp_keepalive(30s)` + `pool_max_idle_per_host(8)` + `pool_idle_timeout(90s)`：保持热 TCP/TLS 长连接池复用，避免撤单时重复握手。
* WebSocket 隧道同样显式设置 `stream.set_nodelay(true)`。

### 极速撤单热路径（零 `.await` 阻塞）

策略触发撤单或维护窗口进入 `PreDrain` 时，内核同步调用 `Core::cancel` → `queue_venue_cancel` → `order_activity_notify.notify_waiters()`，热路径无磁盘 I/O 与 `.await` 挂起；执行器 [extensions/polymarket/src/live.rs](../extensions/polymarket/src/live.rs) 被 `Notify` 即刻唤醒，优先于新下单并发派发全部撤单（`tokio::task::JoinSet`），且永不受 429 入场退避节流。

### 盘口微观毒流风控与延迟衰减门禁

[core/blitzkrieg_core/src/service/risk_admission/admission.rs](../core/blitzkrieg_core/src/service/risk_admission/admission.rs) 在 `place_gated` 中对新开仓买单（平仓/止损豁免）执行两道微秒级物理防御：

1. **Toxicity Guard（10× 抛压突增拒单）**：对比前档卖一量（`Book::ask_surge_ratio`），若卖一深度单 tick 暴增 ≥ 10 倍，立即以 `toxic_flow_ask_surge` 拒单并触发告警。
2. **Latency Decay Penalty（P90 延迟衰减扣减）**：读取 `shadow_evolution.latency_edge_buffer_bps()`，若 `best_ask + P90 预期漂移 > buy_limit`，判定延迟后净边际转负并直接放弃入场。

### 4-Token L2 增量流单日流量预估（$5 VPS 友好）

* 单条 `price_change` L2 增量帧约 **180–260 Bytes**（JSON），按单 Token 日均 3–8 次/秒更新估算：
  * 4 个活跃 Token 合计约 **12–32 帧/秒** ≈ **2.5–8.0 KB/s**；
  * 单日下行流量约 **210–690 MB/天**（含 WS 心跳与 5s 轻量对账），月度约 **6–20 GB**，完全落在 $5 低配 VPS（通常 500 GB–1 TB/月）的带宽红线以内。

