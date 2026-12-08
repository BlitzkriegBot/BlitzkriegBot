<script setup lang="ts">
/**
 * Polymarket PolyBolt 鉴权凭证强制检查弹窗。
 *
 * 当启用账户包含 polymarket / polysimulator（含未绑定但激活了 Polymarket/PolySim 的默认账户）
 * 且内核既未解析 POLYMARKET_PRIVATE_KEY 也未解析全 3 项 CLOB L2 凭证时，强制弹出拦截。
 *
 * 推荐方式：仅填写 POLYMARKET_PRIVATE_KEY（钱包私钥，0 余额专用行情钱包即可），内核通过
 * EIP-712 L1 签名自动派生并填充 API_KEY / SECRET / PASSPHRASE，2 秒内热加载接入官方 PolyBolt。
 *
 * 凭据纪律（§9.4）：组件不持有任何凭据字面量；输入仅存在于表单草稿，保存后立即清空。
 */
import { computed, onMounted, ref, watch } from 'vue'
import {
  ShieldAlert,
  KeyRound,
  BookOpen,
  CheckCircle2,
  RefreshCw,
  ChevronDown,
  ChevronUp,
} from 'lucide-vue-next'
import { usePanelStore } from '@/stores/panel'
import { api, type PluginCredentialRowDoc } from '@/api/client'
import Button from '@/components/ui/button/Button.vue'
import Input from '@/components/ui/input/Input.vue'
import Badge from '@/components/ui/badge/Badge.vue'

const MANUAL_L2_KEYS = [
  'POLYMARKET_API_KEY',
  'POLYMARKET_SECRET',
  'POLYMARKET_PASSPHRASE',
] as const

const store = usePanelStore()

const credRows = ref<PluginCredentialRowDoc[]>([])
const loaded = ref(false)
const checking = ref(false)
const busy = ref(false)
const showManual = ref(false)
const savedThisSession = ref(false)
const dismissedAfterSave = ref(false)
const error = ref<string | null>(null)
const okMsg = ref<string | null>(null)

const privateKeyDraft = ref('')
const manualDraft = ref<Record<string, string>>({
  POLYMARKET_API_KEY: '',
  POLYMARKET_SECRET: '',
  POLYMARKET_PASSPHRASE: '',
})

function isPolyVenue(v: string | undefined): boolean {
  const s = (v ?? '').trim().toLowerCase()
  return s === 'polymarket' || s === 'polysimulator' || s === 'polysim'
}

const hasPolyPluginRegistered = computed(() =>
  credRows.value.some((r) => isPolyVenue(r.plugin)),
)

const matchedAccounts = computed(() =>
  store.accounts.filter((a) => {
    const enabled = a.status !== 'disabled' && a.tradingEnabled !== false
    if (!enabled) return false
    if (isPolyVenue(a.venue)) return true
    if (!a.venue && (isPolyVenue(store.activeAccountVenue) || hasPolyPluginRegistered.value)) {
      return true
    }
    return false
  }),
)

const resolvedSet = computed(() => {
  const s = new Set<string>()
  for (const row of credRows.value) {
    if (row.plugin === 'chainlink' || row.plugin === 'polymarket') {
      for (const v of row.resolvedVars) s.add(v)
    }
  }
  return s
})

const hasPrivateKey = computed(() => resolvedSet.value.has('POLYMARKET_PRIVATE_KEY'))
const missingManualKeys = computed(() =>
  MANUAL_L2_KEYS.filter((k) => !resolvedSet.value.has(k)),
)
const hasManualL2 = computed(() => missingManualKeys.value.length === 0)

const isReady = computed(() => hasPrivateKey.value || hasManualL2.value)

const needsCredentials = computed(
  () =>
    loaded.value &&
    store.connected &&
    matchedAccounts.value.length > 0 &&
    !isReady.value,
)

const open = computed(() => needsCredentials.value && !dismissedAfterSave.value)

const canSubmit = computed(() => {
  if (busy.value) return false
  if (privateKeyDraft.value.trim().length > 0) return true
  if (showManual.value) {
    return missingManualKeys.value.every((k) => (manualDraft.value[k] ?? '').trim().length > 0)
  }
  return false
})

async function checkCredentials(): Promise<void> {
  if (!store.connected || checking.value) return
  checking.value = true
  try {
    const doc = await api.marketCredentials()
    credRows.value = Array.isArray(doc.rows) ? doc.rows : []
    loaded.value = true
    if (isReady.value) {
      dismissedAfterSave.value = false
      savedThisSession.value = false
    }
  } catch {
    // 网关不可达时交由壳层全局离线横幅处理，不误弹凭证拦截
  } finally {
    checking.value = false
  }
}

