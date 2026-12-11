<script setup lang="ts">
/**
 * 独立对冲工作台 — 集中管理标准 pair_* 档位、独立预算池、共享风控规则与单腿实时敞口。
 */
import { computed, onMounted, ref } from 'vue'
import { AlertTriangle, Layers, RefreshCw, Save } from 'lucide-vue-next'
import { api, type HedgeConfigDoc, type HedgeStatusDoc } from '@/api/client'
import { money, num } from '@/lib/format'
import Card from '@/components/ui/card/Card.vue'
import CardHeader from '@/components/ui/card/CardHeader.vue'
import Badge from '@/components/ui/badge/Badge.vue'
import Button from '@/components/ui/button/Button.vue'
import Switch from '@/components/ui/switch/Switch.vue'
import StatTile from '@/components/ui/stat/StatTile.vue'
import AlertBanner from '@/components/ui/alert/AlertBanner.vue'
import EmptyState from '@/components/ui/empty/EmptyState.vue'

const ALL_ASSETS = ['BTC', 'ETH', 'SOL', 'XRP'] as const

const PROFILE_META: Record<string, { title: string; subtitle: string; modeLabel: string }> = {
  pair_tight_5m_maker: {
    title: '激进贴盘档 (Tight)',
    subtitle: 'ask - 1 tick 挂单，成交率最高，适合深度好的主流币',
    modeLabel: 'mode=1',
  },
  pair_mid_5m_maker: {
    title: '均衡中间价档 (Mid)',
    subtitle: '盘口中间价挂单，兼顾成交率与安全边际（默认主力）',
    modeLabel: 'mode=2',
  },
  pair_passive_5m_maker: {
    title: '保守买一档 (Passive)',
    subtitle: '纯被动挂 best_bid，点差保护最强，适合高波动币种',
    modeLabel: 'mode=3',
  },
}

const loading = ref(false)
const saving = ref(false)
const togglingEnabled = ref(false)
const errorMsg = ref<string | null>(null)
const saveOkMsg = ref<string | null>(null)
const status = ref<HedgeStatusDoc | null>(null)

const draft = ref<HedgeConfigDoc>({
  version: 1,
  enabled: true,
  budgetUsd: '0',
  maxPositions: 0,
  maxPositionsPerAsset: 0,
  maxOrderNotionalUsd: '25',
  minLegPrice: '0.40',
  forceHedgeLegPrice: '0.20',
  forceHedgeSec: 90,
  maxPairCost: '0.975',
  panicTakerPairCost: '0',
  profiles: [
    { name: 'pair_tight_5m_maker', enabled: true, assets: 'BTC,ETH,SOL,XRP' },
    { name: 'pair_mid_5m_maker', enabled: true, assets: 'BTC,ETH,SOL,XRP' },
    { name: 'pair_passive_5m_maker', enabled: true, assets: 'BTC,ETH,SOL,XRP' },
  ],
})

async function refresh() {
  loading.value = true
  errorMsg.value = null
  try {
    const doc = await api.hedgeStatus()
    if (doc.error) {
      errorMsg.value = doc.error
      return
    }
    status.value = doc
    if (doc.config) {
      draft.value = {
        ...doc.config,
        budgetUsd: String(doc.config.budgetUsd ?? '0'),
        maxOrderNotionalUsd: String(doc.config.maxOrderNotionalUsd ?? '25'),
        minLegPrice: String(doc.config.minLegPrice ?? '0.40'),
        forceHedgeLegPrice: String(doc.config.forceHedgeLegPrice ?? '0.20'),
        maxPairCost: String(doc.config.maxPairCost ?? '0.975'),
        panicTakerPairCost: String(doc.config.panicTakerPairCost ?? '0'),
        profiles: doc.config.profiles.map((p) => ({ ...p })),
      }
    }
  } catch (e) {
    errorMsg.value = e instanceof Error ? e.message : String(e)
  } finally {
    loading.value = false
  }
}

async function saveConfig() {
  saving.value = true
  errorMsg.value = null
  saveOkMsg.value = null
  try {
    const res = await api.hedgeConfigSet(draft.value)
    if (res.error) {
      errorMsg.value = res.error
      return
    }
    saveOkMsg.value = '已保存并热推送到对冲引擎'
    await refresh()
  } catch (e) {
    errorMsg.value = e instanceof Error ? e.message : String(e)
  } finally {
    saving.value = false
  }
}

