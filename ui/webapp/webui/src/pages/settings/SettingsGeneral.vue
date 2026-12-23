<script setup lang="ts">
/**
 * 设置 · 通用 —— 会话与访问 token（探测 / 掩码 / 复制），轮次时间周期
 * （next_session 切换 5m/15m/1h/4h/日轮），交易环境重置（issue 458：确认词门，
 * 停策略/撤挂单/清记录/复原 seed 一次完成），外观与刷新节奏（主题三态、
 * 提示音、行情快速轮询）。
 */
import { computed, onMounted, ref, watch } from 'vue'
import { Copy, Check, KeyRound, RefreshCw, ShieldCheck, ShieldAlert, ShieldQuestion, LogOut, Info, SlidersHorizontal, RotateCcw, FileKey, ExternalLink, BookOpen, HeartPulse, Shield } from 'lucide-vue-next'
import { getToken, loginAt, logout, ping, probeSession, api } from '@/api/client'
import type { ResetTradingResultDoc } from '@/api/client'
import { adjudicateSession } from '@/lib/session'
import { dateTime } from '@/lib/format'
import { useSettingsStore } from '@/stores/settings'
import { usePanelStore } from '@/stores/panel'
import { useTheme, type ThemeMode } from '@/lib/theme'
import Card from '@/components/ui/card/Card.vue'
import CardHeader from '@/components/ui/card/CardHeader.vue'
import Badge from '@/components/ui/badge/Badge.vue'
import Button from '@/components/ui/button/Button.vue'
import SegmentedControl from '@/components/ui/segmented/SegmentedControl.vue'
import Switch from '@/components/ui/switch/Switch.vue'
import Tooltip from '@/components/ui/tooltip/Tooltip.vue'
import AlertBanner from '@/components/ui/alert/AlertBanner.vue'
import ConfirmWordDialog from '@/components/ui/confirm/ConfirmWordDialog.vue'

const settings = useSettingsStore()
const envReloadBusy = ref(false)
const envReloadErr = ref<string | null>(null)
const envReloadMsg = ref<string | null>(null)

// ── Polymarket CLOB 断线撤单心跳开关 ───────────────────────────────────────
const heartbeatEnabled = ref(true)
const heartbeatSource = ref<'store' | 'env' | 'default'>('default')
const heartbeatIntervalSec = ref(5)
const heartbeatCancelAfterSec = ref(10)
const heartbeatBusy = ref(false)
const heartbeatErr = ref<string | null>(null)
const heartbeatMsg = ref<string | null>(null)

async function loadHeartbeat(): Promise<void> {
  try {
    const res = await api.heartbeatGet()
    if (!res.error) {
      heartbeatEnabled.value = res.enabled
      heartbeatSource.value = res.source
      heartbeatIntervalSec.value = res.intervalSec || 5
      heartbeatCancelAfterSec.value = res.cancelAfterSec || 10
    }
  } catch {
    // Keep optimistic default if kernel is temporarily unreachable.
  }
}

async function toggleHeartbeat(next: boolean): Promise<void> {
  heartbeatBusy.value = true
  heartbeatErr.value = null
  heartbeatMsg.value = null
  try {
    const res = await api.heartbeatSet(next)
    if (res.error || !res.ok) {
      heartbeatErr.value = res.error ?? '保存心跳开关失败'
    } else {
      heartbeatEnabled.value = res.enabled
      heartbeatSource.value = res.source
      heartbeatMsg.value = res.enabled
        ? `已开启 CLOB 断线撤单心跳（每 ${heartbeatIntervalSec.value}s 保活，断线约 ${heartbeatCancelAfterSec.value}s 自动撤单），5 秒内热生效。`
        : '已关闭 CLOB 断线撤单心跳（断线后交易所挂单将保持挂出状态），5 秒内热生效。'
    }
  } catch (e) {
    heartbeatErr.value = e instanceof Error ? e.message : String(e)
  } finally {
    heartbeatBusy.value = false
  }
}

