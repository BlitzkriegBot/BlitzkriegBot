---
title: 升级（官方路径）
description: 用 scripts/upgrade.sh 或 blitzkrieg upgrade 完成一次可验证、可回滚的生产升级：前置条件、step 0–7、环境变量、发布内容、回滚与故障排查。
outline: [2, 3]
---

# 升级（官方路径）

> **这页解决什么**：把「换一个新版本」变成一条有构建、有门禁、有身份校验、有回滚点的固定流程。
> **适合谁**：用源码 checkout 直接跑生产的 macOS 用户，以及需要判断一次升级到底改了什么的人。
> **读完你能做什么**：先跑 `--check` 验证，再执行真升级；知道失败时栈会怎样、回滚点在哪、哪些东西升级脚本不会碰。

::: tip 一句话
`sh scripts/upgrade.sh --check` 只做「构建 + 门禁 + 暂存」，不动线上栈；`sh scripts/upgrade.sh` 才会停机、换装、起栈并校验身份。升级不备份 `data/`，也不改写 `.env`。
:::

## 适用场景

- 生产就是一份源码 checkout：内核、启动器、策略 cdylib 和面板都从这份目录运行。
- 从 GitHub mirror 或本地 Gitea 的 `main` 升级到更新的提交，并希望失败时自动回到上一代。
- 需要停机窗口（默认只有几秒到几十秒），但要求「绝不把红色构建装上线」。

不适用：预编译发行包（`tar.gz`）用户。那条路径是换包，不是本页的源码构建流程。

## 前置条件

脚本没有专门的预检步骤；缺什么会在对应步骤失败。升级前自行确认：

| 条件 | 为什么需要 | 自查 |
|---|---|---|
| 仓库根目录是一份 git checkout | 第 0 步 fetch、第 1 步创建 worktree、增量计划都依赖 git | `git rev-parse --git-dir` |
| Rust stable 工具链 + `cargo` | 第 2 步 release 构建；第 3a 步跑内核 lib 测试 | `cargo --version` |
| Node.js 22 + `npm` | 第 2 步构建 Vue 面板；第 3b 步的 `check:all` 依赖 `--experimental-strip-types`（CI 用 Node 22） | `node --version` |
| `git`、`shasum`、`curl` | fetch、`SHA256SUMS`、起栈后的面板探针 | `command -v git shasum curl` |
| 能访问升级远端 | 第 0 步 `git fetch`；私有 Gitea 需要 credential helper | `git ls-remote <url>` |
| 能访问 npm registry / crates.io，或已有缓存 | 第 2 步 `npm ci`、`cargo build --locked` 在冷缓存时需要网络 | 首次升级前先跑一次 `--check` |
| 足够磁盘 | worktree 的 `target/` 构建缓存、本次 stage、以及最多 3 份回滚集（脚本注释按每份约 15 MB 估算） | `df -h .` |

::: warning macOS 与工具语义
脚本按 macOS 的日常工具写成（`shasum -a 256`、`curl -4`、`nohup`、BSD `sed` 语义、`date -u`）。它是本项目的生产升级路径，Linux 不在本页承诺范围内；即使代码可在 Linux 构建，升级脚本也没有在 Linux 上验证。
:::

`--check` 首次运行会顺带完成一次完整构建，耗时和真升级的构建阶段相同，不是「几秒钟的版本检查」。

## 快速开始

```sh
cd <生产 checkout>

# 1. 预检：构建 + 门禁 + 暂存 + 漂移报告，线上栈保持运行
sh scripts/upgrade.sh --check

# 2. 真升级：停机 → 换装 → 起栈 → 身份校验
sh scripts/upgrade.sh
```

装过 shim（`bash scripts/install-blitzkrieg-shim.sh`）后可以用动词形式，效果完全相同：

```sh
blitzkrieg upgrade --check
blitzkrieg upgrade
```

shim 只在安装时把 `upgrade` 转发给 `scripts/upgrade.sh`；未安装 shim 时 Rust CLI 本身没有这个子命令，会报 `unknown subcommand 'upgrade'`，此时直接用 `sh scripts/upgrade.sh`。

