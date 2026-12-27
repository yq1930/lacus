<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import ConfirmDialog from "../../components/ConfirmDialog.vue"
import { useSettingsText } from "../../i18n/settings-general"
import { RpcError } from "../../rpc/client"
import { NOTIFICATION_CHANNELS, NOTIFICATION_EVENTS, readNotificationSettings, type NotificationChannel, type NotificationEvent, type NotificationSettings } from "../../rpc/general-settings"
import { canChooseWorkspace } from "../../desktop"
import { useConnectionStore } from "../../stores/connection"
import { usePreferencesStore } from "../../stores/preferences"
import GeneralSettingsStatus from "./GeneralSettingsStatus.vue"
import { bindSettingsDirty, messageFrom, reloadSettingsOnReconnect } from "./context"

type Bilingual = [string, string]
const CHANNELS: { id: NotificationChannel; name: Bilingual; secret?: Bilingual; placeholder: string }[] = [
  { id: "wecom", name: ["WeCom", "企业微信"], placeholder: "https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=…" },
  { id: "feishu", name: ["Feishu", "飞书"], secret: ["Signing secret", "签名校验密钥"], placeholder: "https://open.feishu.cn/open-apis/bot/v2/hook/…" },
  { id: "dingtalk", name: ["DingTalk", "钉钉"], secret: ["Signing secret", "加签密钥"], placeholder: "https://oapi.dingtalk.com/robot/send?access_token=…" },
]
const EVENTS: { id: NotificationEvent; label: Bilingual }[] = [
  { id: "turnCompleted", label: ["Task completed", "任务完成"] },
  { id: "turnFailed", label: ["Task failed", "任务失败"] },
  { id: "approvalPending", label: ["Waiting for approval", "等待审批"] },
  { id: "questionPending", label: ["Waiting for an answer or plan review", "等待回答或确认计划"] },
  { id: "scheduleEnded", label: ["Scheduled task results", "定时任务结果"] },
]

type ChannelForm = {
  enabled: boolean
  webhook: string
  secret: string
  forget: boolean
  clearSecret: boolean
  /** Values before Remove, restored when the user clicks Undo. */
  beforeForget?: { enabled: boolean; webhook: string; secret: string; clearSecret: boolean }
}
const s = useSettingsText()
const { locale } = useI18n()
const connection = useConnectionStore()
const prefs = usePreferencesStore()
const confirm = ref<InstanceType<typeof ConfirmDialog>>()
const snapshot = ref<NotificationSettings>()
const form = reactive(Object.fromEntries(NOTIFICATION_CHANNELS.map((id) => [id, { enabled: false, webhook: "", secret: "", forget: false, clearSecret: false }])) as Record<NotificationChannel, ChannelForm>)
const events = reactive(Object.fromEntries(NOTIFICATION_EVENTS.map((id) => [id, true])) as Record<NotificationEvent, boolean>)
const busy = ref(false)
const error = ref("")
const saved = ref(false)
const testing = ref<NotificationChannel>()
const tested = reactive<Partial<Record<NotificationChannel, { ok: boolean; text: string }>>>({})
let testSeq = 0
let mounted = true

function clearTest(): void {
  ++testSeq
  testing.value = undefined
  for (const id of NOTIFICATION_CHANNELS) delete tested[id]
}

