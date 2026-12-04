<script setup lang="ts">
/**
 * 新建策略入口弹窗 —— 点击策略页「新建策略 / 创建策略」后弹出。
 *
 * 三个入口卡片（每卡两行：第一行微软 Fluent 3D 图标，第二行文案）：
 *   1. 蓝图策略 → 跳转蓝图画布（blueprint）
 *   2. 策略挖掘 → 跳转进化页策略挖掘引擎控制台（evolution）
 *   3. 智能交易 → 跳转聪明钱逆向智能交易工作台（smart_trading）
 *
 * 遵循弹窗防误触规范：遮罩层不可点击关闭，仅允许点选卡片或点击取消/关闭按钮。
 */
import type { Component } from 'vue'
import { X } from 'lucide-vue-next'
import { Blueprint3D, StrategyMiner3D, SmartTrading3D } from '@/components/ui/icons'
import Button from '@/components/ui/button/Button.vue'

export type CreateStrategyTarget = 'blueprint' | 'evolution' | 'smart_trading'

defineProps<{
  open: boolean
}>()

const emit = defineEmits<{
  'update:open': [value: boolean]
  select: [target: CreateStrategyTarget]
}>()

interface StrategyEntryCard {
  id: CreateStrategyTarget
  label: string
  icon: Component
}

const CARDS: StrategyEntryCard[] = [
  { id: 'blueprint', label: '蓝图策略', icon: Blueprint3D },
  { id: 'evolution', label: '策略挖掘', icon: StrategyMiner3D },
  { id: 'smart_trading', label: '智能交易', icon: SmartTrading3D },
]

function close(): void {
  emit('update:open', false)
}

function choose(target: CreateStrategyTarget): void {
  emit('update:open', false)
  emit('select', target)
}
</script>

<template>
  <Teleport to="body">
    <div
      v-if="open"
      role="dialog"
      aria-modal="true"
      aria-labelledby="create-strategy-dialog-title"
      class="fixed inset-0 z-50 flex items-center justify-center bg-bg/70 p-4 backdrop-blur-sm"
    >
      <div class="glass flex w-full max-w-lg flex-col rounded-xl border border-line bg-panel-solid shadow-lg">
        <div class="flex items-center justify-between border-b border-line px-4 py-3">
          <h3 id="create-strategy-dialog-title" class="text-[14px] font-semibold tracking-tight">
            新建策略
          </h3>
          <Button variant="ghost" size="icon-sm" title="关闭" @click="close">
            <X class="size-3.5" />
          </Button>
        </div>

        <div class="grid grid-cols-1 gap-3.5 p-4 sm:grid-cols-3">
          <button
            v-for="card in CARDS"
            :key="card.id"
            type="button"
            class="glass group flex cursor-pointer flex-col items-center justify-center gap-3 rounded-xl border border-line px-4 py-6 text-center transition-colors hover:border-primary/60 hover:bg-panel-2 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary/50"
            @click="choose(card.id)"
          >
            <component
              :is="card.icon"
              class="size-12 transition-transform duration-200 group-hover:scale-105"
            />
            <span class="text-[13.5px] font-semibold tracking-tight text-fg">
              {{ card.label }}
            </span>
          </button>
        </div>

        <div class="flex items-center justify-end border-t border-line px-4 py-2.5">
          <Button variant="ghost" size="sm" @click="close">取消</Button>
        </div>
      </div>
    </div>
  </Teleport>
</template>
