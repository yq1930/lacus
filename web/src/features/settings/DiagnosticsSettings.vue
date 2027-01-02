<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from "vue"
import { useI18n } from "vue-i18n"
import { ChevronRight, Copy, Download, RefreshCw, Search } from "lucide-vue-next"
import { copyText } from "../../clipboard"
import ConfirmDialog from "../../components/ConfirmDialog.vue"
import { saveFile } from "../../desktop"
import { useSettingsText } from "../../i18n/settings-general"
import { readModelRecording, readPing, type ModelRecording } from "../../rpc/general-settings"
import { useConnectionStore } from "../../stores/connection"
import { useToastStore } from "../../stores/toast"
import GeneralSettingsStatus from "./GeneralSettingsStatus.vue"
import { messageFrom, reloadSettingsOnReconnect } from "./context"

const s = useSettingsText()
const { locale } = useI18n()
const connection = useConnectionStore()
const toast = useToastStore()
const confirm = ref<InstanceType<typeof ConfirmDialog>>()
const ping = ref<ReturnType<typeof readPing>>()
const latency = ref<number>()
const latencyHistory = ref<number[]>([])
const namespace = ref("all")
const busy = ref(false)
const error = ref("")
const search = ref("")
const methodsOpen = ref(false)
const recording = ref<ModelRecording>()
const confirming = ref(false)
let mounted = true
let requestSeq = 0
const namespaceCounts = computed(() => {
  const counts = new Map<string, number>()
  for (const method of connection.hello?.features ?? []) {
    const key = method.split(".")[0]
    if (key !== undefined && key !== "") counts.set(key, (counts.get(key) ?? 0) + 1)
  }
  return counts
})
const namespaces = computed(() => [...namespaceCounts.value.keys()].sort())
const features = computed(() => (connection.hello?.features ?? [])
  .filter((method) => (namespace.value === "all" || method.split(".")[0] === namespace.value) && method.toLocaleLowerCase().includes(search.value.toLocaleLowerCase()))
  .sort())
const latencyTier = computed(() => {
  const ms = latency.value
  if (ms === undefined) return undefined
  if (ms < 80) return { tone: "success", label: s("Fast", "快") }
  if (ms < 300) return { tone: "warning", label: s("Moderate", "一般") }
  return { tone: "danger", label: s("Slow", "慢") }
})
const sparkBars = computed(() => {
  const history = latencyHistory.value
  const max = Math.max(...history, 1)
  return history.map((value) => ({
    value,
    height: Math.max(20, Math.round(value / max * 100)),
    tone: value < 80 ? "primary" : value < 300 ? "warning" : "danger",
  }))
})
const phase = computed(() => {
  switch (connection.phase) {
    case "connected": return { tone: "success", label: s("Connected", "已连接") }
    case "connecting": return { tone: "warning", label: s("Connecting", "正在连接") }
    case "reconnecting": return { tone: "warning", label: s("Reconnecting", "正在重新连接") }
    case "unauthenticated": return { tone: "danger", label: s("Sign-in link expired", "登录链接已失效") }
    case "version-mismatch": return { tone: "danger", label: s("Version mismatch", "版本不匹配") }
  }
})
const commands = computed(() => [
  { id: "log", title: s("Log file", "日志文件"), note: s("The local service writes to the private rust/daemon.log in the data folder, appending across starts; the Help menu shows it in Finder.", "本地服务的输出写入数据目录中的私有 rust/daemon.log，跨启动追加；“帮助”菜单可在访达中显示它。"), lines: ["rust/daemon.log"], copy: false },
  { id: "level", title: s("Raise the log level", "提高日志级别"), note: s("RUST_LOG is read when the local service starts; unset, it keeps errors only. Quit Lacus, then reopen it from a terminal with the filter set.", "RUST_LOG 在本地服务启动时读取，未设置时只保留错误。先退出 Lacus，再在终端用下面的命令重新打开。"), lines: ["open --env RUST_LOG=debug -a Lacus"], copy: true },
])

