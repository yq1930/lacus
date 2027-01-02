<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onDeactivated, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ArrowDown, ArrowDownToLine, ArrowUp, Paperclip } from "lucide-vue-next"
import { shortcutContext } from "../../../app/shortcuts"
import { useDialogImeGuard } from "../../../components/dialog-ime"
import type { QueuedInput } from "../../../rpc/protocol"
import { isLoadedSkillBlock } from "../../../rpc/read-events"
import { useSecretMask } from "../../../secret-mask"
import { useChatStore } from "../../../stores/chat"
import { useToastStore } from "../../../stores/toast"
import { useComposerDrafts } from "./composer-drafts"
import { restoreQueued } from "./queued-draft"

const props = defineProps<{ sessionId: string; items: readonly QueuedInput[]; running: boolean; editable: boolean }>()
const emit = defineEmits<{ pulled: [] }>()
const { t } = useI18n()
const shown = useSecretMask()
const ime = useDialogImeGuard()
const chat = useChatStore()
const toast = useToastStore()
const drafts = useComposerDrafts()
const busy = ref(false)
/** The message being edited and its words, kept while another page shows. */
const kept = computed(() => drafts.keep(`session:${props.sessionId}:queue`, () => ({ editing: undefined as { item: QueuedInput; text: string } | undefined })))
const draft = computed({ get: () => kept.value.editing, set: (value) => { kept.value.editing = value } })
const editor = ref<HTMLTextAreaElement>()
const notHeld = ref(false)
const expandedId = ref<string>()
let editButton: HTMLElement | undefined
let unmounted = false
let activeOp = 0
const hasAttachments = computed(() => draft.value?.item.user.content.some((block) => block.type !== "text") === true)
const unavailable = computed(() => notHeld.value || (draft.value !== undefined && !props.items.some((item) => item.id === draft.value?.item.id)))
function textOf(item: QueuedInput): string {
  return item.text
}
function attachmentCount(item: QueuedInput): number {
  return item.user.content.filter((block) => block.type !== "text").length
}
function lineCount(value: string): number {
  return value === "" ? 0 : value.split("\n").length
}
function itemMeta(item: QueuedInput): { lines: number; chars: number } {
  const text = textOf(item)
  return { lines: lineCount(text), chars: text.length }
}
let expandClickTimer: ReturnType<typeof setTimeout> | undefined
function clearExpandClickTimer(): void {
  if (expandClickTimer !== undefined) {
    clearTimeout(expandClickTimer)
    expandClickTimer = undefined
  }
}
function toggleExpanded(id: string): void {
  expandedId.value = expandedId.value === id ? undefined : id
}
function onItemTextClick(id: string, event: MouseEvent): void {
  clearExpandClickTimer()
  // Delay mouse single-click expansion slightly when double-click-to-edit is active
  // so the second click doesn't miss a collapsing/shifting button; keep keyboard (detail === 0) instant.
  if (props.editable && !busy.value && draft.value === undefined && event.detail === 1) {
    expandClickTimer = setTimeout(() => {
      expandClickTimer = undefined
      toggleExpanded(id)
    }, 220)
    return
  }
  toggleExpanded(id)
}
function onItemTextDblClick(item: QueuedInput, event: MouseEvent): void {
  clearExpandClickTimer()
  if (props.editable && !busy.value && draft.value === undefined) void edit(item, event)
}
watch(() => props.sessionId, () => {
  clearExpandClickTimer()
  ++activeOp
  expandedId.value = undefined
  notHeld.value = false
  editButton = undefined
  busy.value = false
  ime.composing.value = false
})

async function edit(item: QueuedInput, event: MouseEvent): Promise<void> {
  ime.composing.value = false
  editButton = typeof HTMLElement !== "undefined" && event.currentTarget instanceof HTMLElement ? event.currentTarget : undefined
  draft.value = { item, text: textOf(item) }
  notHeld.value = false
  await nextTick()
  editor.value?.focus()
}

async function closeEditor(): Promise<void> {
  ime.composing.value = false
  draft.value = undefined
  await nextTick()
  editButton?.focus()
  editButton = undefined
}

