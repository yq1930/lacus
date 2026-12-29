<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, useId, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ChevronRight, FileText, Folder, GitBranch, Laptop, Plus, Search, X } from "lucide-vue-next"
import { useDialogImeGuard } from "../../components/dialog-ime"
import { canChooseWorkspace, chooseWorkspace, openWorkspacePath } from "../../desktop"
import { readMemoryList } from "../../rpc/general-settings"
import { useConnectionStore } from "../../stores/connection"
import { useEnvironmentsStore, type Environment, type FolderFacts } from "../../stores/environments"
import { useGitStore } from "../../stores/git"
import { folderName, isAbsolutePath, useSessionsStore, workspaceName } from "../../stores/sessions"

/**
 * New environment, as Claude Code has it, and editing one: a name, its folders (the first is where its
 * Sessions run, the rest are their workspace too), the variables their processes get, and the notes
 * memory keeps for it. The name follows the first folder until one is typed.
 */
const emit = defineEmits<{ created: [cwd: string]; saved: [cwd: string]; deleted: [cwd: string] }>()
const { t } = useI18n()
const ime = useDialogImeGuard()
const sessions = useSessionsStore()
const environments = useEnvironmentsStore()
const connection = useConnectionStore()
const git = useGitStore()
const id = useId()
const dialog = ref<HTMLDialogElement>()
const nameField = ref<HTMLInputElement>()
const adder = ref<HTMLDetailsElement>()
const search = ref<HTMLInputElement>()
const adderSide = ref<"above" | undefined>()
/** At most this many folders: the first and the additional ones the service takes. */
const MAX_FOLDERS = 17
/** The names Lacus sets on every process; the service refuses them too. */
const RESERVED = new Set(["TERM", "NO_COLOR", "FORCE_COLOR", "PAGER", "GIT_PAGER", "GH_PAGER", "TMPDIR"])
const name = ref("")
/** Whether the name was typed, which a folder chosen later must not replace. */
const named = ref(false)
const folders = ref<string[]>([])
const variables = ref("")
/** The folder of the environment being edited; empty for a new one. */
const editing = ref("")
/** Whether the environment being edited is one the service keeps, which can be deleted. */
const stored = ref(false)
const confirmingDelete = ref(false)
/** What the folder menu's search field holds: a filter for the known folders, or an absolute directory. */
const typed = ref("")
const choosing = ref(false)
const saving = ref(false)
const deleting = ref(false)
const error = ref("")
const facts = ref<Record<string, FolderFacts>>({})
/** How many notes memory keeps for the first folder's project; undefined until known. */
const notes = ref<number>()
/** Folders whose instructions file is being created, so a double click only asks once. */
const creatingInstructions = ref<Set<string>>(new Set())
let unmounted = false

const primary = computed(() => folders.value[0] ?? "")
const parsed = computed(() => parseVariables(variables.value))
const ready = computed(() => name.value.trim() !== "" && primary.value !== "" && parsed.value.problem === undefined && !saving.value && !deleting.value)
const needle = computed(() => typed.value.trim().toLocaleLowerCase())
/** Folders the user has worked in or kept an environment for, newest first. */
const known = computed(() => sessions.workspaces.map((workspace) => workspace.cwd).filter((cwd) => cwd !== ""))
const offered = computed(() => known.value.filter((cwd) => !folders.value.includes(cwd)
  && (folderName(cwd).toLocaleLowerCase().includes(needle.value) || cwd.toLocaleLowerCase().includes(needle.value))))
const typedPath = computed(() => {
  const path = typed.value.trim()
  return isAbsolutePath(path) && !offered.value.includes(path) && !folders.value.includes(path) ? path : ""
})
/** The names more than one known folder has: those folders show their parent too. */
const repeated = computed(() => {
  const names = [...new Set([...known.value, ...folders.value])].map(folderName)
  return new Set(names.filter((name, index) => names.indexOf(name) !== index))
})
/** Where no native picker exists, typing the directory is the way to a new folder. */
const searchLabel = computed(() => t(canChooseWorkspace ? "newThread.searchFolders" : "newThread.searchOrPath"))
const inspects = computed(() => connection.supports("environment.inspect"))
/** The variables field grows with its lines, up to ten. */
const variableRows = computed(() => Math.min(10, Math.max(3, variables.value.split("\n").length)))

