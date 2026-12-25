<script setup lang="ts">
/**
 * 设置 · 通知告警 —— Telegram / 微信 ClawBot 告警通道配置、扫码绑定与连通性测试。
 * 敏感凭证（Bot Token、Context Token）采用单向写入：保存或扫码确认后由内核
 * AES-256-GCM 加密落库并热重载 NotifyDispatcher，绝不向前端回显明文。
 */
import { computed, onMounted, onUnmounted, ref } from 'vue'
import { Bell, ExternalLink, QrCode, RefreshCw, Send, ShieldCheck, Trash2, X } from 'lucide-vue-next'
import { api } from '@/api/client'
import Card from '@/components/ui/card/Card.vue'
import CardHeader from '@/components/ui/card/CardHeader.vue'
import Badge from '@/components/ui/badge/Badge.vue'
import Button from '@/components/ui/button/Button.vue'
import Input from '@/components/ui/input/Input.vue'
import Switch from '@/components/ui/switch/Switch.vue'
import AlertBanner from '@/components/ui/alert/AlertBanner.vue'

interface NotifyStatus {
  active: boolean
  hotReloadSupported: boolean
  mountedPlugins: string[]
  enabledPlugins: string[]
  cooldownSecs: number
  telegram: { enabled: boolean; tokenSet: boolean; chatId: string | null; mounted: boolean }
  clawbot: {
    enabled: boolean
    tokenSet: boolean
    userId: string | null
    baseUrl: string | null
    contextTokenSet: boolean
    mounted: boolean
  }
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

const cbEnabled = ref(false)
const cbToken = ref('')
const cbClearToken = ref(false)
const cbUserId = ref('')
const cbBaseUrl = ref('')
const cbContextToken = ref('')
const cbClearContextToken = ref(false)
const testMsg = ref('')

// Weixin ClawBot QR login state
const qrLoading = ref(false)
const qrCodeToken = ref<string | null>(null)
const qrImgContent = ref<string | null>(null)
const qrBaseUrl = ref<string | null>(null)
const qrLoginStatus = ref<string | null>(null)
let qrPollSession = 0

const qrImageSrc = computed(() =>
  qrImgContent.value
    ? `https://api.qrserver.com/v1/create-qr-code/?size=180x180&data=${encodeURIComponent(qrImgContent.value)}`
    : null,
)

const qrStatusLabel = computed(() => {
  switch (qrLoginStatus.value) {
    case 'wait':
      return '请使用微信扫描二维码'
    case 'scaned':
      return '已扫码，请在微信中点击确认授权…'
    case 'confirmed':
      return '绑定成功'
    case 'expired':
      return '二维码已过期，请点击刷新'
    default:
      return ''
  }
})

function cancelQrLogin(): void {
  qrPollSession += 1
  qrCodeToken.value = null
  qrImgContent.value = null
  qrBaseUrl.value = null
  qrLoginStatus.value = null
}

function hydrateForm(s: NotifyStatus): void {
  cooldownSecs.value = String(s.cooldownSecs || 300)
  tgEnabled.value = s.telegram.enabled
  tgChatId.value = s.telegram.chatId ?? ''
  tgToken.value = ''
  tgClearToken.value = false

  cbEnabled.value = s.clawbot.enabled
  cbUserId.value = s.clawbot.userId ?? ''
  cbBaseUrl.value = s.clawbot.baseUrl ?? ''
  cbToken.value = ''
  cbClearToken.value = false
  cbContextToken.value = ''
  cbClearContextToken.value = false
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

async function startClawbotQr(): Promise<void> {
  if (qrLoading.value) return
  qrLoading.value = true
  err.value = null
  feedback.value = null
  const session = ++qrPollSession
  try {
    const doc = await api.notifyClawbotQr(cbBaseUrl.value.trim() || undefined)
    if (session !== qrPollSession) return
    qrCodeToken.value = doc.qrcode
    qrImgContent.value = doc.qrcodeImgContent
    qrBaseUrl.value = doc.baseUrl
    qrLoginStatus.value = 'wait'
    void pollClawbotQr(session, doc.qrcode, doc.baseUrl)
  } catch (e) {
    if (session === qrPollSession) {
      err.value = e instanceof Error ? e.message : String(e)
    }
  } finally {
    qrLoading.value = false
  }
}

async function pollClawbotQr(session: number, qrcode: string, baseUrl: string): Promise<void> {
  for (let round = 0; round < 12; round += 1) {
    if (session !== qrPollSession) return
    try {
      const doc = await api.notifyClawbotQrStatus({ qrcode, baseUrl })
      if (session !== qrPollSession) return
      qrLoginStatus.value = doc.loginStatus
      if (doc.loginStatus === 'confirmed') {
        if (doc.status) {
          status.value = doc.status
          hydrateForm(doc.status)
        } else {
          await loadStatus()
        }
        cancelQrLogin()
        if (doc.persistNote) {
          feedbackTone.value = 'warn'
          feedback.value = doc.persistNote
        } else {
          feedbackTone.value = 'info'
          feedback.value =
            '微信 ClawBot 扫码绑定成功并已热挂载生效。请在微信中向该 ClawBot 发送任意一条消息建立会话，再点击「测试推送」。'
        }
        return
      }
      if (doc.loginStatus === 'expired') {
        return
      }
    } catch (e) {
      if (session !== qrPollSession) return
      err.value = e instanceof Error ? e.message : String(e)
      return
    }
    await new Promise((resolve) => setTimeout(resolve, 1200))
  }
  if (session === qrPollSession) {
    qrLoginStatus.value = 'expired'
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
    if (cbEnabled.value) enabledPlugins.push('clawbot')
    const parsedCooldown = Math.max(5, Math.min(86400, Math.round(Number(cooldownSecs.value) || 300)))

    const doc = await api.notifySet({
      enabledPlugins,
      cooldownSecs: parsedCooldown,
      telegramBotToken: tgToken.value.trim() || undefined,
      clearTelegramBotToken: tgClearToken.value,
      telegramChatId: tgChatId.value.trim(),
      clawbotBotToken: cbToken.value.trim() || undefined,
      clearClawbotBotToken: cbClearToken.value,
      clawbotUserId: cbUserId.value.trim(),
      clawbotBaseUrl: cbBaseUrl.value.trim(),
      clawbotContextToken: cbContextToken.value.trim() || undefined,
      clearClawbotContextToken: cbClearContextToken.value,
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

onUnmounted(() => {
  qrPollSession += 1
})
</script>

<template>
  <div class="space-y-3.5">
    <AlertBanner v-if="err" tone="error">{{ err }}</AlertBanner>
    <AlertBanner v-if="feedback" :tone="feedbackTone">{{ feedback }}</AlertBanner>

    <!-- 概览与防抖冷却 -->
    <Card>
      <CardHeader label="告警广播与防抖">
        <template #icon>
          <Bell />
        </template>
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
        内核在下单成交、持仓平仓，以及触发日亏熔断（LossBreaker）、连续拒单自动冻结、WebSocket 断流超过 10 秒、到期异常平仓、实盘余额漂移及看门狗告警时，会通过有界异步队列向已挂载的通知插件广播。下单与平仓通知不受防轰炸冷却限制，敏感凭证加密落库，页面永不回显明文。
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
        <template #icon>
          <Send />
        </template>
        <template #action>
          <div class="flex items-center gap-2">
            <Badge :variant="status?.telegram.mounted ? 'up' : status?.telegram.enabled ? 'gold' : 'default'" dot>
              {{ status?.telegram.mounted ? '已挂载' : status?.telegram.enabled ? '待补齐配置' : '未启用' }}
            </Badge>
            <Switch v-model="tgEnabled" label="启用" />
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
              type="text"
              name="bk_notify_tg_token"
              autocomplete="off"
              autocorrect="off"
              autocapitalize="off"
              spellcheck="false"
              data-1p-ignore="true"
              data-lpignore="true"
              data-bwignore="true"
              class="secret-mask min-w-0 flex-1 font-mono"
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
            name="bk_notify_tg_chat"
            autocomplete="off"
            autocorrect="off"
            autocapitalize="off"
            spellcheck="false"
            data-1p-ignore="true"
            data-lpignore="true"
            data-bwignore="true"
            class="mt-1.5 font-mono"
            placeholder="例如 -1001234567890 或个人 ID"
          />
        </div>
      </div>
    </Card>

    <!-- 微信 ClawBot 通道 -->
    <Card>
      <CardHeader label="微信 ClawBot 推送">
        <template #icon>
          <QrCode />
        </template>
        <template #action>
          <div class="flex items-center gap-2">
            <Badge :variant="status?.clawbot.mounted ? 'up' : status?.clawbot.enabled ? 'gold' : 'default'" dot>
              {{ status?.clawbot.mounted ? '已挂载' : status?.clawbot.enabled ? '待补齐配置' : '未启用' }}
            </Badge>
            <Switch v-model="cbEnabled" label="启用" />
          </div>
        </template>
      </CardHeader>

      <div class="space-y-3.5">
        <!-- 微信扫码绑定 -->
        <div class="rounded-lg border border-border/60 bg-surface/40 p-3">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <div>
              <div class="text-[12.5px] font-medium text-fg">微信扫码一键绑定</div>
              <p class="mt-0.5 text-[11px] text-faint-fg">
                通过腾讯 iLink Bot 协议获取二维码，微信扫码确认后自动加密保存 Bot Token 与用户 ID 并立即热挂载。
              </p>
            </div>
            <div class="flex items-center gap-2">
              <Button
                variant="outline"
                size="sm"
                :disabled="qrLoading"
                @click="startClawbotQr"
              >
                <QrCode class="size-3.5" />
                {{ qrLoading ? '获取中…' : qrCodeToken ? '刷新二维码' : '微信扫码登录' }}
              </Button>
              <Button
                v-if="qrCodeToken"
                variant="ghost"
                size="sm"
                title="取消扫码"
                @click="cancelQrLogin"
              >
                <X class="size-3.5" />
              </Button>
            </div>
          </div>

          <div v-if="qrCodeToken && qrImageSrc" class="mt-3 flex flex-wrap items-center gap-4 border-t border-border/40 pt-3">
            <img
              :src="qrImageSrc"
              alt="微信 ClawBot 登录二维码"
              class="size-[160px] rounded-md border border-border/60 bg-panel-2 p-1.5"
            />
            <div class="min-w-0 flex-1 space-y-1.5">
              <div class="flex items-center gap-2">
                <Badge :variant="qrLoginStatus === 'expired' ? 'down' : qrLoginStatus === 'scaned' ? 'gold' : 'up'" dot>
                  {{ qrStatusLabel }}
                </Badge>
              </div>
              <p class="text-[11.5px] text-muted-fg">
                扫码确认后，请在微信中向该 ClawBot 发送任意一条消息以建立推送会话（插件会自动拉取最新 Context Token）。
              </p>
              <a
                v-if="qrImgContent"
                :href="qrImgContent"
                target="_blank"
                rel="noopener noreferrer"
                class="inline-flex items-center gap-1 text-[11.5px] text-gold hover:underline"
              >
                <ExternalLink class="size-3" />
                直接打开微信授权链接
              </a>
            </div>
          </div>
        </div>

        <!-- 手动/高级凭证 -->
        <div class="grid gap-3.5 sm:grid-cols-2">
          <div>
            <div class="flex items-center justify-between gap-2">
              <label class="label-micro">Bot Token</label>
              <span v-if="status?.clawbot.tokenSet && !cbClearToken" class="inline-flex items-center gap-1 text-[11px] text-up">
                <ShieldCheck class="size-3" /> 已保存
              </span>
              <span v-else-if="cbClearToken" class="text-[11px] text-down">保存时将清除</span>
            </div>
            <div class="mt-1.5 flex items-center gap-2">
              <Input
                v-model="cbToken"
                type="text"
                name="bk_notify_cb_token"
                autocomplete="off"
                autocorrect="off"
                autocapitalize="off"
                spellcheck="false"
                data-1p-ignore="true"
                data-lpignore="true"
                data-bwignore="true"
                class="secret-mask min-w-0 flex-1 font-mono"
                :placeholder="status?.clawbot.tokenSet && !cbClearToken ? '已保存（留空保持不变）' : '扫码自动填充或手动粘贴 bot_token'"
                @input="cbClearToken = false"
              />
              <Button
                v-if="status?.clawbot.tokenSet && !cbClearToken"
                variant="ghost"
                size="sm"
                class="shrink-0"
                title="清除已保存的 Bot Token"
                @click="cbClearToken = true; cbToken = ''"
              >
                <Trash2 class="size-3.5" />
              </Button>
            </div>
          </div>

          <div>
            <label class="label-micro block">User ID（ilink_user_id）</label>
            <Input
              v-model="cbUserId"
              name="bk_notify_cb_uid"
              autocomplete="off"
              autocorrect="off"
              autocapitalize="off"
              spellcheck="false"
              data-1p-ignore="true"
              data-lpignore="true"
              data-bwignore="true"
              class="mt-1.5 font-mono"
              placeholder="例如 xxx@im.wechat（扫码自动填充）"
            />
          </div>

          <div>
            <label class="label-micro block">API Base URL（可选）</label>
            <Input
              v-model="cbBaseUrl"
              name="bk_notify_cb_base"
              autocomplete="off"
              autocorrect="off"
              autocapitalize="off"
              spellcheck="false"
              data-1p-ignore="true"
              data-lpignore="true"
              data-bwignore="true"
              class="mt-1.5 font-mono"
              placeholder="默认 https://ilinkai.weixin.qq.com"
            />
          </div>

          <div>
            <div class="flex items-center justify-between gap-2">
              <label class="label-micro">Context Token（可选）</label>
              <span v-if="status?.clawbot.contextTokenSet && !cbClearContextToken" class="inline-flex items-center gap-1 text-[11px] text-up">
                <ShieldCheck class="size-3" /> 已保存
              </span>
              <span v-else-if="cbClearContextToken" class="text-[11px] text-down">保存时将清除</span>
            </div>
            <div class="mt-1.5 flex items-center gap-2">
              <Input
                v-model="cbContextToken"
                type="text"
                name="bk_notify_cb_ctx"
                autocomplete="off"
                autocorrect="off"
                autocapitalize="off"
                spellcheck="false"
                data-1p-ignore="true"
                data-lpignore="true"
                data-bwignore="true"
                class="secret-mask min-w-0 flex-1 font-mono"
                :placeholder="status?.clawbot.contextTokenSet && !cbClearContextToken ? '已保存（留空保持不变）' : '留空将自动从最新入站消息拉取'"
                @input="cbClearContextToken = false"
              />
              <Button
                v-if="status?.clawbot.contextTokenSet && !cbClearContextToken"
                variant="ghost"
                size="sm"
                class="shrink-0"
                title="清除已保存的 Context Token"
                @click="cbClearContextToken = true; cbContextToken = ''"
              >
                <Trash2 class="size-3.5" />
              </Button>
            </div>
          </div>
        </div>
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

<style scoped>
/* Mask secret API tokens visually without using type="password", so browsers
   and password managers do not misclassify this settings page as a login form
   and autofill the panel username/password into Bot Token / User ID fields. */
.secret-mask {
  -webkit-text-security: disc;
}
</style>
