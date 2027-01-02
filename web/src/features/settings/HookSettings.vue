<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue"
import { Braces, Check, Copy, Plus, Search, X } from "lucide-vue-next"
import { copyText } from "../../clipboard"
import ConfirmDialog from "../../components/ConfirmDialog.vue"
import { useDialogImeGuard } from "../../components/dialog-ime"
import UiSelect, { type UiSelectOption } from "../../components/UiSelect.vue"
import { useSettingsText } from "../../i18n/settings-general"
import { RpcError } from "../../rpc/client"
import { HOOK_EVENTS, readHooksCatalog, readHooksRevision, type HookEntry, type HookEvent, type HooksCatalog } from "../../rpc/general-settings"
import { useSecretMask } from "../../secret-mask"
import { useConnectionStore } from "../../stores/connection"
import { useGitStore } from "../../stores/git"
import { useSessionsStore } from "../../stores/sessions"
import { useUiStore } from "../../stores/ui"
import GeneralSettingsStatus from "./GeneralSettingsStatus.vue"
import { bindSettingsDirty, messageFrom, reloadSettingsOnReconnect } from "./context"
import { defaultTimeout, MOVED, NOT_OBJECT, pastedDocument, readableDocument, shapeProblem, toolEvent, userRows, withAllDisabled, withHandler, withoutHandler, type HookDraft, type HookPlace, type HookRow } from "./hooks-document"

const s = useSettingsText()
const shown = useSecretMask()
const ime = useDialogImeGuard()
const connection = useConnectionStore()
const sessions = useSessionsStore()
const git = useGitStore()
const ui = useUiStore()
const confirm = ref<InstanceType<typeof ConfirmDialog>>()
const editor = ref<HTMLDialogElement>()
const source = ref<HTMLDialogElement>()
const catalog = ref<HooksCatalog>()
/** The project whose hooks the page shows; "" for none. */
const cwd = ref("")
const projectError = ref("")
const busy = ref(false)
const projectLoading = ref(false)
let readGeneration = 0
const error = ref("")
const draft = ref<HookDraft>()
/** The handler the draft edits, as it was opened; none while it adds one. */
const editing = ref<HookRow>()
const original = ref("")
const text = ref("")
const textOriginal = ref("")
const dialogError = ref("")
const search = ref("")
const eventFilter = ref<HookEvent | "all">("all")
const issueFilter = ref<"all" | "invalid" | "unsupported">("all")
const sourceCopied = ref(false)
let sourceCopiedTimer: ReturnType<typeof setTimeout> | undefined
let unmounted = false
const dirty = computed(() => (draft.value !== undefined && JSON.stringify(draft.value) !== original.value) || text.value !== textOriginal.value)
bindSettingsDirty(dirty)
const writable = computed(() => connection.supports("hooks.save"))

const EVENT_TEXT: Record<HookEvent, { label: [string, string]; hint: [string, string] }> = {
  PreToolUse: { label: ["Before a tool runs", "调用工具前"], hint: ["Exit with 2, or print a deny decision, to stop the call; stderr is the reason the agent sees.", "退出码 2 或输出 deny 决定会拦下这次调用，stderr 是 Agent 看到的原因。"] },
  PermissionRequest: { label: ["When approval is asked", "请求批准时"], hint: ["Print an allow or deny decision to answer the request for you.", "输出 allow 或 deny 决定，就能代你答复这次批准。"] },
  PostToolUse: { label: ["After a tool succeeds", "工具成功后"], hint: ["What it prints as additionalContext reaches the agent, as does stderr when it exits with 2.", "输出的 additionalContext 会交给 Agent；退出码 2 时交给它 stderr。"] },
  PostToolUseFailure: { label: ["After a tool fails", "工具失败后"], hint: ["What it prints as additionalContext reaches the agent, as does stderr when it exits with 2.", "输出的 additionalContext 会交给 Agent；退出码 2 时交给它 stderr。"] },
  UserPromptSubmit: { label: ["When you send a message", "发出消息时"], hint: ["Exit with 2 to stop the message; text it prints is added after your words.", "退出码 2 会拦下这条消息；输出的文字附在你的话后面。"] },
  Stop: { label: ["When a turn ends", "回合结束时"], hint: ["Exit with 2, with a reason on stderr, and the agent carries on with that reason.", "退出码 2 并在 stderr 写明原因，Agent 会带着这个原因接着干。"] },
  SessionStart: { label: ["When a session starts", "会话开始时"], hint: ["Text it prints becomes context for the session.", "输出的文字会作为会话的上下文。"] },
  Notification: { label: ["When you are alerted", "提醒你时"], hint: ["Runs when the agent waits for your approval, for alerts of your own; what it prints is not used.", "Agent 等你批准时运行，适合发自己的提醒；它的输出不会被使用。"] },
}
function eventLabel(event: string): string {
  const known = EVENT_TEXT[event as HookEvent]
  return known ? s(...known.label) : event
}
const eventOptions = computed<UiSelectOption[]>(() => HOOK_EVENTS.map((event) => ({ value: event, label: `${eventLabel(event)} · ${event}` })))
const failureOptions = computed<UiSelectOption[]>(() => [
  { value: "continue", label: s('Carry on', '继续') },
  { value: "block", label: s('Block', '拦下') },
])

