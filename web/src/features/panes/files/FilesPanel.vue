<script setup lang="ts">
import { computed, nextTick, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ChevronDown, Copy, FileText, FolderSearch, MessageSquarePlus, PanelLeft, Save, Search, X } from "lucide-vue-next"
import { copyText } from "../../../clipboard"
import ConfirmDialog from "../../../components/ConfirmDialog.vue"
import RowActionMenu from "../../../components/RowActionMenu.vue"
import { fileLink } from "../../../mentions"
import type { TextMatch } from "../../../rpc/files"
import type { FileCandidate } from "../../../rpc/protocol"
import { useChatStore } from "../../../stores/chat"
import { useConnectionStore } from "../../../stores/connection"
import { useFilesStore, type OpenFile } from "../../../stores/files"
import { useGitStore } from "../../../stores/git"
import { usePanesStore } from "../../../stores/panes"
import { useSessionsStore } from "../../../stores/sessions"
import { useToastStore } from "../../../stores/toast"
import { useUiStore } from "../../../stores/ui"
import WorkspaceFileDialog from "../../../components/WorkspaceFileDialog.vue"
import FileTree from "./FileTree.vue"
import FileViewer from "./FileViewer.vue"

/**
 * The detail panel's file view of a Session: the workspace's file tree, a tab per
 * open file, the active one shown and read again whenever it is shown. A wide
 * panel shows the tree beside the file; a narrow one over it, until a file opens.
 */
const props = defineProps<{ sessionId: string }>()
const { t } = useI18n()
const chat = useChatStore()
const connection = useConnectionStore()
const files = useFilesStore()
const git = useGitStore()
const panes = usePanesStore()
const sessions = useSessionsStore()
const toast = useToastStore()
const ui = useUiStore()
const finder = ref<InstanceType<typeof WorkspaceFileDialog>>()
const confirm = ref<InstanceType<typeof ConfirmDialog>>()
const viewer = ref<InstanceType<typeof FileViewer>>()
const tree = ref<InstanceType<typeof FileTree>>()
const tabMenu = ref<InstanceType<typeof RowActionMenu>>()
const menuTarget = ref<OpenFile>()
const panel = ref<HTMLElement>()
const strip = ref<HTMLElement>()
const list = computed(() => files.bySession[props.sessionId] ?? [])
const current = computed(() => list.value.find((file) => file.path === files.active[props.sessionId]))
const session = computed(() => chat.views[props.sessionId])
const searchable = computed(() => session.value?.methods.includes("session.files.search") === true)
const listable = computed(() => files.supports(props.sessionId, "session.files.list"))
const running = computed(() => session.value?.sessionRunning === true || session.value?.running === true)
const root = computed(() => sessions.byId.get(props.sessionId)?.cwd ?? "")
const dirtyCount = computed(() => list.value.filter((file) => file.draft !== undefined).length)
const savingAll = ref(false)
/** Below this width the tree shows over the file instead of beside it. */
const WIDE_PX = 600
const wide = ref(true)
/** The tree shown over the file on a narrow panel. */
const drawer = ref(false)
const showTree = computed(() => listable.value && (current.value === undefined || (wide.value ? files.tree : drawer.value)))
let observer: ResizeObserver | undefined
let panelActive = true
let staleOnDeactivate = false

function name(path: string): string {
  return path.slice(path.lastIndexOf("/") + 1)
}

/** The folder a tab names beside its file when another open file has the same name. */
function folder(file: OpenFile): string | undefined {
  const own = name(file.path)
  if (list.value.filter((other) => name(other.path) === own).length < 2) return undefined
  const shown = file.view?.relativePath ?? file.path
  const directory = shown.slice(0, Math.max(0, shown.lastIndexOf("/")))
  return name(directory) || undefined
}

function toggleTree(): void {
  if (wide.value) files.tree = !files.tree
  else drawer.value = !drawer.value
}

function search(query: string): Promise<FileCandidate[]> {
  return chat.searchFiles(props.sessionId, query)
}

async function pick(candidate: FileCandidate, line?: number): Promise<void> {
  await show(candidate.absolutePath, line === undefined ? undefined : { line })
}

