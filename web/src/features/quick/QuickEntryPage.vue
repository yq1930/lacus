<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { Check, LoaderCircle, X } from "lucide-vue-next"
import { shortcutContext } from "../../app/shortcuts"
import BrandMark from "../../components/BrandMark.vue"
import UiSelect, { type UiSelectOption } from "../../components/UiSelect.vue"
import { useDialogImeGuard } from "../../components/dialog-ime"
import { closeQuickEntry, quickEntryReady } from "../../desktop"
import type { ModelId } from "../../rpc/protocol"
import { useSecretMask } from "../../secret-mask"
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
const shown = useSecretMask()
const ime = useDialogImeGuard()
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
function cycleMode(): void {
  const list = modes.value
  if (list.length < 2) return
  const index = list.indexOf(mode.value)
  chooseMode(list[(index + 1) % list.length]!)
}

/** The model the task gets: the folder's default, or a usable one in its place. */
const model = ref<ModelId>()
let modelSeq = 0
let mounted = true
let modelOverride = false
async function resolveModel(): Promise<void> {
  const seq = ++modelSeq
  const dir = cwd.value
  if (dir === undefined) {
    if (mounted && seq === modelSeq && cwd.value === dir && !modelOverride) model.value = undefined
    return
  }
  const chosen = await folderModel(dir).catch(() => undefined)
  if (mounted && seq === modelSeq && cwd.value === dir && !modelOverride) model.value = chosen
}
watch(cwd, () => { modelOverride = false; model.value = undefined; void resolveModel() }, { immediate: true })
const modelName = computed(() => model.value === undefined ? "" : models.nameOf(model.value))
const modelValue = computed(() => model.value === undefined ? "" : JSON.stringify([model.value.providerId, model.value.modelId]))
const modelOptions = computed<UiSelectOption[]>(() => {
  const list = (models.providers ?? []).flatMap((provider) => provider.models.map((item) => ({
    value: JSON.stringify([provider.providerId, item.id]),
    label: (models.providers?.length ?? 0) > 1 ? `${item.name} · ${provider.name}` : item.name,
  })))
  if (model.value !== undefined && !list.some((option) => option.value === modelValue.value)) {
    list.unshift({ value: modelValue.value, label: modelName.value || model.value.modelId })
  }
  return list
})
const efforts = computed(() => model.value === undefined ? [] : models.infoOf(model.value)?.reasoningEfforts ?? [])
const effort = ref<string>()
const EFFORT_LABELS: Record<string, string> = {
  none: "composer.effortNone", minimal: "composer.effortMinimal", low: "composer.effortLow",
  medium: "composer.effortMedium", high: "composer.effortHigh", xhigh: "composer.effortXhigh",
  max: "composer.effortMax", ultra: "composer.effortUltra",
}
function effortLabel(value: string): string {
  const key = EFFORT_LABELS[value]
  return key === undefined ? value : t(key)
}
const effortOptions = computed<UiSelectOption[]>(() => [
  { value: "", label: t("composer.effortDefault") },
  ...efforts.value.map((value) => ({ value, label: effortLabel(value) })),
])
function pickEffort(value: string): void {
  effort.value = value === "" ? undefined : value
}
watch(() => model.value === undefined ? "" : `${model.value.providerId}\n${model.value.modelId}`, () => {
  if (effort.value !== undefined && !efforts.value.includes(effort.value)) effort.value = undefined
})
function pickModel(value: string): void {
  if (value === "") return
  try {
    const parsed: unknown = JSON.parse(value)
    if (!Array.isArray(parsed) || typeof parsed[0] !== "string" || typeof parsed[1] !== "string") return
    model.value = { providerId: parsed[0], modelId: parsed[1] }
    modelOverride = true
  } catch {
  }
}
const folderOptions = computed<UiSelectOption[]>(() => [
  ...(cwd.value === undefined ? [{ value: "", label: t("quick.noFolders"), disabled: true }] : []),
  ...folders.value.map((folder) => ({ value: folder.cwd, label: labels.value.get(folder.cwd) ?? folder.name })),
  ...(hasScratch.value ? [{ value: "", label: t("workspace.none") }] : []),
])
const modeOptions = computed<UiSelectOption[]>(() => modes.value.map((option) => ({ value: option, label: t(`composer.mode.${option}`) })))
const templates = computed(() => [
  { key: "review", label: t("newThread.starter.review"), prompt: t("newThread.starter.reviewPrompt") },
  { key: "bug", label: t("newThread.starter.bug"), prompt: t("newThread.starter.bugPrompt") },
  { key: "plan", label: t("newThread.starter.plan"), prompt: t("newThread.starter.planPrompt") },
  { key: "architecture", label: t("newThread.starter.architecture"), prompt: t("newThread.starter.architecturePrompt") },
])
const canLaunch = computed(() => phase.value !== "sending" && draft.value.trim() !== "")