async function submit(): Promise<void> {
  if (!canSubmit.value) return
  busy.value = true
  error.value = null
  okMsg.value = null
  try {
    const vars: Record<string, string> = {}
    const pk = privateKeyDraft.value.trim()
    if (pk) {
      vars.POLYMARKET_PRIVATE_KEY = pk
    }
    if (showManual.value) {
      for (const k of MANUAL_L2_KEYS) {
        const val = (manualDraft.value[k] ?? '').trim()
        if (val) vars[k] = val
      }
    }
    const res = await api.marketCredentialsSet({
      plugin: 'chainlink',
      vars,
      reason: 'panel polybolt-auto-derive-creds-guard',
    })
    if (res.error) throw new Error(res.error)
    okMsg.value = pk
      ? '已加密保存钱包私钥并热加载至内核；Chainlink 将在 2 秒内自动通过 EIP-712 派生 CLOB L2 凭证并接入官方 PolyBolt 60s TWAP。'
      : '已加密保存 CLOB L2 凭证并热加载至内核，无需重启核心进程。'
    savedThisSession.value = true
    privateKeyDraft.value = ''
    manualDraft.value = {
      POLYMARKET_API_KEY: '',
      POLYMARKET_SECRET: '',
      POLYMARKET_PASSPHRASE: '',
    }
    await checkCredentials()
  } catch (e) {
    error.value = e instanceof Error ? e.message : String(e)
  } finally {
    busy.value = false
  }
}

watch(
  () => [store.connected, store.accounts.length],
  ([connected]) => {
    if (connected) void checkCredentials()
  },
)

onMounted(() => {
  if (store.connected) void checkCredentials()
})
</script>

