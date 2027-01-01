<script setup lang="ts">
/**
 * SDARE — Adaptive Intelligence（智能风险）主控卡。
 *
 * 与 Safety Kernel（安全底座：KillSwitch / 日亏熔断 / 硬止损地板）严格分离：
 * - 支持按账户切换控制模式（ShadowAudit / Active / Frozen / RolledBack），
 *   切入 Active 前必须通过显式风险确认弹窗
 * - 支持编辑并持久化 AdaptiveProfit / ThesisDeath 参数，或一键恢复出厂默认
 * - 展示未完成退出风险敞口（ExitRiskState）、逐仓 Thesis/Alpha/流动性/MFE/MAE、
 *   以及四组反事实归因（样本不足时如实提示，绝不编造收益指标）
 */
import { computed, onMounted, ref, watch } from 'vue'
import {
  Activity,
  Brain,
  ChevronRight,
  RefreshCw,
  RotateCcw,
  Save,
  ShieldAlert,
  ShieldCheck,
} from 'lucide-vue-next'
import {
  api,
  type RiskSetSdareBody,
  type SdareSetResultDoc,
  type SdareStatusView,
} from '@/api/client'
import Card from '@/components/ui/card/Card.vue'
import CardHeader from '@/components/ui/card/CardHeader.vue'
import Button from '@/components/ui/button/Button.vue'
import Input from '@/components/ui/input/Input.vue'
import AlertBanner from '@/components/ui/alert/AlertBanner.vue'
import ConfirmWordDialog from '@/components/ui/confirm/ConfirmWordDialog.vue'

const props = defineProps<{
  accountId?: string
}>()

const emit = defineEmits<{
  (e: 'sdare-changed', doc: SdareStatusView): void
}>()

const loading = ref(false)
const saving = ref(false)
const err = ref<string | null>(null)
const receipt = ref<SdareSetResultDoc | null>(null)
const sdare = ref<SdareStatusView | null>(null)
const paramsOpen = ref(false)
const activeConfirmOpen = ref(false)

// Parameter edit buffers synced from live kernel readout
const profitBuf = ref({
  minActivationMfePct: '',
  baseGivebackRatio: '',
  tightGivebackRatio: '',
  expiryCompressionSec: '',
  thinLiquidityRatio: '',
  partialReduceFraction: '',
  decisionTtlMs: '',
})

const thesisBuf = ref({
  minEntryObi: '',
  obiCollapseThreshold: '',
  spotReversalBps: '',
  liquidityCollapseRatio: '',
  spreadWideningMult: '',
  maxPriceImpactRatio: '',
  weakeningThreshold: '',
  deadThreshold: '',
  decisionTtlMs: '',
})

function syncParamBuffers(view: SdareStatusView | null): void {
  const ap = view?.adaptive_profit_config
  if (ap) {
    profitBuf.value = {
      minActivationMfePct: String(ap.min_activation_mfe_pct ?? ''),
      baseGivebackRatio: String(ap.base_giveback_ratio ?? ''),
      tightGivebackRatio: String(ap.tight_giveback_ratio ?? ''),
      expiryCompressionSec: String(ap.expiry_compression_sec ?? ''),
      thinLiquidityRatio: String(ap.thin_liquidity_ratio ?? ''),
      partialReduceFraction: String(ap.partial_reduce_fraction ?? ''),
      decisionTtlMs: String(ap.decision_ttl_ms ?? ''),
    }
  }
  const td = view?.thesis_death_config
  if (td) {
    thesisBuf.value = {
      minEntryObi: String(td.min_entry_obi ?? ''),
      obiCollapseThreshold: String(td.obi_collapse_threshold ?? ''),
      spotReversalBps: String(td.spot_reversal_bps ?? ''),
      liquidityCollapseRatio: String(td.liquidity_collapse_ratio ?? ''),
      spreadWideningMult: String(td.spread_widening_mult ?? ''),
      maxPriceImpactRatio: String(td.max_price_impact_ratio ?? ''),
      weakeningThreshold: String(td.weakening_threshold ?? ''),
      deadThreshold: String(td.dead_threshold ?? ''),
      decisionTtlMs: String(td.decision_ttl_ms ?? ''),
    }
  }
}

