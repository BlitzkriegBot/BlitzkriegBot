/**
 * Risk domain — E26 systemic risk readout (mirror ipc/schema.rs's
 * RiskLimitsResult), the exit-discipline triple, and their write paths.
 */
import { request } from './core.ts'

// ── E26 systemic risk readout (mirror ipc/schema.rs's RiskLimitsResult) ──────

/** WHERE a limit's effective value came from (§4.4) — flag/env/sqlite/default. */
export type LimitSource = 'default' | 'env' | 'sqlite' | 'flag'

/** One enforced limit with provenance and an optional override note. */
export interface EffectiveBoundView {
  value: string
  source: LimitSource | string
  note?: string
}

/** Enforced multi-modal capital bulkhead posture (visible even when disabled). */
export interface EffectiveBulkheadView {
  enabled: boolean
  directionalPct: string
  marketMakingPct: string
  arbitragePct: string
  hedgeReservePct: string
}

/** Complete, authoritative runtime risk profile for one account. */
export interface EffectiveRiskProfile {
  accountId: string
  perOrderCapUsd: EffectiveBoundView
  sizePct: EffectiveBoundView
  minBudgetUsd: EffectiveBoundView
  minEquityUsd: EffectiveBoundView
  minShares: EffectiveBoundView
  maxShares: EffectiveBoundView
  maxPositions: EffectiveBoundView
  maxPositionsPerAsset: EffectiveBoundView
  maxSameDirectionPerRound: EffectiveBoundView
  maxDailyLossUsd: EffectiveBoundView
  maxDailyLossEquityPct: EffectiveBoundView
  maxOrderNotionalPct: EffectiveBoundView
  maxOpenNotionalUsd: EffectiveBoundView
  maxSingleLossUsd: EffectiveBoundView
  maxPositionSize: EffectiveBoundView
  accountMaxConsecutiveLosses: EffectiveBoundView
  accountCooldownMinutes: EffectiveBoundView
  strategyMaxConsecutiveLosses: EffectiveBoundView
  bulkhead: EffectiveBulkheadView
  cliOverrides: string[]
}

/**
 * One limit: value AND provenance, together (§4.4) — "35" without "toml" is
 * not an answer an operator can act on. Decimals cross as STRINGS.
 */
export interface RiskBound {
  value: string
  source: LimitSource | string
}

/** The per-account matrix (§4.2, six). Risk control follows the account's
 *  capital — there is no process-wide (global) cap (issue #983). */
export interface AccountRiskLimitsView {
  maxSingleLossUsd: RiskBound
  maxDailyDrawdownUsd: RiskBound
  maxPositionSize: RiskBound
  maxConsecutiveLosses: RiskBound
  cooldownMinutes: RiskBound
  maxOrderNotionalUsd: RiskBound
}

/** The exit resolution Gate 4 binds per entry (full ExitConfig surface). */
export interface RiskExitView {
  stopLossPct: number | string
  takeProfitPct: number | string
  forceExitSec: number
  trailingEnabled?: boolean
  holderStopPct?: number | string
  strategyExitMakerFirst?: boolean
  // Full ExitConfig options (additive optional — undefined on older kernels)
  ceilingTpPrice?: number | string
  floorStopPrice?: number | string
  holderBreakevenTriggerPct?: number | string
  minTimeLeftSec?: number
  simpleExitEnabled?: boolean
  dynamicStopEnabled?: boolean
  stopTightenStartSec?: number
  stopMinPct?: number | string
  trailingMinHighPct?: number | string
  minTrailPct?: number | string
  proportionalTrailEnabled?: boolean
  proportionalTrailPct?: number | string
  proportionalTrailMinPct?: number | string
  proportionalTrailMinGivebackPct?: number | string
  tightStopEnabled?: boolean
  tightStopPct?: number | string
  ratchetEnabled?: boolean
  ratchetConfirmTicks?: number
  ratchetConfirmTolerancePct?: number | string
  maxBidWickPct?: number | string
  maxLastPriceAgeSec?: number
  staleProfitPct?: number | string
  staleProfitBidUnchangedSec?: number
  stagnantProfitPct?: number | string
  stagnantDurationSec?: number
  depthCollapseThresholdPct?: number | string
  exitGraceSec?: number
  makerExitsForTpOnly?: boolean
  makerFirstExitEnabled?: boolean
  exitMakerTimeoutMs?: number
  maxBookAgeSec?: number
  stopMinTimeLeftSec?: number
  stopMaxSpread?: number | string
  stopRequireSpotFlip?: boolean
  hedgeExitEnabled?: boolean
  hedgeStopMakerTimeoutMs?: number
  hedgeStopMakerAdverse?: number | string
  breakevenLockStrategies?: string
  breakevenLockArmPct?: number | string
}