async function applyTemplate(template: { prompt: string }): Promise<void> {
  draft.value = template.prompt
  failure.value = ""
  await nextTick()
  const element = field.value
  element?.focus()
  element?.setSelectionRange(draft.value.length, draft.value.length)
}

function clearDraft(): void {
  draft.value = ""
  failure.value = ""
  void nextTick(() => field.value?.focus())
}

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
      ...(effort.value === undefined ? {} : { effort: effort.value }),
      preset: chosen === "plan" ? newSessionPreset() : chosen,
      planning: chosen === "plan",
      text,
    })
    if (!mounted) return
    if (dir !== "") sessions.rememberWorkspace(dir)
    draft.value = ""
    modelOverride = false
    effort.value = undefined
    picked = false
    if (open) {
      phase.value = "idle"
      closeQuickEntry(sessionId)
      return
    }
    startedTitle.value = shown.value(Array.from(text.split("\n")[0]!).slice(0, 80).join(""))
    phase.value = "done"
    clearTimeout(doneTimer)
    doneTimer = window.setTimeout(() => {
      doneTimer = undefined
      if (!mounted || phase.value !== "done") return
      phase.value = "idle"
      closeQuickEntry()
    }, 900)
  } catch (cause) {
    if (!mounted) return
    phase.value = "idle"
    failure.value = shown.value(t("quick.failed", { reason: cause instanceof Error ? cause.message : String(cause) }))
    await nextTick()
    if (!mounted) return
    field.value?.focus()
  }
}

function onKeydown(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229 || ime.composing.value || ime.recentlyComposing()) return
  if (event.key === "Tab" && event.shiftKey && !event.metaKey && !event.ctrlKey && !event.altKey) {
    if (modes.value.length > 1) {
      event.preventDefault()
      cycleMode()
    }
    return
  }
  // An input method's Enter picks a candidate; it is not a send.
  if (event.key !== "Enter" || event.shiftKey) return
  event.preventDefault()
  void send(event.metaKey || event.ctrlKey)
}