/** The folders the sidebar knows, the most recent first. */
const projects = computed(() => sessions.folders.filter((workspace) => workspace.cwd !== "").map(({ cwd, name }) => ({ cwd, name })))
const projectOptions = computed<UiSelectOption[]>(() => projects.value.map((item) => ({ value: item.cwd, label: item.name })))
/** The project of the Session last open, else the most recent one. */
function currentProject(): string {
  const last = ui.lastSessionId === undefined ? undefined : sessions.byId.get(ui.lastSessionId)
  if (last !== undefined && !sessions.isScratch(last.cwd)) return git.linkedMain(last.cwd) ?? last.cwd
  return projects.value[0]?.cwd ?? ""
}

const order = (event: string) => { const at = HOOK_EVENTS.indexOf(event as HookEvent); return at < 0 ? HOOK_EVENTS.length : at }
const health = computed(() => {
  const hooks = catalog.value?.hooks ?? []
  return {
    total: hooks.length,
    user: hooks.filter((entry) => entry.source === "user").length,
    project: hooks.filter((entry) => entry.source === "project").length,
    plugin: hooks.filter((entry) => entry.source.startsWith("plugin:")).length,
    invalid: hooks.filter((entry) => entry.state === "invalid").length,
    unsupported: hooks.filter((entry) => entry.state === "unsupported").length,
  }
})
const eventFilters = computed(() => {
  const counts = new Map<string, number>()
  for (const entry of catalog.value?.hooks ?? []) counts.set(entry.event, (counts.get(entry.event) ?? 0) + 1)
  return HOOK_EVENTS.flatMap((event) => {
    const count = counts.get(event) ?? 0
    return count > 0 ? [{ event, label: eventLabel(event), count }] : []
  })
})
const query = computed(() => search.value.trim().toLocaleLowerCase())
function matchesFilters(event: string, matcher: string | undefined, command: string | undefined, state: string): boolean {
  if (eventFilter.value !== "all" && event !== eventFilter.value) return false
  if (issueFilter.value !== "all" && state !== issueFilter.value) return false
  const needle = query.value
  if (needle === "") return true
  return `${event}\n${eventLabel(event)}\n${matcher ?? ""}\n${command ?? ""}`.toLocaleLowerCase().includes(needle)
}
const hasFilters = computed(() => query.value !== "" || eventFilter.value !== "all" || issueFilter.value !== "all")
function toggleIssueFilter(state: "invalid" | "unsupported"): void {
  issueFilter.value = issueFilter.value === state ? "all" : state
}
watch(eventFilters, (options) => {
  if (eventFilter.value !== "all" && !options.some((option) => option.event === eventFilter.value)) eventFilter.value = "all"
})
watch([() => health.value.invalid, () => health.value.unsupported], ([invalid, unsupported]) => {
  if (issueFilter.value === "invalid" && invalid === 0) issueFilter.value = "all"
  else if (issueFilter.value === "unsupported" && unsupported === 0) issueFilter.value = "all"
})
const allRows = computed(() => catalog.value ? userRows(catalog.value.userDocument, catalog.value.hooks).sort((left, right) => order(left.event) - order(right.event)) : [])
const rows = computed(() => allRows.value.filter((row) => matchesFilters(row.event, row.matcher, row.command, row.state)))
const project = computed(() => catalog.value?.sources.find((entry) => entry.source === "project"))
const projectHooks = computed(() => listed("project"))
const plugins = computed(() => catalog.value?.sources.filter((entry) => entry.source.startsWith("plugin:")) ?? [])
function listed(name: string): HookEntry[] {
  return (catalog.value?.hooks.filter((entry) => entry.source === name) ?? [])
    .sort((left, right) => order(left.event) - order(right.event))
    .filter((entry) => matchesFilters(entry.event, entry.matcher, entry.command, entry.state))
}
function stateLabel(state: string): string {
  return state === "unsupported" ? s("Never runs", "不会运行") : s("Has errors", "有误")
}
function stateTitle(state: string): string {
  return state === "unsupported"
    ? s("Lacus runs command hooks at the events this page lists; this one is another kind, or uses args or if.", "Lacus 只在本页列出的时机运行 command 类型的钩子；这一个是别的类型，或用了 args、if。")
    : s("The matcher is not a valid regular expression, or the hook has no type.", "匹配不是有效的正则表达式，或钩子缺少 type。")
}

async function readCatalog(): Promise<void> {
  const generation = ++readGeneration
  const target = cwd.value
  projectLoading.value = true
  projectError.value = ""
  try {
    const found = await connection.client.call("hooks.catalog", target === "" ? {} : { cwd: target }, readHooksCatalog)
    if (unmounted) return
    if (generation === readGeneration) catalog.value = found
  } catch (cause) {
    if (unmounted || generation !== readGeneration) return
    if (target === "") throw cause
    // A folder Lacus cannot read as a project still leaves the user's hooks to show.
    projectError.value = messageFrom(cause)
    let found: HooksCatalog
    try {
      found = await connection.client.call("hooks.catalog", {}, readHooksCatalog)
    } catch (fallbackCause) {
      if (unmounted || generation !== readGeneration) return
      throw fallbackCause
    }
    if (!unmounted && generation === readGeneration) catalog.value = found
  } finally {
    if (!unmounted && generation === readGeneration) projectLoading.value = false
  }
}

