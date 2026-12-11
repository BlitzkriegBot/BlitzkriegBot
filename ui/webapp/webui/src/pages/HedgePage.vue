<script setup lang="ts">
/**
 * 独立对冲工作台 — 对齐 ArbitragePage 的结构、视觉语言与实时心跳体验，
 * 集中管理标准 pair_* 档位、独立预算池、共享风控阈值、未配对单腿敞口、
 * 实时对冲挂单以及自动合并后的历史配对成交。
 */
import { computed, onMounted, ref, watch } from 'vue'
import {
  Activity,
  AlertTriangle,
  CheckCircle2,
  Layers,
  RefreshCw,
  ShieldAlert,
  ShieldCheck,
  SlidersHorizontal,
  XCircle,
} from 'lucide-vue-next'
import {
  api,
  type HedgeConfigDoc,
  type HedgeStatusDoc,
  type OrderRow,
  type TradeRow,
} from '@/api/client'
import { usePanelStore } from '@/stores/panel'
import { clockTime, money, num, signedMoney } from '@/lib/format'
import { collapsePairTrades, isKnownPnl, newestFirst, winLossFlat } from '@/lib/trades'
import { filterByAccount, filterByVenue } from '@/lib/account-filter'
import Card from '@/components/ui/card/Card.vue'
import CardHeader from '@/components/ui/card/CardHeader.vue'
import Badge from '@/components/ui/badge/Badge.vue'
import Button from '@/components/ui/button/Button.vue'
import Switch from '@/components/ui/switch/Switch.vue'
import StatTile from '@/components/ui/stat/StatTile.vue'
import EmptyState from '@/components/ui/empty/EmptyState.vue'
import AlertBanner from '@/components/ui/alert/AlertBanner.vue'
import RollingNumber from '@/components/ui/roll/RollingNumber.vue'
import SegmentedControl from '@/components/ui/segmented/SegmentedControl.vue'
import HedgeConfigDialog from '@/components/HedgeConfigDialog.vue'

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

const DEFAULT_CONFIG: HedgeConfigDoc = {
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
  regimeGateEnabled: true,
  regimeCooldownSec: 90,
  profiles: [
    { name: 'pair_tight_5m_maker', enabled: true, assets: 'BTC,ETH,SOL,XRP' },
    { name: 'pair_mid_5m_maker', enabled: true, assets: 'BTC,ETH,SOL,XRP' },
    { name: 'pair_passive_5m_maker', enabled: true, assets: 'BTC,ETH,SOL,XRP' },
  ],
}

const store = usePanelStore()

const status = ref<HedgeStatusDoc | null>(null)
const loading = ref(true)
const mutating = ref(false)
const error = ref<string | null>(null)
const flash = ref<{ tone: 'info' | 'error'; msg: string } | null>(null)
const dialogOpen = ref(false)

type ActivityTab = 'unpaired' | 'orders' | 'trades'
const activityTab = ref<ActivityTab>('unpaired')

function normalizeConfig(raw: HedgeConfigDoc | null | undefined): HedgeConfigDoc {
  const base = raw ?? DEFAULT_CONFIG
  return {
    ...base,
    budgetUsd: String(base.budgetUsd ?? '0'),
    maxOrderNotionalUsd: String(base.maxOrderNotionalUsd ?? '25'),
    minLegPrice: String(base.minLegPrice ?? '0.40'),
    forceHedgeLegPrice: String(base.forceHedgeLegPrice ?? '0.20'),
    maxPairCost: String(base.maxPairCost ?? '0.975'),
    panicTakerPairCost: String(base.panicTakerPairCost ?? '0'),
    regimeGateEnabled: base.regimeGateEnabled ?? true,
    regimeCooldownSec: Number(base.regimeCooldownSec ?? 90) || 90,
    profiles: (base.profiles ?? DEFAULT_CONFIG.profiles).map((p) => ({ ...p })),
  }
}

async function loadStatus(silent = false): Promise<void> {
  if (!silent) loading.value = true
  try {
    const doc = await api.hedgeStatus()
    if (doc.error) {
      error.value = doc.error
    } else {
      status.value = {
        ...doc,
        config: normalizeConfig(doc.config),
      }
      error.value = null
    }
  } catch (e) {
    error.value = e instanceof Error ? e.message : String(e)
  } finally {
    loading.value = false
  }
}

