<script setup lang="ts">
/**
 * 设置 · 风控与策略 —— 生效风控域的编排壳（单卡单保存）。
 *
 * 四个部分，一个数据源，一张卡，一个保存按钮：
 *   1. 生效风控读数（SettingsRiskLimits）—— 九项系统限额 + 退出纪律，boot
 *      快照，改配置需重启，无运行时写路径（E26 设计如此），保持只读；
 *   2. 账户生效参数 —— budgetRatio/min/max/minEquity/maxPositionsPerAsset，
 *      经由 SettingsRiskLimits 卡的 #params 插槽就地可编辑；
 *   3. 执行策略规则 —— 规则编辑器、预览与审计流水，走同一个卡的 #rules 插槽；
 *   4. 底部唯一的保存按钮 → 一次提交。
 *
 * 为什么必须只有一个保存按钮：`execution_policy.set` 写的是【整个账户段】——
 * 六个键是该段的全部足迹，**缺省字段被清扫**（内核 section_env_state 的
 * TOML 段替换语义）。历史上参数与规则分成两个按钮、各自只发半段，于是
 * 保存参数会把规则清空、保存规则会把参数清空（2026-11-24 操作者实报）。
 * 现在两半共用一份缓冲、一个动作，永远不可能互相覆盖。写路径仍是
 * `execution_policy.set`（内核验证→落盘→重读→落审计后才应答），不新增任何旁路。
 */
import { computed, onMounted, ref, watch } from 'vue'
import { storeToRefs } from 'pinia'
import { RefreshCw, LockOpen, Minus, ShieldAlert, Play } from 'lucide-vue-next'
import {
  api,
  type ExecutionPolicySectionDoc,
  type ExecutionPolicySetParams, type PolicyRuleView,
} from '@/api/client'
import { usePanelStore } from '@/stores/panel'
import { useExecutionPolicyStore } from '@/stores/execution-policy'
import { isConfigGate } from '@/lib/safety'
import { clonePlain } from '@/lib/clone-plain'
import Button from '@/components/ui/button/Button.vue'
import Input from '@/components/ui/input/Input.vue'
import AlertBanner from '@/components/ui/alert/AlertBanner.vue'
import Card from '@/components/ui/card/Card.vue'
import CardHeader from '@/components/ui/card/CardHeader.vue'
import ConfirmWordDialog from '@/components/ui/confirm/ConfirmWordDialog.vue'
import SettingsRiskLimits from './SettingsRiskLimits.vue'
import SdareAdaptiveCard from './SdareAdaptiveCard.vue'
import AccountGuardrailsCard from './AccountGuardrailsCard.vue'
import TradingWindowCard from '@/components/TradingWindowCard.vue'
import LiveDiagnosticsCard from '@/components/LiveDiagnosticsCard.vue'
import PolicyRulesEditor from './PolicyRulesEditor.vue'

const store = usePanelStore()
const limitsRef = ref<InstanceType<typeof SettingsRiskLimits> | null>(null)
const policy = useExecutionPolicyStore()
const { policyList, policySection, policyPreview, policyHistory, policyErr, policyBusy } = storeToRefs(policy)
const policyAccountId = ref<string>(store.activeAccount || 'defaults')
const policySaving = ref(false)
const riskTargetAccountId = computed<string | undefined>(() =>
  policyAccountId.value !== 'defaults' ? policyAccountId.value : store.activeAccount ?? undefined
)

/** chips：固定的 defaults + 内核报来的账户列表。 */
const policyChips = computed(() => [
  { id: 'defaults', label: 'defaults' },
  ...(policyList.value?.accounts ?? []).map((a) => ({
    id: a.accountId,
    label: a.accountId,
  })),
])

/** 本地编辑缓冲：进入页面/切换账户时从生效视图拷贝，保存时整体写回。 */
const editBudgetRatio = ref('')
const editMinBudgetUsd = ref('')
const editMaxBudgetUsd = ref('')
const editMinEquityUsd = ref('')
/** Input 组件以 string 过线（decimals 本就是字符串约定），保存时再解析。 */
const editMaxPositionsPerAsset = ref('1')
const editRules = ref<PolicyRuleView[]>([])
const editDirty = ref(false)

