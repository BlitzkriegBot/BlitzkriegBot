<script setup lang="ts">
/**
 * 添加账户弹层 —— 支持同一交易所添加多个独立账户，每个账户独立加密保存
 * 自己的 API 凭据并即时热加载，彻底告别全局环境变量耦合。
 *
 * 凭据纪律：组件不持有任何凭据字面量；draft 只存在于输入框，保存后清空；
 * 凭据值仅经 `market.credentials.set` 下行，绝不随 `account.create` 传递。
 */
import { computed, ref, watch } from 'vue'
import { Plus, ShieldCheck, BookOpen, ExternalLink } from 'lucide-vue-next'
import { api, type PluginCredentialRowDoc } from '@/api/client'
import Button from '@/components/ui/button/Button.vue'
import Input from '@/components/ui/input/Input.vue'
import Select from '@/components/ui/select/Select.vue'
import Badge from '@/components/ui/badge/Badge.vue'

const props = defineProps<{
  open: boolean
  /** 已注册的行情插件名（= 可选交易所集合），来自 store.plugins。 */
  venues: string[]
  /** 当前已存在的账户 ID 列表，用于自动生成不冲突的默认 ID 并做重复校验。 */
  existingIds?: string[]
}>()

const emit = defineEmits<{
  'update:open': [v: boolean]
  /** 建户成功。 */
  created: [id: string]
}>()

const venue = ref('')
const accountId = ref('')
const idTouched = ref(false)
const name = ref('')
const credDraft = ref<Record<string, string>>({})
const allCredRows = ref<PluginCredentialRowDoc[]>([])
const busy = ref(false)
const error = ref<string | null>(null)
const okMsg = ref<string | null>(null)
const createdId = ref<string | null>(null)

const existingIdSet = computed(() => new Set((props.existingIds ?? []).map((id) => id.trim())))

const credRow = computed<PluginCredentialRowDoc | null>(
  () => allCredRows.value.find((r) => r.plugin === venue.value) ?? null,
)

const requiredVenueVars = computed(() => credRow.value?.requiredVars ?? [])

const idError = computed<string | null>(() => {
  const id = accountId.value.trim()
  if (!id) return '请输入账户 ID'
  if (id === 'default') return 'default 为保留账户名，请换一个 ID'
  if (!/^[A-Za-z0-9][A-Za-z0-9_-]{0,47}$/.test(id)) {
    return '仅支持字母、数字、下划线或连字符（最长 48 位）'
  }
  if (existingIdSet.value.has(id)) return `账户 ID「${id}」已存在，请换一个`
  return null
})

const missingCredCount = computed(
  () => requiredVenueVars.value.filter((v) => (credDraft.value[v] ?? '').trim() === '').length,
)

const canSubmit = computed(
  () => venue.value.trim() !== '' && idError.value === null && !busy.value,
)

function suggestAccountId(targetVenue: string): string {
  const base = targetVenue.trim()
  if (!base) return ''
  if (!existingIdSet.value.has(base)) return base
  let n = 2
  while (existingIdSet.value.has(`${base}_${n}`)) n += 1
  return `${base}_${n}`
}

/** 拉取内核各交易所所需的凭据变量名表（只读变量名，绝不读取他人凭据状态）。 */
async function loadRequirements(): Promise<void> {
  try {
    const doc = await api.marketCredentials()
    allCredRows.value = Array.isArray(doc.rows) ? doc.rows : []
  } catch {
    allCredRows.value = []
  }
}

watch(
  () => props.open,
  async (v) => {
    if (!v) return
    venue.value = ''
    accountId.value = ''
    idTouched.value = false
    name.value = ''
    credDraft.value = {}
    allCredRows.value = []
    error.value = null
    okMsg.value = null
    createdId.value = null
    if (props.venues.length) {
      venue.value = props.venues[0] ?? ''
      accountId.value = suggestAccountId(venue.value)
    }
    await loadRequirements()
  },
)