// Follow the shell's live SSE / poll heartbeat instead of running a page-local timer.
watch(
  () => store.lastUpdated,
  () => {
    void loadStatus(true)
  },
)
onMounted(() => {
  void loadStatus()
})

const cfg = computed<HedgeConfigDoc>(() => normalizeConfig(status.value?.config))

function profileAssetsSet(csv: string): Set<string> {
  return new Set(
    csv
      .split(',')
      .map((s) => s.trim().toUpperCase())
      .filter(Boolean),
  )
}

const enabledProfileCount = computed(() => cfg.value.profiles.filter((p) => p.enabled).length)

const activeAssets = computed<string[]>(() => {
  const union = new Set<string>()
  for (const p of cfg.value.profiles) {
    if (!p.enabled) continue
    for (const a of profileAssetsSet(p.assets)) union.add(a)
  }
  return ALL_ASSETS.filter((a) => union.has(a))
})

const unpairedLegs = computed(() => status.value?.unpairedLegs ?? [])
const nearForceHedgeCount = computed(() => unpairedLegs.value.filter((l) => l.nearForceHedge).length)
const regime = computed(() => status.value?.regime ?? null)

const regimeBadge = computed<{ label: string; variant: 'up' | 'gold' | 'down' | 'outline' }>(() => {
  if (!(cfg.value.regimeGateEnabled ?? true)) return { label: '门禁已关闭', variant: 'outline' }
  const st = regime.value?.state ?? 'chop'
  if (st === 'trend_shock') return { label: '单边休眠 · TREND SHOCK', variant: 'down' }
  if (st === 'transition') return { label: '趋势预警 · TRANSITION', variant: 'gold' }
  return { label: '震荡可做 · CHOP', variant: 'up' }
})

const syncDirectionLabel = computed(() => {
  const d = regime.value?.syncDirection ?? 'neutral'
  if (d === 'up') return '同向上冲'
  if (d === 'down') return '同向下杀'
  return '无单边共振'
})

const stateBadge = computed<{ label: string; variant: 'up' | 'gold' | 'outline' | 'down' }>(() => {
  if (!status.value) return { label: '读取中', variant: 'outline' }
  if (!cfg.value.enabled) return { label: '已暂停', variant: 'outline' }
  if (enabledProfileCount.value === 0) return { label: '无启用档位', variant: 'gold' }
  if ((cfg.value.regimeGateEnabled ?? true) && regime.value?.state === 'trend_shock') {
    return { label: '单边休眠', variant: 'down' }
  }
  if (nearForceHedgeCount.value > 0) return { label: '接近强对冲', variant: 'gold' }
  if ((cfg.value.regimeGateEnabled ?? true) && regime.value?.state === 'transition') {
    return { label: '趋势预警', variant: 'gold' }
  }
  return { label: '对冲运行中', variant: 'up' }
})

const warningMessage = computed<string | null>(() => {
  if (!status.value) return null
  if (!cfg.value.enabled) return '对冲总开关已关闭，系统暂停新开对冲仓位（已有持仓仍由风控兜底）。'
  if (enabledProfileCount.value === 0) return '当前未启用任何标准对冲档位，请在下方开启至少 1 档。'
  if (nearForceHedgeCount.value > 0) {
    return `当前有 ${nearForceHedgeCount.value} 笔未配对单腿接近强对冲线，系统将按阈值自动补齐对称腿。`
  }
  return null
})

// ── 预算与持仓读数 ──────────────────────────────────────────────────────────
const totalUsedUsd = computed(() => {
  if (!status.value) return 0
  return (Number(status.value.usedNotionalUsd) || 0) + (Number(status.value.restingBuyNotionalUsd) || 0)
})

const restingBuyUsd = computed(() => Number(status.value?.restingBuyNotionalUsd ?? 0) || 0)
const effectiveBudgetUsd = computed(() => Number(status.value?.effectiveBudgetUsd ?? 0) || 0)

const budgetPctLabel = computed(() => {
  if (effectiveBudgetUsd.value <= 0) return '不限'
  return `${Math.min(100, (totalUsedUsd.value / effectiveBudgetUsd.value) * 100).toFixed(1)}%`
})