function loadEditorFromSection(doc: ExecutionPolicySectionDoc | null): void {
  editBudgetRatio.value = doc?.budgetRatio ?? ''
  editMinBudgetUsd.value = doc?.minBudgetUsd ?? ''
  editMaxBudgetUsd.value = doc?.maxBudgetUsd ?? ''
  editMinEquityUsd.value = doc?.minEquityUsd ?? ''
  editMaxPositionsPerAsset.value = String(doc?.maxPositionsPerAsset ?? 1)
  editRules.value = clonePlain(doc?.rules ?? [])
  editDirty.value = false
}

async function loadPolicy(): Promise<void> {
  const section = await policy.load(policyAccountId.value)
  // 读取失败时保留本页编辑缓冲，与搬迁前一致。
  if (policy.policyErr) return
  loadEditorFromSection(section)
}
onMounted(() => {
  if (store.activeAccount) {
    policyAccountId.value = store.activeAccount
  }
  void loadPolicy()
})

watch(
  () => store.activeAccount,
  (next) => {
    const target = next || 'defaults'
    if (target !== policyAccountId.value) {
      policyAccountId.value = target
      void loadPolicy()
    }
  }
)

async function switchAccount(id: string): Promise<void> {
  if (policyBusy.value || id === policyAccountId.value) return
  policyAccountId.value = id
  await loadPolicy()
}

// ── 账户冻结解冻（issue 943，红色横幅的另一半；issue 1044 呈现真相）─────────
// 风控冻结（accountGates，内核 entry gate 簿）：账户因 venue-rejection 连拒
// 或日内亏损熔断被冻结，拒开仓、平仓照放；解冻走 account.unfreeze（issue
// 1069），内核先 persist 配置态再清闸门，回执带 entriesAllowed，面板必读
// 该字段，不得把「发出请求」当作「已解冻」。冻结持久，仅自动冻结可被
// 健康探针自愈；不存在按会期自动解除，亦不随节点重启自动清。
// 配置态停用（account.status === 'frozen'）：来自账户配置（内核持久存储），与
// 风控冻结是两回事，只读呈现「配置停用」，不提供内核解冻按钮（需改
// 账户配置并重启）。
const freezeOperateId = ref<string | null>(null)

// 风控冻结账户（可解冻）：唯一来源是内核 entry gate 簿 stats.accountGates，
// 取 blocked === true 的条目。配置态闸门（read_only / suspended / trading
// disabled）不列在此处——它们不提供内核解冻，只在配置卡下方以配置语义
// 提示呈现。
const frozenAccounts = computed<{ id: string; reason: string }[]>(() => {
  const gates = store.snapshot?.stats?.accountGates
  return gates
    ? gates
        .filter(
          (g) =>
            g.blocked === true &&
            g.account &&
            g.account !== 'global' &&
            // 配置态闸门不出现在可解冻列表：改账户配置并重启，面板无解冻门
            !isConfigGate(g.reasonKind)
        )
        .sort((a, b) => a.account.localeCompare(b.account))
        .map((g) => ({ id: g.account, reason: g.reason || '原因未上报' }))
    : []
})

// 配置态闸门（read_only / suspended / trading disabled）：来自 accountGates 的
// reasonKind，不可从面板解冻，只读呈现配置语义提示。
const configGateAccounts = computed<{ id: string; reason: string; kind: string }[]>(() => {
  const gates = store.snapshot?.stats?.accountGates
  return gates
    ? gates
        .filter(
          (g) =>
            g.blocked === true &&
            g.account &&
            g.account !== 'global' &&
            isConfigGate(g.reasonKind)
        )
        .sort((a, b) => a.account.localeCompare(b.account))
        .map((g) => ({
          id: g.account,
          reason: g.reason || '原因未上报',
          kind: g.reasonKind ?? '',
        }))
    : []
})

// 配置态停用账户（不可从面板解冻）：来源 account.status === 'frozen'。
const configuredFrozenAccounts = computed<{ id: string; reason: string }[]>(() => {
  return store.accounts
    .filter((a) => a.status === 'frozen')
    .map((a) => ({ id: a.id, reason: a.statusReason || '配置态停用（需改账户配置并重启）' }))
})

