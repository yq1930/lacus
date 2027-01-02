<script setup lang="ts">
import { computed, nextTick, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { Copy, Eraser, Folder, MessageSquarePlus, Pencil, Plus, RotateCcw, Search, Sparkles, SquareTerminal, TriangleAlert, X } from "lucide-vue-next"
import { withKeys } from "../../../app/shortcuts"
import { copyText } from "../../../clipboard"
import { useSecretMask } from "../../../secret-mask"
import { recentlyComposing } from "../../../components/dialog-ime"
import RowActionMenu from "../../../components/RowActionMenu.vue"
import type { TerminalSummary } from "../../../rpc/terminal"
import { useConnectionStore } from "../../../stores/connection"
import { usePanesStore } from "../../../stores/panes"
import { useSessionsStore } from "../../../stores/sessions"
import { useTerminalsStore } from "../../../stores/terminals"
import { useToastStore } from "../../../stores/toast"
import { useUiStore } from "../../../stores/ui"
import { stripAnsi } from "../../session/transcript/ansi"
import TerminalView from "./TerminalView.vue"

/** The detail panel's terminals of a Session: one tab per shell, each opened in its workspace. */
const props = defineProps<{ sessionId: string }>()
const { t } = useI18n()
const shown = useSecretMask()
const connection = useConnectionStore()
const sessions = useSessionsStore()
const terminals = useTerminalsStore()
const panes = usePanesStore()
const toast = useToastStore()
const ui = useUiStore()
const list = computed(() => terminals.bySession[props.sessionId] ?? [])
const active = computed(() => terminals.active[props.sessionId])
const activeTerminal = computed(() => list.value.find((terminal) => terminal.terminalId === active.value))
const exitedCode = computed(() => {
  const terminal = activeTerminal.value
  if (terminal === undefined || !terminal.exited) return undefined
  return terminals.exitCodeOf(terminal.terminalId)
})
const exitDismissed = ref<string>()
const exitBannerKey = computed(() => activeTerminal.value === undefined ? "" : `${activeTerminal.value.terminalId}:${exitedCode.value ?? ""}`)
const exitBannerVisible = computed(() => exitedCode.value !== undefined && exitedCode.value !== 0 && exitDismissed.value !== exitBannerKey.value)
function dismissExitBanner(): void {
  exitDismissed.value = exitBannerKey.value
}
const cwd = computed(() => sessions.byId.get(props.sessionId)?.cwd)
const activeDistinctCwd = computed(() => {
  const dir = activeTerminal.value?.cwd?.replace(/\/+$/, "") ?? ""
  const root = cwd.value?.replace(/\/+$/, "") ?? ""
  if (dir === "" || dir === root) return undefined
  if (root !== "" && dir.startsWith(`${root}/`)) return dir.slice(root.length + 1)
  return dir.split("/").slice(-2).join("/")
})
const panel = ref<HTMLElement>()
const views = new Map<string, InstanceType<typeof TerminalView>>()
function bindView(terminalId: string, instance: unknown): void {
  if (instance !== null && instance !== undefined) views.set(terminalId, instance as InstanceType<typeof TerminalView>)
  else views.delete(terminalId)
}
function activeView(): InstanceType<typeof TerminalView> | undefined {
  return active.value === undefined ? undefined : views.get(active.value)
}
const tabMenu = ref<InstanceType<typeof RowActionMenu>>()
const menuTarget = ref<TerminalSummary>()
const opening = ref(false)
const reopening = ref(false)
const error = ref("")
const panelActive = ref(true)
/** The Session this panel already gave a first terminal, so closing the last tab leaves it empty. */
let offered: string | undefined
let loadedSession: string | undefined
let needsReload = false
const closing = new Set<string>()
let sessionSeq = 0
const renamingId = ref<string>()
const renameText = ref("")
const renameInput = ref<HTMLInputElement[]>()
const renameComposing = ref(false)
const unseenActivity = ref<Record<string, boolean>>({})
const menuTitle = computed(() => menuTarget.value === undefined ? "" : terminals.aliases[menuTarget.value.terminalId] ?? menuTarget.value.title)

function onTerminalActivity(terminalId: string): void {
  if (terminalId === active.value || unseenActivity.value[terminalId]) return
  unseenActivity.value = { ...unseenActivity.value, [terminalId]: true }
}

function terminalExitCode(terminal: TerminalSummary): number | undefined {
  return terminal.exited ? terminals.exitCodeOf(terminal.terminalId) : undefined
}

watch(active, (terminalId) => {
  if (terminalId !== undefined && unseenActivity.value[terminalId]) {
    const { [terminalId]: _, ...rest } = unseenActivity.value
    unseenActivity.value = rest
  }
})
watch(() => props.sessionId, () => { unseenActivity.value = {} })

function message(cause: unknown): string {
  return cause instanceof Error && cause.message ? cause.message : String(cause)
}

function terminalTitle(terminal: TerminalSummary, index: number): string {
  const alias = terminals.aliases[terminal.terminalId]
  if (alias !== undefined && alias.trim() !== "") return alias
  return list.value.length > 1 ? `${terminal.title} ${index + 1}` : terminal.title
}

function onTablistKeydown(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229 || recentlyComposing() || renamingId.value !== undefined) return
  if (event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) return
  const tabs = list.value
  if (tabs.length < 2) return
  const currentIdx = Math.max(0, tabs.findIndex((terminal) => terminal.terminalId === active.value))
  let nextIdx = -1
  if (event.key === "ArrowRight") nextIdx = (currentIdx + 1) % tabs.length
  else if (event.key === "ArrowLeft") nextIdx = (currentIdx - 1 + tabs.length) % tabs.length
  else if (event.key === "Home") nextIdx = 0
  else if (event.key === "End") nextIdx = tabs.length - 1
  if (nextIdx === -1) return
  event.preventDefault()
  const target = tabs[nextIdx]!
  terminals.activate(props.sessionId, target.terminalId)
  void nextTick(() => {
    const buttons = panel.value?.querySelectorAll<HTMLButtonElement>(".panel-tablist [role='tab']")
    buttons?.[nextIdx]?.focus()
  })
}