watch(primary, async (path) => {
  notes.value = undefined
  if (path === "" || !connection.supports("memory.list")) return
  try {
    const list = await connection.client.call("memory.list", { cwd: path }, readMemoryList)
    if (!unmounted && primary.value === path) notes.value = list.project?.entries.length ?? 0
  } catch { /* without the count the card stays hidden */ }
})

watch(folders, (paths) => {
  const unknown = paths.filter((path) => facts.value[path] === undefined)
  if (unknown.length === 0) return
  void git.inspect(unknown)
  void inspect(unknown)
})

async function inspect(paths: string[]): Promise<void> {
  if (!inspects.value) return
  try {
    for (const fact of await environments.inspect(paths)) {
      if (unmounted) return
      facts.value = { ...facts.value, [fact.path]: fact }
    }
  } catch { /* the rows go without it */ }
}

function formatEnvValue(value: string): string {
  const needsQuote = value !== value.trim()
    || /[\r\n\\"]/.test(value)
    || (value.length >= 2 && (value[0] === "\"" || value[0] === "'") && value.at(-1) === value[0])
  if (!needsQuote) return value
  const escaped = value
    .replace(/\\/g, "\\\\")
    .replace(/"/g, "\\\"")
    .replace(/\r/g, "\\r")
    .replace(/\n/g, "\\n")
  return `"${escaped}"`
}

function unescapeDoubleQuoted(raw: string): string {
  let out = ""
  for (let i = 0; i < raw.length; i++) {
    const ch = raw[i]!
    if (ch === "\\" && i + 1 < raw.length) {
      const next = raw[i + 1]!
      if (next === "n") { out += "\n"; i++; continue }
      if (next === "r") { out += "\r"; i++; continue }
      if (next === "t") { out += "\t"; i++; continue }
      if (next === "\"" || next === "\\") { out += next; i++; continue }
    }
    out += ch
  }
  return out
}

/** `NAME=value` lines; blank lines and `#` comments are skipped, `export ` and one pair of quotes dropped. */
function parseVariables(text: string): { env: Record<string, string>; problem?: string } {
  const env: Record<string, string> = {}
  for (const [index, raw] of text.split(/\r?\n/).entries()) {
    const line = raw.trim()
    if (line === "" || line.startsWith("#")) continue
    const body = line.startsWith("export ") ? line.slice(7).trimStart() : line
    const at = body.indexOf("=")
    const key = at < 0 ? "" : body.slice(0, at).trim()
    if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(key)) return { env, problem: t("environment.variableInvalid", { line: index + 1 }) }
    const upper = key.toUpperCase()
    if (RESERVED.has(upper) || upper.startsWith("LACUS_")) return { env, problem: t("environment.variableReserved", { name: key }) }
    let value = body.slice(at + 1).trim()
    if (value.length >= 2 && value[0] === "\"" && value.at(-1) === "\"") {
      value = unescapeDoubleQuoted(value.slice(1, -1))
    } else if (value.length >= 2 && value[0] === "'" && value.at(-1) === "'") {
      value = value.slice(1, -1)
    }
    env[key] = value
  }
  return { env }
}

/** Opens the dialog empty, or on the environment of `folder` to edit it. */
async function open(folder?: string): Promise<void> {
  load(folder)
  confirmingDelete.value = false
  ime.composing.value = false
  error.value = ""
  if (dialog.value && !dialog.value.open) dialog.value.showModal()
  await nextTick()
  if (!unmounted) nameField.value?.focus()
}

/** Fills the form from the environment the service keeps for `folder`, or a folder's defaults; empty without one. */
function load(folder?: string): void {
  const environment = folder === undefined ? undefined : environments.byFolder.get(folder)
  name.value = environment?.name ?? (folder === undefined ? "" : workspaceName(folder))
  named.value = folder !== undefined
  folders.value = folder === undefined ? [] : [folder, ...environment?.additionalDirectories ?? []]
  variables.value = Object.entries(environment?.env ?? {}).map(([key, value]) => `${key}=${formatEnvValue(value)}`).join("\n")
  editing.value = folder ?? ""
  stored.value = environment !== undefined
}

