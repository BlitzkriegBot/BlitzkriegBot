<script setup lang="ts">
/**
 * 策略挖掘引擎控制面 — 对接独立插件 `blitzkrieg-strategy-miner`，
 * 在驾驶舱内一键启动单轮挖掘或持续自迭代守护进程，自动经 Stone 真实回测验收
 * `+EV` 策略，并通过 IPC 热加载联动影子进化与智能交易。
 */
import { computed, onMounted, ref, watch } from 'vue'
import { Cpu, Play, Square, RefreshCw, Sparkles } from 'lucide-vue-next'
import {
  api,
  type StrategyMinerStatusDoc,
} from '@/api/client'
import { usePanelStore } from '@/stores/panel'
import { dateTime, signedMoney } from '@/lib/format'
import Card from '@/components/ui/card/Card.vue'
import CardHeader from '@/components/ui/card/CardHeader.vue'
import Badge from '@/components/ui/badge/Badge.vue'
import Button from '@/components/ui/button/Button.vue'
import Switch from '@/components/ui/switch/Switch.vue'
import AlertBanner from '@/components/ui/alert/AlertBanner.vue'
import EmptyState from '@/components/ui/empty/EmptyState.vue'

const store = usePanelStore()
const status = ref<StrategyMinerStatusDoc | null>(null)
const loading = ref(false)
const busy = ref<'run' | 'stop' | null>(null)
const flash = ref<{ tone: 'info' | 'warn' | 'error'; msg: string } | null>(null)

// 挖掘参数表单
const maxCandidates = ref(24)
const minTrades = ref(3)
const minEv = ref(0.01)
const minPf = ref(1.1)
const loopIntervalSec = ref(0)
const autoEnable = ref(false)
const enableShadowEvolution = ref(true)
const showLog = ref(false)

const REGIME_LABELS: Record<string, string> = {
  calm_low_vol: '低波/Calm',
  opening_microstructure: '开盘微观',
  mid_round_trend: '中段趋势',
  late_round_settlement: '尾盘锁定',
  elevated_volatility: '高波/Elevated',
  panic_extreme_vol: '极端波动/Panic',
  cross_asset_sync: '跨资产共振',
  underdog_value: '低价反转',
}
const regimeLabel = (r: string) => REGIME_LABELS[r] ?? r

const champions = computed(() => status.value?.genealogy?.champions ?? [])
const lastCycle = computed(() => status.value?.lastCycle ?? null)
const running = computed(() => status.value?.running ?? false)

async function refresh(): Promise<void> {
  try {
    status.value = await api.strategyMinerStatus()
  } catch (e) {
    if (!status.value) {
      flash.value = {
        tone: 'warn',
        msg: e instanceof Error ? e.message : '无法读取策略挖掘引擎状态',
      }
    }
  }
}

async function startMiner(continuous: boolean): Promise<void> {
  busy.value = 'run'
  flash.value = null
  try {
    const res = await api.strategyMinerRun({
      maxCandidates: maxCandidates.value,
      minTrades: minTrades.value,
      minEv: minEv.value,
      minPf: minPf.value,
      autoEnable: autoEnable.value,
      enableShadowEvolution: enableShadowEvolution.value,
      loopIntervalSec: continuous ? Math.max(300, loopIntervalSec.value || 3600) : 0,
    })
    status.value = res.status
    flash.value = {
      tone: 'info',
      msg: continuous
        ? `已启动持续自迭代守护（PID ${res.pid ?? '-'}），每轮完成 Stone 真实回测验收后自动热加载新策略。`
        : `已启动单轮策略挖掘与 Stone 回测验收（PID ${res.pid ?? '-'}），可展开下方日志实时查看进度。`,
    }
  } catch (e) {
    flash.value = {
      tone: 'error',
      msg: e instanceof Error ? e.message : String(e),
    }
  } finally {
    busy.value = null
  }
}

async function stopMiner(): Promise<void> {
  busy.value = 'stop'
  flash.value = null
  try {
    const res = await api.strategyMinerStop()
    status.value = res.status
    flash.value = { tone: 'info', msg: '已向策略挖掘引擎发送停止指令。' }
  } catch (e) {
    flash.value = {
      tone: 'error',
      msg: e instanceof Error ? e.message : String(e),
    }
  } finally {
    busy.value = null
  }
}

