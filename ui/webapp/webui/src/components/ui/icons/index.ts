/**
 * BlitzkriegBot WebUI 微软 Fluent 3D 图标库（用于替代 Emoji 与特色卡片视觉）。
 *
 * 设计系统约定：
 * - 常规界面控件图标（按钮、箭头、输入框、徽标等）继续使用 `lucide-vue-next`；
 * - 原本会使用 Emoji 或需要丰富 3D 视觉表达的卡片入口（如新建策略弹窗三卡片）统一使用
 *   本模块提供的微软开源 Fluent Emoji 3D SVG（本地静态资产，离线可用）；
 * - 严禁直接渲染系统 Unicode Emoji，门禁 `scripts/design-language.check.mjs` 强制守卫。
 */
import { defineComponent, h } from 'vue'
import FluentIcon from './FluentIcon.vue'

export { FluentIcon }

function createFluentIcon(slug: string, extraClass?: string) {
  return defineComponent({
    name: `Fluent3D_${slug}`,
    setup(_, { attrs }) {
      return () => h(FluentIcon, { ...attrs, name: slug, extraClass })
    },
  })
}

// ── 新建策略弹窗三卡片专用微软 3D 图标 ───────────────────────────────────────
export const Blueprint3D = createFluentIcon('puzzle-piece')
export const StrategyMiner3D = createFluentIcon('pick')
export const SmartTrading3D = createFluentIcon('robot')
