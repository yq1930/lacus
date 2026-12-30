<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from "vue"
import { RefreshCw } from "lucide-vue-next"
import {
  canChooseWorkspace,
  computerPermissionInfo,
  requestComputerPermission,
  restartLocalService,
  revealAppBundle,
  type DesktopPermissionInfo,
} from "../../desktop"
import { useSettingsText } from "../../i18n/settings-general"
import {
  readComputerSettings,
  readComputerStatus,
  type ComputerSettings,
  type ComputerStatus,
} from "../../rpc/general-settings"
import { useConnectionStore } from "../../stores/connection"
import GeneralSettingsStatus from "./GeneralSettingsStatus.vue"
import { messageFrom, reloadSettingsOnReconnect } from "./context"

type Permission = "accessibility" | "screenRecording"

const s = useSettingsText()
const connection = useConnectionStore()
const snapshot = ref<ComputerSettings>()
const status = ref<ComputerStatus>()
const desktopInfo = ref<DesktopPermissionInfo>()
const busy = ref(false)
const error = ref("")
const requestedOnce = ref<Record<Permission, boolean>>({ accessibility: false, screenRecording: false })
const restarting = ref(false)
let mounted = false
let refreshSeq = 0
let permSeq = 0
let activeRequest = false

const permissions: { id: Permission; label: [string, string] }[] = [
  { id: "accessibility", label: ["Accessibility", "辅助功能"] },
  { id: "screenRecording", label: ["Screen Recording", "屏幕录制"] },
]

async function readDesktopInfo(): Promise<DesktopPermissionInfo | undefined> {
  if (!canChooseWorkspace) return undefined
  try { return await computerPermissionInfo() }
  catch { return undefined }
}

async function load(): Promise<void> {
  if (busy.value || activeRequest) return
  const seq = ++refreshSeq
  permSeq += 1
  busy.value = true
  error.value = ""
  try {
    if (!connection.supports("computer.status") || !connection.supports("settings.view")) throw new Error(s("This server has no computer use.", "此服务器不支持电脑操作。"))
    const [next, state, info] = await Promise.all([
      connection.client.call("settings.view", { source: "computer", scope: "user" }, readComputerSettings),
      connection.client.call("computer.status", {}, readComputerStatus),
      readDesktopInfo(),
    ])
    if (!mounted || seq !== refreshSeq) return
    snapshot.value = next
    status.value = state
    desktopInfo.value = info
  } catch (cause) { if (mounted && seq === refreshSeq) error.value = messageFrom(cause) }
  finally { if (mounted && seq === refreshSeq) busy.value = false }
}
async function refreshPermissions(): Promise<void> {
  if (!mounted || busy.value || activeRequest || connection.phase !== "connected" || !status.value) return
  const seq = ++permSeq
  error.value = ""
  try {
    const [state, info] = await Promise.all([
      connection.client.call("computer.status", {}, readComputerStatus),
      readDesktopInfo(),
    ])
    if (!mounted || seq !== permSeq) return
    status.value = state
    desktopInfo.value = info
  } catch (cause) {
    if (!mounted || seq !== permSeq) return
    error.value = messageFrom(cause)
  }
}
async function write(document: Record<string, unknown>): Promise<void> {
  const current = snapshot.value
  if (!mounted || !current || busy.value || activeRequest) return
  const seq = ++refreshSeq
  permSeq += 1
  busy.value = true
  error.value = ""
  try {
    const next = await connection.client.call("settings.edit", { source: "computer", scope: "user", expectedRevision: current.revision, document, clear: [] }, readComputerSettings)
    if (mounted && seq === refreshSeq) snapshot.value = next
  } catch (cause) { if (mounted && seq === refreshSeq) error.value = messageFrom(cause) }
  finally { if (mounted && seq === refreshSeq) busy.value = false }
}
function toggle(): void {
  if (snapshot.value) void write({ ...snapshot.value.document, enabled: !snapshot.value.enabled })
}
function remove(bundleId: string): void {
  if (snapshot.value) void write({ ...snapshot.value.document, apps: snapshot.value.apps.filter((app) => app.bundleId !== bundleId) })
}
function allowed(permission: Permission): boolean {
  const fromService = status.value?.[permission] ?? false
  if (!canChooseWorkspace) return fromService
  return fromService || desktopInfo.value?.[permission] === true
}
function needsPermissionRestart(permission: Permission): boolean {
  const state = status.value
  if (!canChooseWorkspace || !state) return false
  if (permission === "screenRecording" && state.screenRecordingRestartRequired) return true
  return desktopInfo.value?.[permission] === true && !state[permission]
}