async function loadSdare(): Promise<void> {
  loading.value = true
  err.value = null
  try {
    const doc = await api.riskLimits(props.accountId)
    if (doc.error) throw new Error(doc.error)
    sdare.value = doc.sdare ?? null
    syncParamBuffers(sdare.value)
  } catch (e) {
    err.value = e instanceof Error ? e.message : String(e)
  } finally {
    loading.value = false
  }
}

onMounted(() => {
  void loadSdare()
})

watch(
  () => props.accountId,
  () => {
    receipt.value = null
    void loadSdare()
  }
)

const isGoverningActive = computed(
  () =>
    sdare.value?.control_mode === 'active' &&
    sdare.value?.governing_routine_exits === true
)

const modeLabel = computed(() => {
  const m = sdare.value?.control_mode
  if (m === 'active' && sdare.value?.governing_routine_exits === true) {
    return 'Active（实时接管常规止盈止损）'
  }
  if (m === 'active') return 'Active（待内核仲裁确认）'
  if (m === 'shadow_audit') return 'ShadowAudit（影子观测·零下单）'
  if (m === 'frozen') return 'Frozen（已冻结·回退L1）'
  if (m === 'rolled_back') return 'RolledBack（已回滚·回退L1）'
  return m ?? '—'
})

const modeClass = computed(() => {
  const m = sdare.value?.control_mode
  if (isGoverningActive.value) return 'border-up/40 bg-up/10 text-up'
  if (m === 'frozen' || m === 'rolled_back') return 'border-down/40 bg-down/10 text-down'
  return 'border-line bg-panel-2 text-muted-fg'
})

const modeSourceLabel = computed(() => {
  const s = sdare.value?.mode_source
  if (s === 'factory_default' || s === 'default_safe') return '出厂默认'
  if (s === 'persisted') return '账户持久化配置'
  if (s === 'operator') return '操作者设定'
  if (s === 'circuit_breaker' || s === 'fail_safe_freeze') return '自动故障冻结'
  return s ?? '—'
})

const MODE_OPTIONS: {
  id: 'shadow_audit' | 'active' | 'frozen' | 'rolled_back'
  label: string
  hint: string
}[] = [
  { id: 'shadow_audit', label: 'ShadowAudit', hint: '影子观测·零下单' },
  { id: 'active', label: 'Active', hint: '接管常规止盈止损' },
  { id: 'frozen', label: 'Frozen', hint: '冻结·回退L1' },
  { id: 'rolled_back', label: 'RolledBack', hint: '回滚·回退L1' },
]

async function applySdareUpdate(body: RiskSetSdareBody): Promise<void> {
  if (saving.value) return
  saving.value = true
  err.value = null
  try {
    const res = await api.riskSetSdare({
      ...body,
      accountId: props.accountId,
    })
    if (res.error) throw new Error(res.error)
    receipt.value = res
    sdare.value = res.sdare
    syncParamBuffers(res.sdare)
    emit('sdare-changed', res.sdare)
  } catch (e) {
    err.value = e instanceof Error ? e.message : String(e)
  } finally {
    saving.value = false
  }
}

function selectMode(mode: 'shadow_audit' | 'active' | 'frozen' | 'rolled_back'): void {
  if (saving.value || loading.value || sdare.value?.control_mode === mode) return
  if (mode === 'active') {
    activeConfirmOpen.value = true
    return
  }
  void applySdareUpdate({
    controlMode: mode,
    reason: `webui 切换智能风险模式 -> ${mode}`,
  })
}

async function confirmActivate(): Promise<void> {
  await applySdareUpdate({
    controlMode: 'active',
    reason: 'webui 风险确认后开启智能风险实时接管',
  })
  if (!err.value) {
    activeConfirmOpen.value = false
  }
}

