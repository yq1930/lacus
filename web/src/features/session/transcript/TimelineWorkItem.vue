<script setup lang="ts">
import { computed, inject, nextTick, onBeforeUnmount, ref, watch, type Component } from "vue"
import { Brain, Check, ChevronRight, Copy, FilePen, FileText, Globe, Link2, LoaderCircle, MessageCircleQuestion, Search, SquareTerminal, Terminal, Users, Wrench } from "lucide-vue-next"
import { useI18n } from "vue-i18n"
import { copyText } from "../../../clipboard"
import ChatMarkdown from "../../../components/ChatMarkdown.vue"
import DiffLines from "../../../components/DiffLines.vue"
import { useSecretMask } from "../../../secret-mask"
import { diffLines, resolveToolDisplay, type DiffLine } from "./tool-display"
import { formatElapsedSeconds, TIMELINE_NOW } from "./timeline-time"
import { editStats, thoughtLine, thoughtTail, type ToolCategory, type WorkItem } from "./work"
import { localizeBackendText } from "../backend-text"

// Panels scroll at 240px; the cap only keeps a huge result from flooding the DOM.
const MAX_PANEL_CHARS = 20_000
/**
 * One step of a turn's work: an icon for its kind, then what it did. A tool call names
 * its action and target and opens on its input and output; a finished thought shows the
 * first thing it says and opens in full; a thought under way shows the lines it has just
 * written under its row. `live` is the step a folded group shows while it runs: a thought
 * as those lines alone, a tool call as a row that does not open.
 */
const props = withDefaults(defineProps<{ item: WorkItem; expanded: boolean; live?: boolean }>(), { live: false })
const emit = defineEmits<{ toggle: [] }>()
const { t, locale } = useI18n()
const now = inject(TIMELINE_NOW, undefined)
const shown = useSecretMask()

const tool = computed(() => props.item.kind === "tool" ? props.item : undefined)
const display = computed(() => tool.value === undefined ? undefined : resolveToolDisplay(tool.value.name, tool.value.input))
const label = computed(() => {
  const current = display.value
  if (current === undefined || tool.value === undefined) return ""
  return current.labelKey === "prompt.useTool" ? tool.value.name : t(current.labelKey)
})

const ICONS: Record<ToolCategory, Component> = {
  read: FileText, edit: FilePen, command: SquareTerminal, search: Search, web_search: Globe, web_fetch: Link2,
  terminal: Terminal, delegate: Users, question: MessageCircleQuestion, unknown: Wrench,
}
const icon = computed(() => props.item.kind === "thinking" ? Brain : ICONS[props.item.category])
const running = computed(() => props.item.kind === "thinking" ? props.item.running : props.item.status === "running")

/** How long a thought took, or has taken so far in whole seconds. */
const thinkingDuration = computed(() => {
  if (props.item.kind !== "thinking") return ""
  if (!props.item.running) return props.item.durationMs === undefined ? "" : formatElapsedSeconds(props.item.durationMs, locale.value)
  if (props.item.startedAt === undefined || now === undefined) return ""
  return formatElapsedSeconds(Math.floor(Math.max(0, now.value - props.item.startedAt) / 1000) * 1000, locale.value)
})
/** A thought under way says so and counts; a written one reads how long it took. */
const thinkingTitle = computed(() => {
  if (props.item.kind !== "thinking") return ""
  if (props.item.running) return thinkingDuration.value === "" ? t("work.thinking") : t("work.thinkingFor", { duration: thinkingDuration.value })
  return t("work.thoughtFor", { duration: thinkingDuration.value || "…" })
})
const thinkingText = computed(() => props.item.kind === "thinking" ? props.item.content.trim() : "")
/** Folded, a written thought's row shows the first thing it says. */
const thoughtPreview = computed(() => props.item.kind === "thinking" && !props.item.running && !props.expanded ? thoughtLine(shown.value(props.item.content)) : "")
/** Folded, a thought under way shows the lines it has just written. */
const tail = computed(() => props.item.kind === "thinking" && props.item.running && !props.expanded ? thoughtTail(shown.value(props.item.content)) : "")
const tailBox = ref<HTMLElement | null>(null)
const tailText = ref<HTMLElement | null>(null)
/** The newest lines sit at the bottom; once earlier ones are cut off at the top, the top fades. */
const tailClipped = ref(false)
watch(tail, async () => {
  await nextTick()
  const box = tailBox.value
  const text = tailText.value
  tailClipped.value = box !== null && text !== null && text.offsetHeight > box.clientHeight + 1
}, { immediate: true })

