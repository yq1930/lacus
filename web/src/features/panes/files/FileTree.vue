<script setup lang="ts">
import { computed, nextTick, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { AtSign, ChevronRight, ChevronsDownUp, Copy, FileDiff, FileText, Folder, FolderOpen, LoaderCircle, RefreshCw, Search } from "lucide-vue-next"
import { copyText } from "../../../clipboard"
import { recentlyComposing } from "../../../components/dialog-ime"
import { fileLink } from "../../../mentions"
import { useConnectionStore } from "../../../stores/connection"
import { useFilesStore, type Folder as FolderState } from "../../../stores/files"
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
const connection = useConnectionStore()
const files = useFilesStore()
const git = useGitStore()
const ui = useUiStore()
const toast = useToastStore()
const menu = ref<InstanceType<typeof FileContextMenu>>()
const list = ref<HTMLElement>()
const changedOnly = ref(false)
const changedCollapsed = ref<Record<string, boolean>>({})
const filterOpen = ref(false)
const filterQuery = ref("")
const filterInput = ref<HTMLInputElement>()
const filterComposing = ref(false)
const filterCollapsed = ref<Record<string, boolean>>({})

type ChangeKind = "modified" | "added" | "deleted" | "renamed"
type ChangeMark = { kind: ChangeKind; label: string }
type RowBase = { key: string; path: string; name: string; depth: number }
type Row =
  | (RowBase & { kind: "file"; change?: ChangeMark })
  | (RowBase & { kind: "folder"; open: boolean; folderChange?: ChangeKind; chain: string[] })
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

const changes = computed(() => git.changesFor(props.root))
const changedCount = computed(() => changes.value === undefined ? 0 : Object.keys(changes.value).length)
const filterTerms = computed(() => filterQuery.value.trim().toLowerCase().split(/\s+/).filter(Boolean))

function fuzzyMatch(path: string, terms: readonly string[]): boolean {
  const lower = path.toLowerCase()
  return terms.every((term) => {
    if (lower.includes(term)) return true
    let at = 0
    for (const char of term) {
      at = lower.indexOf(char, at)
      if (at === -1) return false
      at++
    }
    return true
  })
}

function fileRow(path: string, name: string, depth: number, changeMap: Readonly<Record<string, string>> | undefined): Row {
  const status = changeMap?.[path]
  return { key: path, path, name, depth, kind: "file", ...(status === undefined ? {} : { change: { kind: changeKind(status), label: changeLabel(status) } }) }
}

function folderRow(path: string, name: string, depth: number, open: boolean, foldersWithChanges: ReadonlyMap<string, ChangeKind>, chain: string[] = [path]): Row {
  const folderChange = foldersWithChanges.get(path)
  return { key: path, path, name, depth, kind: "folder", open, chain, ...(folderChange === undefined ? {} : { folderChange }) }
}

/** A loaded folder with one folder child compacts that chain into one row, as `a / b / c`. */
function folderChain(folders: Record<string, FolderState>, path: string, name: string): { path: string; name: string; chain: string[] } {
  const chain = [path]
  let current = path
  let label = name
  for (;;) {
    const listing = folders[current]?.listing
    if (listing === undefined || listing.truncated || listing.entries.length !== 1) break
    const only = listing.entries[0]
    if (only === undefined || !only.dir || only.name === "") break
    const child = `${current}/${only.name}`
    if (chain.includes(child)) break
    chain.push(child)
    current = child
    label = `${label} / ${only.name}`
  }
  return { path: current, name: label, chain }
}

function loadedRows(changeMap: Readonly<Record<string, string>> | undefined): Row[] {
  const folders = files.folders[props.sessionId] ?? {}
  const open = new Set(files.expanded[props.sessionId] ?? [])
  const foldersWithChanges = changeMap === undefined ? new Map<string, ChangeKind>() : folderChangesOf(changeMap)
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
        found.push(fileRow(path, entry.name, depth, changeMap))
        continue
      }
      const expanded = open.has(path)
      const combined = folderChain(folders, path, entry.name)
      const chainOpen = expanded && combined.chain.every((folder) => open.has(folder))
      found.push(folderRow(combined.path, combined.name, depth, chainOpen, foldersWithChanges, combined.chain))
      if (chainOpen) walk(combined.path, depth + 1)
    }
    if (read.listing.truncated) found.push({ key: `${folder}\0more`, path: folder, name: "", depth, kind: "more" })
  }
  walk("", 0)
  return found
}

