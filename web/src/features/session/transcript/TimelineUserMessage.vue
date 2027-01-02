<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onDeactivated, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { Check, ChevronDown, Copy, GitBranch, Pencil, Quote, Repeat, Undo2, X } from "lucide-vue-next"
import { copyText } from "../../../clipboard"
import { useDialogImeGuard } from "../../../components/dialog-ime"
import { linkMentions, unlinkMentions, type FileMention } from "../../../mentions"
import type { ImageBlock } from "../../../rpc/protocol"
import type { MessageEditing } from "../rewind"
import { useSecretMask } from "../../../secret-mask"
import { withoutLoadedReferences } from "../../../skill-references"
import { formatTimelineTimestamp } from "./timeline-time"
import { useToastStore } from "../../../stores/toast"

/**
 * `reveal`: the find bar's current match falls in the message, which opens past its clipped height.
 * `loopRun`: the message is that run of the line's `/loop`, which a label above it says.
 * `rewindable`: the Session can go back to before the message (rewind.ts), its code, its conversation or both.
 * `edit`: the message, under its row key `rowKey`, can be edited in place and sent instead, as Claude Code's
 * Rewind and send (use-rewind.ts `resend`); `editBlocked` says why not now.
 */
const props = defineProps<{ text: string; skills?: string[]; images?: readonly ImageBlock[]; at: number; quotable: boolean; branchable: boolean; rewindable?: boolean; edit?: MessageEditing; editBlocked?: string; rowKey?: string; reveal?: boolean; loopRun?: number }>()
const emit = defineEmits<{ quote: [text: string]; branch: [text: string]; rewind: []; openImage: [src: string, gallery?: { items: readonly string[]; index: number }] }>()
const { t, locale } = useI18n()
const toast = useToastStore()
const shown = useSecretMask()
const ime = useDialogImeGuard()
const content = ref<HTMLElement>()
const overflows = ref(false)
const expanded = ref(false)
watch(() => props.reveal, (reveal) => { if (reveal) expanded.value = true }, { immediate: true })
const copied = ref(false)
let copiedTimer: ReturnType<typeof setTimeout> | undefined
let editSeq = 0
let unmounted = false

const sentTime = computed(() => formatTimelineTimestamp(new Date(props.at), locale.value))
const hasText = computed(() => props.text.trim() !== "")
/** What the bubble shows: the text without the references of the Skills the message loaded, which the lines under it name. */
const words = computed(() => withoutLoadedReferences(props.text, props.skills ?? []))
const sources = computed(() => (props.images ?? []).map((image) => `data:${image.source.mediaType};base64,${image.source.data}`))
const totalLines = computed(() => props.text === "" ? 0 : props.text.split("\n").length)

// Long messages clip at 300px until expanded, measured as the bubble shows: at once, or when an edit closes.
watch(content, (element) => { if (element) overflows.value = element.scrollHeight > 300 }, { flush: "post" })

/** The edit under way: its words with file links as `@path` again, the pictures kept, and whether the files since go back too. */
const editing = ref(false)
const draft = ref("")
const kept = ref<ImageBlock[]>([])
let mentions: FileMention[] = []
const restoreCode = ref(false)
/** The files changed since that could be restored, read when the edit opens. */
const restoreCount = ref(0)
const sending = ref(false)
const failure = ref("")
const field = ref<HTMLTextAreaElement>()
const editButton = ref<HTMLButtonElement>()
const editable = computed(() => props.edit !== undefined && props.rowKey !== undefined && props.editBlocked === undefined)
const sendable = computed(() => !sending.value && props.edit !== undefined && props.editBlocked === undefined && (draft.value.trim() !== "" || kept.value.length > 0))
const keptSources = computed(() => kept.value.map((image) => `data:${image.source.mediaType};base64,${image.source.data}`))
const originalDraft = computed(() => unlinkMentions(props.text).text)
const draftDelta = computed(() => {
  if (!editing.value) return undefined
  const before = originalDraft.value
  const after = draft.value
  if (before === after) return undefined
  let start = 0
  while (start < before.length && start < after.length && before[start] === after[start]) start++
  let endBefore = before.length - 1
  let endAfter = after.length - 1
  while (endBefore >= start && endAfter >= start && before[endBefore] === after[endAfter]) {
    endBefore--
    endAfter--
  }
  const added = Math.max(0, endAfter - start + 1)
  const removed = Math.max(0, endBefore - start + 1)
  return {
    added,
    removed,
    text: [added > 0 ? `+${added}` : "", removed > 0 ? `−${removed}` : ""].filter(Boolean).join(" / "),
  }
})

