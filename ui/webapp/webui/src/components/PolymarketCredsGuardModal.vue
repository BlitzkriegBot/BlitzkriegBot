<script setup lang="ts">
/**
 * Polymarket L2 API 凭证强制检查弹窗。
 *
 * 当启用账户包含 polymarket / polysimulator（含未绑定但激活了 Polymarket/PolySim 的默认账户）
 * 且内核未解析全 POLYMARKET_API_KEY / POLYMARKET_SECRET / POLYMARKET_PASSPHRASE 时，
 * 强制弹出拦截并引导用户完成配置。
 *
 * 凭据纪律（§9.4）：组件不持有任何凭据字面量；输入仅存在于表单草稿，保存后立即清空。
 */
import { computed, onMounted, ref, watch } from 'vue'
import {
  ShieldAlert,
  KeyRound,
  BookOpen,
  ExternalLink,
  CheckCircle2,
  RefreshCw,
} from 'lucide-vue-next'
import { usePanelStore } from '@/stores/panel'
import { api, type PluginCredentialRowDoc } from '@/api/client'
import Button from '@/components/ui/button/Button.vue'
import Input from '@/components/ui/input/Input.vue'
import Badge from '@/components/ui/badge/Badge.vue'

const REQUIRED_KEYS = [
  'POLYMARKET_API_KEY',
  'POLYMARKET_SECRET',
  'POLYMARKET_PASSPHRASE',
] as const

const store = usePanelStore()

const credRows = ref<PluginCredentialRowDoc[]>([])
const loaded = ref(false)
const checking = ref(false)
const busy = ref(false)
const savedThisSession = ref(false)
const dismissedAfterSave = ref(false)
const error = ref<string | null>(null)
const okMsg = ref<string | null>(null)
const draft = ref<Record<string, string>>({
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
    // 未绑定 venue 的启用账户默认可路由至已注册的 polymarket / polysimulator
    if (!a.venue && (isPolyVenue(store.activeAccountVenue) || hasPolyPluginRegistered.value)) {
      return true
    }
    return false
  }),
)

const chainlinkRow = computed<PluginCredentialRowDoc | null>(
  () => credRows.value.find((r) => r.plugin === 'chainlink') ?? null,
)

const resolvedSet = computed(() => new Set(chainlinkRow.value?.resolvedVars ?? []))

const missingKeys = computed(() =>
  REQUIRED_KEYS.filter((k) => !resolvedSet.value.has(k)),
)

const needsCredentials = computed(
  () =>
    loaded.value &&
    store.connected &&
    matchedAccounts.value.length > 0 &&
    missingKeys.value.length > 0,
)

const open = computed(() => needsCredentials.value && !dismissedAfterSave.value)

const canSubmit = computed(() => {
  if (busy.value) return false
  return missingKeys.value.every((k) => (draft.value[k] ?? '').trim().length > 0)
})

