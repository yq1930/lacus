<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue"
import { useRoute, useRouter } from "vue-router"
import { useI18n } from "vue-i18n"
import { Check, GitBranch, Laptop, Paperclip, Pin } from "lucide-vue-next"
import BrandMark from "../../components/BrandMark.vue"
import ComposerPanel from "./composer/ComposerPanel.vue"
import { carriesFiles } from "./composer/file-drop"
import EnvironmentDialog from "./EnvironmentDialog.vue"
import EnvironmentMenu from "./EnvironmentMenu.vue"
import SshHostDialog from "./SshHostDialog.vue"
import { newSessionPreset, rememberNewSessionPreset } from "./new-session-preset"
import { pinnedPrompts } from "./composer/prompt-history"
import { unlinkMentions } from "../../mentions"
import { canChooseWorkspace, classifyDroppedItems, readDroppedFile, type DesktopDropEvent } from "../../desktop"
import { readSkills } from "../../rpc/general-settings"
import { RpcError } from "../../rpc/client"
import { serverManagesAutoCompact } from "../settings/model-efficiency"
import { MAIN_BRANCH, type DraftAttachments, type ModelId, type PermissionPreset } from "../../rpc/protocol"
import { useChatStore } from "../../stores/chat"
import { SubmitUnconfirmed } from "../../stores/session-calls"
import { useToastStore } from "../../stores/toast"
import { useConnectionStore } from "../../stores/connection"
import { useGitStore } from "../../stores/git"
import { useModelsStore } from "../../stores/models"
import { usePreferencesStore } from "../../stores/preferences"
import { datedName, useSessionsStore } from "../../stores/sessions"
import { useUiStore } from "../../stores/ui"

/**
 * A new session: pick an environment (a folder, named or not) or no folder, or
 * create one, write the first message, and send. Sending creates the session
 * there (without a folder, in a scratch directory of its own), submits the
 * message and opens it. In a Git repository the session may start in a new
 * worktree on its own branch instead.
 */
const { t } = useI18n()
const route = useRoute()
const router = useRouter()
const sessions = useSessionsStore()
const chat = useChatStore()
const toast = useToastStore()
const preferences = usePreferencesStore()
const models = useModelsStore()
const connection = useConnectionStore()
const git = useGitStore()
const planning = ref(false)
const preset = ref<PermissionPreset>(newSessionPreset())
const permissionControl = computed(() => connection.supports("session.permission.get") && connection.supports("session.permission.update")
  ? { policy: { preset: preset.value, allowedTools: [], disallowedTools: [] }, select: async (next: PermissionPreset) => { choosePreset(next) } }
  : undefined)
const environmentDialog = ref<InstanceType<typeof EnvironmentDialog>>()
const sshDialog = ref<InstanceType<typeof SshHostDialog>>()
const composer = ref<InstanceType<typeof ComposerPanel>>()
const ui = useUiStore()
const greetingKey = computed(() => {
  const hour = new Date().getHours()
  if (hour < 12) return "newThread.greetingMorning"
  if (hour < 18) return "newThread.greetingAfternoon"
  return "newThread.greetingEvening"
})
// A shortcut opens a menu of the composer.
watch(() => ui.composerMenu, (request) => {
  if (request?.pane !== "main") return
  ui.composerMenu = undefined
  composer.value?.openMenu(request.menu)
}, { flush: "sync" })
// The command palette lists and runs the composer's `/` commands, and starts a Session with the
// words typed into it: they go at the end of this folder's draft, once the composer is there.
onBeforeUnmount(ui.registerComposer("main", {
  commands: () => composer.value?.paletteCommands() ?? [],
  run: (name) => composer.value?.runFromPalette(name),
}))
watch([() => ui.newSessionText, composer], ([request, panel]) => {
  if (request === undefined || !panel) return
  ui.newSessionText = undefined
  void panel.insert(request.text)
}, { flush: "post" })
let mounted = true
onBeforeUnmount(() => { mounted = false })

/** Files dragged in from Finder or the browser over this page, while the composer can take them. */
const pageEl = ref<HTMLElement>()
const dropping = ref(false)

function clearDrop(): void {
  dropping.value = false
}

function onDragEnter(event: DragEvent): void {
  if (!carriesFiles(event) || composer.value === undefined) return
  event.preventDefault()
  dropping.value = true
}

function onDragOver(event: DragEvent): void {
  if (!carriesFiles(event) || composer.value === undefined) {
    dropping.value = false
    return
  }
  if (event.dataTransfer !== null) event.dataTransfer.dropEffect = "copy"
}

