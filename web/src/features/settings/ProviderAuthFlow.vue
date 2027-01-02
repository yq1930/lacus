<script setup lang="ts">
import { computed, onBeforeUnmount, ref } from "vue"
import { useI18n } from "vue-i18n"
import { Copy, ExternalLink } from "lucide-vue-next"
import { copyText } from "../../clipboard"
import QrCode from "../../components/QrCode.vue"
import UiSelect, { type UiSelectOption } from "../../components/UiSelect.vue"
import { settingsMessages } from "../../i18n/settings"
import { useSettingsText } from "../../i18n/settings-general"
import { ConnectionLost, RequestTimeout } from "../../rpc/client"
import { readLoginAttempt, readLoginStatus, type LoginAttempt, type ManagementProvider } from "../../rpc/management"
import { readAck } from "../../rpc/read"
import { useConnectionStore } from "../../stores/connection"
import { useModelsStore } from "../../stores/models"
import { messageFrom, reloadSettingsOnReconnect } from "./context"

const props = defineProps<{ provider: ManagementProvider }>()
const emit = defineEmits<{ finished: [] }>()
const { t } = useI18n({ messages: settingsMessages })
const s = useSettingsText()
const connection = useConnectionStore()
const mode = ref(props.provider.account?.loginMethods.includes("browser") ? "browser" : "device")
const callback = ref("")
const attempt = ref<LoginAttempt>()
const busy = ref(false)
const polling = ref(false)
const error = ref("")
let timer: ReturnType<typeof setTimeout> | undefined
let generation = 0
let transientPollErrors = 0
let mounted = true
const namespace = computed(() => props.provider.account?.namespace ?? "account")
const target = computed(() => namespace.value === "account" ? { providerId: props.provider.providerId } : {})
const url = computed(() => attempt.value?.authorizationUrl ?? attempt.value?.verificationUriComplete ?? attempt.value?.verificationUri)
const methods = computed(() => props.provider.account?.loginMethods ?? [])
const methodOptions = computed<UiSelectOption[]>(() => methods.value.map((method) => ({ value: method, label: t(method) })))
/** A device login's complete verification URI, drawn as a QR code to scan with a phone. */
const qr = computed(() => mode.value === "device" ? attempt.value?.verificationUriComplete : undefined)
/** A WeChat QR code is only for WeChat to scan: there is no page to open or copy. */
const wechat = computed(() => {
  try { return qr.value !== undefined && new URL(qr.value).hostname === "weixin.qq.com" } catch { return false }
})

async function cancelAttempt(current: LoginAttempt): Promise<void> {
  await connection.client.call(`${namespace.value}.login.cancel`, { ...target.value, attemptId: current.attemptId }, readAck)
}
async function poll(clearError = true): Promise<void> {
  const current = attempt.value
  const epoch = generation
  if (!current || busy.value || polling.value || connection.phase !== "connected") return
  clearTimeout(timer)
  polling.value = true
  if (clearError) error.value = ""
  try {
    const status = await connection.client.call(`${namespace.value}.login.status`, { ...target.value, attemptId: current.attemptId }, readLoginStatus)
    if (!mounted || generation !== epoch) return
    const recovered = transientPollErrors > 0
    transientPollErrors = 0
    if (status === "pending") {
      if (recovered) error.value = ""
      timer = setTimeout(() => void poll(clearError || recovered), 1500)
    } else {
      attempt.value = undefined
      callback.value = ""
      if (status === "completed") {
        busy.value = true
        error.value = ""
        try {
          await useModelsStore().load(true)
          if (!mounted || generation !== epoch) return
          emit("finished")
        } finally {
          if (mounted && generation === epoch) busy.value = false
        }
      } else error.value = t(status)
    }
  } catch (cause) {
    if (mounted && generation === epoch) {
      error.value = messageFrom(cause)
      const isTransient = cause instanceof RequestTimeout || cause instanceof ConnectionLost
      if (isTransient && connection.phase === "connected" && attempt.value?.attemptId === current.attemptId && transientPollErrors < 20) {
        transientPollErrors += 1
        timer = setTimeout(() => void poll(false), 3000)
      }
    }
  } finally {
    if (mounted && generation === epoch) polling.value = false
  }
}
async function start(): Promise<void> {
  if (busy.value || attempt.value) return
  busy.value = true
  polling.value = false
  error.value = ""
  transientPollErrors = 0
  const epoch = ++generation
  try {
    const method = `${namespace.value}.login.${mode.value === "browser" ? "browser.begin" : "begin"}`
    if (!connection.supports(method)) throw new Error(t("missingMethod"))
    const current = await connection.client.call(method, {
      ...target.value,
      ...(namespace.value === "account" && mode.value === "browser" ? { redirectUri: "http://localhost:54321/auth/callback" } : {}),
    }, readLoginAttempt)
    if (!mounted || epoch !== generation) { await cancelAttempt(current); return }
    attempt.value = current
    timer = setTimeout(() => void poll(), 100)
  } catch (cause) {
    if (mounted && epoch === generation) error.value = messageFrom(cause)
  } finally { if (mounted && epoch === generation) busy.value = false }
}
async function finish(): Promise<void> {
  const current = attempt.value
  if (!current || busy.value || !callback.value.trim()) return
  clearTimeout(timer)
  busy.value = true
  polling.value = false
  error.value = ""
  const epoch = ++generation
  try {
    await connection.client.call(`${namespace.value}.login.browser.complete`, { ...target.value, attemptId: current.attemptId, callbackUrl: callback.value.trim() }, readAck)
    if (mounted && epoch === generation) {
      callback.value = ""
      timer = setTimeout(() => void poll(), 100)
    }
  } catch (cause) {
    if (mounted && epoch === generation) {
      error.value = messageFrom(cause)
      if (attempt.value !== undefined) timer = setTimeout(() => void poll(false), 1500)
    }
  } finally {
    if (mounted && epoch === generation) busy.value = false
  }
}
async function cancel(): Promise<void> {
  const current = attempt.value
  const epoch = ++generation
  transientPollErrors = 0
  clearTimeout(timer)
  attempt.value = undefined
  callback.value = ""
  busy.value = false
  polling.value = false
  if (!current) return
  try { await cancelAttempt(current) } catch (cause) { if (mounted && epoch === generation) error.value = messageFrom(cause) }
}
function open(): void { if (url.value) window.open(url.value, "_blank", "noopener,noreferrer") }
async function copy(): Promise<void> {
  if (!url.value) return
  try { await copyText(url.value) } catch (cause) { error.value = messageFrom(cause) }
}
function formatExpires(value: string | number): string {
  const date = new Date(value)
  return Number.isNaN(date.getTime()) ? "" : date.toLocaleTimeString()
}
reloadSettingsOnReconnect(connection, () => {
  transientPollErrors = 0
  return poll()
})
onBeforeUnmount(() => {
  mounted = false
  ++generation
  clearTimeout(timer)
  callback.value = ""
  if (attempt.value) void cancelAttempt(attempt.value).catch(() => undefined)
})
</script>

