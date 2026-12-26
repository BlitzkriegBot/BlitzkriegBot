<script setup lang="ts">
/**
 * 行情网格 — the UP/DOWN price tiles for the venue-filtered, gate-cleared rows
 * (`visiblePrices`), plus the three mutually-exclusive non-data faces the page
 * already distinguished: 未绑定 (no venue bound → no market data at all),
 * Loading (venue switched, new venue's first tagged row not here yet), and the
 * empty-state card with its 网络与轮次 dual diagnosis (issue 488 + the round
 * branch). Pure presentation — every input arrives as a prop; the Loading/
 * 未绑定 faces stay gated by the same named props so the 清空 semantics stay
 * greppable (hft-venue-switch 门禁扫的就是这些消费点).
 */
import { TrendingUp, TrendingDown } from 'lucide-vue-next'
import type { AssetBook, MarketPrice } from '@/api/client'
import Card from '@/components/ui/card/Card.vue'
import Badge from '@/components/ui/badge/Badge.vue'
import EmptyState from '@/components/ui/empty/EmptyState.vue'
import RollingNumber from '@/components/ui/roll/RollingNumber.vue'
import {
  binarySpreadCents,
  cents,
  finiteNumber,
  formatSpreadCents,
  oneSidedQuoteText,
  NOT_A_TRADE_PRICE_LABEL,
} from '@/lib/format'
import { priceCardId } from '@/lib/round-id'

const props = defineProps<{
  /** Gate-cleared, venue-filtered rows (empty while the Loading gate is open). */
  visiblePrices: MarketPrice[]
  /** 未绑定态：该账户没绑交易所 —— 不显示任何行情数据。 */
  venueUnbound: boolean
  /** venue 切换 Loading：旧所行已清空，等新所首行数据到达。 */
  venueLoading: boolean
  /** 行情身份 venue（Loading 文案的主语）。 */
  activeVenue: string
  /** Loading 文案：从哪个 venue 切出（已解除订阅要如实说）。 */
  venueSwitchFrom: string
  /** 行情插件名（empty-state 文案用；null = 尚未接入）。 */
  marketName: string | null | undefined
  /** 空卡的轮次分支：探针/空判信号判定「该所可能不支持此轮次」。 */
  venueRoundUnsupported: boolean
  /** 空态文案里的当前轮次档位名（5m/15m/1h/…）。 */
  roundDurLabel: string
  /**
   * Same-tick books as the price cards (page-filtered visibleBooks).
   * Used only to surface a one-sided quote when the mid is unreliable.
   */
  visibleBooks?: AssetBook[]
}>()

function bookFor(m: MarketPrice): AssetBook | undefined {
  const books = props.visibleBooks ?? []
  return books.find((b) =>
    b.asset === m.asset
    && (b.durationSec === m.durationSec
      || (b.durationSec == null && m.durationSec == null)),
  )
}

function spreadBadgeText(m: MarketPrice): string {
  return formatSpreadCents(binarySpreadCents(m.up, m.down))
}

function spreadIsTight(m: MarketPrice): boolean {
  const s = binarySpreadCents(m.up, m.down)
  return s !== null && s <= 1
}

function snapshotTitle(fetchedAtMs?: number): string {
  if (typeof fetchedAtMs === 'number' && fetchedAtMs > 0) {
    return `占位快照，${new Date(fetchedAtMs).toLocaleString()} 拉取，尚未高频同步`
  }
  return '占位快照，尚未高频同步'
}

function quoteUnreliable(m: MarketPrice): boolean {
  return m.source === 'unreliable'
}

interface SideQuoteDisplay {
  tag: string
  value: string
  full: string
  compact: boolean
}

function unreliableSide(m: MarketPrice, side: 'up' | 'down'): SideQuoteDisplay {
  const book = bookFor(m)
  const s = book ? (side === 'up' ? book.up : book.down) : null
  const raw = s ? oneSidedQuoteText(s.bestBid, s.bestAsk) : '—'
  if (raw.includes('·')) {
    const cleaned = raw.replace(/买一\s*/g, '').replace(/卖一\s*/g, '').replace(/\s*·\s*/g, ' / ')
    return { tag: '双边', value: cleaned, full: raw, compact: true }
  }
  if (raw.startsWith('买一 ')) {
    return { tag: '买一', value: raw.slice(3), full: raw, compact: false }
  }
  if (raw.startsWith('卖一 ')) {
    return { tag: '卖一', value: raw.slice(3), full: raw, compact: false }
  }
  return { tag: '无盘口', value: raw, full: raw, compact: false }
}