function onDrop(event: DragEvent): void {
  dropping.value = false
  if (!carriesFiles(event)) return
  const files = Array.from(event.dataTransfer?.files ?? [])
  if (files.length > 0 && composer.value !== undefined) {
    composer.value.attach(files)
    composer.value.focus()
  }
}

function inPane(x: number, y: number): boolean {
  const box = pageEl.value?.getBoundingClientRect()
  return box !== undefined && x >= box.left && x <= box.right && y >= box.top && y <= box.bottom
}

async function attachDroppedPaths(paths: string[]): Promise<void> {
  const startCwd = cwd.value
  const outcomes = await Promise.allSettled(paths.map((path) => readDroppedFile(path)))
  if (!mounted || cwd.value !== startCwd) return
  const loaded = outcomes.flatMap((outcome) => outcome.status === "fulfilled" ? [outcome.value] : [])
  if (loaded.length > 0) composer.value?.attach(loaded)
  const failure = outcomes.find((outcome): outcome is PromiseRejectedResult => outcome.status === "rejected")
  if (failure !== undefined) {
    const reason: unknown = failure.reason
    const description = reason instanceof Error ? reason.message : typeof reason === "string" ? reason : undefined
    toast.push({ tone: "danger", title: t("composer.dropReadFailed"), ...(description === undefined || description === "" ? {} : { description }) })
  }
}

function onNativeDragDrop(event: Event): void {
  const detail = (event as CustomEvent<DesktopDropEvent>).detail
  if (detail === undefined || typeof detail !== "object") return
  if (detail.type === "leave") {
    dropping.value = false
    return
  }
  if (detail.type === "enter" || detail.type === "over") {
    dropping.value = composer.value !== undefined && inPane(detail.x, detail.y)
    return
  }
  if (detail.type !== "drop") return
  const inside = inPane(detail.x, detail.y)
  dropping.value = false
  if (!inside || composer.value === undefined) return
  const { mentions, attachPaths } = classifyDroppedItems(detail.items, cwd.value)
  if (mentions.length > 0) void composer.value.insertMentions(mentions)
  if (attachPaths.length > 0) void attachDroppedPaths(attachPaths)
  composer.value.focus()
}

onMounted(() => {
  if (typeof window !== "undefined") {
    window.addEventListener?.("lacus:drag-drop", onNativeDragDrop)
    window.addEventListener?.("dragend", clearDrop)
    window.addEventListener?.("blur", clearDrop)
  }
})
onBeforeUnmount(() => {
  if (typeof window !== "undefined") {
    window.removeEventListener?.("lacus:drag-drop", onNativeDragDrop)
    window.removeEventListener?.("dragend", clearDrop)
    window.removeEventListener?.("blur", clearDrop)
  }
})

/** The directory the session will run in, seeded from `?cwd=` or the latest workspace; empty for no folder. */
const cwd = ref(typeof route.query.cwd === "string" ? route.query.cwd : "")
/** Whether `cwd` is a choice already, which the latest workspace must not replace. */
let seeded = typeof route.query.cwd === "string"
// A scratch directory handed over by another Session stands for no folder.
watch(() => sessions.isScratch(cwd.value), (scratch) => { if (scratch) cwd.value = "" }, { immediate: true })
const inRepository = computed(() => git.places[cwd.value]?.root !== undefined)
const worktree = ref(false)
const branch = ref("")
/** The branch a new worktree gets when none is typed. */
const suggestedBranch = `lacus/${datedName()}`
watch(cwd, (dir, prev) => {
  if (prev !== undefined && dir !== prev) {
    branch.value = ""
    if (dir === "") worktree.value = false
  }
  if (dir !== "") void git.inspect([dir], git.places[dir]?.root === undefined)
}, { immediate: true })
watch(inRepository, (repo) => { if (!repo) worktree.value = false })
const listSkills = computed(() => {
  if (!connection.supports("skills.catalog")) return undefined
  const scope = cwd.value === "" ? {} : { cwd: cwd.value }
  return async () => (await connection.client.call("skills.catalog", scope, readSkills)).entries.filter((skill) => skill.enabled && skill.shadowedBy === undefined && skill.userInvocable)
})
watch(() => sessions.workspaces, (workspaces) => {
  if (seeded || workspaces[0] === undefined) return
  seeded = true
  cwd.value = workspaces[0].cwd
}, { immediate: true })
const recentWorkspaces = computed(() => sessions.workspaces.slice(0, 4))
watch(recentWorkspaces, (workspaces) => {
  const paths = workspaces.map((workspace) => workspace.cwd)
  if (paths.length > 0) void git.inspect(paths)
}, { immediate: true })
function workspaceBranch(dir: string): string | undefined {
  return git.places[dir]?.branch
}
const starters = computed(() => {
  const pinned = pinnedPrompts.value.slice(0, 3).map((item, idx) => {
    const plain = unlinkMentions(item.text).text
    const oneLine = plain.replace(/\s+/g, " ").trim()
    const chars = Array.from(oneLine)
    const label = chars.length > 32 ? `${chars.slice(0, 32).join("")}…` : oneLine
    return { key: `pinned:${idx}:${item.at}`, label, prompt: plain, pinned: true }
  })
  return [
    ...pinned,
    { key: "review", label: t("newThread.starter.review"), prompt: t("newThread.starter.reviewPrompt"), pinned: false },
    { key: "plan", label: t("newThread.starter.plan"), prompt: t("newThread.starter.planPrompt"), pinned: false },
    { key: "bug", label: t("newThread.starter.bug"), prompt: t("newThread.starter.bugPrompt"), pinned: false },
    { key: "architecture", label: t("newThread.starter.architecture"), prompt: t("newThread.starter.architecturePrompt"), pinned: false },
  ]
})
function startWith(prompt: string): void {
  void composer.value?.insert(prompt)
}