function close(): void {
  if (saving.value || deleting.value) return
  adderSide.value = undefined
  if (adder.value) adder.value.open = false
  dialog.value?.close()
}

/**
 * The name a folder suggests: its environment's own if it is one already, else its last segment,
 * numbered past the names other environments go by.
 */
function suggestName(path: string): string {
  if (environments.byFolder.has(path) || known.value.includes(path)) return workspaceName(path)
  const base = folderName(path)
  const taken = new Set(known.value.map(workspaceName))
  let suggestion = base
  for (let count = 2; taken.has(suggestion); count += 1) suggestion = `${base} ${count}`
  return suggestion
}

/** The last segment of a folder's parent. */
function parentName(path: string): string {
  return folderName(path.replace(/[\\/]+$/, "").replace(/[\\/][^\\/]*$/, "") || "/")
}

/** The instruction file's name as the chip shows it: `.claude/CLAUDE.md` keeps its folder. */
function instructionName(path: string): string {
  const parts = path.split(/[\\/]/)
  const name = parts.at(-1) ?? path
  return parts.at(-2) === ".claude" ? `.claude/${name}` : name
}

function addFolder(path: string): void {
  if (adder.value) adder.value.open = false
  error.value = ""
  if (folders.value.includes(path)) return
  // A folder that has an environment already opens it, as one folder has one environment.
  if (folders.value.length === 0 && environments.byFolder.has(path)) return load(path)
  folders.value = [...folders.value, path]
  if (folders.value.length === 1 && !named.value) name.value = suggestName(path)
}

function removeFolder(path: string): void {
  folders.value = folders.value.filter((folder) => folder !== path)
  if (!named.value) name.value = folders.value[0] === undefined ? "" : suggestName(folders.value[0])
}

function onNameInput(): void {
  named.value = name.value.trim() !== ""
}

function openAdder(): void {
  if (adder.value) adder.value.open = true
}

async function onAdderToggle(): Promise<void> {
  typed.value = ""
  ime.composing.value = false
  if (adder.value?.open !== true) {
    adderSide.value = undefined
    return
  }
  const rect = typeof adder.value.getBoundingClientRect === "function" ? adder.value.getBoundingClientRect() : undefined
  if (rect !== undefined && typeof window !== "undefined" && typeof window.innerHeight === "number" && window.innerHeight > 0) {
    const below = window.innerHeight - rect.bottom
    const above = rect.top
    adderSide.value = below < 260 && above > below ? "above" : undefined
  } else {
    adderSide.value = undefined
  }
  await nextTick()
  if (!unmounted) search.value?.focus()
}

/** Escape closes the open folder menu; with it closed, the dialog. */
function dismissAdder(event: KeyboardEvent): void {
  if (adder.value?.open !== true) return
  if (ime.active(event)) {
    event.preventDefault()
    event.stopPropagation()
    return
  }
  event.preventDefault()
  event.stopPropagation()
  adder.value.open = false
  adder.value.querySelector("summary")?.focus()
}

/** Enter in the search field takes the typed directory, else the first match, unless an input method is committing text. */
function useTyped(event: KeyboardEvent): void {
  if (ime.active(event)) {
    event.preventDefault()
    return
  }
  event.preventDefault()
  const path = typedPath.value || offered.value[0]
  if (path !== undefined) addFolder(path)
}

async function browse(): Promise<void> {
  if (choosing.value) return
  if (adder.value) adder.value.open = false
  choosing.value = true
  error.value = ""
  try {
    const path = await chooseWorkspace(folders.value.at(-1) ?? "")
    if (unmounted) return
    if (path !== null) addFolder(path)
  } catch (cause) {
    if (!unmounted) error.value = cause instanceof Error ? cause.message : String(cause)
  } finally {
    if (!unmounted) choosing.value = false
  }
}

async function addInstructions(folder: string): Promise<void> {
  if (creatingInstructions.value.has(folder)) return
  creatingInstructions.value = new Set(creatingInstructions.value).add(folder)
  error.value = ""
  try {
    const path = await environments.createInstructions(folder)
    if (unmounted) return
    facts.value = { ...facts.value, [folder]: { path: folder, directory: true, instructions: path } }
    if (canChooseWorkspace) await openWorkspacePath(path, false)
  } catch (cause) {
    if (!unmounted) error.value = cause instanceof Error ? cause.message : String(cause)
  } finally {
    if (!unmounted) {
      const next = new Set(creatingInstructions.value)
      next.delete(folder)
      creatingInstructions.value = next
    }
  }
}