/** The whole `risk.limits` readout. */
export interface RiskLimitsDoc {
  version: string
  account: { id: string; limits: AccountRiskLimitsView }
  exit: RiskExitView
  /** 单笔权益比例（`BK_SIZE_PCT`，百分比 0..=100，0 = 关闭）。 */
  sizePct?: string | number
  /** 最大并发持仓数（0 = 关闭/不限）。 */
  maxPositions?: number
  /** 单笔最小/最大份额。 */
  minShares?: string | number
  maxShares?: string | number
  /** Maker 挂单超时撤单（秒，0 = 关闭，默认 15s）。 */
  makerEntryStaleTtlSec?: number
  /** SDARE 1.0 两世界风控视图（安全底座退出敞口 + 自适应智能风险）。 */
  sdare?: SdareStatusView
  /** 单真源运行时生效风控视图（值 + 来源 + 启动覆写提示）。 */
  effectiveProfile?: EffectiveRiskProfile
  error?: string
}

export interface SdareOpenExitExposure {
  position_id: string
  exit_risk_state:
    | 'exit_pending'
    | 'partially_exiting'
    | 'exit_blocked'
    | 'reconciliation_required'
    | 'exit_completed'
    | string
}

export interface SdarePositionSnapshot {
  account_id: string
  position_id: string
  strategy_id: string
  instrument_id: string
  thesis_state: 'thesis_alive' | 'thesis_weakening' | 'thesis_dead' | 'unknown' | string
  regime: string
  alpha_decay_score: string
  liquidity_score: string
  risk_score: string
  confidence: string | null
  mfe_pct: string | null
  mae_pct: string | null
  winning_priority: string | null
  recommended_action: { action: string; [key: string]: unknown }
  disposition: string
  reason_codes: (string | Record<string, unknown>)[]
  evaluated_at_ms: number
}

export interface SdareDecisionAuditEntry {
  evaluated_at_ms: number
  mode: string
  decision_id: string | null
  audit_correlation_id: string
  account_id: string
  position_id: string
  winning_priority: string | null
  disposition: string
  rejection_detail: string | null
}

export interface SdareGroupMetrics {
  group: string
  code: string
  sample_count: number
  exit_completion_rate: string
  share_fill_ratio: string
  net_expectancy_usd: string
  total_net_pnl_usd: string
  p95_tail_loss_usd: string
  p99_tail_loss_usd: string
  avg_exit_latency_ms: number
  avg_slippage_bps: string
}

export interface SdareAlphaAttribution {
  execution_alpha_usd: string
  decision_alpha_usd: string
  regime_alpha_usd: string
  total_improvement_usd: string
  execution_completion_gain: string
  execution_p99_loss_reduction_usd: string
  decision_p99_loss_reduction_usd: string
  regime_p99_loss_reduction_usd: string
  verdict:
    | 'insufficient_samples'
    | 'proven_outperformance'
    | 'execution_only_gain'
    | 'no_improvement'
    | string
}

export interface SdareCounterfactualReport {
  min_samples_per_group: number
  groups: SdareGroupMetrics[]
  attribution: SdareAlphaAttribution
}

