# RFC-1300: 平台化双层租户模型、StoreApi 收口边界与 SaaS 最小扩展 Hook 契约

- Status: Implemented（Phase 1 ~ Phase 5 全部完成并按独立 PR 交付）
- Base: `gitea/main` (`a13803e1` → `67e52917+`)
- Scope: `core/bk_contract`（零 I/O 叶子契约）、`core/blitzkrieg_core/src/db`、`core/blitzkrieg_core/src/store`、`core/blitzkrieg_launcher`
- Related: `RFC-645-strategy-identity.md`, `RFC-661-venue-identity.md`, `RFC-1276-event-envelope.md`, `RFC-1278-storeapi-v2-contract.md`

## 1. 背景与现状证据

基于 `gitea/main`（`a13803e1`）审计：

- Workspace 共 `23` 成员、`40` 条内部依赖边、`155` 个直接外部依赖、`880` 个受控源码文件；`dep-direction-check` / `contract-tree-check` / `hft-hotpath-lint` / `interfaces-methods-check`（`137` 个 RPC 方法）全绿。
- `core/bk_contract` 为零内部依赖、零 I/O 叶子契约 crate；`core/blitzkrieg_launcher` 是唯一组合根。
- 多租户缺口：`core/`、`user_layer/`、`extensions/` 中 `tenant_id` / `TenantId` 出现次数为 `0`，仅存在 `AccountId`（`account_id`）。
- SQL 现状：`PRAGMA foreign_keys = ON` 已在每条连接建立时开启（`core/blitzkrieg_core/src/db/mod.rs:289`，单测见第 `505`、`534` 行）；`journal_mode=WAL` 与 `synchronous=NORMAL` 已启用。但存在两项明确债务：
  1. `scripts/store-layer-check.mjs` 仍有 `47` 处基线债务。
  2. `core/blitzkrieg_core/src/db/schema.rs`（`23` 处 `CREATE TABLE IF NOT EXISTS`）与 `core/blitzkrieg_core/src/db_import.rs`（`19` 处）存在重复 DDL 入口。
- SaaS Hook 缺口：`PlatformPlugin` / `SaasHook` / `ExtensionHook` 在仓库中出现次数为 `0`。

## 2. 不可动摇的红线

1. 无托管：不碰用户资金池，交易私钥与行情 API 分离，凭证继续按 `(account_id, venue)` 加密绑定与脱敏。
2. 风控不可绕过：任何租户/插件/策略/UI/API 均不能绕过统一风控门链（LossBreaker、三态、持仓/组合闸门、账户冻结、全局 kill）。
3. 热路径零退让：热路径保持 Rust 原生、零/少分配、无全局锁、无同步 SQL IO、无 Hook 回调。
4. 等效与安全默认 Fail-Closed：平台化不得改变策略、智能路由、风控、账本口径；未配置/异常租户或授权一律拒绝交易。
5. 小步可回滚：每 PR 一主题、feature flag 保护、CI 全绿。

## 3. 决策 1：`TenantId` + `AccountId` 双层模型与五条硬不变量

职责边界严格分离：

- `TenantId`：租户隔离、配额、订阅授权、审计查询、后台任务公平调度。
- `AccountId`：记账、风控、持仓与凭证唯一边界；**私钥/API 凭证永不提升为租户级共享密钥**，仍严格按 `(account_id, venue)` 绑定与解析。

必须同时满足的五条硬不变量：

1. **`"default"` 仅限本地单租户兜底**：仅当 SaaS Hook 禁用（开源本地模式）时允许回退到 `TenantId("default")`。**一旦 SaaS Hook 启用，空串、格式非法或未知 `tenant_id` 一律 fail-closed 返回 `E_UNAUTH_TENANT` / `E_TENANT_SCOPE_MISSING`，严禁静默回退到 `"default"`。**
2. **SQL 强制隔离**：保持 `core/blitzkrieg_core/src/db/mod.rs:289` 的每连接 `PRAGMA foreign_keys = ON` 契约不放松；同时在高吞吐业务表冗余存储 `tenant_id`，建立 `(tenant_id, account_id, ts_ms)` 复合索引，并要求所有查询显式带 `tenant_id` 作用域（零跨租户无界查询）。
3. **全链路内存作用域**：内存缓存、智能路由状态、影子引擎、通知防抖窗口、幂等键、结构化日志与指标标签均须携带 `tenant_id` 作用域。
4. **幂等键作用域**：统一钉死为 `(tenant_id, account_id, key)`（禁止裸 `key` 或仅 `(account_id, key)` 跨租户碰撞）。
5. **热路径零 Hook 回调**：`entitlement` 与配额只能在装配期或后台异步周期刷新时拉取，并解析为轻量只读句柄（`ArcSwap`/原子快照）注入 `TenantContext`；**热路径只读本地快照，永不回调 `SaasExtensionHook`**；快照缺失、过期或刷新失败一律 fail-closed。