| 旗标 | 作用 |
|---|---|
| `--check` | 只跑 step 0–4：fetch、worktree、构建、门禁、暂存，然后退出；不停栈、不安装、不启动 |
| `--full` | 把 Rust 策略 cdylib 和 Lua 策略包也纳入升级范围（默认只升级核心/面板/脚本桶） |
| `--clean` | 无论 diff 如何都重建核心、面板和升级脚本（`--full --clean` 时还包括 Rust 策略与 Lua 包），并对面板执行 `npm ci`；用于怀疑缓存损坏或依赖漂移 |
| `--rebuild-webui` / `--force-webui` | 强制清空 `ui/webapp/webui/dist` 并执行 `npm run build` 重新打包前端资产（即使本次 diff 未触及前端） |
| `--unit-gate` | step 3a 额外运行 5 个核心模块的 `blitzkrieg-core` 单元测试（关闭 `--release` fat-LTO 与 debuginfo） |
| `--full-gate` | step 3a 跑全量 `blitzkrieg-core --lib` 单元测试（关闭 `--release` fat-LTO 与 debuginfo；默认走 `smoke` 二进制冒烟门禁） |
| `--skip-gate` | 跳过 step 3a Rust 本地门禁（等价于 `BLITZKRIEG_UPGRADE_GATE_MODE=skip`） |
| `--full-workspace` | step 2 跑全量 `cargo build --release --workspace --locked`（默认只构建 `blitzkrieg-launcher`、`blitzkrieg-ui-panel`、`polymarket-extension` 三个线上核心 crate） |
| `--low-mem` / `--no-low-mem` | 强制开启或关闭低内存构建（关闭 fat-LTO、`codegen-units=16`、单并发 `-j1` 并限制 `NODE_OPTIONS` 堆上限；默认 `auto` 在总内存 ≤ 4 GB 主机上自动开启） |
| `-h` / `--help` | 打印用法 |

脚本也接受裸词 `full` / `clean`，与带横线形式等价。未知参数直接以退出码 2 拒绝。

## 一次升级经历什么（step 0–7）

| 步骤 | 动作 | 为什么 |
|---|---|---|
| 0 | fetch 升级远端，解析 `upgrade/<SOURCE_REF>`，取至少 12 位的短 SHA | 远端用 URL 而不是本地 remote 名，主 checkout 和构建 worktree 不会各自记着不同的远端 |
| 1 | 确保 `target/bk-main-build` 存在并 detached 到该提交，然后 `reset --hard` + `clean -fd` | 分支引用和主 checkout 不动；清掉上次构建遗留的未跟踪文件，避免版本戳被记成 `dirty` |
| 1b | 用 `data/update/deployed-sha` 做 diff，决定要构建哪些桶 | 没变化的桶跳过编译；基线不可达时 fail-closed，全量构建 |
| 2 | release 构建工作区、参考策略 cdylib、面板 bundle | 一次发布要同时换掉二进制、策略代码和前端产物，缺一个都会「构建成功但行为还是旧的」 |
| 3 | 本地门禁：3a 默认构建产物二进制冒烟校验（可选 `--unit-gate` / `--full-gate` 跑内核 lib 测试）+ 3b 面板 `check:all` | 红色构建不进入停机阶段；默认零额外 Rust 编译避免低配 VPS 上 fat-LTO 耗时过长 |
| 4 | 把本次发布暂存到 `target/upgrade-stage-<ts>`，打印漂移报告 | 在停机前就能看到「这次到底会改哪些文件」 |
| 5 | `blitzkrieg stop`，最多等 30 秒让旧内核退出 | 不在运行中的栈上换文件；旧内核不退就拒绝换装 |
| 6 | 安装到主 checkout，旧文件先放进 `target/rollback-<ts>`，再逐字节校验 | 上一代就是回滚保险；`cp` 写坏/磁盘写满必须在这里被发现 |
| 7 | `nohup blitzkrieg run`，在截止时间内用 `.core-lock` 验证身份；失败则回滚并重新起旧版 | 证明「换装生效了」，而不只是「有个内核活着」 |

### step 0–1：取源与构建 worktree

