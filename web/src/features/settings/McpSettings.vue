<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from "vue"
import { Check, Copy, Search, Server, X } from "lucide-vue-next"
import ConfirmDialog from "../../components/ConfirmDialog.vue"
import { useDialogImeGuard } from "../../components/dialog-ime"
import UiSelect, { type UiSelectOption } from "../../components/UiSelect.vue"
import { copyText } from "../../clipboard"
import { useSettingsText } from "../../i18n/settings-general"
import { readMcp, readMcpAuthStart, readMcpEditableEntry, readMcpInspection, readMcpTest, type McpConfigurationPatch, type McpEntry, type McpInspection, type McpInvalidEntry, type McpProbe, type McpServerInput, type McpTool, type McpView } from "../../rpc/general-settings"
import { configuration, patch, type Draft } from "./mcp-form"
import { readAck } from "../../rpc/read"
import { RpcError } from "../../rpc/client"
import { useConnectionStore } from "../../stores/connection"
import GeneralSettingsStatus from "./GeneralSettingsStatus.vue"
import { bindSettingsDirty, messageFrom, reloadSettingsOnReconnect } from "./context"

const s = useSettingsText()
const ime = useDialogImeGuard()
const connection = useConnectionStore()
const confirm = ref<InstanceType<typeof ConfirmDialog>>()
const catalog = ref<McpView>()
const cwd = ref("")
const loadedCwd = ref("")
const busy = ref(false)
const error = ref("")
const draft = ref<Draft>()
const baseline = ref("")
const editing = ref(false)
const editorRevision = ref("")
const authorization = ref<ReturnType<typeof readMcpAuthStart>>()
const authorizingId = ref("")
const authorizingSource = ref<McpEntry["source"]>("user")
const callback = ref("")
const clientSecret = ref("")
const detail = ref<{ server: McpEntry; inspection: McpInspection }>()
const testResult = ref<{ id: string; probe: McpProbe }>()
/** The latest test outcome per `source:id`, shown beside each server row. */
const probeCache = ref<Record<string, McpProbe>>({})
const toolFilter = ref("")
const editorForm = ref<HTMLFormElement>()
const envSection = ref<HTMLElement>()
const search = ref("")
const stateFilter = ref<"all" | "enabled" | "issues">("all")
type HealthFilter = "all" | "enabled" | "tested" | "auth" | "missingEnv"
const healthFilter = ref<HealthFilter>("all")
const copiedTool = ref<string>()
let copiedToolTimer: ReturnType<typeof setTimeout> | undefined
let mounted = true
let loadSeq = 0
const dirty = computed(() => draft.value !== undefined && JSON.stringify(draft.value) !== baseline.value)
const oauthEnabled = computed(() => draft.value !== undefined && (editing.value ? draft.value.oauthAction === "set" || (draft.value.oauthAction === "keep" && draft.value.oauth) : draft.value.oauth))
const staticCredentialWithheld = computed(() => draft.value !== undefined && draft.value.secretsInUserScope && draft.value.authConfigured)
const stateFilters = computed(() => {
  const servers = catalog.value?.servers ?? []
  const invalid = catalog.value?.invalid ?? []
  return [
    { value: "all" as const, label: s("All", "全部"), count: servers.length + invalid.length },
    { value: "enabled" as const, label: s("Enabled", "已启用"), count: servers.filter((server) => server.enabled).length },
    { value: "issues" as const, label: s("Issues / shadowed", "异常或被覆盖"), count: invalid.length + servers.filter((server) => server.unsetVariables.length > 0).length },
  ]
})
const healthPills = computed(() => {
  const servers = catalog.value?.servers ?? []
  return [
    { value: "all" as const, label: s("Total", "总数"), count: servers.length },
    { value: "enabled" as const, label: s("Enabled", "已启用"), count: servers.filter((server) => server.enabled).length },
    { value: "tested" as const, label: s("Tested OK", "测试通过"), count: servers.filter((server) => probeFor(server)?.status === "connected").length },
    { value: "auth" as const, label: s("Auth needed", "需登录"), count: servers.filter((server) => probeFor(server)?.status === "authRequired").length },
    { value: "missingEnv" as const, label: s("Missing env", "缺少变量"), count: servers.filter((server) => server.unsetVariables.length > 0).length },
  ]
})
function matchesHealth(server: McpEntry): boolean {
  switch (healthFilter.value) {
    case "enabled": return server.enabled
    case "tested": return probeFor(server)?.status === "connected"
    case "auth": return probeFor(server)?.status === "authRequired"
    case "missingEnv": return server.unsetVariables.length > 0
    default: return true
  }
}
function toggleHealthFilter(filter: HealthFilter): void {
  healthFilter.value = healthFilter.value === filter ? "all" : filter
}
const entries = computed(() => catalog.value?.servers.filter((server) =>
  server.id.toLocaleLowerCase().includes(search.value.toLocaleLowerCase())
  && matchesHealth(server)
  && (stateFilter.value === "all" || (stateFilter.value === "enabled" ? server.enabled : server.unsetVariables.length > 0))) ?? [])
const invalidEntries = computed(() => (stateFilter.value === "enabled" || healthFilter.value !== "all" ? [] : catalog.value?.invalid ?? [])
  .filter((entry) => entry.id.toLocaleLowerCase().includes(search.value.toLocaleLowerCase())))
const sourceOptions = computed<UiSelectOption[]>(() => [
  { value: "user", label: s("User", "用户") },
  ...(loadedCwd.value ? [{ value: "project", label: s("Project", "项目") }] : []),
])
const typeOptions: UiSelectOption[] = [
  { value: "stdio", label: "stdio" },
  { value: "http", label: "HTTP" },
  { value: "sse", label: "SSE" },
]
const argsActionOptions = computed<UiSelectOption[]>(() => [
  { value: "keep", label: s("Keep stored arguments", "保留已存参数") },
  { value: "replace", label: s("Replace all arguments", "替换全部参数") },
])
const oauthActionOptions = computed<UiSelectOption[]>(() => [
  { value: "keep", label: s("Preserve existing configuration", "保留现有配置") },
  { value: "set", label: s("Configure / edit OAuth", "配置 / 编辑 OAuth") },
  { value: "remove", label: s("Remove explicit configuration (automatic discovery remains)", "移除显式配置（仍可自动发现）") },
])
const metadataActionOptions = computed<UiSelectOption[]>(() => [
  { value: "keep", label: s("Keep", "保留") },
  { value: "set", label: s("Replace", "替换") },
  { value: "remove", label: s("Remove", "移除") },
])
const bearerActionOptions = computed<UiSelectOption[]>(() => [
  { value: "keep", label: s("Keep stored token", "保留已存储的令牌") },
  { value: "set", label: s("Replace token", "替换令牌"), disabled: oauthEnabled.value },
  { value: "remove", label: s("Remove token", "移除令牌") },
])
function secretActionOptions(secret: Draft["secrets"][number]): UiSelectOption[] {
  const options: UiSelectOption[] = []
  if (secret.stored) options.push({ value: "keep", label: s("Keep", "保留") })
  options.push({ value: "set", label: s("Set", "设置") })
  if (secret.stored) options.push({ value: "remove", label: s("Remove", "删除") })
  return options
}
bindSettingsDirty(computed(() => dirty.value || !!clientSecret.value || !!callback.value))
watch(oauthEnabled, (enabled) => {
  if (enabled && draft.value !== undefined && draft.value.bearerAction === "set") {
    draft.value.bearerAction = draft.value.authConfigured ? "remove" : "keep"
    draft.value.token = ""
  }
})
watch(draft, () => { testResult.value = undefined }, { deep: true })
watch(() => detail.value === undefined ? "" : `${detail.value.server.source}:${detail.value.server.id}`, () => { toolFilter.value = "" })