async function toggleMasterSwitch(next: boolean) {
  if (togglingEnabled.value) return
  const prev = draft.value.enabled
  draft.value.enabled = next
  togglingEnabled.value = true
  errorMsg.value = null
  try {
    const base = status.value?.config
    const payload: HedgeConfigDoc = base
      ? {
          ...base,
          budgetUsd: String(base.budgetUsd ?? '0'),
          maxOrderNotionalUsd: String(base.maxOrderNotionalUsd ?? '25'),
          minLegPrice: String(base.minLegPrice ?? '0.40'),
          forceHedgeLegPrice: String(base.forceHedgeLegPrice ?? '0.20'),
          maxPairCost: String(base.maxPairCost ?? '0.975'),
          panicTakerPairCost: String(base.panicTakerPairCost ?? '0'),
          profiles: base.profiles.map((p) => ({ ...p })),
          enabled: next,
        }
      : {
          ...draft.value,
          enabled: next,
          profiles: draft.value.profiles.map((p) => ({ ...p })),
        }
    const res = await api.hedgeConfigSet(payload)
    if (res.error) {
      draft.value.enabled = prev
      errorMsg.value = res.error
      return
    }
    if (status.value) {
      status.value.config = res
    }
  } catch (e) {
    draft.value.enabled = prev
    errorMsg.value = e instanceof Error ? e.message : String(e)
  } finally {
    togglingEnabled.value = false
  }
}

function profileAssetsSet(csv: string): Set<string> {
  return new Set(
    csv
      .split(',')
      .map((s) => s.trim().toUpperCase())
      .filter(Boolean),
  )
}

function toggleProfileAsset(profileIndex: number, asset: string) {
  const prof = draft.value.profiles[profileIndex]
  if (!prof) return
  const set = profileAssetsSet(prof.assets)
  if (set.has(asset)) {
    set.delete(asset)
  } else {
    set.add(asset)
  }
  prof.assets = ALL_ASSETS.filter((a) => set.has(a)).join(',')
}

const totalUsedUsd = computed(() => {
  if (!status.value) return 0
  return (Number(num(status.value.usedNotionalUsd)) || 0) + (Number(num(status.value.restingBuyNotionalUsd)) || 0)
})

const effectiveBudgetUsd = computed(() => {
  if (!status.value) return 0
  return Number(num(status.value.effectiveBudgetUsd)) || 0
})

const budgetPct = computed(() => {
  if (effectiveBudgetUsd.value <= 0) return '不限'
  return `${Math.min(100, (totalUsedUsd.value / effectiveBudgetUsd.value) * 100).toFixed(1)}%`
})

onMounted(() => {
  void refresh()
})
</script>