function filteredLoadedRows(changeMap: Readonly<Record<string, string>> | undefined, terms: readonly string[]): Row[] {
  const folders = files.folders[props.sessionId] ?? {}
  const foldersWithChanges = changeMap === undefined ? new Map<string, ChangeKind>() : folderChangesOf(changeMap)
  const root = folders[""]
  if (root?.error !== undefined) return [{ key: "\0error", path: "", name: "", depth: 0, kind: "error", message: root.error }]
  if (root?.listing === undefined) return [{ key: "\0loading", path: "", name: "", depth: 0, kind: "loading" }]
  const walk = (folder: string, depth: number): { rows: Row[]; matched: boolean } => {
    const read = folders[folder]
    if (read?.error !== undefined || read?.listing === undefined) return { rows: [], matched: false }
    const rows: Row[] = []
    let matched = false
    for (const entry of read.listing.entries) {
      const path = folder === "" ? entry.name : `${folder}/${entry.name}`
      if (!entry.dir) {
        if (!fuzzyMatch(path, terms)) continue
        rows.push(fileRow(path, entry.name, depth, changeMap))
        matched = true
        continue
      }
      const child = walk(path, depth + 1)
      const selfMatch = fuzzyMatch(path, terms)
      if (!child.matched && !selfMatch) continue
      matched = true
      const loaded = folders[path]?.listing !== undefined
      const open = loaded && filterCollapsed.value[path] !== true
      rows.push(folderRow(path, entry.name, depth, open, foldersWithChanges))
      if (open) rows.push(...child.rows)
    }
    return { rows, matched }
  }
  return walk("", 0).rows
}

type ChangedNode =
  | { kind: "file"; path: string; name: string }
  | { kind: "folder"; path: string; name: string; children: Map<string, ChangedNode> }

const changedTree = computed<Map<string, ChangedNode>>(() => {
  const root = new Map<string, ChangedNode>()
  const map = changes.value
  if (map === undefined) return root
  for (const path of Object.keys(map)) {
    const parts = path.split("/").filter(Boolean)
    if (parts.length === 0) continue
    let children = root
    let prefix = ""
    for (let index = 0; index < parts.length; index++) {
      const part = parts[index]!
      prefix = prefix === "" ? part : `${prefix}/${part}`
      if (index === parts.length - 1) {
        children.set(part, { kind: "file", path, name: part })
        continue
      }
      let node = children.get(part)
      if (node === undefined || node.kind !== "folder") {
        node = { kind: "folder", path: prefix, name: part, children: new Map() }
        children.set(part, node)
      }
      children = node.children
    }
  }
  return root
})

function changedRows(tree: ReadonlyMap<string, ChangedNode>, terms: readonly string[]): Row[] {
  const changeMap = changes.value
  const foldersWithChanges = changeMap === undefined ? new Map<string, ChangeKind>() : folderChangesOf(changeMap)
  const walk = (children: ReadonlyMap<string, ChangedNode>, depth: number): { rows: Row[]; matched: boolean } => {
    const nodes = [...children.values()].sort((left, right) => Number(left.kind === "file") - Number(right.kind === "file") || left.name.localeCompare(right.name))
    const rows: Row[] = []
    let matched = false
    for (const node of nodes) {
      if (node.kind === "file") {
        if (terms.length > 0 && !fuzzyMatch(node.path, terms)) continue
        rows.push(fileRow(node.path, node.name, depth, changeMap))
        matched = true
        continue
      }
      const child = walk(node.children, depth + 1)
      const selfMatch = terms.length > 0 && fuzzyMatch(node.path, terms)
      if (terms.length > 0 && !child.matched && !selfMatch) continue
      matched = true
      const open = terms.length > 0 ? filterCollapsed.value[node.path] !== true : changedCollapsed.value[node.path] !== true
      rows.push(folderRow(node.path, node.name, depth, open, foldersWithChanges))
      if (open) rows.push(...child.rows)
    }
    return { rows, matched }
  }
  return walk(tree, 0).rows
}