async function refresh(): Promise<void> {
  if (busy.value) return
  const seq = ++requestSeq
  busy.value = true
  error.value = ""
  try {
    const start = performance.now()
    const nextPing = await connection.client.call("daemon.ping", {}, readPing)
    if (!mounted || seq !== requestSeq) return
    ping.value = nextPing
    latency.value = Math.round(performance.now() - start)
    latencyHistory.value = [...latencyHistory.value, latency.value].slice(-5)
    if (connection.supports("settings.read")) {
      const nextRecording = await connection.client.call("settings.read", { source: "model-log", scope: "user" }, readModelRecording)
      if (!mounted || seq !== requestSeq) return
      recording.value = nextRecording
    }
  } catch (cause) { if (mounted && seq === requestSeq) error.value = messageFrom(cause) }
  finally { if (mounted && seq === requestSeq) busy.value = false }
}
async function setRecording(enabled: boolean): Promise<void> {
  if (!recording.value || busy.value || confirming.value) return
  if (enabled) {
    confirming.value = true
    let confirmed = false
    try {
      confirmed = await confirm.value?.open(s("Record model requests and responses?", "录制模型请求和响应？"), { confirmLabel: s("Record", "开始录制"), detail: s("Recordings include prompts, source code and tool output. Custom headers may contain secrets. The file has no size limit or rotation.", "录制内容包含提示词、源代码和工具输出，自定义请求头可能含有密钥。文件没有大小限制，也不会轮换。") }) === true
    } finally {
      confirming.value = false
    }
    if (!confirmed || !mounted || busy.value) return
  }
  const current = recording.value
  if (!current) return
  const seq = ++requestSeq
  busy.value = true
  error.value = ""
  try {
    const next = await connection.client.call("settings.update", { source: "model-log", scope: "user", expectedRevision: current.revision, document: { enabled } }, readModelRecording)
    if (mounted && seq === requestSeq) recording.value = next
  } catch (cause) { if (mounted && seq === requestSeq) error.value = messageFrom(cause) }
  finally { if (mounted && seq === requestSeq) busy.value = false }
}
async function copy(text: string | undefined): Promise<void> {
  if (text === undefined) return
  try {
    await copyText(text)
    if (mounted) toast.push({ tone: "success", title: s("Copied", "已复制"), description: text })
  } catch (cause) { if (mounted) toast.push({ tone: "danger", title: s("Copy failed", "复制失败"), description: messageFrom(cause) }) }
}