function probeFor(server: McpEntry): McpProbe | undefined {
  return probeCache.value[`${loadedCwd.value}\0${server.source}:${server.id}`]
}
function probeKey(server: McpEntry): string {
  return `${loadedCwd.value}\0${server.source}:${server.id}`
}
function forgetProbe(source: McpEntry["source"], id: string): void {
  const key = `${loadedCwd.value}\0${source}:${id}`
  if (probeCache.value[key] === undefined) return
  const next = { ...probeCache.value }
  delete next[key]
  probeCache.value = next
}
async function copyToolName(name: string): Promise<void> {
  try {
    await copyText(name)
  } catch {
    return
  }
  if (!mounted) return
  copiedTool.value = name
  clearTimeout(copiedToolTimer)
  copiedToolTimer = setTimeout(() => {
    if (mounted && copiedTool.value === name) copiedTool.value = undefined
  }, 1500)
}
function probeSummary(probe: McpProbe): string {
  if (probe.status === "connected") {
    const tools = probe.tools === undefined ? "" : s(` · ${probe.tools.length} tools`, ` · ${probe.tools.length} 个工具`)
    return s(`Connected · ${probe.latencyMs}ms${tools}`, `已连接 · ${probe.latencyMs}ms${tools}`)
  }
  if (probe.status === "authRequired") return s("Needs sign-in", "需要登录")
  return s("Failed", "失败")
}
function probeTone(probe: McpProbe): "success" | "warning" | "danger" {
  return probe.status === "connected" ? "success" : probe.status === "authRequired" ? "warning" : "danger"
}
function probeTitle(probe: McpProbe): string | undefined {
  if (probe.status === "connected") return undefined
  if (probe.status === "authRequired") return probe.expired ? s("The stored credential was rejected. Sign in again.", "已存储的凭据被拒绝，请重新登录。") : s("This server requires sign-in.", "此服务器需要登录。")
  return [reasonText(probe.reason), probe.message].filter(Boolean).join(" · ") || undefined
}
const detailToolCount = computed(() => detail.value?.inspection.connections.reduce((count, connection) => count + (connection.tools?.length ?? 0), 0) ?? 0)
function filteredTools(tools: McpTool[] | undefined): McpTool[] {
  if (tools === undefined) return []
  const needle = toolFilter.value.trim().toLocaleLowerCase()
  if (needle === "") return tools
  return tools.filter((tool) => `${tool.name} ${tool.description ?? ""}`.toLocaleLowerCase().includes(needle))
}