async function unfreeze(accountId: string): Promise<void> {
  if (freezeOperateId.value) return
  freezeOperateId.value = accountId
  policyErr.value = null
  try {
    const r = await api.accountUnfreeze({ accountId })
    if (r.error) throw new Error(r.error)
    // entriesAllowed 是内核的即时「可开新单」判断：全局 kill 期间它会为 false，
    // 而 freeze book / dailyLoss 都盖不住全局 kill（issue 1062 回滚 F3 后 accountGates
    // 已过滤 GLOBAL_KILL_ACCOUNT）。不得把请求发出当作「已解冻」。
    if (r.entriesAllowed === false) {
      policyErr.value = `解冻 ${accountId} 未生效：内核回报 entriesAllowed=false，仍有全局或其他闸门在，未恢复新单入场。`
      return
    }
    // 复读两个闸门：freeze book + daily loss latch，给出更细化的说明。
    await store.refresh()
    const dailyLoss = store.snapshot?.stats?.dailyLoss
    const acctDaily = dailyLoss?.accounts?.find((a) => a.account === accountId)
    const dailyStillTripped = acctDaily?.tripped ?? false
    const resetAtMs = acctDaily?.resetAtMs ?? null
    // carried_trip 跨日残留：trip 的 day_index 可能早于当前 UTC 日，
    // 此时 resetAtMs 已早于当前时间，闸门实际已到期，不应阻断解冻。
    const now = Date.now()
    const resetPassed = resetAtMs !== null && resetAtMs < now
    const stillInFreezeBook = frozenAccounts.value.some((f) => f.id === accountId)
    if (stillInFreezeBook) {
      policyErr.value = `解冻 ${accountId} 未生效：账户仍在风控冻结书中，请检查内核风控记录。`
      return
    }
    if (dailyStillTripped && resetAtMs && !resetPassed) {
      const resetUtc = new Date(resetAtMs).toISOString().slice(11, 16) // UTC HH:MM
      policyErr.value = `解冻 ${accountId}：风控闸门已解除，但日内亏损熔断仍在，将于 UTC ${resetUtc} 自动恢复入场权限。`
      return
    }
    if (dailyStillTripped && !resetAtMs) {
      policyErr.value = `解冻 ${accountId}：风控闸门已解除，但日内亏损熔断仍在，入场暂未恢复。`
      return
    }
  } catch (e) {
    policyErr.value = e instanceof Error ? e.message : String(e)
  } finally {
    freezeOperateId.value = null
  }
}

/** 「恢复 defaults 后自定义」：把当前编辑缓冲清回全局段的值（仍需保存落盘）。 */
function resetToDefaultsLocal(): void {
  loadEditorFromSection(policyList.value?.defaults ?? null)
  editDirty.value = true
}

// ── 保存 / 回滚 ──
/** `execution_policy.set` 发的是【整个账户段】：六个键缺任何一个都会被内核
 *  当成「该字段应被清扫」。所以这里一律把缓冲里的六项全量发出（含空串 →
 *  undefined 只在真的没有值时），绝不发半段。 */
function buildSetParams(): ExecutionPolicySetParams {
  const params: ExecutionPolicySetParams = { accountId: policyAccountId.value }
  if (editBudgetRatio.value) params.budgetRatio = editBudgetRatio.value
  if (editMinBudgetUsd.value) params.minBudgetUsd = editMinBudgetUsd.value
  if (editMaxBudgetUsd.value) params.maxBudgetUsd = editMaxBudgetUsd.value
  if (editMinEquityUsd.value) params.minEquityUsd = editMinEquityUsd.value
  const maxPos = Number(editMaxPositionsPerAsset.value)
  if (Number.isInteger(maxPos) && maxPos > 0) params.maxPositionsPerAsset = maxPos
  // 规则永远随段提交：段替换语义下漏发 rules 等于清空规则。
  params.rules = editRules.value
  return params
}

/** 保存 = 把本卡全部内容一次性写入内核：系统限额、退出纪律、账户生效参数、
 *  执行策略规则。参数与规则同属一个账户段，必须同一次 set 提交 —— 分成两次
 *  会互相清扫（段替换语义）。成功不弹回执（页面本身就是内核确认过的状态）；
 *  只有「没改动」和非法输入这类需要操作者知道的结论走 warn 横幅。 */