// ── 账户运行护栏（SQLite 持久化：account.runtime_settings.*）──────────────────
const panelStore = usePanelStore()
const activeAccountId = computed(() => panelStore.activeAccount ?? 'default')
const rtMaxSlippage = ref('0.02')
const rtCloseOnly = ref(false)
const rtEntryMakerTimeoutMs = ref(5000)
const rtMaxOrderbookStaleMs = ref(8000)
const rtReconcileIntervalSecs = ref(300)
const rtReconcileDriftPct = ref('0.01')
const rtReconcileDriftUsd = ref('5')
const rtBusy = ref(false)
const rtErr = ref<string | null>(null)
const rtMsg = ref<string | null>(null)

async function loadRuntimeSettings(): Promise<void> {
  rtErr.value = null
  try {
    const res = await api.accountRuntimeSettingsGet({ accountId: activeAccountId.value })
    if (res.error) {
      rtErr.value = res.error
      return
    }
    rtMaxSlippage.value = String(res.maxSlippageTolerance ?? '0.02')
    rtCloseOnly.value = Boolean(res.closeOnly)
    rtEntryMakerTimeoutMs.value = Number(res.entryMakerTimeoutMs)
    rtMaxOrderbookStaleMs.value = Number(res.maxOrderbookStaleMs)
    rtReconcileIntervalSecs.value = Number(res.reconcileIntervalSecs)
    rtReconcileDriftPct.value = String(res.reconcileDriftPct ?? '0.01')
    rtReconcileDriftUsd.value = String(res.reconcileDriftUsd ?? '5')
  } catch (e) {
    rtErr.value = e instanceof Error ? e.message : String(e)
  }
}

async function saveRuntimeSettings(): Promise<void> {
  rtBusy.value = true
  rtErr.value = null
  rtMsg.value = null
  try {
    const res = await api.accountRuntimeSettingsSet({
      accountId: activeAccountId.value,
      maxSlippageTolerance: rtMaxSlippage.value.trim(),
      closeOnly: rtCloseOnly.value,
      entryMakerTimeoutMs: Number(rtEntryMakerTimeoutMs.value),
      maxOrderbookStaleMs: Number(rtMaxOrderbookStaleMs.value),
      reconcileIntervalSecs: Number(rtReconcileIntervalSecs.value),
      reconcileDriftPct: rtReconcileDriftPct.value.trim(),
      reconcileDriftUsd: rtReconcileDriftUsd.value.trim(),
      reason: 'webui settings general',
    })
    if (res.error) {
      rtErr.value = res.error
    } else {
      const s = res.settings
      rtMaxSlippage.value = String(s.maxSlippageTolerance ?? '0.02')
      rtCloseOnly.value = Boolean(s.closeOnly)
      rtEntryMakerTimeoutMs.value = Number(s.entryMakerTimeoutMs)
      rtMaxOrderbookStaleMs.value = Number(s.maxOrderbookStaleMs)
      rtReconcileIntervalSecs.value = Number(s.reconcileIntervalSecs)
      rtReconcileDriftPct.value = String(s.reconcileDriftPct ?? '0.01')
      rtReconcileDriftUsd.value = String(s.reconcileDriftUsd ?? '5')
      rtMsg.value = `已保存账户 ${s.accountId} 的运行护栏并热生效（${res.persisted ? '已写入 SQLite' : '仅内存生效'}）。`
    }
  } catch (e) {
    rtErr.value = e instanceof Error ? e.message : String(e)
  } finally {
    rtBusy.value = false
  }
}

watch(activeAccountId, () => {
  rtMsg.value = null
  void loadRuntimeSettings()
})

onMounted(() => {
  void loadHeartbeat()
  void loadRuntimeSettings()
})

async function reloadEnv(): Promise<void> {
  envReloadBusy.value = true
  envReloadErr.value = null
  envReloadMsg.value = null
  try {
    const result = await api.envReload()
    if (result.error || !result.ok) {
      const failures = [result.accounts, result.policy, result.shadow].filter(Boolean).join('；')
      envReloadErr.value = (result.error ?? failures) || '重新加载失败'
    } else {
      envReloadMsg.value = '已重新加载账户元数据、执行策略与影子进化开关；轮次等启动期设置仍需重启。'
    }
  } catch (e) {
    envReloadErr.value = e instanceof Error ? e.message : String(e)
  } finally {
    envReloadBusy.value = false
  }
}
/** 指引卡跳转到顶栏账户切换器（添加账户弹窗；requestNav 是面板级导航的统一入口）。 */
function navToPlugins(): void {
  usePanelStore().requestNav('plugins')
}
const { theme, setTheme, sound, setSoundEnabled } = useTheme()

