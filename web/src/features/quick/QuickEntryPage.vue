<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { Check, LoaderCircle } from "lucide-vue-next"
import { shortcutContext } from "../../app/shortcuts"
import BrandMark from "../../components/BrandMark.vue"
import UiSelect, { type UiSelectOption } from "../../components/UiSelect.vue"
import { closeQuickEntry, quickEntryReady } from "../../desktop"
import type { ModelId } from "../../rpc/protocol"
import { useModelsStore } from "../../stores/models"
import { usePreferencesStore } from "../../stores/preferences"
import { useSessionsStore } from "../../stores/sessions"
import { CYCLE_MODES, type WorkMode } from "../session/composer/ComposerModeMenu.vue"
import { newSessionPreset, rememberNewSessionPreset } from "../session/new-session-preset"
import { folderModel, useStartSession } from "../session/start-session"

/**
 * The quick entry box, in the window a global shortcut brings up over any
 * app: a task written here starts in a new Session, in the folder worked in
 * last (or the one picked) and the mode new Sessions start in, and the box
 * puts itself away. ↩ starts it, ⌘↩ starts it and opens it in the main
 * window, Esc puts the box away and keeps the draft for next time.
 */
const { t } = useI18n()
const sessions = useSessionsStore()
const models = useModelsStore()
const preferences = usePreferencesStore()
const start = useStartSession()

const field = ref<HTMLTextAreaElement | null>(null)
const draft = ref("")
const phase = ref<"idle" | "sending" | "done">("idle")
const failure = ref("")
const startedTitle = ref("")
const openEntryKey = shortcutContext().mac ? "⌘↩" : "Ctrl+↩"
let doneTimer: number | undefined

const hasScratch = computed(() => sessions.scratchRoot !== undefined)
/** The folders offered, most recently worked in first; no folder is offered on its own. */
const folders = computed(() => sessions.workspaces.filter((folder) => folder.cwd !== "").slice(0, 8))
/** Each folder's name, followed by where it is when another offered folder has the same name. */
const labels = computed(() => {
  const counts = new Map<string, number>()
  for (const folder of folders.value) counts.set(folder.name, (counts.get(folder.name) ?? 0) + 1)
  return new Map(folders.value.map((folder) => [folder.cwd, counts.get(folder.name)! > 1 ? `${folder.name} — ${folder.cwd.replace(/[\\/][^\\/]*$/, "")}` : folder.name]))
})
/** The folder the task goes to: "" for a new scratch directory, undefined while there is none to offer. */
const cwd = ref<string>()
/** A folder picked here stays until a task starts; otherwise each opening takes the latest. */
let picked = false

function latestFolder(): string | undefined {
  const latest = sessions.workspaces[0]?.cwd
  if (latest !== undefined && (latest !== "" || hasScratch.value)) return latest
  return folders.value[0]?.cwd ?? (hasScratch.value ? "" : undefined)
}
function seedFolder(): void {
  if (!picked || cwd.value === undefined) cwd.value = latestFolder()
}
function pickFolder(value: string): void {
  cwd.value = value
  picked = true
}
// Until the directory arrives there is nothing to offer; after that the folder changes only on opening.
watch([() => sessions.workspaces, hasScratch], () => { if (cwd.value === undefined) seedFolder() }, { immediate: true })

/** Full access is confirmed in the composer's menu; here it is offered only when it is the mode already. */
const remembered = ref(newSessionPreset())
const modes = computed<WorkMode[]>(() => remembered.value === "full-access" ? [...CYCLE_MODES, "full-access"] : [...CYCLE_MODES])
const mode = ref<WorkMode>(remembered.value)
function chooseMode(next: WorkMode): void {
  mode.value = next
  if (next === "plan") return
  rememberNewSessionPreset(next)
  remembered.value = next
}