async function save(): Promise<void> {
  const editing = draft.value
  if (busy.value || unavailable.value || editing === undefined) return
  const content = contentOf(editing)
  if (content.length === 0) return
  const sessionId = props.sessionId
  const targetKept = kept.value
  const op = ++activeOp
  busy.value = true
  try {
    const result = await chat.editQueuedInput(sessionId, editing.item.id, { content })
    if (unmounted) return
    if (result.status === "edited") {
      if (op === activeOp && props.sessionId === sessionId) void closeEditor()
      else if (targetKept.editing === editing) targetKept.editing = undefined
    } else if (op === activeOp && props.sessionId === sessionId) {
      notHeld.value = true
    }
  } catch (cause) {
    if (unmounted) return
    toast.push({ tone: "danger", title: t("command.failed"), description: cause instanceof Error ? cause.message : String(cause) })
  } finally {
    if (!unmounted && op === activeOp && props.sessionId === sessionId) busy.value = false
  }
}

function contentOf(editing: { item: QueuedInput; text: string }): Array<Record<string, unknown>> {
  const attachments = editing.item.user.content
    .filter((block) => block.type !== "text")
    .map((block) => ({ ...block }))
  const hasText = editing.text.trim() !== ""
  if (!hasText && attachments.length === 0) return []
  // Loaded Skill blocks stay out so `$skill:` edits/removals are re-evaluated by SkillSubmitCheck.
  return [
    ...(hasText ? [{ type: "text", text: editing.text }] : []),
    ...attachments,
  ]
}

async function saveAndSteer(): Promise<void> {
  const editing = draft.value
  if (busy.value || unavailable.value || editing === undefined || !props.running) return
  const content = contentOf(editing)
  if (content.length === 0) return
  const sessionId = props.sessionId
  const targetKept = kept.value
  const op = ++activeOp
  busy.value = true
  try {
    const result = await chat.withdrawInput(sessionId, editing.item.id, { content })
    if (unmounted) return
    if (result.status === "deleted") {
      if (op === activeOp && props.sessionId === sessionId) await closeEditor()
      else if (targetKept.editing === editing) targetKept.editing = undefined
      if (unmounted) return
      toast.push({ tone: "success", title: t("queue.steerSaved") })
    } else if (result.steer !== undefined) {
      // The message was already adopted by the run; the edited text went in as a new steer.
      if (op === activeOp && props.sessionId === sessionId) await closeEditor()
      else if (targetKept.editing === editing) targetKept.editing = undefined
      if (unmounted) return
      toast.push({ tone: "info", title: t("queue.notHeldSteered") })
    } else {
      if (op === activeOp && props.sessionId === sessionId) notHeld.value = true
      toast.push({ tone: "info", title: t("queue.notHeld") })
    }
  } catch (cause) {
    if (unmounted) return
    toast.push({ tone: "danger", title: t("command.failed"), description: cause instanceof Error ? cause.message : String(cause) })
  } finally {
    if (!unmounted && op === activeOp && props.sessionId === sessionId) busy.value = false
  }
}

function editKeys(event: KeyboardEvent): void {
  if (ime.active(event)) {
    if (event.key === "Escape") {
      event.preventDefault()
      event.stopPropagation()
    }
    return
  }
  if (event.key === "Escape") {
    event.preventDefault()
    event.stopPropagation()
    if (!busy.value) void closeEditor()
  } else if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
    event.preventDefault()
    event.stopPropagation()
    if (props.running) void saveAndSteer()
    else void save()
  }
}

async function pullToDraft(item: QueuedInput): Promise<void> {
  if (busy.value) return
  const op = ++activeOp
  busy.value = true
  const sessionId = props.sessionId
  try {
    const result = await chat.withdrawInput(sessionId, item.id, undefined)
    if (result.status === "deleted") {
      restoreQueued(drafts.get(`session:${sessionId}:main`), [item])
      if (!unmounted && props.sessionId === sessionId) emit("pulled")
    } else if (!unmounted) {
      toast.push({ tone: "info", title: t("queue.notHeld") })
    }
  } catch (cause) {
    if (!unmounted) toast.push({ tone: "danger", title: t("command.failed"), description: cause instanceof Error ? cause.message : String(cause) })
  } finally {
    if (!unmounted && op === activeOp && props.sessionId === sessionId) busy.value = false
  }
}

