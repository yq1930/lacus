import { computed, nextTick, onBeforeUnmount, ref, watch, type ComputedRef, type Ref } from "vue"
import { mentionTrigger, type MentionTrigger } from "../../../mentions"
import type { FileCandidate } from "../../../rpc/protocol"
import type { ComposerDraft } from "./composer-drafts"

/** Typing pauses this long before the workspace is searched. */
const SEARCH_DELAY_MS = 80

export type MentionBadge = "open" | "changed"
export type MentionCandidate = FileCandidate & { badge?: MentionBadge }

/**
 * The `@` file picker: the mention the caret is in (read from the field, the
 * source of truth for the caret), the workspace files that match it, searched
 * once typing pauses with a late answer to an earlier query dropped, and the
 * chosen file inserted as `@path`, as the TUI picker does. `search` is absent
 * where the Session serves no file search; `mark` ranks the workspace's open and
 * changed files first using what the caller already holds, with no request.
 */
export function useMentionPicker(options: {
  field: Ref<HTMLTextAreaElement | undefined>
  draft: ComputedRef<ComposerDraft>
  focused: Ref<boolean>
  search: () => ((query: string) => Promise<FileCandidate[]>) | undefined
  resize: () => void
  mark?: (candidate: FileCandidate) => { rank: number; badge?: MentionBadge } | undefined
}) {
  const { field, draft, focused, search, resize, mark } = options
  const mention = ref<MentionTrigger>()
  const dismissedKey = ref<string>()
  const candidates = ref<MentionCandidate[]>([])
  const searching = ref(false)
  const active = ref(0)
  let searchSeq = 0
  let searchTimer: ReturnType<typeof setTimeout> | undefined
  const key = computed(() => mention.value === undefined ? undefined : `${mention.value.start}:${mention.value.query}`)
  const open = computed(() => focused.value && search() !== undefined && mention.value !== undefined && key.value !== dismissedKey.value)
  const shown = computed(() => open.value)

  function update(): void {
    const element = field.value
    mention.value = element === undefined || search() === undefined ? undefined : mentionTrigger(element.value, element.selectionStart)
  }

  function decorate(found: FileCandidate[]): MentionCandidate[] {
    if (mark === undefined) return found
    return found
      .map((candidate, index) => ({ candidate, index, ...(mark(candidate) ?? {}) }))
      .sort((left, right) => (left.rank ?? Number.MAX_SAFE_INTEGER) - (right.rank ?? Number.MAX_SAFE_INTEGER) || left.index - right.index)
      .map(({ candidate, badge }) => badge === undefined ? candidate : { ...candidate, badge })
  }

  watch(() => mention.value?.query, (query) => {
    const seq = ++searchSeq
    clearTimeout(searchTimer)
    active.value = 0
    const find = search()
    if (query === undefined || find === undefined) {
      searching.value = false
      candidates.value = []
      return
    }
    searching.value = true
    const target = draft.value
    searchTimer = setTimeout(() => {
      find(query).then((found) => {
        if (seq !== searchSeq) return
        searching.value = false
        candidates.value = decorate(found)
      }, (cause: unknown) => {
        if (seq !== searchSeq) return
        searching.value = false
        candidates.value = []
        target.error = cause instanceof Error ? cause.message : String(cause)
      })
    }, SEARCH_DELAY_MS)
  })

  /** Inserts the chosen file as `@path` (a space after it) or steps into a directory as `@dir/`. */
  function accept(candidate: FileCandidate): void {
    const element = field.value
    const trigger = mention.value
    if (element === undefined || trigger === undefined) return
    const target = draft.value
    const cursor = element.selectionStart
    const label = `@${candidate.relativePath}${candidate.dir ? "/" : ""}`
    const separator = candidate.dir ? "" : " "
    target.text = `${target.text.slice(0, trigger.start)}${label}${separator}${target.text.slice(cursor)}`
    if (!candidate.dir) target.mentions = [...target.mentions, { label: `@${candidate.relativePath}`, path: candidate.absolutePath }]
    const caret = trigger.start + label.length + separator.length
    void nextTick(() => {
      element.setSelectionRange(caret, caret)
      resize()
      update()
    })
  }

  /** Inserts a file picked in the project-file dialog at the caret, as the picker would. */
  function insert(candidate: FileCandidate, line?: number): void {
    const element = field.value
    if (!element) return
    const target = draft.value
    const start = element.selectionStart
    const end = element.selectionEnd
    const label = line === undefined ? `@${candidate.relativePath}` : `@${candidate.relativePath}:${line}`
    const linkPath = line === undefined ? candidate.absolutePath : `${candidate.absolutePath}#L${line}`
    const prefix = start > 0 && !/\s/.test(target.text[start - 1]!) ? " " : ""
    target.text = `${target.text.slice(0, start)}${prefix}${label} ${target.text.slice(end)}`
    target.mentions = [...target.mentions, { label, path: linkPath }]
    const caret = start + prefix.length + label.length + 1
    void nextTick(() => { element.focus(); element.setSelectionRange(caret, caret); resize() })
  }

  onBeforeUnmount(() => { ++searchSeq; clearTimeout(searchTimer) })

  return {
    candidates, active, open, shown, searching, update, accept, insert,
    move: (step: 1 | -1) => { if (candidates.value.length > 0) active.value = (active.value + step + candidates.value.length) % candidates.value.length },
    /** Escape closes the picker for this mention until the caret moves to another. */
    dismiss: () => { dismissedKey.value = key.value },
    reset: () => { ++searchSeq; clearTimeout(searchTimer); searching.value = false; mention.value = undefined; candidates.value = [] },
  }
}
