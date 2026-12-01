---
title: 异步落盘与崩溃窗口
description: 订单和持仓后台写入的语义、告警与崩溃恢复。
outline: [2, 3]
---

# 订单/持仓异步落盘与崩溃窗口

## 接线（生产）
- `ipc/server/session.rs`：启动时先 `restore_orders` / `restore_positions` 完成崩溃恢复，**之后**才 `core.enable_async_persistence()`。所以恢复读到的一定是上一进程已落盘的状态，不会和后台写线程竞争。
- 启用后，`persist_order`（订单 JSONL 追加）、`persist_positions`（持仓 JSONL 原子重写 + fsync + StoreApi/SQLite）、near-miss 记录、账户审计 IO 都交给 `bk-persist-writer` 线程，交易锁内只做入队。
- 未启用（CLI 一次性命令、回测、单测）时走锁内同步写。这是有意的：这些场景没有热路径，回测要求字节级确定性。

## 语义
- 队列有界（4096）。满或断开时**回退为同步写**，绝不丢弃。
- 连续的持仓快照合并为最后一个：持仓文件本来就是全量快照，中间态无需落盘。
- 订单追加逐条保留，不合并。
- 存储连续失败（≥2 次）时照常发出 `persist_positions_failed_repeatedly` 风险告警。后台模式下，告警在下一次持仓落盘调用时发出。

## 崩溃窗口
- 内存状态领先磁盘的时间 = 入队到写线程完成 fsync，通常为毫秒级。
- **正常关停**（SIGTERM/SIGINT/shutdown）：退出前 `flush_persistence()` + `flush_near_misses()` 屏障，窗口为 0。
- **账户重置**：读取/截断磁盘日志前先 `flush_persistence()`，窗口为 0。
- **进程崩溃 / SIGKILL / 断电**：窗口内最后一次（或几次）变化可能未落盘。恢复方式：
  1. 启动时从订单/持仓日志恢复到最后一个已落盘快照。
  2. live 模式下，启动后的 venue 对账（未结订单快照 + 成交回放 + 余额）把遗漏的成交、撤单和持仓补回。DRY_RUN 无外部真相源，窗口内的模拟成交可能丢失，影响仅限模拟账本。
- 账本记账（RiskGate / ledger）语义不变：异步化只改变**何时**写盘，不改变写什么、按什么顺序写。
