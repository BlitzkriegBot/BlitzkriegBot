<script setup lang="ts">
/**
 * Segmented control (Apple-style pill) — a sliding gold pill behind the active
 * segment, height-locked to Button, Input, and Select (sm = h-8 / 32px,
 * default = h-9 / 36px). Keyboard-navigable (ArrowLeft/ArrowRight/Home/End)
 * with visible focus ring; the indicator moves with a spring ease.
 */
import { computed, ref } from 'vue'
import { cn } from '@/lib/utils'

export interface Segment {
  id: string
  label: string
  badge?: string | number
}

const props = withDefaults(
  defineProps<{
    modelValue: string
    segments: Segment[]
    size?: 'sm' | 'default'
    class?: string
    /** Accessible label for the tablist landmark. */
    ariaLabel?: string
    /** When true, inner tab buttons do not emit. A fallthrough `disabled` on
     *  the root div would be a no-op — the 轮次切换档位靠这个门挡住写入. */
    disabled?: boolean
  }>(),
  { size: 'default', disabled: false },
)
const emit = defineEmits<{ 'update:modelValue': [string] }>()

const activeIndex = computed(() => Math.max(0, props.segments.findIndex((s) => s.id === props.modelValue)))
const count = computed(() => Math.max(1, props.segments.length))
const tabButtons = ref<HTMLButtonElement[]>([])

function selectByIndex(idx: number): void {
  if (props.disabled || props.segments.length === 0) return
  const wrapped = ((idx % props.segments.length) + props.segments.length) % props.segments.length
  const target = props.segments[wrapped]
  if (!target) return
  emit('update:modelValue', target.id)
  tabButtons.value[wrapped]?.focus()
}

function onKeydown(e: KeyboardEvent, idx: number): void {
  if (props.disabled) return
  if (e.key === 'ArrowRight') {
    e.preventDefault()
    selectByIndex(idx + 1)
  } else if (e.key === 'ArrowLeft') {
    e.preventDefault()
    selectByIndex(idx - 1)
  } else if (e.key === 'Home') {
    e.preventDefault()
    selectByIndex(0)
  } else if (e.key === 'End') {
    e.preventDefault()
    selectByIndex(props.segments.length - 1)
  }
}
</script>

<template>
  <div
    :class="cn(
      'relative inline-grid items-center gap-0.5 rounded-full border border-line bg-panel-2 p-1 backdrop-blur-md min-w-0',
      props.size === 'sm' ? 'h-8' : 'h-9',
      props.disabled && 'pointer-events-none opacity-60',
      props.class,
    )"
    :style="{ gridTemplateColumns: `repeat(${count}, minmax(0, 1fr))` }"
    role="tablist"
    :aria-label="props.ariaLabel"
  >
    <!-- sliding indicator -->
    <span
      aria-hidden="true"
      class="pointer-events-none absolute top-1 bottom-1 rounded-full btn-gold transition-[left] duration-300 ease-[var(--ease-spring)]"
      :style="{
        left: `calc(${activeIndex} * (100% - 8px) / ${count} + 4px)`,
        width: `calc((100% - 8px) / ${count})`,
      }"
    />
    <button
      v-for="(s, idx) in props.segments"
      :key="s.id"
      ref="tabButtons"
      type="button"
      role="tab"
      :tabindex="s.id === props.modelValue ? 0 : -1"
      :aria-selected="s.id === props.modelValue"
      :disabled="props.disabled"
      :class="cn(
        'relative z-10 inline-flex h-full items-center justify-center gap-1.5 rounded-full font-semibold whitespace-nowrap',
        'transition-colors duration-200 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary/55 focus-visible:ring-offset-1 focus-visible:ring-offset-bg',
        props.size === 'sm' ? 'px-3 text-[11.5px]' : 'px-4 text-[12.5px]',
        s.id === props.modelValue ? 'text-primary-ink' : 'text-muted-fg hover:text-fg',
      )"
      @click="!props.disabled && emit('update:modelValue', s.id)"
      @keydown="onKeydown($event, idx)"
    >
      {{ s.label }}
      <span
        v-if="s.badge !== undefined"
        :class="cn(
          'rounded-full px-1.5 py-px text-[10px] font-bold tabular-nums',
          s.id === props.modelValue ? 'bg-primary-ink/18 text-primary-ink' : 'bg-line text-faint-fg',
        )"
      >{{ s.badge }}</span>
    </button>
  </div>
</template>
