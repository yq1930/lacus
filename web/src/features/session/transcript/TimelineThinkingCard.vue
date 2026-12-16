<script setup lang="ts">
import { computed, inject, nextTick, onBeforeUnmount, ref, watch } from "vue"
import { Brain, Check, ChevronRight, Copy, LoaderCircle, Maximize2, Minimize2 } from "lucide-vue-next"
import { useI18n } from "vue-i18n"
import { copyText } from "../../../clipboard"
import ChatMarkdown from "../../../components/ChatMarkdown.vue"
import { useSecretMask } from "../../../secret-mask"
import { useToastStore } from "../../../stores/toast"
import { analyzeThinking, formatThinkingSize, type ThinkingSection } from "./thinking-summary"
import { formatElapsedSeconds, TIMELINE_NOW } from "./timeline-time"
import { thoughtPlain, TRANSCRIPT_VIEW, type WorkItem } from "./work"

type ThinkingItem = Extract<WorkItem, { kind: "thinking" }>

const props = withDefaults(defineProps<{ item: ThinkingItem; expanded: boolean; live?: boolean }>(), { live: false })
const emit = defineEmits<{ toggle: [] }>()
const { t, locale } = useI18n()
const now = inject(TIMELINE_NOW, undefined)
const view = inject(TRANSCRIPT_VIEW, undefined)
const shown = useSecretMask()
const toast = useToastStore()

const PREVIEW_CHARS = 4000
const FOLLOW_THRESHOLD = 24

/** Plain words for analysis and the streaming preview; secrets masked as the view masks them. */
const maskedContent = computed(() => shown.value(props.item.content))
/** Analysis of a running thought runs at most four times a second; a finished or first thought analyzes at once. */
const THINKING_ANALYSIS_INTERVAL_MS = 250
const throttledContent = ref("")
let analysisTimer: ReturnType<typeof setTimeout> | undefined
let analysisSyncedAt = 0
function clearAnalysisTimer(): void {
  if (analysisTimer === undefined) return
  clearTimeout(analysisTimer)
  analysisTimer = undefined
}
function syncAnalysis(): void {
  const content = maskedContent.value
  if (props.item.running !== true) {
    clearAnalysisTimer()
    throttledContent.value = content
    analysisSyncedAt = Date.now()
    return
  }
  if (throttledContent.value === "" && content !== "") {
    clearAnalysisTimer()
    throttledContent.value = content
    analysisSyncedAt = Date.now()
    return
  }
  if (throttledContent.value === content) return
  const elapsed = Date.now() - analysisSyncedAt
  if (elapsed >= THINKING_ANALYSIS_INTERVAL_MS) {
    clearAnalysisTimer()
    throttledContent.value = content
    analysisSyncedAt = Date.now()
    return
  }
  if (analysisTimer === undefined) {
    analysisTimer = setTimeout(() => {
      analysisTimer = undefined
      analysisSyncedAt = Date.now()
      throttledContent.value = maskedContent.value
    }, THINKING_ANALYSIS_INTERVAL_MS - elapsed)
  }
}
watch([maskedContent, () => props.item.running], syncAnalysis, { immediate: true })
const analysis = computed(() => analyzeThinking(throttledContent.value))
/** ChatMarkdown masks its own content (with a stand-in that keeps masks out of emphasis), so it gets the raw text. */
const thinkingText = computed(() => props.item.content.trim())
const hasContent = computed(() => thinkingText.value !== "")
const liveExpanded = ref(false)
const isOpen = computed(() => hasContent.value && (props.live ? liveExpanded.value : props.expanded))
const fullHeight = ref(false)
const canToggleHeight = computed(() => view === undefined || view.value === "normal")
const bodyFullHeight = computed(() => fullHeight.value && canToggleHeight.value)

const tokenSize = computed(() => formatThinkingSize(analysis.value.stats, locale.value))

