<script setup lang="ts">
/**
 * Live / VPS end-to-end zero-trade, rejection funnel, and safe L2 remediation
 * diagnostics card. Consumes `engine.stats` (`diagnostics` + `funnel` + `probe`)
 * directly so operators can pinpoint why an account is idle or rejecting orders
 * within seconds and apply explicitly whitelisted safe configuration fixes.
 */
import { computed, onMounted, ref, shallowRef, watch } from 'vue'
import {
  Activity,
  Check,
  Copy,
  Download,
  RefreshCw,
  ShieldAlert,
  Wrench,
} from 'lucide-vue-next'
import {
  api,
  type DiagnosticItem,
  type EngineDiagnosticsDoc,
  type EngineFunnelDoc,
} from '@/api/client'
import { diagnosticLayerLabel, runSafeDiagnosticFix } from '@/lib/diagnostics'
import { usePanelStore } from '@/stores/panel'
import Card from '@/components/ui/card/Card.vue'
import CardHeader from '@/components/ui/card/CardHeader.vue'
import Badge from '@/components/ui/badge/Badge.vue'
import Button from '@/components/ui/button/Button.vue'
import AlertBanner from '@/components/ui/alert/AlertBanner.vue'

interface ProbeTicks {
  windowTicks?: number
  zeroTickTokens?: string[]
  maxSilenceMs?: number
  streamBreakWarnings?: number
}

interface ProbeSpot {
  staleMs?: number | null
  staleWarnings?: number
}

interface ProbeFd {
  usagePct?: number | null
  critical?: boolean
}

interface AccountGateEntry {
  account?: string
  blocked?: boolean
  reason?: string
}

interface EngineDiagDoc {
  books?: number
  spots?: number
  rounds?: number
  evaluations?: number
  signals?: number
  placeRejected?: number
  strategyLimitRejected?: number
  venueRejected?: number
  illegalPriceRejected?: number
  jsonlWriteFailures?: number
  tradingFrozen?: { active?: boolean; reason?: string }
  accountingAudit?: { halted?: boolean; summary?: string }
  accountGates?: AccountGateEntry[] | Record<string, AccountGateEntry>
  blocked?: { timing?: number; momentum?: number }
  sizing?: { sizePctSkippedSignals?: number }
  lastError?: { tsMs?: number; code?: string; message?: string } | null
  funnel?: EngineFunnelDoc
  diagnostics?: EngineDiagnosticsDoc
  probe?: {
    tickHealth?: ProbeTicks
    ticks?: ProbeTicks
    spot?: ProbeSpot
    fd?: ProbeFd
  }
}

const store = usePanelStore()
const currentAccount = computed(() => store.activeAccount || 'default')

const loading = shallowRef(false)
const err = shallowRef<string | null>(null)
const fixBusyCode = shallowRef<string | null>(null)
const fixErr = shallowRef<string | null>(null)
const fixMsg = shallowRef<string | null>(null)
const copied = shallowRef(false)
const exportingSignals = shallowRef(false)
const exportSignalMsg = shallowRef<string | null>(null)
const diag = ref<EngineDiagDoc | null>(null)
const updatedAt = shallowRef('')

async function refresh(): Promise<void> {
  loading.value = true
  err.value = null
  try {
    const res = await api.engineStatsFor({ accountId: currentAccount.value })
    diag.value = res as EngineDiagDoc
    updatedAt.value = new Date().toLocaleTimeString('zh-CN', { hour12: false })
  } catch (e) {
    err.value = e instanceof Error ? e.message : String(e)
  } finally {
    loading.value = false
  }
}

const structured = computed<EngineDiagnosticsDoc | null>(
  () => diag.value?.diagnostics ?? null,
)

const diagnosticItems = computed<DiagnosticItem[]>(
  () => structured.value?.items ?? [],
)

const tickHealth = computed<ProbeTicks | undefined>(
  () => diag.value?.probe?.tickHealth ?? diag.value?.probe?.ticks,
)