function parseIntField(raw: string, label: string): number | string {
  const n = Number(raw.trim())
  if (!Number.isInteger(n)) return `${label} 必须是整数`
  return n
}

async function saveParameters(): Promise<void> {
  const expSec = parseIntField(profitBuf.value.expiryCompressionSec, '到期压缩秒数')
  if (typeof expSec === 'string') {
    err.value = expSec
    return
  }
  const apTtl = parseIntField(profitBuf.value.decisionTtlMs, '止盈决策 TTL')
  if (typeof apTtl === 'string') {
    err.value = apTtl
    return
  }
  const tdTtl = parseIntField(thesisBuf.value.decisionTtlMs, '论点死亡决策 TTL')
  if (typeof tdTtl === 'string') {
    err.value = tdTtl
    return
  }
  await applySdareUpdate({
    adaptiveProfit: {
      minActivationMfePct: profitBuf.value.minActivationMfePct.trim(),
      baseGivebackRatio: profitBuf.value.baseGivebackRatio.trim(),
      tightGivebackRatio: profitBuf.value.tightGivebackRatio.trim(),
      expiryCompressionSec: expSec,
      thinLiquidityRatio: profitBuf.value.thinLiquidityRatio.trim(),
      partialReduceFraction: profitBuf.value.partialReduceFraction.trim(),
      decisionTtlMs: apTtl,
    },
    thesisDeath: {
      minEntryObi: thesisBuf.value.minEntryObi.trim(),
      obiCollapseThreshold: thesisBuf.value.obiCollapseThreshold.trim(),
      spotReversalBps: thesisBuf.value.spotReversalBps.trim(),
      liquidityCollapseRatio: thesisBuf.value.liquidityCollapseRatio.trim(),
      spreadWideningMult: thesisBuf.value.spreadWideningMult.trim(),
      maxPriceImpactRatio: thesisBuf.value.maxPriceImpactRatio.trim(),
      weakeningThreshold: thesisBuf.value.weakeningThreshold.trim(),
      deadThreshold: thesisBuf.value.deadThreshold.trim(),
      decisionTtlMs: tdTtl,
    },
    reason: 'webui 保存智能风险参数',
  })
}

async function restoreDefaults(): Promise<void> {
  await applySdareUpdate({
    resetDefaults: true,
    reason: 'webui 恢复智能风险出厂默认参数',
  })
}

function thesisLabel(st: string): string {
  if (st === 'thesis_alive') return 'ThesisAlive'
  if (st === 'thesis_weakening') return 'ThesisWeakening'
  if (st === 'thesis_dead') return 'ThesisDead'
  return 'Unknown'
}

function thesisClass(st: string): string {
  if (st === 'thesis_alive') return 'text-up'
  if (st === 'thesis_dead') return 'text-down font-semibold'
  if (st === 'thesis_weakening') return 'text-amber-500 font-semibold'
  return 'text-muted-fg'
}

function exitStateLabel(st: string): string {
  if (st === 'exit_pending') return 'ExitPending'
  if (st === 'partially_exiting') return 'PartiallyExiting'
  if (st === 'exit_blocked') return 'ExitBlocked'
  if (st === 'reconciliation_required') return 'ReconciliationRequired'
  if (st === 'exit_completed') return 'ExitCompleted'
  return st
}

function verdictLabel(v: string): string {
  if (v === 'proven_outperformance') return 'ProvenOutperformance（决策与执行均优于基线）'
  if (v === 'execution_only_gain') return 'ExecutionOnlyGain（仅执行器改善，决策未跑赢）'
  if (v === 'no_improvement') return 'NoImprovement（未优于固定止损）'
  return 'InsufficientSamples（样本不足，不作优胜结论）'
}

function pctFmt(val: string | null | undefined): string {
  if (val === null || val === undefined || val === '') return '—'
  const n = Number(val)
  if (!Number.isFinite(n)) return val
  return `${(n * 100).toFixed(1)}%`
}

