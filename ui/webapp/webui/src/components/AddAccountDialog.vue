<script setup lang="ts">
/**
 * 添加账户弹层（#517）—— 绑定即启用的账户录入面。
 *
 * 规则：创建账户（dry 与 live 一视同仁）必须配置钱包 POLYMARKET_PRIVATE_KEY 与
 * POLYMARKET_FUNDER_ADDRESS（若内核尚未解析，则表单必填，否则禁止创建）。
 * 内核会通过 POLYMARKET_PRIVATE_KEY 自动派生 PolyBolt CLOB L2 凭证并热加载生效。
 *
 * 凭据纪律（§9.4）：组件不持有任何凭据字面量；draft 只存在于输入框，保存后清空。
 */
import { computed, ref, watch } from 'vue'
import { Plus, ShieldCheck, BookOpen, ExternalLink } from 'lucide-vue-next'
import { api, type PluginCredentialRowDoc } from '@/api/client'
import Button from '@/components/ui/button/Button.vue'
import Input from '@/components/ui/input/Input.vue'
import Select from '@/components/ui/select/Select.vue'
import Badge from '@/components/ui/badge/Badge.vue'

const WALLET_KEYS = ['POLYMARKET_PRIVATE_KEY', 'POLYMARKET_FUNDER_ADDRESS'] as const

const props = defineProps<{
  open: boolean
  /** 已注册的行情插件名（= 可选交易所集合），来自 store.plugins。 */
  venues: string[]
}>()

const emit = defineEmits<{
  'update:open': [v: boolean]
  /** 建户成功（凭据可能部分失败 —— 见 ok 结果文本）。 */
  created: [id: string]
}>()

const venue = ref('')
const name = ref('')
const credDraft = ref<Record<string, string>>({})
const walletDraft = ref<Record<string, string>>({
  POLYMARKET_PRIVATE_KEY: '',
  POLYMARKET_FUNDER_ADDRESS: '',
})
const allCredRows = ref<PluginCredentialRowDoc[]>([])
const busy = ref(false)
const error = ref<string | null>(null)
const okMsg = ref<string | null>(null)
const createdId = ref<string | null>(null)

const credRow = computed<PluginCredentialRowDoc | null>(
  () => allCredRows.value.find((r) => r.plugin === venue.value) ?? null,
)

const walletResolvedSet = computed(() => {
  const s = new Set<string>()
  for (const row of allCredRows.value) {
    if (row.plugin === 'polymarket' || row.plugin === 'chainlink') {
      for (const v of row.resolvedVars) s.add(v)
    }
  }
  return s
})

/** 除钱包必填两项外、该交易所额外需要的凭据（如 POLYSIM_API_KEY / KALSHI_*）。 */
const extraVenueVars = computed(() =>
  (credRow.value?.requiredVars ?? []).filter(
    (v) => !(WALLET_KEYS as readonly string[]).includes(v),
  ),
)

const missingWalletKeys = computed(() =>
  WALLET_KEYS.filter(
    (k) => !walletResolvedSet.value.has(k) && (walletDraft.value[k] ?? '').trim() === '',
  ),
)

const canSubmit = computed(
  () => venue.value.trim() !== '' && missingWalletKeys.value.length === 0 && !busy.value,
)

watch(
  () => props.open,
  async (v) => {
    if (!v) return
    venue.value = ''
    name.value = ''
    credDraft.value = {}
    walletDraft.value = {
      POLYMARKET_PRIVATE_KEY: '',
      POLYMARKET_FUNDER_ADDRESS: '',
    }
    allCredRows.value = []
    error.value = null
    okMsg.value = null
    createdId.value = null
    if (props.venues.length) {
      venue.value = props.venues[0] ?? ''
    }
    await loadRequirements()
  },
)

watch(venue, () => {
  credDraft.value = {}
})

/** 拉取内核凭据解析状态（只有变量名与有无，不含值）。 */
async function loadRequirements(): Promise<void> {
  try {
    const doc = await api.marketCredentials()
    allCredRows.value = Array.isArray(doc.rows) ? doc.rows : []
  } catch {
    allCredRows.value = []
  }
}

function close(): void {
  if (!busy.value) emit('update:open', false)
}

