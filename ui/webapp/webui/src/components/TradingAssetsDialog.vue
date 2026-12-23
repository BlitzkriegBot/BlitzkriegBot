<script setup lang="ts">
/**
 * 交易币对设置弹窗 —— 复用组件。
 *
 * 供行情页控制条与账户切换器共同调用，将当前账户的交易币对白名单持久化至内核 SQLite
 * (`account.assets.set` -> `account_settings.trading_assets`，唯一真相源)。
 *
 * 约束：至少选择 1 个币对才可保存；移除仍有在途仓位或挂单的币对时由内核拒绝并如实回显错误。
 */
import { computed, onBeforeUnmount, ref, shallowRef, watch } from 'vue'
import { Check, Coins, X } from 'lucide-vue-next'
import { cn } from '@/lib/utils'
import { usePanelStore } from '@/stores/panel'
import AlertBanner from '@/components/ui/alert/AlertBanner.vue'
import Badge from '@/components/ui/badge/Badge.vue'
import Button from '@/components/ui/button/Button.vue'

interface AssetOption {
  symbol: string
  name: string
}

const CORE_ASSETS = ['BTC', 'ETH', 'SOL', 'XRP'] as const

const PRESET_ASSET_CATALOG: readonly AssetOption[] = [
  { symbol: 'BTC', name: 'Bitcoin' },
  { symbol: 'ETH', name: 'Ethereum' },
  { symbol: 'SOL', name: 'Solana' },
  { symbol: 'XRP', name: 'XRP' },
  { symbol: 'DOGE', name: 'Dogecoin' },
  { symbol: 'BNB', name: 'BNB' },
  { symbol: 'HYPE', name: 'Hyperliquid' },
]

const open = defineModel<boolean>('open', { default: false })

const props = withDefaults(
  defineProps<{
    /** 目标账户 ID（写入 account.assets.set 的唯一目标） */
    accountId: string
    /** 弹窗标题右侧展示的账户名，未传时回落 accountId */
    accountLabel?: string
    /** 当前已持久化至 SQLite 的币对集合（只读输入） */
    selectedAssets: readonly string[]
    /** 额外从当前快照发现的动态币对，避免遗漏非预设市场 */
    extraAssets?: readonly string[]
  }>(),
  {
    accountLabel: '',
    extraAssets: () => [],
  },
)

const emit = defineEmits<{
  /** 保存成功后回调，携带规范化后的大写币对列表 */
  saved: [assets: string[]]
}>()

const store = usePanelStore()

const draft = ref<string[]>([])
const busy = shallowRef(false)
const error = shallowRef<string | null>(null)

function normalizeAssets(list: readonly string[]): string[] {
  const seen = new Set<string>()
  const out: string[] = []
  for (const raw of list) {
    const sym = raw.trim().toUpperCase()
    if (!sym || seen.has(sym)) continue
    seen.add(sym)
    out.push(sym)
  }
  return out
}

const normalizedCurrent = computed(() => normalizeAssets(props.selectedAssets))

const options = computed<AssetOption[]>(() => {
  const bySymbol = new Map<string, AssetOption>()
  for (const item of PRESET_ASSET_CATALOG) {
    bySymbol.set(item.symbol, item)
  }
  for (const sym of [...normalizeAssets(props.extraAssets), ...normalizedCurrent.value]) {
    if (!bySymbol.has(sym)) {
      bySymbol.set(sym, { symbol: sym, name: '实时市场' })
    }
  }
  return [...bySymbol.values()]
})

const draftSet = computed(() => new Set(draft.value))
const draftEmpty = computed(() => draft.value.length === 0)

const isDirty = computed(() => {
  const cur = [...normalizedCurrent.value].sort()
  const next = [...draft.value].sort()
  return cur.length !== next.length || cur.some((sym, idx) => sym !== next[idx])
})

const corePresetActive = computed(() => {
  if (draft.value.length !== CORE_ASSETS.length) return false
  return CORE_ASSETS.every((sym) => draftSet.value.has(sym))
})

const allSelected = computed(
  () => options.value.length > 0 && options.value.every((opt) => draftSet.value.has(opt.symbol)),
)

const canSave = computed(() => !busy.value && !draftEmpty.value && isDirty.value && props.accountId.trim() !== '')

function onKeydown(e: KeyboardEvent): void {
  if (e.key === 'Escape' && open.value && !busy.value) {
    e.stopPropagation()
    open.value = false
  }
}

watch(
  open,
  (isOpen) => {
    if (isOpen) {
      draft.value = [...normalizedCurrent.value]
      error.value = null
      document.addEventListener('keydown', onKeydown)
    } else {
      document.removeEventListener('keydown', onKeydown)
    }
  },
  { immediate: true },
)

onBeforeUnmount(() => {
  document.removeEventListener('keydown', onKeydown)
})

function toggleAsset(symbol: string): void {
  if (busy.value) return
  error.value = null
  if (draftSet.value.has(symbol)) {
    draft.value = draft.value.filter((s) => s !== symbol)
  } else {
    draft.value = [...draft.value, symbol]
  }
}