async function withdraw(item: QueuedInput, steer: boolean): Promise<void> {
  if (busy.value) return
  const op = ++activeOp
  busy.value = true
  // The toast outlives this page: its action puts the words back in the Session they were queued in.
  const sessionId = props.sessionId
  try {
    const result = await chat.withdrawInput(sessionId, item.id, steer ? item.user : undefined)
    if (unmounted) return
    if (result.status === "notHeld") toast.push({ tone: "info", title: t(steer && result.steer !== undefined ? "queue.notHeldSteered" : "queue.notHeld") })
    else if (steer && result.steer !== undefined) toast.push({ tone: "success", title: t("queue.steerSent") })
    else if (!steer) toast.push({ tone: "info", title: t("queue.removed"), action: { label: t("queue.putBack"), run: () => restoreQueued(drafts.get(`session:${sessionId}:main`), [item]) } })
  } catch (cause) {
    if (unmounted) return
    toast.push({ tone: "danger", title: t("command.failed"), description: cause instanceof Error ? cause.message : String(cause) })
  } finally {
    if (!unmounted && op === activeOp && props.sessionId === sessionId) busy.value = false
  }
}

function editableContentOf(item: QueuedInput): Array<Record<string, unknown>> {
  return item.user.content
    .filter((block, index) => !isLoadedSkillBlock(block, index))
    .map((block) => ({ ...block }))
}

async function moveItem(index: number, delta: -1 | 1): Promise<void> {
  const targetIndex = index + delta
  if (busy.value || !props.editable || draft.value !== undefined || targetIndex < 0 || targetIndex >= props.items.length) return
  const first = props.items[index]!
  const second = props.items[targetIndex]!
  const firstPayload = { content: editableContentOf(first) }
  const secondPayload = { content: editableContentOf(second) }
  const sessionId = props.sessionId
  const op = ++activeOp
  busy.value = true
  let rollbackId: string | undefined
  try {
    const res1 = await chat.editQueuedInput(sessionId, first.id, secondPayload)
    if (res1.status !== "edited") {
      if (!unmounted) toast.push({ tone: "info", title: t("queue.notHeld") })
      return
    }
    rollbackId = res1.inputId ?? first.id
    const res2 = await chat.editQueuedInput(sessionId, second.id, firstPayload)
    if (res2.status !== "edited") {
      if (rollbackId !== undefined) {
        await chat.editQueuedInput(sessionId, rollbackId, firstPayload).catch(() => undefined)
      }
      if (!unmounted) toast.push({ tone: "info", title: t("queue.notHeld") })
    }
  } catch (cause) {
    if (rollbackId !== undefined) {
      await chat.editQueuedInput(sessionId, rollbackId, firstPayload).catch(() => undefined)
    }
    if (!unmounted) toast.push({ tone: "danger", title: t("command.failed"), description: cause instanceof Error ? cause.message : String(cause) })
  } finally {
    if (!unmounted && op === activeOp && props.sessionId === sessionId) busy.value = false
  }
}

function mergeContent(items: readonly QueuedInput[]): Array<Record<string, unknown>> {
  const texts = items.map((item) => textOf(item).trim()).filter((value) => value !== "")
  const attachments = items.flatMap((item) =>
    item.user.content.filter((block) => block.type !== "text").map((block) => ({ ...block })),
  )
  // Keep loaded Skill blocks out so `$skill:` references are cleanly re-evaluated
  // by SkillSubmitCheck instead of being duplicated on edit.
  return [
    ...(texts.length > 0 ? [{ type: "text", text: texts.join("\n\n") }] : []),
    ...attachments,
  ]
}

async function mergeAll(): Promise<void> {
  if (busy.value || !props.editable || props.items.length < 2) return
  const snapshot = [...props.items]
  const first = snapshot[0]!
  const rest = snapshot.slice(1)
  const content = mergeContent(snapshot)
  if (content.length === 0) return
  const op = ++activeOp
  busy.value = true
  const sessionId = props.sessionId
  try {
    const edited = await chat.editQueuedInput(sessionId, first.id, { content })
    if (edited.status !== "edited") {
      if (!unmounted) toast.push({ tone: "info", title: t("queue.notHeld") })
      return
    }
    const outcomes = await Promise.allSettled(rest.map((item) => chat.withdrawInput(sessionId, item.id, undefined)))
    if (unmounted) return
    const removed = new Set<QueuedInput>()
    outcomes.forEach((outcome, index) => {
      if (outcome.status === "fulfilled" && outcome.value.status === "deleted") removed.add(rest[index]!)
    })
    const remaining = rest.length - removed.size
    if (remaining > 0) {
      // Items the run adopted keep their own copy: the merged message holds only what was removed.
      const kept = mergeContent([first, ...rest.filter((item) => removed.has(item))])
      try {
        const corrected = await chat.editQueuedInput(sessionId, edited.inputId ?? first.id, { content: kept })
        if (unmounted) return
        if (corrected.status === "notHeld") {
          toast.push({ tone: "info", title: t("queue.notHeld") })
          return
        }
      } catch (cause) {
        if (!unmounted) toast.push({ tone: "danger", title: t("command.failed"), description: cause instanceof Error ? cause.message : String(cause) })
        return
      }
      toast.push({ tone: "info", title: t("queue.mergePartial", { merged: removed.size + 1, remaining }) })
    } else {
      toast.push({ tone: "success", title: t("queue.merged", { count: snapshot.length }) })
    }
  } catch (cause) {
    if (unmounted) return
    toast.push({ tone: "danger", title: t("command.failed"), description: cause instanceof Error ? cause.message : String(cause) })
  } finally {
    if (!unmounted && op === activeOp && props.sessionId === sessionId) busy.value = false
  }
}