- 远端被登记为主 checkout 里名为 `upgrade` 的 remote；每次升级都会 `set-url`，所以切换 GitHub / Gitea 不需要手改 `git remote`。
- `SOURCE_REF` 默认 `main`，脚本解析的是 `upgrade/<SOURCE_REF>`，所以它必须是远端**分支名**（`main`、`release/0.4`，或 `main~1` 这类基于分支的 revision）；裸 commit SHA 和 tag 都无法按这个名字解析。
- `target/bk-main-build` 是生产构建的唯一来源。缺失、损坏、或只是主 checkout 里的普通目录时，脚本会重建它（下一次是冷构建）；如果该路径是**另一个仓库**的 checkout，脚本直接拒绝，绝不从陌生树编译发布。
- 重建 worktree 只会丢掉 `target/` 和 `node_modules` 缓存，不会失败部署。

### step 2–3：构建与门禁

- Rust：默认只构建线上核心三件套（`cargo build --release --locked -p blitzkrieg-launcher -p blitzkrieg-ui-panel -p polymarket-extension`），传入 `--full-workspace` 时构建全量 `--workspace`；并显式传入干净提交的 `BLITZKRIEG_GIT_SHA` / `BLITZKRIEG_GIT_DIRTY=0` / `BLITZKRIEG_BUILD_DATE`，确保二进制版本戳可被第 7 步匹配。
- 策略：`--full` 时构建 `user_layer/parity_strategy` 以及 `user_layer/strategies/*` 下存在的 crate；默认 scope 不构建策略桶。
- 面板：需要时先判断 `node_modules` 是否落后于 `package-lock.json`，落后（或 `--clean`）才 `npm ci`，然后 `npm run build`；传入 `--rebuild-webui` / `--force-webui` 时先清空 `dist` 再强制构建。
- 门禁：有 Rust 变更时，第 3a 步默认执行 `smoke` 二进制冒烟校验（<1 秒，零额外编译：验证新构建的 `blitzkrieg` 与 `blitzkrieg-core` 的 `--version` 均正常退出、含目标 `g<短SHA>`、无 `dirty` 且版本一致），避免在低配 VPS 上因 `cargo test --release` 触发 `[profile.release]` 的 `lto = "fat"` + `codegen-units = 1` 导致测试二进制编译耗时近 1 小时；如需在本机补跑内核单测，传 `--unit-gate`（5 个核心模块合并单次调用）或 `--full-gate`（全量 `--lib`），两者均走非 release 且关闭 debuginfo 的配置。有面板变更时第 3b 步跑 `npm run check:all`。任何一项红，脚本报 `nothing was stopped or shipped` 并退出。

### step 4：暂存与漂移报告

暂存目录是 `target/upgrade-stage-<YYYYMMDDTHHMMSS>`，内含 `bin/`、`dylibs/`、`dist/`（以及本次需要的 Lua 包、升级脚本），并生成 `SHA256SUMS`。漂移报告逐项标记：

- `+` 新增，`~` 内容变化，`=` 与线上一致；
- 策略 cdylib 变化会注明「内核此前一直在跑上一版构建」；
- 若暂存了旧式配置，会按迁移状态标注「保留运行副本」或「legacy 已退役、不重装」。

### step 5–7：停机、换装、身份校验

- 只有核心、面板、Rust/Lua 策略需要更新时才停栈；纯升级脚本的发布跳过停机。
- 停机等待读 `data/trades/.core-lock` 里的 pid；30 秒后仍存活就报错退出，不换装。
- 安装逐文件替换，被替换的版本先复制进 `target/rollback-<ts>`；随后 `ua_verify` 用 sha256/`cmp` 校验落盘内容。
- 起栈后：若本次构建了核心，`.core-lock` 的 `version` 必须包含 `g<本次短 SHA>`；只更新面板或策略时，改为校验 pid 存活且版本串存在。
- 面板探针按 `BLITZKRIEG_PANEL_ARGS_ADDR` > `.env` 的 `BLITZKRIEG_PANEL_ADDR` > `127.0.0.1:51888` 的优先级访问 `/panel/`；`200/302/401` 视为通过。探针失败只打印提示，不触发回滚。
- 探针重试次数与单次超时可用 `BLITZKRIEG_PANEL_PROBE_TRIES`（默认 5）和 `BLITZKRIEG_PANEL_PROBE_TIMEOUT`（默认 3 秒）调整。
- 身份超时（默认 120 秒）会：停栈 → 恢复上一代文件 → 轮转运行日志 → 重新起旧版，并报告恢复后的版本。

