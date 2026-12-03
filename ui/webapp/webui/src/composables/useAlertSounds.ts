/**
 * 提示音 — 基于唯一 ID 集合的精确差分（修复滑窗截断漏报、同帧平开漏报、
 * 切账户/切模式误播以及同毫秒叠加爆音）。
 *
 * 声音合成仍在 ./alertSounds（Web Audio，单上下文 + gain + compressor）；
 * 这里只决定「哪一次快照变化放哪一声」：
 *
 *   盈利单笔 (profit) / 亏损单笔 (dang) —— 新增唯一平仓记录（按 accountId+id+exitTime 去重）；
 *   新开仓 (order)  —— 新增唯一持仓 ID；
 *   熔断 (wuwu) / 风控恢复 (ding) —— 内核的交易冻结状态翻转；
 *   日亏熔断 (wuwu) —— dailyLoss.accounts[] 行 tripped false→true；
 *   账户冻结 (wuwu) —— accountGates[] 新增 blocked 账户。
 *
 * 触发面是 ID 集合差分而不是滑窗计数：
 * - 首帧以及切换账户/切换运行模式时静默重建基线（不回放历史风暴）；
 * - 即使近 200 条滑窗已满，新平仓挤出旧记录仍能准确识别并播报；
 * - 单帧内同类最多播报 3 声，且通过 Web Audio 延迟偏移错开播放，不再叠成一声爆音。
 */
import { watch, type ComputedRef } from 'vue'
import type { Snapshot, TradeRow } from '@/api/client'
import { isKnownPnl } from '@/lib/trades'
import { playDang, playDing, playOrder, playProfit, playWuwu } from './alertSounds'

const MAX_SEEN_TRADES = 2000
const MAX_CUES_PER_KIND = 3
// Tolerance window so out-of-order closes within 60s of the newest seen trade
// still play, while old rows resurfacing from window/pagination jitter do not.
const RESURFACE_WINDOW_MS = 60_000

function tradeKey(t: TradeRow): string {
  return `${t.accountId ?? ''}::${t.id ?? ''}::${t.exitTime ?? ''}`
}

function pruneSet(set: Set<string>, limit: number): void {
  if (set.size <= limit) return
  const drop = set.size - limit
  let removed = 0
  for (const key of set) {
    set.delete(key)
    removed++
    if (removed >= drop) break
  }
}

/**
 * @param snap          the live snapshot (the shell's store mirror)
 * @param tradeRows     the deduped closed-trade rows, read at callback time
 * @param activeScope   optional reactive scope key (e.g. active accountId) so
 *                      switching accounts re-primes baselines silently
 */