function clip(text: string): string {
  return text.length <= MAX_PANEL_CHARS ? text : `${text.slice(0, MAX_PANEL_CHARS)}…`
}

function inputString(key: string): string | undefined {
  const value = tool.value?.input[key]
  return typeof value === "string" && value !== "" ? value : undefined
}

const isError = computed(() => tool.value?.status === "error")
/** A denial or a blocked call reads in the interface's language; other output stays as the tool wrote it. */
const output = computed(() => {
  const text = (tool.value?.result?.text ?? "").replace(/\s+$/u, "")
  return clip(isError.value ? localizeBackendText(t, text) : text)
})
const reviewReason = computed(() => tool.value?.review === undefined ? "" : localizeBackendText(t, tool.value.review.reason))
const name = computed(() => tool.value?.name.trim().toLowerCase() ?? "")
/** An edit's diff, or a write's when it replaced a file and reported one. */
const diff = computed(() => name.value === "edit" || (name.value === "write" && tool.value?.result?.diff !== undefined) ? diffLines(tool.value?.input ?? {}, tool.value?.result?.diff) : [])
const written = computed(() => name.value === "write" && diff.value.length === 0 ? clip(inputString("content") ?? "") : "")
/** The diff as shown: masking keeps the line breaks, so each line keeps its sign and number. */
const shownDiff = computed<DiffLine[]>(() => {
  const texts = shown.value(diff.value.map((line) => line.text).join("\n")).split("\n")
  return diff.value.map((line, index) => ({ ...line, text: texts[index] ?? line.text }))
})

/** An edit's `+N −N` line counts; an edit that failed changed nothing. */
const stats = computed(() => isError.value ? undefined : editStats(props.item))

type PanelSection = { id: string; label: string; copy: string; body: "command" | "search" | "diff" | "lines" | "qa" | "pre" }

/** An `ask_user` call's questions beside what the user chose. */
const qa = computed(() => {
  const current = tool.value
  if (current === undefined || display.value?.renderer !== "question" || !Array.isArray(current.input.questions)) return []
  const result = current.result
  return current.input.questions.flatMap((item, index) => {
    const question = typeof item === "object" && item !== null ? (item as Record<string, unknown>).question : undefined
    if (typeof question !== "string") return []
    const answer = result?.answers?.[index]
    const chosen = answer === undefined ? [] : [...answer.selected, ...(answer.custom === undefined ? [] : [answer.custom])]
    return [{ question, answer: result?.declined === true ? t("work.declined") : chosen.join(t("work.answerSeparator")) }]
  })
})

/** The code panel's sections, each under a label bar with its own copy action. */
const sections = computed<PanelSection[]>(() => {
  const current = tool.value
  if (current === undefined || display.value === undefined) return []
  const outputSection: PanelSection[] = output.value ? [{ id: "output", label: t("detail.output"), copy: output.value, body: "pre" }] : []
  switch (display.value.renderer) {
    case "command": {
      const command = inputString("command")
      return [...(command === undefined ? [] : [{ id: "input", label: t("prompt.input"), copy: command, body: "command" as const }]), ...outputSection]
    }
    case "search": {
      const pattern = inputString("pattern") ?? inputString("path")
      return [...(pattern === undefined ? [] : [{ id: "input", label: t("prompt.input"), copy: pattern, body: "search" as const }]), ...outputSection]
    }
    case "question": {
      const pairs = qa.value
      const copy = pairs.map((pair) => pair.answer === "" ? pair.question : `${pair.question}\n→ ${pair.answer}`).join("\n\n")
      return [...(pairs.length === 0 ? [] : [{ id: "answers", label: t("work.answers"), copy, body: "qa" as const }]), ...(isError.value ? outputSection : [])]
    }
    case "file": {
      // A read opens nothing inline but its error.
      const path = inputString("path") ?? current.name
      if (diff.value.length > 0) return [{ id: "file", label: path, copy: diff.value.map((line) => `${line.sign}${line.text}`).join("\n"), body: "diff" }, ...(isError.value ? outputSection : [])]
      if (written.value !== "") return [{ id: "file", label: path, copy: written.value, body: "lines" }, ...(isError.value ? outputSection : [])]
      return isError.value ? outputSection : []
    }
    default: {
      const input = Object.keys(current.input).length === 0 ? "" : clip(JSON.stringify(current.input, null, 2))
      return [...(input ? [{ id: "input", label: t("prompt.input"), copy: input, body: "pre" as const }] : []), ...outputSection]
    }
  }
})

