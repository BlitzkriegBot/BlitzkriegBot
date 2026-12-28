<script setup lang="ts">
/**
 * SDARE 1.0 — Adaptive Intelligence（智能风险）监控卡。
 *
 * 与 Safety Kernel（安全底座：硬限额 / KillSwitch / LossBreaker）严格分离：
 * - 展示当前控制模式（Active 直通实盘 / ShadowAudit / Frozen / RolledBack）
 * - 展示未完成退出风险敞口（P0-3：ExitPending / PartiallyExiting / ExitBlocked / ReconciliationRequired）
 * - 展示逐仓 Thesis 状态、Alpha 衰减度、流动性健康度、市场 Regime 与模型置信度
 * - 展示 P0-4 四组反事实归因（Execution Alpha / Decision Alpha / Regime Alpha）
 */
import { computed, onMounted, ref, watch } from 'vue'
import { Activity, Brain, RefreshCw, ShieldCheck } from 'lucide-vue-next'
import { api, type SdareStatusView } from '@/api/client'
import Card from '@/components/ui/card/Card.vue'
import CardHeader from '@/components/ui/card/CardHeader.vue'
import Button from '@/components/ui/button/Button.vue'

const props = defineProps<{
  accountId?: string
}>()

const loading = ref(false)
const err = ref<string | null>(null)
const sdare = ref<SdareStatusView | null>(null)

async function loadSdare(): Promise<void> {
  loading.value = true
  err.value = null
  try {
    const doc = await api.riskLimits(props.accountId)
    if (doc.error) throw new Error(doc.error)
    sdare.value = doc.sdare ?? null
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
    void loadSdare()
  }
)

const modeLabel = computed(() => {
  const m = sdare.value?.control_mode
  if (m === 'active') return 'Active（统一实盘直通）'
  if (m === 'shadow_audit') return 'ShadowAudit（仅审计观测）'
  if (m === 'frozen') return 'Frozen（紧急冻结·回退L1）'
  if (m === 'rolled_back') return 'RolledBack（已回滚·回退L1）'
  return m ?? '—'
})

const modeClass = computed(() => {
  const m = sdare.value?.control_mode
  if (m === 'active') return 'border-up/40 bg-up/10 text-up'
  if (m === 'frozen' || m === 'rolled_back') return 'border-down/40 bg-down/10 text-down'
  return 'border-line bg-panel-2 text-muted-fg'
})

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
  return 'InsufficientSamples（样本不足）'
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
</script>

<template>
  <Card class="mt-3.5" dense>
    <CardHeader label="Adaptive Intelligence · 智能风险（SDARE 1.0）">
      <template #icon>
        <Brain />
      </template>
      <template #action>
        <div class="flex items-center gap-2">
          <span
            class="rounded-full border px-2 py-0.5 text-[10.5px] font-semibold"
            :class="modeClass"
          >
            {{ modeLabel }}
          </span>
          <Button variant="outline" size="sm" :disabled="loading" @click="loadSdare">
            <RefreshCw class="size-3" />刷新
          </Button>
        </div>
      </template>
    </CardHeader>

    <p v-if="err" class="mt-2 text-[11px] text-down">{{ err }}</p>

    <div v-else-if="sdare" class="mt-3 space-y-3.5">
      <!-- P0-3 未完成退出风险敞口 -->
      <div class="rounded-lg border border-line bg-panel-2/40 p-2.5">
        <div class="flex items-center justify-between text-[11px] font-semibold text-fg">
          <span class="flex items-center gap-1.5">
            <ShieldCheck class="size-3.5 text-primary" />
            未完成退出风险敞口（P0-3 ExitRiskState）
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
            持仓 Thesis / Alpha 健康度 / 流动性评估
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
                <th class="py-1 pr-2 text-right">Alpha衰减</th>
                <th class="py-1 pr-2 text-right">流动性</th>
                <th class="py-1 pr-2 text-right">置信度</th>
                <th class="py-1 pr-2">优先级</th>
                <th class="py-1">建议动作</th>
              </tr>
            </thead>
            <tbody class="divide-y divide-line/60">
              <tr v-for="pos in sdare.active_positions" :key="pos.position_id">
                <td class="py-1.5 pr-2 font-medium text-fg">{{ pos.position_id }}</td>
                <td class="py-1.5 pr-2" :class="thesisClass(pos.thesis_state)">
                  {{ thesisLabel(pos.thesis_state) }}
                </td>
                <td class="py-1.5 pr-2 text-muted-fg">{{ pos.regime }}</td>
                <td class="num py-1.5 pr-2 text-right">{{ pctFmt(pos.alpha_decay_score) }}</td>
                <td class="num py-1.5 pr-2 text-right">{{ pctFmt(pos.liquidity_score) }}</td>
                <td class="num py-1.5 pr-2 text-right">{{ pctFmt(pos.confidence) }}</td>
                <td class="py-1.5 pr-2 text-muted-fg">{{ pos.winning_priority ?? '—' }}</td>
                <td class="py-1.5 text-fg">{{ pos.recommended_action?.action ?? 'hold' }}</td>
              </tr>
            </tbody>
          </table>
        </div>
        <p v-else class="text-[11px] text-faint-fg">
          暂无活跃持仓的自适应风险评估记录；开仓并采集 EntryThesisSnapshot 后自动呈现。
        </p>
      </div>

      <!-- P0-4 四组反事实归因 -->
      <div class="rounded-lg border border-line bg-panel-2/30 p-2.5">
        <div class="flex flex-wrap items-center justify-between gap-2 text-[11px]">
          <span class="font-semibold text-fg">四组反事实归因（P0-4 Counterfactual Benchmark）</span>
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
        <div class="mb-1 text-[11px] font-semibold text-fg">最近风险仲裁审计（P0–P5）</div>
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
      正在等待内核返回 SDARE 1.0 状态…
    </p>
  </Card>
</template>