// The list lets go of rows far from view: an edit under way waits in `parked` and comes back as it was left.
const parked = props.rowKey === undefined ? undefined : props.edit?.parked.get(props.rowKey)
if (parked !== undefined && props.rowKey !== undefined) {
  props.edit?.parked.delete(props.rowKey)
  draft.value = parked.draft
  mentions = parked.mentions
  kept.value = parked.images
  restoreCode.value = parked.restoreCode
  restoreCount.value = parked.restoreCount
  editing.value = true
}
function resetTransientState(): void {
  clearTimeout(copiedTimer)
  copiedTimer = undefined
  copied.value = false
  ime.composing.value = false
}
onDeactivated(resetTransientState)
onBeforeUnmount(() => {
  unmounted = true
  ++editSeq
  resetTransientState()
  const key = props.rowKey
  if (editing.value && key !== undefined) props.edit?.parked.set(key, { draft: draft.value, mentions, images: kept.value, restoreCode: restoreCode.value, restoreCount: restoreCount.value })
})

/** Opens the edit, from the row's button or the message menu; an edit already open takes the focus again. */
function startEdit(): void {
  if (editing.value) {
    field.value?.focus()
    return
  }
  if (!editable.value) return
  const plain = unlinkMentions(props.text)
  draft.value = plain.text
  mentions = plain.mentions
  kept.value = [...(props.images ?? [])]
  restoreCode.value = false
  restoreCount.value = 0
  failure.value = ""
  editing.value = true
  const seq = ++editSeq
  const key = props.rowKey
  if (key !== undefined) props.edit?.restorable(key).then((count) => {
    if (!unmounted && editing.value && seq === editSeq) restoreCount.value = count
  }, () => {})
  void nextTick(() => {
    const element = field.value
    if (!element) return
    element.focus()
    element.setSelectionRange(element.value.length, element.value.length)
  })
}

function cancelEdit(): void {
  editing.value = false
  failure.value = ""
  void nextTick(() => editButton.value?.focus())
}

async function sendEdit(): Promise<void> {
  const key = props.rowKey
  const edit = props.edit
  if (!sendable.value || key === undefined || edit === undefined) return
  sending.value = true
  failure.value = ""
  try {
    await edit.send(key, { text: linkMentions(draft.value, mentions), images: kept.value }, restoreCode.value && restoreCount.value > 0)
    edit.parked.delete(key)
    if (!unmounted) editing.value = false
  } catch (cause) {
    const message = cause instanceof Error ? cause.message : String(cause)
    if (unmounted) {
      edit.parked.set(key, { draft: draft.value, mentions, images: kept.value, restoreCode: restoreCode.value, restoreCount: restoreCount.value })
      toast.push({ tone: "danger", title: t("message.editFailed"), description: shown.value(message) })
    } else {
      failure.value = message
    }
  } finally {
    if (!unmounted) sending.value = false
  }
}

/** Enter sends and Shift+Enter breaks the line, as in the composer; Escape leaves the edit. */
function onEditKey(event: KeyboardEvent): void {
  if (ime.active(event)) {
    if (event.key === "Enter" || event.key === "Escape") {
      event.preventDefault()
      event.stopPropagation()
    }
    return
  }
  if (event.key === "Escape") {
    event.preventDefault()
    event.stopPropagation()
    if (!sending.value) cancelEdit()
    return
  }
  if (event.key === "Enter" && !event.shiftKey && !event.altKey && !event.metaKey && !event.ctrlKey) {
    event.preventDefault()
    void sendEdit()
  }
}

/** The field grows with its words, up to half the window. */
function resizeField(): void {
  const element = field.value
  if (!element) return
  element.style.height = "auto"
  element.style.height = `${Math.min(element.scrollHeight, Math.round(window.innerHeight * 0.5))}px`
}
watch(draft, () => void nextTick(resizeField))
watch(field, (element) => { if (element) resizeField() }, { flush: "post" })

async function copy(): Promise<void> {
  try {
    await copyText(shown.value(props.text))
  } catch {
    if (!unmounted) toast.push({ tone: "danger", title: t("chat.copyFailed") })
    return
  }
  if (unmounted) return
  copied.value = true
  clearTimeout(copiedTimer)
  copiedTimer = setTimeout(() => {
    copiedTimer = undefined
    if (!unmounted) copied.value = false
  }, 1500)
}

defineExpose({ startEdit })
</script>

