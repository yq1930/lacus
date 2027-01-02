<script setup lang="ts">
import { computed, inject, onActivated, onBeforeUnmount, onDeactivated, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { useRouter } from "vue-router"
import { Check, Copy, ListPlus, LoaderCircle, Play } from "lucide-vue-next"
import { copyText } from "../clipboard"
import { useSessionState } from "../features/sidebar/session-state"
import { useSessionsStore } from "../stores/sessions"
import { useToastStore } from "../stores/toast"
import { parseTask, setTaskCard, taskCard, taskKey, useStartTask } from "../task-cards"
import { LINK_CONTEXT } from "./link-context"

/**
 * A reply's ```task block, which markstream hands here in place of its code
 * block: separate work the model suggests for later, as a card that starts it
 * in a new Session of the same folder, or sets it aside. While the block
 * streams, a line saying a task is being written; a block that holds no task,
 * or one outside a Session, stays code.
 */
defineOptions({ inheritAttrs: false })
const props = defineProps<{ node: { code?: string; raw?: string; loading?: boolean }; loading?: boolean }>()

const { t } = useI18n()
const router = useRouter()
const toast = useToastStore()
const sessions = useSessionsStore()
const stateOf = useSessionState()
const link = inject(LINK_CONTEXT, undefined)
const start = useStartTask()

const code = computed(() => (props.node.code ?? "").trim())
const streaming = computed(() => props.loading === true || props.node.loading === true)
const task = computed(() => streaming.value ? undefined : parseTask(code.value))
const sourceId = computed(() => link?.value?.sessionId)
const key = computed(() => task.value === undefined || sourceId.value === undefined ? undefined : taskKey(sourceId.value, task.value))
const state = computed(() => key.value === undefined ? undefined : taskCard(key.value))
/** The Session the card started, while it is still there. */
const started = computed(() => state.value?.session === undefined ? undefined : sessions.byId.get(state.value.session))
const starting = ref(false)
const copied = ref(false)
let copiedTimer: ReturnType<typeof setTimeout> | undefined
const startedState = computed(() => {
  const session = started.value
  if (session === undefined) return undefined
  const current = stateOf(session)
  if (current === "running") return { label: t("taskCard.state.running"), tone: "primary", dot: "running" }
  if (current === "waiting") return { label: t("taskCard.state.waiting"), tone: "warning", dot: "waiting" }
  if (current === "failed") return { label: t("taskCard.state.failed"), tone: "danger", dot: "failed" }
  return { label: t("taskCard.state.done"), tone: "success", dot: "idle" }
})

/**
 * The brief shows three lines until expanded; the toggle shows only when it has more.
 * Vue sets the ref to null when the card turns into the dismissed line, so the checks are on truthiness.
 */
const brief = ref<HTMLElement | null>(null)
const expanded = ref(false)
const clipped = ref(false)
let active = true
let unmounted = false
const sizes = new ResizeObserver(() => measure())
function measure(): void {
  const element = brief.value
  if (element && !expanded.value) clipped.value = element.scrollHeight > element.clientHeight + 1
}
watch(brief, (element, previous) => {
  if (previous) sizes.unobserve(previous)
  if (element && active) sizes.observe(element)
  if (active) measure()
}, { flush: "post" })
function clearTimers(): void {
  clearTimeout(copiedTimer)
  copiedTimer = undefined
  copied.value = false
}
onActivated(() => {
  active = true
  if (brief.value) sizes.observe(brief.value)
  measure()
})
onDeactivated(() => {
  active = false
  sizes.disconnect()
  clearTimers()
})
onBeforeUnmount(() => {
  unmounted = true
  active = false
  sizes.disconnect()
  clearTimers()
})

async function begin(): Promise<void> {
  const source = sourceId.value
  const suggested = task.value
  const card = key.value
  if (source === undefined || suggested === undefined || card === undefined || starting.value) return
  starting.value = true
  try {
    const sessionId = await start(source, suggested)
    setTaskCard(card, { session: sessionId })
    if (unmounted) return
    toast.push({ tone: "success", title: t("taskCard.started", { title: suggested.title }), action: { label: t("taskCard.open"), run: () => open(sessionId) } })
  } catch (cause) {
    if (!unmounted) toast.push({ tone: "danger", title: t("taskCard.startFailed"), description: cause instanceof Error ? cause.message : String(cause) })
  } finally {
    if (!unmounted) starting.value = false
  }
}

function open(sessionId: string): void {
  void router.push({ name: "chat-session", params: { sessionId } })
}

function dismiss(): void {
  if (key.value !== undefined) setTaskCard(key.value, {})
}

function restore(): void {
  if (key.value !== undefined) setTaskCard(key.value, undefined)
}

async function copy(): Promise<void> {
  if (task.value === undefined) return
  try {
    await copyText(task.value.prompt)
    copied.value = true
    clearTimeout(copiedTimer)
    copiedTimer = setTimeout(() => { copied.value = false }, 1500)
    toast.push({ tone: "success", title: t("taskCard.copied") })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}
</script>

<template>
  <div v-if="streaming" class="task-pending" role="status">
    <LoaderCircle class="is-spinning" aria-hidden="true" />
    <span>{{ t("taskCard.writing") }}</span>
  </div>
  <pre v-else-if="task === undefined || sourceId === undefined" class="task-code"><code>{{ code }}</code></pre>
  <p v-else-if="state !== undefined && state.session === undefined" class="task-dismissed">
    <span class="task-dismissed-text">{{ t("taskCard.dismissed", { title: task.title }) }}</span>
    <button type="button" class="ui-button" data-variant="link" @click="restore">{{ t("taskCard.undo") }}</button>
  </p>
  <section v-else class="task-card" :class="{ 'is-unstarted': state?.session === undefined }" :aria-label="t('taskCard.label')">
    <div class="task-card-head">
      <ListPlus aria-hidden="true" />
      <span>{{ t("taskCard.label") }}</span>
      <button type="button" class="ui-icon-button task-card-copy" data-variant="ghost" data-size="xs" :aria-label="t('taskCard.copy')" v-tooltip="t('taskCard.copy')" @click="copy">
        <Check v-if="copied" class="is-copied" aria-hidden="true" /><Copy v-else aria-hidden="true" />
      </button>
    </div>
    <p class="task-card-title">{{ task.title }}</p>
    <p ref="brief" class="task-card-brief" :data-expanded="expanded">{{ task.prompt }}</p>
    <button v-if="clipped || expanded" type="button" class="ui-button task-card-more" data-variant="link" :aria-expanded="expanded" @click="expanded = !expanded">
      {{ t(expanded ? "taskCard.less" : "taskCard.more") }}
    </button>
    <div class="task-card-actions">
      <template v-if="state?.session !== undefined">
        <span class="task-card-started"><Check aria-hidden="true" />{{ t("taskCard.startedHere") }}</span>
        <template v-if="started !== undefined">
          <span v-if="startedState !== undefined" class="ui-badge task-card-state" data-size="sm" :data-tone="startedState.tone">
            <i v-if="startedState.dot !== 'idle'" class="status-dot" :data-state="startedState.dot" aria-hidden="true" />{{ startedState.label }}
          </span>
          <button type="button" class="ui-button" data-variant="secondary" data-size="sm" @click="open(started.sessionId)">{{ t("taskCard.open") }}</button>
        </template>
      </template>
      <template v-else>
        <button type="button" class="ui-button" data-variant="primary" data-size="sm" :disabled="starting" :aria-busy="starting" @click="begin">
          <LoaderCircle v-if="starting" class="is-spinning" aria-hidden="true" />
          <Play v-else aria-hidden="true" />
          {{ t(starting ? "taskCard.starting" : "taskCard.start") }}
        </button>
        <button type="button" class="ui-button" data-variant="ghost" data-size="sm" :disabled="starting" @click="dismiss">{{ t("taskCard.dismiss") }}</button>
      </template>
    </div>
  </section>
</template>

<style scoped>
.task-pending { display: flex; align-items: center; gap: var(--space-2); min-height: var(--control-lg); margin: var(--space-3) 0; padding: 0 var(--space-3); border: 1px dashed var(--border); border-radius: var(--radius-lg); color: var(--muted-foreground); font-size: var(--text-sm); }
.task-pending > svg { width: 14px; height: 14px; flex: none; }
.task-code { max-height: 360px; margin: var(--space-3) 0; overflow: auto; padding: var(--space-3); border-radius: var(--radius-lg); background: var(--muted); font: var(--text-sm)/var(--leading-mono) var(--font-mono); white-space: pre-wrap; overflow-wrap: anywhere; }
.task-card { margin: var(--space-3) 0; padding: var(--space-3) 14px 14px; border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--card); box-shadow: var(--shadow-xs); }
.task-card.is-unstarted { border-left: 3px solid var(--primary); }
.task-card-head { display: flex; align-items: center; gap: var(--space-1); min-height: var(--control-xs); color: var(--primary-ink); font-size: var(--text-xs); font-weight: var(--weight-medium); }
.task-card-head > svg { width: 14px; height: 14px; flex: none; }
.task-card-copy { margin-left: auto; }
.task-card-copy .is-copied { color: var(--success); }
.task-card-title { margin: var(--space-1) 0 0; color: var(--foreground); font-size: var(--text-md); font-weight: var(--weight-semibold); overflow-wrap: anywhere; }
/* Folded, the brief runs on as one paragraph: a blank line of it would leave the third line an ellipsis alone. */
.task-card-brief { display: -webkit-box; margin: var(--space-1) 0 0; overflow: hidden; color: var(--fg-2); font-size: var(--text-sm); overflow-wrap: anywhere; -webkit-box-orient: vertical; -webkit-line-clamp: 3; line-clamp: 3; }
.task-card-brief[data-expanded="true"] { display: block; white-space: pre-wrap; -webkit-line-clamp: unset; line-clamp: unset; }
.task-card-more { margin-top: var(--space-1); font-size: var(--text-xs); }
.task-card-actions { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); margin-top: var(--space-3); }
.task-card-started { display: inline-flex; align-items: center; gap: var(--space-1); color: var(--success); font-size: var(--text-sm); font-weight: var(--weight-medium); }
.task-card-started > svg { width: 14px; height: 14px; flex: none; }
.task-card-state { gap: 4px; }
.task-dismissed { display: flex; align-items: center; gap: var(--space-2); margin: var(--space-2) 0; color: var(--muted-foreground); font-size: var(--text-sm); }
.task-dismissed-text { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
</style>