async function withdrawAll(): Promise<void> {
  if (busy.value || props.items.length < 2) return
  const op = ++activeOp
  busy.value = true
  const sessionId = props.sessionId
  const snapshot = [...props.items]
  try {
    const outcomes = await Promise.allSettled(snapshot.map((item) => chat.withdrawInput(sessionId, item.id, undefined)))
    const restored: QueuedInput[] = []
    let started = 0
    let failed = 0
    outcomes.forEach((outcome, index) => {
      const item = snapshot[index]!
      if (outcome.status === "fulfilled" && outcome.value.status === "deleted") restored.push(item)
      else if (outcome.status === "fulfilled" && outcome.value.status === "notHeld") started++
      else failed++
    })
    if (restored.length > 0) restoreQueued(drafts.get(`session:${sessionId}:main`), restored)
    if (unmounted) return
    if (started > 0) {
      toast.push({
        tone: "info",
        title: t("queue.withdrawAllSkipped", { count: started }, started),
        ...(restored.length > 0 ? { description: t("queue.withdrawAllRestored", { count: restored.length }, restored.length) } : {}),
      })
    } else if (restored.length > 0) {
      toast.push({ tone: "info", title: t("queue.withdrawAllDone", { count: restored.length }, restored.length) })
    }
    if (failed > 0) toast.push({ tone: "danger", title: t("queue.withdrawAllFailed", { count: failed }, failed) })
  } catch (cause) {
    if (unmounted) return
    toast.push({ tone: "danger", title: t("command.failed"), description: cause instanceof Error ? cause.message : String(cause) })
  } finally {
    if (!unmounted && op === activeOp && props.sessionId === sessionId) busy.value = false
  }
}
onDeactivated(() => {
  clearExpandClickTimer()
  ime.composing.value = false
})
onBeforeUnmount(() => {
  clearExpandClickTimer()
  unmounted = true
})
</script>