<template>
  <article class="user-message" data-role="user">
    <strong class="sr-only">{{ t("chat.you") }}</strong>
    <span v-if="loopRun !== undefined" class="user-loop"><Repeat :size="12" aria-hidden="true" />{{ t("loop.runLabel", { count: loopRun }) }}</span>
    <!-- A right click in the edit keeps the field's own menu (paste and the like), not the message's. -->
    <form v-if="editing" class="user-edit" @submit.prevent="sendEdit" @contextmenu.stop>
      <div v-if="keptSources.length" class="user-images user-edit-images">
        <div v-for="(src, index) in keptSources" :key="index" class="user-image user-edit-image">
          <img :src="src" :alt="t('message.image')" width="96" height="96" decoding="async" draggable="false">
          <button type="button" class="ui-icon-button user-edit-remove" data-variant="secondary" data-size="sm" :disabled="sending" v-tooltip="t('message.editRemoveImage')" :aria-label="t('message.editRemoveImage')" @click="kept.splice(index, 1)"><X aria-hidden="true" /></button>
        </div>
      </div>
      <textarea ref="field" v-model="draft" class="user-edit-field" rows="1" :aria-label="t('message.editLabel')" :readonly="sending" @keydown="onEditKey" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" @blur="ime.composing.value = false" />
      <label v-if="restoreCount > 0" class="ui-choice user-edit-code"><input v-model="restoreCode" class="ui-check" type="checkbox" :disabled="sending">{{ t("message.editRestore", { count: restoreCount }, restoreCount) }}</label>
      <p class="user-edit-note" :data-blocked="editBlocked === undefined ? undefined : ''">{{ editBlocked ?? t("message.editNote") }}</p>
      <p v-if="failure" class="user-edit-error" role="alert">{{ shown(failure) }}</p>
      <div class="user-edit-actions">
        <span v-if="draftDelta" class="ui-badge user-edit-delta" data-tone="primary" data-size="sm" data-mono :aria-label="t('message.editDelta', { added: draftDelta.added, removed: draftDelta.removed })">{{ draftDelta.text }}</span>
        <button type="button" class="ui-button" data-variant="secondary" data-size="sm" :disabled="sending" @click="cancelEdit">{{ t("common.cancel") }}</button>
        <button type="submit" class="ui-button" data-variant="primary" data-size="sm" :disabled="!sendable">{{ t("message.editSend") }}</button>
      </div>
    </form>
    <template v-else>
      <div v-if="sources.length" class="user-images">
        <button v-for="(src, index) in sources" :key="index" type="button" class="user-image" :aria-label="t('message.viewImage')" aria-haspopup="dialog" @click="emit('openImage', src, { items: sources, index })">
          <img :src="src" :alt="t('message.image')" width="96" height="96" decoding="async" draggable="false">
        </button>
      </div>
      <div v-if="words.trim() !== ''" class="user-bubble">
        <div ref="content" class="user-bubble-content" :class="{ 'is-clipped': overflows && !expanded }" data-find>{{ shown(words) }}</div>
        <button v-if="overflows" type="button" class="ui-button user-bubble-expand" data-variant="ghost" data-size="xs" :aria-expanded="expanded" @click="expanded = !expanded">
          <ChevronDown aria-hidden="true" :class="{ 'is-expanded': expanded }" />
          <span>{{ expanded ? t("message.collapse") : t("message.expandLines", { count: totalLines }, totalLines) }}</span>
        </button>
      </div>
      <div v-if="skills?.length" class="user-skills">
        <div v-for="skill in skills" :key="skill" class="user-skill">{{ t("message.skillLoaded", { name: skill }) }}</div>
      </div>
      <div class="user-actions">
        <span class="user-sent-time timestamp">{{ sentTime }}</span>
        <button v-if="hasText" class="ui-icon-button" data-variant="ghost" data-size="sm" type="button" v-tooltip="t('message.copy')" :aria-label="t('message.copy')" @click="copy">
          <Check v-if="copied" class="is-copied" aria-hidden="true" />
          <Copy v-else aria-hidden="true" />
        </button>
        <button v-if="editable" ref="editButton" class="ui-icon-button" data-variant="ghost" data-size="sm" type="button" v-tooltip="t('message.edit')" :aria-label="t('message.edit')" @click="startEdit">
          <Pencil aria-hidden="true" />
        </button>
        <button v-if="rewindable" class="ui-icon-button" data-variant="ghost" data-size="sm" type="button" v-tooltip="t('message.rewind')" :aria-label="t('message.rewind')" @click="emit('rewind')">
          <Undo2 aria-hidden="true" />
        </button>
        <button v-if="branchable && hasText" class="ui-icon-button" data-variant="ghost" data-size="sm" type="button" v-tooltip="t('message.branch')" :aria-label="t('message.branch')" @click="emit('branch', shown(text))">
          <GitBranch aria-hidden="true" />
        </button>
        <button v-if="quotable && hasText" class="ui-icon-button" data-variant="ghost" data-size="sm" type="button" v-tooltip="t('message.quote')" :aria-label="t('message.quote')" @click="emit('quote', shown(text))">
          <Quote aria-hidden="true" />
        </button>
      </div>
    </template>
  </article>