/** The model the task gets: the folder's default, or a usable one in its place. */
const model = ref<ModelId>()
async function resolveModel(): Promise<void> {
  const dir = cwd.value
  if (dir === undefined) {
    model.value = undefined
    return
  }
  const chosen = await folderModel(dir).catch(() => undefined)
  if (cwd.value === dir) model.value = chosen
}
watch(cwd, () => { model.value = undefined; void resolveModel() }, { immediate: true })
const modelName = computed(() => model.value === undefined ? "" : models.nameOf(model.value))
const folderOptions = computed<UiSelectOption[]>(() => [
  ...(cwd.value === undefined ? [{ value: "", label: t("quick.noFolders"), disabled: true }] : []),
  ...folders.value.map((folder) => ({ value: folder.cwd, label: labels.value.get(folder.cwd) ?? folder.name })),
  ...(hasScratch.value ? [{ value: "", label: t("workspace.none") }] : []),
])
const modeOptions = computed<UiSelectOption[]>(() => modes.value.map((option) => ({ value: option, label: t(`composer.mode.${option}`) })))

async function send(open: boolean): Promise<void> {
  const text = draft.value.trim()
  const dir = cwd.value
  const chosen = mode.value
  if (text === "" || phase.value === "sending") return
  if (dir === undefined) {
    failure.value = t("quick.needFolder")
    return
  }
  phase.value = "sending"
  failure.value = ""
  try {
    const sessionId = await start({
      cwd: dir,
      ...(model.value === undefined ? {} : { model: model.value }),
      preset: chosen === "plan" ? newSessionPreset() : chosen,
      planning: chosen === "plan",
      text,
    })
    if (dir !== "") sessions.rememberWorkspace(dir)
    draft.value = ""
    picked = false
    if (open) {
      phase.value = "idle"
      closeQuickEntry(sessionId)
      return
    }
    startedTitle.value = text.split("\n")[0]!.slice(0, 80)
    phase.value = "done"
    clearTimeout(doneTimer)
    doneTimer = window.setTimeout(() => {
      doneTimer = undefined
      if (phase.value !== "done") return
      phase.value = "idle"
      closeQuickEntry()
    }, 900)
  } catch (cause) {
    phase.value = "idle"
    failure.value = t("quick.failed", { reason: cause instanceof Error ? cause.message : String(cause) })
    await nextTick()
    field.value?.focus()
  }
}

function onKeydown(event: KeyboardEvent): void {
  // An input method's Enter picks a candidate; it is not a send.
  if (event.key !== "Enter" || event.shiftKey || event.isComposing || event.keyCode === 229) return
  event.preventDefault()
  void send(event.metaKey || event.ctrlKey)
}

function onWindowKeydown(event: KeyboardEvent): void {
  if (event.key !== "Escape" || event.isComposing || event.keyCode === 229 || event.defaultPrevented || phase.value === "sending") return
  event.preventDefault()
  closeQuickEntry()
}

/** Each opening: the latest folders and models, and the kept draft with the caret at its end. */
async function onOpened(): Promise<void> {
  clearTimeout(doneTimer)
  doneTimer = undefined
  if (phase.value === "done") phase.value = "idle"
  failure.value = ""
  remembered.value = newSessionPreset()
  if (!modes.value.includes(mode.value)) mode.value = remembered.value
  seedFolder()
  void sessions.refresh()
  void models.load().then(resolveModel)
  await nextTick()
  const element = field.value
  if (element === null) return
  element.focus()
  element.setSelectionRange(element.value.length, element.value.length)
}

onMounted(() => {
  document.documentElement.dataset.window = "quick"
  document.title = t("quick.label")
  window.addEventListener("lacus:quick-entry", onOpened)
  window.addEventListener("keydown", onWindowKeydown)
  void onOpened()
  quickEntryReady()
})
onBeforeUnmount(() => {
  clearTimeout(doneTimer)
  doneTimer = undefined
  window.removeEventListener("lacus:quick-entry", onOpened)
  window.removeEventListener("keydown", onWindowKeydown)
})
</script>