export interface SdareAdaptiveProfitConfigView {
  min_activation_mfe_pct: string
  base_giveback_ratio: string
  tight_giveback_ratio: string
  expiry_compression_sec: number
  thin_liquidity_ratio: string
  partial_reduce_fraction: string
  decision_ttl_ms: number
}

export interface SdareThesisDeathConfigView {
  min_entry_obi: string
  obi_collapse_threshold: string
  spot_reversal_bps: string
  liquidity_collapse_ratio: string
  spread_widening_mult: string
  max_price_impact_ratio: string
  weakening_threshold: string
  dead_threshold: string
  decision_ttl_ms: number
}

export interface SdareStatusView {
  account_id?: string
  control_mode: 'active' | 'shadow_audit' | 'frozen' | 'rolled_back' | string
  mode_source?: 'default_safe' | 'persisted' | 'fail_safe_freeze' | string
  persisted_mode?: 'active' | 'shadow_audit' | 'frozen' | 'rolled_back' | string
  governing_routine_exits?: boolean
  evaluated_at_ms?: number | null
  freeze_reason?: string | null
  consecutive_exit_rejects?: number
  adaptive_profit_config?: SdareAdaptiveProfitConfigView
  thesis_death_config?: SdareThesisDeathConfigView
  open_exit_exposures: SdareOpenExitExposure[]
  active_positions: SdarePositionSnapshot[]
  recent_decisions: SdareDecisionAuditEntry[]
  counterfactual: SdareCounterfactualReport
}

export interface SdareAdaptiveProfitPatchBody {
  minActivationMfePct?: string | number
  baseGivebackRatio?: string | number
  tightGivebackRatio?: string | number
  expiryCompressionSec?: number
  thinLiquidityRatio?: string | number
  partialReduceFraction?: string | number
  decisionTtlMs?: number
}

export interface SdareThesisDeathPatchBody {
  minEntryObi?: string | number
  obiCollapseThreshold?: string | number
  spotReversalBps?: string | number
  liquidityCollapseRatio?: string | number
  spreadWideningMult?: string | number
  maxPriceImpactRatio?: string | number
  weakeningThreshold?: string | number
  deadThreshold?: string | number
  decisionTtlMs?: number
}

export interface RiskSetSdareBody {
  accountId?: string
  controlMode?: 'active' | 'shadow_audit' | 'frozen' | 'rolled_back'
  adaptiveProfit?: SdareAdaptiveProfitPatchBody
  thesisDeath?: SdareThesisDeathPatchBody
  resetDefaults?: boolean
  reason?: string
}

export interface SdareSetResultDoc {
  accountId: string
  previousMode: string
  controlMode: string
  governingRoutineExits: boolean
  cancelledRestingOrders: number
  atMs: number
  actor: string
  reason?: string
  persisted: boolean
  persistence: 'store' | 'none' | string
  effect: string
  note: string
  sdare: SdareStatusView
  error?: string
}

/**
 * `risk.setSystemic` 请求体：六项任选（只发改动项），小数跨线是字符串（内核
 * serde 的 Decimal 约定）；`0` = 关闭该限额。`reason` 进审计行。
 * issue #983：全部为账户级限额，无全局限额。
 */
export interface RiskSetSystemicBody {
  /** 目标账户 id（issue 271：显式传递面板当前显示账户，不隐式落回进程 active）。 */
  accountId?: string
  maxSingleLossUsd?: string | number
  maxDailyDrawdownUsd?: string | number
  maxPositionSize?: string | number
  maxConsecutiveLosses?: string | number
  cooldownMinutes?: string | number
  maxOrderNotionalUsd?: string | number
  sizePct?: string | number
  maxPositions?: number
  minShares?: string | number
  maxShares?: string | number
  maxPositionsPerAsset?: number
  bulkheadEnabled?: boolean
  makerEntryStaleTtlSec?: number
  reason?: string
}