/** The model picked here; until then, the directory's default, or a usable one in place of a default that cannot be used. */
const picked = ref<ModelId>()
const defaulted = ref<ModelId>()
const substitute = ref<ModelId>()
watch(cwd, async (dir, _previous, onCleanup) => {
  let stale = false
  onCleanup(() => { stale = true })
  defaulted.value = undefined
  if (dir !== "") sessions.rememberWorkspace(dir)
  const model = await models.defaultFor(dir)
  if (!mounted || stale || cwd.value !== dir) return
  defaulted.value = model
}, { immediate: true })
let fallbackSeq = 0
watch([defaulted, () => models.providers, () => models.error], async ([model], _previous, onCleanup) => {
  const seq = ++fallbackSeq
  let stale = false
  onCleanup(() => { stale = true })
  const dir = cwd.value
  const next = model !== undefined && models.unusable(model) ? await models.fallback(dir, model) : undefined
  if (!mounted || stale || seq !== fallbackSeq) return
  if (defaulted.value === model && cwd.value === dir) substitute.value = next
})
const model = computed(() => picked.value ?? substitute.value ?? defaulted.value)
/** Every provider was read and none offers a model, so a send could only fail. */
const noModel = computed(() => models.available && models.providers !== undefined && models.error === "" && models.providers.length === 0)
const reasoningEffort = ref<string>()
const serviceTier = ref<string>()
watch([() => model.value?.providerId, () => model.value?.modelId], () => {
  reasoningEffort.value = undefined
  serviceTier.value = undefined
})

function choose(dir: string): void {
  seeded = true
  cwd.value = dir
  composer.value?.focus()
}

function choosePreset(next: PermissionPreset): void {
  preset.value = next
  rememberNewSessionPreset(next)
}

/** What a failed send made: its worktree's directory, and the Session it started with the model, effort and plan mode it had. */
type Made = { directory: string, session?: { id: string, model: string, effort: string | undefined, serviceTier: string | undefined, planning: boolean } }
/**
 * What failed sends already made, by folder and branch, for their retry: making the worktree again
 * would stop at the branch it took, and the Session again would leave the first one behind.
 */
const made = new Map<string, Made>()

async function send(text: string, attachments: DraftAttachments): Promise<void> {
  if (cwd.value === "" && sessions.scratchRoot === undefined) throw new Error(t("newThread.workspaceRequired"))
  // Before a worktree is made for a Session that could not start.
  if (noModel.value) throw new Error(t("newThread.noModelError"))
  const chosen = cwd.value
  const wanted = worktree.value && inRepository.value ? branch.value.trim() || suggestedBranch : undefined
  const key = JSON.stringify([chosen, wanted ?? null])
  let record = made.get(key)
  if (record === undefined) {
    record = { directory: wanted === undefined ? chosen : (await git.createWorktree(chosen, wanted)).path }
    made.set(key, record)
  }
  // A worktree Session is listed under its main repository, which replaces a typed alias of it.
  if (record.directory !== chosen) sessions.rememberWorkspace(git.places[chosen]?.main ?? chosen, chosen)
  let sessionId: string
  try {
    sessionId = await start(record, chosen, text, attachments)
  } catch (cause) {
    // A Session deleted since the failed send cannot take it: a new one does.
    if (!(cause instanceof RpcError && cause.appError === "session_closed" && record.session !== undefined)) throw cause
    record.session = undefined
    sessionId = await start(record, chosen, text, attachments)
  }
  if (made.get(key) === record) made.delete(key)
  if (mounted && cwd.value === chosen) await router.push({ name: "chat-session", params: { sessionId } })
}