async function submit(): Promise<void> {
  if (!canSubmit.value) return
  busy.value = true
  error.value = null
  okMsg.value = null
  createdId.value = null
  const id = venue.value.trim()
  try {
    // 第一步：强制写入钱包 POLYMARKET_PRIVATE_KEY / POLYMARKET_FUNDER_ADDRESS（dry 与 live 一视同仁）
    const walletVars = Object.fromEntries(
      WALLET_KEYS.map((k) => [k, (walletDraft.value[k] ?? '').trim()]).filter(([, v]) => v !== ''),
    )
    if (Object.keys(walletVars).length > 0) {
      const wRes = await api.marketCredentialsSet({
        plugin: 'polymarket',
        vars: walletVars,
        reason: `panel add-account wallet ${id}`,
      })
      if (wRes.error) {
        throw new Error(`钱包凭证写入失败：${wRes.error}`)
      }
    }

    // 第二步：建户
    const created = await api.accountCreate({
      id,
      name: name.value.trim() || undefined,
      venue: venue.value,
      reason: 'panel add-account',
    })
    if (created.error) throw new Error(created.error)
    createdId.value = id

    // 第三步：若该交易所另有专属凭据（如 POLYSIM_API_KEY / KALSHI_*），一并持久化
    const extraVars = Object.fromEntries(
      Object.entries(credDraft.value).filter(([, v]) => v.trim() !== ''),
    )
    if (Object.keys(extraVars).length) {
      let credError: string | null = null
      let written: string[] = []
      try {
        const cred = await api.marketCredentialsSet({
          plugin: venue.value,
          vars: extraVars,
          reason: `panel add-account ${id}`,
        })
        if (cred.error) credError = cred.error
        else written = cred.written ?? []
      } catch (e) {
        credError = e instanceof Error ? e.message : String(e)
      }
      if (credError) {
        okMsg.value = `账户 ${id} 已创建且钱包凭证已保存；交易所附加凭据写入被拒：${credError}`
        emit('created', id)
        await loadRequirements()
        return
      }
      okMsg.value = `账户 ${id} 已创建，钱包凭证与 ${written.length} 项交易所凭据已加密保存并热加载生效。`
    } else {
      okMsg.value = `账户 ${id} 已创建，钱包凭证已加密保存；内核将在 2 秒内自动派生 PolyBolt L2 凭证并生效。`
    }

    emit('created', id)
    credDraft.value = {}
    walletDraft.value = {
      POLYMARKET_PRIVATE_KEY: '',
      POLYMARKET_FUNDER_ADDRESS: '',
    }
    await loadRequirements()
  } catch (e) {
    error.value = e instanceof Error ? e.message : String(e)
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <Teleport to="body">
    <!-- 仅保留弹窗本体为交互触控区：禁用灰色遮罩点击关闭，避免移动端误触丢失已填表单内容 -->
    <div
      v-if="open"
      class="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4"
    >
      <div class="flex max-h-[88dvh] w-full max-w-lg flex-col rounded-lg border border-line bg-panel-solid shadow-lg">
        <div class="flex items-center gap-2 border-b border-line px-4 py-3">
          <Plus class="size-4 text-primary" />
          <h3 class="text-[13.5px] font-semibold">添加账户</h3>
        </div>

        <div class="min-h-0 flex-1 space-y-3.5 overflow-y-auto px-4 py-3.5">
          <!-- 第一步：选交易所（必选） -->
          <div>
            <label class="label-micro" for="add-acct-venue">交易所（必选）</label>
            <Select
              id="add-acct-venue"
              v-model="venue"
              class="mt-1"
              :options="venues.map((v) => ({ value: v, label: v }))"
              :disabled="busy"
            />
            <p class="mt-1 text-[11px] text-faint-fg">
              一个交易所一个账户；绑定后该账户只能交易所选交易所（绑定即启用）。
            </p>
          </div>

          <!-- 第二步：可选显示名 -->
          <div>
            <label class="label-micro" for="add-acct-name">显示名（可选）</label>
            <Input
              id="add-acct-name"
              v-model="name"
              class="mt-1"
              placeholder="默认用交易所名"
              :disabled="busy"
              autocomplete="off"
            />
          </div>

          <!-- 第三步：钱包必填凭证（dry 与 live 一视同仁） -->
          <div class="space-y-2 rounded-md border border-line bg-panel-2/60 p-3">
            <div class="flex items-center justify-between">
              <div class="flex items-center gap-1.5">
                <ShieldCheck class="size-3.5 text-primary" />
                <span class="label-micro">Polymarket 钱包凭证（必填 · 模拟与实盘一视同仁）</span>
              </div>
              <Badge v-if="missingWalletKeys.length === 0" variant="up" dot>就绪</Badge>
              <Badge v-else variant="down" dot>缺 {{ missingWalletKeys.length }} 项</Badge>
            </div>
            <div class="space-y-2">
              <div>
                <label
                  class="flex items-center justify-between font-mono text-[11px]"
                  for="add-wallet-pk"
                >
                  <span :class="walletResolvedSet.has('POLYMARKET_PRIVATE_KEY') ? 'text-up' : 'text-fg'">
                    POLYMARKET_PRIVATE_KEY *
                  </span>
                  <span :class="walletResolvedSet.has('POLYMARKET_PRIVATE_KEY') ? 'text-up' : 'text-down'">
                    {{ walletResolvedSet.has('POLYMARKET_PRIVATE_KEY') ? '已配置' : '必填' }}
                  </span>
                </label>
                <Input
                  id="add-wallet-pk"
                  v-model="walletDraft.POLYMARKET_PRIVATE_KEY"
                  type="password"
                  class="mt-0.5 font-mono"
                  autocomplete="off"
                  spellcheck="false"
                  :placeholder="walletResolvedSet.has('POLYMARKET_PRIVATE_KEY') ? '已解析（留空保持不变）' : '0x 开头的 Polygon 钱包私钥'"
                  :disabled="busy"
                />
              </div>
              <div>
                <label
                  class="flex items-center justify-between font-mono text-[11px]"
                  for="add-wallet-funder"
                >
                  <span :class="walletResolvedSet.has('POLYMARKET_FUNDER_ADDRESS') ? 'text-up' : 'text-fg'">
                    POLYMARKET_FUNDER_ADDRESS *
                  </span>
                  <span :class="walletResolvedSet.has('POLYMARKET_FUNDER_ADDRESS') ? 'text-up' : 'text-down'">
                    {{ walletResolvedSet.has('POLYMARKET_FUNDER_ADDRESS') ? '已配置' : '必填' }}
                  </span>
                </label>
                <Input
                  id="add-wallet-funder"
                  v-model="walletDraft.POLYMARKET_FUNDER_ADDRESS"
                  type="text"
                  class="mt-0.5 font-mono"
                  autocomplete="off"
                  spellcheck="false"
                  :placeholder="walletResolvedSet.has('POLYMARKET_FUNDER_ADDRESS') ? '已解析（留空保持不变）' : '0x 开头的 Polymarket 代理/钱包地址'"
                  :disabled="busy"
                />
              </div>
            </div>
          </div>

          <!-- 第四步：交易所专属附加凭据（如 POLYSIM_API_KEY / KALSHI_*） -->
          <div v-if="venue && extraVenueVars.length" class="space-y-1.5">
            <div class="flex items-center gap-1.5">
              <ShieldCheck class="size-3.5 text-faint-fg" />
              <span class="label-micro">{{ venue }} 附加 API 凭据</span>
            </div>
            <div v-for="v in extraVenueVars" :key="v">
              <label
                class="flex items-center justify-between font-mono text-[11px]"
                :for="`cred-${v}`"
              >
                <span :class="credRow?.resolvedVars.includes(v) ? 'text-up' : 'text-muted-fg'">{{ v }}</span>
                <span :class="credRow?.resolvedVars.includes(v) ? 'text-up' : 'text-faint-fg'">
                  {{ credRow?.resolvedVars.includes(v) ? '已配置' : '可选/按需' }}
                </span>
              </label>
              <Input
                :id="`cred-${v}`"
                v-model="credDraft[v]"
                type="password"
                class="mt-0.5 font-mono"
                autocomplete="off"
                spellcheck="false"
                :placeholder="credRow?.resolvedVars.includes(v) ? '已解析（留空不覆盖）' : `请输入 ${v}`"
                :disabled="busy"
              />
            </div>
          </div>

          <!-- 钱包获取教程 -->
          <div class="rounded-md border border-line bg-panel-2 px-3 py-2.5">
            <div class="flex items-center gap-1.5 text-[11.5px] font-semibold text-fg">
              <BookOpen class="size-3.5 text-primary" />
              <span>获取教程：私钥与代理地址在哪里找？</span>
            </div>
            <ol class="mt-1.5 list-decimal space-y-1 pl-4 text-[11px] leading-relaxed text-muted-fg">
              <li>
                <strong class="text-fg">POLYMARKET_PRIVATE_KEY（钱包私钥）</strong>：打开 MetaMask / Rabby / Phantom → 账户详情 →「导出私钥（Export Private Key）」复制 <code class="font-mono text-fg">0x...</code>。若仅用于模拟盘或行情鉴权，建议新建一个 <strong>0 余额空钱包</strong>。内核会自动用该私钥派生 PolyBolt CLOB L2 凭证，无需手动申请 API Key。
              </li>
              <li>
                <strong class="text-fg">POLYMARKET_FUNDER_ADDRESS（资金/代理地址）</strong>：登录
                <a
                  href="https://polymarket.com"
                  target="_blank"
                  rel="noopener noreferrer"
                  class="inline-flex items-center gap-0.5 text-primary underline underline-offset-2"
                >
                  Polymarket 官网
                  <ExternalLink class="size-2.5" />
                </a>
                → 点击右上角头像 → <strong>Profile / Deposit</strong> 复制你的 Polymarket 代理钱包地址（<code class="font-mono text-fg">0x...</code>）；若使用 0 余额空钱包测试，直接填写该钱包自身的 <code class="font-mono text-fg">0x</code> 公钥地址即可。
              </li>
            </ol>
          </div>

          <Badge v-if="okMsg" variant="up" dot>已创建 {{ createdId }}</Badge>
          <p v-if="okMsg" class="text-[12px] text-up">{{ okMsg }}</p>
          <p v-if="error" class="break-words text-[12px] text-down">{{ error }}</p>
        </div>

        <div class="flex justify-end gap-2 border-t border-line px-4 py-3">
          <Button variant="ghost" size="sm" :disabled="busy" @click="close">取消</Button>
          <Button variant="gold" size="sm" :disabled="!canSubmit" @click="submit">
            {{ busy ? '创建中…' : (okMsg ? '再建一个' : '创建账户') }}
          </Button>
        </div>
      </div>
    </div>
  </Teleport>
</template>
