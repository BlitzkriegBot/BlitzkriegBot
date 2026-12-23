<script setup lang="ts">
/**
 * 实盘实时停单诊断卡（v0.4.6 Phase 5.1）。
 *
 * 直接复用 `engine.stats`（已带账户级缓存），让运维人员无需 SSH 翻日志，
 * 在 5 秒内看清「行情健康 / 风控与账本门禁 / 最近拦截计数与错误」。
 */
import { computed, onMounted, ref, watch } from 'vue'
import { Activity, RefreshCw, ShieldAlert } from 'lucide-vue-next'
import { api } from '@/api/client'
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
  lastError?: { tsMs?: number; code?: string; message?: string } | null
  probe?: {
    tickHealth?: ProbeTicks
    ticks?: ProbeTicks
    spot?: ProbeSpot
    fd?: ProbeFd
  }
}

const store = usePanelStore()
const currentAccount = computed(() => store.activeAccount || 'default')

const loading = ref(false)
const err = ref<string | null>(null)
const diag = ref<EngineDiagDoc | null>(null)
const updatedAt = ref<string>('')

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

const activeBlocker = computed<string | null>(() => {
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
  // 仅当整个统计窗口零盘口 tick 时才报阻断；多周期/多所并存时，未订阅族的
  // 零 tick token 不代表当前交易流中断，避免误报停机。
  const windowTicks = tickHealth.value?.windowTicks ?? 0
  const zeroCount = tickHealth.value?.zeroTickTokens?.length ?? 0
  if (windowTicks === 0 && zeroCount > 0) {
    return `当前窗口无盘口行情（0 ticks，${zeroCount} 个零 tick token），行情可能尚未就绪或断流`
  }
  return null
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

watch(currentAccount, () => {
  void refresh()
})

onMounted(() => {
  void refresh()
})
</script>

<template>
  <Card dense class="mt-3.5">
    <CardHeader label="实盘实时诊断（停单 / 拦截 / 行情健康）">
      <template #icon>
        <Activity />
      </template>
      <template #action>
        <div class="flex items-center gap-2">
          <Badge :variant="activeBlocker ? 'gold' : 'up'" dot>
            {{ activeBlocker ? '存在阻断项' : '链路与门禁正常' }}
          </Badge>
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

    <AlertBanner v-if="activeBlocker" tone="warn" title="检测到开仓阻断" class="mb-3">
      {{ activeBlocker }}
    </AlertBanner>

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
          <span>门禁与拒单计数</span>
        </div>
        <div class="space-y-1 text-[12px] text-muted-fg">
          <div class="flex justify-between">
            <span>时序 / 动量拦截</span>
            <span class="figures font-medium text-fg">
              {{ diag.blocked?.timing ?? 0 }} / {{ diag.blocked?.momentum ?? 0 }}
            </span>
          </div>
          <div class="flex justify-between">
            <span>下单 / 策略限额拒单</span>
            <span class="figures font-medium text-fg">{{ totalRejected }}</span>
          </div>
          <div class="flex justify-between">
            <span>账本审计</span>
            <span class="font-medium" :class="diag.accountingAudit?.halted ? 'text-down' : 'text-up'">
              {{ diag.accountingAudit?.halted ? '已暂停开仓' : '正常' }}
            </span>
          </div>
          <div class="flex justify-between">
            <span>落盘故障计数</span>
            <span class="figures font-medium text-fg">{{ diag.jsonlWriteFailures ?? 0 }}</span>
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
