---
title: 72 小时 dry-run 清单
description: 第一次启用或大改参数后的模拟观察清单。
outline: [2, 3]
---

# 72 小时 dry-run 清单

> **这页解决什么**：在不动实盘的前提下，用预检、观察和打分证明一套参数值得继续跑。
> **适合谁**：第一次启用策略，或刚改过风控 / 轮次参数的人。
> **读完你能做什么**：跑通 `soak-72h-check.mjs` 的预检与打分，并知道每项判定读的是哪个文件、哪个键。

预检不启动内核，也不改 `DRY_RUN`。

```bash
node scripts/soak-72h-check.mjs --self-test
node scripts/soak-72h-check.mjs --preflight
```

`--self-test` 先证明判定器本身能变红；`--preflight` 只读配置与成交日志。

预检读取的是 `user_layer/configs/production-72h.env`（以及对照 `.env.example`），通过表示：

- 两份文件里 `DRY_RUN=true`；
- `BK_CONFIG` **不存在**——TOML 层已随 issue #967 退役，残留这个键会被判失败；
- 盘口新鲜度 `BK_MAX_ORDERBOOK_STALE_MS=3500`（不能是 0）；
- `BK_RISK_*` 五项系统限额与出厂值完全一致：单笔亏损上限 `0.50`、日回撤上限 `5`、单仓上限 `5`、连亏次数 `4`、冷却 `30` 分钟；
- 未验证到期策略写成 `BK_UNVERIFIED_EXPIRY_POLICY=receivable`（`cash` 已删除，写了会拒绝启动）；若设置了 `BK_RECEIVABLE_MAX_AGE_MS`，必须是非负数；
- 日亏相对帽 `BK_MAX_DAILY_LOSS_PCT` 在 (0, 10] 区间内；
- 单笔名义额比例 `BK_MAX_ORDER_NOTIONAL_PCT` 大于 0；
- `production-72h.allowlist` 里的名字都出现在 `docs/reports/cost-adjusted-edge-72h.json` 的 `allow` 里，且报告里判 GO 的策略没有漏登记。

当前 `allow` 与 allowlist 都是空的。要跑这套配置：前台运行时先 `set -a && source user_layer/configs/production-72h.env && set +a` 再启动；用系统服务托管时，把需要的键合并进工作目录 `.env`（systemd / launchd 不会继承交互式 shell 的 export）。`--no-strategy-state` 是内核 flag，统一启动器不直接解析；托管运行要把它放进 `UIKIT_CORE_EXTRA_ARGS`，避免旧的 `data/strategy-state.json` 把策略重新打开。

机器上已经在跑的进程不用另起启动脚本。预检只读配置和成交日志。

## 跑完再打分

```bash
node scripts/soak-72h-check.mjs --trades path/to/trades.jsonl
```

`--trades` 现在必须显式给：成交账本已迁到 SQLite v4，脚本不会再去静默读取已过时的 `data/trades/trades.jsonl`。

GO 需要同时满足：

- 平仓至少 30 笔（空日志是失败，不是通过）
- 利润因子 ≥ 1.1（用日志里的净盈亏，费用应已含在净额里）
- 最大回撤 ≤ $5（与 `BK_RISK_MAX_DAILY_DRAWDOWN_USD` 相同）

预检通过 + 没有成交日志 = 配置合格、盈利未证明。见 issue #868。

## 观察期怎么跑

预检只是闸门，72 小时本身靠采样与健康检查：

```bash
scripts/soak-resident.sh start     # 拉起采样器与零 token 健康循环
scripts/soak-resident.sh status
scripts/soak-health.sh --quiet     # 0 健康 / 1 异常 / 2 不在仓库根
```

采样写入 `data/soak/soak.jsonl` 与 `soak.log`；异常会落到 `data/soak/HEALTH_ALERT`。命令细节见[常用命令与脚本](/cli-reference)。

100 USDC 的实盘是另一份文件，不改变这里的 `DRY_RUN=true`。见 [100 USDC 实盘配置](/live-100u)。策略要先通过上面的 GO，才能写进那份允许名单。