const needsRestart = computed(() => {
  if (!canChooseWorkspace || !status.value) return false
  if (status.value.screenRecordingRestartRequired) return true
  const info = desktopInfo.value
  return info !== undefined && (info.accessibility !== status.value.accessibility || info.screenRecording !== status.value.screenRecording)
})

const restartMessage = computed(() => {
  if (status.value?.screenRecordingRestartRequired) {
    return s(
      "Screen Recording is now allowed, but the running local service started before it was granted. Restart the local service to use it directly.",
      "屏幕录制权限已允许，但当前运行的本地服务在授权前启动。重启本地服务后即可直接使用该权限。",
    )
  }
  return s(
    "Lacus.app and the local service report different permissions. Restart the local service so it uses the current permissions.",
    "Lacus.app 与本地服务报告的权限状态不同。重启本地服务，让它使用当前权限。",
  )
})

const adHocGuidance = computed(() => {
  if (!canChooseWorkspace || !desktopInfo.value?.adHocSigned) return false
  return permissions.some((permission) => requestedOnce.value[permission.id] && !allowed(permission.id))
})

async function request(permission: Permission): Promise<void> {
  if (!mounted || busy.value || activeRequest) return
  const seq = ++refreshSeq
  permSeq += 1
  activeRequest = true
  error.value = ""
  requestedOnce.value[permission] = true
  try {
    if (canChooseWorkspace) {
      const info = await requestComputerPermission(permission)
      if (!mounted || seq !== refreshSeq) return
      desktopInfo.value = info
      const state = await connection.client.call("computer.status", {}, readComputerStatus)
      if (!mounted || seq !== refreshSeq) return
      status.value = state
    } else {
      const state = await connection.client.call("computer.request", { permission }, readComputerStatus)
      if (!mounted || seq !== refreshSeq) return
      status.value = state
    }
  } catch (cause) { if (mounted && seq === refreshSeq) error.value = messageFrom(cause) }
  finally { activeRequest = false }
}
async function restartService(): Promise<void> {
  if (!mounted || restarting.value) return
  restarting.value = true
  error.value = ""
  try { await restartLocalService() }
  catch (cause) { if (mounted) error.value = messageFrom(cause) }
  finally { if (mounted) restarting.value = false }
}
async function revealBundle(): Promise<void> {
  if (!mounted) return
  error.value = ""
  try { await revealAppBundle() }
  catch (cause) { if (mounted) error.value = messageFrom(cause) }
}
function onFocus(): void {
  void refreshPermissions()
}
function onVisibilityChange(): void {
  if (document.visibilityState === "visible") void refreshPermissions()
}

reloadSettingsOnReconnect(connection, load)
onMounted(() => {
  mounted = true
  void load()
  window.addEventListener("focus", onFocus)
  document.addEventListener("visibilitychange", onVisibilityChange)
})
onBeforeUnmount(() => {
  mounted = false
  refreshSeq += 1
  permSeq += 1
  window.removeEventListener("focus", onFocus)
  document.removeEventListener("visibilitychange", onVisibilityChange)
})
</script>