/** How long a thought took, or has taken so far in whole seconds. */
const thinkingDuration = computed(() => {
  if (!props.item.running) return props.item.durationMs === undefined ? "" : formatElapsedSeconds(props.item.durationMs, locale.value)
  if (props.item.startedAt === undefined || now === undefined) return ""
  return formatElapsedSeconds(Math.floor(Math.max(0, now.value - props.item.startedAt) / 1000) * 1000, locale.value)
})
/** A thought under way says so and counts; a written one reads how long it took. */
const thinkingTitle = computed(() => {
  if (props.item.running) return thinkingDuration.value === "" ? t("work.thinking") : t("work.thinkingFor", { duration: thinkingDuration.value })
  return t("work.thoughtFor", { duration: thinkingDuration.value || "…" })
})
const headline = computed(() => analysis.value.headline || thinkingTitle.value)
const showHighlights = computed(() => !props.item.running && !isOpen.value && analysis.value.highlights.length > 0)
const showDuration = computed(() => !props.item.running && !isOpen.value && thinkingDuration.value !== "")
const showTokens = computed(() => !props.item.running && !isOpen.value && analysis.value.stats.approxTokens >= 80)

function toggleOpen(): void {
  if (!hasContent.value) return
  if (props.live) liveExpanded.value = !liveExpanded.value
  else emit("toggle")
}

/** The latest lines of a thought under way, as readable prose with its paragraph breaks. */
const previewText = computed(() => {
  if (!props.item.running || isOpen.value) return ""
  const plain = thoughtPlain(maskedContent.value).replace(/\n{3,}/g, "\n\n").trim()
  if (plain.length <= PREVIEW_CHARS) return plain
  const tail = plain.slice(-PREVIEW_CHARS)
  const start = tail.search(/\s/)
  return start < 0 ? tail : tail.slice(start + 1)
})
const previewBox = ref<HTMLElement | null>(null)
const previewClipped = ref(false)
let previewFollowing = true

function notePreviewScroll(box: HTMLElement): void {
  previewFollowing = box.scrollHeight - box.scrollTop - box.clientHeight <= FOLLOW_THRESHOLD
  previewClipped.value = box.scrollHeight > box.clientHeight + 1 && box.scrollTop > 0
}

async function followPreview(): Promise<void> {
  await nextTick()
  const box = previewBox.value
  if (box === null) return
  if (previewFollowing) box.scrollTop = box.scrollHeight
  previewClipped.value = box.scrollHeight > box.clientHeight + 1 && box.scrollTop > 0
}

watch(previewBox, (box) => {
  previewFollowing = true
  if (box !== null) void followPreview()
})
watch(previewText, () => void followPreview(), { immediate: true })

function onPreviewScroll(): void {
  const box = previewBox.value
  if (box !== null) notePreviewScroll(box)
}

const bodyRef = ref<HTMLElement | null>(null)
let bodyFollowing = true

function onBodyScroll(): void {
  const box = bodyRef.value
  if (box !== null) bodyFollowing = box.scrollHeight - box.scrollTop - box.clientHeight <= FOLLOW_THRESHOLD
}

async function followBody(): Promise<void> {
  await nextTick()
  const box = bodyRef.value
  if (box === null || !props.item.running || bodyFullHeight.value) return
  if (bodyFollowing) box.scrollTop = box.scrollHeight
}

watch(bodyRef, (box) => {
  if (box === null) return
  bodyFollowing = true
  void followBody()
})
watch([thinkingText, () => props.item.running, isOpen, bodyFullHeight], () => void followBody())

const copied = ref(false)
let copiedTimer: ReturnType<typeof setTimeout> | undefined
let outlineTimer: ReturnType<typeof setTimeout> | undefined
let outlineTargetElement: HTMLElement | undefined

function clearOutlineTarget(): void {
  outlineTargetElement?.classList?.remove("is-outline-target")
  outlineTargetElement = undefined
}

onBeforeUnmount(() => {
  clearTimeout(copiedTimer)
  clearTimeout(outlineTimer)
  clearAnalysisTimer()
  clearOutlineTarget()
})

async function copy(): Promise<void> {
  try {
    await copyText(props.item.content.trim())
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
    return
  }
  copied.value = true
  clearTimeout(copiedTimer)
  copiedTimer = setTimeout(() => { copied.value = false }, 1500)
}

