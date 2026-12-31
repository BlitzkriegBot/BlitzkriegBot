<script setup lang="ts">
/**
 * Polymarket 账户钱包凭证配置提醒弹窗。
 *
 * 仅当存在明确绑定 `venue === 'polymarket'` 的账户，且该账户尚未同时解析
 * POLYMARKET_PRIVATE_KEY 与 POLYMARKET_FUNDER_ADDRESS 时弹出提醒，
 * 引导用户补齐该 Polymarket 账户的独立钱包凭证。不会拦截 predictfun / kalshi /
 * polysimulator 或未绑定交易所的账户，并支持点击「稍后配置」暂时关闭。
 *
 * 保存后：
 * 1. 直接将 POLYMARKET_PRIVATE_KEY 与 POLYMARKET_FUNDER_ADDRESS 加密持久化到该账户
 *    并实时热加载；
 * 2. Chainlink 喂价在 2 秒内自动用私钥派生 CLOB L2 凭证并热升级至官方 PolyBolt 60s TWAP。
 *
 * 凭据纪律：组件不持有任何凭据字面量；输入仅存在于表单草稿，保存后立即清空。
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

const REQUIRED_WALLET_KEYS = [
  'POLYMARKET_PRIVATE_KEY',
  'POLYMARKET_FUNDER_ADDRESS',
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
  POLYMARKET_PRIVATE_KEY: '',
  POLYMARKET_FUNDER_ADDRESS: '',
})

const targetPolymarketAccount = computed(
  () => store.accounts.find((a) => a.venue === 'polymarket') ?? null,
)

const targetAccountId = computed(() => targetPolymarketAccount.value?.id ?? 'polymarket')

const resolvedSet = computed(() => {
  const s = new Set<string>()
  for (const row of credRows.value) {
    if (row.plugin === 'polymarket' || row.plugin === 'chainlink') {
      for (const v of row.resolvedVars) s.add(v)
    }
  }
  return s
})

const missingKeys = computed(() =>
  REQUIRED_WALLET_KEYS.filter((k) => !resolvedSet.value.has(k)),
)

const needsWalletSetup = computed(
  () =>
    loaded.value &&
    store.connected &&
    targetPolymarketAccount.value !== null &&
    missingKeys.value.length > 0,
)

const open = computed(() => needsWalletSetup.value && !dismissedAfterSave.value)

const canSubmit = computed(() => {
  if (busy.value) return false
  return missingKeys.value.every((k) => (draft.value[k] ?? '').trim().length > 0)
})

async function checkCredentials(): Promise<void> {
  if (!store.connected || checking.value) return
  const target = targetPolymarketAccount.value
  if (!target) {
    loaded.value = true
    credRows.value = []
    return
  }
  checking.value = true
  try {
    const doc = await api.marketCredentials({ accountId: target.id })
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
  const target = targetPolymarketAccount.value
  if (!target) return
  busy.value = true
  error.value = null
  okMsg.value = null
  try {
    const vars: Record<string, string> = {}
    for (const k of REQUIRED_WALLET_KEYS) {
      const val = (draft.value[k] ?? '').trim()
      if (val) vars[k] = val
    }
    const res = await api.marketCredentialsSet({
      plugin: 'polymarket',
      accountId: target.id,
      vars,
      reason: `panel wallet-setup ${target.id}`,
    })
    if (res.error) throw new Error(res.error)

    okMsg.value = `已为账户 ${target.id} 独立加密保存钱包凭证并热加载至内核。`
    savedThisSession.value = true
    draft.value = {
      POLYMARKET_PRIVATE_KEY: '',
      POLYMARKET_FUNDER_ADDRESS: '',
    }
    await Promise.all([checkCredentials(), store.refreshAccounts()])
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
    <!-- 仅在存在未配齐凭证的 Polymarket 账户时弹出；支持「稍后配置」关闭，避免阻塞其他交易所操作 -->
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
              请为 {{ targetAccountId }} 账户配置 Polymarket 钱包凭证
            </h3>
            <p class="mt-0.5 text-[11.5px] text-faint-fg">
              模拟盘（DRY）与实盘（LIVE）一视同仁 · 缺少钱包凭证将无法接入官方 PolyBolt 行情与正确交易
            </p>
          </div>
          <Badge variant="down" dot>必须配置</Badge>
        </div>

        <!-- Body -->
        <div class="min-h-0 flex-1 space-y-4 overflow-y-auto px-5 py-4">
          <div class="rounded-md border border-down/30 bg-down/10 px-3.5 py-2.5 text-[12px] leading-relaxed text-fg">
            检测到内核缺失
            <code class="font-mono font-semibold text-down">POLYMARKET_PRIVATE_KEY</code> 或
            <code class="font-mono font-semibold text-down">POLYMARKET_FUNDER_ADDRESS</code>。
            填写下方钱包信息后，系统将直接配置至账户 <code class="font-mono font-semibold">{{ targetAccountId }}</code> 并通过钱包私钥自动派生
            <code class="font-mono">API_KEY / SECRET / PASSPHRASE</code>，<strong>2 秒内热加载生效，无需重启</strong>。
          </div>

          <!-- Wallet credential form -->
          <div class="space-y-2.5">
            <div class="flex items-center justify-between">
              <div class="flex items-center gap-1.5">
                <KeyRound class="size-3.5 text-primary" />
                <span class="label-micro">{{ targetAccountId }} 账户钱包配置（仅下行加密落盘，永不回显）</span>
              </div>
              <span class="text-[11px] text-faint-fg">
                已解析 {{ REQUIRED_WALLET_KEYS.length - missingKeys.length }}/{{ REQUIRED_WALLET_KEYS.length }}
              </span>
            </div>

            <div class="space-y-2.5">
              <div>
                <label
                  for="guard-POLYMARKET_PRIVATE_KEY"
                  class="flex items-center justify-between font-mono text-[11.5px]"
                >
                  <span :class="resolvedSet.has('POLYMARKET_PRIVATE_KEY') ? 'text-up' : 'text-fg'">
                    POLYMARKET_PRIVATE_KEY *
                  </span>
                  <span :class="resolvedSet.has('POLYMARKET_PRIVATE_KEY') ? 'text-up' : 'text-down'">
                    {{ resolvedSet.has('POLYMARKET_PRIVATE_KEY') ? '已配置' : '缺失' }}
                  </span>
                </label>
                <Input
                  id="guard-POLYMARKET_PRIVATE_KEY"
                  v-model="draft.POLYMARKET_PRIVATE_KEY"
                  type="password"
                  class="mt-1 font-mono"
                  autocomplete="off"
                  spellcheck="false"
                  :placeholder="resolvedSet.has('POLYMARKET_PRIVATE_KEY') ? '当前已解析（留空保持不变）' : '0x 开头的 64 位十六进制 Polygon 钱包私钥'"
                  :disabled="busy"
                />
              </div>

              <div>
                <label
                  for="guard-POLYMARKET_FUNDER_ADDRESS"
                  class="flex items-center justify-between font-mono text-[11.5px]"
                >
                  <span :class="resolvedSet.has('POLYMARKET_FUNDER_ADDRESS') ? 'text-up' : 'text-fg'">
                    POLYMARKET_FUNDER_ADDRESS *
                  </span>
                  <span :class="resolvedSet.has('POLYMARKET_FUNDER_ADDRESS') ? 'text-up' : 'text-down'">
                    {{ resolvedSet.has('POLYMARKET_FUNDER_ADDRESS') ? '已配置' : '缺失' }}
                  </span>
                </label>
                <Input
                  id="guard-POLYMARKET_FUNDER_ADDRESS"
                  v-model="draft.POLYMARKET_FUNDER_ADDRESS"
                  type="text"
                  class="mt-1 font-mono"
                  autocomplete="off"
                  spellcheck="false"
                  :placeholder="resolvedSet.has('POLYMARKET_FUNDER_ADDRESS') ? '当前已解析（留空保持不变）' : '0x 开头的 Polymarket 资金/代理钱包地址'"
                  :disabled="busy"
                />
              </div>
            </div>
          </div>

          <!-- Tutorial section -->
          <div class="rounded-md border border-line bg-panel-2 px-3.5 py-3">
            <div class="flex items-center gap-1.5 text-[12px] font-semibold text-fg">
              <BookOpen class="size-3.5 text-primary" />
              <span>获取教程：私钥和代理地址在哪里找？</span>
            </div>
            <ol class="mt-2 list-decimal space-y-1.5 pl-4 text-[11.5px] leading-relaxed text-muted-fg">
              <li>
                <strong class="text-fg">POLYMARKET_PRIVATE_KEY（钱包私钥）</strong>：在 MetaMask / Rabby / Phantom 钱包中点击账户详情 →「导出私钥（Export Private Key）」复制 <code class="font-mono text-fg">0x...</code>。若仅用于模拟盘（DRY）或行情鉴权，推荐新建一个 <strong>0 余额空钱包</strong>。内核会自动派生全部 3 项 CLOB L2 凭证，无需手动申请 API Key。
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
                点击下方「保存并配置 {{ targetAccountId }} 账户」后，系统将本地加密持久化保存并热加载，<strong>2 秒内自动接入官方 PolyBolt Chainlink 60s TWAP</strong>。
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
              v-else
              variant="ghost"
              size="sm"
              :disabled="busy"
              @click="dismissedAfterSave = true"
            >
              稍后配置
            </Button>
            <Button
              variant="gold"
              size="sm"
              :disabled="!canSubmit"
              @click="submit"
            >
              {{ busy ? '保存中…' : `保存并配置 ${targetAccountId} 账户` }}
            </Button>
          </div>
        </div>
      </div>
    </div>
  </Teleport>
</template>