function reportValue(value: unknown): string {
  if (value === undefined || value === null || value === "") return "—"
  return String(value).replace(/[`\r\n]+/g, (match) => match === "`" ? "'" : " ").trim() || "—"
}

function platformName(): string {
  if (typeof navigator === "undefined") return "—"
  const data = (navigator as Navigator & { userAgentData?: { platform?: string } }).userAgentData
  return reportValue(data?.platform || navigator.platform || "")
}

/** A strictly sanitized Markdown report of the facts already on this page; no credentials or values. */
function diagnosticsReport(): string {
  const hello = connection.hello
  const total = hello?.features.length ?? 0
  return [
    `# ${s("Lacus diagnostics", "Lacus 诊断报告")}`,
    "",
    `- ${s("Server version", "服务器版本")}: ${reportValue(hello?.serverVersion)}`,
    `- ${s("Protocol", "协议")}: ${reportValue(hello?.protocolVersion)}`,
    `- ${s("Instance", "实例")}: ${reportValue(hello?.instanceId)}`,
    `- ${s("Connection", "连接")}: ${reportValue(phase.value.label)}`,
    `- ${s("Round trip", "往返延迟")}: ${latency.value === undefined ? "—" : `${latency.value} ms`}`,
    `- ${s("Sessions", "会话")}: ${reportValue(ping.value?.sessions)}`,
    `- ${s("Connections", "连接数")}: ${reportValue(ping.value?.connections)}`,
    `- ${s("Advertised methods", "已声明的方法")}: ${total}`,
    `- ${s("Interface language", "界面语言")}: ${reportValue(locale.value)}`,
    `- ${s("Platform", "平台")}: ${platformName()}`,
  ].join("\n")
}

async function copyReport(): Promise<void> {
  try {
    await copyText(diagnosticsReport())
    if (mounted) toast.push({ tone: "success", title: s("Diagnostic report copied", "已复制诊断报告") })
  } catch (cause) { if (mounted) toast.push({ tone: "danger", title: s("Copy failed", "复制失败"), description: messageFrom(cause) }) }
}
async function exportReport(): Promise<void> {
  try {
    const path = await saveFile("lacus-diagnostics.md", diagnosticsReport(), "text/markdown;charset=utf-8")
    if (!mounted || path === undefined) return
    toast.push({ tone: "success", title: s("Diagnostics exported", "已导出诊断报告"), description: path })
  } catch (cause) {
    if (mounted) toast.push({ tone: "danger", title: s("Export failed", "导出失败"), description: messageFrom(cause) })
  }
}
reloadSettingsOnReconnect(connection, refresh)
onMounted(refresh)
onBeforeUnmount(() => { mounted = false })
</script>

<template>
  <article class="settings-page">
    <ConfirmDialog ref="confirm" />
    <header>
      <h2 data-route-heading tabindex="-1">{{ s('Diagnostics', '诊断') }}</h2>
      <p>{{ s('Live connection and server information. Credentials and bootstrap tokens are never shown here.', '连接和服务端的实时信息，不会显示凭据或引导令牌。') }}</p>
    </header>
    <GeneralSettingsStatus :busy="busy" :error="error" @reload="refresh" />

    <div class="diagnostics-head">
      <h3 class="settings-section-title">{{ s('Connection', '连接') }}</h3>
      <div class="diagnostics-head-actions">
        <button class="ui-button" type="button" data-size="sm" data-variant="ghost" :disabled="busy" @click="copyReport"><Copy aria-hidden="true" />{{ s('Copy diagnostics report', '复制诊断报告') }}</button>
        <button class="ui-button" type="button" data-size="sm" data-variant="ghost" :disabled="busy" @click="exportReport"><Download aria-hidden="true" />{{ s('Export diagnostics', '导出诊断报告') }}</button>
        <button class="ui-button" type="button" data-size="sm" data-variant="ghost" :disabled="busy" @click="refresh"><RefreshCw aria-hidden="true" />{{ s('Refresh', '刷新') }}</button>
      </div>
    </div>
    <dl class="settings-panel diagnostics-facts">
      <div><dt>{{ s('Server version', '服务器版本') }}</dt><dd>{{ connection.hello?.serverVersion ?? '—' }}</dd></div>
      <div><dt>{{ s('Protocol', '协议') }}</dt><dd>{{ connection.hello?.protocolVersion ?? '—' }}</dd></div>
      <div>
        <dt>{{ s('Instance', '实例') }}</dt>
        <dd>
          <code>{{ connection.hello?.instanceId ?? '—' }}</code>
          <button v-if="connection.hello?.instanceId" class="ui-icon-button" type="button" data-size="xs" data-variant="ghost" :aria-label="s('Copy instance ID', '复制实例 ID')" v-tooltip="s('Copy', '复制')" @click="copy(connection.hello?.instanceId)"><Copy aria-hidden="true" /></button>
        </dd>
      </div>
      <div><dt>{{ s('Connection', '连接') }}</dt><dd><span class="ui-badge" :data-tone="phase.tone">{{ phase.label }}</span></dd></div>
      <template v-if="ping">
        <div><dt>{{ s('Sessions', '会话') }}</dt><dd>{{ ping.sessions }}</dd></div>
        <div><dt>{{ s('Connections', '连接数') }}</dt><dd>{{ ping.connections }}</dd></div>
        <div>
          <dt>{{ s('Round trip', '往返延迟') }}</dt>
          <dd>
            <span class="diagnostics-latency-value">{{ latency }} ms</span>
            <span v-if="latencyTier" class="ui-badge" data-size="sm" :data-tone="latencyTier.tone">{{ latencyTier.label }}</span>
            <span v-if="sparkBars.length" class="diagnostics-spark" role="img" :aria-label="s('Recent round trips', '最近往返延迟')">
              <i v-for="(bar, index) in sparkBars" :key="index" :data-tone="bar.tone" :style="{ height: `${bar.height}%` }" :title="`${bar.value} ms`" />
            </span>
          </dd>
        </div>
      </template>
    </dl>

    <template v-if="recording">
      <h3 class="settings-section-title">{{ s('Model request recording', '模型请求录制') }}</h3>
      <div class="settings-panel">
        <section class="settings-control-line" data-control="switch" aria-labelledby="diagnostics-recording">
          <div class="settings-control-label">
            <h4 id="diagnostics-recording">{{ s('Record model requests and responses', '录制模型请求和响应') }}</h4>
            <p id="diagnostics-recording-note">{{ s('Written to model-log/recordings.jsonl in the daemon execution home. Applies to new requests without a restart.', '写入守护进程执行目录中的 model-log/recordings.jsonl，对新请求立即生效，无需重启。') }}</p>
            <p class="ui-field-hint" data-tone="warning">{{ s('Contains prompts, code and tool output; custom headers may contain secrets. No size limit or rotation.', '包含提示词、代码和工具输出，自定义请求头可能含有密钥；没有大小限制或轮换。') }}</p>
          </div>
          <button type="button" role="switch" class="ui-switch" :aria-checked="recording.enabled" aria-labelledby="diagnostics-recording" aria-describedby="diagnostics-recording-note" :disabled="busy || confirming || !connection.supports('settings.update')" @click="setRecording(!recording.enabled)" />
        </section>
      </div>
    </template>

    <h3 class="settings-section-title">{{ s('Process logs', '进程日志') }}</h3>
    <div class="settings-panel">
      <section v-for="command in commands" :key="command.id" class="settings-control-line" :aria-labelledby="`diagnostics-${command.id}`">
        <div class="settings-control-label">
          <h4 :id="`diagnostics-${command.id}`">{{ command.title }}</h4>
          <p>{{ command.note }}</p>
        </div>
        <div class="diagnostics-commands">
          <div v-for="line in command.lines" :key="line" class="diagnostics-command">
            <code>{{ line }}</code>
            <button v-if="command.copy" class="ui-icon-button" type="button" data-size="xs" data-variant="ghost" :aria-label="s(`Copy ${line}`, `复制 ${line}`)" v-tooltip="s('Copy', '复制')" @click="copy(line)"><Copy aria-hidden="true" /></button>
          </div>
        </div>
      </section>
    </div>

    <h3 class="settings-section-title">
      <button class="settings-fold" type="button" :aria-expanded="methodsOpen" aria-controls="diagnostics-methods" @click="methodsOpen = !methodsOpen">
        <ChevronRight class="settings-fold-icon" aria-hidden="true" />{{ s('Advertised methods', '已声明的方法') }}
        <span class="ui-badge" data-size="sm">{{ connection.hello?.features.length ?? 0 }}</span>
      </button>
    </h3>
    <div v-if="methodsOpen" id="diagnostics-methods" class="settings-panel diagnostics-methods">
      <div class="diagnostics-namespaces" role="group" :aria-label="s('Filter by namespace', '按命名空间筛选')">
        <button type="button" class="ui-chip" :aria-pressed="namespace === 'all'" @click="namespace = 'all'">{{ s('All', '全部') }}<span class="diagnostics-chip-count">{{ connection.hello?.features.length ?? 0 }}</span></button>
        <button v-for="name in namespaces" :key="name" type="button" class="ui-chip" :aria-pressed="namespace === name" @click="namespace = name">{{ name }}<span class="diagnostics-chip-count">{{ namespaceCounts.get(name) }}</span></button>
      </div>
      <label class="ui-field-wrap">
        <Search aria-hidden="true" />
        <input v-model="search" class="ui-field" type="search" data-size="md" :placeholder="s('Filter methods', '筛选方法')" :aria-label="s('Filter methods', '筛选方法')">
      </label>
      <ul v-if="features.length" class="diagnostics-method-list">
        <li v-for="method in features" :key="method"><code><template v-for="(part, index) in method.split('.')" :key="index"><wbr v-if="index > 0">{{ index > 0 ? `.${part}` : part }}</template></code></li>
      </ul>
      <p v-else class="settings-empty" role="status">{{ s('No matching methods.', '没有匹配的方法。') }}</p>
    </div>
  </article>
</template>

<style scoped>
.diagnostics-head { display: flex; align-items: center; justify-content: space-between; gap: var(--space-3); margin: var(--space-6) 0 var(--space-2); }
.diagnostics-head > .settings-section-title { margin: 0; }
.diagnostics-head-actions { display: flex; flex: none; align-items: center; gap: var(--space-1); }
.diagnostics-facts { margin-block: 0; }
.diagnostics-facts > div { display: grid; min-width: 0; grid-template-columns: minmax(0, 1fr) minmax(0, 1.6fr); align-items: center; gap: var(--space-4); min-height: var(--space-11); padding: var(--space-2) var(--space-5); }
.diagnostics-facts > div + div { border-top: 1px solid var(--border); }
.diagnostics-facts dt { color: var(--muted-foreground); font-size: var(--text-md); }
.diagnostics-facts dd { display: flex; min-width: 0; align-items: center; gap: var(--space-1); margin: 0; font-size: var(--text-md); overflow-wrap: anywhere; }
.diagnostics-latency-value { font-variant-numeric: tabular-nums; }
.diagnostics-spark { display: inline-flex; height: 16px; align-items: flex-end; gap: 2px; margin-left: var(--space-1); }
.diagnostics-spark > i { display: block; width: 4px; border-radius: var(--radius-pill); background: var(--primary); }
.diagnostics-spark > i[data-tone="warning"] { background: var(--warning); }
.diagnostics-spark > i[data-tone="danger"] { background: var(--danger); }
.diagnostics-namespaces { display: flex; flex-wrap: wrap; gap: var(--space-1); }
.diagnostics-chip-count { color: var(--muted-foreground); font-variant-numeric: tabular-nums; }
.diagnostics-namespaces .ui-chip[aria-pressed="true"] .diagnostics-chip-count { color: inherit; }
.diagnostics-facts code, .diagnostics-command code { min-width: 0; font-size: var(--text-sm); overflow-wrap: anywhere; }
.diagnostics-commands { display: grid; min-width: 0; gap: var(--space-1); justify-self: end; }
.diagnostics-command { display: flex; min-width: 0; align-items: center; justify-content: flex-end; gap: var(--space-1); }
.diagnostics-command code { padding: 2px var(--space-2); border-radius: var(--control-xs-radius); background: var(--muted); }
.diagnostics-methods { display: grid; gap: var(--space-3); padding: var(--space-4) var(--space-5); animation: ui-reveal-in var(--duration-hover) var(--ease-out) both; }
.diagnostics-methods > .ui-field-wrap { max-width: 320px; }
.diagnostics-method-list { display: grid; grid-template-columns: repeat(auto-fill, minmax(230px, 1fr)); gap: var(--space-1) var(--space-3); margin: 0; padding: 0; list-style: none; font-size: var(--text-sm); }
.diagnostics-method-list code { overflow-wrap: anywhere; }
@container settings-content (max-width: 625px) {
  .diagnostics-commands { justify-self: start; }
  .diagnostics-command { justify-content: flex-start; }
}
@media (max-width: 719.98px) {
  .diagnostics-facts > div { padding-inline: var(--space-3); }
}
@media (prefers-reduced-motion: reduce) {
  .diagnostics-methods { animation: none; }
}
</style>