function terminalState(terminal: TerminalSummary): "running" | "success" | "danger" | "ended" {
  if (!terminal.exited) return "running"
  const code = terminals.exitCodeOf(terminal.terminalId)
  if (code === undefined) return "ended"
  return code === 0 ? "success" : "danger"
}

function onTerminalExited(terminalId: string, code?: number): void {
  terminals.markExited(props.sessionId, terminalId, code)
}

function startRename(terminal: TerminalSummary): void {
  renamingId.value = terminal.terminalId
  renameText.value = terminals.aliases[terminal.terminalId] ?? terminal.title
  renameComposing.value = false
  void nextTick(() => {
    renameInput.value?.[0]?.focus()
    renameInput.value?.[0]?.select()
  })
}

function commitRename(): void {
  const id = renamingId.value
  if (id === undefined) return
  terminals.rename(id, renameText.value)
  renamingId.value = undefined
  renameText.value = ""
  renameComposing.value = false
}

function cancelRename(): void {
  renamingId.value = undefined
  renameText.value = ""
  renameComposing.value = false
}

function onRenameKeydown(event: KeyboardEvent): void {
  if (event.isComposing || renameComposing.value || event.keyCode === 229 || recentlyComposing()) {
    if (event.key === "Escape") event.stopPropagation()
    return
  }
  if (event.key === "Enter") {
    event.preventDefault()
    commitRename()
  } else if (event.key === "Escape") {
    event.preventDefault()
    event.stopPropagation()
    cancelRename()
  }
}