const rows = computed<Row[]>(() => {
  const terms = filterTerms.value
  if (changedOnly.value) return changedRows(changedTree.value, terms)
  return terms.length > 0 ? filteredLoadedRows(changes.value, terms) : loadedRows(changes.value)
})
const loading = computed(() => files.folders[props.sessionId]?.[""] === undefined)

watch([changes, changedCount], ([current, count]) => {
  // An invalidated store drops its map while a mutation reloads it; keep the mode on across that gap.
  if (current === undefined || count !== 0) return
  changedOnly.value = false
  changedCollapsed.value = {}
})
watch(filterQuery, (value) => {
  if (value.trim() === "") filterCollapsed.value = {}
})
watch(() => [props.sessionId, props.root] as const, () => {
  changedOnly.value = false
  changedCollapsed.value = {}
  filterOpen.value = false
  filterQuery.value = ""
  filterCollapsed.value = {}
  filterComposing.value = false
  focusedKey.value = undefined
})
watch(() => props.sessionId, (sessionId) => {
  if (files.folders[sessionId]?.[""] === undefined) void files.readFolder(sessionId, "")
}, { immediate: true })

function closeFilter(): void {
  filterOpen.value = false
  filterQuery.value = ""
  filterCollapsed.value = {}
  filterComposing.value = false
}
function toggleFilter(): void {
  if (filterOpen.value) {
    closeFilter()
    return
  }
  openFilter()
}
function openFilter(): void {
  if (!filterOpen.value) filterOpen.value = true
  void nextTick(() => {
    filterInput.value?.focus()
    filterInput.value?.select()
  })
}
function onTreeKeydown(event: KeyboardEvent): void {
  if (event.defaultPrevented || event.isComposing || event.keyCode === 229) return
  if (event.key !== "/" || event.ctrlKey || event.metaKey || event.altKey) return
  const target = event.target
  if (typeof Element !== "undefined" && target instanceof Element && target.closest("input, textarea, select, [contenteditable='true']") !== null) return
  event.preventDefault()
  event.stopPropagation()
  openFilter()
}
function toggleChangedOnly(): void {
  if (changedCount.value === 0) return
  changedOnly.value = !changedOnly.value
  filterCollapsed.value = {}
}
function collapseAll(): void {
  if (filterTerms.value.length > 0) {
    const next = { ...filterCollapsed.value }
    for (const row of rows.value) if (row.kind === "folder") next[row.path] = true
    filterCollapsed.value = next
    return
  }
  if (changedOnly.value) {
    const next = { ...changedCollapsed.value }
    const walk = (children: ReadonlyMap<string, ChangedNode>): void => {
      for (const node of children.values()) {
        if (node.kind !== "folder") continue
        next[node.path] = true
        walk(node.children)
      }
    }
    walk(changedTree.value)
    changedCollapsed.value = next
    return
  }
  void files.collapseTree(props.sessionId)
}
function onFilterKeydown(event: KeyboardEvent): void {
  if (event.isComposing || filterComposing.value || event.keyCode === 229 || recentlyComposing()) return
  if (event.key === "Escape") {
    event.preventDefault()
    event.stopPropagation()
    if (filterQuery.value !== "") filterQuery.value = ""
    else closeFilter()
    return
  }
  if (event.key === "ArrowDown") {
    event.preventDefault()
    event.stopPropagation()
    const target = rows.value.find(isInteractive)
    if (target !== undefined) {
      focusedKey.value = target.key
      void nextTick(() => focusRow(target.key))
    }
  }
}

