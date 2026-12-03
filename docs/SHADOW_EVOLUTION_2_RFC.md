# Shadow Engine & Shadow Evolution 2.0 技术设计（RFC）

> **状态**：已采纳并进入工程实施（P0–P3 渐进交付）  
> **目标**：将 BlitzkriegBot 的影子引擎与影子进化引擎从“0ms 黑盒试错调参（1.0）”升级为“延迟感知 + 全息微观结构记录 + 在线价格建模 + 统计稳健进化（2.0）”，在保留 4 道不可绕过的安全锁（Lock 0–3）的前提下，实现跨主机延迟自适应与可审计的可靠自我进化。

---

## 一、1.0 完整审计发现

对 `core/blitzkrieg_core/src/shadow/`、`strategies/shadow_twin.rs`、`shadow_evolution/` 与 `service/engine_cycle/ingest.rs` 的代码审计揭示了 5 个结构性短板：

1. **零延迟与瞬时成交失真**：`TwinReplay::on_tick` 在信号产生的同一 tick（0ms）直接按 `fillable_ask_size` 判定入场成交，未接入本机真实 WS 行情滞后与下单/撤单 RTT。高延迟机器上，影子孪生体吃到的“纸面优势”在实盘会产生严重滑点或踏空。
2. **行情喂数半盲与周期硬编码**：`ingest.rs` 的 `ShadowFeed` 仅喂 `Book`/`TopOfBook`/`Books`/`RoundMarkets`，丢弃了 `Spot`（现货）与 `Kline`（K 线）；`EngineStrategyShadow::on_tick` 的 `fresh` 闭包只返回当前单 token 盘口，对手侧返回 `None`；`TwinReplay` 中 `hold_sec` 硬编码了 `900_000` ms（15 分钟）。
3. **只留结果标量，无法支撑价格建模**：`TwinReplay` 仅记录 `(exit_ms, net_pnl)`，缺失盘口失衡度（OBI）、点差、现货基差、MFE/MAE 及入场前后价格轨迹；`NearMissRecorder` 与进化引擎割裂。
4. **机械搜索易卡死与短窗过拟合**：`variants.rs` 默认 2 个单旋钮 ±3% 变体且偏移绑定 `evolution_count`，不晋升就永远卡在同一旋钮直到 72h 深轮；`evaluator.rs` 仅做 30 分钟 / 30 笔点估计比较，缺乏配对显著性检验与回撤惩罚。
5. **缺少 Sim-to-Real 对齐门与上线后自动回滚**：未持续校验 Baseline 影子与实盘成交偏差，晋升后也无金丝雀观察期自动回滚。

---

## 二、2.0 四层闭环架构

### 层 1：现实校准层（`LatencyProfile` + `Latency-Aware TwinReplay`）
- **本机延迟画像（`shadow_evolution/latency.rs`）**：滑动记录本机 4 项实测延迟（WS 滞后、下单 RTT、撤单 RTT、实盘滑点 bps），动态计算 P50 / P90 / P99 与当前延迟档位 `LatencyRegime`（`Low < 80ms` / `Medium 80–250ms` / `High > 250ms`）。
- **虚拟在途撮合队列**：当 `exec_delay_ms > 0` 时，孪生体的入场与退出意图进入 `InflightOrder` 队列，设定 `execute_at_ms = now_ms + exec_delay_ms`，在后续到达的真实盘口 tick 上撮合；当 `exec_delay_ms == 0` 时保持确定性单拍兼容。
- **全量输入与真实持仓时钟**：
  - `EngineStrategyShadow` 维护全轮次多 token 盘口缓存，消除对手侧盲区；
  - 转发 `Spot` 与 `Kline` 事件到影子引擎；
  - `TwinPosition` 显式存储 `entered_at_ms`，彻底移除 `900_000` ms 硬编码。
- **Sim-to-Real 校准门（`CalibrationTracker`）**：滑动对比 Baseline 影子单与同策略实盘单的平均 PnL 与胜率偏差；若偏差持续超阈，暂停自动进化并上报告警。