// ── session state: reachability from ping, the token's fate from a real call ─
type SessionState = 'checking' | 'valid' | 'expired' | 'unreachable'
const sessionState = ref<SessionState>('checking')

async function checkSession(): Promise<void> {
  sessionState.value = 'checking'
  // `ping` answers reachability only — it is deliberately sessionless, so its
  // `authRequired` flag describes the GATEWAY, never our token. Mapping that
  // flag to "expired" made this badge claim 会话已过期 forever on any gateway
  // that requires login (re-logging in could not change it: the probe never
  // looked at the token). The token's verdict comes from an authenticated call.
  sessionState.value = await adjudicateSession(await ping(), probeSession)
}
onMounted(checkSession)

const sessionBadge = computed(() => {
  switch (sessionState.value) {
    case 'valid': return { text: '会话有效', variant: 'up' as const, icon: ShieldCheck }
    case 'expired': return { text: '会话已过期', variant: 'down' as const, icon: ShieldAlert }
    case 'unreachable': return { text: '网关不可达', variant: 'down' as const, icon: ShieldQuestion }
    default: return { text: '检查中…', variant: 'default' as const, icon: RefreshCw }
  }
})
const sessionHint = computed(() => {
  switch (sessionState.value) {
    case 'valid': return '会话由网关签发并保存在网关内存里；网关重启后所有会话失效，需要重新登录。'
    case 'expired': return '当前 token 已被网关拒绝。网关重启、登出或长时间未活动都会导致过期 — 重新登录即可恢复。'
    case 'unreachable': return '连不上网关（/api/ping 无应答）。检查网关进程与端口后重试。'
    default: return ''
  }
})

// ── token display + copy ────────────────────────────────────────────────────
const tokenMasked = computed(() => {
  const t = getToken()
  if (!t) return '（无会话 token）'
  if (t.length <= 10) return `${t.slice(0, 2)}…`
  return `${t.slice(0, 6)}…${t.slice(-4)}`
})
const loginTime = computed(() => {
  const at = loginAt()
  return at ? dateTime(at) : '—（本会话来自旧版本，或登录时间未知）'
})

const tokenCopied = ref(false)
async function copyText(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text)
    return true
  } catch {
    // Clipboard needs a focused document + permission; a rejected copy is a
    // failed copy, and the button state must not lie about it.
    return false
  }
}
async function copyToken(): Promise<void> {
  if (await copyText(getToken())) {
    tokenCopied.value = true
    setTimeout(() => { tokenCopied.value = false }, 1800)
  }
}

// ── theme segmented ─────────────────────────────────────────────────────────
const themeSegments = [
  { id: 'system', label: '跟随系统' },
  { id: 'light', label: '浅色' },
  { id: 'dark', label: '深色' },
]
const themeValue = computed<ThemeMode>({
  get: () => theme.value,
  set: (v) => setTheme(v as ThemeMode),
})

	// ── 交易环境重置（issue 458：确认词门；内核三道门 + manual-ops 审计）────────────
// issue 561（裁决 2）：重置按账户隔离 —— 显式携带面板 display 账户（唯一可
// 信源），重置只清洗该账户的账簿/挂单/持仓/记录，其他账户分文不动。
const resetOpen = ref(false)
const resetBusy = ref(false)
const resetErr = ref<string | null>(null)
const resetMsg = ref<string | null>(null)
const resetResult = ref<ResetTradingResultDoc | null>(null)