const editable = computed(() => connection.supports("settings.edit"))
function fieldsVisible(id: NotificationChannel): boolean {
  return form[id].enabled || form[id].forget
}
const dirty = computed(() => {
  const current = snapshot.value
  return current !== undefined && (
    NOTIFICATION_CHANNELS.some((id) => {
      const visible = fieldsVisible(id)
      return form[id].enabled !== current.channels[id].enabled
        || (visible && form[id].webhook.trim() !== "")
        || (visible && form[id].secret.trim() !== "")
        || form[id].forget
        || (visible && form[id].clearSecret)
    })
    || NOTIFICATION_EVENTS.some((id) => events[id] !== current.events[id])
  )
})
function keepsWebhook(id: NotificationChannel): boolean {
  return snapshot.value?.channels[id].webhookSet === true && !form[id].forget
}
function keepsSecret(id: NotificationChannel): boolean {
  return snapshot.value?.channels[id].secretSet === true && !form[id].forget && !form[id].clearSecret
}
function channelStatus(id: NotificationChannel): { tone?: "success" | "primary"; label: string } {
  if (form[id].enabled) return { tone: "success", label: s("Enabled", "已启用") }
  if (snapshot.value?.channels[id].webhookSet === true && !form[id].forget) return { tone: "primary", label: s("Configured", "已配置") }
  return { label: s("Not configured", "未配置") }
}
const problem = computed(() => {
  for (const { id, name } of CHANNELS) {
    if (!fieldsVisible(id)) continue
    const webhook = form[id].webhook.trim()
    if (webhook !== "" && !(URL.canParse(webhook) && /^https?:\/\//i.test(webhook))) return s(`Enter the ${name[0]} webhook as a complete URL starting with http:// or https://.`, `请填写完整的${name[1]} Webhook 地址，以 http:// 或 https:// 开头。`)
    if (form[id].enabled && webhook === "" && !keepsWebhook(id)) return s(`Enter the ${name[0]} webhook.`, `请填写${name[1]}的 Webhook 地址。`)
  }
  return ""
})
bindSettingsDirty(dirty)
watch(() => NOTIFICATION_CHANNELS.map((id) => [form[id].enabled, form[id].webhook, form[id].secret, form[id].forget, form[id].clearSecret]), clearTest)

function apply(next: NotificationSettings): void {
  snapshot.value = next
  for (const id of NOTIFICATION_CHANNELS) Object.assign(form[id], { enabled: next.channels[id].enabled, webhook: "", secret: "", forget: false, clearSecret: false, beforeForget: undefined })
  Object.assign(events, next.events)
  clearTest()
}
async function load(): Promise<void> {
  if (busy.value) return
  if (dirty.value && !await confirm.value?.open(s("Discard unsaved notification settings?", "放弃未保存的通知设置？"), { confirmLabel: s("Discard", "放弃") })) return
  if (!mounted || busy.value) return
  busy.value = true
  error.value = ""
  saved.value = false
  clearTest()
  try {
    if (!connection.supports("settings.view") || !connection.supports("notifications.test")) throw new Error(s("This server cannot send notifications.", "此服务器不支持推送通知。"))
    const next = await connection.client.call("settings.view", { source: "notifications", scope: "user" }, readNotificationSettings)
    if (!mounted) return
    apply(next)
  } catch (cause) { if (mounted) error.value = messageFrom(cause) }
  finally { if (mounted) busy.value = false }
}
async function save(): Promise<void> {
  const current = snapshot.value
  if (!mounted || !current || !dirty.value || problem.value !== "" || busy.value || connection.phase !== "connected") return
  busy.value = true
  error.value = ""
  saved.value = false
  try {
    const channels = Object.fromEntries(CHANNELS.map(({ id, secret }) => {
      const visible = fieldsVisible(id)
      const webhook = visible ? form[id].webhook.trim() : ""
      // Hiding or removing a channel discards any unsaved draft credentials.
      const typed = !visible || secret === undefined || form[id].forget || form[id].clearSecret ? "" : form[id].secret.trim()
      return [id, { enabled: form[id].enabled, ...(webhook === "" ? {} : { webhook }), ...(typed === "" ? {} : { secret: typed }) }]
    }))
    const clear = CHANNELS.flatMap(({ id, secret }) => {
      const paths: string[] = []
      if (form[id].forget && form[id].webhook.trim() === "") paths.push(`/channels/${id}/webhook`)
      if (secret !== undefined && (form[id].forget || (fieldsVisible(id) && form[id].clearSecret))) paths.push(`/channels/${id}/secret`)
      return paths
    })
    const document = { ...current.document, channels, events: { ...events }, language: locale.value.startsWith("zh") ? "zh" : "en" }
    const next = await connection.client.call("settings.edit", { source: "notifications", scope: "user", expectedRevision: current.revision, document, clear }, readNotificationSettings)
    if (!mounted) return
    apply(next)
    saved.value = true
  } catch (cause) { if (mounted) error.value = messageFrom(cause) }
  finally { if (mounted) busy.value = false }
}
function toggleEnabled(id: NotificationChannel): void {
  form[id].enabled = !form[id].enabled
  if (form[id].enabled) {
    form[id].forget = false
    form[id].beforeForget = undefined
  } else if (!form[id].forget) {
    form[id].webhook = ""
    form[id].secret = ""
    form[id].clearSecret = false
  }
  clearTest()
}
function forget(id: NotificationChannel): void {
  const field = form[id]
  if (!field.forget) {
    field.beforeForget = { enabled: field.enabled, webhook: field.webhook, secret: field.secret, clearSecret: field.clearSecret }
    field.forget = true
    field.enabled = false
    field.webhook = ""
    field.secret = ""
    field.clearSecret = false
  } else {
    const before = field.beforeForget
    field.forget = false
    field.beforeForget = undefined
    if (before !== undefined) {
      field.enabled = before.enabled
      field.webhook = before.webhook
      field.secret = before.secret
      field.clearSecret = before.clearSecret
    } else if (!field.enabled) {
      field.webhook = ""
      field.secret = ""
      field.clearSecret = false
    }
  }
  clearTest()
}
function toggleClearSecret(id: NotificationChannel): void {
  form[id].clearSecret = !form[id].clearSecret
  if (form[id].clearSecret) form[id].secret = ""
  clearTest()
}
function onSecretInput(id: NotificationChannel, event: Event): void {
  const target = event.target as HTMLInputElement | null
  if (target !== null && target.value.trim() !== "") form[id].clearSecret = false
}
async function test(id: NotificationChannel): Promise<void> {
  if (testing.value !== undefined || connection.phase !== "connected") return
  const seq = ++testSeq
  testing.value = id
  delete tested[id]
  try {
    await connection.client.call("notifications.test", { channel: id }, () => undefined, 30_000)
    if (!mounted || seq !== testSeq) return
    tested[id] = { ok: true, text: s("Sent. Check the group chat.", "已发送，请到群里查看。") }
  } catch (cause) {
    if (!mounted || seq !== testSeq) return
    const reason = cause instanceof RpcError && cause.appError === "delivery_failed" ? s(`Not delivered: ${cause.message}`, `发送失败：${cause.message}`) : messageFrom(cause)
    tested[id] = { ok: false, text: reason }
  } finally { if (mounted && seq === testSeq) testing.value = undefined }
}
reloadSettingsOnReconnect(connection, load, dirty)
onMounted(load)
onBeforeUnmount(() => {
  mounted = false
  clearTest()
})
</script>

<template>
  <article class="settings-page">
    <ConfirmDialog ref="confirm" />
    <header>
      <h2 data-route-heading tabindex="-1">{{ s('Notifications', '通知') }}</h2>
      <p>{{ s('Pushes to your group bots when a task ends or the agent needs you.', '任务结束或需要你处理时，推送到群机器人。') }}</p>
    </header>
    <GeneralSettingsStatus :busy="busy" :error="error" :saved="saved && !dirty" @reload="load" />
    <section v-if="canChooseWorkspace" class="notify-desktop">
      <h3 class="settings-section-title">{{ s('Desktop Notifications', '桌面通知') }}</h3>
      <div class="settings-panel">
        <section class="settings-control-line" data-control="switch" aria-labelledby="notify-desktop-master">
          <div class="settings-control-label"><h4 id="notify-desktop-master">{{ s('Desktop notifications', '桌面通知') }}</h4></div>
          <button type="button" role="switch" class="ui-switch" :aria-checked="prefs.desktopNotify" aria-labelledby="notify-desktop-master" @click="prefs.desktopNotify = !prefs.desktopNotify" />
        </section>
        <section class="settings-control-line" data-control="switch" aria-labelledby="notify-desktop-finished">
          <div class="settings-control-label"><h4 id="notify-desktop-finished">{{ s('Task finished', '任务完成') }}</h4></div>
          <button type="button" role="switch" class="ui-switch" :aria-checked="prefs.desktopNotifyFinished" aria-labelledby="notify-desktop-finished" :disabled="!prefs.desktopNotify" @click="prefs.desktopNotifyFinished = !prefs.desktopNotifyFinished" />
        </section>
        <section class="settings-control-line" data-control="switch" aria-labelledby="notify-desktop-approval">
          <div class="settings-control-label"><h4 id="notify-desktop-approval">{{ s('Approval requested', '请求审批') }}</h4></div>
          <button type="button" role="switch" class="ui-switch" :aria-checked="prefs.desktopNotifyApproval" aria-labelledby="notify-desktop-approval" :disabled="!prefs.desktopNotify" @click="prefs.desktopNotifyApproval = !prefs.desktopNotifyApproval" />
        </section>
        <section class="settings-control-line" data-control="switch" aria-labelledby="notify-desktop-question">
          <div class="settings-control-label"><h4 id="notify-desktop-question">{{ s('Questions & plan reviews', '提问与计划审阅') }}</h4></div>
          <button type="button" role="switch" class="ui-switch" :aria-checked="prefs.desktopNotifyQuestion" aria-labelledby="notify-desktop-question" :disabled="!prefs.desktopNotify" @click="prefs.desktopNotifyQuestion = !prefs.desktopNotifyQuestion" />
        </section>
        <section class="settings-control-line" data-control="switch" aria-labelledby="notify-desktop-sound">
          <div class="settings-control-label"><h4 id="notify-desktop-sound">{{ s('Notification sound', '通知提示音') }}</h4></div>
          <button type="button" role="switch" class="ui-switch" :aria-checked="prefs.desktopNotifySound" aria-labelledby="notify-desktop-sound" :disabled="!prefs.desktopNotify" @click="prefs.desktopNotifySound = !prefs.desktopNotifySound" />
        </section>
      </div>
    </section>
    <form v-if="snapshot" class="settings-form" @submit.prevent="save">
      <fieldset class="settings-fieldset" :disabled="busy || !editable || connection.phase !== 'connected'">
        <div v-for="channel in CHANNELS" :key="channel.id" class="settings-panel">
          <section class="settings-control-line" data-control="switch" :aria-labelledby="`notify-${channel.id}`">
            <div class="settings-control-label">
              <h3 :id="`notify-${channel.id}`" class="notify-channel-title">{{ s(...channel.name) }}<span class="ui-badge" data-size="sm" :data-tone="channelStatus(channel.id).tone">{{ channelStatus(channel.id).label }}</span></h3>
            </div>
            <div class="notify-channel-actions">
              <button
                v-if="snapshot.channels[channel.id].webhookSet"
                type="button"
                class="ui-button"
                data-size="sm"
                data-variant="ghost"
                :disabled="dirty || testing !== undefined || connection.phase !== 'connected' || busy"
                v-tooltip="dirty ? s('Save first', '请先保存') : undefined"
                @click="test(channel.id)"
              >{{ testing === channel.id ? s('Sending…', '发送中…') : s('Send test message', '发送测试消息') }}</button>
              <button type="button" role="switch" class="ui-switch" :aria-checked="form[channel.id].enabled" :aria-labelledby="`notify-${channel.id}`" @click="toggleEnabled(channel.id)" />
            </div>
          </section>
          <template v-if="form[channel.id].enabled || form[channel.id].forget">
            <section class="settings-control-line" :aria-labelledby="`notify-${channel.id}-webhook`">
              <div class="settings-control-label">
                <h4 :id="`notify-${channel.id}-webhook`">Webhook</h4>
                <p v-if="snapshot.channels[channel.id].webhookSet" class="notify-saved">
                  <span>{{ form[channel.id].forget ? s('Removed when you save.', '保存后清除。') : s('Saved. Leave empty to keep it.', '已保存，留空则保持不变。') }}</span>
                  <button type="button" class="ui-button" data-size="xs" data-variant="ghost" @click="forget(channel.id)">{{ form[channel.id].forget ? s('Undo', '撤销') : s('Remove', '清除') }}</button>
                </p>
              </div>
              <input v-model="form[channel.id].webhook" class="ui-field" data-size="md" type="password" autocomplete="off" spellcheck="false" :aria-labelledby="`notify-${channel.id}-webhook`" :disabled="form[channel.id].forget" :placeholder="keepsWebhook(channel.id) ? '••••••••' : form[channel.id].forget ? '' : channel.placeholder">
            </section>
            <section v-if="channel.secret && !form[channel.id].forget" class="settings-control-line" :aria-labelledby="`notify-${channel.id}-secret`">
              <div class="settings-control-label">
                <h4 :id="`notify-${channel.id}-secret`">{{ s(...channel.secret) }}</h4>
                <p v-if="snapshot.channels[channel.id].secretSet" class="notify-saved">
                  <span>{{ form[channel.id].clearSecret ? s('Cleared when you save.', '保存后清除。') : s('Saved. Leave empty to keep it.', '已保存，留空则保持不变。') }}</span>
                  <button type="button" class="ui-button" data-size="xs" data-variant="ghost" @click="toggleClearSecret(channel.id)">{{ form[channel.id].clearSecret ? s('Undo', '撤销') : s('Clear signing secret', '清除签名密钥') }}</button>
                </p>
              </div>
              <input v-model="form[channel.id].secret" class="ui-field" data-size="md" type="password" autocomplete="off" spellcheck="false" :aria-labelledby="`notify-${channel.id}-secret`" :disabled="form[channel.id].clearSecret" :placeholder="keepsSecret(channel.id) ? '••••••••' : form[channel.id].clearSecret ? '' : s('Optional', '可选')" @input="onSecretInput(channel.id, $event)">
            </section>
          </template>
          <p v-if="tested[channel.id]" class="notify-test-result" :data-ok="tested[channel.id]!.ok || undefined" role="status">{{ tested[channel.id]!.text }}</p>
        </div>
        <h3 class="settings-section-title">{{ s('Push these events', '推送这些事件') }}</h3>
        <div class="settings-panel">
          <section v-for="event in EVENTS" :key="event.id" class="settings-control-line" data-control="switch" :aria-labelledby="`notify-event-${event.id}`">
            <div class="settings-control-label"><h4 :id="`notify-event-${event.id}`">{{ s(...event.label) }}</h4></div>
            <button type="button" role="switch" class="ui-switch" :aria-checked="events[event.id]" :aria-labelledby="`notify-event-${event.id}`" @click="events[event.id] = !events[event.id]" />
          </section>
        </div>
      </fieldset>
      <p v-if="dirty && problem" class="ui-banner" data-tone="warning" role="alert">{{ problem }}</p>
      <footer class="settings-actions settings-savebar">
        <button class="ui-button" type="submit" data-size="md" data-variant="primary" :disabled="busy || !dirty || problem !== '' || !connection.supports('settings.edit') || connection.phase !== 'connected'">{{ s('Save', '保存') }}</button>
      </footer>
    </form>
  </article>
</template>

<style scoped>
.notify-channel-actions { display: inline-flex; align-items: center; gap: var(--space-3); }
.notify-channel-title { display: inline-flex; align-items: center; gap: var(--space-2); }
.notify-saved { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-1) var(--space-2); }
.notify-test-result { margin: 0; padding: var(--space-3) var(--space-5); border-top: 1px solid var(--border); color: var(--danger); font-size: var(--text-md); overflow-wrap: anywhere; }
.notify-test-result[data-ok] { color: var(--success); }
</style>