async function ask(text: string, confirmLabel: string, detail?: string): Promise<boolean> {
  return await confirm.value?.open(text, { confirmLabel, ...(detail ? { detail } : {}) }) === true
}
function discard(): Promise<boolean> {
  return ask(s('Discard unsaved MCP configuration?', '放弃未保存的 MCP 配置？'), s('Discard', '放弃'))
}
function turnOn(): Promise<boolean> {
  return ask(s('Turn on this server?', '启用这个服务器？'), s('Turn on', '启用'), s('Its configured command or network connection will be allowed to run.', '将允许运行它配置的命令或网络连接。'))
}
function removal(): Promise<boolean> {
  return ask(s('Remove this server configuration?', '移除这个服务器配置？'), s('Remove', '移除'))
}
function reasonText(reason: string | undefined): string {
  switch (reason) {
    case "timeout": return s('The server did not answer before the deadline.', '服务器在时限内未响应。')
    case "response": return s('The server answered something Lacus cannot use.', '服务器的返回无法被 Lacus 使用。')
    case "cleanup": return s('The temporary connection did not close cleanly.', '临时连接未能正常关闭。')
    default: return s('The connection or a request failed.', '连接或请求失败。')
  }
}
function scope(): Record<string, unknown> { return loadedCwd.value ? { cwd: loadedCwd.value } : {} }
function target(server: McpEntry): Record<string, unknown> { return { ...scope(), id: server.id, source: server.source } }
function revision(source: "user" | "project"): string {
  const value = source === "user" ? catalog.value?.userRevision : catalog.value?.projectRevision
  if (value === undefined) throw new Error(s('Load the project catalog before editing it.', '编辑前请先加载项目的服务器列表。'))
  return value
}
async function read(): Promise<void> {
  if (!mounted) return
  const next = await connection.client.call("mcp.catalog", scope(), readMcp)
  if (!mounted) return
  catalog.value = next
}
async function refreshDetail(): Promise<void> {
  if (!mounted || !detail.value) return
  const server = catalog.value?.servers.find((entry) => entry.id === detail.value?.server.id && entry.source === detail.value.server.source)
  if (!server) { detail.value = undefined; clientSecret.value = ""; return }
  const inspection = await connection.client.call("mcp.inspect", target(server), readMcpInspection)
  if (!mounted) return
  detail.value = { server, inspection }
}
async function discardClientSecret(): Promise<boolean> {
  if (!clientSecret.value) return true
  return ask(s('Discard the entered OAuth client secret?', '放弃已输入的 OAuth 客户端密钥？'), s('Discard', '放弃'))
}
async function closeDetail(): Promise<void> {
  if (busy.value || !mounted) return
  if (!await discardClientSecret()) return
  if (busy.value || !mounted) return
  clientSecret.value = ""
  detail.value = undefined
}
async function inspect(server: McpEntry): Promise<void> {
  if (busy.value || !mounted) return
  if (!await discardClientSecret()) return
  if (busy.value || !mounted) return
  busy.value = true
  error.value = ""
  try {
    const inspection = await connection.client.call("mcp.inspect", target(server), readMcpInspection)
    if (!mounted) return
    detail.value = { server, inspection }
    clientSecret.value = ""
  } catch (cause) { if (mounted) error.value = messageFrom(cause) }
  finally { if (!mounted) return; busy.value = false }
}
async function load(): Promise<void> {
  if (busy.value || !mounted) return
  const seq = ++loadSeq
  if (dirty.value) {
    if (!await discard()) return
  } else if (!await discardClientSecret()) {
    return
  }
  if (busy.value || !mounted || seq !== loadSeq) return
  const cancelAuthAttempt = authorization.value !== undefined
  if (cancelAuthAttempt) {
    const confirmed = await ask(
      s('Cancel the current sign-in?', '取消当前的登录？'),
      s('Cancel sign-in', '取消登录'),
      s('Reloading the catalog cancels the unfinished OAuth sign-in.', '重新加载目录会取消尚未完成的 OAuth 登录。'),
    )
    if (!confirmed) return
  }
  if (busy.value || !mounted || seq !== loadSeq) return
  busy.value = true
  error.value = ""
  try {
    const attemptId = cancelAuthAttempt ? authorization.value?.attemptId : undefined
    if (attemptId !== undefined) {
      await connection.client.call("mcp.auth.cancel", { attemptId }, readAck).catch(() => undefined)
      if (!mounted || seq !== loadSeq) return
      if (authorization.value?.attemptId === attemptId) {
        callback.value = ""
        authorization.value = undefined
        authorizingId.value = ""
        authorizingSource.value = "user"
      }
    }
    if (!connection.supports("mcp.catalog")) throw new Error(s('MCP management is not available on this server.', '此服务器不支持 MCP 管理。'))
    const path = cwd.value.trim()
    const next = await connection.client.call("mcp.catalog", path ? { cwd: path } : {}, readMcp)
    if (!mounted || seq !== loadSeq) return
    if (loadedCwd.value !== path) probeCache.value = {}
    loadedCwd.value = path
    catalog.value = next
    draft.value = undefined
    detail.value = undefined
    clientSecret.value = ""
    testResult.value = undefined
  } catch (cause) { if (mounted && seq === loadSeq) error.value = messageFrom(cause) }
  finally { if (!mounted) return; busy.value = false }
}
async function create(): Promise<void> {
  if (!mounted || busy.value) return
  if (dirty.value && !await discard()) return
  if (busy.value || !mounted) return
  try {
    editorRevision.value = revision("user")
  } catch (cause) {
    error.value = messageFrom(cause)
    return
  }
  draft.value = { id: "", source: "user", type: "stdio", command: "", args: [], argsAction: "replace", storedArgsCount: 0, cwd: "", url: "", secrets: [], enabled: false, oauth: false, clientId: "", token: "", bearerAction: "keep", authConfigured: false, oauthAction: "keep", callbackPort: "", scopes: "", metadataUrl: "", metadataConfigured: false, metadataAction: "keep", secretsInUserScope: false, timeout: "" }
  baseline.value = JSON.stringify(draft.value)
  editing.value = false
}
async function edit(server: McpEntry): Promise<void> {
  if (server.source === "plugin" || busy.value || !mounted) return
  if (dirty.value && !await discard()) return
  if (busy.value || !mounted) return
  busy.value = true
  error.value = ""
  let focusEnv = false
  try {
    const entry = await connection.client.call("mcp.configuration", target(server), readMcpEditableEntry)
    if (!mounted) return
    if (entry.revision === undefined) throw new Error(s('This entry has no source revision and cannot be edited.', '此条目没有源修订号，无法编辑。'))
    const config = entry.configuration
    draft.value = {
      id: server.id, source: server.source, type: config.type,
      command: config.type === "stdio" ? config.command : "", args: [], argsAction: "keep", storedArgsCount: config.type === "stdio" ? config.argsCount : 0, cwd: config.type === "stdio" ? config.cwd ?? "" : "",
      url: "", ...(config.type !== "stdio" ? { endpoint: config.endpoint } : {}),
      secrets: (config.type === "stdio" ? config.envNames : config.headerNames).map((name) => ({ name, action: "keep", value: "", stored: true })),
      enabled: entry.enabled, oauth: config.type !== "stdio" && config.oauthConfigured,
      authConfigured: config.type !== "stdio" && config.authConfigured,
      clientId: config.type !== "stdio" ? config.oauth?.clientId ?? "" : "",
      callbackPort: config.type !== "stdio" ? String(config.oauth?.callbackPort ?? "") : "",
      scopes: config.type !== "stdio" ? config.oauth?.scopes ?? "" : "",
      metadataConfigured: config.type !== "stdio" && (config.oauth?.metadataConfigured ?? false),
      metadataUrl: "", metadataAction: "keep", token: "", bearerAction: "keep", oauthAction: "keep",
      timeout: config.timeout === undefined ? "" : String(config.timeout),
      secretsInUserScope: entry.secretsInUserScope,
    }
    editing.value = true
    editorRevision.value = entry.revision
    baseline.value = JSON.stringify(draft.value)
    focusEnv = server.unsetVariables.length > 0
  } catch (cause) { if (mounted) error.value = messageFrom(cause) }
  finally {
    if (!mounted) return
    busy.value = false
    if (focusEnv) {
      void nextTick(() => {
        if (!mounted) return
        envSection.value?.scrollIntoView?.({ block: "nearest", behavior: "smooth" })
        envSection.value?.querySelector?.<HTMLInputElement>("input")?.focus?.()
      })
    }
  }
}
async function closeEditor(): Promise<void> {
  if (dirty.value && !await discard()) return
  if (busy.value || !mounted) return
  draft.value = undefined
}
function validDraft(form: Draft): boolean {
  const names = form.secrets.map((secret) => secret.name.trim())
  if (names.some((name) => !name) || new Set(names).size !== names.length) {
    error.value = s('Secret field names must be nonempty and unique.', '机密字段名称不能为空且必须唯一。')
    return false
  }
  // A reference is expanded by the daemon, which validates the expanded
  // endpoint; only a literal endpoint is checked here.
  const url = form.url.trim()
  if (form.type !== "stdio" && !form.secretsInUserScope && url && !url.includes("${")) {
    try { new URL(url) } catch {
      error.value = s('The endpoint must be an absolute URL, or contain a variable reference the daemon expands.', '端点必须是绝对 URL，或包含由守护进程展开的变量引用。')
      return false
    }
  }
  return editorForm.value?.reportValidity() ?? false
}
async function save(): Promise<void> {
  const form = draft.value
  if (!mounted || !form || busy.value || !dirty.value) return
  error.value = ""
  if (!validDraft(form)) return
  const id = form.id.trim()
  if (!editing.value && catalog.value?.servers.some((server) => server.id === id)) { error.value = s('This ID already exists in the effective catalog. Edit the existing entry instead.', '此 ID 已存在于有效目录中。请编辑现有条目。'); return }
  if (!editing.value && form.source === "user" && form.enabled && !await turnOn()) return
  if (busy.value || !mounted) return
  busy.value = true
  try {
    if (editing.value) {
      await connection.client.call("mcp.update", { ...scope(), id, source: form.source, expectedVersion: editorRevision.value, patch: patch(form) }, readAck)
    } else {
      await connection.client.call("mcp.save", { ...scope(), id, source: form.source, expectedVersion: revision(form.source), configuration: configuration(form) }, readAck)
    }
    if (!mounted) return
    forgetProbe(form.source, id)
    draft.value = undefined
    await read()
    if (!mounted) return
    await refreshDetail()
  } catch (cause) { if (mounted) error.value = messageFrom(cause) }
  finally { if (!mounted) return; busy.value = false }
}
async function testServer(server?: McpEntry): Promise<void> {
  if (busy.value || !mounted) return
  error.value = ""
  let params: ReturnType<typeof target> | { id: string; source: "user" | "project"; cwd?: string; patch?: McpConfigurationPatch; configuration?: McpServerInput }
  let id: string
  let source: "user" | "project" | "plugin"
  if (server) {
    params = target(server)
    id = server.id
    source = server.source
  } else {
    const form = draft.value
    if (!form || !validDraft(form)) return
    id = form.id.trim()
    source = form.source
    params = { ...scope(), id, source, ...(editing.value ? { patch: patch(form) } : { configuration: configuration(form) }) }
  }
  if (!await ask(s('Test this server?', '测试这个服务器？'), s('Test', '测试'), s('This opens a temporary connection and lists its tools: it runs the configured command or contacts the endpoint. Nothing is saved, and the connection closes after the test.', '会打开临时连接并列出工具：执行配置的命令或连接端点。测试不保存设置，结束后关闭连接。'))) return
  if (busy.value || !mounted) return
  busy.value = true
  testResult.value = undefined
  try {
    const probe = await connection.client.call("mcp.test", params, readMcpTest)
    if (!mounted) return
    testResult.value = { id, probe }
    if (server !== undefined) probeCache.value = { ...probeCache.value, [probeKey(server)]: probe }
    await read()
    if (!mounted) return
    await refreshDetail()
  } catch (cause) { if (mounted) error.value = messageFrom(cause) }
  finally { if (!mounted) return; busy.value = false }
}
async function action(method: string, server: McpEntry): Promise<void> {
  if (busy.value || !mounted) return
  if (method === "mcp.remove" && !await removal()) return
  if (method === "mcp.set_enabled" && !server.enabled && !await turnOn()) return
  if (busy.value || !mounted) return
  busy.value = true
  error.value = ""
  try {
    const params = target(server)
    if (method === "mcp.set_enabled" || method === "mcp.remove") {
      if (server.source === "plugin") return
      params.expectedVersion = revision(server.source)
      if (method === "mcp.set_enabled") params.enabled = !server.enabled
    }
    if (method === "mcp.auth.start") {
      if (detail.value?.server.id === server.id && detail.value.server.source === server.source && clientSecret.value) params.clientSecret = clientSecret.value
      const attempt = await connection.client.call(method, params, readMcpAuthStart)
      if (!mounted) {
        await connection.client.call("mcp.auth.cancel", { attemptId: attempt.attemptId }, readAck)
        return
      }
      authorization.value = attempt
      authorizingId.value = server.id
      authorizingSource.value = server.source
    }
    else await connection.client.call(method, params, readAck)
    if (!mounted) return
    if (method === "mcp.remove" || method === "mcp.auth.logout") forgetProbe(server.source, server.id)
    await read()
    if (!mounted) return
    await refreshDetail()
  } catch (cause) { if (mounted) error.value = messageFrom(cause) }
  finally { if (!mounted) return; if (method === "mcp.auth.start") clientSecret.value = ""; busy.value = false }
}
async function removeInvalid(entry: McpInvalidEntry): Promise<void> {
  if (busy.value || !mounted || !!draft.value || entry.source === "plugin") return
  if (!await removal()) return
  if (busy.value || !mounted) return
  busy.value = true
  error.value = ""
  try {
    await connection.client.call("mcp.remove", { ...scope(), id: entry.id, source: entry.source, expectedVersion: revision(entry.source) }, readAck)
    if (!mounted) return
    forgetProbe(entry.source, entry.id)
    await read()
  } catch (cause) { if (mounted) error.value = messageFrom(cause) }
  finally { if (!mounted) return; busy.value = false }
}
async function move(server: McpEntry): Promise<void> {
  if (busy.value || !mounted || server.source === "plugin" || !connection.supports("mcp.move")) return
  const from = server.source === "user" ? "user" as const : "project" as const
  const to = from === "user" ? "project" as const : "user" as const
  if (to === "project" && !loadedCwd.value) { error.value = s('Load a project folder before moving a server into it.', '移入项目前请先加载项目文件夹。'); return }
  if (dirty.value) {
    if (!await discard()) return
  } else if (!await discardClientSecret()) {
    return
  }
  if (busy.value || !mounted) return
  const moved = to === "project"
    ? await ask(s('Move this server to the project?', '把这个服务器移入项目？'), s('Move', '移动'), s('Withheld values stay in your local Lacus configuration, the workspace file gets only the public configuration, and the entry starts disabled.', '隐藏值保留在本地 Lacus 配置中，工作区文件只写入公开配置，且条目默认禁用。'))
    : await ask(s('Move this server to user scope?', '把这个服务器移到用户范围？'), s('Move', '移动'), s('It keeps its current enabled state, and its withheld values move to your local configuration.', '它保留当前的启用状态，隐藏值会移到本地配置。'))
  if (!moved) return
  if (busy.value || !mounted) return
  const user = catalog.value?.userRevision
  const project = catalog.value?.projectRevision
  const expectedFromVersion = from === "user" ? user : project
  const expectedToVersion = to === "user" ? user : project
  if (expectedFromVersion === undefined || expectedToVersion === undefined) { error.value = s('Load the catalog before moving this server.', '移动此服务器前请先加载目录。'); return }
  busy.value = true
  error.value = ""
  try {
    await connection.client.call("mcp.move", { ...scope(), id: server.id, from, to, expectedFromVersion, expectedToVersion }, readAck)
    if (!mounted) return
    forgetProbe(server.source, server.id)
    forgetProbe(to, server.id)
    draft.value = undefined
    detail.value = undefined
    clientSecret.value = ""
    await read()
    if (!mounted) return
    await refreshDetail()
  } catch (cause) { if (mounted) error.value = messageFrom(cause) }
  finally { if (!mounted) return; busy.value = false }
}
function moveToUser(id: string): void {
  const server = catalog.value?.servers.find((entry) => entry.id === id.trim() && entry.source === "project")
  if (server) void move(server)
}
async function finishAuth(cancel = false): Promise<void> {
  if (!mounted || !authorization.value || (!cancel && !callback.value) || busy.value) return
  const attemptId = authorization.value.attemptId
  const submittedCallback = callback.value
  busy.value = true
  error.value = ""
  try {
    await connection.client.call(cancel ? "mcp.auth.cancel" : "mcp.auth.complete", { attemptId, ...(!cancel ? { callbackUrl: submittedCallback } : {}) }, readAck)
    if (!mounted) return
    if (!cancel) forgetProbe(authorizingSource.value, authorizingId.value)
    callback.value = ""
    authorization.value = undefined
    authorizingId.value = ""
    authorizingSource.value = "user"
    await read()
    if (!mounted) return
    await refreshDetail()
  } catch (cause) {
    if (!mounted) return
    const closed = cause instanceof RpcError && cause.appError === "mcp_auth_attempt_closed"
    if (closed) {
      forgetProbe(authorizingSource.value, authorizingId.value)
      callback.value = ""
      authorization.value = undefined
      authorizingId.value = ""
      authorizingSource.value = "user"
    }
    if (!(cancel && closed)) error.value = messageFrom(cause)
    if (closed) {
      await read().catch(() => undefined)
      if (mounted) await refreshDetail().catch(() => undefined)
    }
  } finally { if (mounted) busy.value = false }
}
reloadSettingsOnReconnect(connection, load, computed(() => draft.value !== undefined || !!clientSecret.value || !!callback.value || !!authorization.value))
onMounted(load)
onBeforeUnmount(() => {
  mounted = false
  ++loadSeq
  clearTimeout(copiedToolTimer)
  copiedToolTimer = undefined
  copiedTool.value = undefined
  callback.value = ""
  clientSecret.value = ""
  if (authorization.value) void connection.client.call("mcp.auth.cancel", { attemptId: authorization.value.attemptId }, readAck).catch(() => undefined)
})
</script>