## 环境变量

| 变量 | 默认值 | 作用 |
|---|---|---|
| `BLITZKRIEG_UPGRADE_REMOTE_URL` | `https://github.com/BlitzkriegBot/BlitzkriegBot.git` | 升级拉取的远端 URL |
| `BLITZKRIEG_UPGRADE_SOURCE` | `main` | 远端上的分支名（脚本解析 `upgrade/<ref>`） |
| `BLITZKRIEG_UPGRADE_DEADLINE` | `120` | 第 7 步等待新内核身份的秒数 |
| `BLITZKRIEG_UPGRADE_REBUILD_WEBUI` | `0` | 设为 `1` 等价于 `--rebuild-webui`（强制清空并重建前端 `dist`） |
| `BLITZKRIEG_UPGRADE_GATE_MODE` | `smoke` | 第 3a 步门禁模式：`smoke`（默认，兼容别名 `fast`，秒级二进制冒烟校验）/ `unit`（等价 `--unit-gate`）/ `full`（等价 `--full-gate`）/ `skip`（等价 `--skip-gate`） |
| `BLITZKRIEG_UPGRADE_FULL_WORKSPACE` | `0` | 设为 `1` 等价于 `--full-workspace` |
| `BLITZKRIEG_UPGRADE_LOW_MEM` | `auto` | `auto`（默认，总内存 ≤ 4 GB 自动降级构建防 OOM/卡死）/ `1`（强制开启，等价 `--low-mem`）/ `0`（强制关闭，保持 fat-LTO，等价 `--no-low-mem`） |
| `BLITZKRIEG_UPGRADE_AUTO_ENV` | `1` | 设为 `1`（默认）时，若 WebUI 构建检测到 Node.js 低于 22.6，自动通过 nvm / NodeSource / Homebrew 升级至 Node 22 LTS；设为 `0` 关闭自动升级环境 |

`.env` 的读取规则（只针对前两个键）：

- 脚本只从 `.env` 提取 `BLITZKRIEG_UPGRADE_REMOTE_URL` 和 `BLITZKRIEG_UPGRADE_SOURCE` 两行，不导入任何凭证或其他配置。
- 这两个键在 `.env` 中存在且非空时，**覆盖**进程环境里的同名值；不存在时用环境变量或默认值。
- `BLITZKRIEG_UPGRADE_DEADLINE` 只从进程环境读取（`.env` 不参与）。
- 升级脚本从不写 `.env`。

本地 Gitea 与 GitHub mirror 的取舍：

| 远端 | 适合 | 注意 |
|---|---|---|
| GitHub mirror（默认） | 跟随正式发布线 | 需要能访问 GitHub；镜像可能落后于开发中的本地 main |
| 本地 Gitea 克隆 | 开发期让生产升级到比镜像更靠前的本地 main | 需要 git credential helper 能认证；确认你就是要部署未发布提交 |

切换示例：

```sh
BLITZKRIEG_UPGRADE_REMOTE_URL=https://<gitea-host>/<owner>/<repo>.git \
BLITZKRIEG_UPGRADE_SOURCE=main \
sh scripts/upgrade.sh --check
```

## 一次发布携带什么

| 内容 | 落点 | 说明 |
|---|---|---|
| 4 个二进制 | `target/release/` | 仅当计划判定核心桶需要更新：`blitzkrieg`、`blitzkrieg-core`、`libpolymarket_extension.dylib`、`ui_kit_panel` |
| 策略 cdylib | 各自 crate 的 `target/release/` | 仅 `--full` 且计划需要时：`user_layer/parity_strategy/target/release/*.dylib`，以及 `user_layer/strategies/*/target/release/*.dylib` |
| 面板 bundle | `ui/webapp/webui/dist` | 仅当计划判定面板需要更新；启动器从运行中的 checkout 提供这份前端产物 |
| Lua 策略包 | `user_layer/strategies_lua/<包名>` | 仅 `--full` 且计划需要时；逐包覆盖，不删除你自己创建的包 |
| 升级脚本 | `scripts/upgrade.sh`、`scripts/lib/upgrade-*.sh` | 只有内容变化时才随发布更新，保证下一次升级用上新脚本 |
| `user_layer/configs/*.toml` | 不随本次发布安装 | `.env` 是唯一配置源；正常升级不触碰该目录 |