async function doResetTrading(): Promise<void> {
  resetBusy.value = true
  resetErr.value = null
  try {
    const res = await api.systemResetTrading({
      confirm: 'RESET',
      reason: 'webui 面板（还原当前账户到初始状态）',
      accountId: usePanelStore().activeAccount ?? undefined,
    })
    if (res.error) {
      resetErr.value = res.error
    } else {
      resetResult.value = res
      const b = res.balances[0]?.[1] ?? '?'
      resetMsg.value = `已将账户 ${res.accountId} 还原到初始状态：停用 ${res.disabledStrategies.length} 个策略、撤销 ${res.cancelledOrders} 张挂单、清空 ${res.clearedClosedTrades} 条成交记录，当前账本余额 ${b}。其他账户不受影响。动作已写入 manual-ops 审计。`
    }
  } catch (e) {
    resetErr.value = e instanceof Error ? e.message : String(e)
  } finally {
    resetBusy.value = false
    resetOpen.value = false
  }
}
</script>

<template>
  <div>
    <!-- ── 会话与访问 token ─────────────────────────────────────────────── -->
    <Card>
      <CardHeader label="会话与访问 token">
        <template #title>
          <KeyRound class="size-4 text-faint-fg" />
        </template>
        <template #action>
          <Badge :variant="sessionBadge.variant" dot>
            <component :is="sessionBadge.icon" class="size-3" /> {{ sessionBadge.text }}
          </Badge>
        </template>
      </CardHeader>

      <div class="rounded-lg border border-line bg-panel-2 p-3">
        <div class="flex flex-col gap-2 sm:flex-row sm:items-center sm:justify-between">
          <div class="min-w-0">
            <div class="label-micro">当前 token</div>
            <div class="mt-1.5 flex items-center gap-2">
              <span class="truncate font-mono text-[13px]">{{ tokenMasked }}</span>
              <Tooltip content="复制完整 token。它等于会话本身 — 交给谁，谁就能打开这个面板。">
                <Button variant="ghost" size="icon-sm" :title="tokenCopied ? '已复制' : '复制 token'" @click="copyToken">
                  <Check v-if="tokenCopied" class="size-3.5 text-up" />
                  <Copy v-else class="size-3.5" />
                </Button>
              </Tooltip>
            </div>
          </div>
          <p class="text-[11.5px] leading-snug text-faint-fg sm:text-right">
            登录时间：{{ loginTime }}
          </p>
        </div>
      </div>

      <div class="mt-3 flex flex-col gap-2.5 rounded-md border border-line bg-panel-2 px-3 py-2.5 sm:flex-row sm:items-center sm:justify-between">
        <div class="flex min-w-0 flex-1 items-start gap-2 text-[11.5px] leading-relaxed text-muted-fg">
          <Info class="mt-0.5 size-3.5 shrink-0 text-faint-fg" />
          <span class="break-words">{{ sessionHint || '正在探测网关会话状态…' }}</span>
        </div>
        <div class="flex shrink-0 flex-wrap items-center justify-end gap-2">
          <Button variant="outline" size="sm" :disabled="sessionState === 'checking'" @click="checkSession">
            <RefreshCw class="size-3.5" />重新探测
          </Button>
          <Button variant="ghost" size="sm" title="清除本地会话并回到登录页" @click="logout">
            <LogOut class="size-3.5" />退出登录
          </Button>
        </div>
      </div>
    </Card>

    <Card class="mt-3.5">
      <CardHeader label="环境变量">
        <template #title>
          <FileKey class="size-4 text-faint-fg" />
        </template>
      </CardHeader>
      <div class="flex items-start justify-between gap-3">
        <div class="min-w-0 flex-1">
          <div class="text-[12.5px] font-semibold">重新读取配置</div>
          <p class="mt-0.5 text-[11px] leading-snug text-faint-fg">
            原地更新账户元数据、执行策略和影子进化开关，并保留余额、挂单与持仓。新增或删除账户、轮次等启动期设置仍需重启。
          </p>
        </div>
        <Button size="sm" class="shrink-0" :disabled="envReloadBusy" @click="reloadEnv">
          <RefreshCw class="size-3.5" :class="{ 'animate-spin': envReloadBusy }" />
          {{ envReloadBusy ? '加载中…' : '重新加载' }}
        </Button>
      </div>
      <AlertBanner v-if="envReloadErr" class="mt-3" tone="error">{{ envReloadErr }}</AlertBanner>
      <AlertBanner v-if="envReloadMsg" class="mt-3" tone="info">{{ envReloadMsg }}</AlertBanner>
    </Card>

    <!-- ── Polymarket CLOB 断线撤单心跳（Dead-man's Switch）──────────────── -->
    <Card class="mt-3.5">
      <CardHeader label="交易所断线撤单心跳">
        <template #title>
          <HeartPulse class="size-4 text-faint-fg" />
        </template>
        <template #action>
          <Badge :variant="heartbeatEnabled ? 'up' : 'outline'" dot>
            {{ heartbeatEnabled ? '已开启' : '已关闭' }}
          </Badge>
        </template>
      </CardHeader>
      <div class="flex items-start justify-between gap-3">
        <div class="min-w-0 flex-1">
          <div class="text-[12.5px] font-semibold">Polymarket CLOB 心跳保护（Dead-man's Switch）</div>
          <p class="mt-0.5 text-[11px] leading-snug text-faint-fg">
            默认开启。实盘模式下每 {{ heartbeatIntervalSec }}s 发送一次 CLOB 心跳；若 VPS 进程崩溃或网络中断约 {{ heartbeatCancelAfterSec }}s，交易所自动撤销全部未成交挂单，防止剧烈波动时被扫单。切换后 5 秒内热生效并持久化，无需重启。
          </p>
        </div>
        <Switch
          :model-value="heartbeatEnabled"
          :disabled="heartbeatBusy"
          @update:model-value="toggleHeartbeat"
        />
      </div>
      <AlertBanner v-if="heartbeatErr" class="mt-3" tone="error">{{ heartbeatErr }}</AlertBanner>
      <AlertBanner v-if="heartbeatMsg" class="mt-3" tone="info">{{ heartbeatMsg }}</AlertBanner>
    </Card>

    <!-- ── 账户运行护栏（SQLite 持久化）──────────────────────────────────────── -->
    <Card class="mt-3.5">
      <CardHeader label="账户运行护栏（SQLite 持久化）">
        <template #title>
          <Shield class="size-4 text-faint-fg" />
        </template>
        <template #action>
          <Badge variant="outline">账户：{{ activeAccountId }}</Badge>
        </template>
      </CardHeader>
      <p class="mb-3 text-[11.5px] leading-snug text-faint-fg">
        以下运营护栏按当前账户独立持久化于 SQLite，保存后立即热生效，无需编辑 <code class="font-mono text-fg">.env</code> 或重启进程。
      </p>
      <div class="grid gap-3 sm:grid-cols-2">
        <label class="flex flex-col gap-1">
          <span class="text-[11.5px] font-medium">入场最大滑点容忍（绝对价差，0=关闭）</span>
          <input v-model="rtMaxSlippage" type="text" class="rounded-md border border-line bg-panel-2 px-2.5 py-1.5 font-mono text-[12px] text-fg" placeholder="0.02" />
        </label>
        <div class="flex items-center justify-between gap-3 rounded-md border border-line bg-panel-2 px-3 py-2">
          <div>
            <div class="text-[12px] font-semibold">只平仓模式（Close-Only）</div>
            <p class="text-[10.5px] text-faint-fg">开启后拦截新开多单，平仓与对冲救援照常放行</p>
          </div>
          <Switch :model-value="rtCloseOnly" :disabled="rtBusy" @update:model-value="rtCloseOnly = $event" />
        </div>
        <label class="flex flex-col gap-1">
          <span class="text-[11.5px] font-medium">Maker 入场超时升级（ms）</span>
          <input v-model.number="rtEntryMakerTimeoutMs" type="number" min="0" max="600000" class="rounded-md border border-line bg-panel-2 px-2.5 py-1.5 font-mono text-[12px] text-fg" />
        </label>
        <label class="flex flex-col gap-1">
          <span class="text-[11.5px] font-medium">盘口最大陈旧时间（ms，0=关闭）</span>
          <input v-model.number="rtMaxOrderbookStaleMs" type="number" min="0" max="600000" class="rounded-md border border-line bg-panel-2 px-2.5 py-1.5 font-mono text-[12px] text-fg" />
        </label>
        <label class="flex flex-col gap-1">
          <span class="text-[11.5px] font-medium">实盘对账周期（秒，0=关闭）</span>
          <input v-model.number="rtReconcileIntervalSecs" type="number" min="0" max="86400" class="rounded-md border border-line bg-panel-2 px-2.5 py-1.5 font-mono text-[12px] text-fg" />
        </label>
        <label class="flex flex-col gap-1">
          <span class="text-[11.5px] font-medium">对账漂移自动冻结比例（0~1，如 0.01=1%）</span>
          <input v-model="rtReconcileDriftPct" type="text" class="rounded-md border border-line bg-panel-2 px-2.5 py-1.5 font-mono text-[12px] text-fg" placeholder="0.01" />
        </label>
        <label class="flex flex-col gap-1">
          <span class="text-[11.5px] font-medium">对账漂移自动冻结金额（USD）</span>
          <input v-model="rtReconcileDriftUsd" type="text" class="rounded-md border border-line bg-panel-2 px-2.5 py-1.5 font-mono text-[12px] text-fg" placeholder="5" />
        </label>
      </div>
      <div class="mt-3 flex justify-end gap-2">
        <Button variant="outline" size="sm" :disabled="rtBusy" @click="loadRuntimeSettings">刷新</Button>
        <Button size="sm" :disabled="rtBusy" @click="saveRuntimeSettings">
          {{ rtBusy ? '保存中…' : '保存到 SQLite' }}
        </Button>
      </div>
      <AlertBanner v-if="rtErr" class="mt-3" tone="error">{{ rtErr }}</AlertBanner>
      <AlertBanner v-if="rtMsg" class="mt-3" tone="info">{{ rtMsg }}</AlertBanner>
    </Card>

    <!-- ── 还原当前账户到初始状态 ──────────────────────────────────────────── -->
    <Card class="mt-3.5">
      <CardHeader label="还原当前账户到初始状态">
        <template #title>
          <RotateCcw class="size-4 text-faint-fg" />
        </template>
      </CardHeader>

      <div class="flex items-start justify-between gap-3">
        <div class="min-w-0 flex-1">
          <div class="text-[12.5px] font-semibold">还原当前账户到初始状态</div>
          <p class="mt-0.5 text-[11px] leading-snug text-faint-fg">
            对当前显示账户：停用其已启用策略 → 撤销其挂单 → 清空其订单/成交/持仓记录 → 还原为初始状态（模拟盘按配置 seed 复原虚拟资金，实盘保留交易所真实余额并重新锚定期初权益）。
            其他账户与配置、策略文件、审计流一律保留；动作写入 manual-ops 审计（含还原前快照与账户范围），模拟盘与实盘均支持。
          </p>
        </div>
        <Button variant="danger-solid" size="sm" class="shrink-0" :disabled="resetBusy" @click="resetOpen = true">
          <RotateCcw class="size-3.5" />还原
        </Button>
      </div>

      <AlertBanner v-if="resetErr" class="mt-3" tone="error">{{ resetErr }}</AlertBanner>
      <AlertBanner v-if="resetMsg" class="mt-3" tone="info">{{ resetMsg }}</AlertBanner>
    </Card>

    <ConfirmWordDialog
      v-model:open="resetOpen"
      word="RESET"
      title="还原当前账户到初始状态"
      :lines="[
        '只还原当前显示账户：停用其已启用策略（重启后不会自动恢复）',
        '撤销该账户全部 resting 挂单，清空其订单/成交/持仓记录（不可恢复）',
        '模拟盘复原为配置 seed 虚拟资金；实盘保留交易所真实余额并重新锚定期初权益',
        '其他账户分文不动；配置、策略文件与全部审计流保留，动作写入 manual-ops 审计',
      ]"
      action-label="确认还原"
      :busy="resetBusy"
      :error="resetErr"
      @confirm="doResetTrading"
    />


    <!-- ── 外观与节奏 ──────────────────────────────────────────────────── -->
    <Card class="mt-3.5">
      <!-- issue 393 (③): same icon-leads-title pattern as every other card. -->
      <CardHeader label="外观与刷新">
        <template #title>
          <SlidersHorizontal class="size-4 text-faint-fg" />
        </template>
      </CardHeader>
      <div class="grid gap-4 sm:grid-cols-2">
        <div class="flex items-center justify-between gap-3">
          <div>
            <div class="text-[12.5px] font-semibold">主题</div>
            <p class="mt-0.5 text-[11px] text-faint-fg">跟随系统 / 浅色 / 深色，本地记忆</p>
          </div>
          <SegmentedControl v-model="themeValue" :segments="themeSegments" size="sm" />
        </div>
        <div class="flex items-center justify-between gap-3">
          <div>
            <div class="text-[12.5px] font-semibold">提示音</div>
            <p class="mt-0.5 text-[11px] text-faint-fg">开/平仓、熔断提示音，本地记忆</p>
          </div>
          <Switch :model-value="sound" @update:model-value="setSoundEnabled" />
        </div>
        <div class="flex items-center justify-between gap-3">
          <div>
            <div class="text-[12.5px] font-semibold">行情快速刷新</div>
            <p class="mt-0.5 text-[11px] text-faint-fg">行情面板 2s 轮询；关闭后跟全局 15s，适合只盯盘不交易</p>
          </div>
          <Switch :model-value="settings.fastPoll" @update:model-value="settings.setFastPoll" />
        </div>
      </div>
    </Card>

    <!-- ── 如何创建 API（行情插件凭据指引）：静态指引卡。凭据录入的入口在
         顶栏账户切换器（添加账户弹窗，选交易所 + 填 API）；这里只回答
         「去哪申请、哪个变量填什么」。 ─────────────── -->
    <Card class="mt-3.5">
      <CardHeader label="如何创建 API 与钱包配置教程">
        <template #title>
          <KeyRound class="size-4 text-faint-fg" />
        </template>
      </CardHeader>
      <div class="space-y-3 text-[12px] text-muted-fg">
        <p>
          创建账户（<b class="text-fg">模拟盘 DRY 与实盘 LIVE 一视同仁</b>）必须填写
          <code class="font-mono text-fg">POLYMARKET_PRIVATE_KEY</code> 与
          <code class="font-mono text-fg">POLYMARKET_FUNDER_ADDRESS</code>。
          内核会自动通过钱包私钥派生 PolyBolt Chainlink 60s TWAP 所需的 CLOB L2 凭证（无需手动申请 API Key，切勿填写网页端 Builder Key），保存后 <b class="text-fg">2 秒内热加载生效</b>。
          配置入口在 <button class="text-primary underline" @click="navToPlugins">顶栏账户切换器 → 添加账户</button>（存量账户缺项时会自动弹出配置窗口）。
        </p>

        <div class="rounded-md border border-line bg-panel-2 px-3.5 py-3">
          <div class="flex items-center gap-1.5 text-[12px] font-semibold text-fg">
            <BookOpen class="size-3.5 text-primary" />
            <span>分步教程：去哪里获取钱包私钥与代理地址？</span>
          </div>
          <ol class="mt-2 list-decimal space-y-1.5 pl-4 text-[11.5px] leading-relaxed text-muted-fg">
            <li>
              <strong class="text-fg">POLYMARKET_PRIVATE_KEY（钱包私钥）</strong>：打开 MetaMask / Rabby / Phantom → 点击账户详情 →「导出私钥（Export Private Key）」复制 <code class="font-mono text-fg">0x...</code>。若仅运行模拟盘（DRY）或 PolyBolt 行情，推荐新建一个 <strong>0 余额专用空钱包</strong>。
            </li>
            <li>
              <strong class="text-fg">POLYMARKET_FUNDER_ADDRESS（资金/代理地址）</strong>：登录
              <a
                href="https://polymarket.com"
                target="_blank"
                rel="noopener noreferrer"
                class="inline-flex items-center gap-0.5 font-medium text-primary underline underline-offset-2"
              >
                Polymarket 官网
                <ExternalLink class="size-3" />
              </a>
              → 点击右上角头像 → <strong>Profile / Deposit</strong> 复制你的 Polymarket 代理钱包地址（<code class="font-mono text-fg">0x...</code>）；若使用 0 余额空钱包测试，直接填写该钱包自身的 <code class="font-mono text-fg">0x</code> 公钥地址即可。
            </li>
            <li>
              官方参考文档：
              <a
                href="https://docs.polymarket.com"
                target="_blank"
                rel="noopener noreferrer"
                class="inline-flex items-center gap-0.5 font-medium text-primary underline underline-offset-2"
              >
                Polymarket 官方开发者文档
                <ExternalLink class="size-3" />
              </a>
              （CLOB L2 凭证由内核基于 <code class="font-mono text-fg">POLYMARKET_PRIVATE_KEY</code> 自动派生，无需手工执行 SDK）。
            </li>
          </ol>
        </div>

        <div class="overflow-x-auto">
          <table class="w-full text-[12px]">
            <thead>
              <tr class="text-left">
                <th class="label-micro px-2 pb-2">插件</th>
                <th class="label-micro px-2 pb-2">变量</th>
                <th class="label-micro px-2 pb-2">获取入口与说明</th>
              </tr>
            </thead>
            <tbody>
              <tr class="border-t border-line">
                <td class="px-2 py-2 font-semibold" rowspan="2">polymarket / chainlink</td>
                <td class="px-2 py-2 font-mono text-[11px]">POLYMARKET_PRIVATE_KEY</td>
                <td class="px-2 py-2 text-faint-fg">Polygon 钱包私钥（MetaMask/Rabby/Phantom 导出；内核自动派生 PolyBolt L2 凭证）</td>
              </tr>
              <tr class="border-t border-line">
                <td class="px-2 py-2 font-mono text-[11px]">POLYMARKET_FUNDER_ADDRESS</td>
                <td class="px-2 py-2 text-faint-fg">
                  <a href="https://polymarket.com" target="_blank" rel="noopener noreferrer" class="text-primary underline underline-offset-2">Polymarket Profile / Deposit</a>
                  复制代理地址（空钱包测试填自身 <code class="font-mono">0x</code> 地址）
                </td>
              </tr>
              <tr class="border-t border-line">
                <td class="px-2 py-2 font-semibold" rowspan="2">kalshi</td>
                <td class="px-2 py-2 font-mono text-[11px]">KALSHI_API_KEY_ID</td>
                <td class="px-2 py-2 text-faint-fg">
                  <a href="https://kalshi.com/account/profile" target="_blank" rel="noopener noreferrer" class="text-primary underline underline-offset-2">Kalshi 账户 API 页</a>
                  创建的 Key ID（demo 环境用 demo 站点）
                </td>
              </tr>
              <tr class="border-t border-line">
                <td class="px-2 py-2 font-mono text-[11px]">KALSHI_RSA_PRIVATE_KEY</td>
                <td class="px-2 py-2 text-faint-fg">创建 Key 时下载的 RSA 私钥文件全文（PEM，含首尾行）</td>
              </tr>
              <tr class="border-t border-line">
                <td class="px-2 py-2 font-semibold" rowspan="2">predictfun</td>
                <td class="px-2 py-2 font-mono text-[11px]">PREDICT_API_KEY</td>
                <td class="px-2 py-2 text-faint-fg">
                  <a href="https://predict.fun" target="_blank" rel="noopener noreferrer" class="text-primary underline underline-offset-2">Predict.fun</a>
                  账户设置里生成的 API Key
                </td>
              </tr>
              <tr class="border-t border-line">
                <td class="px-2 py-2 font-mono text-[11px]">PREDICT_PRIVATE_KEY</td>
                <td class="px-2 py-2 text-faint-fg">签名用的钱包私钥</td>
              </tr>
              <tr class="border-t border-line">
                <td class="px-2 py-2 font-semibold">polysimulator</td>
                <td class="px-2 py-2 font-mono text-[11px]">POLYSIM_API_KEY</td>
                <td class="px-2 py-2 text-faint-fg">PolySimulator（第三方模拟盘）启动时签发的 Key</td>
              </tr>
            </tbody>
          </table>
        </div>
        <p class="text-[11.5px] text-faint-fg">
          安全：值只下行不回显，加密持久化在本机 SQLite（仅属主可读）；PolyBolt 钱包私钥保存后热加载立即生效，交易执行器级凭据变更后建议重启一次内核以确保账户切换器「凭证已载」徽章同步翻绿。
        </p>
      </div>
    </Card>
  </div>
</template>