async function openInstructions(path: string): Promise<void> {
  try { await openWorkspacePath(path, false) } catch (cause) { if (!unmounted) error.value = cause instanceof Error ? cause.message : String(cause) }
}

async function submit(): Promise<void> {
  if (!ready.value) return
  saving.value = true
  error.value = ""
  try {
    const environment: Environment = { folder: primary.value, name: name.value.trim(), additionalDirectories: folders.value.slice(1), env: parsed.value.env }
    const saved = connection.supports("environment.save") ? await environments.save(environment) : environment
    if (unmounted) return
    sessions.rememberWorkspace(saved.folder)
    saving.value = false
    close()
    if (editing.value === "") emit("created", saved.folder)
    else emit("saved", saved.folder)
  } catch (cause) {
    if (!unmounted) error.value = cause instanceof Error ? cause.message : String(cause)
  } finally {
    if (!unmounted) saving.value = false
  }
}

async function remove(): Promise<void> {
  if (saving.value || deleting.value) return
  if (!confirmingDelete.value) {
    confirmingDelete.value = true
    return
  }
  const folder = editing.value
  deleting.value = true
  try {
    await environments.remove(folder)
    if (unmounted) return
    if (!sessions.workspaces.some((workspace) => workspace.cwd === folder && workspace.sessions.length > 0)) sessions.forgetWorkspace(folder)
    deleting.value = false
    close()
    emit("deleted", folder)
  } catch (cause) {
    if (!unmounted) {
      error.value = cause instanceof Error ? cause.message : String(cause)
      confirmingDelete.value = false
    }
  } finally { if (!unmounted) deleting.value = false }
}

onBeforeUnmount(() => {
  unmounted = true
  dialog.value?.close()
})
defineExpose({ open })
</script>