配置的迁移感知规则只对「旧式发布仍暂存了 `configs/`」的情况生效：

- 未迁移的部署：正在使用的 toml 属于操作员状态，运行副本保留，绝不被出厂值覆盖。
- 已迁移的部署：legacy toml 是残留，永不重新安装（否则会触发内核的写入闸门）。
- 其他情况：正常替换，旧文件进回滚目录。

`.env` 不会被升级脚本改写。`data/` 也不在发布内容里；升级只写 `data/update/deployed-sha`（以及 `--full` 时的 `deployed-strategies-sha`）作为下一次增量计划的基线。

## 回滚

**自动回滚**只发生在第 7 步身份超时：停掉新栈、恢复上一代、重新起栈，并把失败那代的运行日志保留在 `/tmp/blitzkrieg-run.log.1`（当前日志轮转到 `.1`，只保留一代）。

**回滚点**：

- 每次真升级创建 `target/rollback-<YYYYMMDDTHHMMSS>`；
- 被替换的二进制、cdylib、面板 bundle、Lua 包、升级脚本和配置都在里面；
- `target/.last-rollback` 记录最近一次的路径；
- 只保留最新的三份，更老的会被自动清理。

**手工回滚**（脚本没有单独的回滚子命令）：

1. 先停栈：

   ```sh
   blitzkrieg stop
   ```

2. 如果远端上保留着上一版的**分支**，可以让同一套门禁和校验再走一遍：

   ```sh
   BLITZKRIEG_UPGRADE_SOURCE=<远端仍存在的分支名> sh scripts/upgrade.sh
   ```

   脚本解析的是 `upgrade/<ref>`，所以这里只能填分支名，不能填 commit SHA 或 tag；精确到某个提交的回退要走下一步的文件恢复。

3. 如果要恢复**精确字节**，从回滚目录复制：

   ```sh
   ls -1dt target/rollback-*
   cat target/.last-rollback

   cp -a target/rollback-<ts>/bin/. target/release/
   rm -rf ui/webapp/webui/dist
   cp -a target/rollback-<ts>/dist ui/webapp/webui/dist
   ```

   cdylib 在回滚目录里按文件名平铺保存，需要放回原来的 crate 的 `target/release/`；`added.list` 列出本次新增、回滚时应删除的文件；`lua_strategies/`、`scripts/`、`configs/` 同理按目录恢复。

回滚不涉及 `data/` 和 `.env`：它们本来就不在升级的写入范围。

## `--check` 的确切语义

`--check` = step 0–4，然后退出：

- **会做**：fetch 远端；创建/复用 `target/bk-main-build`；按计划编译、跑门禁；在 `target/upgrade-stage-<ts>` 暂存并打印漂移报告。
- **不会做**：停栈、安装、起栈、写 `data/update/deployed-sha`。
- 如果计划判定所有桶都已是最新，直接打印 `already up to date`，不构建也不暂存。
- 副作用仅限 `target/`、构建 worktree，以及主 checkout 的 git remote/fetch 元数据；线上进程不受影响。

因此它既是「升级预演」，也是「这台机器现在能不能构建出绿色发布」的答案。

## 故障排查