const panicCostNum = computed(() => Number(cfg.value.panicTakerPairCost ?? 0) || 0)

// ── 实时 pair_* 挂单与历史配对成交（按当前账户 + venue 过滤）────────────────
function isPairStrategy(name: string | undefined): boolean {
  return typeof name === 'string' && name.startsWith('pair_')
}

const pairOrders = computed<OrderRow[]>(() => {
  const raw = ((store.snapshot as unknown as { orders?: OrderRow[] } | null)?.orders ?? [])
    .filter((o) => isPairStrategy(o.strategy))
    .filter((o) => o.status === 'LIVE' || o.status === 'PARTIALLY_FILLED' || o.status === 'PENDING')
  const acct = store.activeAccount ? filterByAccount(raw, store.activeAccount).rows : raw
  return store.activeAccount
    ? filterByVenue(acct, store.activeAccountVenue).rows
    : acct
})

const pairHistoryRows = computed<TradeRow[]>(() => {
  const raw = store.fullHistoryRows.filter((t) => isPairStrategy(t.strategy))
  const acct = store.activeAccount ? filterByAccount(raw, store.activeAccount).rows : raw
  const scoped = store.activeAccount
    ? filterByVenue(acct, store.activeAccountVenue).rows
    : acct
  return newestFirst(collapsePairTrades(scoped))
})

const pairStats = computed(() => {
  const rows = pairHistoryRows.value
  const known = rows.filter(isKnownPnl)
  const netPnl = known.reduce((s, r) => s + Number(r.netPnlUsd), 0)
  const { wins, losses } = winLossFlat(known)
  const decided = wins + losses
  const winRate = decided > 0 ? (wins / decided) * 100 : null
  return { netPnl, wins, losses, total: rows.length, winRate }
})

// ── 即时配置写入（总开关 / 档位开关 / 币种切换）─────────────────────────────
async function commitConfig(next: HedgeConfigDoc, okMsg: string): Promise<void> {
  if (mutating.value) return
  mutating.value = true
  flash.value = null
  try {
    const res = await api.hedgeConfigSet(next)
    if (res.error) throw new Error(res.error)
    if (status.value) {
      status.value = { ...status.value, config: normalizeConfig(res) }
    }
    flash.value = { tone: 'info', msg: okMsg }
    void loadStatus(true)
  } catch (e) {
    flash.value = { tone: 'error', msg: `更新对冲配置失败：${e instanceof Error ? e.message : String(e)}` }
  } finally {
    mutating.value = false
  }
}

async function toggleMasterSwitch(next: boolean): Promise<void> {
  const payload = normalizeConfig(cfg.value)
  payload.enabled = next
  await commitConfig(payload, next ? '已开启对冲总开关并热推送到引擎。' : '已暂停对冲总开关。')
}

async function toggleRegimeGate(next: boolean): Promise<void> {
  const payload = normalizeConfig(cfg.value)
  payload.regimeGateEnabled = next
  await commitConfig(
    payload,
    next ? '已开启对冲市场形态门禁（单边趋势自动休眠）。' : '已关闭对冲市场形态门禁。',
  )
}

async function toggleProfileEnabled(profileName: string, next: boolean): Promise<void> {
  const payload = normalizeConfig(cfg.value)
  payload.profiles = payload.profiles.map((p) =>
    p.name === profileName ? { ...p, enabled: next } : p,
  )
  const label = PROFILE_META[profileName]?.title ?? profileName
  await commitConfig(payload, `${label}已${next ? '启用' : '停用'}并热生效。`)
}

async function toggleProfileAsset(profileName: string, asset: string): Promise<void> {
  const payload = normalizeConfig(cfg.value)
  payload.profiles = payload.profiles.map((p) => {
    if (p.name !== profileName) return p
    const set = profileAssetsSet(p.assets)
    if (set.has(asset)) set.delete(asset)
    else set.add(asset)
    return { ...p, assets: ALL_ASSETS.filter((a) => set.has(a)).join(',') }
  })
  const label = PROFILE_META[profileName]?.title ?? profileName
  await commitConfig(payload, `${label}覆盖币种已更新并热生效。`)
}