async function show(path: string, lines?: { line: number }): Promise<void> {
  const sessionId = props.sessionId
  try {
    const opened = await files.open(sessionId, path, lines, true)
    if (!panelActive || props.sessionId !== sessionId) return
    if (opened) drawer.value = false
  } catch (cause) {
    if (!panelActive || props.sessionId !== sessionId) return
    toast.push({ tone: "danger", title: t("chat.openFailed"), description: cause instanceof Error ? cause.message : String(cause) })
  }
}

async function revealFolder(folder: string): Promise<void> {
  if (!listable.value) return
  const base = root.value.replace(/\/+$/, "")
  if (folder.startsWith("/") && folder !== base && !folder.startsWith(`${base}/`)) return
  if (wide.value) files.tree = true
  else drawer.value = true
  const relative = base !== "" && folder === base
    ? ""
    : base !== "" && folder.startsWith(`${base}/`)
      ? folder.slice(base.length + 1)
      : folder.replace(/^\.\//, "")
  await nextTick()
  await tree.value?.revealFolder(relative)
}

function match(found: TextMatch): Promise<void> {
  return show(found.path, { line: found.line })
}

function absolutePath(path: string): string {
  if (path.startsWith("/") || /^[A-Za-z]:[\\/]/.test(path)) return path
  const base = root.value.replace(/\/+$/, "")
  return base === "" ? path : `${base}/${path.replace(/^(\.\/)+/, "")}`
}

function referenceFile(file: { relativePath: string; absolutePath?: string; line?: number }): void {
  const path = file.absolutePath ?? absolutePath(file.relativePath)
  const label = file.line === undefined ? `@${file.relativePath}` : `@${file.relativePath}:${file.line}`
  const target = file.line === undefined ? path : `${path}#L${file.line}`
  ui.requestComposerInsert(props.sessionId, fileLink(label, target))
}

/** Closes a tab, asking first when it has unsaved changes. */
async function close(file: OpenFile): Promise<void> {
  const sessionId = props.sessionId
  if (file.draft !== undefined && !await confirm.value?.open(t("files.discardConfirm", { name: name(file.path) }), { confirmLabel: t("files.discard") })) return
  if (!panelActive || props.sessionId !== sessionId) return
  files.close(sessionId, file.path)
}

async function confirmClose(targets: readonly OpenFile[], sessionId: string): Promise<boolean> {
  for (const file of targets) {
    if (file.draft === undefined) continue
    if (!await confirm.value?.open(t("files.discardConfirm", { name: name(file.path) }), { confirmLabel: t("files.discard") })) return false
    if (!panelActive || props.sessionId !== sessionId) return false
  }
  return true
}

async function closeMany(targets: readonly OpenFile[]): Promise<boolean> {
  const sessionId = props.sessionId
  if (targets.length === 0 || !await confirmClose(targets, sessionId)) return false
  if (!panelActive || props.sessionId !== sessionId) return false
  for (const file of targets) files.close(sessionId, file.path)
  return true
}

async function closeOtherTabs(keep: OpenFile): Promise<void> {
  const sessionId = props.sessionId
  const targets = list.value.filter((file) => file.path !== keep.path)
  if (!await closeMany(targets)) return
  if (!panelActive || props.sessionId !== sessionId) return
  if (list.value.some((file) => file.path === keep.path)) files.activate(sessionId, keep.path)
}

function openTabMenu(event: MouseEvent, file: OpenFile): void {
  menuTarget.value = file
  void tabMenu.value?.open(event)
}

async function copyRelative(file: OpenFile): Promise<void> {
  const relative = file.view?.relativePath ?? file.path
  try {
    await copyText(relative)
    toast.push({ tone: "success", title: t("chat.pathCopied"), description: relative })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

function mentionFile(file: OpenFile): void {
  const relative = file.view?.relativePath ?? file.path
  ui.requestComposerInsert(props.sessionId, fileLink(`@${relative}`, file.path))
}

async function saveAll(): Promise<void> {
  if (savingAll.value) return
  const sessionId = props.sessionId
  // A file already being saved decides its own outcome; this pass leaves it alone.
  const targets = list.value.filter((file) => file.draft !== undefined && !file.saving)
  if (targets.length === 0) return
  savingAll.value = true
  let saved = 0
  let failed = 0
  try {
    for (const file of targets) {
      if (props.sessionId !== sessionId) return
      try {
        if (await files.save(sessionId, file.path)) saved += 1
      } catch {
        failed += 1
      }
    }
  } finally {
    savingAll.value = false
  }
  if (props.sessionId !== sessionId) return
  if (failed > 0) toast.push({ tone: "danger", title: t("files.saveAllFailed", { saved, failed }) })
  else if (saved > 0) toast.push({ tone: "success", title: t("files.saveAllDone", { count: saved }, saved) })
}

function cycleFile(step: 1 | -1): void {
  const tabs = list.value
  if (tabs.length === 0) return
  const index = tabs.findIndex((file) => file.path === files.active[props.sessionId])
  const nextIndex = index === -1 ? (step === 1 ? 0 : tabs.length - 1) : (index + step + tabs.length) % tabs.length
  const next = tabs[nextIndex]
  if (next !== undefined) files.activate(props.sessionId, next.path)
}

function onTabKey(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229 || event.defaultPrevented || event.metaKey || event.ctrlKey || event.altKey) return
  const tabs = list.value
  if (tabs.length === 0) return
  const index = tabs.findIndex((file) => file.path === (files.active[props.sessionId] ?? current.value?.path))
  if (index < 0) return
  let nextIndex = index
  if (event.key === "ArrowRight") nextIndex = (index + 1) % tabs.length
  else if (event.key === "ArrowLeft") nextIndex = (index - 1 + tabs.length) % tabs.length
  else if (event.key === "Home") nextIndex = 0
  else if (event.key === "End") nextIndex = tabs.length - 1
  else return
  event.preventDefault?.()
  const next = tabs[nextIndex]!
  files.activate(props.sessionId, next.path)
  void nextTick(() => {
    const element = strip.value
    if (element === undefined || typeof element.querySelectorAll !== "function") return
    element.querySelectorAll<HTMLElement>('[role="tab"]')[nextIndex]?.focus?.()
  })
}

function revealCurrent(): void {
  const file = current.value
  if (file === undefined || !listable.value) return
  const absolute = absolutePath(file.path)
  const folder = absolute.replace(/[\\/][^\\/]*$/, "") || "/"
  void revealFolder(folder)
}

watch(() => props.sessionId, (sessionId) => { void files.restore(sessionId) }, { immediate: true })
/** The file view's shortcuts: show or hide the file tree, or go to a file; one sent before the view showed runs once it is mounted. */
function takeCommand(): void {
  if (panel.value?.isConnected !== true) return
  const command = panes.take(props.sessionId, "files")
  if (command === "toggleFileList" && listable.value) toggleTree()
  else if (command === "goToFile" && searchable.value) void finder.value?.open()
  else if (command === "goToSymbol") viewer.value?.openOutline()
  else if (command === "findInFile") viewer.value?.openFind()
  else if (command === "nextFile") cycleFile(1)
  else if (command === "prevFile") cycleFile(-1)
  else if (command === "closeActiveTab" && current.value !== undefined) void close(current.value)
}
watch(() => panes.request, takeCommand, { flush: "post" })
onActivated(() => void nextTick(takeCommand))
watch(() => current.value?.path, async (path) => {
  if (path === undefined) return
  void files.reload(props.sessionId, path)
  await nextTick()
  strip.value?.querySelector(".is-active")?.scrollIntoView({ block: "nearest", inline: "nearest" })
}, { immediate: true })
function refreshAfterRun(): void {
  if (files.bySession[props.sessionId] === undefined) void files.restore(props.sessionId)
  if (current.value !== undefined) void files.reload(props.sessionId, current.value.path)
  if (listable.value && files.folders[props.sessionId] !== undefined) {
    void files.refreshTree(props.sessionId)
    if (git.changesAvailable && root.value !== "") void git.changes(root.value).catch(() => undefined)
  }
}
function recoverAfterReconnect(): void {
  if (files.bySession[props.sessionId] === undefined) {
    void files.restore(props.sessionId)
    return
  }
  for (const file of files.bySession[props.sessionId] ?? []) {
    if (file.error !== undefined) void files.reload(props.sessionId, file.path)
  }
}
watch(() => connection.phase, (phase, before) => {
  if (phase !== "connected" || before === "connected") return
  if (!panelActive) {
    staleOnDeactivate = true
    return
  }
  recoverAfterReconnect()
})
function attachObserver(): void {
  const element = panel.value
  if (observer !== undefined || element === undefined) return
  observer = new ResizeObserver(([entry]) => {
    if (entry === undefined) return
    const width = entry.contentRect.width
    if (width <= 0) return
    wide.value = width >= WIDE_PX
  })
  observer.observe(element)
  const width = element.getBoundingClientRect?.().width ?? element.clientWidth
  if (width > 0) wide.value = width >= WIDE_PX
}
function detachObserver(): void {
  observer?.disconnect()
  observer = undefined
}
// A run may add, change or remove files; read the tree and the shown file again once it ends.
watch(running, (now, before) => {
  if (!before || now) return
  if (!panelActive) {
    staleOnDeactivate = true
    return
  }
  refreshAfterRun()
})
onMounted(() => {
  panelActive = true
  attachObserver()
  takeCommand()
})
onActivated(() => {
  const reactivating = !panelActive
  panelActive = true
  attachObserver()
  if (staleOnDeactivate) {
    staleOnDeactivate = false
    refreshAfterRun()
  } else if (reactivating && current.value !== undefined) {
    void files.reload(props.sessionId, current.value.path)
  }
})
onDeactivated(() => {
  panelActive = false
  detachObserver()
})
onBeforeUnmount(() => {
  panelActive = false
  staleOnDeactivate = false
  detachObserver()
})
</script>

<template>
  <div ref="panel" class="files-panel">
    <ConfirmDialog ref="confirm" />
    <RowActionMenu ref="tabMenu" :label="t('files.tabActions', { name: menuTarget === undefined ? '' : name(menuTarget.path) })">
      <template #trigger />
      <template v-if="menuTarget">
        <button type="button" class="ui-menu-item" @click="close(menuTarget)"><X aria-hidden="true" />{{ t("files.closeTab") }}</button>
        <button type="button" class="ui-menu-item" @click="closeOtherTabs(menuTarget)"><X aria-hidden="true" />{{ t("files.closeOtherTabs") }}</button>
        <button type="button" class="ui-menu-item" @click="closeMany(list)"><X aria-hidden="true" />{{ t("files.closeAllTabs") }}</button>
        <hr class="ui-menu-separator">
        <button type="button" class="ui-menu-item" @click="copyRelative(menuTarget)"><Copy aria-hidden="true" />{{ t("files.copyRelativePath") }}</button>
        <button type="button" class="ui-menu-item" @click="mentionFile(menuTarget)"><MessageSquarePlus aria-hidden="true" />{{ t("files.addToMessage") }}</button>
      </template>
    </RowActionMenu>
    <header class="panel-subtabs">
      <button v-if="listable && current" type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-pressed="showTree" :aria-label="showTree ? t('files.hideTree') : t('files.showTree')" v-tooltip="showTree ? t('files.hideTree') : t('files.showTree')" @click="toggleTree">
        <PanelLeft aria-hidden="true" />
      </button>
      <div ref="strip" class="panel-tablist" role="tablist" :aria-label="t('files.tabs')" @keydown="onTabKey">
        <div v-for="file in list" :key="file.path" class="panel-tab-wrap" :class="{ 'is-active': file.path === current?.path }" @contextmenu.prevent="openTabMenu($event, file)">
          <button
            type="button"
            role="tab"
            class="panel-tab"
            :tabindex="file.path === current?.path ? 0 : -1"
            :aria-selected="file.path === current?.path"
            :data-preview="file.preview"
            :title="file.view?.relativePath ?? file.path"
            @click="files.activate(sessionId, file.path)"
            @dblclick="files.keepOpen(sessionId, file.path)"
            @mousedown.middle.prevent @auxclick.middle.prevent="close(file)"
          >
            <FileText :size="14" aria-hidden="true" />
            <span class="panel-tab-title">{{ name(file.path) }}</span>
            <span v-if="folder(file)" class="panel-tab-detail">{{ folder(file) }}</span>
            <span v-if="file.draft !== undefined" class="panel-tab-dirty" :aria-label="t('files.unsaved')" />
          </button>
          <button type="button" class="panel-tab-close" :aria-label="t('files.close')" @click="close(file)"><X :size="12" aria-hidden="true" /></button>
        </div>
      </div>
      <RowActionMenu v-if="list.length > 1" :label="t('files.tabSwitcher', { count: list.length })">
        <template #trigger="{ open, expanded }">
          <button type="button" class="ui-button files-tab-switcher" data-size="xs" data-variant="ghost" :aria-label="t('files.tabSwitcher', { count: list.length })" aria-haspopup="dialog" :aria-expanded="expanded" v-tooltip="t('files.tabSwitcher', { count: list.length })" @click.stop="open($event.currentTarget as HTMLElement)">
            <FileText aria-hidden="true" /><span>{{ list.length }}</span><ChevronDown aria-hidden="true" />
          </button>
        </template>
        <button v-for="file in list" :key="`switcher:${file.path}`" type="button" class="ui-menu-item" :aria-current="file.path === current?.path ? 'true' : undefined" @click="files.activate(sessionId, file.path)">
          <FileText aria-hidden="true" />
          <span>{{ name(file.path) }}</span>
          <span v-if="folder(file)" class="ui-menu-meta">{{ folder(file) }}</span>
          <span v-if="file.draft !== undefined" class="panel-tab-dirty" :aria-label="t('files.unsaved')" />
        </button>
      </RowActionMenu>
      <button v-if="dirtyCount >= 2" type="button" class="ui-button files-save-all" data-variant="primary" data-size="xs" :disabled="savingAll" :aria-busy="savingAll" @click="saveAll">
        <Save aria-hidden="true" />{{ t("files.saveAll", { count: dirtyCount }) }}
      </button>
      <button v-if="searchable" type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('files.find')" v-tooltip="t('files.find')" @click="finder?.open()">
        <Search aria-hidden="true" />
      </button>
      <button v-if="listable && current" type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('files.revealInTree')" v-tooltip="t('files.revealInTree')" @click="revealCurrent">
        <FolderSearch aria-hidden="true" />
      </button>
    </header>
    <div class="files-body" :data-tree="showTree" :data-layout="wide || !current ? 'side' : 'over'" :data-has-viewer="current !== undefined">
      <FileTree v-if="showTree" ref="tree" class="files-tree" :session-id="sessionId" :root="root" :active-path="current?.view?.relativePath" @opened="drawer = false" />
      <FileViewer v-if="current" ref="viewer" :key="current.path" :session-id="sessionId" :file="current" @reveal-folder="revealFolder" />
      <p v-else-if="!listable" class="panel-empty">{{ t("files.empty") }}</p>
    </div>
    <WorkspaceFileDialog v-if="searchable" ref="finder" :session-id="sessionId" :search="search" :grep="files.supports(sessionId, 'session.files.grep') ? (query) => files.grep(sessionId, query) : undefined" :title="t('files.find')" :root="root" @select="pick" @match="match" @reference="referenceFile" />
  </div>
</template>

<style scoped>
.files-panel { display: flex; min-width: 0; min-height: 0; flex-direction: column; background: var(--background); }
.files-body { position: relative; display: flex; min-width: 0; min-height: 0; flex: 1; }
.files-body > .file-viewer { min-width: 0; flex: 1; }
.files-body > .panel-empty { align-self: center; }
.files-tree { width: 100%; flex: 1; }
.files-body[data-tree="true"][data-layout="side"][data-has-viewer="true"] > .files-tree { width: clamp(180px, 30%, 280px); flex: none; border-right: 1px solid var(--border); }
.files-body[data-layout="over"] > .files-tree { position: absolute; z-index: 3; inset: 0 auto 0 0; width: min(300px, 85%); border-right: 1px solid var(--border); box-shadow: var(--shadow-pop); }
.panel-tab-dirty { width: 7px; height: 7px; flex: none; margin-left: 2px; border-radius: 50%; background: var(--primary); box-shadow: 0 0 0 2px color-mix(in oklab, var(--primary) 18%, transparent); }
.files-tab-switcher { flex: none; gap: 3px; padding: 0 6px; }
.files-tab-switcher > span { font-variant-numeric: tabular-nums; }
.files-tab-switcher > svg:last-child { width: 12px; height: 12px; }
.files-save-all { flex: none; margin-right: var(--space-1); }
</style>