async function saveAll(): Promise<void> {
  policySaving.value = true
  policyErr.value = null
  if (limitsRef.value) {
    limitsRef.value.riskSaving = true
  }
  try {
    // 1. 收集系统限额 patch（来自 SettingsRiskLimits 子组件）
    const limitsPatch = limitsRef.value?.buildPatch()
    if (typeof limitsPatch === 'string') {
      policyErr.value = limitsPatch
      return
    }
    // 2. 收集退出纪律 patch（来自 SettingsRiskLimits 子组件）
    const exitPatch = limitsRef.value?.buildExitPatch()
    if (typeof exitPatch === 'string') {
      policyErr.value = exitPatch
      return
    }
    // 3. 收集 execution_policy 整段（六项参数 + 规则），并与单一「下注比例」同步，避免双源漂移
    const pct = limitsRef.value?.currentSizePct()
    if (pct !== null && pct !== undefined && pct > 0 && pct <= 100) {
      const syncedRatio = String(Number((pct / 100).toFixed(6)))
      if (syncedRatio !== editBudgetRatio.value) {
        editBudgetRatio.value = syncedRatio
        editDirty.value = true
      }
    }
    const policyParams = buildSetParams()
    const keys = Object.keys(limitsPatch ?? {})
    const exitKeys = Object.keys(exitPatch ?? {})
    if (
      keys.length === 0 &&
      exitKeys.length === 0 &&
      !policyParams.budgetRatio &&
      !policyParams.minBudgetUsd &&
      !policyParams.maxBudgetUsd &&
      !policyParams.minEquityUsd &&
      !policyParams.maxPositionsPerAsset &&
      !editDirty.value
    ) {
      policyErr.value = '没有改动 —— 当前风控参数与执行规则都与内核生效值一致。'
      return
    }
    // 4. 一次性写入：系统限额、退出纪律、执行策略整段（参数 + 规则）
    // 显式携带当前账户 accountId，避免切换账户 B 时静默写入账户 A。
    const targetAccountId = riskTargetAccountId.value
    if (keys.length > 0) {
      const res = await api.riskSetSystemic({
        ...limitsPatch,
        accountId: targetAccountId,
        reason: 'webui 面板编辑（生效风控卡）',
      })
      if (res.error) throw new Error(res.error)
    }
    if (exitKeys.length > 0) {
      const res = await api.riskSetExit({
        ...exitPatch,
        accountId: targetAccountId,
        reason: 'webui 面板编辑（退出纪律）',
      })
      if (res.error) throw new Error(res.error)
    }
    if (policySection.value) {
      const res = await api.executionPolicySet(policyParams)
      if (res.error) throw new Error(res.error)
    }
    editDirty.value = false
    await Promise.all([loadPolicy(), limitsRef.value?.loadRisk()])
  } catch (e) {
    policyErr.value = e instanceof Error ? e.message : String(e)
  } finally {
    policySaving.value = false
    if (limitsRef.value) {
      limitsRef.value.riskSaving = false
    }
  }
}

/** 一键还原默认：把当前账户的全部退出风控参数（以内核 ExitConfig::default() 为准）与系统限额还原为出厂推荐值。 */
async function resetRiskDefaults(): Promise<void> {
  policySaving.value = true
  policyErr.value = null
  if (limitsRef.value) {
    limitsRef.value.riskSaving = true
  }
  try {
    const targetAccountId = riskTargetAccountId.value
    const exitRes = await api.riskSetExit({
      accountId: targetAccountId,
      resetDefaults: true,
      reason: 'webui 一键还原出厂默认',
    })
    if (exitRes.error) throw new Error(exitRes.error)
    const sysPatch = limitsRef.value?.buildResetSystemicPatch() ?? {}
    if (Object.keys(sysPatch).length > 0) {
      const sysRes = await api.riskSetSystemic({
        ...sysPatch,
        accountId: targetAccountId,
        reason: 'webui 一键还原出厂默认',
      })
      if (sysRes.error) throw new Error(sysRes.error)
    }
    await Promise.all([loadPolicy(), limitsRef.value?.loadRisk()])
  } catch (e) {
    policyErr.value = e instanceof Error ? e.message : String(e)
  } finally {
    policySaving.value = false
    if (limitsRef.value) {
      limitsRef.value.riskSaving = false
    }
  }
}

/** 回滚 = 取该账户最近一次 set 的 before 状态整段写回（版本号 = 审计记录数）。
 *  before 是完整段快照，所以回滚本身也是整段提交，不会清扫任何字段。 */
