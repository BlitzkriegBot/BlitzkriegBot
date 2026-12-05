/**
 * 挂单簿与强平动作（issue 781：从 HftPage 的脚本搬出的 domain 逻辑）。
 *
 * 行源与筛选：snapshot.orders → 账户过滤 → venue 过滤（与持仓/历史同一
 * 纪律：无归属的旧行仍显示）；终态死单合成为历史页签的行。动作面：单笔
 * 强平（确认词门）与批量清理过期挂单，逐单调内核、逐单写审计。
 *
 * 页面仍持有轮长回落链与过期谓词（identityDurSec / orderExpired）—— 它们
 * 的形状被 account-rounds 门禁逐字钉住；过期行由页面算好后以 getter 传进
 * 来，批量清理只消费它（点击时才读，无创建序耦合）。
 */
import { computed, ref, type ComputedRef } from 'vue'
import { api, type OrderRow, type Snapshot, type TradeRow } from '@/api/client'
import { usePanelStore } from '@/stores/panel'
import { filterByAccount, filterByVenue } from '@/lib/account-filter'

export function useOrders(
  snap: ComputedRef<Snapshot | null>,
  activeVenue: ComputedRef<string>,
  expiredOrderRows: () => OrderRow[],
) {
  const store = usePanelStore()

  const orderRows = computed<OrderRow[]>(() => {
    // snapshot 里已带 orders（网关从 orders.list 拉的同一份）；不在时回落
    // 到专用读路径，两边都是内核的 TrackedOrder wire 形状。
    // E28 (§9.5) + issue 561: rows are scoped to the display account — same
    // discipline as positions/history (pre-E28 unattributed rows stay visible).
    const fromSnap = (snap.value as unknown as { orders?: OrderRow[] } | null)?.orders
    return filterByVenue(
      filterByAccount(fromSnap ?? [], store.activeAccount).rows,
      activeVenue.value,
    ).rows
  })
  // 内核 is_live 的三态（service.rs 活单判定同口径）：挂单页签只显活单 ——
  // 终态死单（REJECTED/FAILED/FORCE_CLOSED/CANCELLED/FILLED）不再堆在挂单
  // 表里当「当前挂单 N」充数。FORCE_CLOSED 的活单走内核 run_expiry_sweep
  // 自动收（reason="round expired"），强平按钮保留作手动兜底；死单全部
  // 分流到历史页签（terminalOrderRows），挂单页签的徽标 = 真挂单数。
  const isLiveOrder = (o: OrderRow): boolean =>
    o.status === 'LIVE' || o.status === 'PARTIALLY_FILLED' || o.status === 'PENDING'
  const openOrderRows = computed(() => orderRows.value.filter(isLiveOrder))

  // ── 历史订单仅展示实际成交记录（不再混入已撤销/失败/强平等未成交死单）──
  // 历史页签的行源是 trades（真实成交流水）。CANCELLED / FAILED / FORCE_CLOSED /
  // REJECTED 均为未实际成交的终态单，不再合成占位行写入历史订单列表，避免噪音
  // 干扰成交复盘；保留同名计算属性返回空数组以维持调用面稳定。
  const terminalOrderRows = computed<TradeRow[]>(() => [])

  /**
   * E28 (§9.5): the account these 挂单/历史 rows belong to. issue 561: that
   * account is the DISPLAY account (面板唯一可信源) — the switcher's
   * display.account.set moves that context, the next poll re-pulls everything
   * through it, and the rows are filtered locally (lib/account-filter) to the
   * display account. `filtered` is true only when the kernel actually
   * attributes rows (E28): on a pre-E28 core every row is unattributed and
   * nothing is filtered — the label below says 范围, not 已过滤, accordingly.
   * Null id = book never fetched.
   */
  const accountBadge = computed(() => {
    const id = store.activeAccount
    if (!id) return ''
    const row = store.accounts.find((a) => a.id === id)
    return row?.name ? `${id} · ${row.name}` : id
  })
  const accountFiltered = computed(() =>
    accountBadge.value !== '' &&
    (filterByAccount(snap.value?.positions ?? [], store.activeAccount).attributed ||
      filterByAccount(store.tradeRows, store.activeAccount).attributed),
  )
  // venue 层标注：display 账户绑定了 venue 且行数据带 venue 标签时，过滤真的
  // 在生效 —— 标注要说清「过滤器在哪、为什么在」（显示账户绑定，不是独立控件）。
  const venueFiltered = computed(() =>
    activeVenue.value !== '' &&
    (filterByVenue(snap.value?.positions ?? [], activeVenue.value).attributed ||
      filterByVenue(store.tradeRows, activeVenue.value).attributed),
  )

  const orderBusy = ref(false)
  const orderErr = ref<string | null>(null)
  const orderMsg = ref<string | null>(null)
  const forceOpen = ref(false)
  const forceTarget = ref<OrderRow | null>(null)
  const sweepOpen = ref(false)

  function askForceClose(o: OrderRow): void {
    orderErr.value = null
    forceTarget.value = o
    forceOpen.value = true
  }

  async function doForceClose(): Promise<void> {
    const target = forceTarget.value
    if (!target || orderBusy.value) return
    orderBusy.value = true
    orderErr.value = null
    try {
      await api.forceCloseOrder({ orderId: target.orderId })
      orderMsg.value = `已强平 ${target.orderId}（审计已写）`
      forceOpen.value = false
      await store.refresh()
    } catch (e) {
      orderErr.value = e instanceof Error ? e.message : String(e)
    } finally {
      orderBusy.value = false
      setTimeout(() => { orderMsg.value = null }, 5000)
    }
  }

  /** 批量清理过期挂单：逐单调内核，一单失败不挡下一单（各自审计）。 */
  async function doSweepExpired(): Promise<void> {
    if (orderBusy.value) return
    orderBusy.value = true
    orderErr.value = null
    let closed = 0
    const failed: string[] = []
    try {
      for (const o of expiredOrderRows()) {
        try {
          await api.forceCloseOrder({ orderId: o.orderId })
          closed += 1
        } catch {
          failed.push(o.orderId)
        }
      }
      orderMsg.value = failed.length
        ? `清理完成：${closed} 笔强平，${failed.length} 笔被内核拒绝（${failed.slice(0, 3).join('、')}${failed.length > 3 ? '…' : ''}）`
        : `清理完成：${closed} 笔挂单已强平（各写一条审计）`
      sweepOpen.value = false
      await store.refresh()
    } finally {
      orderBusy.value = false
      setTimeout(() => { orderMsg.value = null }, 6000)
    }
  }

  return {
    orderRows,
    openOrderRows,
    terminalOrderRows,
    accountBadge,
    accountFiltered,
    venueFiltered,
    orderBusy,
    orderErr,
    orderMsg,
    forceOpen,
    forceTarget,
    sweepOpen,
    askForceClose,
    doForceClose,
    doSweepExpired,
  }
}