### 3.1 `core/bk_contract/src/tenant.rs` 草案（零 I/O）

```rust
pub const DEFAULT_LOCAL_TENANT_ID: &str = "default";

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TenantId(String);

impl TenantId {
    /// Strict constructor: rejects empty, whitespace, or invalid identifier chars.
    pub fn parse(raw: &str) -> Result<Self, ContractError> {
        let s = raw.trim();
        if s.is_empty() || s.len() > 64 || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            return Err(ContractError::new(ContractErrorCode::TenantScopeMissing, "invalid tenant_id"));
        }
        Ok(Self(s.to_owned()))
    }
    pub fn as_str(&self) -> &str { &self.0 }
}

/// Typed capability flags resolved at assembly / async refresh time.
/// Hot path checks bitflags/booleans directly — zero string lookup.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TenantFeatures {
    pub live_trading: bool,
    pub shadow_engine: bool,
    pub notify_external: bool,
    pub backtest_api: bool,
}

/// Pre-assembled, lightweight scope passed into core pipelines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantScope {
    pub tenant_id: TenantId,
    pub account_id: AccountId,
    pub features: TenantFeatures,
    pub max_orders_per_min: u32,
    pub entitlement_valid_until_ms: i64,
}
```

## 4. 决策 2：SQL / `StoreApi` 边界与债务清理

1. **`StoreApi` 不塞进零 I/O `bk_contract`**：
   - `core/bk_contract` 只存放纯 DTO、统一错误码（`ContractErrorCode`）、`TenantId`、`TenantScope`、`TenantFeatures` 与 `SaasExtensionHook` trait。
   - `StoreApi` trait 暂留 `core/blitzkrieg_core/src/store/mod.rs`，后续若需跨 crate 共享，新增独立轻量 crate `core/bk_store_contract`。
2. **重复 DDL 合并独立 PR**：单独 PR 将 `core/blitzkrieg_core/src/db_import.rs`（`19` 处）收敛至 `core/blitzkrieg_core/src/db/schema.rs`（`23` 处），建立单一权威建表源，并附幂等与回滚单测。
3. **`store-layer-check` 47 处基线债务分批清零**：
   - 不与 V5 多租户迁移混在同一 PR。
   - 先按域盘点分组（账户/凭证、策略绑定、风控/退出、行情/配置、日志/归档），**每 PR 一域**，附等效单测并同步下调 `store-layer-check` 基线棘轮（只降不升）。

### 4.1 V5 SQL 迁移草案（独立于 DDL 合并与债务清零 PR）

- 新增 `tenants` 表：
  - `tenant_id TEXT PRIMARY KEY`
  - `display_name TEXT NOT NULL`
  - `status TEXT NOT NULL CHECK (status IN ('active', 'frozen'))`
  - `max_accounts INTEGER NOT NULL`
  - `max_orders_per_min INTEGER NOT NULL`
  - `created_at_ms INTEGER NOT NULL`
  - `updated_at_ms INTEGER NOT NULL`
- 迁移时幂等写入本地默认租户 `INSERT OR IGNORE INTO tenants (...) VALUES ('default', 'Local Default', 'active', ...)`.
- `accounts` 表新增 `tenant_id TEXT NOT NULL DEFAULT 'default' REFERENCES tenants(tenant_id)` 及索引 `idx_accounts_tenant (tenant_id, account_id)`。
- 高吞吐表（`orders`、`fills`、`positions`、`trades`、`ledger_entries`、`order_intents`、`audit_log`、`strategy_assignments`）补 `tenant_id TEXT NOT NULL DEFAULT 'default'` + `(tenant_id, account_id, ts_ms)` 索引；`order_intents` 幂等唯一约束升级为 `(tenant_id, account_id, idempotency_key)`。
- **V5 必过验收**：
  - 旧库（V4 样本）升级到 V5 后，所有历史账户与流水自动归入 `'default'` 租户，零数据丢失、查询与账本完全等效。
  - 提供可逆回滚脚本/备份恢复验证步骤；启动校验 `schema_migrations` 版本，不匹配 fail-closed 拒绝启动。

## 5. 决策 3：SaaS 最小扩展 Hook 契约（冻结 3 个方法）

在 `core/bk_contract/src/saas.rs` 仅冻结 3 个最小方法，**不包含配置中心推送、计费或策略市场字段**：