async function openTerminal(directory = cwd.value): Promise<void> {
  const sessionId = props.sessionId
  const seq = sessionSeq
  if (directory === undefined || opening.value) return
  opening.value = true
  error.value = ""
  try {
    await terminals.open(sessionId, directory)
    if (seq !== sessionSeq || props.sessionId !== sessionId) return
  } catch (cause) {
    if (seq === sessionSeq && props.sessionId === sessionId) error.value = message(cause)
  } finally {
    if (seq === sessionSeq && props.sessionId === sessionId) opening.value = false
  }
}

/** The terminal shortcuts: a new terminal, the next or previous tab, find, focus and close. */
async function takeCommand(): Promise<void> {
  if (panel.value?.isConnected !== true) return
  const command = panes.take(props.sessionId, "terminal")
  if (command === "newTerminal") {
    await openTerminal()
  } else if (command === "nextTerminal" || command === "prevTerminal") {
    const index = list.value.findIndex((terminal) => terminal.terminalId === active.value)
    const next = list.value[(index + (command === "nextTerminal" ? 1 : -1) + list.value.length) % list.value.length]
    if (next !== undefined) terminals.activate(props.sessionId, next.terminalId)
  } else if (command === "findInTerminal" || command === "focusTerminal") {
    await nextTick()
    if (command === "findInTerminal") activeView()?.openFind()
    else activeView()?.focus()
  } else if (command === "closeTerminal") {
    const current = activeTerminal.value
    if (current !== undefined) await closeTerminal(current.terminalId)
  }
}
watch(() => panes.request, () => { void takeCommand() }, { flush: "post" })

async function closeTerminal(terminalId: string): Promise<void> {
  const sessionId = props.sessionId
  const seq = sessionSeq
  if (closing.has(terminalId)) return
  closing.add(terminalId)
  error.value = ""
  try {
    await terminals.close(sessionId, terminalId)
    if (seq !== sessionSeq || props.sessionId !== sessionId) return
  } catch (cause) {
    if (seq === sessionSeq && props.sessionId === sessionId) error.value = message(cause)
  } finally {
    closing.delete(terminalId)
  }
}

async function loadTerminals(sessionId: string): Promise<void> {
  const seq = sessionSeq
  error.value = ""
  try {
    await terminals.load(sessionId)
  } catch (cause) {
    if (seq === sessionSeq && sessionId === props.sessionId) error.value = message(cause)
    return
  }
  if (seq !== sessionSeq || sessionId !== props.sessionId) return
  if (!panelActive.value) {
    needsReload = true
    return
  }
  loadedSession = sessionId
  if (sessionId !== props.sessionId || offered === sessionId) return
  if (list.value.length === 0) {
    if (cwd.value === undefined) return
    offered = sessionId
    await openTerminal()
  } else {
    offered = sessionId
  }
}

watch(() => props.sessionId, () => {
  ++sessionSeq
  loadedSession = undefined
  needsReload = false
  exitDismissed.value = undefined
  error.value = ""
  opening.value = false
  reopening.value = false
  cancelRename()
})

watch(cwd, (dir) => {
  if (dir === undefined || connection.phase !== "connected") return
  if (loadedSession !== props.sessionId || offered === props.sessionId) return
  if (list.value.length === 0 && !opening.value) {
    if (!panelActive.value) {
      needsReload = true
      return
    }
    offered = props.sessionId
    void openTerminal()
  }
})

watch(() => [props.sessionId, connection.phase === "connected"] as const, ([sessionId, ready]) => {
  if (!ready) return
  if (!panelActive.value) {
    needsReload = true
    return
  }
  void loadTerminals(sessionId)
}, { immediate: true })

async function reopenTerminal(target?: TerminalSummary): Promise<void> {
  const sessionId = props.sessionId
  const seq = sessionSeq
  const current = target ?? activeTerminal.value
  if (current === undefined || !current.exited || reopening.value) return
  reopening.value = true
  const directory = current.cwd !== "" ? current.cwd : cwd.value
  error.value = ""
  try {
    await terminals.close(sessionId, current.terminalId)
    if (seq !== sessionSeq || props.sessionId !== sessionId) return
    await openTerminal(directory)
  } catch (cause) {
    if (seq === sessionSeq && props.sessionId === sessionId) error.value = message(cause)
  } finally {
    if (seq === sessionSeq && props.sessionId === sessionId) reopening.value = false
  }
}

