import { api } from '@/api/client'

export const DEFAULT_SEVEN_ASSETS = ['BTC', 'ETH', 'SOL', 'XRP', 'DOGE', 'BNB', 'HYPE'] as const

const LAYER_LABELS: Record<string, string> = {
  risk: '风控',
  ledger: '账本',
  storage: '存储',
  account: '账户',
  config: '配置',
  sizing: '仓位',
  strategy: '策略',
  feed: '行情',
  admission: '受理',
}

export function diagnosticLayerLabel(layer: string): string {
  return LAYER_LABELS[layer] ?? layer
}

/**
 * Execute an explicitly whitelisted L2 safe configuration remediation action.
 * L3 risk, ledger, funding, and slippage guardrails are intentionally absent
 * here and can never be bypassed automatically.
 */
export async function runSafeDiagnosticFix(
  kind: string,
  accountId: string,
  setAccountAssets: (id: string, assets: string[]) => Promise<void>,
): Promise<string> {
  switch (kind) {
    case 'fix_share_band': {
      const res = await api.riskSetSystemic({
        accountId,
        minShares: 5,
        maxShares: 100000,
        sizePct: 25,
        reason: 'diagnostics_fix_share_band_deadlock',
      })
      if (res.error) throw new Error(res.error)
      return '已更新默认仓位参数：最小 5 股、最大 100000 股、单笔权益比例 25%，仓位死锁已解除。'
    }
    case 'fix_small_equity_sizing': {
      const res = await api.riskSetSystemic({
        accountId,
        sizePct: 25,
        maxShares: 100000,
        maxOrderNotionalUsd: 6,
        reason: 'diagnostics_fix_small_equity_sizing',
      })
      if (res.error) throw new Error(res.error)
      return '已适配小资金安全定寸：单笔权益 25%、单笔硬顶 $6、最大股数 100000。'
    }
    case 'seed_default_assets': {
      await setAccountAssets(accountId, [...DEFAULT_SEVEN_ASSETS])
      return '已为当前账户启用全部 7 个默认交易币对。'
    }
    case 'enable_auto_route': {
      const res = await api.setStrategyAutoRoute(true, accountId)
      if (res.error) throw new Error(res.error)
      return '已开启当前账户的智能路由。'
    }
    case 'enable_trading': {
      const res = await api.accountTradingSet({
        accountId,
        enabled: true,
        reason: 'diagnostics_enable_trading',
      })
      if (res.error) throw new Error(res.error)
      return '已开启当前账户的交易开关。'
    }
    case 'disable_close_only': {
      const res = await api.accountRuntimeSettingsSet({
        accountId,
        closeOnly: false,
        reason: 'diagnostics_disable_close_only',
      })
      if (res.error) throw new Error(res.error)
      return '已关闭只平不开（Close-Only）模式。'
    }
    case 'switch_round_5m': {
      const res = await api.roundDurationSet({
        accountId,
        durationSec: 300,
        reason: 'diagnostics_switch_round_5m',
      })
      if (res.error) throw new Error(res.error)
      return '已将当前账户轮次周期切换为 5m（300s）。'
    }
    default:
      throw new Error(`不支持自动修复该项（${kind}），请人工核查后处理`)
  }
}