```rust
pub const SAAS_HOOK_API_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContractErrorCode {
    UnauthTenant,
    TenantScopeMissing,
    TenantNotFound,
    RiskGateRejected,
    QuotaExceeded,
    SchemaVersionMismatch,
    HookDisabled,
    UsageQueueFull,
    CredentialUnavailable,
    IdempotencyConflict,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TenantEntitlement {
    pub tenant_id: TenantId,
    pub active: bool,
    pub max_accounts: u32,
    pub max_orders_per_min: u32,
    /// Parsed once at assembly/refresh into `TenantFeatures` — never string-matched on hot path.
    pub features: TenantFeatures,
    pub valid_until_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageSnapshot {
    pub tenant_id: TenantId,
    pub window_sec: u32,
    pub orders_submitted: u64,
    pub active_accounts: u32,
}

pub trait SaasExtensionHook: Send + Sync + Debug {
    fn api_version(&self) -> u32 { SAAS_HOOK_API_VERSION }
    fn hook_name(&self) -> &'static str;

    /// Assembly/IPC boundary only (never on hot path).
    /// Caller MUST verify the returned TenantId exists in SQL `tenants` table before proceeding.
    fn resolve_tenant(&self, auth_token: &str) -> Result<TenantId, ContractError>;

    /// Assembly / periodic async refresh only (never on hot path).
    /// Missing, expired, or failed responses MUST fail closed.
    fn entitlement(&self, tenant: &TenantId) -> Result<TenantEntitlement, ContractError>;

    /// Asynchronous best-effort telemetry via a bounded queue; drop-on-full without blocking trading.
    fn emit_usage(&self, snapshot: &UsageSnapshot) -> Result<(), ContractError>;
}
```

补充约束：
- `resolve_tenant` 返回的 `TenantId` 必须在 SQL `tenants` 表中存在且 `status = 'active'`，否则返回 `TenantNotFound` / `UnauthTenant`（fail-closed）。
- `emit_usage` 必须走有界队列 + 队列满时丢弃降级（记计数告警，绝不阻塞下单/撮合/风控）。
- `MockSaasHook` 严格隔离在 `#[cfg(test)]` 或显式 `feature = "saas-mock"` 下，生产构建永不默认启用。
- 未配置 Hook 时，本地单租户模式独立运行，所有风控门链仍完整生效。

## 6. 修订后的小步 PR DAG 与验收顺序

| 阶段 | PR 主题（每 PR 一主题、可回滚） | 前置验收 / 门禁 |
| --- | --- | --- |
| Phase 1 | `docs(rfc)`: 本 RFC-1300（待运营者签字） | 零代码变更 |
| Phase 1a | `feat(contract)`: 在 `core/bk_contract` 新增 `tenant.rs` 与 `saas.rs` 纯类型/trait（默认未启用） | `dep-direction-check` / `contract-tree-check` 全绿；`MockSaasHook` 仅 `cfg(test)`/`saas-mock` |
| Phase 1b | `chore(db)`: 合并 `db_import.rs` 与 `db/schema.rs` 重复 DDL | 单一权威建表源 + 幂等/回滚单测 + `store_seam` 全绿 |
| Phase 1c | `refactor(store)`: 分批清零 `store-layer-check` `47` 处债务（每 PR 一域） | 债务棘轮单调递减 + 分域等效单测 |
| **Phase 2 准入门禁** | **45.77h 同口径回测等效基准**（`l2-delay` / `official` fee） | **在 `strategy_api` 收口前完成并存档基线** |
| Phase 2 | `refactor(strategy_api)`: 收口 `bk_contract::strategy_api` 与 `user_layer/strategy_api` | 再跑同口径 45.77h 回测，证明输出/路由/风控/账本等效 |
| Phase 3 | `feat(tenant)`: V5 迁移 + `TenantContext` 全链路隔离 + `(tenant_id, account_id, key)` 幂等 + 公平调度 | V4→V5 升级/回滚验收 + 租户隔离全矩阵（凭证/策略/订单/持仓/账本/通知/路由/SQL/缓存/队列/日志） |
| Phase 4 | `feat(saas-hook)`: `blitzkrieg_launcher` 装配可选 `SaasExtensionHook`（默认禁用）+ 公开接入文档 | 禁用态零依赖/独立运行；未知租户/超时 fail-closed；有界队列满丢弃不阻塞 |
| Phase 5 | `bench + canary`: 多租户热路径 `p50/p90/p99` 基准 + 小资金探针 | `benches/hot_path.rs` 不劣化、无全局锁、无饥饿 |

## 7. 待运营者签字事项

请确认本 RFC-1300 修订版是否批准进入 **Phase 1a**（仅落 `core/bk_contract/src/{tenant,saas}.rs` 纯契约类型与单元测试，零行为变更）与 **Phase 1b**（独立 PR 合并 `db_import.rs` 重复 DDL）。