</template>

<style scoped>
/* The bubble column is capped at 85%; the shared bubble spec lives in styles/timeline.css (.user-bubble). */
.user-message { display: flex; min-width: 0; flex-direction: column; align-items: flex-end; gap: var(--space-1); margin: 0; }
.user-loop { display: inline-flex; align-items: center; gap: var(--space-1); color: var(--muted-foreground); font-size: var(--text-xs); }
.user-bubble { min-width: 0; }
/* Fixed boxes: a row keeps its height while the pictures decode, so the scroll position holds. */
.user-images { display: flex; max-width: 85%; flex-wrap: wrap; justify-content: flex-end; gap: var(--space-1); }
.user-image { display: block; width: 96px; height: 96px; padding: 0; overflow: hidden; border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--muted); cursor: zoom-in; }
.user-image:focus-visible { box-shadow: var(--focus-ring); }
.user-image img { display: block; width: 100%; height: 100%; object-fit: cover; }
.user-bubble-content { max-width: 100%; white-space: pre-wrap; overflow-wrap: anywhere; }
.user-bubble-content.is-clipped { max-height: 300px; overflow: hidden; mask-image: linear-gradient(180deg, #000 0%, #000 calc(100% - 44px), transparent 100%); -webkit-mask-image: linear-gradient(180deg, #000 0%, #000 calc(100% - 44px), transparent 100%); }
.user-bubble-expand { margin: var(--space-1) auto 0; }
.user-bubble-expand svg { transition: transform var(--duration-press) var(--ease-out); }
.user-bubble-expand svg.is-expanded { transform: rotate(180deg); }
.user-actions { display: flex; height: 22px; margin-top: -2px; align-items: center; gap: var(--space-1); color: var(--muted-foreground); opacity: 0; transition: opacity var(--duration-hover) ease; }
.user-message:hover .user-actions, .user-message:focus-within .user-actions { opacity: 1; }
.user-skill { color: var(--muted-foreground); font-size: var(--text-xs); }
.user-sent-time { margin-right: var(--space-1); white-space: nowrap; }
.is-copied { color: var(--success); }
@media (hover: none) { .user-actions { opacity: 1; } }
/* The edit takes the bubble's place, wide enough to write in, framed as the composer is. */
.user-edit {
  display: grid; width: min(100%, 680px); gap: var(--space-2); padding: var(--space-3);
  border: 1px solid var(--border-strong); border-radius: var(--radius-lg); background: var(--control-bg); box-shadow: var(--shadow-xs);
}
.user-edit:focus-within { border-color: var(--primary); box-shadow: var(--focus-ring); }
.user-edit-images { max-width: none; justify-content: flex-start; }
.user-edit-image { position: relative; cursor: default; }
.user-edit-remove { position: absolute; top: var(--space-1); right: var(--space-1); }
.user-edit-field {
  width: 100%; min-height: calc(1em * var(--leading-relaxed)); padding: 0; overflow-y: auto; border: 0; background: transparent;
  color: var(--foreground); font: inherit; font-size: var(--text-base); line-height: var(--leading-relaxed); outline: none; resize: none;
}
.user-edit-code { font-size: var(--text-sm); }
.user-edit-note { margin: 0; color: var(--muted-foreground); font-size: var(--text-sm); }
.user-edit-note[data-blocked] { color: color-mix(in oklab, var(--warning) 72%, var(--foreground)); }
.user-edit-error { margin: 0; color: var(--danger); font-size: var(--text-sm); }
.user-edit-actions { display: flex; justify-content: flex-end; gap: var(--space-2); }
.user-edit-delta { margin-right: auto; border: 1px solid color-mix(in oklab, var(--primary) 28%, transparent); background: var(--primary-soft); color: var(--primary-ink); font-family: var(--font-mono); font-variant-numeric: tabular-nums; }
</style>