<template>
  <article class="settings-page">
    <ConfirmDialog ref="confirm" />
    <header>
      <h2 data-route-heading tabindex="-1">MCP</h2>
      <p>{{ s('Manage local commands and remote MCP servers. Project servers stay disabled until you enable them locally.', '管理本地命令和远程 MCP 服务器。项目服务器须在本地明确启用。') }}</p>
    </header>
    <form class="settings-panel settings-scope" @submit.prevent="load" @keydown="ime.onFormKeydown" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" @focusout="ime.composing.value = false">
      <label>
        <span>{{ s('Project folder (optional)', '项目文件夹（可选）') }}</span>
        <input v-model="cwd" class="ui-field" data-size="md" :disabled="busy" placeholder="/path/to/project" :aria-describedby="catalog ? 'mcp-loaded-scope' : undefined">
      </label>
      <button class="ui-button" type="submit" data-size="md" data-variant="secondary" :disabled="busy">{{ s('Load / refresh', '加载 / 刷新') }}</button>
      <p v-if="catalog" id="mcp-loaded-scope" class="ui-field-hint">
        {{ loadedCwd ? s('Project scope', '项目范围') : s('User scope', '用户范围') }}<span v-if="loadedCwd"> · {{ loadedCwd }}</span>
      </p>
    </form>
    <GeneralSettingsStatus :busy="busy" :error="error" @reload="load" />
    <div v-if="catalog" class="mcp-health-bar" role="group" :aria-label="s('MCP health summary', 'MCP 健康概览')">
      <button
        v-for="pill in healthPills"
        :key="pill.value"
        type="button"
        class="ui-badge mcp-health-pill"
        data-size="sm"
        :data-tone="healthFilter === pill.value ? 'primary' : undefined"
        :aria-pressed="healthFilter === pill.value"
        @click="toggleHealthFilter(pill.value)"
      ><span>{{ pill.label }}</span><strong>{{ pill.count }}</strong></button>
    </div>
    <div class="settings-list-toolbar">
      <label class="ui-field-wrap">
        <Search aria-hidden="true" />
        <input v-model="search" class="ui-field" type="search" data-size="md" :placeholder="s('Search servers', '搜索服务器')" :aria-label="s('Search servers', '搜索服务器')">
      </label>
      <div class="ui-segmented settings-state-filter" role="group" :aria-label="s('Filter by state', '按状态筛选')">
        <button v-for="filter in stateFilters" :key="filter.value" type="button" :aria-pressed="stateFilter === filter.value" @click="stateFilter = filter.value">
          {{ filter.label }}<span class="ui-badge" data-size="sm">{{ filter.count }}</span>
        </button>
      </div>
      <button class="ui-button" data-size="md" data-variant="primary" type="button" :disabled="busy || !catalog || !connection.supports('mcp.save')" @click="create">{{ s('Add server', '添加服务器') }}</button>
    </div>
    <p v-for="issue in catalog?.errors" :key="issue" class="ui-banner settings-banner" data-tone="warning">{{ issue }}</p>
    <section v-if="invalidEntries.length" class="settings-card">
      <h3>{{ s('Entries that did not decode', '无法解码的条目') }}</h3>
      <p>{{ s('These entries stay in their file as written. They cannot run, and they can only be removed or replaced.', '这些条目按原样保留在文件中。它们无法运行，只能被移除或替换。') }}</p>
      <div v-for="entry in invalidEntries" :key="`${entry.source}:${entry.id}`" class="runtime-detail">
        <h4>{{ entry.id }} · {{ entry.source }}</h4>
        <p>{{ entry.error }}</p>
        <div class="settings-actions"><button class="ui-button" data-size="md" data-variant="danger-ghost" :disabled="busy || !!draft || entry.source === 'plugin' || !connection.supports('mcp.remove')" @click="removeInvalid(entry)">{{ s('Remove', '移除') }}</button></div>
      </div>
    </section>
    <section v-if="detail" class="settings-card settings-form" aria-live="polite">
      <div class="settings-list-toolbar mcp-detail-toolbar">
        <div class="mcp-detail-heading">
          <h3>{{ s('Server details', '服务器详情') }}: {{ detail.server.id }}</h3>
          <p>{{ detail.server.source }} · {{ detail.server.transport }} · {{ detail.inspection.enabled ? s('Enabled', '已启用') : s('Disabled', '已禁用') }}</p>
        </div>
        <div class="mcp-detail-actions">
          <button class="ui-button" data-size="md" data-variant="secondary" :disabled="busy" @click="inspect(detail.server)">{{ s('Refresh details', '刷新详情') }}</button>
          <button class="ui-button" data-size="md" data-variant="secondary" :disabled="busy || !connection.supports('mcp.test') || (detail.server.source !== 'user' && !detail.server.enabled)" @click="testServer(detail.server)">{{ s('Test connection', '测试连接') }}</button>
          <button v-if="detail.server.transport !== 'stdio'" class="ui-button" data-size="md" data-variant="secondary" :disabled="busy || !!authorization || !detail.server.enabled || !connection.supports('mcp.auth.start')" @click="action('mcp.auth.start', detail.server)">{{ s('Sign in', '登录') }}</button>
          <button type="button" class="ui-icon-button" data-variant="close" data-size="sm" :disabled="busy" :aria-label="s('Close', '关闭')" @click="void closeDetail()"><X aria-hidden="true" /></button>
        </div>
      </div>
      <template v-if="detail.inspection.configuration.type === 'stdio'"><p>{{ s('Executable', '可执行程序') }}: <code>{{ detail.inspection.configuration.command }}</code></p><p>{{ s('Stored arguments (hidden)', '已存参数（隐藏）') }}: {{ detail.inspection.configuration.argsCount }}</p><p>{{ s('Working directory', '工作目录') }}: {{ detail.inspection.configuration.cwd || s('Daemon directory', '守护进程目录') }}</p><p>{{ s('Environment names', '环境变量名') }}: {{ detail.inspection.configuration.envNames.join(', ') || '—' }}</p><p>{{ s('Variables', '变量') }}: {{ detail.inspection.configuration.referencedVariables.join(', ') || '—' }}</p><p>{{ s('Unset variables', '未设置变量') }}: {{ detail.inspection.configuration.unsetVariables.join(', ') || '—' }}</p></template>
      <template v-else><p>{{ s('Endpoint (origin only)', '端点（仅来源）') }}: <code>{{ detail.inspection.configuration.endpoint }}</code></p><p>{{ s('Header names', '请求头名称') }}: {{ detail.inspection.configuration.headerNames.join(', ') || '—' }}</p><p>{{ s('Stored bearer token', '已存储的 Bearer 令牌') }}: {{ detail.inspection.configuration.authConfigured ? s('Configured', '已配置') : s('None', '无') }}</p><p v-if="detail.inspection.configuration.oauth?.clientId">OAuth client ID: {{ detail.inspection.configuration.oauth.clientId }}</p><p>{{ s('Variables', '变量') }}: {{ detail.inspection.configuration.referencedVariables.join(', ') || '—' }}</p><p>{{ s('Unset variables', '未设置变量') }}: {{ detail.inspection.configuration.unsetVariables.join(', ') || '—' }}</p></template>
      <p v-if="detail.inspection.configuration.timeout !== undefined">{{ s('Tool call timeout', '工具调用超时') }}: {{ detail.inspection.configuration.timeout }} ms</p>
      <p>{{ s('Connection snapshots do not open a connection. Tool lists are the last successful discovery for each live connection generation.', '查看快照不会打开连接。工具列表来自每个活动连接代次最近一次成功的发现。') }}</p>
      <label v-if="detailToolCount >= 8" class="ui-field-wrap mcp-tool-filter">
        <Search aria-hidden="true" />
        <input v-model="toolFilter" class="ui-field" data-size="md" type="search" :placeholder="s('Filter tools', '筛选工具')" :aria-label="s('Filter tools', '筛选工具')">
      </label>
      <p v-if="!detail.inspection.connections.length" role="status">{{ s('No live session connections. Use Test connection to discover tools without creating a session.', '没有活动会话连接。可通过“测试连接”发现工具，无需创建会话。') }}</p>
      <section v-for="(runtime, index) in detail.inspection.connections" :key="index" class="runtime-detail">
        <h4>{{ s('Connection', '连接') }} {{ index + 1 }} · {{ runtime.state }}<template v-if="runtime.expired"> · {{ s('Credential expired', '凭据已过期') }}</template></h4>
        <template v-if="runtime.tools !== undefined">
          <template v-if="runtime.tools.length > 0">
            <div class="mcp-tool-cards-head">
              <span>{{ s('Tools', '工具') }}</span>
              <span class="ui-badge mcp-tool-count" data-size="sm" data-mono>{{ filteredTools(runtime.tools).length }} / {{ runtime.tools.length }}</span>
            </div>
            <div v-if="filteredTools(runtime.tools).length > 0" class="mcp-tool-cards">
              <article v-for="tool in filteredTools(runtime.tools)" :key="tool.name" class="mcp-tool-card">
                <header class="mcp-tool-card-head">
                  <code class="mcp-tool-name">{{ tool.name }}</code>
                  <button type="button" class="ui-button mcp-tool-copy" data-variant="ghost" data-size="xs" :aria-label="s(`Copy tool name ${tool.name}`, `复制工具名称 ${tool.name}`)" @click="copyToolName(tool.name)">
                    <Check v-if="copiedTool === tool.name" aria-hidden="true" /><Copy v-else aria-hidden="true" />{{ s(copiedTool === tool.name ? "Copied" : "Copy name", copiedTool === tool.name ? "已复制" : "复制名称") }}
                  </button>
                </header>
                <p v-if="tool.description" class="mcp-tool-desc">{{ tool.description }}</p>
              </article>
            </div>
            <p v-if="filteredTools(runtime.tools).length === 0">{{ s('No matching tools.', '没有匹配的工具。') }}</p>
          </template>
          <p v-else>{{ s('The server exposes no tools.', '服务器没有提供工具。') }}</p>
        </template>
        <p v-else>{{ s('Tools have not been discovered.', '尚未发现工具。') }}</p>
      </section>
      <label v-if="detail.inspection.configuration.type !== 'stdio' && detail.inspection.configuration.oauth?.clientId"><span>{{ s('OAuth client secret (optional, sent once on Sign in)', 'OAuth 客户端密钥（可选，仅在登录时发送一次）') }}</span><input v-model="clientSecret" class="ui-field" data-size="md" type="password" autocomplete="new-password" :disabled="busy" /></label>
    </section>
    <form v-if="draft" ref="editorForm" class="settings-card settings-form" autocomplete="off" @submit.prevent="save" @keydown="ime.onFormKeydown" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" @focusout="ime.composing.value = false"><h3>{{ editing ? s('Edit server', '编辑服务器') : s('New server', '新服务器') }}</h3><p v-if="editing && draft.secretsInUserScope" class="ui-banner settings-banner" data-tone="warning">{{ s('Withheld arguments, environment, headers, URL parts and OAuth metadata are stored in your user-scope configuration. They cannot be edited here; non-secret fields still save through the owner.', '隐藏的参数、环境变量、请求头、URL 部分和 OAuth 元数据存储在用户范围配置中。此处无法编辑；非机密字段仍可通过所有者保存。') }} <button class="ui-button" data-size="sm" data-variant="secondary" type="button" :disabled="busy || !connection.supports('mcp.move')" @click="moveToUser(draft.id)">{{ s('Move to user to edit', '移到用户范围编辑') }}</button></p><fieldset :disabled="busy"><label><span>{{ s('Server ID', '服务器 ID') }}</span><input v-model="draft.id" class="ui-field" data-size="md" :disabled="editing" required /></label><label><span>{{ s('Source', '来源') }}</span><UiSelect :model-value="draft.source" :options="sourceOptions" size="md" :aria-label="s('Source', '来源')" :disabled="editing" @update:model-value="draft.source = $event as Draft['source']" /></label><p v-if="editing">{{ s('The source and transport are fixed. Changes write only this source. Use Move to change the source; a move into a project keeps withheld values in your user-scope configuration.', '来源和传输方式固定。更改只写入此来源。使用“移动”更改来源；移入项目时隐藏值保留在用户范围配置中。') }}</p><label><span>{{ s('Transport', '传输方式') }}</span><UiSelect :model-value="draft.type" :options="typeOptions" size="md" :aria-label="s('Transport', '传输方式')" :disabled="editing" @update:model-value="draft.type = $event as Draft['type']" /></label>
      <label><span>{{ s('Tool call timeout (optional, milliseconds)', '工具调用超时（可选，毫秒）') }}</span><input v-model="draft.timeout" class="ui-field" data-size="md" type="number" min="1000" max="86400000" step="1" placeholder="600000" /></label>
      <template v-if="draft.type === 'stdio'">
        <label><span>{{ s('Executable', '可执行程序') }}</span><input v-model="draft.command" class="ui-field" data-size="md" required /></label>
        <label><span>{{ s('Working directory (optional)', '工作目录（可选）') }}</span><input v-model="draft.cwd" class="ui-field" data-size="md" /></label>
        <label v-if="editing && !draft.secretsInUserScope"><span>{{ s('Stored arguments (hidden)', '已存参数（隐藏）') }}: {{ draft.storedArgsCount }}</span><UiSelect :model-value="draft.argsAction" :options="argsActionOptions" size="md" :aria-label="s('Stored arguments (hidden)', '已存参数（隐藏）')" @update:model-value="draft.argsAction = $event as Draft['argsAction']" /></label>
        <div v-if="!draft.secretsInUserScope && (!editing || draft.argsAction === 'replace')"><strong>{{ s('Arguments (one per field)', '参数（每个字段一个）') }}</strong><div v-for="(_, index) in draft.args" :key="index" class="argument-row"><input v-model="draft.args[index]" class="ui-field" data-size="md" type="password" autocomplete="new-password" :aria-label="s('Argument', '参数')" /><button class="ui-button" data-size="md" data-variant="secondary" type="button" @click="draft.args.splice(index, 1)">{{ s('Remove', '移除') }}</button></div><button class="ui-button" data-size="sm" data-variant="secondary" type="button" @click="draft.args.push('')">{{ s('Add argument', '添加参数') }}</button></div>
      </template>
      <template v-else>
        <p v-if="editing">{{ s('Current endpoint', '当前端点') }}: {{ draft.endpoint }} — {{ s('Path and credentials are hidden.', '路径和凭据已隐藏。') }}</p>
        <label v-if="!draft.secretsInUserScope"><span>{{ editing ? s('Replace URL (blank preserves the stored URL)', '替换 URL（留空保留已存储的 URL）') : 'URL' }}</span><input v-model="draft.url" class="ui-field" data-size="md" type="text" inputmode="url" :required="!editing" autocomplete="off" /></label>
        <template v-if="!editing"><label class="ui-choice"><input v-model="draft.oauth" class="ui-check" type="checkbox" :disabled="!!draft.token" /><span>{{ s('Configure OAuth', '配置 OAuth') }}</span></label><label v-if="!draft.oauth"><span>{{ s('Bearer token (optional, write-only)', 'Bearer 令牌（可选，只写）') }}</span><input v-model="draft.token" class="ui-field" data-size="md" type="password" autocomplete="new-password" /></label></template>
        <label v-if="editing && !staticCredentialWithheld"><span>{{ s('OAuth configuration', 'OAuth 配置') }}</span><UiSelect :model-value="draft.oauthAction" :options="oauthActionOptions" size="md" :aria-label="s('OAuth configuration', 'OAuth 配置')" @update:model-value="draft.oauthAction = $event as Draft['oauthAction']" /></label>
        <section v-if="(!editing && draft.oauth) || (editing && draft.oauthAction === 'set' && !staticCredentialWithheld)" class="settings-form">
          <p>{{ s('OAuth cannot be combined with a bearer token or Authorization header. Remove those explicitly when enabling OAuth. Leave optional fields blank to use defaults.', 'OAuth 不能与 Bearer 令牌或 Authorization 请求头一起使用。启用 OAuth 时请明确移除这些字段。可选字段留空使用默认值。') }}</p>
          <label><span>{{ s('OAuth client ID (optional)', 'OAuth 客户端 ID（可选）') }}</span><input v-model="draft.clientId" class="ui-field" data-size="md" /></label>
          <label><span>{{ s('Callback port (default 1456)', '回调端口（默认 1456）') }}</span><input v-model="draft.callbackPort" class="ui-field" data-size="md" type="number" min="1" max="65535" step="1" placeholder="1456" /></label>
          <label><span>{{ s('Scopes (space separated, optional)', '权限范围（空格分隔，可选）') }}</span><input v-model="draft.scopes" class="ui-field" data-size="md" /></label>
          <label v-if="editing && !draft.secretsInUserScope"><span>{{ s('Authorization metadata URL', '授权元数据 URL') }} · {{ draft.metadataConfigured ? s('Configured (hidden)', '已配置（隐藏）') : s('None', '无') }}</span><UiSelect :model-value="draft.metadataAction" :options="metadataActionOptions" size="md" :aria-label="s('Authorization metadata URL', '授权元数据 URL')" @update:model-value="draft.metadataAction = $event as Draft['metadataAction']" /></label>
          <label v-if="!draft.secretsInUserScope && (!editing || draft.metadataAction === 'set')"><span>{{ s('Authorization metadata URL (optional fallback)', '授权元数据 URL（可选回退）') }}</span><input v-model="draft.metadataUrl" class="ui-field" data-size="md" type="url" :required="editing && draft.metadataAction === 'set'" autocomplete="off" /></label>
          <p>{{ s('Client secrets are entered under server details when signing in, never in saved configuration.', '客户端密钥在服务器详情中登录时输入，绝不写入配置。') }}</p>
        </section>
      </template>
      <section v-if="editing && !draft.secretsInUserScope && draft.type !== 'stdio'"><h4>{{ s('Bearer token (write-only)', 'Bearer 令牌（只写）') }}</h4><p>{{ draft.authConfigured ? s('A token is configured.', '已配置令牌。') : s('No token is configured.', '未配置令牌。') }}</p><label><span>{{ s('Token action', '令牌操作') }}</span><UiSelect :model-value="draft.bearerAction" :options="bearerActionOptions" size="md" :aria-label="s('Token action', '令牌操作')" @update:model-value="draft.bearerAction = $event as Draft['bearerAction']" /></label><label v-if="draft.bearerAction === 'set'"><span>{{ s('New bearer token', '新 Bearer 令牌') }}</span><input v-model="draft.token" class="ui-field" data-size="md" type="password" autocomplete="new-password" required /></label></section>
      <section v-if="!draft.secretsInUserScope" ref="envSection" class="mcp-env-section"><h4>{{ draft.type === 'stdio' ? s('Environment variables', '环境变量') : s('HTTP headers', 'HTTP 请求头') }}</h4><p>{{ s('Stored values are never returned. Keep preserves a value; Set replaces it; Remove deletes it. Values are not stored in this browser.', '已存储的值不会返回。“保留”维持原值，“设置”替换原值，“删除”移除字段。值不会保存在此浏览器中。') }}</p><div v-for="(secret, index) in draft.secrets" :key="index" class="secret-row"><input v-model="secret.name" class="ui-field" data-size="md" :aria-label="s('Field name', '字段名称')" :readonly="secret.stored" required /><UiSelect :model-value="secret.action" :options="secretActionOptions(secret)" size="md" :aria-label="s('Secret action', '机密操作')" @update:model-value="secret.action = $event as 'keep' | 'set' | 'remove'" /><input v-if="secret.action === 'set'" v-model="secret.value" class="ui-field" data-size="md" type="password" autocomplete="new-password" :aria-label="s('New value', '新值')" /><button v-if="!secret.stored || secret.action !== 'keep'" class="ui-button" data-size="sm" data-variant="secondary" type="button" @click="secret.stored ? (secret.action = 'keep', secret.value = '') : draft.secrets.splice(index, 1)">{{ secret.stored ? s('Cancel field change', '取消字段更改') : s('Remove', '移除') }}</button></div><button class="ui-button" data-size="sm" data-variant="secondary" type="button" @click="draft.secrets.push({ name: '', action: 'set', value: '' })">{{ s('Add field', '添加字段') }}</button></section>
      <label v-if="!editing && draft.source === 'user'" class="ui-choice"><input v-model="draft.enabled" class="ui-check" type="checkbox" /><span>{{ s('Enable after saving', '保存后启用') }}</span></label><p v-if="draft.source === 'project'">{{ s('Project tests require a saved entry that you explicitly enabled locally. Unsaved project definitions cannot execute.', '项目测试要求条目已保存且由您在本地明确启用。未保存的项目定义不能执行。') }}</p><p v-if="editing">{{ s('Enablement and unedited fields are preserved. Use the server actions to enable, disable or sign in.', '启用状态及未编辑字段会被保留。请通过服务器操作启用、禁用或登录。') }}</p><footer class="settings-actions settings-savebar"><button class="ui-button" data-size="md" data-variant="secondary" type="button" :disabled="!connection.supports('mcp.test') || (draft.source === 'project' && (!editing || !draft.enabled))" @click="testServer()">{{ s('Test draft connection', '测试草稿连接') }}</button><button class="ui-button" data-size="md" data-variant="primary" :disabled="!dirty || (editing && !connection.supports('mcp.update'))">{{ s('Save server', '保存服务器') }}</button><button class="ui-button" data-size="md" data-variant="secondary" type="button" @click="closeEditor">{{ s('Cancel', '取消') }}</button></footer></fieldset></form>
    <section v-if="testResult" class="settings-card" role="status">
      <h3 v-if="testResult.probe.status === 'connected'">{{ s('Connection test passed', '连接测试通过') }}: {{ testResult.id }} · {{ testResult.probe.latencyMs }} ms</h3>
      <h3 v-else-if="testResult.probe.status === 'authRequired'">{{ s('Sign-in required', '需要登录') }}: {{ testResult.id }} · {{ testResult.probe.latencyMs }} ms</h3>
      <h3 v-else>{{ s('Connection test failed', '连接测试失败') }}: {{ testResult.id }} · {{ testResult.probe.latencyMs }} ms</h3>
      <p v-if="testResult.probe.status === 'connected'">{{ s('The temporary connection has been closed. Configuration and session connections were not changed.', '临时连接已关闭。配置及会话连接未被更改。') }}</p>
      <template v-else-if="testResult.probe.status === 'authRequired'">
        <p>{{ testResult.probe.expired ? s('The stored credential was rejected. Sign in again.', '已存储的凭据被拒绝，请重新登录。') : s('This server requires sign-in.', '此服务器需要登录。') }}</p>
        <p v-if="testResult.probe.missingScopes?.length">{{ s('Additional scopes', '额外权限范围') }}: {{ testResult.probe.missingScopes.join(', ') }}</p>
      </template>
      <p v-else>{{ reasonText(testResult.probe.reason) }}<template v-if="testResult.probe.message"> · {{ testResult.probe.message }}</template></p>
      <template v-if="testResult.probe.tools !== undefined">
        <template v-if="testResult.probe.tools.length > 0">
          <div class="mcp-tool-cards-head">
            <span>{{ s('Tools', '工具') }}</span>
            <span class="ui-badge mcp-tool-count" data-size="sm" data-mono>{{ testResult.probe.tools.length }} / {{ testResult.probe.tools.length }}</span>
          </div>
          <div class="mcp-tool-cards">
            <article v-for="tool in testResult.probe.tools" :key="tool.name" class="mcp-tool-card">
              <header class="mcp-tool-card-head">
                <code class="mcp-tool-name">{{ tool.name }}</code>
                <button type="button" class="ui-button mcp-tool-copy" data-variant="ghost" data-size="xs" :aria-label="s(`Copy tool name ${tool.name}`, `复制工具名称 ${tool.name}`)" @click="copyToolName(tool.name)">
                  <Check v-if="copiedTool === tool.name" aria-hidden="true" /><Copy v-else aria-hidden="true" />{{ s(copiedTool === tool.name ? "Copied" : "Copy name", copiedTool === tool.name ? "已复制" : "复制名称") }}
                </button>
              </header>
              <p v-if="tool.description" class="mcp-tool-desc">{{ tool.description }}</p>
            </article>
          </div>
        </template>
      </template>
      <p v-if="testResult.probe.status === 'connected' && !testResult.probe.tools?.length">{{ s('The server exposes no tools.', '服务器没有提供工具。') }}</p>
    </section>
    <section v-if="authorization" class="settings-card"><h3>{{ s('Authorize MCP', '授权 MCP') }}: {{ authorizingId }}</h3><p>{{ s('Callback', '回调') }}: <code>{{ authorization.redirectUri }}</code> · {{ s('Expires', '过期时间') }}: {{ new Date(authorization.expiresAt).toLocaleString() }}</p><a class="ui-button" data-size="md" data-variant="primary" :href="authorization.authorizationUrl" target="_blank" rel="noopener noreferrer">{{ s('Open authorization page', '打开授权页面') }}</a><form class="settings-form" autocomplete="off" @submit.prevent="finishAuth()" @keydown="ime.onFormKeydown" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" @focusout="ime.composing.value = false"><label><span>{{ s('Paste the full callback URL after authorization', '授权后粘贴完整回调 URL') }}</span><input v-model="callback" class="ui-field" data-size="md" type="password" autocomplete="new-password" :disabled="busy" required /></label><div class="settings-actions"><button class="ui-button" data-size="md" data-variant="primary" :disabled="busy || !connection.supports('mcp.auth.complete')">{{ s('Complete sign-in', '完成登录') }}</button><button class="ui-button" data-size="md" data-variant="secondary" type="button" :disabled="busy || !connection.supports('mcp.auth.cancel')" @click="finishAuth(true)">{{ s('Cancel sign-in', '取消登录') }}</button></div></form></section>
    <div v-if="entries.length" class="settings-panel">
      <section v-for="server in entries" :key="`${server.source}:${server.id}`" class="mcp-server-row">
        <div class="mcp-server-heading">
          <span class="settings-panel-icon"><Server aria-hidden="true" /></span>
          <div class="settings-control-label">
            <h3>{{ server.id }}</h3>
            <p>{{ server.source }} · {{ server.transport }}<template v-if="server.auth"> · OAuth: {{ server.auth }}</template></p>
          </div>
          <span class="ui-badge" :data-tone="server.enabled ? 'success' : undefined">{{ server.enabled ? s('Enabled', '已启用') : s('Disabled', '已禁用') }}</span>
          <span v-if="probeFor(server)" class="ui-badge mcp-probe-badge" data-size="sm" :data-tone="probeTone(probeFor(server)!)" :title="probeTitle(probeFor(server)!)">{{ probeSummary(probeFor(server)!) }}</span>
        </div>
        <div v-if="server.unsetVariables.length > 0" class="mcp-server-missing" role="status">
          <span class="mcp-server-missing-label">{{ s('Missing env', '缺少环境变量') }}</span>
          <span v-for="name in server.unsetVariables" :key="name" class="ui-badge mcp-missing-env" data-size="sm" data-mono>{{ name }}</span>
        </div>
        <div class="settings-actions">
          <button class="ui-button" data-size="sm" data-variant="secondary" :disabled="busy || !connection.supports('mcp.inspect')" @click="inspect(server)">{{ s('Details / tools', '详情 / 工具') }}</button>
          <button class="ui-button" data-size="sm" data-variant="secondary" :disabled="busy || !!draft || !connection.supports('mcp.test') || (server.source !== 'user' && !server.enabled)" @click="testServer(server)">{{ s('Test connection', '测试连接') }}</button>
          <template v-if="server.source !== 'plugin'">
            <button class="ui-button" data-size="sm" data-variant="secondary" :disabled="busy || !!draft || !connection.supports('mcp.configuration') || !connection.supports('mcp.update')" @click="edit(server)">{{ s('Edit', '编辑') }}</button>
            <button class="ui-button" data-size="sm" data-variant="secondary" :disabled="busy || !!draft || !connection.supports('mcp.move') || (server.source === 'user' && !loadedCwd)" @click="move(server)">{{ server.source === 'user' ? s('Move to project…', '移入项目…') : s('Move to user…', '移到用户…') }}</button>
            <button class="ui-button" data-size="sm" data-variant="secondary" :disabled="busy || !!draft || !connection.supports('mcp.set_enabled')" @click="action('mcp.set_enabled', server)">{{ server.enabled ? s('Disable', '禁用') : s('Enable', '启用') }}</button>
            <button class="ui-button" data-size="sm" data-variant="danger-ghost" :disabled="busy || !!draft || !connection.supports('mcp.remove')" @click="action('mcp.remove', server)">{{ s('Remove', '移除') }}</button>
          </template>
          <button class="ui-button" data-size="sm" data-variant="secondary" :disabled="busy || !server.enabled || !connection.supports('mcp.disconnect')" @click="action('mcp.disconnect', server)">{{ s('Disconnect', '断开连接') }}</button>
          <template v-if="server.transport !== 'stdio'">
            <button class="ui-button" data-size="sm" data-variant="secondary" :disabled="busy || !!authorization || !server.enabled || !connection.supports('mcp.auth.start')" @click="action('mcp.auth.start', server)">{{ s('Sign in', '登录') }}</button>
            <button v-if="server.auth" class="ui-button" data-size="sm" data-variant="secondary" :disabled="busy || !connection.supports('mcp.auth.logout')" @click="action('mcp.auth.logout', server)">{{ s('Sign out', '退出登录') }}</button>
          </template>
        </div>
        <p v-if="server.source === 'plugin'" class="ui-field-hint">{{ s('This entry is owned by its plugin. Change it through Plugins.', '此条目归其插件所有。请通过插件页面更改。') }}</p>
      </section>
    </div>
    <p v-else-if="catalog && !invalidEntries.length && !draft" class="settings-panel settings-empty" role="status">
      {{ search.trim() || stateFilter !== 'all' || healthFilter !== 'all' ? s('No matching MCP servers.', '没有匹配的 MCP 服务器。') : s('Add an MCP server to get started.', '添加 MCP 服务器后即可开始使用。') }}
    </p>
  </article>
