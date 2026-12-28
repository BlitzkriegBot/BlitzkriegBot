<script setup lang="ts">
/**
 * 账户运行护栏卡片（风控页子组件）：
 * 按当前账户独立配置滑点容忍、只平仓模式、Maker 超时升级、盘口陈旧门槛与对账漂移护栏，
 * 保存后立即热生效并由内核持久化。
 */
import { computed, onMounted, shallowRef, watch } from 'vue'
import { Shield } from 'lucide-vue-next'
import { api } from '@/api/client'
import { usePanelStore } from '@/stores/panel'
import Card from '@/components/ui/card/Card.vue'
import CardHeader from '@/components/ui/card/CardHeader.vue'
import Badge from '@/components/ui/badge/Badge.vue'
import Button from '@/components/ui/button/Button.vue'
import Switch from '@/components/ui/switch/Switch.vue'
import AlertBanner from '@/components/ui/alert/AlertBanner.vue'

const panelStore = usePanelStore()
const activeAccountId = computed(() => panelStore.activeAccount ?? 'default')

const rtMaxSlippage = shallowRef('0.02')
const rtCloseOnly = shallowRef(false)
const rtEntryMakerTimeoutMs = shallowRef(5000)
const rtMaxOrderbookStaleMs = shallowRef(15000)
const rtReconcileIntervalSecs = shallowRef(300)
const rtReconcileDriftPct = shallowRef('0.01')
const rtReconcileDriftUsd = shallowRef('5')
const rtBusy = shallowRef(false)
const rtErr = shallowRef<string | null>(null)
const rtMsg = shallowRef<string | null>(null)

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
      reason: 'webui settings risk',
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
      rtMsg.value = `已保存账户 ${s.accountId} 的运行护栏并热生效（${res.persisted ? '已持久化保存' : '仅内存生效'}）。`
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
  void loadRuntimeSettings()
})
</script>

<template>
  <Card class="mt-3.5">
    <CardHeader label="账户运行护栏">
      <template #icon>
        <Shield />
      </template>
      <template #action>
        <Badge variant="outline">账户：{{ activeAccountId }}</Badge>
      </template>
    </CardHeader>
    <p class="mb-3 text-[11.5px] leading-snug text-faint-fg">
      以下运营护栏按当前账户独立持久化保存，保存后立即热生效，无需编辑 <code class="font-mono text-fg">.env</code> 或重启进程。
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
        {{ rtBusy ? '保存中…' : '保存' }}
      </Button>
    </div>
    <AlertBanner v-if="rtErr" class="mt-3" tone="error">{{ rtErr }}</AlertBanner>
    <AlertBanner v-if="rtMsg" class="mt-3" tone="info">{{ rtMsg }}</AlertBanner>
  </Card>
</template>
