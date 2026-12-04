<script setup lang="ts">
/**
 * 微软 Fluent 3D 图标统一渲染原语（设计系统强制规范）。
 *
 * 全站所有图标均来自本地打包的微软开源 Fluent Emoji 3D SVG
 * （`public/icons/fluent/<name>.svg`，构建时自动预压 `.svg.gz`，零外网依赖、
 * 零入口 chunk 膨胀），严禁使用系统 Unicode Emoji 或回退至线框图标库。
 */
import { computed } from 'vue'

const props = defineProps<{
  name: string
  extraClass?: string
}>()

const src = computed(() => {
  const base = import.meta.env.BASE_URL || '/panel/'
  const normalized = base.endsWith('/') ? base : `${base}/`
  return `${normalized}icons/fluent/${props.name}.svg`
})
</script>

<template>
  <img
    :src="src"
    alt=""
    aria-hidden="true"
    draggable="false"
    loading="eager"
    decoding="async"
    class="inline-block size-4 shrink-0 select-none object-contain align-middle"
    :class="props.extraClass"
  />
</template>