<template>
  <form class="settings-auth settings-form" @submit.prevent="attempt ? finish() : start()">
    <template v-if="!attempt">
      <label v-if="namespace === 'account' && methods.length > 1"><span>{{ t("authType") }}</span><UiSelect v-model="mode" :options="methodOptions" size="md" :disabled="busy" :aria-label="t('authType')" /></label>
      <div class="settings-inline-actions">
        <button class="ui-button" data-variant="primary" type="submit" :disabled="busy || connection.phase !== 'connected'">{{ busy ? t("working") : t("login") }}</button>
      </div>
    </template>
    <template v-else>
      <div v-if="qr" class="auth-qr">
        <QrCode :value="qr" :label="wechat ? s('WeChat sign-in QR code', '微信登录二维码') : s('Sign-in QR code', '登录二维码')" />
        <div class="auth-qr-text">
          <strong role="status">{{ wechat ? s('Scan with WeChat to sign in', '用微信扫一扫登录') : s('Scan with your phone to sign in', '用手机扫码登录') }}</strong>
          <p v-if="attempt.userCode">{{ s('Code', wechat ? '验证码' : '配对码') }} <code class="auth-qr-code">{{ attempt.userCode }}</code></p>
          <p class="settings-meta">{{ t("expires") }}: {{ formatExpires(attempt.expiresAt) }}</p>
        </div>
      </div>
      <template v-else>
        <p class="settings-help" role="status">{{ t("waiting") }}</p>
        <code v-if="attempt.userCode" class="settings-auth-code">{{ attempt.userCode }}</code>
      </template>
      <div v-if="!wechat" class="settings-inline-actions">
        <button class="ui-button" data-variant="primary" type="button" @click="open"><ExternalLink aria-hidden="true" />{{ t("openAuth") }}</button>
        <button class="ui-button" data-variant="secondary" type="button" @click="copy"><Copy aria-hidden="true" />{{ t("copy") }}</button>
      </div>
      <p v-if="!qr" class="settings-meta">{{ t("expires") }}: {{ formatExpires(attempt.expiresAt) }}</p>
      <template v-if="mode === 'browser'">
        <label><span>{{ t("callback") }}</span><textarea v-model="callback" class="ui-field" rows="3" autocomplete="off" spellcheck="false" /></label>
        <p class="settings-help">{{ t("callbackHint") }}</p>
      </template>
      <div class="settings-inline-actions">
        <button v-if="mode === 'browser'" class="ui-button" data-variant="primary" type="submit" :disabled="busy || !callback.trim() || connection.phase !== 'connected'">{{ t("finish") }}</button>
        <button class="ui-button" data-variant="secondary" type="button" :disabled="busy" @click="cancel">{{ t("cancel") }}</button>
      </div>
    </template>
    <p v-if="error" class="ui-banner" data-tone="danger" role="alert">{{ error }} <button v-if="attempt && !busy" class="ui-button" data-variant="ghost" type="button" :disabled="polling || connection.phase !== 'connected'" @click="poll()">{{ t("retry") }}</button></p>
  </form>
</template>

<style scoped>
.auth-qr { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-5); }
.auth-qr-text { display: grid; min-width: 0; flex: 1 1 200px; gap: var(--space-2); }
.auth-qr-text strong { font-size: var(--text-base); font-weight: var(--weight-medium); }
.auth-qr-text p { margin: 0; color: var(--muted-foreground); font-size: var(--text-md); }
.auth-qr-code { margin-left: var(--space-1); color: var(--foreground); font: var(--weight-medium) var(--text-lg) var(--font-mono); letter-spacing: .12em; }
</style>