const requestedChanges = new Set<string>()
let revealSeq = 0
let unmounted = false
let treeActive = false
let staleGitChanges = false
let staleFolders = false
function recoverFailedFolders(): void {
  const sessionFolders = files.folders[props.sessionId]
  if (sessionFolders?.[""] === undefined) {
    void files.readFolder(props.sessionId, "")
  }
  if (sessionFolders !== undefined) {
    for (const [folderPath, folder] of Object.entries(sessionFolders)) {
      if (folder.error !== undefined) void files.readFolder(props.sessionId, folderPath)
    }
  }
}
watch(() => connection.phase, (phase, before) => {
  if (phase !== "connected" || before === "connected") return
  if (!treeActive) {
    staleFolders = true
    return
  }
  recoverFailedFolders()
})
onMounted(() => {
  treeActive = true
  if (git.changesAvailable && props.root !== "" && git.changesFor(props.root) === undefined) {
    void loadGitChanges(props.root)
  }
})
onActivated(() => {
  treeActive = true
  if (staleFolders) {
    staleFolders = false
    recoverFailedFolders()
  }
  if (staleGitChanges) {
    staleGitChanges = false
    if (git.changesAvailable && props.root !== "" && git.changesFor(props.root) === undefined) {
      void loadGitChanges(props.root)
    }
  }
})
onDeactivated(() => {
  treeActive = false
})
onBeforeUnmount(() => {
  unmounted = true
  treeActive = false
})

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

const changesRevision = computed(() => {
  const root = props.root
  return root === "" ? 0 : git.changesRevision[root.replace(/\\/g, "/").replace(/\/+$/, "")] ?? 0
})

watch(
  () => [props.sessionId, props.root, git.changesAvailable] as const,
  ([, root, available]) => {
    if (!available || root === "") return
    if (!treeActive) {
      staleGitChanges = true
      return
    }
    void loadGitChanges(root)
  },
)
watch(
  () => [git.changesFor(props.root), changesRevision.value] as const,
  ([changes]) => {
    if (changes === undefined && git.changesAvailable && props.root !== "") {
      if (!treeActive) {
        staleGitChanges = true
        return
      }
      void loadGitChanges(props.root)
    }
  },
)