const hasDetails = computed(() => props.item.kind === "thinking" ? thinkingText.value !== "" : sections.value.length > 0)

const copiedId = ref<string>()
let copiedTimer: ReturnType<typeof setTimeout> | undefined
onBeforeUnmount(() => clearTimeout(copiedTimer))

async function copy(section: PanelSection): Promise<void> {
  await copyText(section.copy)
  copiedId.value = section.id
  clearTimeout(copiedTimer)
  copiedTimer = setTimeout(() => { copiedId.value = undefined }, 1500)
}
</script>

<template>
  <div class="timeline-work-item" :data-kind="item.kind === 'thinking' ? 'thinking' : item.category">
    <button
      v-if="!(live && item.kind === 'thinking')"
      type="button"
      class="timeline-work-item-toggle"
      :class="{ 'is-running': running, 'is-error': isError, 'is-static': live || !hasDetails }"
      :aria-expanded="!live && hasDetails ? expanded : undefined"
      :tabindex="live ? -1 : undefined"
      @click="!live && hasDetails && emit('toggle')"
    >
      <LoaderCircle v-if="running" :size="14" class="timeline-work-icon is-spinning" aria-hidden="true" />
      <component :is="icon" v-else :size="14" class="timeline-work-icon" aria-hidden="true" />
      <span v-if="tool" class="timeline-work-item-summary" :title="[label, tool.primary && shown(tool.primary)].filter(Boolean).join(' ')">
        <span>{{ label }}</span><small v-if="tool.primary">{{ shown(tool.primary) }}</small>
      </span>
      <span v-else-if="thoughtPreview" class="timeline-work-item-summary is-thought" :title="thinkingTitle"><span>{{ thoughtPreview }}</span></span>
      <span v-else class="timeline-work-item-summary"><span>{{ thinkingTitle }}</span></span>
      <template v-if="stats">
        <span class="timeline-work-stat" data-tone="success">+{{ stats.added }}</span>
        <span v-if="stats.removed" class="timeline-work-stat" data-tone="danger">−{{ stats.removed }}</span>
      </template>
      <span v-if="thoughtPreview && thinkingDuration" class="timeline-work-meta">{{ thinkingDuration }}</span>
      <ChevronRight v-if="!live && hasDetails" :size="14" class="timeline-work-chevron" :class="{ 'is-expanded': expanded }" aria-hidden="true" />
    </button>
    <p v-if="tail" ref="tailBox" class="timeline-thought-tail" :class="{ 'is-clipped': tailClipped, 'is-live': live }" aria-hidden="true"><span ref="tailText">{{ tail }}</span></p>
    <p v-if="tool?.review && !live" class="timeline-work-review" :title="reviewReason">{{ t(tool.review.blocked ? "work.autoBlocked" : "work.autoApproved", { reason: reviewReason }) }}</p>

    <div v-if="!live && expanded && hasDetails" class="timeline-work-item-details">
      <div v-if="item.kind === 'thinking'" class="timeline-thinking-quote"><ChatMarkdown :content="thinkingText" :final="!item.running" :message-id="item.id" /></div>
      <div v-else class="tool-panel">
        <template v-for="section in sections" :key="section.id">
          <div class="tool-panel-label">
            <span :title="section.label">{{ section.label }}</span>
            <button type="button" class="ui-button" data-variant="ghost" data-size="xs" @click="copy(section)">
              <Check v-if="copiedId === section.id" aria-hidden="true" /><Copy v-else aria-hidden="true" />{{ t(copiedId === section.id ? "timeline.copied" : "timeline.copy") }}
            </button>
          </div>
          <div v-if="section.body === 'command'" class="tool-panel-code">
            <div class="is-strong"><span class="is-muted">$</span> {{ shown(section.copy) }}</div>
            <div v-if="inputString('cwd')" class="is-faint">  cwd: {{ inputString("cwd") }}</div>
          </div>
          <div v-else-if="section.body === 'search'" class="tool-panel-code">
            <div class="is-strong">{{ shown(section.copy) }}</div>
            <div v-if="inputString('pattern') && inputString('path')" class="is-faint">  path: {{ inputString("path") }}</div>
          </div>
          <DiffLines v-else-if="section.body === 'diff'" :lines="shownDiff" />
          <div v-else-if="section.body === 'lines'" class="tool-panel-lines">
            <template v-for="(line, index) in shown(written).split('\n')" :key="index">
              <span class="tool-panel-line-number" aria-hidden="true">{{ index + 1 }}</span><span class="tool-panel-line">{{ line }}</span>
            </template>
          </div>
          <dl v-else-if="section.body === 'qa'" class="tool-panel-qa">
            <template v-for="(pair, index) in qa" :key="index"><dt>{{ shown(pair.question) }}</dt><dd v-if="pair.answer">{{ shown(pair.answer) }}</dd></template>
          </dl>
          <pre v-else class="tool-panel-pre" :class="{ 'is-error': isError && section.id === 'output' }">{{ shown(section.copy) }}</pre>
        </template>
      </div>
    </div>
  </div>