<template>
  <main class="quick-entry" :aria-label="t('quick.label')" :aria-busy="phase === 'sending'" data-tauri-drag-region="deep">
    <div class="quick-entry-body">
      <BrandMark class="quick-entry-mark" aria-hidden="true" />
      <p v-if="phase === 'done'" class="quick-entry-done" role="status">
        <Check aria-hidden="true" />
        <span class="quick-entry-done-title">{{ t("quick.started", { title: startedTitle }) }}</span>
        <span class="quick-entry-done-note">{{ preferences.menuBar ? t("quick.startedNoteMenuBar") : t("quick.startedNote") }}</span>
      </p>
      <textarea
        v-else
        ref="field"
        v-model="draft"
        class="quick-entry-field"
        rows="4"
        :placeholder="t('quick.placeholder')"
        :aria-label="t('quick.placeholder')"
        :readonly="phase === 'sending'"
        @keydown="onKeydown"
      />
    </div>
    <footer class="quick-entry-tray">
      <UiSelect
        class="quick-entry-select"
        size="sm"
        :model-value="cwd ?? ''"
        :options="folderOptions"
        :disabled="phase === 'sending' || cwd === undefined"
        :aria-label="t('quick.folder')"
        :title="cwd || undefined"
        :placeholder="t('quick.folder')"
        @change="pickFolder"
      />
      <UiSelect
        class="quick-entry-select"
        size="sm"
        :model-value="mode"
        :options="modeOptions"
        :disabled="phase === 'sending'"
        :aria-label="t('composer.mode.label')"
        @change="chooseMode($event as WorkMode)"
      />
      <span v-if="failure" class="quick-entry-failure" role="alert" :title="failure">{{ failure }}</span>
      <span v-else-if="modelName" class="quick-entry-model" :title="modelName">{{ modelName }}</span>
      <span class="quick-entry-keys" aria-hidden="true">
        <template v-if="phase === 'sending'">
          <span><LoaderCircle class="quick-entry-spinner" />{{ t("quick.starting") }}</span>
        </template>
        <template v-else>
          <span><kbd class="ui-kbd">↩</kbd>{{ t("quick.start") }}</span>
          <span><kbd class="ui-kbd">{{ openEntryKey }}</kbd>{{ t("quick.startOpen") }}</span>
          <span><kbd class="ui-kbd">esc</kbd>{{ t("common.close") }}</span>
        </template>
      </span>
    </footer>
  </main>
</template>

<style>
/* The window is the box: no page around it. */
html[data-window="quick"], html[data-window="quick"] body { background: var(--card); }
</style>

<style scoped>
.quick-entry { display: grid; height: 100vh; grid-template-rows: minmax(0, 1fr) auto; background: var(--card); color: var(--card-foreground); }
.quick-entry-body { display: flex; min-height: 0; align-items: flex-start; gap: var(--space-3); padding: 18px var(--space-4) var(--space-2); }
.quick-entry-mark { width: 22px; height: 22px; flex: none; margin-top: 1px; }
.quick-entry-field {
  width: 100%; height: 100%; min-height: 0; padding: 0; border: 0; outline: none; resize: none;
  background: transparent; color: inherit; font: inherit; font-size: calc(16px * var(--ui-scale, 1)); line-height: 1.5;
}
.quick-entry-field::placeholder { color: var(--muted-foreground); }
.quick-entry-field:read-only { color: var(--muted-foreground); }
.quick-entry-done { display: grid; min-width: 0; margin: 0; grid-template-columns: auto minmax(0, 1fr); column-gap: var(--space-2); row-gap: 2px; align-items: center; font-size: calc(16px * var(--ui-scale, 1)); }
.quick-entry-done > svg { width: 18px; height: 18px; color: var(--success); }
.quick-entry-done-title { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.quick-entry-done-note { grid-column: 2; color: var(--muted-foreground); font-size: var(--text-sm); }
.quick-entry-tray {
  display: flex; min-width: 0; align-items: center; gap: var(--space-2); padding: var(--space-2) var(--space-3);
  border-top: 1px solid var(--border); background: color-mix(in oklab, var(--muted) 55%, var(--card));
}
.quick-entry-select { width: auto; max-width: 168px; flex: none; }
.quick-entry-model, .quick-entry-failure { min-width: 0; overflow: hidden; color: var(--muted-foreground); font-size: var(--text-sm); text-overflow: ellipsis; white-space: nowrap; }
.quick-entry-failure { color: var(--danger); }
.quick-entry-keys { display: inline-flex; min-width: max-content; flex: 1 0 auto; align-items: center; justify-content: flex-end; gap: var(--space-3); color: var(--muted-foreground); font-size: var(--text-sm); white-space: nowrap; }
.quick-entry-keys > span { display: inline-flex; align-items: center; gap: 5px; }
.quick-entry-spinner { width: 14px; height: 14px; animation: quick-spin 1s linear infinite; }
@keyframes quick-spin { to { transform: rotate(360deg); } }
@media (prefers-reduced-motion: reduce) { .quick-entry-spinner { animation: none; } }
</style>