async function load(): Promise<void> {
  if (busy.value) return
  busy.value = true
  error.value = ""
  try {
    if (!connection.supports("hooks.catalog")) throw new Error(s("This server has no hooks.", "此服务器不支持钩子。"))
    if (!sessions.loaded) await sessions.refresh()
    if (unmounted) return
    if (cwd.value === "") cwd.value = currentProject()
    await readCatalog()
  } catch (cause) { if (!unmounted) error.value = messageFrom(cause) }
  finally { if (!unmounted) busy.value = false }
}

/** Replaces the user's document with the revision the page read; a conflict reloads it. */
async function save(document: Record<string, unknown>): Promise<void> {
  const current = catalog.value
  if (!current) return
  await connection.client.call("hooks.save", { expectedRevision: current.userRevision, document }, readHooksRevision)
  if (unmounted) return
  await readCatalog()
}

async function run(task: () => Promise<void>, onError: (message: string) => void = (message) => { error.value = message }): Promise<boolean> {
  if (busy.value) return false
  busy.value = true
  error.value = ""
  try {
    await task()
    return true
  } catch (cause) {
    if (unmounted) return false
    // The catalog is read again below, so a conflict says so in the page's words.
    const conflict = cause instanceof RpcError && cause.appError === "hooks_conflict"
    onError(conflict
      ? s("Hooks changed elsewhere and were reloaded. Check your change and save again.", "钩子在别处改过，已重新载入，请检查后再保存。")
      : cause instanceof Error && cause.message === MOVED ? s(MOVED, "钩子已不在页面读取时的位置，请重新加载后再试。") : messageFrom(cause))
    await readCatalog().catch(() => undefined)
    return false
  } finally { if (!unmounted) busy.value = false }
}

function open(row?: HookRow): void {
  draft.value = {
    event: row?.event ?? "PreToolUse",
    matcher: row?.matcher ?? "",
    command: row?.command ?? "",
    timeout: row?.timeout === undefined ? "" : String(row.timeout),
    onFailure: row?.onFailure ?? "continue",
    async: row?.async ?? false,
  }
  editing.value = row ? { ...row } : undefined
  original.value = JSON.stringify(draft.value)
  ime.composing.value = false
  dialogError.value = ""
  if (editor.value && !editor.value.open) editor.value.showModal()
}
function onEditorClose(): void {
  draft.value = undefined
  editing.value = undefined
  original.value = ""
  dialogError.value = ""
  ime.composing.value = false
}
function finishEditing(): void {
  onEditorClose()
  editor.value?.close()
}
async function closeEditor(): Promise<void> {
  if (busy.value || unmounted) return
  if (draft.value !== undefined && JSON.stringify(draft.value) !== original.value && await confirm.value?.open(s("Discard unsaved changes?", "放弃未保存的更改？"), { confirmLabel: s("Discard", "放弃") }) !== true) return
  if (unmounted) return
  finishEditing()
}
/**
 * Where the edited handler is in the document read last. A conflict reloads the document, which may
 * have moved the handler or put another one at its place; one changed or removed meanwhile has none.
 */
function placeNow(opened: HookRow): HookPlace | undefined {
  const same = (row: HookRow) => row.event === opened.event && row.matcher === opened.matcher && row.type === opened.type
    && row.command === opened.command && row.timeout === opened.timeout && row.onFailure === opened.onFailure && row.async === opened.async
  const there = allRows.value.find((row) => row.event === opened.event && row.group === opened.group && row.index === opened.index)
  if (there !== undefined && same(there)) return there
  const found = allRows.value.filter(same)
  return found.length === 1 ? found[0] : undefined
}
async function saveDraft(): Promise<void> {
  const current = draft.value
  const document = catalog.value?.userDocument
  if (!current || !document) return
  dialogError.value = ""
  const opened = editing.value
  const place = opened === undefined ? undefined : placeNow(opened)
  if (opened !== undefined && place === undefined) {
    // Saved at its old place, the draft would replace whichever handler is there now.
    editing.value = undefined
    dialogError.value = s("This hook was changed or deleted elsewhere after you opened it. Save again to add your version as a new hook.", "打开之后，这个钩子在别处被修改或删除了。再次保存会把你的版本添加为新钩子。")
    return
  }
  const saved = await run(() => save(withHandler(document, current, place)), (message) => { dialogError.value = message })
  if (!unmounted && saved) finishEditing()
}

async function remove(row: HookRow): Promise<void> {
  if (unmounted || busy.value) return
  if (await confirm.value?.open(s("Delete this hook?", "删除这个钩子？"), { confirmLabel: s("Delete", "删除"), detail: row.command === undefined ? undefined : shown.value(row.command) }) !== true) return
  if (unmounted || busy.value) return
  const document = catalog.value?.userDocument
  if (!document) return
  const place = placeNow(row)
  if (place === undefined) {
    if (!unmounted) {
      error.value = s("This hook was changed or deleted elsewhere. The list was reloaded; check it before trying again.", "这个钩子在别处被修改或删除了。列表已重新载入，请检查后再试。")
      await readCatalog().catch(() => undefined)
    }
    return
  }
  const removed = await run(() => save(withoutHandler(document, place)))
  if (!unmounted && removed && editing.value?.event === place.event && editing.value.group === place.group && editing.value.index === place.index) finishEditing()
}