const policyVersion = computed(() => policyHistory.value.length)
async function rollbackPolicy(): Promise<void> {
  const lastSet = [...policyHistory.value]
    .reverse()
    .find((l) => l.action === 'set' && l.before)
  if (!lastSet?.before) {
    policyErr.value = '没有可回滚的历史版本（该账户还没有 set 记录）。'
    return
  }
  const b = lastSet.before
  const params: ExecutionPolicySetParams = { accountId: policyAccountId.value }
  if (b.budgetRatio) params.budgetRatio = b.budgetRatio
  if (b.minBudgetUsd) params.minBudgetUsd = b.minBudgetUsd
  if (b.maxBudgetUsd) params.maxBudgetUsd = b.maxBudgetUsd
  if (b.minEquityUsd) params.minEquityUsd = b.minEquityUsd
  if (b.maxPositionsPerAsset) params.maxPositionsPerAsset = b.maxPositionsPerAsset
  params.rules = b.rules ?? []
  policySaving.value = true
  policyErr.value = null
  try {
    const res = await api.executionPolicySet(params)
    if (res.error) throw new Error(res.error)
    editDirty.value = false
    await loadPolicy()
  } catch (e) {
    policyErr.value = e instanceof Error ? e.message : String(e)
  } finally {
    policySaving.value = false
  }
}

// ── 全局急停开关（risk.kill / risk.resume）──────────────────────────────────
const killSwitchActive = computed(() => store.snapshot?.stats?.tradingFrozen?.active === true)
const killSwitchReason = computed(() => store.snapshot?.stats?.tradingFrozen?.reason ?? '')
const killBusy = ref(false)
const killConfirmOpen = ref(false)

async function engageKillSwitch(): Promise<void> {
  if (killBusy.value) return
  killBusy.value = true
  policyErr.value = null
  try {
    await api.riskKill('webui manual kill switch')
    killConfirmOpen.value = false
    await store.refresh()
  } catch (e) {
    policyErr.value = e instanceof Error ? e.message : String(e)
  } finally {
    killBusy.value = false
  }
}

async function liftKillSwitch(): Promise<void> {
  if (killBusy.value) return
  killBusy.value = true
  policyErr.value = null
  try {
    await api.riskResume()
    await store.refresh()
  } catch (e) {
    policyErr.value = e instanceof Error ? e.message : String(e)
  } finally {
    killBusy.value = false
  }
}
</script>