watch(venue, (next) => {
  credDraft.value = {}
  if (!idTouched.value) {
    accountId.value = suggestAccountId(next)
  }
})

function onAccountIdInput(): void {
  idTouched.value = true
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
  const id = accountId.value.trim()
  try {
    // 第一步：建户（仅携带身份与交易所绑定，绝不携带凭据值）
    const created = await api.accountCreate({
      id,
      name: name.value.trim() || undefined,
      venue: venue.value,
      reason: 'panel add-account',
    })
    if (created.error) throw new Error(created.error)
    createdId.value = id

    // 第二步：将该账户专属的 API 凭据加密落盘并实时热挂载该账户执行器
    const vars = Object.fromEntries(
      Object.entries(credDraft.value)
        .map(([k, v]) => [k, v.trim()])
        .filter(([, v]) => v !== ''),
    )
    if (Object.keys(vars).length > 0) {
      let credError: string | null = null
      let written: string[] = []
      try {
        const cred = await api.marketCredentialsSet({
          plugin: venue.value,
          accountId: id,
          vars,
          reason: `panel add-account ${id}`,
        })
        if (cred.error) credError = cred.error
        else written = cred.written ?? []
      } catch (e) {
        credError = e instanceof Error ? e.message : String(e)
      }
      if (credError) {
        okMsg.value = `账户 ${id} 已创建；独立 API 凭据写入被拒：${credError}（可在账户列表点钥匙图标补填）`
        emit('created', id)
        return
      }
      okMsg.value = `账户 ${id} 已创建，已独立加密保存 ${written.length} 项 API 凭据并热加载生效。`
    } else {
      okMsg.value = `账户 ${id} 已创建（暂未填写 API 凭据；Live 下需在账户列表点钥匙图标补充独立凭据）。`
    }

    emit('created', id)
    credDraft.value = {}
    idTouched.value = false
    accountId.value = suggestAccountId(venue.value)
  } catch (e) {
    error.value = e instanceof Error ? e.message : String(e)
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <Teleport to="body">
    <!-- 仅保留弹窗本体为交互触控区：禁用灰色遮罩点击关闭，避免误触丢失已填表单内容 -->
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
              支持同一交易所添加多个独立账户；每个账户独立加密保管自己的 API 凭证并热加载生效（绑定即启用）。
            </p>
          </div>

          <!-- 第二步：账户 ID（支持自定义，实现同所多账户） -->
          <div class="grid grid-cols-1 gap-3 sm:grid-cols-2">
            <div>
              <label class="label-micro" for="add-acct-id">账户 ID（必填）</label>
              <Input
                id="add-acct-id"
                v-model="accountId"
                class="mt-1 font-mono"
                placeholder="例如 polymarket_2"
                :disabled="busy"
                autocomplete="off"
                spellcheck="false"
                @input="onAccountIdInput"
              />
              <p v-if="idError" class="mt-1 text-[11px] text-down">{{ idError }}</p>
            </div>
            <div>
              <label class="label-micro" for="add-acct-name">显示名（可选）</label>
              <Input
                id="add-acct-name"
                v-model="name"
                class="mt-1"
                placeholder="例如 主仓 / 小资金号"
                :disabled="busy"
                autocomplete="off"
              />
            </div>
          </div>

          <!-- 第三步：该账户专属 API 凭据（按账户隔离，绝不复用全局或他人凭据） -->
          <div v-if="venue && requiredVenueVars.length" class="space-y-2 rounded-md border border-line bg-panel-2/60 p-3">
            <div class="flex items-center justify-between">
              <div class="flex items-center gap-1.5">
                <ShieldCheck class="size-3.5 text-primary" />
                <span class="label-micro">{{ venue }} 独立 API 凭据（仅归属此账户）</span>
              </div>
              <Badge v-if="missingCredCount === 0" variant="up" dot>已填齐</Badge>
              <Badge v-else variant="down" dot>待填 {{ missingCredCount }} 项</Badge>
            </div>
            <div class="space-y-2">
              <div v-for="v in requiredVenueVars" :key="v">
                <label
                  class="flex items-center justify-between font-mono text-[11px]"
                  :for="`cred-${v}`"
                >
                  <span class="text-fg">{{ v }}</span>
                  <span :class="(credDraft[v] ?? '').trim() ? 'text-up' : 'text-faint-fg'">
                    {{ (credDraft[v] ?? '').trim() ? '已输入' : 'Live 必填' }}
                  </span>
                </label>
                <Input
                  :id="`cred-${v}`"
                  v-model="credDraft[v]"
                  type="password"
                  class="mt-0.5 font-mono"
                  autocomplete="off"
                  spellcheck="false"
                  :placeholder="`请输入此账户专属的 ${v}`"
                  :disabled="busy"
                />
              </div>
            </div>
          </div>

          <!-- 获取教程 -->
          <div class="rounded-md border border-line bg-panel-2 px-3 py-2.5">
            <div class="flex items-center gap-1.5 text-[11.5px] font-semibold text-fg">
              <BookOpen class="size-3.5 text-primary" />
              <span>独立凭证说明</span>
            </div>
            <ol class="mt-1.5 list-decimal space-y-1 pl-4 text-[11px] leading-relaxed text-muted-fg">
              <li>
                每个账户的私钥 / API Key 均按账户 ID 单独使用 AES-256-GCM 加密存储，互不串号；删除账户时会自动销毁该账户的专属凭证并停止其执行器。
              </li>
              <li v-if="venue === 'polymarket'">
                Polymarket 账户需填写 <code class="font-mono text-fg">POLYMARKET_PRIVATE_KEY</code> 与 <code class="font-mono text-fg">POLYMARKET_FUNDER_ADDRESS</code>（可在
                <a
                  href="https://polymarket.com"
                  target="_blank"
                  rel="noopener noreferrer"
                  class="inline-flex items-center gap-0.5 text-primary underline underline-offset-2"
                >
                  Polymarket 官网
                  <ExternalLink class="size-2.5" />
                </a>
                右上角头像 → Profile / Deposit 查看）。
              </li>
              <li v-else-if="venue === 'predictfun'">
                Predict.fun 账户仅需填写 <code class="font-mono text-fg">PREDICT_API_KEY</code> 与 <code class="font-mono text-fg">PREDICT_PRIVATE_KEY</code>（在
                <a
                  href="https://predict.fun"
                  target="_blank"
                  rel="noopener noreferrer"
                  class="inline-flex items-center gap-0.5 text-primary underline underline-offset-2"
                >
                  Predict.fun
                  <ExternalLink class="size-2.5" />
                </a>
                账户设置生成 API Key 并填写签名钱包私钥，无需 Polymarket API）。
              </li>
              <li v-else-if="venue === 'kalshi'">
                Kalshi 账户仅需填写 <code class="font-mono text-fg">KALSHI_API_KEY_ID</code> 与 <code class="font-mono text-fg">KALSHI_RSA_PRIVATE_KEY</code>（在
                <a
                  href="https://kalshi.com/account/profile"
                  target="_blank"
                  rel="noopener noreferrer"
                  class="inline-flex items-center gap-0.5 text-primary underline underline-offset-2"
                >
                  Kalshi 账户 API 页
                  <ExternalLink class="size-2.5" />
                </a>
                创建 Key ID 并粘贴下载的 RSA PEM 私钥全文，无需 Polymarket API）。
              </li>
              <li v-else-if="venue === 'polysimulator'">
                PolySimulator 账户仅需填写 <code class="font-mono text-fg">POLYSIM_API_KEY</code>（由 PolySimulator 模拟盘签发，无需 Polymarket API）。
              </li>
              <li v-else>
                仅需填写上方当前所选交易所自身的独立 API 凭据，无需其他交易所密钥。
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