onMounted(async () => {
  loading.value = true
  await refresh()
  loading.value = false
})

watch(
  () => store.lastUpdated,
  () => {
    if (running.value) void refresh()
  },
)
</script>

<template>
  <Card class="mb-3.5" dense>
    <CardHeader label="策略挖掘引擎（自挖掘 · Stone 回测验收 · 影子进化闭环）">
      <template #icon>
        <Sparkles />
      </template>
      <template #action>
        <div class="flex items-center gap-2">
          <Badge :variant="running ? 'gold' : 'outline'" :dot="running">
            {{ running ? `挖掘运行中 (PID ${status?.pid ?? '?'})` : '待机' }}
          </Badge>
          <Badge v-if="status" variant="outline">
            累计 {{ status.genealogy.totalCycles }} 轮 · {{ champions.length }} 个冠军谱系
          </Badge>
          <Button size="sm" variant="ghost" :disabled="loading" @click="refresh">
            <RefreshCw class="size-3.5" />刷新
          </Button>
        </div>
      </template>
    </CardHeader>

    <div v-if="status && !status.binaryAvailable" class="mb-3">
      <AlertBanner tone="warn" title="未检测到 blitzkrieg-strategy-miner 二进制">
        请先执行 <span class="num">cargo build --release --bin blitzkrieg-strategy-miner</span>，
        编译完成后刷新即可在驾驶舱内一键启动挖掘。
      </AlertBanner>
    </div>

    <div v-if="flash" class="mb-3">
      <AlertBanner :tone="flash.tone" title="策略挖掘引擎" dismissible @dismiss="flash = null">
        {{ flash.msg }}
      </AlertBanner>
    </div>

    <!-- 参数与闭环控制区 -->
    <div class="grid gap-3 rounded-lg border border-line bg-panel-2/50 p-3 sm:grid-cols-2 lg:grid-cols-5">
      <label class="text-[12px]">
        <span class="label-micro block">每轮候选上限</span>
        <input
          v-model.number="maxCandidates"
          type="number"
          min="4"
          max="48"
          class="mt-1 w-full rounded border border-line bg-panel px-2 py-1 text-[12.5px] num"
        />
      </label>
      <label class="text-[12px]">
        <span class="label-micro block">最小 Stone 交易笔数</span>
        <input
          v-model.number="minTrades"
          type="number"
          min="1"
          max="50"
          class="mt-1 w-full rounded border border-line bg-panel px-2 py-1 text-[12.5px] num"
        />
      </label>
      <label class="text-[12px]">
        <span class="label-micro block">最小单笔 EV ($)</span>
        <input
          v-model.number="minEv"
          type="number"
          step="0.005"
          min="0"
          class="mt-1 w-full rounded border border-line bg-panel px-2 py-1 text-[12.5px] num"
        />
      </label>
      <label class="text-[12px]">
        <span class="label-micro block">最小盈利因子 (PF)</span>
        <input
          v-model.number="minPf"
          type="number"
          step="0.05"
          min="1"
          class="mt-1 w-full rounded border border-line bg-panel px-2 py-1 text-[12.5px] num"
        />
      </label>
      <label class="text-[12px]">
        <span class="label-micro block">守护轮询间隔 (秒)</span>
        <input
          v-model.number="loopIntervalSec"
          type="number"
          min="0"
          step="300"
          placeholder="3600"
          class="mt-1 w-full rounded border border-line bg-panel px-2 py-1 text-[12.5px] num"
        />
      </label>
    </div>

    <div class="mt-3 flex flex-wrap items-center justify-between gap-3">
      <div class="flex flex-wrap items-center gap-4 text-[12px]">
        <div class="flex items-center gap-2">
          <Switch v-model="autoEnable" label="验收后自动启用（智能交易）" />
        </div>
        <div class="flex items-center gap-2">
          <Switch v-model="enableShadowEvolution" label="联动开启影子进化" />
        </div>
      </div>

      <div class="flex flex-wrap items-center gap-2">
        <Button
          v-if="!running"
          size="sm"
          :disabled="busy !== null || !status?.binaryAvailable"
          @click="startMiner(false)"
        >
          <Play class="size-3.5" />单轮挖掘并验收
        </Button>
        <Button
          v-if="!running"
          size="sm"
          variant="outline"
          :disabled="busy !== null || !status?.binaryAvailable"
          @click="startMiner(true)"
        >
          <Sparkles class="size-3.5" />启动持续自迭代
        </Button>
        <Button
          v-if="running"
          size="sm"
          variant="outline"
          :disabled="busy === 'stop'"
          @click="stopMiner"
        >
          <Square class="size-3.5" />停止挖掘
        </Button>
        <Button size="sm" variant="ghost" @click="showLog = !showLog">
          <Cpu class="size-3.5" />{{ showLog ? '隐藏日志' : '运行日志' }}
        </Button>
      </div>
    </div>

    <!-- 最近一轮摘要 -->
    <div v-if="lastCycle" class="mt-3 rounded-lg border border-line bg-panel-2/40 px-3 py-2 text-[12px] text-muted-fg">
      最近第 <span class="num font-semibold text-primary">{{ lastCycle.cycleSeq }}</span> 轮
      （<span class="figures">{{ dateTime(lastCycle.timestampMs) }}</span>）：
      评估 <span class="num font-semibold">{{ lastCycle.genomesEvaluated }}</span> 个基因组，
      Stone 验收晋级 <span class="num font-semibold text-up">{{ lastCycle.promotedWinners.length }}</span> 个 `+EV` 策略，
      自动裁剪 <span class="num font-semibold">{{ lastCycle.prunedCandidates.length }}</span> 个。
      <span v-if="lastCycle.ipcRegistration?.packagesReloaded" class="ml-1 text-up">
        已热加载至内核
      </span>
    </div>

    <!-- 冠军谱系排行榜 -->
    <div class="mt-3">
      <div class="label-micro mb-1.5">已验证 `+EV` 冠军谱系（跨轮次持久化于 data/strategy_miner/genealogy.json）</div>
      <EmptyState
        v-if="!champions.length"
        :loading="loading"
        text="尚无冠军谱系记录 —— 点击上方「单轮挖掘并验收」或运行 blitzkrieg-strategy-miner 即可自动生成。"
      />
      <div v-else class="-mx-2 overflow-x-auto">
        <table class="w-full min-w-[760px] text-[12.5px]">
          <thead>
            <tr class="text-left text-faint-fg">
              <th class="label-micro pb-1.5">策略名</th>
              <th class="label-micro pb-1.5">适配行情</th>
              <th class="label-micro pb-1.5 text-right">代数</th>
              <th class="label-micro pb-1.5 text-right">笔数 / 胜率</th>
              <th class="label-micro pb-1.5 text-right">Stone 净 PnL</th>
              <th class="label-micro pb-1.5 text-right">EV / 笔</th>
              <th class="label-micro pb-1.5 text-right">PF</th>
              <th class="label-micro pb-1.5 text-right">Max DD</th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="c in champions" :key="c.id" class="border-t border-line">
              <td class="py-1.5 font-medium">{{ c.id }}</td>
              <td class="py-1.5"><Badge variant="outline">{{ regimeLabel(c.regime) }}</Badge></td>
              <td class="py-1.5 text-right num text-faint-fg">G{{ c.generation }}</td>
              <td class="py-1.5 text-right num">
                {{ c.stoneTrades }} ({{ c.stoneTrades ? ((c.stoneWins / c.stoneTrades) * 100).toFixed(1) : '0.0' }}%)
              </td>
              <td class="py-1.5 text-right num font-semibold text-up">{{ signedMoney(c.stoneNetPnlUsd) }}</td>
              <td class="py-1.5 text-right num text-up">{{ signedMoney(c.stoneEvUsd) }}</td>
              <td class="py-1.5 text-right num">{{ c.stoneProfitFactor.toFixed(2) }}</td>
              <td class="py-1.5 text-right num text-faint-fg">${{ c.stoneMaxDdUsd.toFixed(2) }}</td>
            </tr>
          </tbody>
        </table>
      </div>
    </div>

    <!-- 运行日志尾部 -->
    <pre
      v-if="showLog"
      class="mt-3 max-h-48 overflow-auto rounded-lg border border-line bg-panel p-2.5 text-[11px] leading-relaxed text-faint-fg num"
    >{{ status?.logTail?.length ? status.logTail.join('\n') : '暂无运行日志' }}</pre>
  </Card>
</template>