/** Starts the Session `record` holds, or a new one, and sends the first message; answers the Session's id. */
async function start(record: Made, chosen: string, text: string, attachments: DraftAttachments): Promise<string> {
  // A substitute is sent as shown: left out, the App Server would pick by its own order.
  const selected = picked.value ?? substitute.value ?? (reasoningEffort.value === undefined && serviceTier.value === undefined ? undefined : model.value)
  const shape = JSON.stringify(selected === undefined ? null : [selected.providerId, selected.modelId])
  const earlier = record.session
  let sessionId: string
  if (earlier === undefined) {
    sessionId = await sessions.create(record.directory, selected, reasoningEffort.value, chosen, serviceTier.value).catch((cause: unknown) => { throw modelFailure(cause) })
    record.session = { id: sessionId, model: shape, effort: reasoningEffort.value, serviceTier: serviceTier.value, planning: false }
  } else {
    // The Session made by the failed send takes what was chosen since.
    sessionId = earlier.id
    if (selected !== undefined && earlier.model !== shape) {
      await chat.setModel(sessionId, selected).catch((cause: unknown) => { throw modelFailure(cause) })
      earlier.model = shape
    }
    if (earlier.effort !== reasoningEffort.value) {
      await chat.setEffort(sessionId, reasoningEffort.value)
      earlier.effort = reasoningEffort.value
    }
    if (earlier.serviceTier !== serviceTier.value) {
      await chat.setServiceTier(sessionId, serviceTier.value)
      earlier.serviceTier = serviceTier.value
    }
  }
  chat.open(sessionId)
  // The server applies model-efficiency.autoCompactWindow on session.create; only an older server
  // without that source falls back to the browser preference (and a Session made before resets to Auto).
  if (!serverManagesAutoCompact()) {
    if (preferences.autoCompactWindow > 0) await chat.setAutoCompact(sessionId, preferences.autoCompactWindow).catch(() => undefined)
    else if (earlier !== undefined) await chat.setAutoCompact(sessionId, "auto").catch(() => undefined)
  }
  // The preset first: plan mode keeps the preset it replaces to restore on approval.
  if (permissionControl.value !== undefined) await chat.setPermission(sessionId, preset.value)
  if (record.session !== undefined && record.session.planning !== planning.value) {
    await chat.setPlanning(sessionId, planning.value)
    record.session.planning = planning.value
  }
  try {
    await chat.submit(sessionId, MAIN_BRANCH, text, attachments)
  } catch (cause) {
    // The message may be in the Session already: show it there, where the user can see whether it
    // arrived. The words stay in this page's draft with the note, for a send the user decides on.
    if (cause instanceof SubmitUnconfirmed && mounted && cwd.value === chosen) {
      toast.push({ tone: "info", title: cause.message })
      await router.push({ name: "chat-session", params: { sessionId } })
    }
    throw cause
  }
  return sessionId
}

/** The App Server's model resolution failures, in the page's words; any other failure as it came. */
function modelFailure(cause: unknown): unknown {
  if (!(cause instanceof RpcError) || cause.appError !== "provider_failed") return cause
  if (cause.message.includes("No available model")) return new Error(t("newThread.noModelError"))
  if (cause.message.includes("Explicit model is unavailable")) return new Error(t("newThread.modelUnavailable"))
  return cause
}
</script>