<template>
  <div>
    <AlertBanner v-if="policyErr" class="mb-3.5" tone="warn" dismissible @dismiss="policyErr = null">
      {{ policyErr }}
    </AlertBanner>

    <!-- 账户 chips：defaults + 各账户 —— 一行选择，一张卡承载本账户的全部可写面。 -->
    <div class="mb-3.5 flex flex-wrap items-center gap-1.5">
      <button
        v-for="chip in policyChips"
        :key="chip.id"
        class="rounded-full border px-2.5 py-[3px] text-[11px] font-semibold transition-colors"
        :class="chip.id === policyAccountId
          ? 'border-primary/40 bg-primary/14'
          : 'border-line bg-panel-2 text-muted-fg hover:text-fg'"
        :disabled="policyBusy"
        @click="switchAccount(chip.id)"
      >{{ chip.label }}</button>
      <Button variant="outline" size="sm" class="ml-1" :disabled="policyBusy" @click="loadPolicy">
        <RefreshCw class="size-3.5" />刷新
      </Button>
      <span v-if="policyBusy" class="text-[11px] text-faint-fg">读取中…</span>
    </div>

    <!-- issue 943 / issue 1044: 风控冻结账户（可从面板解冻；唯一来源是内核 freeze book stats.accountFreezes） -->
    <Card v-if="frozenAccounts.length" class="mt-3.5 mb-4">
      <CardHeader label="风控冻结中的账户">
        <template #icon>
          <LockOpen />
        </template>
      </CardHeader>
      <p class="mt-3 text-[11px] leading-snug text-muted-fg">
        风控冻结 = 该账户因场地连拒或日内亏损熔断被拒新单，平仓照放；只影响这一个账户。
        冻结持久，需到本卡「解冻」运营解锁，或由健康探针自愈（仅自动冻结）；不存在按会期自动解除，亦不随节点重启自动清。
      </p>
      <div
        v-for="fa in frozenAccounts"
        :key="fa.id"
        class="mt-3 flex flex-wrap items-center gap-3 rounded-lg border border-line bg-panel-2/40 px-3 py-2.5"
      >
        <LockOpen class="size-3.5 shrink-0 text-down" />
        <span class="text-[12.5px] font-semibold text-fg truncate min-w-[80px]">{{ fa.id }}</span>
        <span class="min-w-0 flex-1 truncate text-[11px] text-muted-fg" :title="fa.reason">
          {{ fa.reason || '原因未上报' }}
        </span>
        <Button
          variant="danger"
          size="sm"
          :disabled="freezeOperateId !== null"
          @click="unfreeze(fa.id)"
        >
          {{ freezeOperateId === fa.id ? '解冻中…' : '解冻' }}
        </Button>
      </div>
    </Card>

    <!-- 配置态停用账户（不可从面板解冻；来源 account.status === 'frozen'，与风控冻结是两回事） -->
    <Card v-if="configuredFrozenAccounts.length" class="mt-3.5 mb-4">
      <CardHeader label="配置停用的账户">
        <template #icon>
          <Minus />
        </template>
      </CardHeader>
      <p class="mt-3 text-[11px] leading-snug text-muted-fg">
        配置停用 = 该账户的账户状态被配置为停用（status=Frozen 或 trading_enabled=false），内核拒绝新单；
        此状态由账户配置决定、重启后生效，面板不提供内核解冻（改账户配置并重启即可）。
      </p>
      <div
        v-for="fa in configuredFrozenAccounts"
        :key="fa.id"
        class="mt-3 flex flex-wrap items-center gap-3 rounded-lg border border-line bg-panel-2/40 px-3 py-2.5"
      >
        <Minus class="size-3.5 shrink-0 text-muted-fg" />
        <span class="text-[12.5px] font-semibold text-fg truncate min-w-[80px]">{{ fa.id }}</span>
        <span class="min-w-0 flex-1 truncate text-[11px] text-muted-fg" :title="fa.reason">
          {{ fa.reason || '原因未上报' }}
        </span>
        <span class="text-[10px] text-muted-fg">配置停用 · 无面板解冻入口</span>
      </div>
    </Card>

    <!-- 配置态闸门（read_only / suspended / trading disabled）：来自内核 accountGates，
         不可从面板解冻，只读呈现配置语义提示；改账户配置并重启即可恢复。 -->
    <Card v-if="configGateAccounts.length" class="mt-3.5 mb-4">
      <CardHeader label="配置态闸门（不可面板解冻）">
        <template #icon>
          <Minus />
        </template>
      </CardHeader>
      <p class="mt-3 text-[11px] leading-snug text-muted-fg">
        配置态闸门由账户状态 / 交易开关等账户配置派生，由配置决定、
        重启后生效。面板不提供内核解冻：改账户配置并重启内核即可恢复。平仓照放，
        仅新单被拒。
      </p>
      <div
        v-for="cg in configGateAccounts"
        :key="`${cg.id}-${cg.kind}`"
        class="mt-3 flex flex-wrap items-center gap-3 rounded-lg border border-line bg-panel-2/40 px-3 py-2.5"
      >
        <Minus class="size-3.5 shrink-0 text-muted-fg" />
        <span class="text-[12.5px] font-semibold text-fg truncate min-w-[80px]">{{ cg.id }}</span>
        <span class="min-w-0 flex-1 truncate text-[11px] text-muted-fg" :title="cg.reason">
          {{ cg.reason || '原因未上报' }}
        </span>
        <span class="text-[10px] text-muted-fg">{{ cg.kind === 'ConfigReadOnly' ? 'read_only' : cg.kind === 'ConfigSuspended' ? 'suspended' : 'trading disabled' }} · 无面板解冻入口</span>
      </div>
    </Card>

    <!-- 生效风控：3 组 8 项主视图 + 高级设置抽屉 + 底部唯一保存按钮。 -->
    <SettingsRiskLimits ref="limitsRef" :min-budget-usd="editMinBudgetUsd" :account-id="riskTargetAccountId" @save-all="saveAll" @reset-defaults="resetRiskDefaults">
      <template #sizing-min>
        <Input
          v-model="editMinBudgetUsd"
          class="num h-7 w-24 text-right text-[12px]"
          type="text"
          min="0"
          step="any"
          placeholder="最小 USD"
          aria-label="单笔最小金额"
          @input="editDirty = true"
        />
      </template>

      <template #positions-per-asset>
        <Input
          v-model="editMaxPositionsPerAsset"
          class="num h-7 w-24 text-right text-[12px]"
          type="number"
          min="1"
          step="1"
          placeholder="1"
          aria-label="单币种持仓上限"
          @input="editDirty = true"
        />
      </template>

      <template #advanced-policy>
        <div v-if="policySection" class="border-t border-line pt-2">
          <div class="flex items-center justify-between gap-3 py-1 text-[12px]">
            <span class="text-faint-fg">最低权益要求<span class="ml-1 text-[10.5px]">低于该余额暂停开仓</span></span>
            <span class="flex items-center gap-1.5">
              <Input
                v-model="editMinEquityUsd"
                class="num h-7 w-24 text-right text-[12px]"
                type="text"
                min="0"
                step="any"
                placeholder="如 50"
                aria-label="最低权益要求"
                @input="editDirty = true"
              />
              <span class="w-8 text-[10.5px] text-faint-fg">USD</span>
            </span>
          </div>
          <p v-if="editDirty" class="mt-1 text-[11px] text-primary">有未保存的修改 —— 点底部「保存」落盘</p>
        </div>
      </template>

      <!-- 执行策略规则：与上方参数同一个账户段，共用底部唯一的保存按钮。 -->
      <template #rules>
        <div v-if="policySection" class="border-t border-line pt-2">
          <div class="label-micro">执行策略规则</div>
          <p class="mt-1 text-[11px] leading-snug text-faint-fg">
            下单前内核按「基础参数 → 规则（priority 升序，取第一个命中）」裁决每一单。
          </p>
          <PolicyRulesEditor
            v-model="editRules"
            :preview="policyPreview"
            :version="policyVersion"
            :busy="policyBusy"
            :saving="policySaving"
            @touch="editDirty = true"
            @rollback="rollbackPolicy"
            @invalid="policyErr = $event"
          />
          <span v-if="editDirty" class="sr-only">有未保存的修改</span>
        </div>
      </template>
    </SettingsRiskLimits>
    <!-- 全局急停开关（risk.kill / risk.resume）：与 TUI `:kill` / `:resume` 同源。 -->
    <Card class="mt-3.5" dense>
      <CardHeader label="全局急停开关（Kill Switch）">
        <template #icon>
          <ShieldAlert />
        </template>
        <template #action>
          <Button
            v-if="killSwitchActive"
            variant="up"
            size="sm"
            :disabled="killBusy"
            @click="liftKillSwitch"
          >
            <Play class="size-3.5" />{{ killBusy ? '恢复中…' : '解除急停' }}
          </Button>
          <Button
            v-else
            variant="danger"
            size="sm"
            :disabled="killBusy"
            @click="killConfirmOpen = true"
          >
            <ShieldAlert class="size-3.5" />立即急停
          </Button>
        </template>
      </CardHeader>
      <p class="mt-2 text-[11.5px] leading-snug text-muted-fg">
        <template v-if="killSwitchActive">
          <span class="font-semibold text-down">全局急停生效中</span>
          <span v-if="killSwitchReason">（原因：{{ killSwitchReason }}）</span>
          —— 内核已拒绝全部账户的新单入场，平仓退出仍照常执行。
        </template>
        <template v-else>
          当前正常放行。触发急停后内核立即拦截全盘新单（平仓不受影响），需人工点击「解除急停」或在 TUI 执行 <span class="num">:resume</span> 恢复。
        </template>
      </p>
    </Card>
    <ConfirmWordDialog
      v-model:open="killConfirmOpen"
      word="KILL"
      title="触发全局急停"
      :lines="[
        '将立即调用内核 risk.kill，拦截全部账户的新单入场（含策略与手动下单）。',
        '已有持仓的止盈/止损与平仓通道保持放行，不会被阻断。',
        '恢复交易需回到本页点击「解除急停」或在 TUI 执行 :resume。',
      ]"
      action-label="确认急停"
      :busy="killBusy"
      @confirm="engageKillSwitch"
    />
    <SdareAdaptiveCard :account-id="riskTargetAccountId" />
    <AccountGuardrailsCard />
    <LiveDiagnosticsCard />
    <TradingWindowCard />
  </div>
</template>
