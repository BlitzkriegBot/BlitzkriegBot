/**
 * Strategy Mining Engine gateway API client.
 *
 * Talks to `/api/strategy-miner/{status,run,stop}` served by `ui_kit`'s
 * authenticated gateway server, driving the standalone
 * `blitzkrieg-strategy-miner` plugin and reading its genealogy + Stone
 * backtest cycle reports.
 */
import { request } from './core.ts'

export interface MinerChampionRow {
  id: string
  title: string
  regime: string
  generation: number
  parentId: string | null
  mutationNote: string
  stoneTrades: number
  stoneWins: number
  stoneNetPnlUsd: number
  stoneEvUsd: number
  stoneProfitFactor: number
  stoneMaxDdUsd: number
  promotedAtMs: number
}

export interface MinerGenealogyDoc {
  totalCycles: number
  lastCycleTsMs: number
  champions: MinerChampionRow[]
}

export interface MinerStoneRow {
  strategy: string
  closedTrades: number
  wins: number
  winRatePct: number
  netPnlUsd: number
  evPerTradeUsd: number
  profitFactor: number
  maxDrawdownUsd: number
  passedGate: boolean
  rejectReason: string | null
}

export interface MinerCycleDoc {
  cycleSeq: number
  timestampMs: number
  genomesEvaluated: number
  promotedWinners: string[]
  prunedCandidates: string[]
  corpusProfile: {
    rounds: number
    tokens: number
    snapshots: number
    regimeTicks: Record<string, number>
  }
  stoneVerified: MinerStoneRow[]
  ipcRegistration: {
    packagesReloaded: boolean
    enabledStrategies: string[]
    shadowEvolutionActivated: boolean
  } | null
}

export interface StrategyMinerStatusDoc {
  running: boolean
  pid: number | null
  startedAtMs: number | null
  lastExitCode: number | null
  binaryAvailable: boolean
  binaryPath: string | null
  genealogy: MinerGenealogyDoc
  lastCycle: MinerCycleDoc | null
  logTail: string[]
}

export interface StrategyMinerRunBody {
  maxCandidates?: number
  maxPerRegime?: number
  minTrades?: number
  minEv?: number
  minPf?: number
  maxDd?: number
  autoEnable?: boolean
  enableShadowEvolution?: boolean
  loopIntervalSec?: number
}

export interface StrategyMinerActionDoc {
  started?: boolean
  stopped?: boolean
  pid?: number | null
  status: StrategyMinerStatusDoc
}

export interface ToolPluginHealthDoc {
  healthy: boolean
  detail: string
  checkedAtMs: number
}

export interface ToolPluginRowDoc {
  name: string
  version: string
  category: string
  summary: string
  capabilities: string[]
  actions: string[]
  enabled: boolean
  binaryAvailable?: boolean
  binaryPath?: string | null
  health: ToolPluginHealthDoc
}

export interface ToolPluginsDoc {
  tools: ToolPluginRowDoc[]
}

export const strategyMinerApi = {
  strategyMinerStatus: () =>
    request<StrategyMinerStatusDoc>('/strategy-miner/status'),

  strategyMinerRun: (body: StrategyMinerRunBody) =>
    request<StrategyMinerActionDoc>('/strategy-miner/run', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
    }),

  strategyMinerStop: () =>
    request<StrategyMinerActionDoc>('/strategy-miner/stop', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: '{}',
    }),

  toolPlugins: () =>
    request<ToolPluginsDoc>('/tool-plugins'),
}