<template>
  <section ref="pageEl" class="new-session-page" @dragenter="onDragEnter">
    <div class="new-session-dragbar" data-tauri-drag-region="deep" aria-hidden="true" />
    <div class="new-session-body app-scroll-viewport">
      <div class="new-session-stage">
        <header class="new-session-hero">
          <BrandMark class="new-session-mark" />
          <h1 class="new-session-greeting" data-route-heading tabindex="-1">{{ t(greetingKey) }}</h1>
        </header>
        <div v-if="noModel" class="ui-banner new-session-no-model" data-tone="warning" role="status">
          <span>{{ t("newThread.noModel") }}</span>
          <RouterLink class="ui-button" data-variant="secondary" data-size="sm" :to="{ name: 'settings-providers' }">{{ t("newThread.setUpModels") }}</RouterLink>
        </div>
        <div class="new-session-composer">
          <ComposerPanel ref="composer" :placeholder="t('composer.describeTask')" :draft-key="`new:${cwd}`" :running="false" :model="model" :model-selectable="true" :send="send" :stores-pastes="true" :select-model="(next) => { picked = next }" :reasoning-effort="reasoningEffort" :select-effort="(value) => { reasoningEffort = value }" :service-tier="serviceTier" :select-service-tier="(value) => { serviceTier = value }" :list-skills="listSkills" :permission="permissionControl" :plan-mode="{ active: planning, toggle: () => { planning = !planning } }">
            <template #status>
              <EnvironmentMenu :cwd="cwd" @select="choose" @create="environmentDialog?.open()" @edit="(folder) => environmentDialog?.open(folder)" @add-host="sshDialog?.open()" @edit-host="(host) => sshDialog?.open(host)" />
              <template v-if="inRepository">
                <div class="ui-segmented worktree-mode" role="radiogroup" :aria-label="t('newThread.worktreeMode')" v-tooltip="t('git.newWorktreeHint')">
                  <button type="button" role="radio" :aria-checked="!worktree" @click="worktree = false">{{ t("newThread.local") }}</button>
                  <button type="button" role="radio" :aria-checked="worktree" @click="worktree = true">{{ t("newThread.worktree") }}</button>
                </div>
                <Transition name="worktree-reveal">
                  <input v-if="worktree" v-model="branch" class="ui-field worktree-branch" data-size="xs" type="text" spellcheck="false" autocapitalize="off" :placeholder="suggestedBranch" :aria-label="t('git.branchName')">
                </Transition>
              </template>
            </template>
          </ComposerPanel>
        </div>
        <div class="new-session-starters" role="group" :aria-label="t('newThread.quickStart')">
          <button v-for="starter in starters" :key="starter.key" type="button" class="ui-chip new-session-starter" :data-pinned="starter.pinned || undefined" :title="starter.pinned ? starter.prompt : undefined" @click="startWith(starter.prompt)"><Pin v-if="starter.pinned" :size="12" aria-hidden="true" />{{ starter.label }}</button>
        </div>
        <div v-if="recentWorkspaces.length > 1" class="new-session-workspaces" role="group" :aria-label="t('sidebar.workspaces')">
          <button v-for="workspace in recentWorkspaces" :key="workspace.cwd" type="button" class="ui-chip new-session-workspace-pill" :aria-pressed="workspace.cwd === cwd" :title="workspace.cwd" @click="choose(workspace.cwd)">
            <Laptop aria-hidden="true" />
            <span class="new-session-workspace-name">{{ workspace.name }}</span>
            <span v-if="workspaceBranch(workspace.cwd)" class="new-session-workspace-branch">
              <GitBranch aria-hidden="true" /><span>{{ workspaceBranch(workspace.cwd) }}</span>
            </span>
            <Check v-if="workspace.cwd === cwd" aria-hidden="true" />
          </button>
        </div>
      </div>
    </div>
    <EnvironmentDialog ref="environmentDialog" @created="choose" />
    <SshHostDialog v-if="canChooseWorkspace" ref="sshDialog" />
    <div v-if="dropping" class="chat-drop-zone" @dragenter.prevent @dragover.prevent="onDragOver" @dragleave.self="dropping = false" @drop.prevent="onDrop">
      <span class="chat-drop-label"><Paperclip aria-hidden="true" />{{ t("composer.dropFiles") }}</span>
    </div>
  </section>
</template>

<style scoped>
.new-session-page { position: relative; }
.chat-drop-zone { position: absolute; z-index: var(--z-popover); inset: 0; display: grid; place-items: center; background: color-mix(in oklab, var(--background) 70%, transparent); }
.chat-drop-zone::before { position: absolute; inset: var(--space-3); border: 1.5px dashed var(--primary); border-radius: var(--radius-xl); background: var(--primary-soft); content: ""; pointer-events: none; }
.chat-drop-label { position: relative; display: inline-flex; align-items: center; gap: var(--space-2); font-size: var(--text-md); font-weight: var(--weight-medium); pointer-events: none; }
.chat-drop-label svg { width: 18px; height: 18px; color: var(--primary); }
.new-session-no-model { flex-wrap: wrap; }
</style>