</template>

<style scoped>
fieldset { display: grid; gap: var(--space-4); min-width: 0; padding: 0; border: 0; }
label { display: grid; gap: var(--space-2); }
.argument-row { display: flex; align-items: center; gap: var(--space-2); }
.argument-row { margin-block: var(--space-2); }
.argument-row input { flex: 1; min-width: 0; }
.secret-row { display: grid; grid-template-columns: 1fr auto 1fr auto; gap: var(--space-2); margin-block: var(--space-3); }
.mcp-server-row { display: grid; gap: var(--space-3); padding: var(--space-4) var(--space-5); }
.mcp-server-row + .mcp-server-row { border-top: 1px solid var(--border); }
.mcp-server-heading { display: flex; min-width: 0; align-items: center; gap: var(--space-3); }
.mcp-server-heading > .settings-control-label { flex: 1; }
.mcp-server-row > p { margin: 0; }
.runtime-detail { border-top: 1px solid var(--border); padding-top: var(--space-3); }
code, li p { overflow-wrap: anywhere; }
.settings-state-filter { height: var(--control-sm); padding: 2px; }
.settings-state-filter > button { height: 22px; padding: 0 var(--space-2); font-size: var(--text-xs); gap: 5px; }
.settings-state-filter .ui-badge { min-width: 16px; height: 16px; padding: 0 4px; font-size: var(--text-2xs); }
.settings-card > .mcp-detail-toolbar { position: sticky; top: var(--settings-sticky-top, 0px); z-index: 2; margin: 0 calc(-1 * var(--space-4)); padding: var(--space-3) var(--space-4); border-bottom: 1px solid var(--border); background: var(--card); }
.mcp-detail-heading { display: grid; min-width: 0; flex: 1 1 180px; gap: var(--space-1); }
.mcp-detail-heading h3, .mcp-detail-heading p { margin: 0; }
.mcp-detail-heading p { color: var(--muted-foreground); font-size: var(--text-sm); }
.mcp-detail-actions { display: flex; flex-wrap: wrap; align-items: center; justify-content: flex-end; gap: var(--space-2); margin-left: auto; }
@media (max-width: 700px) { .secret-row { grid-template-columns: 1fr 1fr; } }
</style>