async function setAllDisabled(disabled: boolean): Promise<void> {
  const document = catalog.value?.userDocument
  if (!document) return
  await run(() => save(withAllDisabled(document, disabled)))
}

async function setProjectEnabled(enabled: boolean): Promise<void> {
  const targetCwd = cwd.value
  if (!catalog.value || targetCwd === "") return
  if (enabled && await confirm.value?.open(s("Run this project's hooks?", "启用这个项目的钩子？"), { confirmLabel: s("Turn on", "启用"), detail: s("The commands in its .lacus/hooks.json will run on this computer, and so will later edits to that file.", "它的 .lacus/hooks.json 里的命令会在这台电脑上运行，之后对这个文件的修改也会生效。") }) !== true) return
  if (unmounted || busy.value || projectLoading.value || cwd.value !== targetCwd || catalog.value === undefined) return
  await run(async () => {
    if (unmounted || catalog.value === undefined) return
    const expectedRevision = catalog.value.projectsRevision
    await connection.client.call("hooks.set_enabled", { cwd: targetCwd, enabled, expectedRevision }, readHooksRevision)
    if (unmounted) return
    await readCatalog()
  })
}

function openSource(): void {
  const document = catalog.value?.userDocument
  if (!document) return
  ime.composing.value = false
  clearSourceCopied()
  text.value = readableDocument(document)
  textOriginal.value = text.value
  dialogError.value = ""
  if (source.value && !source.value.open) source.value.showModal()
}
function onSourceClose(): void {
  clearSourceCopied()
  text.value = ""
  textOriginal.value = ""
  dialogError.value = ""
  ime.composing.value = false
}
function finishSource(): void {
  onSourceClose()
  source.value?.close()
}
async function closeSource(): Promise<void> {
  if (busy.value || unmounted) return
  if (text.value !== textOriginal.value && await confirm.value?.open(s("Discard unsaved changes?", "放弃未保存的更改？"), { confirmLabel: s("Discard", "放弃") }) !== true) return
  if (unmounted) return
  finishSource()
}
async function saveSource(): Promise<void> {
  dialogError.value = ""
  let document: Record<string, unknown>
  try { document = pastedDocument(text.value) } catch (cause) {
    const detail = cause instanceof Error && cause.message === NOT_OBJECT ? s(NOT_OBJECT, "顶层需要是一个 JSON 对象") : messageFrom(cause)
    dialogError.value = s(`This is not a JSON object: ${detail}`, `这不是一个 JSON 对象：${detail}`)
    return
  }
  const problem = shapeProblem(document, s)
  if (problem) {
    dialogError.value = s(`This is not a hook document: ${problem}`, `这不是有效的钩子文档：${problem}`)
    return
  }
  if (await run(() => save(document), (message) => { dialogError.value = message }) && !unmounted) finishSource()
}

const sourceValid = computed(() => {
  try {
    const document = pastedDocument(text.value)
    return shapeProblem(document, s) === undefined
  } catch {
    return false
  }
})
function clearSourceCopied(): void {
  clearTimeout(sourceCopiedTimer)
  sourceCopiedTimer = undefined
  sourceCopied.value = false
}
async function copySource(): Promise<void> {
  try {
    await copyText(text.value)
    if (unmounted) return
    sourceCopied.value = true
    clearTimeout(sourceCopiedTimer)
    sourceCopiedTimer = setTimeout(() => {
      sourceCopiedTimer = undefined
      if (!unmounted) sourceCopied.value = false
    }, 1500)
  } catch {
    if (!unmounted) dialogError.value = s("Clipboard access failed.", "复制失败。")
  }
}

const PRESETS = computed<Array<{ key: string; label: string; hint: string; draft: HookDraft }>>(() => [
  {
    key: "format",
    label: s("Format after edit", "编辑后格式化"),
    hint: s("PostToolUse · Edit|Write", "PostToolUse · Edit|Write"),
    draft: { event: "PostToolUse", matcher: "Edit|Write", command: "f=\"$(jq -r '.tool_input.path // .tool_input.file_path // empty')\" && [ -n \"$f\" ] && npx prettier --write \"$f\"", timeout: "", onFailure: "continue", async: false },
  },
  {
    key: "tests",
    label: s("Run tests on turn stop", "回合结束时跑测试"),
    hint: s("Stop · block when tests fail", "Stop · 测试失败时拦下"),
    draft: { event: "Stop", matcher: "", command: "npm test || { echo \"Tests failed\" >&2; exit 2; }", timeout: "", onFailure: "block", async: false },
  },
  {
    key: "guard",
    label: s("Block dangerous shell commands", "拦截危险 Shell 命令"),
    hint: s("PreToolUse · Bash · block on failure", "PreToolUse · Bash · 失败时拦下"),
    draft: { event: "PreToolUse", matcher: "Bash", command: "sh -c 'case \"$(cat)\" in *\"rm -rf\"*) echo \"Blocked dangerous command\" >&2; exit 2;; esac'", timeout: "", onFailure: "block", async: false },
  },
  {
    key: "notify",
    label: s("Desktop alert when awaiting approval", "等待批准时桌面提醒"),
    hint: s("Notification · run in background", "Notification · 后台运行"),
    draft: { event: "Notification", matcher: "", command: "osascript -e 'display notification \"Lacus is waiting for approval\" with title \"Lacus\"'", timeout: "", onFailure: "continue", async: true },
  },
])
function applyPreset(preset: { draft: HookDraft }): void {
  if (busy.value) return
  draft.value = { ...preset.draft }
  dialogError.value = ""
}