const currentAccountGate = computed<AccountGateEntry | undefined>(() => {
  const gates = diag.value?.accountGates
  if (!gates) return undefined
  if (Array.isArray(gates)) {
    return gates.find((g) => g.account === currentAccount.value)
  }
  return gates[currentAccount.value]
})

const legacyActiveBlocker = computed<string | null>(() => {
  const d = diag.value
  if (!d) return null
  if (d.tradingFrozen?.active) {
    return `全局熔断已触发：${d.tradingFrozen.reason || '已冻结新开仓'}`
  }
  if (d.accountingAudit?.halted) {
    return `账本审计已暂停开仓：${d.accountingAudit.summary || '请核查对账日志'}`
  }
  const acctGate = currentAccountGate.value
  if (acctGate?.blocked) {
    return `账户门禁拦截（${currentAccount.value}）：${acctGate.reason || '已阻止新开仓'}`
  }
  if ((d.jsonlWriteFailures ?? 0) > 0) {
    return `持久化落盘故障（${d.jsonlWriteFailures} 次），已 fail-closed 暂停开仓`
  }
  const windowTicks = tickHealth.value?.windowTicks ?? 0
  const zeroCount = tickHealth.value?.zeroTickTokens?.length ?? 0
  if (windowTicks === 0 && zeroCount > 0) {
    return `当前窗口无盘口行情（0 ticks，${zeroCount} 个零 tick token），行情可能尚未就绪或断流`
  }
  return null
})

const overallStatus = computed<'blocked' | 'warn' | 'ok'>(() => {
  if (structured.value) {
    if (structured.value.blockerCount > 0 || structured.value.status === 'blocked') {
      return 'blocked'
    }
    if (structured.value.warnCount > 0 || structured.value.status === 'warn') {
      return 'warn'
    }
    return 'ok'
  }
  return legacyActiveBlocker.value ? 'blocked' : 'ok'
})

const statusBadgeVariant = computed<'down' | 'gold' | 'up'>(() => {
  if (overallStatus.value === 'blocked') return 'down'
  if (overallStatus.value === 'warn') return 'gold'
  return 'up'
})

const statusBadgeText = computed(() => {
  if (structured.value) {
    if (structured.value.blockerCount > 0) {
      return `存在 ${structured.value.blockerCount} 项阻断`
    }
    if (structured.value.warnCount > 0) {
      return `存在 ${structured.value.warnCount} 项告警`
    }
    return '全链路健康'
  }
  return legacyActiveBlocker.value ? '存在阻断项' : '链路与门禁正常'
})

const totalRejected = computed(() => {
  const d = diag.value
  if (!d) return 0
  return (
    (d.placeRejected ?? 0) +
    (d.strategyLimitRejected ?? 0) +
    (d.venueRejected ?? 0) +
    (d.illegalPriceRejected ?? 0)
  )
})

const maxSilenceLabel = computed(() => {
  const ms = tickHealth.value?.maxSilenceMs
  if (typeof ms !== 'number' || !Number.isFinite(ms)) return '—'
  return `${Math.round(ms)} ms`
})

const spotStaleLabel = computed(() => {
  const ms = diag.value?.probe?.spot?.staleMs
  if (typeof ms !== 'number' || !Number.isFinite(ms)) return '—'
  return `${Math.round(ms)} ms`
})

const engineFunnel = computed(() => diag.value?.funnel?.engine ?? null)
const admissionFunnel = computed(() => diag.value?.funnel?.admission ?? null)

const stageRejectSummary = computed(() => {
  const a = admissionFunnel.value
  if (!a) return '—'
  return `S1:${a.rejectedStage1Preflight ?? 0} · S2:${a.rejectedStage2AccountVenue ?? 0} · S3:${a.rejectedStage3RiskRoute ?? 0} · S4:${a.rejectedStage4Liquidity ?? 0} · S5:${a.rejectedStage5Submit ?? 0}`
})

const topRejectionCauses = computed(
  () => structured.value?.topRejectionCauses ?? [],
)