function usdFmt(val: string | null | undefined): string {
  if (val === null || val === undefined || val === '') return '—'
  const n = Number(val)
  if (!Number.isFinite(n)) return val
  return `${n >= 0 ? '+' : ''}$${n.toFixed(3)}`
}

function timeFmt(ms: number | null | undefined): string {
  if (!ms || ms <= 0) return '尚未评估'
  return new Date(ms).toLocaleTimeString()
}
</script>

<template>
  <Card class="mb-4" dense data-sdare-card>
    <CardHeader label="Adaptive Intelligence · 智能风险主控（SDARE）">
      <template #icon>
        <Brain />
      </template>
      <template #action>
        <div class="flex flex-wrap items-center gap-2">
          <span
            class="rounded-full border px-2 py-0.5 text-[10.5px] font-semibold"
            :class="modeClass"
            data-sdare-mode-badge
          >
            {{ modeLabel }}
          </span>
          <Button variant="outline" size="sm" :disabled="loading || saving" @click="loadSdare">
            <RefreshCw class="size-3" />刷新
          </Button>
        </div>
      </template>
    </CardHeader>

    <p class="mt-2 text-[11px] leading-snug text-muted-fg">
      控制账户 <span class="num font-semibold text-fg">{{ sdare?.account_id ?? accountId ?? 'default' }}</span> 的实时退出仲裁。
      新账户默认处于 <span class="font-medium text-fg">Active（实时接管常规止盈止损）</span>，可按需切至
      <span class="font-medium text-fg">ShadowAudit（零下单观测）</span> 或冻结回退 L1；
      P0/P1 硬风控（急停、日亏熔断、硬止损地板）始终不可被放宽或覆盖。
    </p>

    <AlertBanner v-if="err" class="mt-2.5" tone="warn" dismissible @dismiss="err = null">
      {{ err }}
    </AlertBanner>

    <AlertBanner
      v-if="receipt"
      class="mt-2.5"
      tone="info"
      dismissible
      @dismiss="receipt = null"
    >
      {{ receipt.note }}（effect={{ receipt.effect }}，persistence={{ receipt.persistence }}，persisted={{ receipt.persisted }}
      <template v-if="receipt.cancelledRestingOrders > 0">
        ，已撤 {{ receipt.cancelledRestingOrders }} 笔在挂 SDARE 退出单
      </template>）
    </AlertBanner>

    <AlertBanner
      v-if="sdare?.freeze_reason"
      class="mt-2.5"
      tone="warn"
    >
      <span class="font-semibold">智能风险已自动/手动冻结：</span>{{ sdare.freeze_reason }}（连续退出拒单 {{ sdare.consecutive_exit_rejects ?? 0 }} 次；常规退出已安全回退 L1 硬底座）
    </AlertBanner>

    <div v-if="sdare" class="mt-3 space-y-3.5">
      <!-- 模式切换器 + 元信息 -->
      <div class="rounded-lg border border-line bg-panel-2/40 p-2.5">
        <div class="flex flex-wrap items-center justify-between gap-2 text-[11px]">
          <span class="font-semibold text-fg">控制模式切换（按账户独立持久化）</span>
          <span class="text-[10.5px] text-faint-fg">
            来源：{{ modeSourceLabel }} · 最近评估：{{ timeFmt(sdare.evaluated_at_ms) }}
          </span>
        </div>
        <div class="mt-2 grid grid-cols-2 gap-1.5 sm:grid-cols-4">
          <button
            v-for="opt in MODE_OPTIONS"
            :key="opt.id"
            type="button"
            class="rounded-md border px-2.5 py-1.5 text-left transition-colors"
            :class="
              sdare.control_mode === opt.id
                ? opt.id === 'active'
                  ? 'border-up/60 bg-up/12 text-fg'
                  : opt.id === 'frozen' || opt.id === 'rolled_back'
                    ? 'border-down/50 bg-down/10 text-fg'
                    : 'border-primary/50 bg-primary/12 text-fg'
                : 'border-line bg-panel text-muted-fg hover:text-fg'
            "
            :disabled="saving || loading"
            :data-sdare-mode-btn="opt.id"
            @click="selectMode(opt.id)"
          >
            <div class="text-[11.5px] font-semibold">{{ opt.label }}</div>
            <div class="text-[10px] text-faint-fg">{{ opt.hint }}</div>
          </button>
        </div>
      </div>

      <!-- 可折叠参数编辑器 -->
      <div class="rounded-lg border border-line bg-panel-2/30 p-2.5">
        <button
          type="button"
          class="flex w-full items-center justify-between text-left text-[11.5px] font-semibold text-fg"
          :aria-expanded="paramsOpen"
          @click="paramsOpen = !paramsOpen"
        >
          <span class="flex items-center gap-1.5">
            <ChevronRight class="size-3.5 transition-transform" :class="paramsOpen ? 'rotate-90' : ''" />
            智能风险阈值参数（AdaptiveProfit / ThesisDeath）
          </span>
          <span class="text-[10.5px] font-normal text-faint-fg">{{ paramsOpen ? '收起' : '展开编辑' }}</span>
        </button>

        <div v-show="paramsOpen" class="mt-3 space-y-3 border-t border-line pt-3 text-[11.5px]">
          <div>
            <div class="label-micro mb-1.5">自适应止盈（AdaptiveProfitConfig）</div>
            <div class="grid gap-2 sm:grid-cols-2 lg:grid-cols-3">
              <label class="flex items-center justify-between gap-2">
                <span class="text-faint-fg">启动最小 MFE</span>
                <Input v-model="profitBuf.minActivationMfePct" class="num h-7 w-24 text-right text-[11.5px]" />
              </label>
              <label class="flex items-center justify-between gap-2">
                <span class="text-faint-fg">基准回撤比</span>
                <Input v-model="profitBuf.baseGivebackRatio" class="num h-7 w-24 text-right text-[11.5px]" />
              </label>
              <label class="flex items-center justify-between gap-2">
                <span class="text-faint-fg">紧缩回撤比</span>
                <Input v-model="profitBuf.tightGivebackRatio" class="num h-7 w-24 text-right text-[11.5px]" />
              </label>
              <label class="flex items-center justify-between gap-2">
                <span class="text-faint-fg">到期压缩秒数</span>
                <Input v-model="profitBuf.expiryCompressionSec" type="number" class="num h-7 w-24 text-right text-[11.5px]" />
              </label>
              <label class="flex items-center justify-between gap-2">
                <span class="text-faint-fg">薄流动性阈值</span>
                <Input v-model="profitBuf.thinLiquidityRatio" class="num h-7 w-24 text-right text-[11.5px]" />
              </label>
              <label class="flex items-center justify-between gap-2">
                <span class="text-faint-fg">分批减仓比例</span>
                <Input v-model="profitBuf.partialReduceFraction" class="num h-7 w-24 text-right text-[11.5px]" />
              </label>
              <label class="flex items-center justify-between gap-2">
                <span class="text-faint-fg">决策 TTL (ms)</span>
                <Input v-model="profitBuf.decisionTtlMs" type="number" class="num h-7 w-24 text-right text-[11.5px]" />
              </label>
            </div>
          </div>

          <div class="border-t border-line pt-2.5">
            <div class="label-micro mb-1.5">论点死亡检测（ThesisDeathConfig）</div>
            <div class="grid gap-2 sm:grid-cols-2 lg:grid-cols-3">
              <label class="flex items-center justify-between gap-2">
                <span class="text-faint-fg">入场最小 OBI</span>
                <Input v-model="thesisBuf.minEntryObi" class="num h-7 w-24 text-right text-[11.5px]" />
              </label>
              <label class="flex items-center justify-between gap-2">
                <span class="text-faint-fg">OBI 坍塌阈值</span>
                <Input v-model="thesisBuf.obiCollapseThreshold" class="num h-7 w-24 text-right text-[11.5px]" />
              </label>
              <label class="flex items-center justify-between gap-2">
                <span class="text-faint-fg">现货反转 (bps)</span>
                <Input v-model="thesisBuf.spotReversalBps" class="num h-7 w-24 text-right text-[11.5px]" />
              </label>
              <label class="flex items-center justify-between gap-2">
                <span class="text-faint-fg">流动性坍塌比</span>
                <Input v-model="thesisBuf.liquidityCollapseRatio" class="num h-7 w-24 text-right text-[11.5px]" />
              </label>
              <label class="flex items-center justify-between gap-2">
                <span class="text-faint-fg">点差扩大倍数</span>
                <Input v-model="thesisBuf.spreadWideningMult" class="num h-7 w-24 text-right text-[11.5px]" />
              </label>
              <label class="flex items-center justify-between gap-2">
                <span class="text-faint-fg">最大冲击比</span>
                <Input v-model="thesisBuf.maxPriceImpactRatio" class="num h-7 w-24 text-right text-[11.5px]" />
              </label>
              <label class="flex items-center justify-between gap-2">
                <span class="text-faint-fg">走弱阈值</span>
                <Input v-model="thesisBuf.weakeningThreshold" class="num h-7 w-24 text-right text-[11.5px]" />
              </label>
              <label class="flex items-center justify-between gap-2">
                <span class="text-faint-fg">死亡阈值</span>
                <Input v-model="thesisBuf.deadThreshold" class="num h-7 w-24 text-right text-[11.5px]" />
              </label>
              <label class="flex items-center justify-between gap-2">
                <span class="text-faint-fg">决策 TTL (ms)</span>
                <Input v-model="thesisBuf.decisionTtlMs" type="number" class="num h-7 w-24 text-right text-[11.5px]" />
              </label>
            </div>
          </div>

          <div class="flex flex-wrap items-center gap-2 pt-1">
            <Button size="sm" :disabled="saving || loading" @click="saveParameters">
              <Save class="size-3.5" />{{ saving ? '保存中…' : '保存智能风险参数' }}
            </Button>
            <Button variant="outline" size="sm" :disabled="saving || loading" @click="restoreDefaults">
              <RotateCcw class="size-3.5" />恢复出厂默认
            </Button>
          </div>
        </div>
      </div>

      <!-- P0-3 未完成退出风险敞口 -->
      <div class="rounded-lg border border-line bg-panel-2/40 p-2.5">
        <div class="flex items-center justify-between text-[11px] font-semibold text-fg">
          <span class="flex items-center gap-1.5">
            <ShieldCheck class="size-3.5 text-primary" />
            未完成退出风险敞口（ExitRiskState）
          </span>
          <span class="num text-muted-fg">{{ sdare.open_exit_exposures.length }} 笔</span>
        </div>
        <div v-if="sdare.open_exit_exposures.length" class="mt-2 flex flex-wrap gap-1.5">
          <span
            v-for="ex in sdare.open_exit_exposures"
            :key="ex.position_id"
            class="rounded border border-down/30 bg-down/10 px-2 py-0.5 text-[11px] text-down"
          >
            {{ ex.position_id }} · {{ exitStateLabel(ex.exit_risk_state) }}
          </span>
        </div>
        <p v-else class="mt-1.5 text-[11px] text-faint-fg">
          当前无挂起、部分退出中、阻塞或待对账的未完成退出敞口。
        </p>
      </div>

      <!-- 持仓级 Adaptive Intelligence 状态 -->
      <div>
        <div class="mb-1.5 flex items-center justify-between text-[11px] font-semibold text-fg">
          <span class="flex items-center gap-1.5">
            <Activity class="size-3.5 text-primary" />
            持仓 Thesis / Alpha 衰减 / 流动性 / MFE·MAE 评估
          </span>
          <span class="num text-muted-fg">{{ sdare.active_positions.length }} 仓</span>
        </div>
        <div v-if="sdare.active_positions.length" class="overflow-x-auto">
          <table class="w-full text-left text-[11px]">
            <thead class="border-b border-line text-[10px] text-faint-fg">
              <tr>
                <th class="py-1 pr-2">持仓</th>
                <th class="py-1 pr-2">Thesis</th>
                <th class="py-1 pr-2">Regime</th>
                <th class="py-1 pr-2 text-right">MFE / MAE</th>
                <th class="py-1 pr-2 text-right">Alpha衰减</th>
                <th class="py-1 pr-2 text-right">流动性</th>
                <th class="py-1 pr-2">优先级</th>
                <th class="py-1">建议动作 / 处置</th>
              </tr>
            </thead>
            <tbody class="divide-y divide-line/60">
              <tr v-for="pos in sdare.active_positions" :key="pos.position_id">
                <td class="py-1.5 pr-2 font-medium text-fg">{{ pos.position_id }}</td>
                <td class="py-1.5 pr-2" :class="thesisClass(pos.thesis_state)">
                  {{ thesisLabel(pos.thesis_state) }}
                </td>
                <td class="py-1.5 pr-2 text-muted-fg">{{ pos.regime }}</td>
                <td class="num py-1.5 pr-2 text-right">
                  {{ pctFmt(pos.mfe_pct) }} / {{ pctFmt(pos.mae_pct) }}
                </td>
                <td class="num py-1.5 pr-2 text-right">{{ pctFmt(pos.alpha_decay_score) }}</td>
                <td class="num py-1.5 pr-2 text-right">{{ pctFmt(pos.liquidity_score) }}</td>
                <td class="py-1.5 pr-2 text-muted-fg">{{ pos.winning_priority ?? '—' }}</td>
                <td class="py-1.5 text-fg">
                  {{ pos.recommended_action?.action ?? 'hold' }}
                  <span class="text-faint-fg">({{ pos.disposition }})</span>
                </td>
              </tr>
            </tbody>
          </table>
        </div>
        <p v-else class="text-[11px] text-faint-fg">
          暂无活跃持仓的自适应风险评估记录；开仓并采集 EntryThesisSnapshot 后将在每个退出周期自动更新。
        </p>
      </div>

      <!-- 反事实归因（样本不足如实呈现） -->
      <div class="rounded-lg border border-line bg-panel-2/30 p-2.5">
        <div class="flex flex-wrap items-center justify-between gap-2 text-[11px]">
          <span class="font-semibold text-fg">
            四组反事实归因（每组门槛 ≥ {{ sdare.counterfactual.min_samples_per_group }} 笔）
          </span>
          <span class="text-[10.5px] text-muted-fg">
            结论：{{ verdictLabel(sdare.counterfactual.attribution.verdict) }}
          </span>
        </div>
        <div class="mt-2 grid grid-cols-2 gap-2 text-[11px] sm:grid-cols-4">
          <div class="rounded border border-line/70 bg-panel px-2 py-1.5">
            <div class="text-[10px] text-faint-fg">Execution Alpha (G2−G1)</div>
            <div class="num mt-0.5 font-semibold text-fg">
              {{ usdFmt(sdare.counterfactual.attribution.execution_alpha_usd) }}
            </div>
          </div>
          <div class="rounded border border-line/70 bg-panel px-2 py-1.5">
            <div class="text-[10px] text-faint-fg">Decision Alpha (G3−G2)</div>
            <div class="num mt-0.5 font-semibold text-fg">
              {{ usdFmt(sdare.counterfactual.attribution.decision_alpha_usd) }}
            </div>
          </div>
          <div class="rounded border border-line/70 bg-panel px-2 py-1.5">
            <div class="text-[10px] text-faint-fg">Regime Alpha (G4−G3)</div>
            <div class="num mt-0.5 font-semibold text-fg">
              {{ usdFmt(sdare.counterfactual.attribution.regime_alpha_usd) }}
            </div>
          </div>
          <div class="rounded border border-line/70 bg-panel px-2 py-1.5">
            <div class="text-[10px] text-faint-fg">总期望改善 (G4−G1)</div>
            <div class="num mt-0.5 font-semibold text-fg">
              {{ usdFmt(sdare.counterfactual.attribution.total_improvement_usd) }}
            </div>
          </div>
        </div>
        <div class="mt-2 overflow-x-auto">
          <table class="w-full text-left text-[10.5px]">
            <thead class="border-b border-line text-faint-fg">
              <tr>
                <th class="py-1 pr-2">对照组</th>
                <th class="py-1 pr-2 text-right">样本数</th>
                <th class="py-1 pr-2 text-right">退出完成率</th>
                <th class="py-1 pr-2 text-right">净期望</th>
                <th class="py-1 pr-2 text-right">P95尾部亏</th>
                <th class="py-1 pr-2 text-right">P99尾部亏</th>
                <th class="py-1 text-right">均延迟(ms)</th>
              </tr>
            </thead>
            <tbody class="divide-y divide-line/60">
              <tr v-for="g in sdare.counterfactual.groups" :key="g.code">
                <td class="py-1 pr-2 font-medium text-fg">{{ g.code }} · {{ g.group }}</td>
                <td class="num py-1 pr-2 text-right">{{ g.sample_count }}</td>
                <td class="num py-1 pr-2 text-right">{{ pctFmt(g.exit_completion_rate) }}</td>
                <td class="num py-1 pr-2 text-right">{{ usdFmt(g.net_expectancy_usd) }}</td>
                <td class="num py-1 pr-2 text-right">${{ Number(g.p95_tail_loss_usd).toFixed(3) }}</td>
                <td class="num py-1 pr-2 text-right">${{ Number(g.p99_tail_loss_usd).toFixed(3) }}</td>
                <td class="num py-1 text-right">{{ g.avg_exit_latency_ms }}</td>
              </tr>
            </tbody>
          </table>
        </div>
      </div>

      <!-- 最近风险仲裁审计 -->
      <div v-if="sdare.recent_decisions.length">
        <div class="mb-1 flex items-center gap-1.5 text-[11px] font-semibold text-fg">
          <ShieldAlert class="size-3.5 text-primary" />
          最近风险仲裁审计（P0–P5）
        </div>
        <div class="space-y-1">
          <div
            v-for="aud in sdare.recent_decisions.slice(-5).reverse()"
            :key="`${aud.audit_correlation_id}-${aud.evaluated_at_ms}`"
            class="flex flex-wrap items-center justify-between gap-2 rounded border border-line/70 bg-panel-2/30 px-2 py-1 text-[10.5px]"
          >
            <span class="font-medium text-fg">{{ aud.position_id }}</span>
            <span class="text-muted-fg">{{ aud.winning_priority ?? '—' }} · {{ aud.disposition }}</span>
            <span class="num text-faint-fg">{{ aud.audit_correlation_id }}</span>
          </div>
        </div>
      </div>
    </div>

    <p v-else class="mt-2 text-[11px] text-faint-fg">
      正在等待内核返回智能风险（SDARE）状态…
    </p>

    <ConfirmWordDialog
      v-model:open="activeConfirmOpen"
      word="ACTIVE"
      title="确认开启智能风险实时接管（Active）"
      :lines="[
        `将为账户 ${sdare?.account_id ?? accountId ?? 'default'} 开启 SDARE Active 模式，并持久化到内核数据库。`,
        '常规止盈/止损/移动止盈/策略退出将由智能风险单一仲裁器接管，旧常规止盈止损旋钮将锁定只读以避免双卖。',
        'P0/P1 硬风控（全局急停、日亏熔断、硬止损地板）始终强制生效；连续拒单或盘口缺失会自动冻结回退 L1。',
      ]"
      action-label="确认开启 Active"
      :busy="saving"
      @confirm="confirmActivate"
    />
  </Card>
</template>