watch(cwd, (next, before) => {
  if (next !== before && !busy.value) {
    error.value = ""
    void readCatalog().catch((cause) => { if (!unmounted) error.value = messageFrom(cause) })
  }
})
reloadSettingsOnReconnect(connection, load, dirty)
onMounted(() => void load())
onBeforeUnmount(() => {
  unmounted = true
  ++readGeneration
  clearSourceCopied()
  if (editor.value?.open === true) editor.value.close()
  if (source.value?.open === true) source.value.close()
})
</script>

<template>
  <article class="settings-page">
    <ConfirmDialog ref="confirm" />
    <header class="settings-sticky-top hook-header">
      <h2 data-route-heading tabindex="-1">{{ s('Hooks', '钩子') }}</h2>
      <p>{{ s('Run your own commands at set moments of the agent’s work: before and after a tool call, when you send a message, when a turn ends. A command gets the moment’s details as JSON on standard input.', '在 Agent 工作的固定时刻运行你自己的命令：调用工具前后、发出消息时、回合结束时。命令从标准输入收到这一刻的详情（JSON）。') }}</p>
      <div v-if="catalog" class="hook-health-bar" role="group" :aria-label="s('Hook health summary', '钩子健康概览')">
        <span class="hook-health-pill"><span>{{ s('Total', '总数') }}</span><strong>{{ health.total }}</strong></span>
        <span class="hook-health-pill"><span>{{ s('User', '用户') }}</span><strong>{{ health.user }}</strong></span>
        <span class="hook-health-pill"><span>{{ s('Project', '项目') }}</span><strong>{{ health.project }}</strong></span>
        <span class="hook-health-pill"><span>{{ s('Plugins', '插件') }}</span><strong>{{ health.plugin }}</strong></span>
        <button v-if="health.invalid > 0" type="button" class="hook-health-pill" data-tone="danger" :aria-pressed="issueFilter === 'invalid'" @click="toggleIssueFilter('invalid')"><span>{{ s('Has errors', '有误') }}</span><strong>{{ health.invalid }}</strong></button>
        <button v-if="health.unsupported > 0" type="button" class="hook-health-pill" data-tone="warning" :aria-pressed="issueFilter === 'unsupported'" @click="toggleIssueFilter('unsupported')"><span>{{ s('Never runs', '不会运行') }}</span><strong>{{ health.unsupported }}</strong></button>
      </div>
    </header>
    <GeneralSettingsStatus :busy="busy" :error="error" @reload="load" />
    <template v-if="catalog">
      <div class="settings-panel">
        <section class="settings-control-line" data-control="switch" aria-labelledby="hooks-disable-all" aria-describedby="hooks-disable-all-hint">
          <div class="settings-control-label">
            <h3 id="hooks-disable-all">{{ s('Turn off all hooks', '停用全部钩子') }}</h3>
            <p id="hooks-disable-all-hint">{{ s('No hook runs, from you, a project or a plugin, until you turn this off again.', '你的、项目的、插件的钩子都不运行，直到再关掉这个开关。') }}</p>
          </div>
          <button type="button" role="switch" class="ui-switch" :aria-checked="catalog.disableAllHooks" aria-labelledby="hooks-disable-all" :disabled="busy || !writable" @click="setAllDisabled(!catalog.disableAllHooks)" />
        </section>
      </div>

      <div class="settings-list-toolbar hook-filter-toolbar">
        <label class="ui-field-wrap hook-search">
          <Search aria-hidden="true" />
          <input v-model="search" class="ui-field" type="search" data-size="md" :placeholder="s('Search hooks', '搜索钩子')" :aria-label="s('Search hooks', '搜索钩子')">
        </label>
        <div class="hook-event-filters" role="group" :aria-label="s('Filter by event', '按事件筛选')">
          <button type="button" class="ui-chip" :aria-pressed="eventFilter === 'all'" @click="eventFilter = 'all'">{{ s('All', '全部') }}<span class="ui-badge" data-size="sm">{{ health.total }}</span></button>
          <button v-for="option in eventFilters" :key="option.event" type="button" class="ui-chip" :aria-pressed="eventFilter === option.event" @click="eventFilter = option.event">{{ option.label }}<span class="ui-badge" data-size="sm">{{ option.count }}</span></button>
        </div>
      </div>

      <div class="settings-list-toolbar">
        <h3>{{ s('Your hooks', '你的钩子') }}</h3>
        <div class="settings-inline-actions">
          <button class="ui-button" type="button" data-size="md" data-variant="secondary" :disabled="busy || !writable" @click="openSource"><Braces aria-hidden="true" />{{ s('Edit JSON', '编辑 JSON') }}</button>
          <button class="ui-button" type="button" data-size="md" data-variant="primary" :disabled="busy || !writable" @click="open()"><Plus aria-hidden="true" />{{ s('Add hook', '添加钩子') }}</button>
        </div>
      </div>
      <div class="settings-panel" :data-off="catalog.disableAllHooks || undefined">
        <p v-if="rows.length === 0" class="settings-empty" role="status">{{ hasFilters ? s('No hooks match your filters.', '没有匹配筛选条件的钩子。') : s('No hooks yet. Add one to check commands before they run, or to run the tests when a turn ends.', '还没有钩子。可以加一个：命令运行前先检查，或者回合结束时跑一遍测试。') }}</p>
        <section v-for="row in rows" :key="`${row.event}:${row.group}:${row.index}`" class="settings-item">
          <button type="button" class="settings-item-main hook-open" :disabled="busy || row.state === 'unsupported' || !writable" @click="open(row)">
            <span class="settings-item-title">
              {{ eventLabel(row.event) }}
              <code v-if="row.matcher" class="hook-matcher">{{ row.matcher }}</code>
              <span v-if="row.state !== 'ok'" class="ui-badge" data-tone="warning" :title="stateTitle(row.state)">{{ stateLabel(row.state) }}</span>
            </span>
            <code class="settings-item-desc hook-command">{{ row.command !== undefined ? shown(row.command) : (row.type ?? '—') }}</code>
            <span class="settings-item-meta hook-meta">
              <span>{{ s('Timeout', '超时') }} {{ row.timeout ?? defaultTimeout(row.event) }} {{ s('s', '秒') }}</span>
              <span v-if="row.onFailure === 'block'">{{ s('Blocks when it fails', '失败时拦下') }}</span>
              <span v-if="row.async">{{ s('Runs in the background', '后台运行') }}</span>
            </span>
          </button>
          <button type="button" class="ui-button" data-size="md" data-variant="ghost" :disabled="busy || !writable" @click="remove(row)">{{ s('Delete', '删除') }}</button>
        </section>
      </div>

      <h3 class="settings-section-title hook-project-title">
        <span>{{ s('Project', '项目') }}</span>
        <UiSelect v-if="projects.length" v-model="cwd" :options="projectOptions" size="sm" :disabled="busy || projectLoading" :aria-label="s('Project', '项目')" :title="project?.path ?? cwd" />
      </h3>
      <div class="settings-panel" :data-off="catalog.disableAllHooks || undefined">
        <p v-if="projectError" class="ui-banner settings-banner" data-tone="warning">{{ projectError }}</p>
        <p v-if="!project" class="settings-empty" role="status">{{ s('No project', '没有项目') }}</p>
        <template v-else>
          <section class="settings-control-line" data-control="switch" aria-labelledby="hooks-project-enabled" aria-describedby="hooks-project-file">
            <div class="settings-control-label">
              <h3 id="hooks-project-enabled">{{ s('Run this project’s hooks', '启用这个项目的钩子') }}</h3>
              <p id="hooks-project-file"><code>{{ project.path ?? '.lacus/hooks.json' }}</code></p>
            </div>
            <button type="button" role="switch" class="ui-switch" :aria-checked="project.enabled" aria-labelledby="hooks-project-enabled" :disabled="busy || projectLoading || !connection.supports('hooks.set_enabled')" @click="setProjectEnabled(!project.enabled)" />
          </section>
          <p v-if="project.state === 'invalid'" class="ui-banner settings-banner" data-tone="danger">{{ s('This file cannot be used, so none of its hooks run', '这个文件无法使用，其中的钩子都不会运行') }}：{{ project.message }}</p>
          <p v-else-if="project.state === 'missing'" class="settings-empty" role="status">{{ s('This project has no .lacus/hooks.json. Add one to the repository, written as your hooks are, to share hooks with everyone who works on it.', '这个项目还没有 .lacus/hooks.json。在仓库里新建这个文件（写法和你的钩子一样），就能和一起做这个项目的人共用钩子。') }}</p>
          <p v-else-if="projectHooks.length === 0" class="settings-empty" role="status">{{ hasFilters ? s('No hooks match your filters.', '没有匹配筛选条件的钩子。') : s('Its file has no hooks.', '文件里没有钩子。') }}</p>
          <section v-for="(entry, index) in projectHooks" :key="index" class="settings-item hook-listed" :data-off="!project.enabled || undefined">
            <div class="settings-item-main">
              <span class="settings-item-title">
                {{ eventLabel(entry.event) }}
                <code v-if="entry.matcher" class="hook-matcher">{{ entry.matcher }}</code>
                <span v-if="entry.state !== 'ok'" class="ui-badge" data-tone="warning" :title="stateTitle(entry.state)">{{ stateLabel(entry.state) }}</span>
              </span>
              <code class="settings-item-desc hook-command">{{ entry.command !== undefined ? shown(entry.command) : '—' }}</code>
              <span class="settings-item-meta hook-meta">
                <span>{{ s('Timeout', '超时') }} {{ entry.timeout }} {{ s('s', '秒') }}</span>
                <span v-if="entry.onFailure === 'block'">{{ s('Blocks when it fails', '失败时拦下') }}</span>
                <span v-if="entry.async">{{ s('Runs in the background', '后台运行') }}</span>
              </span>
            </div>
          </section>
        </template>
      </div>

      <template v-if="plugins.length">
        <h3 class="settings-section-title">{{ s('Plugins', '插件') }}</h3>
        <div class="settings-panel" :data-off="catalog.disableAllHooks || undefined">
          <template v-for="plugin in plugins" :key="plugin.source">
            <section v-for="(entry, index) in listed(plugin.source)" :key="`${plugin.source}:${index}`" class="settings-item hook-listed" :data-off="!plugin.enabled || undefined">
              <div class="settings-item-main">
                <span class="settings-item-title">
                  {{ eventLabel(entry.event) }}
                  <code v-if="entry.matcher" class="hook-matcher">{{ entry.matcher }}</code>
                  <span class="ui-badge">{{ plugin.source.slice('plugin:'.length) }}</span>
                  <span v-if="entry.state !== 'ok'" class="ui-badge" data-tone="warning" :title="stateTitle(entry.state)">{{ stateLabel(entry.state) }}</span>
                </span>
                <code class="settings-item-desc hook-command">{{ entry.command !== undefined ? shown(entry.command) : '—' }}</code>
              </div>
            </section>
            <p v-if="plugin.state === 'invalid'" class="ui-banner settings-banner" data-tone="danger">{{ plugin.source.slice('plugin:'.length) }}：{{ plugin.message }}</p>
          </template>
        </div>
      </template>
    </template>

    <dialog ref="editor" class="ui-dialog" data-size="lg" aria-labelledby="hook-editor-title" @cancel="ime.cancel($event, closeEditor)" @close="onEditorClose" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" @focusout="ime.composing.value = false">
      <template v-if="draft">
        <header class="ui-dialog-header">
          <div>
            <h2 id="hook-editor-title" class="ui-dialog-title">{{ editing ? s('Edit hook', '编辑钩子') : s('Add hook', '添加钩子') }}</h2>
            <p class="ui-dialog-description">{{ s('It applies from the next moment it is set for, in every session.', '保存后，所有会话在下一次到这个时刻时就会运行它。') }}</p>
          </div>
          <button class="ui-icon-button ui-dialog-close" type="button" data-variant="close" data-size="sm" :aria-label="s('Close', '关闭')" :disabled="busy" @click="closeEditor"><X aria-hidden="true" /></button>
        </header>
        <div v-if="!editing" class="hook-presets" role="group" :aria-label="s('Quick presets', '快捷模板')">
          <button v-for="preset in PRESETS" :key="preset.key" type="button" class="hook-preset" :disabled="busy" @click="applyPreset(preset)">
            <strong>{{ preset.label }}</strong>
            <small>{{ preset.hint }}</small>
          </button>
        </div>
        <form class="settings-form hook-form" @keydown="ime.onFormKeydown" @submit.prevent="saveDraft">
          <fieldset class="settings-fieldset" :disabled="busy">
            <label>
              <span>{{ s('When', '时机') }}</span>
              <UiSelect :model-value="draft.event" :options="eventOptions" size="md" aria-describedby="hook-event-hint" @update:model-value="draft.event = $event as HookEvent" />
              <small v-if="EVENT_TEXT[draft.event as HookEvent]" id="hook-event-hint" class="ui-field-hint">{{ s(...EVENT_TEXT[draft.event as HookEvent].hint) }}</small>
            </label>
            <label v-if="toolEvent(draft.event)">
              <span>{{ s('Tools', '工具') }}</span>
              <input v-model="draft.matcher" class="ui-field hook-mono" data-size="md" spellcheck="false" autocomplete="off" placeholder="Bash|edit|write" aria-describedby="hook-matcher-hint">
              <small id="hook-matcher-hint" class="ui-field-hint">{{ s('Tool names separated by |, Claude Code’s Bash, Read, Write and Edit included; anything else is a regular expression. Empty means every tool.', '工具名用 | 分隔，Claude Code 的 Bash、Read、Write、Edit 也认；其他写法按正则表达式匹配。留空表示全部工具。') }}</small>
            </label>
            <label>
              <span>{{ s('Command', '命令') }}</span>
              <textarea v-model="draft.command" class="ui-field hook-mono hook-command-field" rows="3" required spellcheck="false" placeholder="$LACUS_PROJECT_DIR/scripts/check.sh" aria-describedby="hook-command-hint" />
              <small id="hook-command-hint" class="ui-field-hint">{{ s('Runs in the session’s shell and working directory. $LACUS_PROJECT_DIR is the project folder.', '在会话的 shell 和工作目录里运行。$LACUS_PROJECT_DIR 是项目文件夹。') }}</small>
            </label>
            <div class="hook-row">
              <label>
                <span>{{ s('Timeout (seconds)', '超时（秒）') }}</span>
                <input v-model="draft.timeout" class="ui-field" data-size="md" type="number" min="1" step="1" inputmode="numeric" :placeholder="String(defaultTimeout(draft.event))">
              </label>
              <label>
                <span>{{ s('If it fails', '失败时') }}</span>
                <UiSelect :model-value="draft.onFailure" :options="failureOptions" size="md" aria-describedby="hook-failure-hint" @update:model-value="draft.onFailure = $event as HookDraft['onFailure']" />
              </label>
            </div>
            <small id="hook-failure-hint" class="ui-field-hint hook-failure-hint">{{ s('When the command errs, times out or is cancelled: Carry on treats it as having no opinion; Block stops the tool call or the message.', '命令出错、超时或被取消时：“继续”当它没表态，“拦下”会拦下这次工具调用或这条消息。') }}</small>
            <label class="ui-choice"><input v-model="draft.async" class="ui-check" type="checkbox"><span>{{ s('Run in the background without waiting; its output is ignored', '后台运行，不等它结束（输出会被忽略）') }}</span></label>
          </fieldset>
          <p v-if="dialogError" class="ui-banner" data-tone="danger" role="alert">{{ dialogError }}</p>
          <footer class="ui-dialog-footer">
            <button type="button" class="ui-button" data-variant="secondary" :disabled="busy" @click="closeEditor">{{ s('Cancel', '取消') }}</button>
            <button type="submit" class="ui-button" data-variant="primary" :disabled="busy || !writable || JSON.stringify(draft) === original">{{ s('Save', '保存') }}</button>
          </footer>
        </form>
      </template>
    </dialog>

    <dialog ref="source" class="ui-dialog" data-size="lg" aria-labelledby="hook-source-title" @cancel="ime.cancel($event, closeSource)" @close="onSourceClose" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" @focusout="ime.composing.value = false">
      <header class="ui-dialog-header">
        <div>
          <h2 id="hook-source-title" class="ui-dialog-title">{{ s('Edit hooks as JSON', '用 JSON 编辑钩子') }}</h2>
          <p class="ui-dialog-description">{{ s('To bring hooks over from Claude Code, paste the hooks object of its settings.json; $CLAUDE_PROJECT_DIR becomes $LACUS_PROJECT_DIR.', '从 Claude Code 迁移时，可以只粘贴它 settings.json 里的 hooks 对象；$CLAUDE_PROJECT_DIR 会换成 $LACUS_PROJECT_DIR。') }}</p>
        </div>
        <button class="ui-icon-button ui-dialog-close" type="button" data-variant="close" data-size="sm" :aria-label="s('Close', '关闭')" :disabled="busy" @click="closeSource"><X aria-hidden="true" /></button>
      </header>
      <form class="settings-form hook-form" @keydown="ime.onFormKeydown" @submit.prevent="saveSource">
        <div class="hook-source-toolbar">
          <span class="ui-badge" data-size="sm" :data-tone="sourceValid ? 'success' : 'danger'">{{ sourceValid ? s('Valid', '有效') : s('Syntax error', '语法错误') }}</span>
          <button type="button" class="ui-button" data-variant="secondary" data-size="sm" @click="copySource">
            <Check v-if="sourceCopied" class="hook-copied" aria-hidden="true" /><Copy v-else aria-hidden="true" />{{ sourceCopied ? s('Copied', '已复制') : s('Copy JSON', '复制 JSON') }}
          </button>
        </div>
        <textarea v-model="text" class="ui-field hook-mono hook-source" rows="18" spellcheck="false" :disabled="busy" :aria-label="s('Hooks JSON', '钩子 JSON')" />
        <p v-if="dialogError" class="ui-banner" data-tone="danger" role="alert">{{ dialogError }}</p>
        <footer class="ui-dialog-footer">
          <button type="button" class="ui-button" data-variant="secondary" :disabled="busy" @click="closeSource">{{ s('Cancel', '取消') }}</button>
          <button type="submit" class="ui-button" data-variant="primary" :disabled="busy || !writable || text === textOriginal">{{ s('Save', '保存') }}</button>
        </footer>
      </form>
    </dialog>
  </article>