function toggleFullHeight(): void {
  fullHeight.value = !fullHeight.value
}

function normalizedText(text: string): string {
  return text.replace(/\s+/g, " ").trim().toLowerCase()
}

function outlineTargets(): Map<string, HTMLElement> {
  const body = bodyRef.value
  const targets = new Map<string, HTMLElement>()
  if (body === null || typeof body.querySelectorAll !== "function") return targets
  const candidates = [...body.querySelectorAll<HTMLElement>("h1, h2, h3, h4, h5, h6, p, li")]
  const texts = candidates.map((element) => normalizedText(element.textContent ?? ""))
  const find = (needle: string, from: number): number => {
    for (let index = from; index < candidates.length; index++) {
      if (texts[index] === needle) return index
    }
    for (let index = from; index < candidates.length; index++) {
      const text = texts[index] ?? ""
      if (text.startsWith(needle) || text.includes(needle)) return index
    }
    return -1
  }
  let from = 0
  for (const section of analysis.value.sections) {
    const needle = normalizedText(section.matchText)
    if (needle === "") continue
    let found = find(needle, from)
    if (found === -1) found = find(needle, 0)
    if (found === -1) continue
    targets.set(section.id, candidates[found]!)
    from = found + 1
  }
  return targets
}

function prefersReducedMotion(): boolean {
  return typeof window !== "undefined" && typeof window.matchMedia === "function" && window.matchMedia("(prefers-reduced-motion: reduce)").matches
}

function flashOutlineTarget(element: HTMLElement): void {
  clearTimeout(outlineTimer)
  clearOutlineTarget()
  outlineTargetElement = element
  element.classList?.add("is-outline-target")
  outlineTimer = setTimeout(() => {
    element.classList?.remove("is-outline-target")
    if (outlineTargetElement === element) outlineTargetElement = undefined
  }, 1100)
}

function jumpToSection(section: ThinkingSection): void {
  const target = outlineTargets().get(section.id)
  if (target === undefined) return
  flashOutlineTarget(target)
  const behavior: ScrollBehavior = prefersReducedMotion() ? "auto" : "smooth"
  const body = bodyRef.value
  if (body !== null && !bodyFullHeight.value && body.scrollHeight > body.clientHeight + 1) {
    const box = body.getBoundingClientRect()
    const rect = target.getBoundingClientRect()
    const top = Math.max(0, body.scrollTop + rect.top - box.top - 8)
    if (typeof body.scrollTo === "function") body.scrollTo({ top, behavior })
    else body.scrollTop = top
    return
  }
  if (typeof target.scrollIntoView === "function") target.scrollIntoView({ behavior, block: "start" })
}

watch(() => props.item.id, () => {
  clearAnalysisTimer()
  analysisSyncedAt = 0
  throttledContent.value = ""
  syncAnalysis()
  liveExpanded.value = false
  fullHeight.value = false
  copied.value = false
  clearTimeout(copiedTimer)
  clearTimeout(outlineTimer)
  clearOutlineTarget()
  previewFollowing = true
  bodyFollowing = true
})
</script>