<template>
  <dialog ref="dialog" class="ui-dialog environment-dialog" data-size="md" :aria-labelledby="id" @cancel="ime.cancel($event, close)" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd">
    <form @keydown="ime.onFormKeydown" @submit.prevent="submit">
      <header class="ui-dialog-header">
        <h2 :id="id" class="ui-dialog-title">{{ t(editing ? "environment.edit" : "environment.new") }}</h2>
        <button class="ui-icon-button ui-dialog-close" type="button" data-variant="close" data-size="sm" :aria-label="t('common.close')" :disabled="saving || deleting" @click="close"><X aria-hidden="true" /></button>
      </header>
      <div class="environment-form">
        <label class="environment-field">
          <span class="environment-label">{{ t("environment.name") }}</span>
          <span class="ui-field-wrap">
            <Laptop aria-hidden="true" />
            <input ref="nameField" v-model="name" class="ui-field" data-size="md" type="text" maxlength="80" spellcheck="false" autocomplete="off" :placeholder="t('environment.namePlaceholder')" @input="onNameInput">
          </span>
        </label>
        <section class="environment-field" :aria-labelledby="`${id}-folder`">
          <div class="environment-section-head">
            <span :id="`${id}-folder`" class="environment-label">{{ t("environment.folder") }}</span>
            <details v-if="folders.length < MAX_FOLDERS" ref="adder" class="composer-popover environment-adder" :data-side="adderSide" @toggle="onAdderToggle" @keydown.esc="dismissAdder">
              <summary class="ui-button" data-variant="ghost" data-size="sm">
                <Plus aria-hidden="true" />
                <span>{{ t("environment.add") }}</span>
              </summary>
              <div class="composer-popover-content ui-popover environment-adder-content" :data-side="adderSide" role="menu" :aria-label="t('environment.addFolder')">
                <label class="ui-menu-search">
                  <Search aria-hidden="true" />
                  <input ref="search" v-model="typed" type="text" spellcheck="false" autocapitalize="off" :placeholder="searchLabel" :aria-label="searchLabel" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" @blur="ime.composing.value = false" @keydown.enter="useTyped">
                </label>
                <div v-if="typedPath || offered.length || needle" class="environment-adder-list">
                  <button v-if="typedPath" type="button" role="menuitem" class="ui-menu-item" @click="addFolder(typedPath)">
                    <span>{{ t("newThread.usePath", { path: typedPath }) }}</span>
                  </button>
                  <button v-for="cwd in offered" :key="cwd" type="button" role="menuitem" class="ui-menu-item" :title="cwd" @click="addFolder(cwd)">
                    <Folder aria-hidden="true" />
                    <span>{{ folderName(cwd) }}</span>
                    <span v-if="repeated.has(folderName(cwd))" class="environment-parent">{{ parentName(cwd) }}</span>
                  </button>
                  <p v-if="!typedPath && !offered.length" class="menu-empty">{{ t("newThread.noMatch") }}</p>
                </div>
                <template v-if="canChooseWorkspace">
                  <hr class="ui-menu-separator">
                  <button type="button" role="menuitem" class="ui-menu-item" :disabled="choosing" @click="browse">{{ t("newThread.browseWorkspace") }}</button>
                </template>
              </div>
            </details>
          </div>
          <button v-if="folders.length === 0" type="button" class="environment-empty" :disabled="choosing" @click="openAdder">
            <Folder aria-hidden="true" />
            <span>{{ t("environment.addFolder") }}</span>
          </button>
          <ul v-else class="environment-folders">
            <li v-for="(folder, index) in folders" :key="folder" class="environment-row">
              <Folder aria-hidden="true" />
              <span class="environment-row-title" :title="folder">
                {{ folderName(folder) }}<span v-if="repeated.has(folderName(folder))" class="environment-parent"> · {{ parentName(folder) }}</span>
              </span>
              <span v-if="facts[folder]?.directory === false" class="environment-row-meta" data-tone="danger">{{ t("environment.missing") }}</span>
              <template v-else>
                <span v-if="git.places[folder]?.branch" class="environment-row-meta"><GitBranch aria-hidden="true" />{{ git.places[folder]?.branch }}</span>
                <span v-else-if="git.places[folder] !== undefined && git.places[folder]?.root === undefined" class="environment-row-meta">{{ t("environment.notRepository") }}</span>
              </template>
              <template v-if="facts[folder]?.directory">
                <button v-if="facts[folder]?.instructions && canChooseWorkspace" type="button" class="ui-button" data-variant="ghost" data-size="xs" :title="t('environment.openInstructions', { path: facts[folder]?.instructions })" @click="openInstructions(facts[folder]!.instructions!)">
                  <FileText aria-hidden="true" />{{ instructionName(facts[folder]!.instructions!) }}
                </button>
                <span v-else-if="facts[folder]?.instructions" class="environment-row-meta" :title="facts[folder]?.instructions"><FileText aria-hidden="true" />{{ instructionName(facts[folder]!.instructions!) }}</span>
                <button v-else type="button" class="ui-button" data-variant="ghost" data-size="xs" :disabled="creatingInstructions.has(folder)" @click="addInstructions(folder)">
                  <Plus aria-hidden="true" />{{ t("environment.addInstructions") }}
                </button>
              </template>
              <button v-if="!(editing && index === 0)" type="button" class="ui-icon-button" data-variant="close" data-size="xs" :aria-label="t('environment.removeFolder')" @click="removeFolder(folder)"><X aria-hidden="true" /></button>
            </li>
          </ul>
        </section>
        <label class="environment-field">
          <span class="environment-label">{{ t("environment.variables") }}</span>
          <textarea v-model="variables" class="ui-field" data-mono :rows="variableRows" spellcheck="false" autocomplete="off" autocapitalize="off" placeholder="KEY=value" :aria-invalid="parsed.problem !== undefined" />
          <span v-if="parsed.problem" class="ui-field-hint" data-tone="danger" role="alert">{{ parsed.problem }}</span>
        </label>
        <p v-if="error" class="ui-banner" data-tone="danger" role="alert">{{ error }}</p>
        <RouterLink v-if="primary !== '' && notes" class="environment-row environment-link" :to="{ name: 'settings-memory', query: { cwd: primary } }" @click="close">
          <span class="environment-row-title">{{ t("environment.memory") }}</span>
          <span class="environment-row-meta">{{ t("environment.memoryNotes", { count: notes }, notes) }}</span>
          <ChevronRight aria-hidden="true" />
        </RouterLink>
      </div>
      <footer class="ui-dialog-footer">
        <button v-if="stored" type="button" class="ui-button environment-delete" :data-variant="confirmingDelete ? 'danger' : 'danger-ghost'" :disabled="saving || deleting" @click="remove">{{ t(confirmingDelete ? "environment.deleteConfirm" : "environment.delete") }}</button>
        <button type="button" class="ui-button" data-variant="secondary" :disabled="saving || deleting" @click="close">{{ t("common.cancel") }}</button>
        <button type="submit" class="ui-button" data-variant="primary" :disabled="!ready">{{ t(editing ? "common.save" : "environment.create") }}</button>
      </footer>
    </form>
  </dialog>
