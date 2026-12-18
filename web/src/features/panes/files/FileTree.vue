<script setup lang="ts">
import { computed, nextTick, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { AtSign, ChevronRight, ChevronsDownUp, Copy, FileText, Folder, FolderOpen, LoaderCircle, RefreshCw } from "lucide-vue-next"
import { copyText } from "../../../clipboard"
import { fileLink } from "../../../mentions"
import { useFilesStore } from "../../../stores/files"
import { useGitStore } from "../../../stores/git"
import { useToastStore } from "../../../stores/toast"
import { useUiStore } from "../../../stores/ui"
import { workspaceName } from "../../../stores/sessions"
import FileContextMenu from "./FileContextMenu.vue"

/**
 * The Session's workspace as a tree: a folder opens in place, a file opens in the
 * file view (a double click keeps its tab). Folders are read when first opened.
 * A right click on either opens what else can be done with it; the row's hover
 * actions reference it in the message or copy its relative path.
 */
const props = defineProps<{ sessionId: string; root: string; activePath?: string }>()
const emit = defineEmits<{ opened: [] }>()
const { t } = useI18n()
const files = useFilesStore()
const git = useGitStore()
const ui = useUiStore()
const toast = useToastStore()
const menu = ref<InstanceType<typeof FileContextMenu>>()
const list = ref<HTMLElement>()

type ChangeKind = "modified" | "added" | "deleted" | "renamed"
type ChangeMark = { kind: ChangeKind; label: string }
type RowBase = { key: string; path: string; name: string; depth: number }
type Row =
  | (RowBase & { kind: "file"; change?: ChangeMark })
  | (RowBase & { kind: "folder"; open: boolean; folderChange?: ChangeKind })
  | (RowBase & { kind: "loading" })
  | (RowBase & { kind: "error"; message: string })
  | (RowBase & { kind: "more" })
type InteractiveRow = Extract<Row, { kind: "file" | "folder" }>

function changeKind(status: string): ChangeKind {
  if (status === "D") return "deleted"
  if (status === "R" || status === "C") return "renamed"
  if (status === "A" || status === "?" || status === "U") return "added"
  return "modified"
}

function changeLabel(status: string): string {
  if (status === "?") return "U"
  if (status === "C") return "R"
  return status
}

const CHANGE_RANK: Record<ChangeKind, number> = { modified: 0, added: 1, renamed: 2, deleted: 3 }

/** Which ancestor folders hold a changed file, with the strongest change kind below each. */
function folderChangesOf(changes: Readonly<Record<string, string>>): Map<string, ChangeKind> {
  const result = new Map<string, ChangeKind>()
  for (const [path, status] of Object.entries(changes)) {
    const kind = changeKind(status)
    let slash = path.indexOf("/")
    while (slash !== -1) {
      const folder = path.slice(0, slash)
      const previous = result.get(folder)
      if (previous === undefined || CHANGE_RANK[kind] > CHANGE_RANK[previous]) result.set(folder, kind)
      slash = path.indexOf("/", slash + 1)
    }
  }
  return result
}

const rows = computed<Row[]>(() => {
  const folders = files.folders[props.sessionId] ?? {}
  const open = new Set(files.expanded[props.sessionId] ?? [])
  const found: Row[] = []
  const walk = (folder: string, depth: number): void => {
    const read = folders[folder]
    if (read?.error !== undefined) {
      found.push({ key: `${folder}\0error`, path: folder, name: "", depth, kind: "error", message: read.error })
      return
    }
    if (read?.listing === undefined) {
      found.push({ key: `${folder}\0loading`, path: folder, name: "", depth, kind: "loading" })
      return
    }
    for (const entry of read.listing.entries) {
      const path = folder === "" ? entry.name : `${folder}/${entry.name}`
      if (!entry.dir) {
        found.push({ key: path, path, name: entry.name, depth, kind: "file" })
        continue
      }
      const expanded = open.has(path)
      found.push({ key: path, path, name: entry.name, depth, kind: "folder", open: expanded })
      if (expanded) walk(path, depth + 1)
    }
    if (read.listing.truncated) found.push({ key: `${folder}\0more`, path: folder, name: "", depth, kind: "more" })
  }
  walk("", 0)
  const changes = git.changesFor(props.root)
  if (changes === undefined) return found
  const foldersWithChanges = folderChangesOf(changes)
  return found.map((row) => {
    if (row.kind === "file") {
      const status = changes[row.path]
      return status === undefined ? row : { ...row, change: { kind: changeKind(status), label: changeLabel(status) } }
    }
    if (row.kind === "folder") {
      const folderChange = foldersWithChanges.get(row.path)
      return folderChange === undefined ? row : { ...row, folderChange }
    }
    return row
  })
})
const loading = computed(() => files.folders[props.sessionId]?.[""] === undefined)

watch(() => props.sessionId, (sessionId) => {
  if (files.folders[sessionId]?.[""] === undefined) void files.readFolder(sessionId, "")
}, { immediate: true })

const requestedChanges = new Set<string>()

/** Reads Git changes on demand (again when `force`), silently leaving non-Git folders uncolored. */
async function loadGitChanges(root: string, force = false): Promise<void> {
  if (!git.changesAvailable || root === "" || (!force && git.changesFor(root) !== undefined) || requestedChanges.has(root)) return
  requestedChanges.add(root)
  try {
    await git.changes(root)
  } catch {
    // Non-Git folders and transient failures keep the tree plain.
  } finally {
    requestedChanges.delete(root)
  }
}

watch(
  () => [props.sessionId, props.root, git.changesAvailable] as const,
  ([, root, available]) => {
    if (available) void loadGitChanges(root)
  },
  { immediate: true },
)
watch(
  () => git.changesFor(props.root),
  (changes) => {
    if (changes === undefined && git.changesAvailable && props.root !== "") void loadGitChanges(props.root)
  },
)

/** Opens the folders above `activePath` and scrolls its row into view. */
async function revealActive(path: string | undefined): Promise<void> {
  const sessionId = props.sessionId
  if (path !== undefined && path !== "") {
    const parts = path.split("/")
    parts.pop()
    const ancestors: string[] = []
    let folder = ""
    for (const part of parts) {
      folder = folder === "" ? part : `${folder}/${part}`
      ancestors.push(folder)
    }
    if (ancestors.length > 0) {
      const open = files.expanded[sessionId] ?? []
      const missing = ancestors.filter((ancestor) => !open.includes(ancestor))
      if (missing.length > 0) files.expanded = { ...files.expanded, [sessionId]: [...open, ...missing] }
      for (const ancestor of ancestors) {
        if (files.folders[sessionId]?.[ancestor] === undefined) await files.readFolder(sessionId, ancestor)
      }
    }
  }
  await nextTick()
  if (props.sessionId !== sessionId || props.activePath !== path) return
  list.value?.querySelector?.<HTMLElement>('.file-tree-row[aria-current="true"]')?.scrollIntoView?.({ block: "nearest" })
}
watch(() => [props.sessionId, props.activePath] as const, ([, path]) => { void revealActive(path) }, { immediate: true })

async function refresh(): Promise<void> {
  await Promise.all([files.refreshTree(props.sessionId), loadGitChanges(props.root, true)])
}

function openMenu(event: MouseEvent, row: Row): void {
  menu.value?.open(event, { path: `${props.root.replace(/\/+$/, "")}/${row.path}`, label: row.path, dir: row.kind === "folder" })
}

async function openFile(path: string, keep: boolean): Promise<void> {
  try {
    if (await files.open(props.sessionId, path, undefined, keep)) emit("opened")
  } catch (cause) {
    toast.push({ tone: "danger", title: t("chat.openFailed"), description: cause instanceof Error ? cause.message : String(cause) })
  }
}

function isInteractive(row: Row): row is InteractiveRow {
  return row.kind === "file" || row.kind === "folder"
}

/** The row that takes Tab focus: the last focused one, or the first interactive row. */
const focusedKey = ref<string>()
const rovingKey = computed(() => {
  const focused = focusedKey.value
  if (focused !== undefined && rows.value.some((row) => isInteractive(row) && row.key === focused)) return focused
  return rows.value.find(isInteractive)?.key
})

function rowButtons(): HTMLButtonElement[] {
  const element = list.value
  if (element === undefined) return []
  return [...element.querySelectorAll<HTMLButtonElement>(".file-tree-row")]
}

function focusRow(key: string): void {
  focusedKey.value = key
  const button = rowButtons().find((candidate) => candidate.dataset.treeKey === key)
  if (button === undefined) return
  button.focus()
  button.scrollIntoView?.({ block: "nearest" })
}

function activateRow(row: InteractiveRow): void {
  if (row.kind === "folder") void files.toggleFolder(props.sessionId, row.path)
  else void openFile(row.path, false)
}

function onRowKeydown(event: KeyboardEvent, row: Row): void {
  if (!isInteractive(row) || event.altKey || event.ctrlKey || event.metaKey) return
  const interactive = rows.value.filter(isInteractive)
  const current = interactive.findIndex((candidate) => candidate.key === row.key)
  if (current === -1) return
  switch (event.key) {
    case "ArrowDown": {
      event.preventDefault()
      const next = interactive[Math.min(interactive.length - 1, current + 1)]
      if (next !== undefined) focusRow(next.key)
      break
    }
    case "ArrowUp": {
      event.preventDefault()
      const next = interactive[Math.max(0, current - 1)]
      if (next !== undefined) focusRow(next.key)
      break
    }
    case "Home": {
      event.preventDefault()
      const first = interactive[0]
      if (first !== undefined) focusRow(first.key)
      break
    }
    case "End": {
      event.preventDefault()
      const last = interactive[interactive.length - 1]
      if (last !== undefined) focusRow(last.key)
      break
    }
    case "ArrowRight": {
      if (row.kind !== "folder") break
      event.preventDefault()
      if (!row.open) {
        void files.toggleFolder(props.sessionId, row.path)
        break
      }
      const index = rows.value.findIndex((candidate) => candidate.key === row.key)
      const next = index === -1 ? undefined : rows.value[index + 1]
      if (next !== undefined && isInteractive(next) && next.depth === row.depth + 1) focusRow(next.key)
      break
    }
    case "ArrowLeft": {
      if (row.kind === "folder" && row.open) {
        event.preventDefault()
        void files.toggleFolder(props.sessionId, row.path)
        break
      }
      const slash = row.path.lastIndexOf("/")
      if (slash <= 0) break
      event.preventDefault()
      const parentPath = row.path.slice(0, slash)
      const parent = interactive.find((candidate) => candidate.kind === "folder" && candidate.path === parentPath)
      if (parent !== undefined) focusRow(parent.key)
      break
    }
    case "Enter": {
      event.preventDefault()
      activateRow(row)
      break
    }
  }
}

function absolutePath(path: string): string {
  return `${props.root.replace(/\/+$/, "")}/${path}`
}

function referenceRow(row: Row): void {
  ui.requestComposerInsert(props.sessionId, fileLink(`@${row.path}`, absolutePath(row.path)))
}

async function copyRelative(row: Row): Promise<void> {
  try {
    await copyText(row.path)
    toast.push({ tone: "success", title: t("chat.pathCopied"), description: row.path })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}
</script>

<template>
  <nav class="file-tree" :aria-label="t('files.tree')">
    <div class="file-tree-head">
      <span class="file-tree-root" :title="root">{{ workspaceName(root) }}</span>
      <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('files.collapseTree')" v-tooltip="t('files.collapseTree')" @click="files.collapseTree(sessionId)"><ChevronsDownUp aria-hidden="true" /></button>
      <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('files.refreshTree')" v-tooltip="t('files.refreshTree')" :disabled="loading" @click="refresh"><RefreshCw aria-hidden="true" /></button>
    </div>
    <ul ref="list" class="file-tree-list" role="tree">
      <li v-for="row in rows" :key="row.key" role="none">
        <div v-if="row.kind === 'folder' || row.kind === 'file'" class="file-tree-item" :style="{ '--depth': row.depth }" :data-current="row.kind === 'file' && row.path === activePath ? '' : undefined">
          <button
            v-if="row.kind === 'folder'"
            type="button"
            role="treeitem"
            class="file-tree-row"
            :data-tree-key="row.key"
            :aria-expanded="row.open"
            :tabindex="row.key === rovingKey ? 0 : -1"
            :title="row.path"
            @click="files.toggleFolder(sessionId, row.path)"
            @focus="focusedKey = row.key"
            @keydown="onRowKeydown($event, row)"
            @contextmenu.prevent="openMenu($event, row)"
          >
            <ChevronRight class="file-tree-chevron" :class="{ 'is-open': row.open }" aria-hidden="true" />
            <FolderOpen v-if="row.open" aria-hidden="true" /><Folder v-else aria-hidden="true" />
            <span class="file-tree-name">{{ row.name }}</span>
            <span v-if="row.folderChange" class="file-tree-dot" :data-change="row.folderChange" role="img" :title="t('files.gitChanged')" :aria-label="t('files.gitChanged')" />
          </button>
          <button
            v-else
            type="button"
            role="treeitem"
            class="file-tree-row"
            :data-tree-key="row.key"
            :aria-current="row.path === activePath ? 'true' : undefined"
            :tabindex="row.key === rovingKey ? 0 : -1"
            :title="row.path"
            @click="openFile(row.path, false)"
            @dblclick="openFile(row.path, true)"
            @focus="focusedKey = row.key"
            @keydown="onRowKeydown($event, row)"
            @contextmenu.prevent="openMenu($event, row)"
          >
            <span class="file-tree-chevron" aria-hidden="true" />
            <FileText aria-hidden="true" />
            <span class="file-tree-name" :data-change="row.change?.kind">{{ row.name }}</span>
            <span v-if="row.change" class="file-tree-change" :data-change="row.change.kind" :title="t(`files.change.${row.change.kind}`)" :aria-label="t(`files.change.${row.change.kind}`)">{{ row.change.label }}</span>
          </button>
          <div class="file-tree-actions">
            <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('files.reference')" v-tooltip="t('files.reference')" @click.stop="referenceRow(row)">
              <AtSign aria-hidden="true" />
            </button>
            <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('files.copyRelativePath')" v-tooltip="t('files.copyRelativePath')" @click.stop="copyRelative(row)">
              <Copy aria-hidden="true" />
            </button>
          </div>
        </div>
        <p v-else-if="row.kind === 'loading'" class="file-tree-note" :style="{ '--depth': row.depth }"><LoaderCircle class="is-spinning" aria-hidden="true" />{{ t("common.loading") }}</p>
        <p v-else-if="row.kind === 'error'" class="file-tree-note" data-tone="danger" :style="{ '--depth': row.depth }">{{ row.message }}</p>
        <p v-else class="file-tree-note" :style="{ '--depth': row.depth }">{{ t("files.treeTruncated") }}</p>
      </li>
    </ul>
    <FileContextMenu ref="menu" :session-id="sessionId" />
  </nav>
</template>

<style scoped>
.file-tree { display: flex; min-width: 0; min-height: 0; flex-direction: column; background: var(--background); }
.file-tree-head { display: flex; height: 36px; flex: none; align-items: center; gap: var(--space-1); padding: 0 var(--space-2) 0 var(--space-3); border-bottom: 1px solid var(--border); }
.file-tree-root { min-width: 0; flex: 1; overflow: hidden; color: var(--muted-foreground); font-size: var(--text-xs); font-weight: var(--weight-medium); text-overflow: ellipsis; white-space: nowrap; }
.file-tree-list { min-height: 0; flex: 1; margin: 0; padding: var(--space-1) 0 var(--space-2); overflow: auto; list-style: none; }
.file-tree-item { position: relative; display: flex; min-width: 0; align-items: center; }
.file-tree-item:hover { background: var(--hover); }
.file-tree-item[data-current] { background: var(--muted); }
.file-tree-row { display: flex; width: auto; min-width: 0; flex: 1 1 auto; height: 26px; align-items: center; gap: 6px; padding: 0 var(--space-2) 0 calc(var(--space-2) + var(--depth) * 14px); border: 0; background: transparent; color: var(--foreground); font: inherit; font-size: var(--text-sm); text-align: left; cursor: pointer; }
.file-tree-row:focus-visible { outline: none; background: var(--hover); box-shadow: inset 0 0 0 2px var(--ring); }
.file-tree-row[aria-current="true"] { font-weight: var(--weight-medium); }
.file-tree-row > svg { width: 14px; height: 14px; flex: none; color: var(--muted-foreground); }
.file-tree-name { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.file-tree-name[data-change="modified"] { color: color-mix(in oklab, var(--warning) 62%, var(--foreground)); }
.file-tree-name[data-change="added"] { color: color-mix(in oklab, var(--success) 58%, var(--foreground)); }
.file-tree-name[data-change="deleted"] { color: color-mix(in oklab, var(--danger) 62%, var(--foreground)); }
.file-tree-name[data-change="renamed"] { color: color-mix(in oklab, var(--primary-ink) 72%, var(--foreground)); }
.file-tree-change { flex: none; min-width: 15px; padding: 1px 4px; border-radius: 4px; font-family: var(--font-mono); font-size: var(--text-2xs); font-weight: var(--weight-semibold); line-height: 1.2; text-align: center; }
.file-tree-change[data-change="modified"] { background: var(--warning-soft); color: color-mix(in oklab, var(--warning) 72%, var(--foreground)); }
.file-tree-change[data-change="added"] { background: var(--success-soft); color: color-mix(in oklab, var(--success) 72%, var(--foreground)); }
.file-tree-change[data-change="deleted"] { background: var(--danger-soft); color: color-mix(in oklab, var(--danger) 80%, var(--foreground)); }
.file-tree-change[data-change="renamed"] { background: var(--primary-soft); color: var(--primary-ink); }
.file-tree-dot { width: 6px; height: 6px; flex: none; border-radius: 50%; opacity: .85; }
.file-tree-dot[data-change="modified"] { background: var(--warning); }
.file-tree-dot[data-change="added"] { background: var(--success); }
.file-tree-dot[data-change="deleted"] { background: var(--danger); }
.file-tree-dot[data-change="renamed"] { background: var(--primary-ink); }
.file-tree-actions { display: none; flex: none; align-items: center; gap: 1px; padding-right: var(--space-1); }
.file-tree-item:is(:hover, :focus-within) .file-tree-actions { display: flex; animation: file-tree-actions-in var(--duration-hover) ease; }
@keyframes file-tree-actions-in { from { opacity: 0; transform: translateX(2px); } to { opacity: 1; transform: none; } }
.file-tree-chevron { width: 12px !important; height: 12px !important; flex: none; transition: transform var(--duration-press) var(--ease-out); }
.file-tree-chevron.is-open { transform: rotate(90deg); }
.file-tree-note { display: flex; align-items: center; gap: 6px; margin: 0; padding: 4px var(--space-2) 4px calc(var(--space-2) + 20px + var(--depth) * 14px); color: var(--muted-foreground); font-size: var(--text-xs); }
.file-tree-note[data-tone="danger"] { color: var(--danger); }
.file-tree-note > svg { width: 12px; height: 12px; }
@media (prefers-reduced-motion: reduce) {
  .file-tree-chevron { transition: none; }
  .file-tree-item:is(:hover, :focus-within) .file-tree-actions { animation: none; }
}
</style>