const cfgSnap = computed(() => structured.value?.configSnapshot ?? null)

async function applySafeFix(item: DiagnosticItem): Promise<void> {
  if (!item.fixAction || fixBusyCode.value) return
  fixBusyCode.value = item.code
  fixErr.value = null
  fixMsg.value = null
  try {
    const msg = await runSafeDiagnosticFix(
      item.fixAction.kind,
      currentAccount.value,
      store.setAccountAssets,
    )
    fixMsg.value = msg
    await Promise.allSettled([refresh(), store.refresh()])
  } catch (e) {
    fixErr.value = e instanceof Error ? e.message : String(e)
  } finally {
    fixBusyCode.value = null
  }
}

async function copyDiagnosticJson(): Promise<void> {
  if (!diag.value) return
  const payload = {
    accountId: currentAccount.value,
    capturedAt: new Date().toISOString(),
    diagnostics: diag.value.diagnostics ?? null,
    funnel: diag.value.funnel ?? null,
    counters: {
      books: diag.value.books ?? 0,
      spots: diag.value.spots ?? 0,
      rounds: diag.value.rounds ?? 0,
      evaluations: diag.value.evaluations ?? 0,
      signals: diag.value.signals ?? 0,
      placeRejected: diag.value.placeRejected ?? 0,
      venueRejected: diag.value.venueRejected ?? 0,
    },
    lastError: diag.value.lastError ?? null,
  }
  try {
    await navigator.clipboard.writeText(JSON.stringify(payload, null, 2))
    copied.value = true
    setTimeout(() => {
      copied.value = false
    }, 2000)
  } catch {
    err.value = '浏览器未授予剪贴板权限，请点击「导出信号/拒单日志」下载文件'
  }
}

async function downloadSignalLog(): Promise<void> {
  if (exportingSignals.value) return
  exportingSignals.value = true
  err.value = null
  exportSignalMsg.value = null
  try {
    const accountId = currentAccount.value
    const payload = await api.exportSignalLog({ accountId, limit: 2000 })
    const stamp = new Date().toISOString().replace(/[:.]/g, '-').slice(0, 19)
    const scope = accountId.replace(/[^a-zA-Z0-9_-]/g, '_')
    const blob = new Blob([JSON.stringify(payload, null, 2)], {
      type: 'application/json;charset=utf-8',
    })
    const url = URL.createObjectURL(blob)
    const a = document.createElement('a')
    a.href = url
    a.download = `blitzkrieg-signal-log-${scope}-${stamp}.json`
    document.body.appendChild(a)
    a.click()
    a.remove()
    URL.revokeObjectURL(url)
    const events = Array.isArray(payload.events) ? payload.events.length : 0
    const placeRej = Array.isArray(payload.recentPlaceRejections)
      ? payload.recentPlaceRejections.length
      : 0
    exportSignalMsg.value = `已导出信号/拒单日志（${events} 条信号流水，${placeRej} 条下单拒单记录，不含凭证）`
    setTimeout(() => {
      exportSignalMsg.value = null
    }, 6000)
  } catch (e) {
    err.value = e instanceof Error ? e.message : String(e)
  } finally {
    exportingSignals.value = false
  }
}

watch(currentAccount, () => {
  fixErr.value = null
  fixMsg.value = null
  void refresh()
})

onMounted(() => {
  void refresh()
})
</script>

