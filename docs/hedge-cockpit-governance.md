# 对冲策略收敛与独立工作台治理方案

## 1. 背景与目标

`pair_*`、`hedge_*` 与 `cross_venue_arb` 属于市场中性（Market-Neutral）对冲/配对策略，其资金周转模式、单腿裸露风险与风控边界均不同于方向性单腿策略：

1. **额度与预算物理隔离**：对冲策略拥有独立预算池（`budget_usd`）、独立并发持仓上限（`max_positions`、`max_positions_per_asset`）与独立单腿金额上限（`max_order_notional_usd`），不再与方向性策略互相挤压下单名额。
2. **工作台与设置独立**：镜像跨所套利工作台（`ArbitragePage.vue`），在导航组「策略」下建立独立的「对冲（Hedge）」页面（导航顺序：`策略 -> 对冲 -> 套利 -> 蓝图 -> 智能交易 -> 裁决流 -> 进化`），集中管理预算、风控规则与单腿实时监控。
3. **策略包收敛治理（10 -> 3）**：消除按币种复制 `strategy.lua` 的碎片化维护，收敛为 3 个按执行档位划分的标准 `pair_*` 策略包，通过 `assets` 参数统一配置覆盖币种。

---

## 2. 策略收敛方案（10 -> 3 标准档位）

### 2.1 标准档位定义

| 标准策略包 | 执行模式 (`entry_quote_mode`) | 默认 `entry_window` | 默认 `assets` | 适用场景 |
| --- | --- | --- | --- | --- |
| `pair_tight_5m_maker` | `1` (`post-only@ask-1t`) | `0.7` | `BTC,ETH,SOL,XRP` | 贴近卖一挂单，成交率最高，适合深度好的主流币 |
| `pair_mid_5m_maker` | `2` (`post-only@mid`) | `0.7` | `BTC,ETH,SOL,XRP` | 盘口中间价挂单，兼顾成交率与安全边际（默认主力档位） |
| `pair_passive_5m_maker` | `3` (`post-only@bid`) | `0.7` | `BTC,ETH,SOL,XRP` | 被动挂买一，点差保护最强，适合点差较宽或波动较大的币种 |

### 2.2 统一风控参数（全档位共享）

所有标准档位共享以下核心防亏损规则（可通过对冲工作台统一修改并实时热推送至引擎）：

- **`min_leg_price = 0.40`**：禁止买入定价低于 `0.40` 的极端筹码，回测验证可过滤单边逆向选择尾盘亏损。
- **`force_hedge_leg_price = 0.20`**：持有未配对单腿时，一旦该腿实时价格跌破 `0.20`，立即按对手腿 `best_ask` 发出 `gap-fill-taker` 强制买入对称腿止损（不受最后 `force_hedge_sec` 窗口限制）。
- **`force_hedge_sec = 90`**：轮次最后 90 秒仍未配对时，按对手腿 `best_ask` 强制买入对称腿完成合并。
- **`max_pair_cost = 0.975`**：双腿配对总成本上限（相对结算 `$1.00` 保留 2.5% 安全边际，配合 `max_order_notional_usd = 25`）。

### 2.3 旧包退役路线

原有的 10 个按币种拆分的 `pair_*` 包（`pair_{btc,eth,sol,xrp}_{mid,tight}_5m_maker`、`pair_{maj,alt}_bid_5m_maker`）保留在仓库中作为过渡兼容（默认禁用），确保在途旧持仓正常合并与结算；待线上确认无旧包在途持仓后，再统一清理目录。

---

## 3. 独立预算与风控契约

### 3.1 `HedgeConfig` 持久化配置

配置独立持久化在 `data_dir/hedge-config.json`（不污染全局方向性主配置）：

- `enabled`: 对冲专区总开关（关闭后拒绝对冲新开仓，已持仓合并/退出不受影响）
- `budget_usd`: 对冲独立资金预算上限（`0` 表示继承全局 `max_open_notional_usd`）
- `max_positions` / `max_positions_per_asset`: 对冲池独立持仓数上限（`0` 表示继承全局）
- `max_order_notional_usd`: 对冲单笔下单金额上限（默认 `25`，`0` 表示继承全局）
- `min_leg_price` / `force_hedge_leg_price` / `force_hedge_sec` / `max_pair_cost`: 共享对冲规则
- `profiles`: 3 个标准档位各自的 `enabled` 状态与 `assets` 列表

### 3.2 IPC 与 HTTP API

| 用途 | 内核 IPC 动词 | WebUI 网关路由 |
| --- | --- | --- |
| 读取对冲配置 | `hedge.config.get` | `GET /api/hedge-config` |
| 保存并热推送对冲配置 | `hedge.config.set` | `POST /api/hedge-config/set` |
| 读取对冲工作台实时状态 | `hedge.status` | `GET /api/hedge-status` |

---

## 4. 独立前端工作台（`HedgePage.vue`）

- **导航位置**：`策略` 导航组下第 2 项：`策略` -> `对冲` -> `套利` -> `蓝图` -> `智能交易` -> `裁决流` -> `进化`。
- **核心模块**：
  1. **预算与敞口概览**：总开关、对冲已用预算 / 独立预算上限、当前持仓数、未配对单腿实时预警（展示当前价格与 `0.20` 强对冲线距离）。
  2. **标准档位与资产矩阵**：3 个标准档位卡片独立启停，并在卡片内直接勾选覆盖资产（BTC / ETH / SOL / XRP）。
  3. **独立预算与共享规则设置**：一处修改预算上限与 4 项核心风控参数，提交后立即持久化并热更新至引擎。
- **策略页收口**：普通「策略」列表页过滤掉 `pair_*` 与 `cross_venue_arb`，专注单交易所方向性策略管理，并在顶部提供跳转至对冲/套利专区的入口。

---

## 5. 治理红线

1. **禁止按币种复制策略包**：后续新增支持币种仅通过 `assets` 参数配置，不再新增 `pair_<asset>_*` 目录。
2. **现金真实性不可突破**：`budget_usd` 为真实账户现金的软配额隔离上限，所有实际下单仍必须经过 `Ledger::reserve` 真实资金扣减校验，严禁虚增资金。
3. **硬风控底线不可绕过**：全局 Kill Switch、账户日亏熔断对对冲池同样强制生效。