</template>

<style scoped>
.timeline-work-review { margin: 0; padding-left: calc(14px + var(--space-2)); overflow: hidden; color: var(--muted-foreground); font-size: var(--text-xs); text-overflow: ellipsis; white-space: nowrap; }
/* Code panel: a bordered card that scrolls at 240px; each section opens with a
   sticky muted label bar (mono label, ghost Copy). */
.tool-panel { max-height: 240px; margin-top: var(--space-1); overflow: auto; isolation: isolate; border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--card); }
.tool-panel-label { position: sticky; z-index: var(--z-sticky); top: 0; display: flex; height: var(--control-md); align-items: center; justify-content: space-between; gap: var(--space-2); padding: 0 var(--space-1) 0 var(--space-3); border-bottom: 1px solid var(--border); background: var(--muted); color: var(--muted-foreground); }
.tool-panel-label:not(:first-child) { border-top: 1px solid var(--border); }
.tool-panel-label > span { min-width: 0; overflow: hidden; font-family: var(--font-mono); font-size: var(--text-xs); text-overflow: ellipsis; white-space: nowrap; }
.tool-panel-code, .tool-panel-pre { margin: 0; padding: var(--space-2) var(--space-3); font: var(--text-sm)/var(--leading-mono) var(--font-mono); white-space: pre-wrap; overflow-wrap: anywhere; }
.tool-panel-code .is-strong { color: color-mix(in oklab, var(--foreground) 90%, transparent); }
.tool-panel-code .is-muted { color: var(--muted-foreground); }
.tool-panel-qa { display: grid; gap: var(--space-1); margin: 0; padding: var(--space-2) var(--space-3); font-size: var(--text-sm); line-height: var(--leading-relaxed); }
.tool-panel-qa dt { color: var(--muted-foreground); }
.tool-panel-qa dd { margin: 0 0 var(--space-1); color: var(--foreground); }
.tool-panel-qa dd:last-child { margin-bottom: 0; }
.tool-panel-code .is-faint { color: color-mix(in oklab, var(--muted-foreground) 70%, transparent); }
.tool-panel-pre { color: color-mix(in oklab, var(--foreground) 80%, transparent); }
.tool-panel-pre.is-error { color: var(--danger); }
.tool-panel-lines { display: grid; grid-template-columns: max-content minmax(0, 1fr); column-gap: var(--space-3); padding: var(--space-2) var(--space-3); font: var(--text-sm)/var(--leading-mono) var(--font-mono); }
.tool-panel-line-number { color: color-mix(in oklab, var(--muted-foreground) 60%, transparent); text-align: right; user-select: none; }
.tool-panel-line { color: color-mix(in oklab, var(--foreground) 80%, transparent); white-space: pre-wrap; overflow-wrap: anywhere; }
</style>
