# RFC: 抗延迟分层被动做市模式（Slow-MM, 200ms–1000ms RTT）

- **状态**：Phase 0 立项实施中（Shadow Validation）
- **适用环境**：家用宽带 / 非共置 VPS / Polymarket CLOB API（往返延迟 `200ms–1000ms`）
- **核心模块**：`core/blitzkrieg_core/src/slow_mm.rs`（Phase 0 影子做市与定价内核）
- **规划入口**：WebUI「策略（`fleet`）」分组下独立页签「做市（`market_making`）」

## 1. 背景与核心判断

在 `200ms–1000ms` 的网络延迟下，试图与 5ms 机房做市商在盘口第一档（`mid ± 1¢`）拼撤单速度在数学上必然失败：当外部现货或大单冲击到来时，撤单指令仍在网络在途，旧挂单会被对手盘精准扫走，产生持续性的负 **Markout（逆向选择损耗）**。

BlitzkriegBot 的做市模式不追求“拼速度撤单”，而是定位为 **抗延迟分层被动做市（Slow-MM）**：

1. **用价格距离换取时间安全垫**：半价差随实测 $\text{RTT}_{p95}$ 与短期波动率 $\sigma_{1s}$ 动态拓宽，使常规 1 秒内的噪声波动无法击穿挂单。
2. **用库存偏斜替代主动吃单**：采用面向二元市场 $[0.01, 0.99]$ 改造的 Avellaneda-Stoikov 保留价模型，通过报价偏斜引导自然流量回补库存，并复用现有的 **YES + NO = \$1.00 自动 Merge** 链路锁死双边现金。
3. **用行情状态门控前置躲避毒流**：直接接入现有 `HedgeRegimeGuard`（6s 现货急冲 + 5s 盘口中价跳变 + 跨币种共振），在单边爆发前主动撤单。
4. **用成交后 `+5s / +30s` Markout 闭环自检**：持续评估每笔 Maker 成交的质量，一旦某标的毒流恶化自动拉宽安全垫或触发冷却，不凭主观感觉硬扛。

## 2. 数学与执行机制设计

### 2.1 延迟感知定价（Latency-Aware Avellaneda-Stoikov）

设当前公允中价为 $p_{\text{fair}}$，归一化净库存 $q \in [-Q_{\max}, Q_{\max}]$，风险厌恶系数 $\gamma$，短期盘口波动率 $\sigma_{1s}$，剩余到期时间 $\tau$，实测 API 往返延迟 95 分位为 $\text{RTT}_{p95}$（秒）：

$$r = p_{\text{fair}} - q \cdot \gamma \cdot \sigma_{1s}^2 \cdot \tau$$

$$\delta = \max\left(\delta_{\min},\; \frac{1}{2}\gamma \sigma_{1s}^2 \tau + k_{\text{lat}} \cdot \sigma_{1s} \cdot \sqrt{\text{RTT}_{p95}}\right) \cdot m_{\text{regime}} \cdot m_{\text{tox}}$$

- $m_{\text{regime}}$：行情状态倍率（`Chop = 1.0`，`Transition = 1.35`，`TrendShock` 直接全撤停挂）。
- $m_{\text{tox}}$：毒流反馈倍率（滚动 `+30s` Markout 为负时自动上浮，上限 `2.5`）。
- 最终报价按 1¢（`0.01`）取整并钳位至 `[0.01, 0.99]`，且强制满足 `post_only`（买单不高于 `best_ask - 0.01`，卖单不低于 `best_bid + 0.01`）。

### 2.2 改单死区与在途单状态机（Hysteresis & In-Flight Guard）

高延迟下高频撤改单会带来两大灾难：**触发交易所 Rate Limit** 与 **撤单在途期间重复下单导致超预算**。

- **改单死区（Requote Deadband）**：仅当 `|目标价 - 当前挂单价| >= deadband`（默认 `1.5¢–2¢`）或挂单存活超过 `max_quote_ttl_ms` 时才发起撤改。
- **严格状态机**：每侧挂单独立维护 `Empty -> PendingNew -> Live -> PendingCancel -> Empty`：
  - `PendingNew` 经过单程延迟 $\text{RTT}/2$ 才落地为 `Live`；若落地瞬间已穿过盘口，按 `post_only` 拒单处理，绝不误付 Taker 手续费。
  - `PendingCancel` 经过单程延迟 $\text{RTT}/2$ 才真正撤单成功；**在途窗口内挂单仍可能被毒流击穿成交**（Phase 0 影子模拟器必须如实建模此物理缺陷，禁止“零延迟瞬撤”的虚假回测）。

