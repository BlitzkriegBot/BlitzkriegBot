---
title: 快速开始
description: 在本机以 dry 模拟模式启动 BlitzkriegBot，打开面板并看懂下一步该读哪一章。
outline: [2, 3]
---

# 快速开始

> **这页解决什么**：把 BlitzkriegBot 在本机跑起来，打开控制面板。
> **适合谁**：第一次接触本项目的使用者与开发者。
> **读完你能做什么**：以默认的 dry（模拟）模式启动，在浏览器里登录面板，并知道下一章该读什么。

::: warning 安全默认
出厂默认是 **dry 模拟**。唯一会碰到真钱的开关是 `DRY_RUN=false` 或 `--mode live`，必须由你本人明确授权。本文只演示模拟启动，不会指导你打开实盘。
:::

## 文档怎么读

本站按七个章节组织，建议按这个顺序：

1. [快速开始](/getting-started)（本页）→ [术语表](/glossary)
2. [架构与运行模型](/architecture) → [多账户与隔离](/accounts)
3. 策略：[late_favorite](/late-favorite)、[智能交易](/smart-trading)、[跨所套利](/arbitrage)
4. [账本与风控](/risk-and-ledger)
5. [运行与升级](/operations)、[延迟与带宽](/latency-and-bandwidth)
6. [面板与 API](/panel-and-api)
7. [更新日志](/changelog)

约定：提示块使用 VitePress 的 `tip` / `warning` / `info` / `danger`；第一次出现的术语尽量链到[术语表](/glossary)；研究报告、RFC 和验收矩阵在[附录](/FEATURES)之外单独收进侧栏「附录」，不进入主线。

## 1. 路线 A：预编译发行包

到项目 Releases 下载对应平台（Linux x86_64 / macOS aarch64）的 `tar.gz`，解压后：

```bash
cd <解压目录>
cp .env.example .env
# 编辑 .env，设置面板登录用户名和密码（没有出厂默认凭证）
bin/blitzkrieg run
```

浏览器打开 [http://127.0.0.1:51888/panel](http://127.0.0.1:51888/panel)，用 `.env` 里的面板凭证登录。先确认运行模式是 **dry**，再在面板里配置账户与风控。策略安装后默认关闭，不会自动跑。

预编译包不需要安装 Node.js。

## 2. 路线 B：从源码构建

需要：Rust 工具链（建议 rustc 1.80+）、Node.js（建议 20+，只为构建面板）。

```bash
git clone https://github.com/BlitzkriegBot/BlitzkriegBot.git
cd BlitzkriegBot
cargo build --release --workspace --locked
(cd ui/webapp/webui && npm ci && npm run build)   # 必需：Vue 面板产物 dist 不入库
# 可选：bash scripts/install-blitzkrieg-shim.sh
blitzkrieg run
# 若未安装 shim，使用：./target/release/blitzkrieg run
```

::: tip 为什么必须构建面板
`ui/webapp/webui/dist/` 不进入版本库。跳过 `npm run build` 时，`/panel` 会退化为内置 HTML 面板，过程不报错，但不是完整 Vue 界面。
:::

把 `.env.example` 复制为 `.env` 后再启动。不要在不了解含义的情况下把 `DRY_RUN` 改成 `false`。

## 3. 登录之后先做什么

1. 在总览页确认模式是 dry，版本是当前构建。
2. 在设置里创建或选择账户，绑定场地（venue），核对风控限额。
3. 在策略页按「账户 × 策略」启用，而不是以为「安装了就在跑」。
4. 到行情页确认盘口和倒计时在更新。

更细的面板说明见 [面板与 API](/panel-and-api)。

## 4. 后台运行与 VPS 7×24 托管

- **本地/终端轻量后台**：使用 `blitzkrieg start --mode dry` 脱离终端运行，日志默认写入 `data/logs/blitzkrieg.log`（超过 10 MB 自动轮转），配合 `blitzkrieg status`、`blitzkrieg logs -f`、`blitzkrieg restart`、`blitzkrieg stop` 管理。
- **VPS 一键系统服务**：执行 `blitzkrieg service install --mode dry --replace` 自动生成并启用系统服务（Linux 写入 `/etc/systemd/system/blitzkrieg.service` 或 `~/.config/systemd/user/blitzkrieg.service`，macOS 写入 `~/Library/LaunchAgents/com.blitzkrieg.bot.plist`），内置 `After=network-online.target`、`KillMode=control-group`、`TimeoutStopSec=15` 与 `LimitNOFILE=65535`。
- **`--replace` 的作用**：启动或装机前若检测到机器上仍有旧内核占着 IPC socket，默认会直接报错；传入 `--replace` 会先优雅收掉旧进程组再拉起新内核，避免 WebUI 出现“内核由其他进程启动，本网关只接管读取”的只读状态。
- **代理与环境变量**：后台守护与系统服务均自动读取工作目录下的 `.env`，不会继承交互式 shell 里临时 `export` 的变量；如需代理，请将 `HTTP_PROXY` / `HTTPS_PROXY` 写入 `.env`。

## 5. Windows（仅 WSL2）

本项目不提供原生 Windows 运行时，依赖 Unix 域套接字。请在 WSL2 的 Linux 文件系统里构建（不要放在 `/mnt/c/...`）。Windows 浏览器可直接打开 `http://127.0.0.1:51888/panel`。注意：最后一个 WSL 进程退出后，大约 8 秒会杀掉仍在 WSL 里跑的机器人，长跑时请保持发行版会话或改用任务计划拉起。

## 出问题怎么办

- 编译失败：先看 [已知缺口](/KNOWN_ISSUES) 是否已有记录。
- 面板打不开：确认进程仍在跑，地址是 `127.0.0.1:51888/panel`，且 `.env` 里已经设置了面板用户名和密码。
- `/panel` 界面明显不是完整 Vue 面板：补做 `ui/webapp/webui` 的 `npm ci && npm run build`。
- 启动后看不到行情：先确认账户已绑定场地，再看 [运行与升级](/operations)。

## 下一步

- 看懂页面上的数字：[术语表](/glossary)
- 理解内核如何分层：[架构与运行模型](/architecture)
- 准备启用第一套策略：[late_favorite](/late-favorite)