</template>

<style scoped>
.hook-open { padding: 0; border: 0; background: none; color: inherit; font: inherit; text-align: left; cursor: pointer; }
.hook-open:disabled { cursor: default; }
.hook-open:focus-visible { border-radius: var(--control-md-radius); box-shadow: var(--focus-ring); outline: none; }
.hook-matcher { padding: .1em .4em; border-radius: var(--control-xs-radius); background-color: color-mix(in oklab, currentcolor 7%, transparent); font-family: var(--font-mono); font-size: var(--text-xs); font-weight: 400; }
.hook-command { overflow: hidden; font-family: var(--font-mono); font-size: var(--text-sm); text-overflow: ellipsis; white-space: nowrap; }
.hook-meta { display: flex; flex-wrap: wrap; column-gap: var(--space-3); }
.hook-project-title :deep(.ui-select) { width: auto; max-width: 60%; margin-left: auto; }
.hook-mono { font-family: var(--font-mono); font-size: var(--text-sm); }
.hook-command-field { min-height: 72px; resize: vertical; }
.hook-source { min-height: 360px; resize: vertical; }
.hook-row { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: var(--space-3); }
.hook-failure-hint { margin-top: calc(-1 * var(--space-2)); }
.hook-form { margin-top: var(--space-4); }
[data-off] > .settings-item, .settings-item[data-off] { opacity: 0.6; }
</style>