<template>
  <Teleport to="body">
    <!-- 强制弹窗：禁用遮罩点击关闭，不提供未保存跳过入口 -->
    <div
      v-if="open"
      role="alertdialog"
      aria-modal="true"
      aria-labelledby="poly-creds-guard-title"
      class="fixed inset-0 z-[60] flex items-center justify-center bg-black/75 p-4 backdrop-blur-xs"
    >
      <div class="flex max-h-[90dvh] w-full max-w-xl flex-col rounded-lg border border-down/40 bg-panel-solid shadow-2xl">
        <!-- Header -->
        <div class="flex items-center gap-2.5 border-b border-line px-5 py-3.5">
          <ShieldAlert class="size-5 shrink-0 text-down" />
          <div class="min-w-0 flex-1">
            <h3 id="poly-creds-guard-title" class="text-[14px] font-semibold text-fg">
              缺少 Polymarket 钱包私钥 / CLOB L2 凭证，将无法正确交易
            </h3>
            <p class="mt-0.5 text-[11.5px] text-faint-fg">
              当前启用账户包含 Polymarket / PolySim（{{ matchedAccounts.map((a) => a.name || a.id).join('、') }}）
            </p>
          </div>
          <Badge variant="down" dot>必须配置</Badge>
        </div>

        <!-- Body -->
        <div class="min-h-0 flex-1 space-y-4 overflow-y-auto px-5 py-4">
          <div class="rounded-md border border-down/30 bg-down/10 px-3.5 py-2.5 text-[12px] leading-relaxed text-fg">
            缺少 PolyBolt 鉴权凭证时，无法接入官方 Chainlink 60s TWAP 结算价，<strong>将无法正确交易</strong>。
            <strong>只需填写下方钱包私钥（<code class="font-mono font-semibold text-down">POLYMARKET_PRIVATE_KEY</code>）</strong>，内核会自动通过 EIP-712 签名派生并填充
            <code class="font-mono">API_KEY / SECRET / PASSPHRASE</code>，2 秒内热加载生效，无需重启。
          </div>

          <!-- Primary: single wallet private key input -->
          <div class="space-y-2">
            <div class="flex items-center justify-between">
              <div class="flex items-center gap-1.5">
                <KeyRound class="size-3.5 text-primary" />
                <span class="label-micro">推荐：仅填钱包私钥（内核自动派生全部 3 项 CLOB L2 凭证）</span>
              </div>
              <span class="text-[11px]" :class="hasPrivateKey ? 'text-up' : 'text-down'">
                {{ hasPrivateKey ? '已配置' : '缺失' }}
              </span>
            </div>
            <div>
              <label for="guard-pk" class="font-mono text-[11.5px] text-fg">
                POLYMARKET_PRIVATE_KEY
              </label>
              <Input
                id="guard-pk"
                v-model="privateKeyDraft"
                type="password"
                class="mt-1 font-mono"
                autocomplete="off"
                spellcheck="false"
                placeholder="0x 开头的 64 位十六进制 Polygon 钱包私钥（0 余额空钱包即可）"
                :disabled="busy"
              />
            </div>
          </div>

          <!-- Optional collapsible manual L2 inputs -->
          <div class="rounded-md border border-line bg-panel-2/60 px-3.5 py-2.5">
            <button
              type="button"
              class="flex w-full items-center justify-between text-left text-[11.5px] font-medium text-muted-fg hover:text-fg"
              @click="showManual = !showManual"
            >
              <span>高级选项：手动填写 3 项 CLOB L2 凭证（切勿填写网页端 Builder Key）</span>
              <ChevronUp v-if="showManual" class="size-3.5" />
              <ChevronDown v-else class="size-3.5" />
            </button>
            <div v-if="showManual" class="mt-2.5 space-y-2">
              <p class="text-[11px] text-down">
                注意：PolyBolt 仅接受钱包通过 <code class="font-mono">createOrDeriveApiKey()</code> 派生的 CLOB L2 凭证，网页端 Builder / Relayer Key 会返回 <code class="font-mono">auth_invalid</code>。
              </p>
              <div v-for="k in MANUAL_L2_KEYS" :key="k">
                <label
                  :for="`guard-${k}`"
                  class="flex items-center justify-between font-mono text-[11px]"
                >
                  <span :class="resolvedSet.has(k) ? 'text-up' : 'text-fg'">{{ k }}</span>
                  <span :class="resolvedSet.has(k) ? 'text-up' : 'text-down'">
                    {{ resolvedSet.has(k) ? '已配置' : '缺失' }}
                  </span>
                </label>
                <Input
                  :id="`guard-${k}`"
                  v-model="manualDraft[k]"
                  type="password"
                  class="mt-0.5 font-mono"
                  autocomplete="off"
                  spellcheck="false"
                  :placeholder="resolvedSet.has(k) ? '当前已解析（留空保持不变）' : `请输入 ${k}`"
                  :disabled="busy"
                />
              </div>
            </div>
          </div>

          <!-- Tutorial section -->
          <div class="rounded-md border border-line bg-panel-2 px-3.5 py-3">
            <div class="flex items-center gap-1.5 text-[12px] font-semibold text-fg">
              <BookOpen class="size-3.5 text-primary" />
              <span>获取教程：如何获取钱包私钥？</span>
            </div>
            <ol class="mt-2 list-decimal space-y-1.5 pl-4 text-[11.5px] leading-relaxed text-muted-fg">
              <li>
                <strong>最安全做法（模拟/行情专用）</strong>：在 MetaMask / Rabby / Phantom 中新建一个 <strong>0 余额的全新 Polygon 钱包</strong>，点击钱包账户详情 →「导出私钥（Export Private Key）」复制 <code class="font-mono text-fg">0x...</code>。
              </li>
              <li>
                <strong>已有实盘钱包</strong>：若已在 Polymarket 使用外部钱包（EOA），直接导出对应签名钱包的私钥即可；内核仅将其加密保存在本地 SQLite，绝不上传或回显。
              </li>
              <li>
                粘贴至上方 <code class="font-mono text-fg">POLYMARKET_PRIVATE_KEY</code> 输入框点击「保存并自动派生」，内核将在 <strong>2 秒内自动向 CLOB 派生 L2 凭证并热切换至官方 PolyBolt Chainlink 60s TWAP</strong>，无需重启。
              </li>
            </ol>
          </div>

          <div
            v-if="okMsg"
            class="flex items-start gap-2 rounded-md border border-up/35 bg-up/10 px-3 py-2 text-[12px] text-up"
          >
            <CheckCircle2 class="mt-0.5 size-4 shrink-0" />
            <span>{{ okMsg }}</span>
          </div>
          <p v-if="error" class="break-words text-[12px] text-down">{{ error }}</p>
        </div>

        <!-- Footer -->
        <div class="flex flex-wrap items-center justify-between gap-2 border-t border-line px-5 py-3">
          <Button
            variant="ghost"
            size="sm"
            :disabled="checking || busy"
            @click="checkCredentials"
          >
            <RefreshCw class="mr-1.5 size-3.5" :class="{ 'animate-spin': checking }" />
            重新检测状态
          </Button>
          <div class="flex items-center gap-2">
            <Button
              v-if="savedThisSession"
              variant="ghost"
              size="sm"
              @click="dismissedAfterSave = true"
            >
              关闭窗口
            </Button>
            <Button
              variant="gold"
              size="sm"
              :disabled="!canSubmit"
              @click="submit"
            >
              {{ busy ? '保存中…' : '保存并自动派生' }}
            </Button>
          </div>
        </div>
      </div>
    </div>
  </Teleport>
</template>
