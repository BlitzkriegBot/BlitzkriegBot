<script setup lang="ts">
import { cn } from '@/lib/utils'
import { useAttrs } from 'vue'

defineOptions({ inheritAttrs: false })
const attrs = useAttrs()
// All cards share the same translucent `.glass` surface; `dense`/`solid` are kept
// as deprecated no-op props so existing call sites stay compatible without
// introducing divergent card backgrounds.
const props = withDefaults(defineProps<{ dense?: boolean; solid?: boolean; class?: string }>(), {})
</script>

<template>
  <section v-bind="attrs" :class="cn('glass card-pad min-w-0 max-w-full', props.class)">
    <slot />
  </section>
</template>