<template>
  <article class="settings-page">
    <header>
      <h2 data-route-heading tabindex="-1">{{ s('Computer use', '电脑操作') }}</h2>
      <p>{{ s('Lets the agent use the apps on this Mac. It asks you before it controls an app for the first time.', '让 Agent 操作这台 Mac 上的应用。第一次操作某个应用前，会先问你。') }}</p>
    </header>
    <GeneralSettingsStatus :busy="busy" :error="error" @reload="load" />
    <p v-if="status && !status.supported" class="ui-banner" data-tone="warning" role="status">{{ s('Computer use works only on macOS.', '电脑操作只支持 macOS。') }}</p>
    <template v-else-if="snapshot && status">
      <div class="settings-panel">
        <section class="settings-control-line" data-control="switch" aria-labelledby="computer-enabled">
          <div class="settings-control-label"><h3 id="computer-enabled">{{ s('Turn on computer use', '启用电脑操作') }}</h3></div>
          <button type="button" role="switch" class="ui-switch" :aria-checked="snapshot.enabled" aria-labelledby="computer-enabled" :disabled="busy || !connection.supports('settings.edit')" @click="toggle" />
        </section>
      </div>
      <div class="computer-head">
        <h3 class="settings-section-title">{{ s('macOS permissions', 'macOS 权限') }}</h3>
        <button type="button" class="ui-button" data-size="sm" data-variant="ghost" :disabled="busy" @click="refreshPermissions"><RefreshCw aria-hidden="true" />{{ s('Refresh', '重新检查') }}</button>
      </div>
      <p v-if="needsRestart" class="ui-banner" data-tone="warning" role="status">
        {{ restartMessage }}
        <button type="button" class="ui-button" data-size="sm" data-variant="secondary" :disabled="restarting" @click="restartService">{{ s('Restart local service', '重启本地服务') }}</button>
      </p>
      <p v-if="adHocGuidance" class="ui-banner" data-tone="info" role="status">
        {{ s('This local build is ad-hoc signed, so a rebuilt Lacus.app may not match the old permission entry. In System Settings, remove the old Lacus entry (−) and allow this Lacus.app again.', '本地构建使用 ad-hoc 签名，重新构建后的 Lacus.app 可能与旧的授权条目不再匹配。请在系统设置中移除旧的 Lacus 条目（−），再重新允许当前的 Lacus.app。') }}
        <button v-if="desktopInfo?.bundlePath" type="button" class="ui-button" data-size="sm" data-variant="secondary" @click="revealBundle">{{ s('Show Lacus.app in Finder', '在 Finder 中显示 Lacus.app') }}</button>
        <button type="button" class="ui-button" data-size="sm" data-variant="secondary" :disabled="restarting" @click="restartService">{{ s('Restart local service', '重启本地服务') }}</button>
      </p>
      <div class="settings-panel">
        <section v-for="permission in permissions" :key="permission.id" class="settings-control-line computer-line" :aria-labelledby="`computer-${permission.id}`">
          <div class="settings-control-label">
            <h4 :id="`computer-${permission.id}`">{{ s(permission.label[0], permission.label[1]) }}</h4>
            <p>{{ !allowed(permission.id) ? s('Not allowed', '未允许') : needsPermissionRestart(permission.id) ? s('Allowed (restart local service)', '已允许（需重启本地服务）') : s('Allowed', '已允许') }}</p>
          </div>
          <button v-if="!allowed(permission.id)" type="button" class="ui-button" data-size="md" data-variant="secondary" :disabled="busy || (!canChooseWorkspace && !connection.supports('computer.request'))" @click="request(permission.id)">{{ s('Allow in System Settings', '去系统设置允许') }}</button>
        </section>
      </div>
      <h3 class="settings-section-title">{{ s('Allowed apps', '已允许的应用') }}</h3>
      <div class="settings-panel">
        <p v-if="snapshot.apps.length === 0" class="settings-empty" role="status">{{ s('None yet', '还没有') }}</p>
        <section v-for="app in snapshot.apps" :key="app.bundleId" class="settings-control-line computer-line">
          <div class="settings-control-label">
            <h4>{{ app.name || app.bundleId }}</h4>
            <p>{{ app.bundleId }}</p>
          </div>
          <button type="button" class="ui-button" data-size="md" data-variant="ghost" :disabled="busy || !connection.supports('settings.edit')" @click="remove(app.bundleId)">{{ s('Remove', '移除') }}</button>
        </section>
      </div>
    </template>
  </article>
</template>

<style scoped>
.computer-line { grid-template-columns: minmax(0, 1fr) auto; }
.computer-head { display: flex; align-items: center; justify-content: space-between; gap: var(--space-3); margin: var(--space-6) 0 var(--space-2); }
.computer-head > .settings-section-title { margin: 0; }
</style>