/** One bound's audited change（内核 SystemicLimitChange 的 wire 形状）。 */
export interface SystemicLimitChange {
  field: string
  from: string
  to: string
  /** live = 立即约束下一笔；next_session = 重启后生效，本会话不追溯改判。 */
  effect: 'live' | 'next_session' | string
}

/** `risk.setSystemic` 回执：改了什么、谁改的、何时、持久化到哪。persistence
 * = store（改动的限额键已由内核持久化进装配决定的 durable 载体——DB 开库时
 * 是 SQLite 的 account_risk 行；
 * 重启后按同一载体重新武装）或 none（未接线 durable 载体或写入失败 —— 日志里
 * 有路径）；每项 applied 带 effect=live|next_session（两项 live：单笔亏损/单仓
 * 上限；三项 next_session：回撤预算/连亏熔断/冷静期）。回执必须写明 effect 与
 * persistence，禁止只显示「已保存」。 */
export interface SystemicLimitUpdateDoc {
  applied: SystemicLimitChange[]
  atMs: number
  actor: string
  reason?: string
  persisted: boolean
  persistence?: 'store' | 'none' | string
  note: string
  error?: string
}

/**
 * `risk.setExit` 请求体：退出纪律三项任选（只发改动项）。百分比跨线是
 * 字符串（内核 Decimal 约定）；`forceExitSec` 是秒数，0 = 关闭强平（出厂
 * 校准值）。`reason` 进审计行。
 */
export interface RiskSetExitBody {
  /** 目标账户 id（issue 271：显式传递面板当前显示账户）。 */
  accountId?: string
  stopLossPct?: string | number
  takeProfitPct?: string | number
  ceilingTpPrice?: string | number
  floorStopPrice?: string | number
  holderStopPct?: string | number
  holderBreakevenTriggerPct?: string | number
  forceExitSec?: number
  minTimeLeftSec?: number
  simpleExitEnabled?: boolean
  dynamicStopEnabled?: boolean
  stopTightenStartSec?: number
  stopMinPct?: string | number
  trailingEnabled?: boolean
  trailingMinHighPct?: string | number
  minTrailPct?: string | number
  proportionalTrailEnabled?: boolean
  proportionalTrailPct?: string | number
  proportionalTrailMinPct?: string | number
  proportionalTrailMinGivebackPct?: string | number
  tightStopEnabled?: boolean
  tightStopPct?: string | number
  ratchetEnabled?: boolean
  ratchetConfirmTicks?: number
  ratchetConfirmTolerancePct?: string | number
  maxBidWickPct?: string | number
  maxLastPriceAgeSec?: number
  staleProfitPct?: string | number
  staleProfitBidUnchangedSec?: number
  stagnantProfitPct?: string | number
  stagnantDurationSec?: number
  depthCollapseThresholdPct?: string | number
  exitGraceSec?: number
  makerExitsForTpOnly?: boolean
  makerFirstExitEnabled?: boolean
  strategyExitMakerFirst?: boolean
  exitMakerTimeoutMs?: number
  maxBookAgeSec?: number
  stopMinTimeLeftSec?: number
  stopMaxSpread?: string | number
  stopRequireSpotFlip?: boolean
  hedgeExitEnabled?: boolean
  hedgeStopMakerTimeoutMs?: number
  hedgeStopMakerAdverse?: number | string
  breakevenLockStrategies?: string
  breakevenLockArmPct?: number | string
  resetDefaults?: boolean
  reason?: string
}

/** One exit field's audited change（内核 ExitSetChange 的 wire 形状）。 */
export interface ExitSetChange {
  field: string
  from: string
  to: string
  /** live：新入场下一笔按新值绑定，已开仓位的退出扫描同步跟随。 */
  effect: 'live' | string
}

/** `risk.setExit` 回执：改了什么、谁改的、何时、持久化到哪。persistence
 * = store（改动的退出纪律键已由内核持久化进装配决定的 durable 载体——DB 开库
 * 时是 SQLite 的 account_exit_policy 行；重启后按同一载体重新解析出同样的值）或 none；每项 applied 带
 * effect=live（新入场下一笔按新值绑定，已开仓位的退出扫描同步跟随）。回执必须
 * 写明 effect 与 persistence，禁止只显示「已保存」。 */