<template>
  <div v-if="items.length || draft" class="queued-dock">
    <section class="queued-inputs" :aria-label="t('queue.title')">
      <div class="queued-title">
        <span class="queued-title-label">{{ t("queue.title") }}</span>
        <span v-if="items.length >= 2" class="ui-badge queued-count-pill" data-tone="primary" data-size="sm" data-mono>{{ items.length }}</span>
        <span v-if="items.length > 0" class="queued-pull-hint"><kbd class="ui-kbd">↑</kbd> {{ t("queue.pullHint") }}</span>
        <div v-if="items.length >= 2" class="queued-title-actions">
          <button v-if="editable" type="button" class="ui-button queued-merge-all" data-variant="ghost" data-size="xs" :disabled="busy || draft !== undefined" @click="mergeAll">{{ t("queue.mergeAll") }}</button>
          <button type="button" class="ui-button queued-withdraw-all" data-variant="ghost" data-size="xs" :disabled="busy" @click="withdrawAll">{{ t("queue.withdrawAll") }}</button>
        </div>
      </div>
      <ol class="queued-list">
        <li v-for="(item, index) in items" :key="item.id" class="queued-item" :data-expanded="expandedId === item.id || undefined">
          <span class="queued-index">{{ index + 1 }}</span>
          <span v-if="running && index === 0" class="ui-badge queued-next-badge" data-tone="primary" data-size="sm">{{ t("queue.next") }}</span>
          <button
            type="button"
            class="queued-text"
            :class="{ 'is-expanded': expandedId === item.id }"
            :aria-expanded="expandedId === item.id"
            :title="expandedId === item.id ? (editable ? t('queue.dblclickEdit') : undefined) : (item.text.trim() === '' ? t('message.image') : shown(item.text))"
            @click="onItemTextClick(item.id, $event)"
            @dblclick.stop="onItemTextDblClick(item, $event)"
          >{{ item.text.trim() === "" ? t("message.image") : shown(item.text) }}</button>
          <span v-if="expandedId === item.id" class="ui-badge queued-expand-meta" data-size="sm" data-mono>{{ t("queue.messageMeta", itemMeta(item)) }}</span>
          <span v-if="attachmentCount(item) > 0" class="ui-badge queue-attachments" data-size="sm" :title="t('queue.attachments', { count: attachmentCount(item) }, attachmentCount(item))"><Paperclip :size="11" aria-hidden="true" />{{ attachmentCount(item) }}</span>
          <span v-for="skill in item.skills" :key="skill" class="queued-skill">{{ t("message.skillLoaded", { name: skill }) }}</span>
          <span v-if="editable && items.length >= 2" class="queued-reorder">
            <button type="button" class="ui-icon-button" data-size="xs" data-variant="ghost" :disabled="busy || draft !== undefined || index === 0" :aria-label="t('queue.moveUp')" v-tooltip="t('queue.moveUp')" @click="moveItem(index, -1)"><ArrowUp aria-hidden="true" /></button>
            <button type="button" class="ui-icon-button" data-size="xs" data-variant="ghost" :disabled="busy || draft !== undefined || index === items.length - 1" :aria-label="t('queue.moveDown')" v-tooltip="t('queue.moveDown')" @click="moveItem(index, 1)"><ArrowDown aria-hidden="true" /></button>
          </span>
          <button type="button" class="ui-icon-button queued-pull-btn" data-size="xs" data-variant="ghost" :disabled="busy || draft !== undefined" :aria-label="t('queue.pullToDraft')" v-tooltip="t('queue.pullToDraft')" @click="pullToDraft(item)"><ArrowDownToLine aria-hidden="true" /></button>
          <button v-if="editable" type="button" class="ui-button" data-size="sm" data-variant="ghost" :disabled="busy || draft !== undefined" @click="edit(item, $event)">{{ t("queue.edit") }}</button>
          <button v-if="running" type="button" class="ui-button" data-size="sm" data-variant="secondary" :disabled="busy" @click="withdraw(item, true)">{{ t("queue.steer") }}</button>
          <button type="button" class="ui-button" data-size="sm" data-variant="ghost" :disabled="busy" @click="withdraw(item, false)">{{ t("queue.remove") }}</button>
        </li>
      </ol>
      <form v-if="draft" class="queue-editor" @submit.prevent="save" @keydown="editKeys">
        <textarea ref="editor" v-model="draft.text" class="ui-field" data-size="md" rows="3" :readonly="busy" :aria-label="t('queue.editMessage')" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" @blur="ime.composing.value = false" />
        <p v-if="unavailable && !busy" class="queue-edit-status" role="status">{{ t("queue.editUnavailable") }}</p>
        <div class="queue-edit-actions">
          <button type="button" class="ui-button" data-size="sm" data-variant="ghost" :disabled="busy" @click="closeEditor">{{ t("common.cancel") }}</button>
          <button v-if="running" type="button" class="ui-button queue-steer-save" data-size="sm" data-variant="secondary" :disabled="busy || unavailable || (!draft.text.trim() && !hasAttachments)" @click="saveAndSteer">
            {{ t("queue.saveAndSteer") }}<kbd class="ui-kbd">{{ shortcutContext().mac ? '⌘Enter' : 'Ctrl+Enter' }}</kbd>
          </button>
          <button type="submit" class="ui-button queue-save-btn" data-size="sm" data-variant="primary" :disabled="busy || unavailable || (!draft.text.trim() && !hasAttachments)">
            {{ t("common.save") }}<kbd v-if="!running" class="ui-kbd">{{ shortcutContext().mac ? '⌘↵' : 'Ctrl+↵' }}</kbd>
          </button>
        </div>
      </form>
    </section>
  </div>
</template>