<template>
  <div class="space-y-4">
    <div class="flex flex-wrap items-center justify-between gap-3">
      <div>
        <h1 class="text-lg font-semibold tracking-tight flex items-center gap-2">
          <Layers class="h-5 w-5 text-accent" />
          对冲工作台
        </h1>
        <p class="text-xs text-muted mt-0.5">
          独立预算池、独立风控阈值与 3 档标准配对策略（与方向性策略额度物理隔离）
        </p>
      </div>
      <div class="flex items-center gap-2">
        <div class="flex items-center gap-2 rounded-lg border border-border bg-card px-3 py-1.5">
          <span class="text-xs text-muted">对冲总开关</span>
          <Switch
            :model-value="draft.enabled"
            :disabled="loading || togglingEnabled"
            aria-label="切换对冲总开关"
            @update:model-value="toggleMasterSwitch"
          />
        </div>
        <Button variant="ghost" size="sm" :disabled="loading" @click="refresh">
          <RefreshCw class="h-3.5 w-3.5 mr-1.5" :class="{ 'animate-spin': loading }" />
          刷新
        </Button>
        <Button variant="default" size="sm" :disabled="saving" @click="saveConfig">
          <Save class="h-3.5 w-3.5 mr-1.5" />
          {{ saving ? '保存中...' : '保存并生效' }}
        </Button>
      </div>
    </div>

    <AlertBanner v-if="errorMsg" tone="error" :title="errorMsg" />
    <AlertBanner v-if="saveOkMsg" tone="info" :title="saveOkMsg" />

    <div class="grid grid-cols-2 md:grid-cols-4 gap-3">
      <StatTile
        label="对冲已用预算"
        :value="money(totalUsedUsd)"
        :hint="effectiveBudgetUsd > 0 ? `独立上限 ${money(effectiveBudgetUsd)} (${budgetPct})` : '当前继承全局上限'"
      />
      <StatTile
        label="对冲持仓数"
        :value="String(status?.openPositionsCount ?? 0)"
        :hint="draft.maxPositions > 0 ? `独立上限 ${draft.maxPositions} 笔` : '继承全局持仓上限'"
      />
      <StatTile
        label="单腿强对冲红线"
        :value="draft.forceHedgeLegPrice"
        hint="单腿现价跌破此值立即 Taker 买入对称腿"
      />
      <StatTile
        label="未配对单腿"
        :value="String(status?.unpairedLegs.length ?? 0)"
        :tone="(status?.unpairedLegs.length ?? 0) > 0 ? 'gold' : 'up'"
        hint="实时监控单边裸露敞口"
      />
    </div>

    <div class="grid grid-cols-1 lg:grid-cols-2 gap-4">
      <Card>
        <CardHeader title="独立预算与风控阈值" subtitle="仅约束对冲策略池，不影响其他方向性策略" />
        <div class="p-4 grid grid-cols-2 gap-3 text-xs">
          <label class="space-y-1">
            <span class="text-muted block">对冲独立预算 (USD, 0=继承全局)</span>
            <input
              v-model="draft.budgetUsd"
              type="text"
              class="w-full rounded-md border border-border bg-bg px-2.5 py-1.5 font-mono tabular-nums"
            />
          </label>
          <label class="space-y-1">
            <span class="text-muted block">单笔下单上限 (USD, 0=继承全局)</span>
            <input
              v-model="draft.maxOrderNotionalUsd"
              type="text"
              class="w-full rounded-md border border-border bg-bg px-2.5 py-1.5 font-mono tabular-nums"
            />
          </label>
          <label class="space-y-1">
            <span class="text-muted block">最大并发持仓数 (0=继承全局)</span>
            <input
              v-model.number="draft.maxPositions"
              type="number"
              min="0"
              class="w-full rounded-md border border-border bg-bg px-2.5 py-1.5 font-mono tabular-nums"
            />
          </label>
          <label class="space-y-1">
            <span class="text-muted block">单币种最大持仓数 (0=继承全局)</span>
            <input
              v-model.number="draft.maxPositionsPerAsset"
              type="number"
              min="0"
              class="w-full rounded-md border border-border bg-bg px-2.5 py-1.5 font-mono tabular-nums"
            />
          </label>
          <label class="space-y-1">
            <span class="text-muted block">最低买入腿价 (禁止买低于此价)</span>
            <input
              v-model="draft.minLegPrice"
              type="text"
              class="w-full rounded-md border border-border bg-bg px-2.5 py-1.5 font-mono tabular-nums"
            />
          </label>
          <label class="space-y-1">
            <span class="text-muted block">单腿低价强对冲线</span>
            <input
              v-model="draft.forceHedgeLegPrice"
              type="text"
              class="w-full rounded-md border border-border bg-bg px-2.5 py-1.5 font-mono tabular-nums"
            />
          </label>
          <label class="space-y-1">
            <span class="text-muted block">尾盘强对冲窗口 (秒)</span>
            <input
              v-model.number="draft.forceHedgeSec"
              type="number"
              min="0"
              max="300"
              class="w-full rounded-md border border-border bg-bg px-2.5 py-1.5 font-mono tabular-nums"
            />
          </label>
          <label class="space-y-1">
            <span class="text-muted block">双腿最大配对成本 (A+B)</span>
            <input
              v-model="draft.maxPairCost"
              type="text"
              class="w-full rounded-md border border-border bg-bg px-2.5 py-1.5 font-mono tabular-nums"
            />
          </label>
          <label class="space-y-1 col-span-2">
            <span class="text-muted block">盘中合成成本强止损 (panic_taker_pair_cost, 0=关闭, 如 1.20)</span>
            <input
              v-model="draft.panicTakerPairCost"
              type="text"
              class="w-full rounded-md border border-border bg-bg px-2.5 py-1.5 font-mono tabular-nums"
            />
          </label>
        </div>
      </Card>

      <Card>
        <CardHeader title="标准对冲档位 (3 档)" subtitle="按报价风格启停并勾选覆盖币种，取代 10 个重复单币种包" />
        <div class="p-4 space-y-3">
          <div
            v-for="(prof, idx) in draft.profiles"
            :key="prof.name"
            class="rounded-lg border border-border bg-bg/50 p-3 space-y-2"
          >
            <div class="flex items-center justify-between gap-2">
              <div>
                <div class="text-sm font-medium flex items-center gap-2">
                  <span>{{ PROFILE_META[prof.name]?.title ?? prof.name }}</span>
                  <Badge tone="neutral">{{ PROFILE_META[prof.name]?.modeLabel ?? prof.name }}</Badge>
                </div>
                <p class="text-xs text-muted mt-0.5">
                  {{ PROFILE_META[prof.name]?.subtitle ?? prof.name }}
                </p>
              </div>
              <Switch v-model="prof.enabled" :aria-label="`启用 ${prof.name}`" />
            </div>
            <div class="flex flex-wrap items-center gap-1.5 pt-1">
              <span class="text-xs text-muted mr-1">覆盖币种:</span>
              <button
                v-for="asset in ALL_ASSETS"
                :key="asset"
                type="button"
                class="px-2 py-0.5 rounded text-xs font-mono border transition-colors"
                :class="
                  profileAssetsSet(prof.assets).has(asset)
                    ? 'border-accent bg-accent/15 text-accent font-medium'
                    : 'border-border text-muted hover:text-fg'
                "
                @click="toggleProfileAsset(idx, asset)"
              >
                {{ asset }}
              </button>
            </div>
          </div>
        </div>
      </Card>
    </div>

    <Card>
      <CardHeader title="未配对单腿实时监控" subtitle="一旦单腿现价跌破强对冲线或进入尾盘强对冲窗口，系统将自动补齐对称腿" />
      <div class="p-4">
        <EmptyState
          v-if="!status || status.unpairedLegs.length === 0"
          title="当前无未配对单腿敞口"
          description="所有对冲持仓均已双腿配对或尚无活跃对冲仓位。"
        />
        <div v-else class="overflow-x-auto">
          <table class="w-full text-xs">
            <thead>
              <tr class="border-b border-border text-left text-muted">
                <th class="py-2 pr-3">账户</th>
                <th class="py-2 pr-3">策略档位</th>
                <th class="py-2 pr-3">币种 / 方向</th>
                <th class="py-2 pr-3 text-right">持仓份额</th>
                <th class="py-2 pr-3 text-right">开仓均价</th>
                <th class="py-2 pr-3 text-right">当前买一</th>
                <th class="py-2 text-right">状态</th>
              </tr>
            </thead>
            <tbody>
              <tr
                v-for="(leg, i) in status.unpairedLegs"
                :key="`${leg.accountId}-${leg.conditionId}-${i}`"
                class="border-b border-border/50"
              >
                <td class="py-2 pr-3 font-mono">{{ leg.accountId }}</td>
                <td class="py-2 pr-3 font-mono">{{ leg.strategy }}</td>
                <td class="py-2 pr-3 font-medium">{{ leg.asset }} {{ leg.direction.toUpperCase() }}</td>
                <td class="py-2 pr-3 text-right font-mono tabular-nums">{{ leg.shares }}</td>
                <td class="py-2 pr-3 text-right font-mono tabular-nums">{{ leg.entryPrice }}</td>
                <td class="py-2 pr-3 text-right font-mono tabular-nums">{{ leg.currentPrice ?? '--' }}</td>
                <td class="py-2 text-right">
                  <Badge :tone="leg.nearForceHedge ? 'warn' : 'neutral'">
                    <AlertTriangle v-if="leg.nearForceHedge" class="h-3 w-3 mr-1 inline" />
                    {{ leg.nearForceHedge ? '接近强对冲线' : '等待配对' }}
                  </Badge>
                </td>
              </tr>
            </tbody>
          </table>
        </div>
      </div>
    </Card>
  </div>
</template>
