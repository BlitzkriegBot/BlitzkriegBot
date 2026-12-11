<script setup lang="ts">
/**
 * 对冲参数配置弹窗 —— 对齐 CreateArbDialog 的视觉语言与交互结构，
 * 集中编辑独立对冲预算池、并发持仓上限与价格/强对冲风控阈值。
 */
import { ref, watch } from 'vue'
import { ShieldAlert, SlidersHorizontal, Wallet } from 'lucide-vue-next'
import { api, type HedgeConfigDoc } from '@/api/client'
import Button from '@/components/ui/button/Button.vue'
import Input from '@/components/ui/input/Input.vue'
import Badge from '@/components/ui/badge/Badge.vue'
import AlertBanner from '@/components/ui/alert/AlertBanner.vue'

const props = defineProps<{
  open: boolean
  config: HedgeConfigDoc
}>()

const emit = defineEmits<{
  'update:open': [v: boolean]
  saved: [doc: HedgeConfigDoc]
}>()

interface NumericFieldDraft {
  budgetUsd: string
  maxOrderNotionalUsd: string
  maxPositions: string
  maxPositionsPerAsset: string
  minLegPrice: string
  forceHedgeLegPrice: string
  forceHedgeSec: string
  maxPairCost: string
  panicTakerPairCost: string
  regimeCooldownSec: string
}

const form = ref<NumericFieldDraft>({
  budgetUsd: '0',
  maxOrderNotionalUsd: '25',
  maxPositions: '0',
  maxPositionsPerAsset: '0',
  minLegPrice: '0.40',
  forceHedgeLegPrice: '0.20',
  forceHedgeSec: '90',
  maxPairCost: '0.975',
  panicTakerPairCost: '0',
  regimeCooldownSec: '90',
})

const saving = ref(false)
const error = ref<string | null>(null)

function syncFromConfig(cfg: HedgeConfigDoc): void {
  form.value = {
    budgetUsd: String(cfg.budgetUsd ?? '0'),
    maxOrderNotionalUsd: String(cfg.maxOrderNotionalUsd ?? '25'),
    maxPositions: String(cfg.maxPositions ?? 0),
    maxPositionsPerAsset: String(cfg.maxPositionsPerAsset ?? 0),
    minLegPrice: String(cfg.minLegPrice ?? '0.40'),
    forceHedgeLegPrice: String(cfg.forceHedgeLegPrice ?? '0.20'),
    forceHedgeSec: String(cfg.forceHedgeSec ?? 90),
    maxPairCost: String(cfg.maxPairCost ?? '0.975'),
    panicTakerPairCost: String(cfg.panicTakerPairCost ?? '0'),
    regimeCooldownSec: String(cfg.regimeCooldownSec ?? 90),
  }
  error.value = null
}

watch(
  () => props.open,
  (isOpen) => {
    if (isOpen) syncFromConfig(props.config)
  },
  { immediate: true },
)

function close(): void {
  if (!saving.value) emit('update:open', false)
}

function parseIntField(raw: string, label: string, min = 0, max = 10_000): number {
  const trimmed = raw.trim()
  const n = Number(trimmed)
  if (trimmed === '' || !Number.isInteger(n) || n < min || n > max) {
    throw new Error(`${label} 必须为 ${min}–${max} 之间的整数`)
  }
  return n
}

function parseDecimalStr(raw: string, label: string): string {
  const trimmed = raw.trim()
  const n = Number(trimmed)
  if (trimmed === '' || !Number.isFinite(n) || n < 0) {
    throw new Error(`${label} 必须为非负数值`)
  }
  return trimmed
}

async function save(): Promise<void> {
  if (saving.value) return
  saving.value = true
  error.value = null
  try {
    const payload: HedgeConfigDoc = {
      ...props.config,
      budgetUsd: parseDecimalStr(form.value.budgetUsd, '对冲独立预算'),
      maxOrderNotionalUsd: parseDecimalStr(form.value.maxOrderNotionalUsd, '单笔下单上限'),
      maxPositions: parseIntField(form.value.maxPositions, '最大并发持仓数', 0, 500),
      maxPositionsPerAsset: parseIntField(form.value.maxPositionsPerAsset, '单币种最大持仓数', 0, 100),
      minLegPrice: parseDecimalStr(form.value.minLegPrice, '最低买入腿价'),
      forceHedgeLegPrice: parseDecimalStr(form.value.forceHedgeLegPrice, '单腿低价强对冲线'),
      forceHedgeSec: parseIntField(form.value.forceHedgeSec, '尾盘强对冲窗口', 0, 300),
      maxPairCost: parseDecimalStr(form.value.maxPairCost, '双腿最大配对成本'),
      panicTakerPairCost: parseDecimalStr(form.value.panicTakerPairCost, '盘中合成成本强止损'),
      regimeGateEnabled: props.config.regimeGateEnabled ?? true,
      regimeCooldownSec: parseIntField(form.value.regimeCooldownSec, '趋势休眠冷却时间', 15, 600),
      profiles: props.config.profiles.map((p) => ({ ...p })),
    }
    const res = await api.hedgeConfigSet(payload)
    if (res.error) throw new Error(res.error)
    emit('saved', res)
    emit('update:open', false)
  } catch (e) {
    error.value = e instanceof Error ? e.message : String(e)
  } finally {
    saving.value = false
  }
}
</script>