function onWindowKeydown(event: KeyboardEvent): void {
  if (event.key !== "Escape" || event.isComposing || event.keyCode === 229 || ime.composing.value || ime.recentlyComposing() || event.defaultPrevented || phase.value === "sending") return
  if (typeof document !== "undefined" && document.querySelector("dialog[open]") !== null) return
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
  // Each opening starts from the remembered default; a plan or other mode left from the last task does not stick.
  mode.value = remembered.value
  if (draft.value.trim() === "") {
    modelOverride = false
    effort.value = undefined
  }
  seedFolder()
  void sessions.refresh().then(() => { if (mounted) seedFolder() }, () => undefined)
  void models.load().then(resolveModel, () => undefined)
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
onBeforeUnmount(() => { mounted = false })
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
      <div v-else class="quick-entry-input">
        <div class="quick-entry-field-wrap">
          <textarea
            ref="field"
            v-model="draft"
            class="quick-entry-field"
            rows="4"
            :placeholder="t('quick.placeholder')"
            :aria-label="t('quick.placeholder')"
            :readonly="phase === 'sending'"
            @keydown="onKeydown"
            @compositionstart="ime.onCompositionStart"
            @compositionend="ime.onCompositionEnd"
          />
          <button v-if="draft !== '' && phase === 'idle'" type="button" class="ui-icon-button quick-entry-clear" data-variant="ghost" data-size="xs" :aria-label="t('quick.clearDraft')" v-tooltip="t('quick.clearDraft')" @click="clearDraft">
            <X aria-hidden="true" />
          </button>
        </div>
        <div v-if="draft === '' && phase === 'idle'" class="quick-entry-templates" role="group" :aria-label="t('newThread.quickStart')">
          <button v-for="template in templates" :key="template.key" type="button" class="ui-chip quick-entry-template" @click="applyTemplate(template)">{{ template.label }}</button>
        </div>
      </div>
    </div>
    <p v-if="failure" class="quick-entry-failure" role="alert">{{ failure }}</p>
    <footer class="quick-entry-tray">
      <UiSelect
        class="quick-entry-select quick-entry-folder"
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
        class="quick-entry-select quick-entry-mode"
        size="sm"
        :model-value="mode"
        :options="modeOptions"
        :disabled="phase === 'sending'"
        :aria-label="t('composer.mode.label')"
        @change="chooseMode($event as WorkMode)"
      />
      <UiSelect
        class="quick-entry-select quick-entry-model"
        size="sm"
        searchable
        :model-value="modelValue"
        :options="modelOptions"
        :disabled="phase === 'sending' || modelOptions.length === 0"
        :aria-label="t('quick.model')"
        :placeholder="t('composer.notConfigured')"
        @change="pickModel"
      />
      <UiSelect
        v-if="efforts.length > 0"
        class="quick-entry-select quick-entry-effort"
        size="sm"
        :model-value="effort ?? ''"
        :options="effortOptions"
        :disabled="phase === 'sending'"
        :aria-label="t('composer.reasoningEffort')"
        @change="pickEffort"
      />
      <span class="quick-entry-keys">
        <template v-if="phase === 'sending'">
          <span><LoaderCircle class="quick-entry-spinner" />{{ t("quick.starting") }}</span>
        </template>
        <template v-else>
          <button type="button" class="ui-button quick-entry-start" data-variant="secondary" data-size="sm" :disabled="!canLaunch" @click="send(false)">
            {{ t("quick.start") }}<kbd class="ui-kbd">↩</kbd>
          </button>
          <button type="button" class="ui-button quick-entry-start-open" data-variant="primary" data-size="sm" :disabled="!canLaunch" @click="send(true)">
            {{ t("quick.startOpen") }}<kbd class="ui-kbd">{{ openEntryKey }}</kbd>
          </button>
          <span class="quick-entry-esc"><kbd class="ui-kbd">esc</kbd>{{ t("common.close") }}</span>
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
.quick-entry { display: grid; height: 100vh; grid-template-rows: minmax(0, 1fr) auto auto; background: var(--card); color: var(--card-foreground); }
.quick-entry-body { display: flex; min-height: 0; align-items: flex-start; gap: var(--space-3); padding: 18px var(--space-4) var(--space-2); }
.quick-entry-mark { width: 22px; height: 22px; flex: none; margin-top: 1px; }
.quick-entry-input { display: flex; min-width: 0; min-height: 0; flex: 1; flex-direction: column; gap: var(--space-2); }
.quick-entry-field-wrap { position: relative; display: flex; min-width: 0; min-height: 0; flex: 1; }
.quick-entry-field-wrap:has(> .quick-entry-clear) .quick-entry-field { padding-right: 28px; }
.quick-entry-clear { position: absolute; top: 0; right: 0; color: var(--muted-foreground); }
.quick-entry-field {
  width: 100%; height: 100%; min-height: 0; padding: 0; border: 0; outline: none; resize: none;
  background: transparent; color: inherit; font: inherit; font-size: calc(16px * var(--ui-scale, 1)); line-height: 1.5;
}
.quick-entry-field::placeholder { color: var(--muted-foreground); }
.quick-entry-field:read-only { color: var(--muted-foreground); }
.quick-entry-templates { display: flex; flex-wrap: wrap; gap: var(--space-1); }
.quick-entry-template { border-color: color-mix(in oklab, var(--primary) 28%, var(--border)); background: var(--primary-soft); color: var(--primary-ink); }
.quick-entry-template:hover:not(:disabled) { border-color: color-mix(in oklab, var(--primary) 55%, var(--border)); background: color-mix(in oklab, var(--primary) 16%, var(--card)); color: var(--primary-ink); }
.quick-entry-done { display: grid; min-width: 0; margin: 0; grid-template-columns: auto minmax(0, 1fr); column-gap: var(--space-2); row-gap: 2px; align-items: center; font-size: calc(16px * var(--ui-scale, 1)); }
.quick-entry-done > svg { width: 18px; height: 18px; color: var(--success); }
.quick-entry-done-title { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.quick-entry-done-note { grid-column: 2; color: var(--muted-foreground); font-size: var(--text-sm); }
.quick-entry-tray {
  display: flex; min-width: 0; align-items: center; gap: var(--space-1); padding: var(--space-2) var(--space-3);
  border-top: 1px solid var(--border); background: color-mix(in oklab, var(--muted) 55%, var(--card));
}
.quick-entry-select { width: auto; min-width: 0; max-width: 168px; flex: 0 1 auto; }
.quick-entry-folder { max-width: 124px; }
.quick-entry-mode { max-width: 96px; }
.quick-entry-model { max-width: 136px; }
.quick-entry-effort { max-width: 84px; }
.quick-entry-failure { margin: 0; padding: var(--space-2) var(--space-4); border-top: 1px solid color-mix(in oklab, var(--danger) 28%, var(--border)); background: color-mix(in oklab, var(--danger) 7%, var(--card)); color: var(--danger); font-size: var(--text-sm); line-height: var(--leading-snug); overflow-wrap: anywhere; white-space: normal; }
.quick-entry-keys { display: inline-flex; min-width: max-content; flex: 1 0 auto; align-items: center; justify-content: flex-end; gap: var(--space-2); color: var(--muted-foreground); font-size: var(--text-sm); white-space: nowrap; }
.quick-entry-keys > span { display: inline-flex; align-items: center; gap: 5px; }
.quick-entry-keys .ui-button { flex: none; gap: 6px; }
.quick-entry-keys .ui-kbd { height: 16px; min-width: 16px; padding: 0 4px; }
.quick-entry-spinner { width: 14px; height: 14px; animation: quick-spin 1s linear infinite; }
@keyframes quick-spin { to { transform: rotate(360deg); } }
@media (max-width: 680px) { .quick-entry-esc { display: none; } }
@media (prefers-reduced-motion: reduce) { .quick-entry-spinner { animation: none; } }
</style>