function sideTag(m: MarketPrice, side: 'up' | 'down'): string {
  return unreliableSide(m, side).tag
}

function sideCompact(m: MarketPrice, side: 'up' | 'down'): boolean {
  return quoteUnreliable(m) && unreliableSide(m, side).compact
}

function sideTooltip(m: MarketPrice, side: 'up' | 'down'): string | undefined {
  if (!quoteUnreliable(m)) return undefined
  return `${unreliableSide(m, side).full}（${NOT_A_TRADE_PRICE_LABEL}）`
}

function priceText(m: MarketPrice, side: 'up' | 'down'): string {
  if (quoteUnreliable(m)) return unreliableSide(m, side).value
  const n = finiteNumber(side === 'up' ? m.up : m.down)
  return n === null ? '—' : n.toFixed(3)
}

function centsText(m: MarketPrice, side: 'up' | 'down'): string {
  if (quoteUnreliable(m)) return NOT_A_TRADE_PRICE_LABEL
  return cents(side === 'up' ? m.up : m.down)
}

function upBarPct(m: MarketPrice): number {
  const up = finiteNumber(m.up)
  const down = finiteNumber(m.down)
  if (up === null || down === null || up + down <= 0) return 50
  return Math.max(4, Math.min(96, Math.round((up / (up + down)) * 100)))
}

function unreliableTitle(): string {
  return '盘口价差过宽，中间价不可用作价（常见于临近到期的占位盘口），不会当作实时价显示。单边报价来自盘口买一/卖一，不能作为成交价。'
}
</script>

