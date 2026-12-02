<script setup lang="ts">
/**
 * 设置 · 通知告警 —— Telegram / 企业微信 / Server酱 告警通道配置与连通性测试。
 * 敏感凭证（Bot Token、Webhook URL）采用单向写入：保存后内核 AES-256-GCM 加密落库并
 * 热重载 NotifyDispatcher，绝不向前端回显明文。
 */
import { onMounted, ref } from 'vue'
import { Bell, Send, RefreshCw, ShieldCheck, Trash2 } from 'lucide-vue-next'
import { api } from '@/api/client'
import Card from '@/components/ui/card/Card.vue'
import CardHeader from '@/components/ui/card/CardHeader.vue'
import Badge from '@/components/ui/badge/Badge.vue'
import Button from '@/components/ui/button/Button.vue'
import Input from '@/components/ui/input/Input.vue'
import AlertBanner from '@/components/ui/alert/AlertBanner.vue'

interface NotifyStatus {
  active: boolean
  hotReloadSupported: boolean
  mountedPlugins: string[]
  enabledPlugins: string[]
  cooldownSecs: number
  telegram: { enabled: boolean; tokenSet: boolean; chatId: string | null; mounted: boolean }
  wecom: { enabled: boolean; webhookSet: boolean; mounted: boolean }
}

const loading = ref(false)
const saving = ref(false)
const testing = ref(false)
const status = ref<NotifyStatus | null>(null)
const err = ref<string | null>(null)
const feedback = ref<string | null>(null)
const feedbackTone = ref<'info' | 'warn'>('info')

// Editable form state
const cooldownSecs = ref('300')
const tgEnabled = ref(false)
const tgToken = ref('')
const tgClearToken = ref(false)
const tgChatId = ref('')
const wcEnabled = ref(false)
const wcWebhook = ref('')
const wcClearWebhook = ref(false)
const testMsg = ref('')

function hydrateForm(s: NotifyStatus): void {
  cooldownSecs.value = String(s.cooldownSecs || 300)
  tgEnabled.value = s.telegram.enabled
  tgChatId.value = s.telegram.chatId ?? ''
  tgToken.value = ''
  tgClearToken.value = false
  wcEnabled.value = s.wecom.enabled
  wcWebhook.value = ''
  wcClearWebhook.value = false
}

async function loadStatus(): Promise<void> {
  loading.value = true
  err.value = null
  try {
    const doc = await api.notifyStatus()
    status.value = doc.status
    hydrateForm(doc.status)
  } catch (e) {
    err.value = e instanceof Error ? e.message : String(e)
  } finally {
    loading.value = false
  }
}

async function saveConfig(): Promise<void> {
  if (saving.value) return
  saving.value = true
  err.value = null
  feedback.value = null
  try {
    const enabledPlugins: string[] = []
    if (tgEnabled.value) enabledPlugins.push('telegram')
    if (wcEnabled.value) enabledPlugins.push('wecom')
    const parsedCooldown = Math.max(5, Math.min(86400, Math.round(Number(cooldownSecs.value) || 300)))

    const doc = await api.notifySet({
      enabledPlugins,
      cooldownSecs: parsedCooldown,
      telegramBotToken: tgToken.value.trim() || undefined,
      clearTelegramBotToken: tgClearToken.value,
      telegramChatId: tgChatId.value.trim(),
      wecomWebhookUrl: wcWebhook.value.trim() || undefined,
      clearWecomWebhookUrl: wcClearWebhook.value,
    })
    status.value = doc.status
    hydrateForm(doc.status)
    if (doc.persistNote) {
      feedbackTone.value = 'warn'
      feedback.value = doc.persistNote
    } else {
      feedbackTone.value = 'info'
      feedback.value = doc.status.mountedPlugins.length
        ? `已保存并立即生效，当前已挂载通道：${doc.status.mountedPlugins.join(', ')}`
        : '已保存并立即生效（当前未挂载任何活跃通道）'
    }
  } catch (e) {
    err.value = e instanceof Error ? e.message : String(e)
  } finally {
    saving.value = false
  }
}