<template>
  <div class="thinking-card" :class="{ 'is-running': item.running }">
    <div class="thinking-card-header-row">
      <button
        type="button"
        class="thinking-card-header"
        :class="{ 'is-running': item.running }"
        :aria-expanded="hasContent ? isOpen : undefined"
        :disabled="!hasContent"
        @click="toggleOpen"
      >
        <LoaderCircle v-if="item.running" :size="14" class="thinking-card-icon is-spinning" aria-hidden="true" />
        <Brain v-else :size="14" class="thinking-card-icon" aria-hidden="true" />
        <span v-if="item.running" class="thinking-card-title">{{ thinkingTitle }}</span>
        <span v-else-if="!isOpen && hasContent" class="thinking-card-title thinking-card-headline" data-find :title="headline">{{ headline }}</span>
        <span v-else class="thinking-card-title">{{ thinkingTitle }}</span>
        <span v-if="item.running && analysis.activePhase !== ''" class="thinking-card-phase">{{ analysis.activePhase }}</span>
        <span v-if="showHighlights" class="thinking-card-highlights">
          <span v-for="highlight in analysis.highlights.slice(0, 2)" :key="highlight" class="thinking-card-chip">{{ highlight }}</span>
        </span>
        <span v-if="showDuration" class="thinking-card-meta">{{ thinkingDuration }}</span>
        <span v-if="showTokens" class="thinking-card-token-badge" :title="t('work.thinkingTokens', { count: analysis.stats.approxTokens })">{{ tokenSize }}</span>
        <ChevronRight v-if="hasContent && !live" :size="14" class="thinking-card-chevron" :class="{ 'is-expanded': isOpen }" aria-hidden="true" />
      </button>
      <button
        v-if="live && hasContent"
        type="button"
        class="thinking-card-live-toggle ui-button"
        data-variant="ghost"
        data-size="xs"
        :aria-expanded="isOpen"
        @click="toggleOpen"
      >
        {{ t(isOpen ? "work.thinkingCollapse" : "work.thinkingExpand") }}
      </button>
    </div>

    <div
      v-if="item.running && !isOpen && previewText !== ''"
      ref="previewBox"
      class="thinking-preview"
      :class="{ 'is-clipped': previewClipped }"
      aria-hidden="true"
      @scroll.passive="onPreviewScroll"
    >
      <span>{{ previewText }}</span>
    </div>

    <div v-if="isOpen" class="thinking-card-panel">
      <div class="thinking-card-toolbar">
        <div class="thinking-card-toolbar-meta">
          <span class="thinking-card-tokens" :title="t('work.thinkingTokens', { count: analysis.stats.approxTokens })">{{ tokenSize }}</span>
          <span v-if="analysis.stats.lines > 0" class="thinking-card-lines">· {{ t("work.thinkingLines", { count: analysis.stats.lines }, analysis.stats.lines) }}</span>
        </div>
        <div class="thinking-card-actions">
          <button
            v-if="canToggleHeight"
            type="button"
            class="ui-icon-button thinking-card-fullheight"
            data-variant="ghost"
            data-size="xs"
            :aria-label="t(bodyFullHeight ? 'work.thinkingCompactHeight' : 'work.thinkingFullHeight')"
            v-tooltip="t(bodyFullHeight ? 'work.thinkingCompactHeight' : 'work.thinkingFullHeight')"
            @click="toggleFullHeight"
          >
            <Minimize2 v-if="bodyFullHeight" aria-hidden="true" />
            <Maximize2 v-else aria-hidden="true" />
          </button>
          <button
            type="button"
            class="ui-button thinking-card-copy"
            data-variant="ghost"
            data-size="xs"
            :aria-label="t('work.thinkingCopy')"
            :title="t('work.thinkingCopy')"
            @click="copy"
          >
            <Check v-if="copied" class="is-copied" aria-hidden="true" />
            <Copy v-else aria-hidden="true" />{{ t(copied ? "timeline.copied" : "timeline.copy") }}
          </button>
        </div>
      </div>
      <nav v-if="analysis.sections.length >= 2" class="thinking-card-outline" :aria-label="t('work.thinkingOutline')">
        <button
          v-for="(section, index) in analysis.sections"
          :key="section.id"
          type="button"
          class="thinking-card-outline-pill"
          :title="section.title"
          @click="jumpToSection(section)"
        >
          <span class="thinking-card-outline-index" aria-hidden="true">{{ index + 1 }}.</span>
          <span class="thinking-card-outline-label">{{ section.title }}</span>
        </button>
      </nav>
      <div
        ref="bodyRef"
        class="thinking-card-body"
        :class="{ 'is-full-height': bodyFullHeight, 'is-streaming': item.running }"
        data-find
        @scroll.passive="onBodyScroll"
      >
        <ChatMarkdown :content="thinkingText" :final="!item.running" :message-id="item.id" />
      </div>
    </div>
  </div>
</template>