async function checkCredentials(): Promise<void> {
  if (!store.connected || checking.value) return
  checking.value = true
  try {
    const doc = await api.marketCredentials()
    credRows.value = Array.isArray(doc.rows) ? doc.rows : []
    loaded.value = true
    if (missingKeys.value.length === 0) {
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
    for (const k of REQUIRED_KEYS) {
      const val = (draft.value[k] ?? '').trim()
      if (val) vars[k] = val
    }
    const res = await api.marketCredentialsSet({
      plugin: 'chainlink',
      vars,
      reason: 'panel polymarket-l2-creds-guard',
    })
    if (res.error) throw new Error(res.error)
    const count = res.written?.length ?? Object.keys(vars).length
    okMsg.value = `已加密保存 ${count} 项 Polymarket L2 凭证并热加载至内核，无需重启核心进程（Chainlink 将自动切换至官方 PolyBolt 60s TWAP）。`
    savedThisSession.value = true
    draft.value = {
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
              缺少 Polymarket L2 API 凭证，将无法正确交易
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
            检测到内核缺失
            <code class="font-mono font-semibold text-down">POLYMARKET_API_KEY</code> /
            <code class="font-mono font-semibold text-down">POLYMARKET_SECRET</code> /
            <code class="font-mono font-semibold text-down">POLYMARKET_PASSPHRASE</code>。
            缺少这三项 L2 凭证将无法连接官方 PolyBolt Chainlink 60s TWAP 结算价并导致交易执行与定价异常，<strong>将无法正确交易</strong>。请先完成下方配置后再继续使用。
          </div>

          <!-- Credential status & form -->
          <div class="space-y-2.5">
            <div class="flex items-center justify-between">
              <div class="flex items-center gap-1.5">
                <KeyRound class="size-3.5 text-primary" />
                <span class="label-micro">立即配置 L2 API 凭证（仅下行加密落盘，永不回显）</span>
              </div>
              <span class="text-[11px] text-faint-fg">
                已解析 {{ REQUIRED_KEYS.length - missingKeys.length }}/{{ REQUIRED_KEYS.length }}
              </span>
            </div>

            <div class="space-y-2">
              <div v-for="k in REQUIRED_KEYS" :key="k">
                <label
                  :for="`guard-${k}`"
                  class="flex items-center justify-between font-mono text-[11.5px]"
                >
                  <span :class="resolvedSet.has(k) ? 'text-up' : 'text-fg'">{{ k }}</span>
                  <span :class="resolvedSet.has(k) ? 'text-up' : 'text-down'">
                    {{ resolvedSet.has(k) ? '已配置' : '缺失' }}
                  </span>
                </label>
                <Input
                  :id="`guard-${k}`"
                  v-model="draft[k]"
                  type="password"
                  class="mt-1 font-mono"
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
              <span>获取教程：这三项 API 凭证在哪里找？</span>
            </div>
            <ol class="mt-2 list-decimal space-y-1.5 pl-4 text-[11.5px] leading-relaxed text-muted-fg">
              <li>
                打开
                <a
                  href="https://polymarket.com/settings?tab=builder"
                  target="_blank"
                  rel="noopener noreferrer"
                  class="inline-flex items-center gap-0.5 font-medium text-primary underline underline-offset-2"
                >
                  Polymarket Builder / API 设置页
                  <ExternalLink class="size-3" />
                </a>
                并连接你的交易钱包（MetaMask / Magic / Phantom 等）完成登录。
              </li>
              <li>
                <strong>方式一（网页直接创建）</strong>：在 Builder / API Keys 面板点击
                <code class="font-mono text-fg">Create API Key</code>，页面会一次性展示
                <code class="font-mono text-fg">API Key</code>、
                <code class="font-mono text-fg">Secret</code> 与
                <code class="font-mono text-fg">Passphrase</code>（关闭弹窗后无法再次查看，请立刻复制）。
              </li>
              <li>
                <strong>方式二（SDK 从钱包私钥派生）</strong>：也可使用 Polymarket 官方
                <code class="font-mono text-fg">@polymarket/clob-client</code> 或
                <code class="font-mono text-fg">py-clob-client</code> 调用
                <code class="font-mono text-fg">createOrDeriveApiKey()</code>，从钱包私钥自动派生上述三项 L2 凭证。
              </li>
              <li>
                将三项分别填入上方输入框点击「保存凭证」，内核会加密持久化并<strong>热加载立即生效（无需重启核心进程）</strong>；Chainlink 喂价将在 2 秒内自动切换至官方 PolyBolt 60s TWAP。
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
              我已保存，稍后重启
            </Button>
            <Button
              variant="gold"
              size="sm"
              :disabled="!canSubmit"
              @click="submit"
            >
              {{ busy ? '保存中…' : '保存凭证' }}
            </Button>
          </div>
        </div>
      </div>
    </div>
  </Teleport>
</template>
