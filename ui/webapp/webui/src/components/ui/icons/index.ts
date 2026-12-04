/**
 * BlitzkriegBot WebUI 微软 Fluent 3D 图标库（唯一合法图标入口）。
 *
 * 设计系统硬规（2026-12 升级）：
 * - WebUI 全站图标统一采用微软开源 Fluent Emoji 3D SVG（本地静态资产，离线可用）；
 * - 严禁直接渲染系统 Unicode Emoji，严禁引入 lucide-vue-next 等线框图标库；
 * - 门禁 `scripts/design-language.check.mjs` 强制守卫本约定。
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

// ── 新建策略弹窗专用 3D 卡片图标 ─────────────────────────────────────────────
export const Blueprint3D = createFluentIcon('puzzle-piece')
export const StrategyMiner3D = createFluentIcon('pick')
export const SmartTrading3D = createFluentIcon('robot')

// ── 全站通用微软 Fluent 3D 图标映射 ──────────────────────────────────────────
export const Activity = createFluentIcon('chart-increasing')
export const AlertTriangle = createFluentIcon('warning')
export const ArrowDownRight = createFluentIcon('down-right-arrow')
export const ArrowLeftRight = createFluentIcon('left-right-arrow')
export const ArrowUpRight = createFluentIcon('down-right-arrow', '-rotate-90')
export const Bell = createFluentIcon('bell')
export const BellOff = createFluentIcon('bell-with-slash')
export const Check = createFluentIcon('check-mark')
export const CheckCircle2 = createFluentIcon('check-mark-button')
export const ChevronDown = createFluentIcon('down-arrow')
export const ChevronRight = createFluentIcon('down-arrow', '-rotate-90')
export const CircleDot = createFluentIcon('bullseye')
export const Clock = createFluentIcon('stopwatch')
export const Code2 = createFluentIcon('laptop')
export const Copy = createFluentIcon('clipboard')
export const Cpu = createFluentIcon('desktop-computer')
export const Database = createFluentIcon('file-cabinet')
export const Download = createFluentIcon('inbox-tray')
export const ExternalLink = createFluentIcon('link')
export const FileKey = createFluentIcon('key')
export const Filter = createFluentIcon('control-knobs')
export const FlaskConical = createFluentIcon('alembic')
export const Gavel = createFluentIcon('hammer')
export const GitMerge = createFluentIcon('link')
export const HardDriveDownload = createFluentIcon('inbox-tray')
export const Hash = createFluentIcon('label')
export const Info = createFluentIcon('information')
export const KeyRound = createFluentIcon('key')
export const Layers = createFluentIcon('card-index-dividers')
export const Link2 = createFluentIcon('link')
export const LockOpen = createFluentIcon('unlocked')
export const LogIn = createFluentIcon('door')
export const LogOut = createFluentIcon('outbox-tray')
export const Minus = createFluentIcon('minus')
export const Moon = createFluentIcon('crescent-moon')
export const Network = createFluentIcon('globe-with-meridians')
export const PauseCircle = createFluentIcon('pause-button')
export const Pencil = createFluentIcon('pencil')
export const Play = createFluentIcon('play-button')
export const Plug = createFluentIcon('electric-plug')
export const Plus = createFluentIcon('plus')
export const Puzzle = createFluentIcon('puzzle-piece')
export const QrCode = createFluentIcon('framed-picture')
export const Radar = createFluentIcon('satellite-antenna')
export const Radio = createFluentIcon('satellite-antenna')
export const RefreshCw = createFluentIcon('clockwise-vertical-arrows')
export const RotateCcw = createFluentIcon('counterclockwise-arrows-button')
export const RotateCw = createFluentIcon('clockwise-vertical-arrows')
export const Save = createFluentIcon('floppy-disk')
export const Search = createFluentIcon('magnifying-glass-tilted-left')
export const Send = createFluentIcon('envelope-with-arrow')
export const Server = createFluentIcon('desktop-computer')
export const ShieldAlert = createFluentIcon('shield')
export const ShieldCheck = createFluentIcon('shield')
export const ShieldOff = createFluentIcon('prohibited')
export const ShieldQuestion = createFluentIcon('red-question-mark')
export const ShoppingCart = createFluentIcon('shopping-cart')
export const SlidersHorizontal = createFluentIcon('level-slider')
export const Sparkles = createFluentIcon('sparkles')
export const Split = createFluentIcon('left-right-arrow')
export const Square = createFluentIcon('stop-button')
export const Sun = createFluentIcon('sun')
export const SunMoon = createFluentIcon('sun-behind-small-cloud')
export const Tag = createFluentIcon('label')
export const TerminalSquare = createFluentIcon('desktop-computer')
export const Timer = createFluentIcon('stopwatch')
export const ToggleLeft = createFluentIcon('control-knobs')
export const Trash2 = createFluentIcon('cross-mark-button')
export const TrendingDown = createFluentIcon('chart-decreasing')
export const TrendingUp = createFluentIcon('chart-increasing')
export const TriangleAlert = createFluentIcon('warning')
export const Upload = createFluentIcon('outbox-tray')
export const User = createFluentIcon('bust-in-silhouette')
export const Wallet = createFluentIcon('purse')
export const Wrench = createFluentIcon('hammer')
export const X = createFluentIcon('cross-mark')
export const XCircle = createFluentIcon('cross-mark-button')
export const Zap = createFluentIcon('high-voltage')