function onDialogSaved(doc: HedgeConfigDoc): void {
  if (status.value) {
    status.value = { ...status.value, config: normalizeConfig(doc) }
  }
  flash.value = { tone: 'info', msg: '对冲预算与风控参数已保存并热推送到引擎。' }
  void loadStatus(true)
}

function formatCents(v: string | number | null | undefined): string {
  if (v == null || v === '') return '—'
  const n = Number(v)
  if (!Number.isFinite(n)) return '—'
  return `${(n * 100).toFixed(1)}¢`
}
</script>

<template>
  <div class="rise-in space-y-3.5">
    <AlertBanner
      v-if="error"
      tone="error"
      title="对冲状态读取失败"
    >
      {{ error }}
    </AlertBanner>

    <AlertBanner
      v-if="flash"
      :tone="flash.tone"
      title="对冲操作回执"
      dismissible
      @dismiss="flash = null"
    >
      {{ flash.msg }}
    </AlertBanner>

    <!-- 顶部状态与控制条 -->
    <Card dense>
      <CardHeader label="对冲工作台">
        <template #action>
          <div class="flex flex-wrap items-center gap-2">
            <Badge :variant="stateBadge.variant" dot>
              {{ stateBadge.label }}
            </Badge>
            <Badge variant="gold">
              <Layers class="mr-1 size-3" />{{ enabledProfileCount }}/{{ cfg.profiles.length }} 档启用
            </Badge>
            <div class="flex items-center gap-2 rounded-md border border-line bg-panel-2 px-2.5 py-1">
              <span class="text-[12px] text-muted-fg">对冲总开关</span>
              <Switch
                :model-value="cfg.enabled"
                :disabled="loading || mutating"
                aria-label="切换对冲总开关"
                @update:model-value="toggleMasterSwitch"
              />
            </div>
            <Button variant="gold" size="sm" :disabled="loading" @click="dialogOpen = true">
              <SlidersHorizontal class="size-3.5" />修改对冲参数
            </Button>
            <Button variant="ghost" size="icon-sm" title="刷新实时状态" @click="loadStatus()">
              <RefreshCw class="size-3.5" :class="loading && 'animate-spin'" />
            </Button>
          </div>
        </template>
      </CardHeader>

      <div class="flex flex-wrap items-center gap-x-4 gap-y-2 rounded-lg border border-line bg-panel-2 px-3 py-2.5 text-[13px]">
        <div class="flex items-center gap-1.5">
          <span class="label-micro">独立预算</span>
          <span class="num font-semibold">{{ effectiveBudgetUsd > 0 ? money(effectiveBudgetUsd) : '继承全局' }}</span>
        </div>
        <div class="flex items-center gap-1.5">
          <span class="label-micro">单笔上限</span>
          <span class="num font-semibold">{{ Number(cfg.maxOrderNotionalUsd) > 0 ? money(Number(cfg.maxOrderNotionalUsd)) : '继承全局' }}</span>
        </div>
        <div class="flex items-center gap-1.5">
          <span class="label-micro">最大配对成本</span>
          <span class="num font-semibold">{{ cfg.maxPairCost }}</span>
        </div>
        <div class="flex items-center gap-1.5">
          <span class="label-micro">强对冲线 / 尾盘</span>
          <span class="num font-semibold">{{ cfg.forceHedgeLegPrice }} / {{ cfg.forceHedgeSec }}s</span>
        </div>
        <div class="flex items-center gap-1.5">
          <span class="label-micro">盘中强止损</span>
          <span class="num font-semibold">{{ panicCostNum > 0 ? cfg.panicTakerPairCost : '关闭' }}</span>
        </div>
        <div class="ml-auto flex flex-wrap items-center gap-1.5">
          <span class="label-micro">覆盖币种</span>
          <template v-if="activeAssets.length">
            <Badge v-for="asset in activeAssets" :key="asset" variant="outline">{{ asset }}</Badge>
          </template>
          <span v-else class="text-[12px] text-faint-fg">无</span>
        </div>
      </div>
    </Card>

    <!-- 4 张核心合并 KPI -->
    <div class="grid gap-3.5 sm:grid-cols-2 xl:grid-cols-4">
      <StatTile
        label="对冲合并净盈亏"
        :value="signedMoney(pairStats.netPnl)"
        :tone="pairStats.netPnl >= 0 ? 'up' : 'down'"
      >
        <template #sub>
          胜 <span class="font-semibold text-up"><RollingNumber :value="pairStats.wins" /></span>
          · 负 <span class="font-semibold text-down"><RollingNumber :value="pairStats.losses" /></span>
          <template v-if="pairStats.winRate !== null">
            · 胜率 <span class="num font-semibold">{{ pairStats.winRate.toFixed(1) }}%</span>
          </template>
          · 共 <RollingNumber :value="pairStats.total" /> 笔
        </template>
      </StatTile>

      <StatTile label="对冲已用预算" :value="money(totalUsedUsd)" tone="gold">
        <template #sub>
          <span class="figures">
            {{
              effectiveBudgetUsd > 0
                ? `独立上限 ${money(effectiveBudgetUsd)} (${budgetPctLabel}) · 挂单 ${money(restingBuyUsd)}`
                : `继承全局上限 · 挂单占用 ${money(restingBuyUsd)}`
            }}
          </span>
        </template>
      </StatTile>

      <StatTile label="活跃对冲持仓" :value="num(status?.openPositionsCount ?? 0)">
        <template #sub>
          <span class="figures">
            {{
              cfg.maxPositions > 0
                ? `并发上限 ${cfg.maxPositions} 笔 · 最低腿价 ${cfg.minLegPrice}`
                : `继承全局上限 · 最低腿价 ${cfg.minLegPrice}`
            }}
          </span>
        </template>
      </StatTile>

      <StatTile
        label="未配对单腿敞口"
        :value="num(unpairedLegs.length)"
        :tone="nearForceHedgeCount > 0 ? 'down' : unpairedLegs.length > 0 ? 'gold' : 'up'"
      >
        <template #sub>
          <span class="figures">
            {{
              nearForceHedgeCount > 0
                ? `${nearForceHedgeCount} 笔接近强对冲线 (${cfg.forceHedgeLegPrice})`
                : unpairedLegs.length > 0
                  ? '实时监控中，等待对称腿配对'
                  : '所有对冲仓位均已双腿配对'
            }}
          </span>
        </template>
      </StatTile>
    </div>

    <!-- 市场形态与趋势门禁（与智能路由同构：震荡开仓 / 单边休眠） -->
    <Card dense>
      <CardHeader label="市场形态门禁 (Market Regime)">
        <template #action>
          <div class="flex flex-wrap items-center gap-2">
            <Badge :variant="regimeBadge.variant" dot>
              {{ regimeBadge.label }}
            </Badge>
            <div class="flex items-center gap-2 rounded-md border border-line bg-panel-2 px-2.5 py-1">
              <span class="text-[12px] text-muted-fg">自动形态过滤</span>
              <Switch
                :model-value="cfg.regimeGateEnabled ?? true"
                :disabled="loading || mutating"
                aria-label="切换对冲市场形态门禁"
                @update:model-value="toggleRegimeGate"
              />
            </div>
          </div>
        </template>
      </CardHeader>

      <div class="flex flex-wrap items-center gap-x-5 gap-y-2 rounded-lg border border-line bg-panel-2 px-3 py-2 text-[12.5px]">
        <div class="flex items-center gap-1.5">
          <ShieldAlert v-if="regime?.state === 'trend_shock'" class="size-3.5 text-down" />
          <Activity v-else-if="regime?.state === 'transition'" class="size-3.5 text-primary" />
          <ShieldCheck v-else class="size-3.5 text-up" />
          <span class="font-medium">{{ regime?.reason || '等待现货行情流建仓建模…' }}</span>
        </div>
        <div class="ml-auto flex flex-wrap items-center gap-x-4 gap-y-1 text-[12px] text-muted-fg">
          <span class="figures">
            跨币共振
            <strong class="text-fg">{{ regime?.syncCount ?? 0 }}/{{ regime?.trackedAssets ?? 0 }}</strong>
            ({{ syncDirectionLabel }})
          </span>
          <span v-if="(regime?.cooldownRemainingSec ?? 0) > 0" class="figures text-down">
            休眠剩余 <strong>{{ regime?.cooldownRemainingSec }}s</strong>
          </span>
          <span v-else class="figures">
            冷却窗口 <strong class="text-fg">{{ cfg.regimeCooldownSec ?? 90 }}s</strong>
          </span>
          <span class="figures">
            已拦截开仓 <strong class="text-fg"><RollingNumber :value="regime?.blockedEntries ?? 0" /></strong>
          </span>
          <span class="figures">
            趋势撤单 <strong class="text-fg"><RollingNumber :value="regime?.cancelledResting ?? 0" /></strong>
          </span>
        </div>
      </div>

      <div v-if="regime?.assets?.length" class="mt-2.5 grid gap-2 sm:grid-cols-2 lg:grid-cols-4">
        <div
          v-for="a in regime.assets"
          :key="a.asset"
          class="flex items-center justify-between rounded-lg border px-2.5 py-2 text-[12px]"
          :class="
            a.blocked
              ? 'border-down/40 bg-down/5'
              : a.caution
                ? 'border-primary/40 bg-primary/5'
                : 'border-line bg-panel-2'
          "
        >
          <div>
            <div class="flex items-center gap-1.5">
              <span class="font-semibold">{{ a.asset }}</span>
              <Badge :variant="a.blocked ? 'down' : a.caution ? 'gold' : 'up'">
                {{ a.blocked ? '拦截' : a.caution ? '预警' : '震荡' }}
              </Badge>
            </div>
            <div class="mt-1 text-[11px] text-muted-fg figures">
              ER30 {{ a.er30s.toFixed(2) }} · ER60 {{ a.er60s.toFixed(2) }}
            </div>
          </div>
          <div class="text-right figures">
            <div
              class="font-semibold"
              :class="a.ret30sBps > 0 ? 'text-up' : a.ret30sBps < 0 ? 'text-down' : 'text-muted-fg'"
            >
              {{ a.ret30sBps >= 0 ? '+' : '' }}{{ a.ret30sBps.toFixed(1) }}bp
            </div>
            <div class="text-[11px] text-faint-fg">
              60s {{ a.ret60sBps >= 0 ? '+' : '' }}{{ a.ret60sBps.toFixed(1) }}bp
            </div>
          </div>
        </div>
      </div>
    </Card>

    <!-- 标准对冲档位与运行状态（3 列卡片） -->
    <Card dense>
      <CardHeader label="标准对冲档位与运行状态">
        <template #action>
          <Badge :variant="cfg.enabled && enabledProfileCount > 0 ? 'up' : 'gold'" dot>
            {{
              !cfg.enabled
                ? '总开关已暂停'
                : enabledProfileCount > 0
                  ? `${enabledProfileCount} 档运行中 · 点击即时生效`
                  : '无启用档位'
            }}
          </Badge>
        </template>
      </CardHeader>

      <AlertBanner
        v-if="warningMessage"
        tone="warn"
        class="mb-3"
        title="对冲运行提示"
      >
        {{ warningMessage }}
      </AlertBanner>

      <div class="grid gap-2.5 sm:grid-cols-2 lg:grid-cols-3">
        <div
          v-for="prof in cfg.profiles"
          :key="prof.name"
          class="flex flex-col justify-between gap-2.5 rounded-lg border border-line bg-panel-2 px-3 py-2.5"
        >
          <div class="flex items-start gap-2.5">
            <CheckCircle2 v-if="cfg.enabled && prof.enabled" class="mt-0.5 size-4 shrink-0 text-up" />
            <XCircle v-else class="mt-0.5 size-4 shrink-0 text-faint-fg" />
            <div class="min-w-0 flex-1">
              <div class="flex items-center gap-1.5">
                <span class="truncate text-[12.5px] font-semibold">
                  {{ PROFILE_META[prof.name]?.title ?? prof.name }}
                </span>
                <Badge variant="outline" class="shrink-0">
                  {{ PROFILE_META[prof.name]?.modeLabel ?? prof.name }}
                </Badge>
              </div>
              <p class="mt-0.5 text-[11.5px] text-muted-fg">
                {{ PROFILE_META[prof.name]?.subtitle ?? prof.name }}
              </p>
            </div>
            <Switch
              :model-value="prof.enabled"
              :disabled="loading || mutating"
              :aria-label="`切换 ${prof.name}`"
              @update:model-value="(v: boolean) => toggleProfileEnabled(prof.name, v)"
            />
          </div>

          <div class="flex flex-wrap items-center gap-1.5 border-t border-line/70 pt-2">
            <span class="label-micro mr-1">币种</span>
            <button
              v-for="asset in ALL_ASSETS"
              :key="asset"
              type="button"
              :disabled="loading || mutating"
              class="rounded border px-2 py-0.5 text-[11.5px] font-semibold transition-colors disabled:opacity-50"
              :class="
                profileAssetsSet(prof.assets).has(asset)
                  ? 'border-primary/55 bg-primary/10 text-fg'
                  : 'border-line text-muted-fg hover:text-fg'
              "
              @click="toggleProfileAsset(prof.name, asset)"
            >
              {{ asset }}
            </button>
          </div>
        </div>
      </div>
    </Card>

    <!-- 未配对单腿 / 对冲挂单 / 历史配对成交 -->
    <Card dense>
      <CardHeader label="对冲敞口、挂单与配对记录">
        <template #action>
          <SegmentedControl
            v-model="activityTab"
            size="sm"
            :segments="[
              { id: 'unpaired', label: '未配对单腿', badge: unpairedLegs.length },
              { id: 'orders', label: '对冲挂单', badge: pairOrders.length },
              { id: 'trades', label: '历史配对成交', badge: pairHistoryRows.length },
            ]"
          />
        </template>
      </CardHeader>

      <!-- 未配对单腿 -->
      <template v-if="activityTab === 'unpaired'">
        <div v-if="unpairedLegs.length" class="-mx-2 overflow-x-auto">
          <table class="w-full min-w-[740px] text-[13px]">
            <thead>
              <tr class="text-left">
                <th class="label-micro px-2 pb-2">账户</th>
                <th class="label-micro px-2 pb-2">策略档位</th>
                <th class="label-micro px-2 pb-2">标的 / 方向</th>
                <th class="label-micro px-2 pb-2 text-right">持仓份额</th>
                <th class="label-micro px-2 pb-2 text-right">开仓均价</th>
                <th class="label-micro px-2 pb-2 text-right">当前买一</th>
                <th class="label-micro px-2 pb-2 text-right">状态</th>
              </tr>
            </thead>
            <tbody>
              <tr
                v-for="(leg, i) in unpairedLegs"
                :key="`${leg.accountId}-${leg.conditionId}-${i}`"
                class="border-t border-line hover:bg-panel-2"
              >
                <td class="px-2 py-2.5 font-semibold">{{ leg.accountId }}</td>
                <td class="px-2 py-2.5 num text-muted-fg">{{ leg.strategy }}</td>
                <td class="px-2 py-2.5 font-semibold">
                  {{ leg.asset }}
                  <span class="ml-1 uppercase text-[11.5px] font-normal text-muted-fg">{{ leg.direction }}</span>
                </td>
                <td class="px-2 py-2.5 text-right num">{{ leg.shares }}</td>
                <td class="px-2 py-2.5 text-right num">{{ formatCents(leg.entryPrice) }}</td>
                <td class="px-2 py-2.5 text-right num">{{ formatCents(leg.currentPrice) }}</td>
                <td class="px-2 py-2.5 text-right">
                  <Badge :variant="leg.nearForceHedge ? 'down' : 'gold'">
                    <AlertTriangle v-if="leg.nearForceHedge" class="mr-1 size-3" />
                    {{ leg.nearForceHedge ? '接近强对冲线' : '等待配对' }}
                  </Badge>
                </td>
              </tr>
            </tbody>
          </table>
        </div>
        <EmptyState
          v-else
          :loading="loading"
          text="当前无未配对单腿敞口"
          hint="所有对冲持仓均已双腿配对或尚无活跃对冲仓位；一旦单腿跌破强对冲线或进入尾盘窗口，系统会自动补齐对称腿。"
        />
      </template>

      <!-- 对冲挂单 -->
      <template v-else-if="activityTab === 'orders'">
        <div v-if="pairOrders.length" class="-mx-2 overflow-x-auto">
          <table class="w-full min-w-[760px] text-[13px]">
            <thead>
              <tr class="text-left">
                <th class="label-micro px-2 pb-2">策略档位</th>
                <th class="label-micro px-2 pb-2">标的</th>
                <th class="label-micro px-2 pb-2">方向</th>
                <th class="label-micro px-2 pb-2 text-right">挂单价</th>
                <th class="label-micro px-2 pb-2 text-right">成交 / 委托</th>
                <th class="label-micro px-2 pb-2">状态</th>
                <th class="label-micro px-2 pb-2 text-right">提交时间</th>
              </tr>
            </thead>
            <tbody>
              <tr
                v-for="o in pairOrders"
                :key="o.orderId"
                class="border-t border-line hover:bg-panel-2"
              >
                <td class="px-2 py-2 num font-semibold">{{ o.strategy }}</td>
                <td class="px-2 py-2">{{ o.asset }}</td>
                <td class="px-2 py-2 uppercase text-muted-fg">{{ o.side }} {{ o.direction }}</td>
                <td class="px-2 py-2 text-right num">{{ formatCents(o.price) }}</td>
                <td class="px-2 py-2 text-right num">{{ o.filledSize }} / {{ o.size }}</td>
                <td class="px-2 py-2"><Badge variant="outline">{{ o.status }}</Badge></td>
                <td class="px-2 py-2 text-right num text-faint-fg">
                  {{ o.submittedAtMs ? clockTime(o.submittedAtMs) : '—' }}
                </td>
              </tr>
            </tbody>
          </table>
        </div>
        <EmptyState
          v-else
          text="当前无活跃对冲挂单"
          hint="标准 pair_* 档位发出的买单和补齐单会实时聚合展示在此。"
        />
      </template>

      <!-- 历史配对成交 -->
      <template v-else>
        <div v-if="pairHistoryRows.length" class="-mx-2 overflow-x-auto">
          <table class="w-full min-w-[820px] text-[13px]">
            <thead>
              <tr class="text-left">
                <th class="label-micro px-2 pb-2">策略档位</th>
                <th class="label-micro px-2 pb-2">标的</th>
                <th class="label-micro px-2 pb-2">方向</th>
                <th class="label-micro px-2 pb-2 text-right">入场 / 结算</th>
                <th class="label-micro px-2 pb-2 text-right">配对份额</th>
                <th class="label-micro px-2 pb-2 text-right">净盈亏</th>
                <th class="label-micro px-2 pb-2 text-right">平仓时间</th>
              </tr>
            </thead>
            <tbody>
              <tr
                v-for="t in pairHistoryRows"
                :key="`${t.id}-${t.exitTime ?? t.entryTime ?? 0}`"
                class="border-t border-line hover:bg-panel-2"
                :title="t.pairBreakdown"
              >
                <td class="px-2 py-2 num font-semibold">{{ t.strategy }}</td>
                <td class="px-2 py-2">{{ t.asset }}</td>
                <td class="px-2 py-2">
                  <Badge v-if="t.direction === 'pair'" variant="gold">
                    PAIR{{ t.pairLegCount ? ` · ${t.pairLegCount}腿` : '' }}
                  </Badge>
                  <span v-else class="uppercase text-muted-fg">{{ t.direction }}</span>
                </td>
                <td class="px-2 py-2 text-right num">
                  {{ Number(t.entryPrice).toFixed(3) }} → {{ Number(t.exitPrice).toFixed(3) }}
                </td>
                <td class="px-2 py-2 text-right num">{{ Number(t.shares).toFixed(2) }}</td>
                <td
                  class="px-2 py-2 text-right num font-semibold"
                  :class="isKnownPnl(t) ? (Number(t.netPnlUsd) >= 0 ? 'text-up' : 'text-down') : 'text-faint-fg'"
                >
                  {{ isKnownPnl(t) ? signedMoney(t.netPnlUsd) : '—' }}
                </td>
                <td class="px-2 py-2 text-right num text-faint-fg">
                  {{ t.exitTime ? clockTime(t.exitTime) : '—' }}
                </td>
              </tr>
            </tbody>
          </table>
        </div>
        <EmptyState
          v-else
          text="暂无对冲历史成交"
          hint="pair_* 策略完成双腿 merge 或到期结算后，自动合并后的配对成本与真实净盈亏会展示在此。"
        />
      </template>
    </Card>

    <HedgeConfigDialog
      v-model:open="dialogOpen"
      :config="cfg"
      @saved="onDialogSaved"
    />
  </div>
</template>