### 2.3 三级库存红线与尾盘 Gamma 屏蔽

| 库存 / 时间区间 | 报价行为 |
| :--- | :--- |
| `\|q\| < 40% Q_max` 且 `τ >= T_cutoff` | 双边正常报价，按保留价 $r$ 温和偏斜 |
| `40% <= \|q\| < 80% Q_max` | 强烈偏斜；重仓侧缩量或外推，轻仓侧/对侧收紧引导自然回补或 YES+NO Merge |
| `\|q\| >= 80% Q_max` | 重仓侧停挂，仅挂减仓侧（或对侧 Token） |
| `τ < T_cutoff`（默认 `45s–60s`） | **尾盘 Gamma 屏蔽**：全撤新挂单，规避到期前二元 Delta 暴涨 |
| `RTT_p95 > dead_man_rtt_ms`（默认 `1200ms`） | **Dead-Man's Switch**：网络恶化立即全撤，等待延迟恢复 |

### 2.4 适用标的筛选

- **优先标的**：自然价差 `3¢–8¢` 的 1h / 日盘 / 事件盘、含 Polymarket Liquidity Rewards 激励的盘口、低波动期的 15m 盘口。
- **排除标的**：价差常年 `1¢` 且信息冲击密集的 5m 极窄盘口。

## 3. 产品规划（WebUI 与预设档位）

### 3.1 信息架构

在 `ui/webapp/webui/src/lib/nav.ts` 的 `fleet`（「策略」组）下新增平级叶子页签：
- `id: 'market_making'`, `label: '做市'`（与 `strategies` / `hedge` / `arbitrage` 平级）。
- `Strategies.vue` 排除做市策略统计，保持单所策略页口径纯粹。

### 3.2 三档一键预设

| 预设档位 | 适用 RTT | 最小半价差 $\delta_{\min}$ | 延迟系数 $k_{\text{lat}}$ | 改单死区 | 尾盘停挂线 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| 保守防守（`conservative_high_latency`） | 500–1000ms | `0.03` (3¢) | `2.2` | `0.02` | `60s` |
| 均衡做市（`balanced_mid_latency`） | 200–500ms | `0.02` (2¢) | `1.6` | `0.015` | `45s` |
| 奖励收割（`reward_harvester`） | 200–600ms | `0.015` (1.5¢) | `1.8` | `0.015` | `60s` |

### 3.3 页面核心组件

1. **顶部 KPI 与网络健康条**：活跃市场数、净库存敞口（USD / Net Delta）、挂单预算占用、PnL 拆分（价差收益 / 库存浮盈 / 毒流 Markout / 返佣估算）、实时 `RTT p50 / p95`。
2. **做市标的池实时报价表**：各市场盘口价差、我方 Bid/Ask 档位、库存水位柱、滚动 `+5s / +30s` Markout 质量、单市场启停开关。
3. **熔断与保护状态栏**：联动显示 `HedgeRegimeGuard` 状态、Dead-Man's Switch 状态与最近触发冷却的标的。

## 4. 路线图与立项门禁（Go / No-Go）

1. **Phase 0（当前 · 影子做市验证，零资金风险）**
   - 落地 `slow_mm.rs` 定价引擎 + 含在途撤单脆弱性的影子模拟器 + `+5s / +30s` Markout 统计与 Go/No-Go 报告。
   - **立项硬门禁**：在真实盘口与真实 RTT 下连续运行 48 小时，至少 3 个目标市场满足 `价差收益 + 估算返佣 > 毒流 Markout 损耗`，且每分钟改单次数处于限流安全区。
2. **Phase 1（MVP 实盘引擎 + 基础做市页）**
   - 接入实盘 `post_only` 下单/撤单通道、独立预算池与断线全撤；上线 WebUI「做市」页签基础版。
   - **验收标准**：单市场小额限额（\$50–\$100）连续 7 天零双倍挂单、零意外 Taker 吃单、账本零偏差。
3. **Phase 2（YES/NO 自动 Merge + 自适应毒流调参）**
   - 接通 `pair` 自动 Merge 降库存闭环；根据滚动 `+30s` Markout 自动调节各标的 $k_{\text{lat}}$ 与预算倾斜。