async function sendTest(): Promise<void> {
  if (testing.value) return
  testing.value = true
  err.value = null
  feedback.value = null
  try {
    const doc = await api.notifyTest(testMsg.value.trim() || undefined)
    feedbackTone.value = 'info'
    feedback.value = `测试告警已送达 ${doc.count} 个通道：${doc.delivered.join(', ')}`
  } catch (e) {
    err.value = e instanceof Error ? e.message : String(e)
  } finally {
    testing.value = false
  }
}

onMounted(() => {
  void loadStatus()
})
</script>

<template>
  <div class="space-y-3.5">
    <AlertBanner v-if="err" tone="error">{{ err }}</AlertBanner>
    <AlertBanner v-if="feedback" :tone="feedbackTone">{{ feedback }}</AlertBanner>

    <!-- 概览与防抖冷却 -->
    <Card>
      <CardHeader label="告警广播与防抖">
        <template #action>
          <div class="flex items-center gap-2">
            <Badge :variant="status?.active ? 'up' : 'default'" dot>
              {{ status?.active ? `已挂载 ${status.mountedPlugins.length} 个通道` : '未启用' }}
            </Badge>
            <Button variant="ghost" size="sm" :disabled="loading" @click="loadStatus">
              <RefreshCw class="size-3.5" :class="loading && 'animate-spin'" />
              刷新
            </Button>
          </div>
        </template>
      </CardHeader>

      <p class="text-[12.5px] leading-relaxed text-muted-fg">
        内核在触发日亏熔断（LossBreaker）、连续拒单自动冻结、WebSocket 断流超过 10 秒、到期异常平仓、实盘余额漂移及看门狗告警时，会通过有界异步队列向已挂载的通知插件广播。敏感凭证加密落库，页面永不回显明文。
      </p>

      <div class="mt-4 grid gap-3.5 sm:grid-cols-2">
        <div>
          <label class="label-micro block">同事件防轰炸冷却（秒）</label>
          <Input
            v-model="cooldownSecs"
            type="number"
            min="5"
            max="86400"
            class="mt-1.5 figures"
            placeholder="300"
          />
          <p class="mt-1 text-[11px] text-faint-fg">同一类告警在冷却窗口内只推送一次，默认 300 秒（5 分钟）。</p>
        </div>

        <div>
          <label class="label-micro block">测试告警内容（可选）</label>
          <div class="mt-1.5 flex items-center gap-2">
            <Input
              v-model="testMsg"
              placeholder="留空则发送默认连通性测试文案"
              class="min-w-0 flex-1"
            />
            <Button
              variant="outline"
              size="default"
              class="shrink-0"
              :disabled="testing || !status?.active"
              @click="sendTest"
            >
              <Send class="size-3.5" />
              {{ testing ? '发送中…' : '测试推送' }}
            </Button>
          </div>
          <p class="mt-1 text-[11px] text-faint-fg">请先保存并确认目标通道显示「已挂载」，再点击测试推送。</p>
        </div>
      </div>
    </Card>

    <!-- Telegram 通道 -->
    <Card>
      <CardHeader label="Telegram Bot 推送">
        <template #action>
          <div class="flex items-center gap-2">
            <Badge :variant="status?.telegram.mounted ? 'up' : status?.telegram.enabled ? 'gold' : 'default'" dot>
              {{ status?.telegram.mounted ? '已挂载' : status?.telegram.enabled ? '待补齐配置' : '未启用' }}
            </Badge>
            <label class="flex cursor-pointer items-center gap-1.5 text-[12px] font-medium text-fg">
              <input v-model="tgEnabled" type="checkbox" class="size-4 accent-primary" />
              启用
            </label>
          </div>
        </template>
      </CardHeader>

      <div class="grid gap-3.5 sm:grid-cols-2">
        <div>
          <div class="flex items-center justify-between gap-2">
            <label class="label-micro">Bot Token</label>
            <span v-if="status?.telegram.tokenSet && !tgClearToken" class="inline-flex items-center gap-1 text-[11px] text-up">
              <ShieldCheck class="size-3" /> 已保存
            </span>
            <span v-else-if="tgClearToken" class="text-[11px] text-down">保存时将清除</span>
          </div>
          <div class="mt-1.5 flex items-center gap-2">
            <Input
              v-model="tgToken"
              type="password"
              autocomplete="off"
              class="min-w-0 flex-1 font-mono"
              :placeholder="status?.telegram.tokenSet && !tgClearToken ? '已保存（留空保持不变）' : '123456:ABC-DEF...'"
              @input="tgClearToken = false"
            />
            <Button
              v-if="status?.telegram.tokenSet && !tgClearToken"
              variant="ghost"
              size="sm"
              class="shrink-0"
              title="清除已保存的 Bot Token"
              @click="tgClearToken = true; tgToken = ''"
            >
              <Trash2 class="size-3.5" />
            </Button>
          </div>
        </div>

        <div>
          <label class="label-micro block">Chat ID</label>
          <Input
            v-model="tgChatId"
            class="mt-1.5 font-mono"
            placeholder="例如 -1001234567890 或个人 ID"
          />
        </div>
      </div>
    </Card>

    <!-- 企业微信 / Server酱 通道 -->
    <Card>
      <CardHeader label="企业微信 / Server酱 Webhook">
        <template #action>
          <div class="flex items-center gap-2">
            <Badge :variant="status?.wecom.mounted ? 'up' : status?.wecom.enabled ? 'gold' : 'default'" dot>
              {{ status?.wecom.mounted ? '已挂载' : status?.wecom.enabled ? '待补齐配置' : '未启用' }}
            </Badge>
            <label class="flex cursor-pointer items-center gap-1.5 text-[12px] font-medium text-fg">
              <input v-model="wcEnabled" type="checkbox" class="size-4 accent-primary" />
              启用
            </label>
          </div>
        </template>
      </CardHeader>

      <div>
        <div class="flex items-center justify-between gap-2">
          <label class="label-micro">Webhook URL</label>
          <span v-if="status?.wecom.webhookSet && !wcClearWebhook" class="inline-flex items-center gap-1 text-[11px] text-up">
            <ShieldCheck class="size-3" /> 已保存
          </span>
          <span v-else-if="wcClearWebhook" class="text-[11px] text-down">保存时将清除</span>
        </div>
        <div class="mt-1.5 flex items-center gap-2">
          <Input
            v-model="wcWebhook"
            type="password"
            autocomplete="off"
            class="min-w-0 flex-1 font-mono"
            :placeholder="status?.wecom.webhookSet && !wcClearWebhook ? '已保存（留空保持不变）' : 'https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=... 或 https://sctapi.ftqq.com/<SENDKEY>.send'"
            @input="wcClearWebhook = false"
          />
          <Button
            v-if="status?.wecom.webhookSet && !wcClearWebhook"
            variant="ghost"
            size="sm"
            class="shrink-0"
            title="清除已保存的 Webhook URL"
            @click="wcClearWebhook = true; wcWebhook = ''"
          >
            <Trash2 class="size-3.5" />
          </Button>
        </div>
        <p class="mt-1 text-[11px] text-faint-fg">自动识别企业微信群机器人（Markdown）与 Server酱（sctapi.ftqq.com）地址格式。</p>
      </div>
    </Card>

    <!-- 保存操作栏 -->
    <div class="flex flex-wrap items-center justify-between gap-3">
      <div class="flex items-center gap-1.5 text-[11.5px] text-faint-fg">
        <Bell class="size-3.5" />
        <span>保存后立即热重载生效，无需重启内核进程。</span>
      </div>
      <Button variant="gold" size="default" :disabled="saving" @click="saveConfig">
        {{ saving ? '保存中…' : '保存并立即生效' }}
      </Button>
    </div>
  </div>
</template>
