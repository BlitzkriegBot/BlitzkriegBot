<script setup lang="ts">
import { cn } from '@/lib/utils'

// 卡片统一标题栏：预留 `#icon` 与 `#title` 两个具名卡槽（加右侧 `#action` 槽）。
// 图标颜色与尺寸由本组件统一决定，与 `.label-micro` 标题同色（`text-faint-fg`），
// 调用方只负责传入图标组件，不允许覆写图标颜色。
defineProps<{ label?: string; class?: string }>()
</script>

<template>
  <header :class="cn('flex flex-wrap items-center justify-between gap-x-3 gap-y-2 mb-3.5 min-w-0', $props.class)">
    <div class="flex items-center gap-2 shrink-0 min-w-0">
      <span
        v-if="$slots.icon"
        class="inline-flex shrink-0 items-center justify-center text-faint-fg [&_svg]:size-4 [&_svg]:shrink-0 [&_svg]:!text-current"
        aria-hidden="true"
      >
        <slot name="icon" />
      </span>
      <h2 v-if="label" class="label-micro whitespace-nowrap">{{ label }}</h2>
      <slot name="title" />
    </div>
    <div class="flex items-center gap-2 min-w-0 max-w-full flex-wrap">
      <slot name="action" />
    </div>
  </header>
</template>
