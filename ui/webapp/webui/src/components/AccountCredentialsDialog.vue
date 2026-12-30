<script setup lang="ts">
/**
 * 单账户独立 API 凭据管理弹层 —— 查看某账户自己的凭据就绪状态、更换 API Key
 * 或清空凭据；保存后内核即时热重启该账户执行器，无需重启进程，不影响同所其他账户。
 */
import { computed, ref, watch } from 'vue'
import { KeyRound, ShieldCheck, Trash2 } from 'lucide-vue-next'
import { api, type PluginCredentialRowDoc } from '@/api/client'
import Button from '@/components/ui/button/Button.vue'
import Input from '@/components/ui/input/Input.vue'
import Badge from '@/components/ui/badge/Badge.vue'

const props = defineProps<{
  open: boolean
  accountId: string
  venue: string
}>()

const emit = defineEmits<{
  'update:open': [v: boolean]
  saved: [accountId: string]
}>()

const row = ref<PluginCredentialRowDoc | null>(null)
const draft = ref<Record<string, string>>({})
const loading = ref(false)
const busy = ref(false)
const error = ref<string | null>(null)
const okMsg = ref<string | null>(null)

const requiredVars = computed(() => row.value?.requiredVars ?? [])
const resolvedSet = computed(() => new Set(row.value?.resolvedVars ?? []))
const hasDraftInput = computed(() =>
  Object.values(draft.value).some((v) => v.trim() !== ''),
)

function isSecretVar(varName: string): boolean {
  return !/ADDRESS|FUNDER|ID$/i.test(varName)
}

async function loadStatus(): Promise<void> {
  if (!props.accountId || !props.venue) {
    row.value = null
    return
  }
  loading.value = true
  error.value = null
  try {
    const doc = await api.marketCredentials({ accountId: props.accountId })
    row.value = (doc.rows ?? []).find((r) => r.plugin === props.venue) ?? null
  } catch (e) {
    error.value = e instanceof Error ? e.message : String(e)
    row.value = null
  } finally {
    loading.value = false
  }
}

watch(
  () => [props.open, props.accountId, props.venue] as const,
  ([isOpen]) => {
    if (!isOpen) return
    draft.value = {}
    okMsg.value = null
    error.value = null
    void loadStatus()
  },
  { immediate: true },
)

function close(): void {
  if (!busy.value) emit('update:open', false)
}

async function saveCredentials(): Promise<void> {
  if (busy.value || !props.venue || !hasDraftInput.value) return
  busy.value = true
  error.value = null
  okMsg.value = null
  try {
    const vars = Object.fromEntries(
      Object.entries(draft.value)
        .map(([k, v]) => [k, v.trim()])
        .filter(([, v]) => v !== ''),
    )
    const res = await api.marketCredentialsSet({
      plugin: props.venue,
      accountId: props.accountId,
      vars,
      reason: `panel account-credentials-update ${props.accountId}`,
    })
    if (res.error) throw new Error(res.error)
    draft.value = {}
    okMsg.value = `已更新账户 ${props.accountId} 的 ${(res.written ?? []).length} 项独立凭据并热重载执行器。`
    await loadStatus()
    emit('saved', props.accountId)
  } catch (e) {
    error.value = e instanceof Error ? e.message : String(e)
  } finally {
    busy.value = false
  }
}

async function clearCredentials(): Promise<void> {
  if (busy.value || !props.venue) return
  busy.value = true
  error.value = null
  okMsg.value = null
  try {
    const res = await api.marketCredentialsSet({
      plugin: props.venue,
      accountId: props.accountId,
      reset: true,
      reason: `panel account-credentials-clear ${props.accountId}`,
    })
    if (res.error) throw new Error(res.error)
    draft.value = {}
    okMsg.value = `已清空账户 ${props.accountId} 的独立 API 凭据并停止其执行器。`
    await loadStatus()
    emit('saved', props.accountId)
  } catch (e) {
    error.value = e instanceof Error ? e.message : String(e)
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <Teleport to="body">
    <div
      v-if="open"
      class="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4"
    >
      <div class="flex max-h-[88dvh] w-full max-w-md flex-col rounded-lg border border-line bg-panel-solid shadow-lg">
        <div class="flex items-center justify-between border-b border-line px-4 py-3">
          <div class="flex items-center gap-2">
            <KeyRound class="size-4 text-primary" />
            <h3 class="text-[13.5px] font-semibold">账户独立 API 凭据 · {{ accountId }}</h3>
          </div>
          <Badge v-if="row?.ready" variant="up" dot>已就绪</Badge>
          <Badge v-else variant="down" dot>未配置</Badge>
        </div>

        <div class="min-h-0 flex-1 space-y-3 overflow-y-auto px-4 py-3.5">
          <p class="text-[11.5px] leading-relaxed text-faint-fg">
            当前账户绑定交易所 <code class="font-mono text-fg">{{ venue || '未绑定' }}</code>。
            凭据仅归属账户 <code class="font-mono text-fg">{{ accountId }}</code>，更换后内核将自动热重启该账户执行器并拉取新账户余额。
          </p>

          <p v-if="loading" class="text-[12px] text-faint-fg">读取凭据状态中…</p>

          <p v-else-if="!venue" class="rounded-md border border-line bg-panel-2 p-2.5 text-[12px] text-muted-fg">
            该账户尚未绑定交易所，请新建绑定具体交易所的账户后再配置独立凭据。
          </p>

          <div v-else-if="requiredVars.length" class="space-y-2.5">
            <div class="flex items-center gap-1.5">
              <ShieldCheck class="size-3.5 text-primary" />
              <span class="label-micro">{{ venue }} 所需变量（值永不回显）</span>
            </div>
            <div v-for="v in requiredVars" :key="v">
              <label class="flex items-center justify-between font-mono text-[11px]" :for="`acct-cred-${v}`">
                <span :class="resolvedSet.has(v) ? 'text-up' : 'text-fg'">{{ v }}</span>
                <span :class="resolvedSet.has(v) ? 'text-up' : 'text-down'">
                  {{ resolvedSet.has(v) ? '已配置' : '缺失' }}
                </span>
              </label>
              <Input
                :id="`acct-cred-${v}`"
                v-model="draft[v]"
                :type="isSecretVar(v) ? 'password' : 'text'"
                class="mt-0.5 font-mono"
                autocomplete="off"
                spellcheck="false"
                :placeholder="resolvedSet.has(v) ? '输入新值以更换（留空保持不变）' : `请输入 ${v}`"
                :disabled="busy"
              />
            </div>
          </div>

          <p v-if="okMsg" class="text-[12px] text-up">{{ okMsg }}</p>
          <p v-if="error" class="break-words text-[12px] text-down">{{ error }}</p>
        </div>

        <div class="flex items-center justify-between gap-2 border-t border-line px-4 py-3">
          <Button
            v-if="venue && requiredVars.length"
            variant="ghost"
            size="sm"
            :disabled="busy"
            class="text-down hover:text-down"
            @click="clearCredentials"
          >
            <Trash2 class="mr-1 size-3.5" />
            清空凭据
          </Button>
          <span v-else />
          <div class="flex items-center gap-2">
            <Button variant="ghost" size="sm" :disabled="busy" @click="close">关闭</Button>
            <Button
              variant="gold"
              size="sm"
              :disabled="busy || !venue || !hasDraftInput"
              @click="saveCredentials"
            >
              {{ busy ? '热加载中…' : '保存并热重载' }}
            </Button>
          </div>
        </div>
      </div>
    </div>
  </Teleport>
</template>