<template>
  <Card dense class="mt-3.5">
    <CardHeader label="实盘实时诊断（停单 / 拦截漏斗 / 一键修复）">
      <template #icon>
        <Activity />
      </template>
      <template #action>
        <div class="flex flex-wrap items-center gap-2">
          <Badge :variant="statusBadgeVariant" dot>
            {{ statusBadgeText }}
          </Badge>
          <Badge
            v-if="structured?.hostProfile === 'low_spec'"
            variant="outline"
          >
            VPS 低配模式
          </Badge>
          <Button
            variant="outline"
            size="sm"
            :disabled="exportingSignals"
            title="导出脱敏信号与拒单明细 JSON（含小资金跳单、定寸缩减、风控/路由/流动性/交易所拒单与成功挂单，不含凭证）"
            @click="downloadSignalLog"
          >
            <Download class="size-3.5" />
            {{ exportingSignals ? '导出中…' : '导出信号/拒单日志' }}
          </Button>
          <Button
            variant="outline"
            size="sm"
            :disabled="!diag"
            @click="copyDiagnosticJson"
          >
            <Check v-if="copied" class="size-3.5 text-up" />
            <Copy v-else class="size-3.5" />
            {{ copied ? '已复制' : '复制诊断' }}
          </Button>
          <Button variant="outline" size="sm" :disabled="loading" @click="refresh">
            <RefreshCw class="size-3.5" :class="{ 'animate-spin': loading }" />
            {{ updatedAt ? `刷新 (${updatedAt})` : '刷新诊断' }}
          </Button>
        </div>
      </template>
    </CardHeader>

    <AlertBanner v-if="err" tone="error" title="诊断读取失败" class="mb-3">
      {{ err }}
    </AlertBanner>

    <AlertBanner v-if="fixErr" tone="error" title="配置修复失败" class="mb-3">
      {{ fixErr }}
    </AlertBanner>

    <AlertBanner v-if="fixMsg" tone="info" title="配置已修复并实时生效" class="mb-3">
      {{ fixMsg }}
    </AlertBanner>

    <AlertBanner
      v-if="exportSignalMsg"
      tone="info"
      title="信号/拒单日志导出成功"
      class="mb-3"
    >
      {{ exportSignalMsg }}
    </AlertBanner>

    <!-- Legacy fallback banner for older cores without structured diagnostics -->
    <AlertBanner
      v-if="!structured && legacyActiveBlocker"
      tone="warn"
      title="检测到开仓阻断"
      class="mb-3"
    >
      {{ legacyActiveBlocker }}
    </AlertBanner>

    <!-- Structured diagnostic items with L2 safe one-click remediation -->
    <div v-if="diagnosticItems.length" class="mb-3 space-y-2">
      <div
        v-for="item in diagnosticItems"
        :key="item.code"
        class="flex flex-col gap-2 rounded-lg border px-3 py-2.5 sm:flex-row sm:items-center sm:justify-between"
        :class="
          item.severity === 'blocker'
            ? 'border-down/35 bg-down/5'
            : 'border-primary/35 bg-primary/5'
        "
      >
        <div class="min-w-0 space-y-1">
          <div class="flex flex-wrap items-center gap-1.5">
            <Badge :variant="item.severity === 'blocker' ? 'down' : 'gold'">
              {{ item.severity === 'blocker' ? '阻断' : '告警' }}
            </Badge>
            <Badge variant="outline">{{ diagnosticLayerLabel(item.layer) }}</Badge>
            <span class="text-[12.5px] font-semibold text-fg">{{ item.title }}</span>
          </div>
          <p class="break-words text-[12px] leading-relaxed text-muted-fg">
            {{ item.detail }}
          </p>
        </div>
        <div class="flex shrink-0 items-center gap-2">
          <Button
            v-if="item.fixAction"
            size="sm"
            variant="outline"
            :disabled="fixBusyCode !== null"
            @click="applySafeFix(item)"
          >
            <RefreshCw
              v-if="fixBusyCode === item.code"
              class="size-3.5 animate-spin"
            />
            <Wrench v-else class="size-3.5" />
            {{ item.fixAction.label }}
          </Button>
          <Badge v-else variant="outline">人工核查</Badge>
        </div>
      </div>
    </div>

    <!-- Full entry funnel strip -->
    <div
      v-if="engineFunnel || admissionFunnel"
      class="mb-3 rounded-lg border border-line bg-panel-2 p-3"
    >
      <div class="mb-2 flex flex-wrap items-center justify-between gap-2 text-[12px]">
        <span class="font-semibold text-fg">全链路入场漏斗</span>
        <span class="figures text-[11.5px] text-muted-fg">
          5 阶段拒单：{{ stageRejectSummary }}
        </span>
      </div>
      <div class="grid grid-cols-2 gap-2 text-[11.5px] sm:grid-cols-4 lg:grid-cols-8">
        <div class="rounded border border-line/70 bg-panel px-2 py-1.5">
          <div class="text-faint-fg">评估周期</div>
          <div class="figures mt-0.5 font-semibold text-fg">
            {{ engineFunnel?.evalCycles ?? 0 }}
          </div>
        </div>
        <div class="rounded border border-line/70 bg-panel px-2 py-1.5">
          <div class="text-faint-fg">策略调用</div>
          <div class="figures mt-0.5 font-semibold text-fg">
            {{ engineFunnel?.strategyCalls ?? 0 }}
          </div>
        </div>
        <div class="rounded border border-line/70 bg-panel px-2 py-1.5">
          <div class="text-faint-fg">原始候选</div>
          <div class="figures mt-0.5 font-semibold text-fg">
            {{ engineFunnel?.rawCandidates ?? 0 }}
          </div>
        </div>
        <div class="rounded border border-line/70 bg-panel px-2 py-1.5">
          <div class="text-faint-fg">策略发单</div>
          <div class="figures mt-0.5 font-semibold text-fg">
            {{ engineFunnel?.ordersEmitted ?? 0 }}
          </div>
        </div>
        <div class="rounded border border-line/70 bg-panel px-2 py-1.5">
          <div class="text-faint-fg">定寸跳过</div>
          <div class="figures mt-0.5 font-semibold text-fg">
            {{ diag?.sizing?.sizePctSkippedSignals ?? 0 }}
          </div>
        </div>
        <div class="rounded border border-line/70 bg-panel px-2 py-1.5">
          <div class="text-faint-fg">尝试受理</div>
          <div class="figures mt-0.5 font-semibold text-fg">
            {{ admissionFunnel?.entryAttempts ?? 0 }}
          </div>
        </div>
        <div class="rounded border border-line/70 bg-panel px-2 py-1.5">
          <div class="text-faint-fg">已受理</div>
          <div class="figures mt-0.5 font-semibold text-up">
            {{ admissionFunnel?.entryAdmitted ?? 0 }}
          </div>
        </div>
        <div class="rounded border border-line/70 bg-panel px-2 py-1.5">
          <div class="text-faint-fg">成交 (M/T)</div>
          <div class="figures mt-0.5 font-semibold text-fg">
            {{ admissionFunnel?.entryMakerFills ?? 0 }} / {{ admissionFunnel?.entryTakerFills ?? 0 }}
          </div>
        </div>
      </div>
    </div>

    <!-- Top rejection causes -->
    <div
      v-if="topRejectionCauses.length"
      class="mb-3 rounded-lg border border-line bg-panel-2 p-3"
    >
      <div class="mb-1.5 text-[12px] font-semibold text-fg">高频拒单原因 Top</div>
      <div class="flex flex-wrap gap-2">
        <div
          v-for="row in topRejectionCauses"
          :key="`${row.cause}-${row.strategy}`"
          class="flex items-center gap-1.5 rounded border border-line bg-panel px-2 py-1 text-[11.5px]"
        >
          <span class="font-medium text-down">{{ row.cause }}</span>
          <span class="text-faint-fg">·</span>
          <span class="text-muted-fg">{{ row.strategy }}</span>
          <Badge variant="outline">{{ row.count }}</Badge>
        </div>
      </div>
    </div>

    <div v-if="diag" class="grid grid-cols-1 gap-2.5 md:grid-cols-3">
      <div class="rounded-lg border border-line bg-panel-2 p-3">
        <div class="mb-1.5 flex items-center gap-1.5 text-[12px] font-semibold">
          <Activity class="size-3.5 text-primary" />
          <span>行情与流健康</span>
        </div>
        <div class="space-y-1 text-[12px] text-muted-fg">
          <div class="flex justify-between">
            <span>窗口 Tick 数</span>
            <span class="figures font-medium text-fg">{{ tickHealth?.windowTicks ?? 0 }}</span>
          </div>
          <div class="flex justify-between">
            <span>零 Tick Token</span>
            <span class="figures font-medium text-fg">{{ tickHealth?.zeroTickTokens?.length ?? 0 }}</span>
          </div>
          <div class="flex justify-between">
            <span>最大盘口静默</span>
            <span class="figures font-medium text-fg">{{ maxSilenceLabel }}</span>
          </div>
          <div class="flex justify-between">
            <span>现货静默 / 断流告警</span>
            <span class="figures font-medium text-fg">
              {{ spotStaleLabel }} / {{ tickHealth?.streamBreakWarnings ?? 0 }}
            </span>
          </div>
        </div>
      </div>

      <div class="rounded-lg border border-line bg-panel-2 p-3">
        <div class="mb-1.5 flex items-center gap-1.5 text-[12px] font-semibold">
          <ShieldAlert class="size-3.5 text-primary" />
          <span>门禁与运行配置快照</span>
        </div>
        <div class="space-y-1 text-[12px] text-muted-fg">
          <div class="flex justify-between">
            <span>时序 / 动量拦截</span>
            <span class="figures font-medium text-fg">
              {{ diag.blocked?.timing ?? 0 }} / {{ diag.blocked?.momentum ?? 0 }}
            </span>
          </div>
          <div class="flex justify-between">
            <span>累计拒单 / 落盘故障</span>
            <span class="figures font-medium text-fg">
              {{ totalRejected }} / {{ diag.jsonlWriteFailures ?? 0 }}
            </span>
          </div>
          <div v-if="cfgSnap" class="flex justify-between">
            <span>份额带 / 权益占比</span>
            <span class="figures font-medium text-fg">
              {{ cfgSnap.minShares }}–{{ cfgSnap.maxShares }} / {{ cfgSnap.sizePct }}%
            </span>
          </div>
          <div v-if="cfgSnap" class="flex justify-between">
            <span>轮次 / 智能路由 / 币对数</span>
            <span class="figures font-medium text-fg">
              {{ cfgSnap.roundDurationSec }}s / {{ cfgSnap.autoRoute ? '开' : '关' }} / {{ cfgSnap.tradingAssets?.length ?? 0 }}
            </span>
          </div>
          <div v-else class="flex justify-between">
            <span>账本审计</span>
            <span class="font-medium" :class="diag.accountingAudit?.halted ? 'text-down' : 'text-up'">
              {{ diag.accountingAudit?.halted ? '已暂停开仓' : '正常' }}
            </span>
          </div>
        </div>
      </div>

      <div class="rounded-lg border border-line bg-panel-2 p-3">
        <div class="mb-1.5 text-[12px] font-semibold">评估与最近错误</div>
        <div class="space-y-1 text-[12px] text-muted-fg">
          <div class="flex justify-between">
            <span>累计评估 / 信号</span>
            <span class="figures font-medium text-fg">
              {{ diag.evaluations ?? 0 }} / {{ diag.signals ?? 0 }}
            </span>
          </div>
          <div class="flex justify-between">
            <span>累计盘口 / 现货</span>
            <span class="figures font-medium text-fg">
              {{ diag.books ?? 0 }} / {{ diag.spots ?? 0 }}
            </span>
          </div>
          <div class="mt-1.5 border-t border-line pt-1.5 text-[11.5px]">
            <span class="text-faint-fg">最近错误：</span>
            <span v-if="diag.lastError?.message" class="break-all text-down">
              {{ diag.lastError.code ? `[${diag.lastError.code}] ` : '' }}{{ diag.lastError.message }}
            </span>
            <span v-else class="text-up">无</span>
          </div>
        </div>
      </div>
    </div>
  </Card>
</template>