<template>
  <Teleport to="body">
    <div
      v-if="open"
      class="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4"
    >
      <div class="flex max-h-[85vh] w-full max-w-lg flex-col rounded-lg border border-line bg-panel-solid shadow-lg">
        <div class="flex items-center gap-2 border-b border-line px-4 py-3">
          <SlidersHorizontal class="size-4 text-primary" />
          <h3 class="text-[13.5px] font-semibold">修改对冲参数</h3>
          <Badge variant="outline" class="ml-auto">独立预算与风控</Badge>
        </div>

        <div class="min-h-0 flex-1 space-y-4 overflow-y-auto px-4 py-3.5">
          <!-- 预算与仓位上限 -->
          <div>
            <div class="flex items-center gap-1.5">
              <Wallet class="size-3 text-faint-fg" />
              <span class="label-micro">预算与仓位上限</span>
              <span class="text-[11px] text-faint-fg">—— 填 0 表示继承全局风控上限，不影响方向性策略。</span>
            </div>
            <div class="mt-2 grid grid-cols-2 gap-2.5">
              <label class="grid gap-1 text-[12px]">
                <span class="text-muted-fg">对冲独立预算 (USD)</span>
                <Input v-model="form.budgetUsd" size="sm" class="num text-right" autocomplete="off" />
              </label>
              <label class="grid gap-1 text-[12px]">
                <span class="text-muted-fg">单笔下单上限 (USD)</span>
                <Input v-model="form.maxOrderNotionalUsd" size="sm" class="num text-right" autocomplete="off" />
              </label>
              <label class="grid gap-1 text-[12px]">
                <span class="text-muted-fg">最大并发持仓数</span>
                <Input v-model="form.maxPositions" size="sm" class="num text-right" autocomplete="off" />
              </label>
              <label class="grid gap-1 text-[12px]">
                <span class="text-muted-fg">单币种最大持仓数</span>
                <Input v-model="form.maxPositionsPerAsset" size="sm" class="num text-right" autocomplete="off" />
              </label>
            </div>
          </div>

          <!-- 价格与强对冲风控 -->
          <div>
            <div class="flex items-center gap-1.5">
              <ShieldAlert class="size-3 text-faint-fg" />
              <span class="label-micro">价格与强对冲风控</span>
              <span class="text-[11px] text-faint-fg">—— 控制开仓边际、单腿低价补齐与尾盘强对冲。</span>
            </div>
            <div class="mt-2 grid grid-cols-2 gap-2.5">
              <label class="grid gap-1 text-[12px]">
                <span class="text-muted-fg">最低买入腿价</span>
                <Input v-model="form.minLegPrice" size="sm" class="num text-right" autocomplete="off" />
                <span class="text-[11px] text-faint-fg">禁止买低于此价的深度虚值腿</span>
              </label>
              <label class="grid gap-1 text-[12px]">
                <span class="text-muted-fg">单腿低价强对冲线</span>
                <Input v-model="form.forceHedgeLegPrice" size="sm" class="num text-right" autocomplete="off" />
                <span class="text-[11px] text-faint-fg">单腿现价跌破此值立即 Taker 补齐</span>
              </label>
              <label class="grid gap-1 text-[12px]">
                <span class="text-muted-fg">尾盘强对冲窗口 (秒)</span>
                <Input v-model="form.forceHedgeSec" size="sm" class="num text-right" autocomplete="off" />
                <span class="text-[11px] text-faint-fg">剩余秒数低于此值触发对称腿补齐</span>
              </label>
              <label class="grid gap-1 text-[12px]">
                <span class="text-muted-fg">双腿最大配对成本 (A+B)</span>
                <Input v-model="form.maxPairCost" size="sm" class="num text-right" autocomplete="off" />
                <span class="text-[11px] text-faint-fg">例 0.975 表示锁定 ≥ 2.5¢ 边际</span>
              </label>
              <label class="grid gap-1 text-[12px]">
                <span class="text-muted-fg">盘中合成成本强止损</span>
                <Input v-model="form.panicTakerPairCost" size="sm" class="num text-right" autocomplete="off" />
                <span class="text-[11px] text-faint-fg">0 = 关闭；如 1.20 触及即强平</span>
              </label>
              <label class="grid gap-1 text-[12px]">
                <span class="text-muted-fg">趋势休眠冷却 (秒)</span>
                <Input v-model="form.regimeCooldownSec" size="sm" class="num text-right" autocomplete="off" />
                <span class="text-[11px] text-faint-fg">单边突破后暂停新开对冲的冷却时长</span>
              </label>
            </div>
          </div>

          <AlertBanner v-if="error" tone="error" title="保存失败">
            {{ error }}
          </AlertBanner>
        </div>

        <div class="flex items-center gap-2 border-t border-line px-4 py-3">
          <Button variant="ghost" size="sm" :disabled="saving" @click="close">
            取消
          </Button>
          <div class="ml-auto flex items-center gap-2">
            <Button variant="gold" size="sm" :disabled="saving" @click="save">
              {{ saving ? '保存中…' : '保存并生效' }}
            </Button>
          </div>
        </div>
      </div>
    </div>
  </Teleport>
</template>