### 层 2：全息微观结构与价格路径记录层（`shadow_evolution/episode.rs`）
每笔影子单、实盘单或 Near-Miss 信号落盘为紧凑的 `ShadowEpisode`（`<audit_dir>/episodes.jsonl`）：
- **决策瞬时特征**：`obi`（前 5 档买卖深度失衡）、`spread`、`mid`、`spot_price`、`time_left_sec`、`latency_p50_ms`、`latency_p90_ms`。
- **多延迟反事实价格轨迹**：在信号后 `+50ms / +150ms / +300ms / +600ms / +1500ms / +5000ms` 自动采样盘口 `mid`/`bid`/`ask`，直接刻画 Alpha 随机器延迟的衰减曲线。
- **持仓生命周期指标**：`mfe`（最大浮盈）、`mae`（最大浮亏）、`adverse_selection_1s`（成交后 1s 逆向偏移）、`net_pnl`。

### 层 3：在线价格与延迟衰减建模层（`shadow_evolution/price_model.rs`）
- **在线指数加权线性模型（Online EW-RLS）**：以特征向量 `x = [1, obi, spread, spot_momentum, time_left_norm]` 在线拟合未来 `Δt` 窗口内的预期价格偏移 `E[ΔP(Δt) | x]`，微秒级增量更新、零外部依赖。
- **延迟衰减曲线与安全边际建议**：基于多延迟反事实轨迹统计各延迟桶的平均边际衰减，输出 `latency_edge_buffer_bps(p90_ms)`，为高延迟主机提供量化的入场安全边际校准。

### 层 4：智能进化层（`shadow_evolution/bandit.rs` + `evaluator.rs` + `mod.rs`）
- **UCB1 多臂老虎机 + 停滞自动轮换**：为每个 `(strategy, latency_regime, knob, direction)` 维护滑动效用与探索计数；当当前变体组连续停滞无晋升时，自动按 UCB 分数轮换新旋钮，彻底消除卡死。
- **配对 Bootstrap 统计门禁 + 风险调整效用**：
  - 使用确定性 `xorshift64` 配对 Bootstrap（200 次重采样）检验 `Variant - Baseline` 逐笔收益差值的 95% 置信下界；
  - 效用函数：`utility = net_pnl - 0.5 * max_drawdown - 0.3 * tail_loss`。
- **金丝雀观测与自动回滚（`CanaryWatch`）**：参数晋升后监控后续实盘/基准成交；若连续亏损或实现均值显著低于影子置信下界，自动回滚至 `previous` 并把失败方向加入短期禁忌表。

---

## 三、不可绕过的安全边界（Lock 0–3 保持不变）

- **Lock 0（声明锁）**：只允许修改策略通过 `evolvable_knobs()` 显式声明的旋钮。
- **Lock 1（值域锁）**：严格限制在 `[min, max]` 合法区间内。
- **Lock 2（梯度锁）**：单步相对变化不超过 `±max_gradient`（默认 ±5%）。
- **Lock 3（物理法则锁）**：硬止损、连亏熔断、日亏上限、单笔名义上限永远在 `ImmutableConfig` 中，结构上不可进化。

---

## 四、分阶段实施清单

- **P0**：延迟画像 `LatencyProfile`、虚拟在途延迟撮合、全量多 token 盘口 + Spot/Kline 喂数、移除 `900s` 硬编码、`CalibrationTracker`。
- **P1**：`ShadowEpisode` 微观结构与多延迟反事实轨迹采集与落盘。
- **P2**：在线价格漂移模型 `OnlinePriceModel`、UCB1 `KnobBandit` + 停滞轮换、配对 Bootstrap + 风险调整评分、`CanaryWatch` 金丝雀自动回滚。
- **P3**：`shadow_evolution` 与 `auto_evolve` 出厂默认开启（保留 CLI / `.env` / WebUI 显式关闭能力）。