/** Opens the folders above `activePath` and scrolls its row into view. */
async function revealActive(path: string | undefined): Promise<void> {
  const sessionId = props.sessionId
  if (path !== undefined && path !== "" && !changedOnly.value && filterQuery.value.trim() === "") {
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

/** Opens `folder` and the folders above it, reads what is missing, and scrolls it into view. */
async function revealFolder(folder: string): Promise<void> {
  const sessionId = props.sessionId
  const seq = ++revealSeq
  const cleaned = folder.replace(/\\/g, "/").replace(/^\.\//, "").replace(/\/+$/, "")
  if (changedOnly.value) changedOnly.value = false
  if (filterQuery.value.trim() !== "") {
    filterOpen.value = false
    filterQuery.value = ""
    filterCollapsed.value = {}
    filterComposing.value = false
  }
  if (cleaned !== "") {
    const parts = cleaned.split("/").filter(Boolean)
    const ancestors = parts.map((_, index) => parts.slice(0, index + 1).join("/"))
    const open = files.expanded[sessionId] ?? []
    const missing = ancestors.filter((ancestor) => !open.includes(ancestor))
    if (missing.length > 0) files.expanded = { ...files.expanded, [sessionId]: [...open, ...missing] }
    for (const ancestor of ancestors) {
      if (files.folders[sessionId]?.[ancestor]?.listing === undefined) await files.readFolder(sessionId, ancestor)
      if (seq !== revealSeq || props.sessionId !== sessionId) return
    }
  }
  await nextTick()
  if (seq !== revealSeq || props.sessionId !== sessionId) return
  if (cleaned === "") {
    list.value?.querySelector?.<HTMLElement>('.file-tree-row[aria-current="true"]')?.scrollIntoView?.({ block: "nearest" })
    return
  }
  const rows = list.value === undefined ? [] : [...list.value.querySelectorAll<HTMLElement>(".file-tree-row")]
  rows.find((row) => row.dataset.treeKey === cleaned || (row.dataset.treeChain !== undefined && row.dataset.treeChain.includes(JSON.stringify(cleaned))))?.scrollIntoView?.({ block: "nearest" })
}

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
  if (row.kind === "folder") toggleFolder(row)
  else void openFile(row.path, false)
}

function toggleFolder(row: Extract<Row, { kind: "folder" }>): void {
  if (filterQuery.value.trim() !== "") {
    if (!changedOnly.value && files.folders[props.sessionId]?.[row.path]?.listing === undefined) {
      void files.readFolder(props.sessionId, row.path)
      filterCollapsed.value = { ...filterCollapsed.value, [row.path]: false }
      return
    }
    filterCollapsed.value = { ...filterCollapsed.value, [row.path]: filterCollapsed.value[row.path] !== true }
    return
  }
  if (changedOnly.value) {
    changedCollapsed.value = { ...changedCollapsed.value, [row.path]: changedCollapsed.value[row.path] !== true }
    return
  }
  if (row.open) {
    const remove = new Set(row.chain)
    const open = files.expanded[props.sessionId] ?? []
    files.expanded = { ...files.expanded, [props.sessionId]: open.filter((path) => !remove.has(path)) }
    return
  }
  void expandFolderChain(row.chain, row.path)
}

/** Expands a compact chain and reads its folders, continuing through single-folder children so one click reveals the contents. */
async function expandFolderChain(chain: readonly string[], deepest: string): Promise<void> {
  const sessionId = props.sessionId
  const opened = new Set(files.expanded[sessionId] ?? [])
  for (const path of chain) opened.add(path)
  files.expanded = { ...files.expanded, [sessionId]: [...opened] }
  let current = deepest
  for (let guard = 0; guard < 64; guard++) {
    const latest = new Set(files.expanded[sessionId] ?? [])
    if (!latest.has(current)) {
      latest.add(current)
      files.expanded = { ...files.expanded, [sessionId]: [...latest] }
    }
    if (files.folders[sessionId]?.[current]?.listing === undefined) {
      await files.readFolder(sessionId, current)
      if (unmounted || props.sessionId !== sessionId) return
      const after = files.expanded[sessionId] ?? []
      if (chain[0] !== undefined && !after.includes(chain[0])) return
    }
    const listing = files.folders[sessionId]?.[current]?.listing
    if (listing === undefined || listing.truncated || listing.entries.length !== 1) break
    const only = listing.entries[0]
    if (only === undefined || !only.dir || only.name === "") break
    const child = `${current}/${only.name}`
    if (child.length > 4096) break
    current = child
  }
}

function onRowKeydown(event: KeyboardEvent, row: Row): void {
  if (event.isComposing || event.keyCode === 229) return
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
        toggleFolder(row)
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
        toggleFolder(row)
        break
      }
      const ownPath = row.kind === "folder" ? (row.chain[0] ?? row.path) : row.path
      const slash = ownPath.lastIndexOf("/")
      if (slash <= 0) break
      event.preventDefault()
      const parentPath = ownPath.slice(0, slash)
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

defineExpose({ revealFolder })
</script>

<template>
  <nav class="file-tree" :aria-label="t('files.tree')" @keydown="onTreeKeydown">
    <div class="file-tree-head">
      <span class="file-tree-root" :title="root">{{ workspaceName(root) }}</span>
      <button v-if="changedCount > 0" type="button" class="file-tree-changed-toggle" :aria-pressed="changedOnly" :aria-label="t('files.changedOnly')" v-tooltip="t('files.changedOnly')" @click="toggleChangedOnly">
        <FileDiff :size="13" aria-hidden="true" />
        <span class="ui-badge" data-size="sm" data-mono>{{ changedCount }}</span>
      </button>
      <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-pressed="filterOpen" :aria-label="t('files.filterTree')" v-tooltip="t('files.filterTree')" @click="toggleFilter"><Search aria-hidden="true" /></button>
      <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('files.collapseTree')" v-tooltip="t('files.collapseTree')" @click="collapseAll"><ChevronsDownUp aria-hidden="true" /></button>
      <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('files.refreshTree')" v-tooltip="t('files.refreshTree')" :disabled="loading" @click="refresh"><RefreshCw aria-hidden="true" /></button>
    </div>
    <div v-if="filterOpen" class="file-tree-filter">
      <div class="ui-field-wrap">
        <Search :size="12" aria-hidden="true" />
        <input
          ref="filterInput"
          v-model="filterQuery"
          class="ui-field"
          data-size="xs"
          type="search"
          :placeholder="t('files.filterPlaceholder')"
          :aria-label="t('files.filterTree')"
          autocomplete="off"
          spellcheck="false"
          @keydown="onFilterKeydown"
          @compositionstart="filterComposing = true"
          @compositionend="filterComposing = false"
        >
      </div>
    </div>
    <ul ref="list" class="file-tree-list" role="tree">
      <li v-if="rows.length === 0 && filterTerms.length > 0" class="file-tree-empty" role="none">{{ t("sessionChanges.noMatches") }}</li>
      <li v-for="row in rows" :key="row.key" role="none">
        <div v-if="row.kind === 'folder' || row.kind === 'file'" class="file-tree-item" :style="{ '--depth': row.depth }" :data-current="row.kind === 'file' && row.path === activePath ? '' : undefined">
          <button
            v-if="row.kind === 'folder'"
            type="button"
            role="treeitem"
            class="file-tree-row"
            :data-tree-key="row.key"
            :data-tree-chain="JSON.stringify(row.chain)"
            :aria-expanded="row.open"
            :tabindex="row.key === rovingKey ? 0 : -1"
            :title="row.path"
            @click="toggleFolder(row)"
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
.file-tree-changed-toggle { display: inline-flex; height: 24px; flex: none; align-items: center; justify-content: center; gap: 3px; padding: 0 4px; border: 1px solid color-mix(in oklab, var(--border) 85%, transparent); border-radius: var(--control-xs-radius); background: transparent; color: var(--muted-foreground); line-height: 1.2; cursor: pointer; transition: border-color var(--duration-hover) ease, background-color var(--duration-hover) ease, color var(--duration-hover) ease, transform var(--duration-press) var(--ease-out); }
.file-tree-changed-toggle:hover { border-color: color-mix(in oklab, var(--primary) 35%, var(--border)); background: var(--hover); color: var(--foreground); }
.file-tree-changed-toggle:active { transform: scale(.97); }
.file-tree-changed-toggle[aria-pressed="true"] { border-color: color-mix(in oklab, var(--primary) 45%, var(--border)); background: var(--primary-soft); color: var(--primary-ink); }
.file-tree-changed-toggle:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.file-tree-changed-toggle > svg { width: 13px; height: 13px; flex: none; }
.file-tree-changed-toggle > .ui-badge { min-width: 16px; height: 16px; padding: 0 4px; }
.file-tree-filter { flex: none; padding: var(--space-1) var(--space-2); border-bottom: 1px solid var(--border); background: var(--background); animation: ui-reveal-in var(--duration-fast) var(--ease-out) both; }
.file-tree-filter .ui-field-wrap { min-width: 0; }
.file-tree-filter .ui-field { height: var(--control-sm); font-size: var(--text-xs); }
.file-tree-list { min-height: 0; flex: 1; margin: 0; padding: var(--space-1) 0 var(--space-2); overflow: auto; list-style: none; }
.file-tree-item { position: relative; display: flex; min-width: 0; align-items: center; transition: background-color var(--duration-hover) ease; }
.file-tree-item:hover { background: var(--hover); }
.file-tree-item[data-current] { border-radius: var(--control-sm-radius); background: var(--primary-soft); }
.file-tree-row { display: flex; width: auto; min-width: 0; flex: 1 1 auto; height: 26px; align-items: center; gap: 6px; padding: 0 var(--space-2) 0 calc(var(--space-2) + var(--depth) * 14px); border: 0; background: transparent; color: var(--foreground); font: inherit; font-size: var(--text-sm); text-align: left; cursor: pointer; }
.file-tree-row:focus-visible { outline: none; background: var(--hover); box-shadow: inset 0 0 0 2px var(--ring); }
.file-tree-row[aria-current="true"] { font-weight: var(--weight-medium); }
.file-tree-item[data-current] .file-tree-row, .file-tree-item[data-current] .file-tree-row > svg, .file-tree-item[data-current] .file-tree-name { color: var(--primary-ink); }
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
.file-tree-empty { padding: var(--space-4) var(--space-3); color: var(--muted-foreground); font-size: var(--text-xs); text-align: center; }
@media (prefers-reduced-motion: reduce) {
  .file-tree-chevron, .file-tree-item, .file-tree-changed-toggle { transition: none; }
  .file-tree-changed-toggle:active { transform: none; }
  .file-tree-filter, .file-tree-item:is(:hover, :focus-within) .file-tree-actions { animation: none; }
}
</style>