function selectCorePreset(): void {
  if (busy.value) return
  error.value = null
  draft.value = [...CORE_ASSETS]
}

function selectAll(): void {
  if (busy.value) return
  error.value = null
  draft.value = options.value.map((opt) => opt.symbol)
}

function close(): void {
  if (!busy.value) open.value = false
}

async function save(): Promise<void> {
  if (!canSave.value) return
  const next = normalizeAssets(draft.value)
  if (next.length === 0) return

  busy.value = true
  error.value = null
  try {
    await store.setAccountAssets(props.accountId, next)
    emit('saved', next)
    open.value = false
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
      role="dialog"
      aria-modal="true"
      aria-labelledby="trading-assets-dialog-title"
    >
      <div class="flex max-h-[85dvh] w-full max-w-md flex-col rounded-lg border border-line bg-panel-solid shadow-lg">
        <!-- Header -->
        <div class="flex items-center gap-2 border-b border-line px-4 py-3">
          <Coins class="size-4 shrink-0 text-primary" />
          <h3 id="trading-assets-dialog-title" class="text-[13.5px] font-semibold">交易币对</h3>
          <Badge variant="outline" class="ml-auto font-mono">
            {{ accountLabel || accountId }}
          </Badge>
          <Button
            variant="ghost"
            size="icon-sm"
            class="size-7 text-faint-fg hover:text-fg"
            aria-label="关闭弹窗"
            :disabled="busy"
            @click="close"
          >
            <X class="size-3.5" />
          </Button>
        </div>

        <!-- Body -->
        <div class="min-h-0 flex-1 overflow-y-auto px-4 py-3.5">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <p class="text-[12px] leading-snug text-muted-fg">
              选择订阅与交易的币对（保存后持久化生效，至少保留 1 个）。
            </p>
            <div class="flex items-center gap-1.5">
              <Button
                type="button"
                size="sm"
                :variant="corePresetActive ? 'gold' : 'outline'"
                class="h-6 px-2 text-[11px]"
                :disabled="busy"
                @click="selectCorePreset"
              >主流四币</Button>
              <Button
                type="button"
                size="sm"
                :variant="allSelected ? 'gold' : 'outline'"
                class="h-6 px-2 text-[11px]"
                :disabled="busy"
                @click="selectAll"
              >全选</Button>
            </div>
          </div>

          <div class="mt-3 grid grid-cols-2 gap-2 sm:grid-cols-3">
            <button
              v-for="opt in options"
              :key="opt.symbol"
              type="button"
              role="checkbox"
              :aria-checked="draftSet.has(opt.symbol)"
              :disabled="busy"
              :class="cn(
                'group flex items-center justify-between gap-2 rounded-md border px-3 py-2.5 text-left transition-colors',
                'focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary/45',
                'disabled:pointer-events-none disabled:opacity-55',
                draftSet.has(opt.symbol)
                  ? 'border-primary/60 bg-primary/10 text-fg'
                  : 'border-line bg-panel-2/40 text-muted-fg hover:border-line-strong hover:bg-panel-2 hover:text-fg',
              )"
              @click="toggleAsset(opt.symbol)"
            >
              <span class="min-w-0 flex flex-col">
                <span class="num text-[13px] font-semibold leading-tight">{{ opt.symbol }}</span>
                <span class="mt-0.5 truncate text-[10.5px] text-faint-fg">{{ opt.name }}</span>
              </span>
              <span
                :class="cn(
                  'flex size-4 shrink-0 items-center justify-center rounded border transition-colors',
                  draftSet.has(opt.symbol)
                    ? 'border-primary bg-primary text-bg'
                    : 'border-line-strong bg-transparent text-transparent group-hover:border-muted-fg',
                )"
              >
                <Check class="size-3 stroke-[2.75]" />
              </span>
            </button>
          </div>

          <AlertBanner v-if="draftEmpty" class="mt-3" tone="warn">
            至少选择 1 个交易币对才能保存（未选择时该账户不订阅行情、不开仓）。
          </AlertBanner>

          <AlertBanner v-if="error" class="mt-3" tone="error" dismissible @dismiss="error = null">
            {{ error }}
          </AlertBanner>
        </div>

        <!-- Footer -->
        <div class="flex items-center justify-between gap-2 border-t border-line px-4 py-3">
          <span class="num text-[11.5px] text-muted-fg">
            已选 <strong class="text-fg">{{ draft.length }}</strong> / {{ options.length }} 个币对
          </span>
          <div class="flex items-center gap-2">
            <Button type="button" variant="ghost" size="sm" :disabled="busy" @click="close">
              取消
            </Button>
            <Button
              type="button"
              variant="gold"
              size="sm"
              :disabled="!canSave"
              title="保存交易币对配置（移除仍有敞口的币对会被内核拒绝）"
              @click="save"
            >
              {{ busy ? '保存中…' : '保存设置' }}
            </Button>
          </div>
        </div>
      </div>
    </div>
  </Teleport>
</template>