function recentOutput(): string {
  return activeView()?.recentOutput(40) ?? ""
}

function sendOutputToAi(): void {
  const output = stripAnsi(recentOutput())
  if (output === "") {
    toast.push({ tone: "info", title: t("terminal.noOutput") })
    return
  }
  const longest = Math.max(2, ...[...output.matchAll(/`+/g)].map((match) => match[0].length))
  const fence = "`".repeat(longest + 1)
  ui.requestComposerInsert(props.sessionId, `${fence}text\n${output}\n${fence}`)
}

const DIAGNOSE_LINES = 80
const TRAILING_PROMPT = /^[^\s]*[$#%❯➜>]\s*$/
const COMMAND_PROMPT = /^(?:[^\s]*[$#%❯➜]\s+\S|PS\s+[^>]+>\s+\S)/
const ERROR_START = /(?:^|\b)(?:FAIL|ERROR|error\[|Traceback|Exception|panic:|FATAL)\b/

/** Up to the last 80 non-empty lines, trimmed to the failing command or from the first error onward. */
function diagnosisOutput(): string {
  const raw = stripAnsi(activeView()?.recentOutput(160) ?? "")
  const lines = raw.split(/\r?\n/).map((line) => line.replace(/\r/g, "")).filter((line) => line.trim() !== "")
  if (lines.length > 0 && TRAILING_PROMPT.test(lines[lines.length - 1]!)) lines.pop()
  const tail = lines.slice(-DIAGNOSE_LINES)
  for (let index = tail.length - 2; index >= 0; index--) {
    if (COMMAND_PROMPT.test(tail[index]!)) return tail.slice(index).join("\n")
  }
  const errorIndex = tail.findIndex((line) => ERROR_START.test(line))
  if (errorIndex >= 0) return tail.slice(Math.max(0, errorIndex - 3)).join("\n")
  return tail.join("\n")
}

/** Sends the active terminal's latest output (ANSI stripped) to the composer with a diagnosis prompt. */
function diagnoseWithAi(): void {
  const output = diagnosisOutput()
  if (output.trim() === "") {
    toast.push({ tone: "info", title: t("terminal.noOutput") })
    return
  }
  const longest = Math.max(2, ...[...output.matchAll(/`+/g)].map((match) => match[0].length))
  const fence = "`".repeat(longest + 1)
  ui.requestComposerInsert(props.sessionId, t("terminal.diagnoseOutputPrompt", { output: `${fence}text\n${output}\n${fence}` }))
}

async function copyOutput(): Promise<void> {
  const output = recentOutput()
  if (output === "") {
    toast.push({ tone: "info", title: t("terminal.noOutput") })
    return
  }
  try {
    await copyText(shown.value(output))
    toast.push({ tone: "success", title: t("terminal.outputCopied") })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

function openTabMenu(event: MouseEvent, terminal: TerminalSummary): void {
  menuTarget.value = terminal
  void tabMenu.value?.open(event)
}

async function closeOtherTerminals(keepId: string): Promise<void> {
  const sessionId = props.sessionId
  const seq = sessionSeq
  const targets = [...list.value]
  for (const terminal of targets) {
    if (seq !== sessionSeq || props.sessionId !== sessionId) return
    if (terminal.terminalId !== keepId) await closeTerminal(terminal.terminalId)
    if (seq !== sessionSeq || props.sessionId !== sessionId) return
  }
  if (seq === sessionSeq && props.sessionId === sessionId && list.value.some((terminal) => terminal.terminalId === keepId)) terminals.activate(sessionId, keepId)
}

async function copyCwd(terminal: TerminalSummary): Promise<void> {
  const directory = terminal.cwd !== "" ? terminal.cwd : cwd.value
  if (directory === undefined || directory === "") return
  try {
    await copyText(directory)
    toast.push({ tone: "success", title: t("terminal.cwdCopied"), description: directory })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

function newTerminalHere(terminal: TerminalSummary): void {
  const directory = terminal.cwd !== "" ? terminal.cwd : cwd.value
  void openTerminal(directory)
}

onMounted(() => {
  panelActive.value = true
  void takeCommand()
})
onActivated(() => {
  panelActive.value = true
  if (needsReload && connection.phase === "connected") {
    needsReload = false
    void loadTerminals(props.sessionId)
  }
  void nextTick(takeCommand)
})
onDeactivated(() => {
  panelActive.value = false
  cancelRename()
})
onBeforeUnmount(() => {
  panelActive.value = false
  ++sessionSeq
})
</script>

<template>
  <div ref="panel" class="terminal-panel">
    <RowActionMenu ref="tabMenu" :label="t('terminal.tabActions', { name: menuTitle })">
      <template #trigger />
      <template v-if="menuTarget">
        <button type="button" class="ui-menu-item" @click="startRename(menuTarget)"><Pencil aria-hidden="true" />{{ t("terminal.renameTab") }}</button>
        <button type="button" class="ui-menu-item" @click="closeTerminal(menuTarget.terminalId)"><X aria-hidden="true" />{{ t("terminal.close") }}</button>
        <button type="button" class="ui-menu-item" @click="closeOtherTerminals(menuTarget.terminalId)"><X aria-hidden="true" />{{ t("terminal.closeOthers") }}</button>
        <hr class="ui-menu-separator">
        <button type="button" class="ui-menu-item" :disabled="(menuTarget.cwd !== '' ? menuTarget.cwd : cwd) === undefined" @click="copyCwd(menuTarget)"><Copy aria-hidden="true" />{{ t("terminal.copyCwd") }}</button>
        <button type="button" class="ui-menu-item" :disabled="(menuTarget.cwd !== '' ? menuTarget.cwd : cwd) === undefined || opening || connection.phase !== 'connected'" @click="newTerminalHere(menuTarget)"><Plus aria-hidden="true" />{{ t("terminal.newSameDir") }}</button>
        <button v-if="menuTarget.exited" type="button" class="ui-menu-item" :disabled="opening || reopening || connection.phase !== 'connected'" @click="reopenTerminal(menuTarget)"><RotateCcw aria-hidden="true" />{{ t("terminal.restart") }}</button>
      </template>
    </RowActionMenu>
    <header class="panel-subtabs">
      <div class="panel-tablist" role="tablist" :aria-label="t('terminal.title')" @keydown="onTablistKeydown">
        <div v-for="(terminal, index) in list" :key="terminal.terminalId" class="panel-tab-wrap" :class="{ 'is-active': terminal.terminalId === active }" @mousedown.middle.prevent @auxclick.middle.prevent="closeTerminal(terminal.terminalId)" @contextmenu.prevent="openTabMenu($event, terminal)">
          <input
            v-if="renamingId === terminal.terminalId"
            ref="renameInput"
            v-model="renameText"
            class="terminal-tab-rename"
            type="text"
            maxlength="80"
            :aria-label="t('terminal.renameTab')"
            @keydown="onRenameKeydown"
            @blur="commitRename"
            @compositionstart="renameComposing = true"
            @compositionend="renameComposing = false"
            @click.stop
            @dblclick.stop
          >
          <button v-else type="button" role="tab" class="panel-tab" :aria-selected="terminal.terminalId === active" :data-ended="terminal.exited" :title="terminal.cwd" @click="terminals.activate(sessionId, terminal.terminalId)" @dblclick.prevent.stop="startRename(terminal)">
            <span class="terminal-tab-dot" :data-state="terminalState(terminal)" :data-activity="unseenActivity[terminal.terminalId] && terminal.terminalId !== active ? '' : undefined" aria-hidden="true" />
            <SquareTerminal :size="14" aria-hidden="true" />
            <span class="panel-tab-title">{{ terminalTitle(terminal, index) }}</span>
            <span v-if="terminalExitCode(terminal) !== undefined && terminalExitCode(terminal) !== 0" class="terminal-tab-exit" :title="t('terminal.exitAbnormal', { code: terminalExitCode(terminal) })">{{ terminalExitCode(terminal) }}</span>
          </button>
          <button type="button" class="panel-tab-close" :aria-label="t('terminal.close')" @click="closeTerminal(terminal.terminalId)"><X :size="12" aria-hidden="true" /></button>
        </div>
      </div>
      <div class="panel-tab-actions">
        <button
          v-if="activeTerminal && activeDistinctCwd"
          type="button"
          class="terminal-cwd-pill"
          :aria-label="t('terminal.cwdDiffers', { cwd: activeTerminal.cwd })"
          v-tooltip="t('terminal.cwdDiffers', { cwd: activeTerminal.cwd })"
          @click="copyCwd(activeTerminal)"
        >
          <Folder :size="11" aria-hidden="true" />
          <span>{{ activeDistinctCwd }}</span>
        </button>
        <button v-if="activeTerminal?.exited" type="button" class="ui-button terminal-reopen" data-variant="secondary" data-size="xs" :disabled="opening || reopening || cwd === undefined || connection.phase !== 'connected'" @click="reopenTerminal()"><RotateCcw aria-hidden="true" />{{ t("terminal.reopen") }}</button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :disabled="active === undefined" :aria-label="t('terminal.diagnoseWithAi')" v-tooltip="t('terminal.diagnoseWithAi')" @click="diagnoseWithAi">
          <Sparkles aria-hidden="true" />
        </button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :disabled="active === undefined" :aria-label="t('terminal.sendOutputToAi')" v-tooltip="t('terminal.sendOutputToAi')" @click="sendOutputToAi">
          <MessageSquarePlus aria-hidden="true" />
        </button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :disabled="active === undefined" :aria-label="t('terminal.copyOutput')" v-tooltip="t('terminal.copyOutput')" @click="copyOutput">
          <Copy aria-hidden="true" />
        </button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :disabled="active === undefined" :aria-label="t('terminal.search')" v-tooltip="withKeys(t('terminal.search'), 'findInSession')" @click="activeView()?.openFind()">
          <Search aria-hidden="true" />
        </button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :disabled="active === undefined" :aria-label="t('terminal.clear')" v-tooltip="t('terminal.clear')" @click="activeView()?.clear()">
          <Eraser aria-hidden="true" />
        </button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :disabled="opening || cwd === undefined || connection.phase !== 'connected'" :aria-label="t('terminal.new')" v-tooltip="withKeys(t('terminal.new'), 'newTerminal')" @click="openTerminal()">
          <Plus aria-hidden="true" />
        </button>
      </div>
    </header>
    <p v-if="error" class="ui-banner terminal-error" data-tone="danger" role="alert">{{ error }}</p>
    <template v-if="list.length > 0">
      <TerminalView
        v-for="terminal in list"
        :key="terminal.terminalId"
        v-show="terminal.terminalId === active"
        :ref="(el) => bindView(terminal.terminalId, el)"
        :terminal-id="terminal.terminalId"
        :session-id="sessionId"
        :visible="terminal.terminalId === active"
        :panel-active="panelActive"
        @exited="onTerminalExited"
        @gone="terminals.forget(sessionId, $event)"
        @restart="reopenTerminal()"
        @activity="onTerminalActivity"
      />
    </template>
    <div v-else-if="!opening" class="terminal-empty">
      <button type="button" class="ui-button" data-variant="secondary" data-size="sm" :disabled="cwd === undefined || connection.phase !== 'connected'" @click="openTerminal()"><Plus aria-hidden="true" />{{ t("terminal.new") }}</button>
    </div>
    <div v-if="exitBannerVisible" class="terminal-exit-banner" role="status">
      <span class="terminal-exit-text"><TriangleAlert :size="14" aria-hidden="true" />{{ t("terminal.exitAbnormal", { code: exitedCode }) }}</span>
      <button type="button" class="ui-button" data-variant="secondary" data-size="xs" :disabled="opening || reopening || cwd === undefined || connection.phase !== 'connected'" @click="reopenTerminal()"><RotateCcw aria-hidden="true" />{{ t("terminal.restart") }}</button>
      <button type="button" class="ui-button terminal-exit-diagnose" data-variant="primary" data-size="xs" @click="diagnoseWithAi"><Sparkles aria-hidden="true" />{{ t("terminal.oneClickDiagnose") }}</button>
      <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('common.close')" v-tooltip="t('common.close')" @click="dismissExitBanner"><X aria-hidden="true" /></button>
    </div>
  </div>
</template>

<style scoped>
.terminal-panel { display: flex; min-width: 0; min-height: 0; flex-direction: column; background: var(--background); }
.terminal-error { margin: var(--space-2) var(--space-3) 0; }
.terminal-empty { display: flex; flex: 1; align-items: center; justify-content: center; }
.terminal-exit-banner { display: flex; min-width: 0; flex: none; align-items: center; gap: var(--space-2); margin: 0 var(--space-2) var(--space-2); padding: var(--space-2) var(--space-2) var(--space-2) var(--space-3); border: 1px solid color-mix(in oklab, var(--warning) 38%, var(--border)); border-radius: var(--control-md-radius); background: linear-gradient(120deg, var(--warning-soft), var(--primary-soft) 90%), var(--card); font-size: var(--text-sm); }
.terminal-exit-text { display: inline-flex; min-width: 0; flex: 1; align-items: center; gap: var(--space-1); color: color-mix(in oklab, var(--warning) 72%, var(--foreground)); font-weight: var(--weight-medium); }
.terminal-exit-text > svg { flex: none; }
.terminal-exit-diagnose { flex: none; gap: 5px; }
.terminal-tab-dot { width: 6px; height: 6px; flex: none; border-radius: 50%; background: var(--muted-foreground); }
.terminal-tab-dot[data-state="running"] { background: var(--primary); }
.terminal-tab-dot[data-activity] { box-shadow: 0 0 0 2px color-mix(in oklab, var(--primary) 35%, transparent); }
.terminal-tab-dot[data-state="success"] { background: var(--success); }
.terminal-tab-dot[data-state="danger"] { background: var(--danger); }
.terminal-tab-exit { flex: none; padding: 0 4px; border-radius: var(--radius-pill); background: color-mix(in oklab, var(--danger) 14%, transparent); color: var(--danger); font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; line-height: 1.4; }
.terminal-tab-rename { width: 120px; height: 28px; margin: 0 2px 0 4px; padding: 0 6px; border: 1px solid var(--border); border-radius: var(--control-sm-radius); background: var(--muted); color: var(--foreground); font: inherit; font-size: var(--text-sm); outline: none; }
.terminal-tab-rename:focus-visible { border-color: var(--primary); box-shadow: var(--focus-ring); }
.terminal-cwd-pill { display: inline-flex; min-width: 0; max-width: 140px; height: 22px; flex: 0 1 auto; align-items: center; gap: 4px; padding: 0 7px; border: 1px solid var(--border); border-radius: var(--radius-pill); background: var(--muted); color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-2xs); cursor: pointer; transition: color var(--duration-hover) ease, border-color var(--duration-hover) ease; }
.terminal-cwd-pill > svg { flex: none; }
.terminal-cwd-pill > span { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.terminal-cwd-pill:hover { border-color: color-mix(in oklab, var(--primary) 40%, var(--border)); color: var(--foreground); }
.terminal-cwd-pill:focus-visible { outline: none; box-shadow: var(--focus-ring); }
</style>