<template>
  <!-- 未绑定态：账户没绑交易所 → 不显示任何行情数据（含旧所残留），
       指引去账户切换器绑定。老面板/单账户（无账户读数）不进这里。 -->
  <Card v-if="venueUnbound" class="mt-3.5">
    <EmptyState
      text="该账户未绑定交易所"
      hint="行情数据源跟随账户绑定的交易所 —— 到右上角账户切换器给该账户绑定交易所（绑定即启用），行情卡会立即跟随切换。"
      compact
    />
  </Card>
  <!-- venue 切换 Loading：旧所行已清空，等新所首行数据到达才渲染 ——
       决不残留旧所盘口。 -->
  <Card v-else-if="venueLoading" class="mt-3.5">
    <EmptyState
      loading
      :text="`正在接入 ${activeVenue} 的行情…`"
      :hint="venueSwitchFrom ? `已解除 ${venueSwitchFrom} 的订阅与盘口显示；${activeVenue} 的首行数据到达后本卡立即渲染。` : '新交易所的首行数据到达后本卡立即渲染。'"
      compact
    />
  </Card>
  <div v-else-if="visiblePrices.length" class="mt-3.5 grid gap-3.5 sm:grid-cols-2 xl:grid-cols-4">
    <div
      v-for="m in visiblePrices"
      :key="priceCardId(m.asset, m.durationSec)"
      class="glass card-pad relative flex h-[146px] flex-col justify-between overflow-hidden transition-transform duration-200 hover:-translate-y-0.5"
    >
      <!-- UP/DOWN probability hairline across the card top (matches round countdown card) -->
      <div class="pointer-events-none absolute inset-x-0 top-0 flex h-[2px]">
        <template v-if="!quoteUnreliable(m)">
          <div
            class="h-full bg-up/80 transition-[width] duration-300"
            :style="{ width: `${upBarPct(m)}%` }"
          />
          <div class="h-full flex-1 bg-down/80" />
        </template>
        <div v-else class="h-full w-full bg-gold/40" />
      </div>
      <div class="flex h-6 shrink-0 items-center justify-between gap-2">
        <span class="flex min-w-0 items-center gap-1.5">
          <span class="truncate text-[13px] font-bold tracking-wide">{{ priceCardId(m.asset, m.durationSec) }}</span>
          <span
            v-if="m.source === 'snapshot'"
            class="shrink-0 rounded border border-gold/40 px-1 py-px text-[10px] font-medium text-gold"
            :title="snapshotTitle(m.fetchedAtMs)"
          >快照</span>
        </span>
        <Badge
          class="figures shrink-0"
          :variant="quoteUnreliable(m) ? 'gold' : (spreadIsTight(m) ? 'up' : 'gold')"
          :title="quoteUnreliable(m) ? unreliableTitle() : undefined"
        >
          {{ quoteUnreliable(m) ? '不可用作价' : spreadBadgeText(m) }}
        </Badge>
      </div>
      <div class="grid grid-cols-2 gap-2.5">
        <div
          class="flex h-[74px] min-w-0 flex-col justify-between overflow-hidden rounded-lg border border-up/25 bg-up/8 px-2.5 py-2"
          :title="sideTooltip(m, 'up')"
        >
          <div class="flex h-4 shrink-0 items-center justify-between gap-1 text-[10.5px] font-semibold text-up">
            <span class="flex items-center gap-1"><TrendingUp class="size-3 shrink-0" />UP</span>
            <span
              v-if="quoteUnreliable(m)"
              class="shrink-0 rounded bg-up/15 px-1 text-[9.5px] font-medium leading-4 text-up"
            >{{ sideTag(m, 'up') }}</span>
          </div>
          <div
            class="stat-num figures flex h-6 shrink-0 items-center overflow-hidden whitespace-nowrap leading-none text-up"
            :class="sideCompact(m, 'up') ? 'text-[13px]' : 'text-[20px]'"
          >
            <RollingNumber :value="priceText(m, 'up')" />
          </div>
          <div
            class="figures flex h-3.5 shrink-0 items-center overflow-hidden whitespace-nowrap text-[10px] leading-none"
            :class="quoteUnreliable(m) ? 'text-gold/80' : 'text-faint-fg'"
          >
            <RollingNumber v-if="!quoteUnreliable(m)" :value="centsText(m, 'up')" />
            <span v-else class="truncate">{{ centsText(m, 'up') }}</span>
          </div>
        </div>
        <div
          class="flex h-[74px] min-w-0 flex-col justify-between overflow-hidden rounded-lg border border-down/25 bg-down/8 px-2.5 py-2"
          :title="sideTooltip(m, 'down')"
        >
          <div class="flex h-4 shrink-0 items-center justify-between gap-1 text-[10.5px] font-semibold text-down">
            <span class="flex items-center gap-1"><TrendingDown class="size-3 shrink-0" />DOWN</span>
            <span
              v-if="quoteUnreliable(m)"
              class="shrink-0 rounded bg-down/15 px-1 text-[9.5px] font-medium leading-4 text-down"
            >{{ sideTag(m, 'down') }}</span>
          </div>
          <div
            class="stat-num figures flex h-6 shrink-0 items-center overflow-hidden whitespace-nowrap leading-none text-down"
            :class="sideCompact(m, 'down') ? 'text-[13px]' : 'text-[20px]'"
          >
            <RollingNumber :value="priceText(m, 'down')" />
          </div>
          <div
            class="figures flex h-3.5 shrink-0 items-center overflow-hidden whitespace-nowrap text-[10px] leading-none"
            :class="quoteUnreliable(m) ? 'text-gold/80' : 'text-faint-fg'"
          >
            <RollingNumber v-if="!quoteUnreliable(m)" :value="centsText(m, 'down')" />
            <span v-else class="truncate">{{ centsText(m, 'down') }}</span>
          </div>
        </div>
      </div>
    </div>
  </div>
  <Card v-else class="mt-3.5">
    <!--
      issue 488: 连不上 ≠ 未接入。插件已接入（marketName 有值）但行情卡空 =
      数据源拉不到（网络/代理/对端），指向网络自检而不是叫操作员去绑定
      一个已经接入的插件 —— 那条提示是误导。

      轮次分支：探针全通过（连接正常）时，空卡的真因不再是网络，而是当前
      轮次档位在该所没有市场（有的所只带 15m/daily 两个轮次系列，其余档位
      discovery 拿到空集）——此时指向「切换轮次」才对。
    -->
    <EmptyState
      v-if="venueRoundUnsupported"
      :text="`交易所连接正常，但是无法获取对应轮次（${roundDurLabel}），请尝试切换轮次`"
      hint="该交易所未必提供当前轮次长度的市场 —— 到「设置 · 通用」的轮次时间周期卡切换档位（下次会话生效），或换绑定其它交易所的账户。"
      compact
    />
    <EmptyState
      v-else
      :text="marketName ? `行情插件 ${marketName} 已接入，但暂无行情到达` : '暂无行情数据（等待报价插件）'"
      :hint="marketName
        ? '通常是网络/代理拦住了数据源域名。运行网关命令 netcheck 做网络自检，或检查本机代理是否放行该插件的 API 域名。'
        : '行情按账户绑定自动接入：在右上角账户切换器里给账户绑定交易所（绑定即启用）。'"
      compact
    />
  </Card>
</template>