export interface RiskSetProfilePolicyBody {
  minBudgetUsd?: string | number
  minEquityUsd?: string | number
  rules?: unknown[]
}

export interface RiskSetProfileBody {
  accountId?: string
  systemic?: RiskSetSystemicBody
  exit?: RiskSetExitBody
  policy?: RiskSetProfilePolicyBody
  reason?: string
}

export interface RiskProfileUpdateDoc {
  accountId: string
  appliedSections: string[]
  persisted: boolean
  persistence: 'store' | 'none' | string
  profile: EffectiveRiskProfile
  error?: string
}

export interface ExitSetUpdateDoc {
  applied: ExitSetChange[]
  atMs: number
  actor: string
  reason?: string
  persisted: boolean
  persistence?: 'store' | 'none' | string
  note: string
  error?: string
}

export const riskApi = {
  /**
   * E26 (§4.4): the effective systemic limits and where each came from — a
   * thin proxy of the core's `risk.limits` (read-only; the core answers from
   * the LIVE risk config, so a riskSetSystemic edit shows up on the next read).
   */
  riskLimits: (accountId?: string) => {
    const q = accountId ? `?accountId=${encodeURIComponent(accountId)}` : ''
    return request<RiskLimitsDoc>(`/risk-limits${q}`)
  },
  /**
   * 生效风控可编辑的写路径（`risk.setSystemic`）：六项账户级限额的热写
   * （issue #983：风控只跟随账户，无全局限额）。只发改动过的字段；内核
   * plan-first（一项非法则整体拒）+ 逐字段审计，回执里每个 bound 带
   * effect（三项 live / 三项 next_session）。persistence = store：改动的
 * 限额键由内核持久化进装配决定的 durable 载体（SQLite），
 * 重启后重新武装。
   */
  riskSetSystemic: (body: RiskSetSystemicBody) =>
    request<SystemicLimitUpdateDoc>('/risk/set-systemic', {
      method: 'POST',
      body: JSON.stringify(body),
    }),
  /**
   * 退出纪律的写路径（`risk.setExit`）：止损/止盈/强平三项的热写。
   * 只发改动过的字段；内核 plan-first（一项非法则整体拒）+ 逐字段审计，
   * 回执里每项带 old→new 与 effect=live（新入场下一笔按新值绑定，已开仓位
 * 的退出扫描同步跟随）。persistence = store：改动的 BK_EXIT_* 键由内核
 * 持久化进装配决定的 durable 载体（SQLite），重启后按启动链
 * 重新解析出同样的值。
   */
  riskSetExit: (body: RiskSetExitBody) =>
    request<ExitSetUpdateDoc>('/risk/set-exit', {
      method: 'POST',
      body: JSON.stringify(body),
    }),
  /** Atomic single-RPC risk profile update (`risk.setProfile`). */
  riskSetProfile: (body: RiskSetProfileBody) =>
    request<RiskProfileUpdateDoc>('/risk/set-profile', {
      method: 'POST',
      body: JSON.stringify(body),
    }),
  /** Per-account SDARE adaptive risk mode and threshold update (`risk.setSdare`). */
  riskSetSdare: (body: RiskSetSdareBody) =>
    request<SdareSetResultDoc>('/risk/set-sdare', {
      method: 'POST',
      body: JSON.stringify(body),
    }),
  /** Engage global emergency kill switch (`risk.kill`). */
  riskKill: (reason?: string) =>
    request<{ killed: boolean }>('/risk/kill', {
      method: 'POST',
      body: JSON.stringify(reason ? { reason } : {}),
    }),
  /** Lift global emergency kill switch (`risk.resume`). */
  riskResume: () =>
    request<{ killed: boolean }>('/risk/resume', {
      method: 'POST',
    }),
}