<style scoped>
.queued-inputs { display: grid; gap: var(--space-1); padding: var(--space-2) var(--space-3); border: 1px dashed var(--border); border-radius: var(--radius-lg); background: var(--muted); font-size: var(--text-sm); animation: ui-rise-in var(--duration-popover) var(--ease-spring) both; }
.queued-title { display: flex; min-width: 0; align-items: center; gap: var(--space-2); color: var(--muted-foreground); font-size: var(--text-xs); font-weight: var(--weight-medium); }
.queued-title-label { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.queued-count-pill { flex: none; font-family: var(--font-mono); font-variant-numeric: tabular-nums; }
.queued-pull-hint { display: inline-flex; flex: none; align-items: center; gap: 4px; color: var(--muted-foreground); font-size: var(--text-2xs); font-weight: var(--weight-regular); white-space: nowrap; }
.queued-pull-hint .ui-kbd { height: 15px; min-width: 15px; padding: 0 3px; font-size: 10px; }
.queued-pull-btn { flex: none; color: var(--muted-foreground); }
.queued-pull-btn:hover:not(:disabled) { color: var(--primary-ink); }
.queued-title-actions { display: inline-flex; flex: none; align-items: center; gap: 2px; margin-left: auto; }
.queued-merge-all, .queued-withdraw-all { flex: none; color: var(--primary-ink); }
.queued-merge-all:hover:not(:disabled), .queued-withdraw-all:hover:not(:disabled) { background: var(--primary-soft); color: var(--primary-ink); }
.queued-list { display: grid; gap: var(--space-1); margin: 0; padding: 0; list-style: none; }
.queued-item { display: flex; min-width: 0; align-items: center; gap: var(--space-2); }
.queued-item[data-expanded] { align-items: flex-start; }
.queued-item[data-expanded] > .queued-index, .queued-item[data-expanded] > .ui-button, .queued-item[data-expanded] > .ui-badge { margin-top: 1px; }
.queued-index { display: inline-flex; min-width: 18px; height: 18px; flex: none; align-items: center; justify-content: center; padding: 0 5px; border-radius: var(--radius-pill); background: var(--primary-soft); color: var(--primary-ink); font-family: var(--font-mono); font-size: var(--text-2xs); font-weight: var(--weight-medium); font-variant-numeric: tabular-nums; line-height: 1.15; }
.queued-next-badge { flex: none; }
.queue-save-btn { gap: 6px; }
.queue-save-btn .ui-kbd { height: 16px; min-width: 16px; padding: 0 4px; border-color: color-mix(in oklab, var(--primary-foreground) 35%, transparent); background: color-mix(in oklab, var(--primary-foreground) 16%, transparent); color: var(--primary-foreground); }
.queued-text { min-width: 0; flex: 1; padding: 0; overflow: hidden; border: 0; border-radius: var(--control-xs-radius); background: transparent; color: inherit; font: inherit; line-height: var(--leading-snug); text-align: left; text-overflow: ellipsis; white-space: nowrap; cursor: pointer; transition: color var(--duration-hover) ease; }
.queued-text:hover { color: var(--primary-ink); }
.queued-text:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.queued-text.is-expanded { overflow: visible; text-overflow: clip; white-space: pre-wrap; overflow-wrap: anywhere; }
.queued-expand-meta { flex: none; font-family: var(--font-mono); font-variant-numeric: tabular-nums; }
.queued-reorder { display: inline-flex; flex: none; align-items: center; gap: 1px; }
.queued-skill { color: var(--muted-foreground); font-size: var(--text-xs); white-space: nowrap; }
.queue-attachments { gap: 2px; padding: 0 5px; font-family: var(--font-mono); font-variant-numeric: tabular-nums; }
.queue-editor { display: grid; gap: var(--space-2); margin-top: var(--space-1); }
.queue-editor .ui-field { max-height: 180px; resize: vertical; }
.queue-edit-actions { display: flex; justify-content: flex-end; gap: var(--space-2); }
.ui-button.queue-steer-save[data-variant="secondary"] { gap: 6px; border-color: color-mix(in oklab, var(--primary) 45%, var(--border)); background: var(--primary-soft); color: var(--primary-ink); }
.ui-button.queue-steer-save[data-variant="secondary"]:hover:not(:disabled) { border-color: var(--primary); background: color-mix(in oklab, var(--primary) 16%, var(--card)); color: var(--primary-ink); }
.queue-steer-save .ui-kbd { height: 16px; min-width: 16px; padding: 0 4px; }
.queue-edit-status { margin: 0; color: var(--muted-foreground); }
@media (prefers-reduced-motion: reduce) {
  .queued-inputs { animation: none; }
  .queued-text { transition: none; }
}
</style>