| 现象 | 原因 | 处理 |
|---|---|---|
| step 2 构建卡死无进度或 OOM（exit 137） | 低配 VPS 上 `lto="fat"` + `codegen-units=1` 链接内存峰值达 3–6 GB | 使用 `--low-mem`（≤ 4 GB 主机默认自动启用）并确保 2 GB 以下 VPS 挂载 4 GB Swap；或直接换用 GitHub Releases 预编译包 |
| step 2 构建失败 | 工具链缺失、依赖下载失败、缓存损坏 | 在 `target/bk-main-build` 里重跑同一条 cargo/npm 命令看完整错误；网络问题先解决 registry；怀疑缓存用 `--clean` |
| step 3a 内核测试失败 | 代码本身红，或构建环境不一致 | 脚本不会停栈；在 worktree 里跑 `cargo test -p blitzkrieg-core --lib` 复现并修复，修复前不要升级 |
| step 3b 面板门禁失败 | `check:all` 中某条前端检查红，常见于 Node 版本过低 | 用 Node 22 重跑 `npm run check:all`；通过前不会换装 |
| step 7 身份超时 | 新二进制没起来、版本戳不匹配、启动即崩溃 | 已自动回滚；看 `/tmp/blitzkrieg-run.log` 和 `.1`，确认端口/套接字冲突与启动错误，再决定是否重试 |
| 提示 worktree 不存在/损坏 | `target/` 被清理或被 `worktree prune` | 脚本会自动重建；接受一次冷构建即可，不需要手工修 |
| 提示 worktree 是别的仓库 | 该路径被另一个 checkout 占用 | 脚本拒绝从陌生树构建；把该目录移走或改名后重跑 |
| `blitzkrieg version` 显示 `dirty` | 该二进制不是本次升级产出的：手工构建时工作树有已跟踪改动 | 升级构建总是显式盖 `dirty=0` 并先 `reset --hard`/`clean -fd`；重跑升级，或检查是否有手工 cargo 构建覆盖了 `target/release` |
| 旧内核 30 秒未退出 | 栈卡住、pid 被复用、存在重复内核 | 脚本拒绝换装；`blitzkrieg stop`，用 `.core-lock` 里的 pid 和 `pgrep -f blitzkrieg-core` 核对后清理，再重跑 |
| 安装后报 `did not land intact` | 磁盘写满、权限、文件被并发改写 | 此时栈已停且**不会自动回滚**；先修磁盘/权限，再用同一命令重跑，或按上一节从 `target/rollback-<ts>` 手工恢复后起栈 |
| 面板探针非 200/302/401 | 监听地址与探针地址不一致，或网关没起来 | 只告警不回滚；确认 `.env` 的 `BLITZKRIEG_PANEL_ADDR`（脚本读的是 `BLITZKRIEG_PANEL_ARGS_ADDR`，不是命令行 `--addr`），用 `lsof -nP -iTCP -sTCP:LISTEN \| grep blitzkrieg` 看真实端口 |
| 第 0 步 fetch 失败 | URL 错、私有仓库认证失败 | 检查 `BLITZKRIEG_UPGRADE_REMOTE_URL` 与 git credential helper；先 `git ls-remote <url>` 验证 |

## 安全提示

- **升级不做 `data/` 备份**。旧的轻量备份已于 2026-10-07 移除（`data/` 体量过大，且升级本身不写 `data/`）。需要数据保险时用 `blitzkrieg backup`（全量）或 `blitzkrieg backup --light`，并确认 `blitzkrieg backup --status` 正常。
- **不要删除 `target/bk-main-build`**。它是生产构建的缓存；删掉的代价是下一次冷构建，而不是部署失败，但没有任何理由在升级前主动删它。
- `target/upgrade-stage-*` 不会被脚本自动清理（只清理旧回滚集）。`--check` 跑多了会占磁盘，可自行删除旧 stage 目录。
- **升级期间不要手工改 `target/release`**。step 5–7 正在替换并逐字节校验这些文件，手改会被覆盖，或让校验失败并留下停机的栈。
- **不要同时跑两个升级**。脚本没有全局锁，两个进程会争同一个 worktree、stage 和 `target/release`。
- `.env` 与凭证不在升级范围内：脚本只从 `.env` 读两个升级键，不读取也不写入任何凭证值。

## 相关

- 日常运行、数据目录与门禁：[运行与升级](/operations)
- 第一次从源码构建：[快速开始](/getting-started)
- 版本号规则：[版本管理体系](/VERSIONING)
- 历史配置迁移存档：[配置迁移](/ENV_MIGRATION)
- 本版变化：[更新日志](/changelog) 与 [0.4.3 发布说明](/release-notes-v0.4.3)