export function useAlertSounds(
  snap: ComputedRef<Snapshot | null>,
  tradeRows: () => TradeRow[],
  activeScope?: () => string | null | undefined,
): void {
  let primed = false
  let lastScopeKey = ''
  let seenTradeKeys = new Set<string>()
  let maxSeenExitTime = 0
  let seenPositionIds = new Set<string>()
  let wasHalted = false
  let trippedAccounts = new Set<string>()
  let blockedAccounts = new Set<string>()

  watch(snap, (s) => {
    if (!s) return

    const rows = tradeRows()
    const positions = s.positions ?? []
    const scopeKey = `${s.mode ?? ''}::${activeScope ? (activeScope() ?? '') : ''}`

    const dailyTrippedNow = new Set<string>()
    for (const row of s.stats?.dailyLoss?.accounts ?? []) {
      if (row?.account && row.tripped === true) dailyTrippedNow.add(row.account)
    }
    const gatesBlockedNow = new Set<string>()
    for (const gate of s.stats?.accountGates ?? []) {
      if (gate?.account && gate.blocked === true) gatesBlockedNow.add(gate.account)
    }
    const halted = s.stats?.tradingFrozen?.active === true

    // First frame or account/mode switch: silently establish baselines so
    // reloads and account switches never replay historical sounds.
    if (!primed || scopeKey !== lastScopeKey) {
      primed = true
      lastScopeKey = scopeKey
      seenTradeKeys = new Set<string>()
      maxSeenExitTime = 0
      for (const t of rows) {
        seenTradeKeys.add(tradeKey(t))
        const et = Number(t.exitTime ?? 0)
        if (Number.isFinite(et) && et > maxSeenExitTime) maxSeenExitTime = et
      }
      seenPositionIds = new Set<string>(positions.map((p) => p.id).filter(Boolean))
      wasHalted = halted
      trippedAccounts = dailyTrippedNow
      blockedAccounts = gatesBlockedNow
      return
    }

    // 1. Closed trades: diff by unique trade key rather than sliding-window length.
    let newWins = 0
    let newLosses = 0
    let frameMaxExit = maxSeenExitTime
    for (const t of rows) {
      const k = tradeKey(t)
      if (seenTradeKeys.has(k)) continue
      seenTradeKeys.add(k)
      const et = Number(t.exitTime ?? 0)
      if (Number.isFinite(et) && et > frameMaxExit) frameMaxExit = et
      // Ignore ancient historical rows resurfacing at the tail of the window.
      if (maxSeenExitTime > 0 && Number.isFinite(et) && et > 0 && et + RESURFACE_WINDOW_MS < maxSeenExitTime) {
        continue
      }
      if (!isKnownPnl(t)) continue
      if (Number(t.netPnlUsd) > 0) newWins++
      else newLosses++
    }
    maxSeenExitTime = frameMaxExit
    pruneSet(seenTradeKeys, MAX_SEEN_TRADES)

    // 2. Open positions: diff by unique position id (catches same-frame close+open
    //    and accurately counts multi-leg opens).
    const currentPositionIds = new Set<string>()
    let newOrders = 0
    for (const p of positions) {
      if (!p.id) continue
      currentPositionIds.add(p.id)
      if (!seenPositionIds.has(p.id)) newOrders++
    }
    seenPositionIds = currentPositionIds

    // Stagger cues so multiple events in the same frame play cleanly in sequence
    // instead of stacking onto the exact same millisecond.
    let cursorSec = 0
    const winCues = Math.min(newWins, MAX_CUES_PER_KIND)
    for (let i = 0; i < winCues; i++) {
      playProfit(cursorSec)
      cursorSec += 0.36
    }
    const lossCues = Math.min(newLosses, MAX_CUES_PER_KIND)
    for (let i = 0; i < lossCues; i++) {
      playDang(cursorSec)
      cursorSec += 0.3
    }
    const orderCues = Math.min(newOrders, MAX_CUES_PER_KIND)
    for (let i = 0; i < orderCues; i++) {
      playOrder(cursorSec)
      cursorSec += 0.18
    }

    // 3. Global trading halt / recovery.
    if (halted && !wasHalted) {
      playWuwu(cursorSec)
      cursorSec += 0.45
    } else if (!halted && wasHalted) {
      playDing(cursorSec)
      cursorSec += 0.25
    }
    wasHalted = halted

    // 4. Per-account daily-loss breaker / entry gate freeze (union deduped).
    let sounded = 0
    for (const id of dailyTrippedNow) {
      if (sounded >= MAX_CUES_PER_KIND) break
      if (trippedAccounts.has(id) || blockedAccounts.has(id)) continue
      playWuwu(cursorSec)
      cursorSec += 0.45
      sounded++
    }
    for (const id of gatesBlockedNow) {
      if (sounded >= MAX_CUES_PER_KIND) break
      if (blockedAccounts.has(id) || dailyTrippedNow.has(id)) continue
      playWuwu(cursorSec)
      cursorSec += 0.45
      sounded++
    }
    trippedAccounts = dailyTrippedNow
    blockedAccounts = gatesBlockedNow
  })
}
