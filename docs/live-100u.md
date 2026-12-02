---
title: 100 USDC 实盘配置
description: 仅在明确授权实盘时使用的小资金配置清单。
outline: [2, 3]
---

# 100 USDC 实盘配置（显式选用）

> **这页解决什么**：把「小资金实盘」的全部前提、限额和预检集中在一页。
> **适合谁**：已经完成 72 小时 dry-run，并准备由本人承担真实资金风险的操作者。
> **读完你能做什么**：核对 `production-live-100u.env` 的每个限额，跑完只读预检，并知道怎样把这套配置交给已在运行的进程。

本金按 100 USDC 算。这份配置不会变成默认启动：`.env.example` 与 `production-72h.env` 里的 `DRY_RUN` 仍然是 `true`，只有 `user_layer/configs/production-live-100u.env` 把 `DRY_RUN` 写成 `false`，**source 这个文件就是实盘授权动作**。

相关 issue：#870。

## 限额

以下值全部来自 `production-live-100u.env` 本身（旧 `production-live-100u.toml` / `default.toml` 已随 issue #967 退役，只作历史存档，不会被读取）：

| 配置项 | 值 | 说明 |
| --- | ---: | --- |
| `DRY_RUN` | `false` | 唯一会开关实盘的键 |
| `BK_LIVE_BANKROLL_USD` | `100` | 本金口径，供预检核对 |
| `BK_MAX_DAILY_LOSS` | `5` | 日亏绝对上限（USD） |
| `BK_MAX_DAILY_LOSS_PCT` | `5` | 日亏相对上限（%） |
| `BK_SIZE_PCT` | `1` | 每次进场预算 = 现金权益的 1%，即 $1 |
| `BK_MAX_ORDER_NOTIONAL_PCT` | `2` | 单笔名义额 ≤ 权益的 2% |
| `BK_LIVE_MAX_ORDER_NOTIONAL` | `2` | 单笔名义额绝对上限（USD） |
| `BK_LIVE_MIN_SHARES` / `BK_LIVE_MAX_SHARES` | `1` / `2` | 下单股数区间 |
| `BK_MAX_ORDERBOOK_STALE_MS` | `3500` | 盘口过期阈值 |
| `BK_RISK_MAX_SINGLE_LOSS_USD` | `0.50` | 单笔止损上限 |
| `BK_RISK_MAX_DAILY_DRAWDOWN_USD` | `5` | 日回撤上限 |
| `BK_RISK_MAX_POSITION_SIZE` | `5` | 单仓上限 |
| `BK_RISK_MAX_CONSECUTIVE_LOSSES` | `4` | 连亏熔断次数 |
| `BK_RISK_COOLDOWN_MINUTES` | `30` | 熔断冷却 |

策略允许名单是空的。有策略通过 soak 门禁（PF ≥ 1.1、最大回撤 ≤ $5、至少 30 笔平仓）之前，不要往 `production-live-100u.allowlist` 里加名字。

::: tip `BK_LIVE_*` 只约束预检
`BK_LIVE_BANKROLL_USD`、`BK_LIVE_MAX_ORDER_NOTIONAL`、`BK_LIVE_MIN_SHARES` / `BK_LIVE_MAX_SHARES` 只被 `live-100u-preflight.mjs` 读取，内核没有这些键的读点。内核实际执行的是 `BK_MAX_DAILY_LOSS[_PCT]`、`BK_SIZE_PCT`、`BK_MAX_ORDER_NOTIONAL_PCT`、`HFT_MIN_SHARES` / `HFT_MAX_SHARES`（或对应的 `--min-shares` / `--max-shares`）与 `BK_RISK_*`。

注意：`production-live-100u.env` 目前只写了 `BK_LIVE_*` 的股数带，没有写 `HFT_MIN_SHARES` / `HFT_MAX_SHARES`。要让运行中的内核真正执行 1–2 股的限制，需要在这份配置里补上 `HFT_MIN_SHARES=1`、`HFT_MAX_SHARES=2`（launcher 会把它们转成内核的 `--min-shares` / `--max-shares`），否则股数带只停留在预检层面。
:::

## 只读预检

预检不签名、不读私钥、不启动会下单的进程。它用 `eth_call` 读 Polygon 上的 USDC.e 余额和三个交易所合约的授权，再用公开的 data API 读持仓和成交，跟本地持仓 / 成交记录对账。

```bash
node scripts/live-100u-preflight.mjs --self-test
node scripts/live-100u-preflight.mjs --config
POLYMARKET_FUNDER_ADDRESS=0x... node scripts/live-100u-preflight.mjs --chain
```

`--chain` 还可能读 `POLYGON_RPC_URL`（默认公共 RPC）。预检不启动、也不停掉已经在跑的进程。

通过条件：

- USDC.e 余额在 90 到 110 之间（100 的 ±10%）
- CTF Exchange、Neg Risk Exchange、Neg Risk Adapter 的授权都不少于余额
- 链上持仓和本地持仓一致（0.01 股以内）
- 有本地成交日志时，交易哈希集合必须和链上一致
- 没有本地日志时，链上必须是空仓且没有成交；否则拒绝
- 成交页若满 500 条，视为没读完，拒绝

任何一项失败，订单保持不允许。`--config` 只核对配置文件内部一致性（例如示例文件必须仍是 `DRY_RUN=true`、dry profile 为 true、live profile 为 false、本金 100、名义额与股数带在范围内），不等于链上对账通过。

## 通过之后

由**已经在运行的进程**改用这份配置：把 `production-live-100u.env` 的键导入该进程的环境并重启它；不要另写启动脚本，也不要再创建 `.env` 之外的配置指针。允许名单仍然是空的，所以不会因此启用策略。预检通过只说明余额和持仓对得上。

::: danger
`sourcing` 这份文件即等于授权实盘。先备份（`blitzkrieg backup`）、确认 `blitzkrieg status` 的栈健康、并完成 72 小时 GO，再考虑这一步。
:::