</template>

<style scoped>
/* The folder menu may reach past the dialog's edge; a bottom sheet (narrow windows) scrolls instead. */
@media (min-width: 720px) { .environment-dialog { overflow: visible; } }
.environment-form { display: grid; gap: var(--space-4); margin-top: var(--space-4); }
.environment-field { display: grid; min-width: 0; gap: var(--space-2); }
.environment-label { font-size: var(--text-md); font-weight: var(--weight-medium); }
.environment-section-head { display: flex; min-height: var(--control-sm); align-items: center; justify-content: space-between; gap: var(--space-2); }
.environment-adder > summary { list-style: none; }
.environment-adder > summary::-webkit-details-marker { display: none; }
.environment-adder-content { top: calc(100% + var(--space-1)); right: 0; bottom: auto; left: auto; border-radius: var(--radius-xl); padding: var(--space-1) var(--space-2); transform-origin: top right; --popover-enter-y: -4px; }
.environment-adder[data-side="above"] > .environment-adder-content { top: auto; bottom: calc(100% + var(--space-1)); transform-origin: bottom right; --popover-enter-y: 4px; }
.environment-adder-list { display: flex; max-height: min(220px, 36dvh); flex-direction: column; gap: 2px; overflow-y: auto; }
.environment-parent { min-width: 0; max-width: 45%; flex: none; overflow: hidden; color: var(--muted-foreground); font-size: var(--text-sm); text-overflow: ellipsis; white-space: nowrap; }
.environment-row-title .environment-parent { max-width: none; }
.environment-empty {
  display: flex; min-height: 88px; align-items: center; justify-content: center; gap: var(--space-2);
  border: 1px dashed var(--border-strong); border-radius: var(--radius-lg); background: transparent;
  color: var(--muted-foreground); font: inherit; font-size: var(--text-md); cursor: pointer;
  transition: background-color var(--duration-hover) ease, color var(--duration-hover) ease;
}
.environment-empty:hover:not(:disabled) { background: var(--hover); color: var(--foreground); }
.environment-empty:focus-visible { box-shadow: var(--focus-ring); outline: none; }
.environment-empty > svg { width: 16px; height: 16px; }
.environment-folders { display: grid; gap: var(--space-2); margin: 0; padding: 0; list-style: none; }
.environment-row {
  display: flex; min-width: 0; min-height: 44px; align-items: center; gap: var(--space-2);
  padding: 0 var(--space-2) 0 var(--space-3); border: 1px solid var(--border); border-radius: var(--radius-lg);
}
.environment-row > svg { width: 16px; height: 16px; flex: none; color: var(--muted-foreground); }
.environment-row-title { min-width: 0; flex: 1; overflow: hidden; font-size: var(--text-md); text-overflow: ellipsis; white-space: nowrap; }
.environment-row-meta { display: inline-flex; min-width: 0; align-items: center; gap: var(--space-1); color: var(--muted-foreground); font-size: var(--text-sm); white-space: nowrap; }
.environment-row-meta[data-tone="danger"] { color: var(--danger); }
.environment-row-meta > svg { width: 13px; height: 13px; flex: none; }
.environment-link { color: inherit; text-decoration: none; transition: background-color var(--duration-hover) ease; }
.environment-link:hover { background: var(--hover); }
.environment-link:focus-visible { box-shadow: var(--focus-ring); outline: none; }
.environment-delete { margin-right: auto; }
</style>
