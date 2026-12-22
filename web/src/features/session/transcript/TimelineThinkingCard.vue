<script setup lang="ts">
import { computed, inject, nextTick, onActivated, onBeforeUnmount, onDeactivated, ref, watch } from "vue"
import { ArrowDown, Brain, Check, ChevronDown, ChevronRight, ChevronUp, Copy, FileText, LoaderCircle, Maximize2, Minimize2, Search, X } from "lucide-vue-next"
import { useI18n } from "vue-i18n"
import { copyText } from "../../../clipboard"
import ChatMarkdown from "../../../components/ChatMarkdown.vue"
import { LINK_CONTEXT } from "../../../components/link-context"
import { fileLink } from "../../../mentions"
import { useSecretMask } from "../../../secret-mask"
import { useFilesStore } from "../../../stores/files"
import { usePanesStore } from "../../../stores/panes"
import { useToastStore } from "../../../stores/toast"
import { useUiStore } from "../../../stores/ui"
import { clearMatches, findTextRanges, paintMatches } from "./find"
import { analyzeThinking, formatThinkingSize, type ThinkingSection } from "./thinking-summary"
import { formatElapsedSeconds, TIMELINE_NOW } from "./timeline-time"
import { thoughtPlain, TRANSCRIPT_VIEW, type WorkItem } from "./work"

type ThinkingItem = Extract<WorkItem, { kind: "thinking" }>

const props = withDefaults(defineProps<{ item: ThinkingItem; expanded: boolean; live?: boolean }>(), { live: false })
const emit = defineEmits<{ toggle: [] }>()
const { t, locale } = useI18n()
const now = inject(TIMELINE_NOW, undefined)
const view = inject(TRANSCRIPT_VIEW, undefined)
const link = inject(LINK_CONTEXT, undefined)
const shown = useSecretMask()
const toast = useToastStore()
const filesStore = useFilesStore()
const panesStore = usePanesStore()
const uiStore = useUiStore()
let unmounted = false
const fileSession = computed(() => {
  const context = link?.value
  return context?.filePane === true && filesStore.readable(context.sessionId) ? context.sessionId : undefined
})
function mentionThinkingFile(path: string): void {
  const context = link?.value
  const sessionId = fileSession.value
  if (context === undefined || sessionId === undefined) return
  const base = (context.base ?? "").replace(/\/+$/, "")
  const normalized = path.replace(/\\/g, "/")
  const target = normalized.startsWith("/") || normalized.startsWith("~/")
    ? normalized
    : base !== "" ? `${base}/${normalized.replace(/^(\.\/)+/, "")}` : normalized
  uiStore.requestComposerInsert(sessionId, fileLink(`@${path}`, target))
}
async function openThinkingFile(path: string): Promise<void> {
  const sessionId = fileSession.value
  if (sessionId === undefined) return
  try {
    const opened = await filesStore.open(sessionId, path)
    if (unmounted || fileSession.value !== sessionId) return
    if (!opened) {
      toast.push({ tone: "danger", title: t("terminal.fileNotInWorkspace"), description: path })
      return
    }
    panesStore.show(sessionId, "files")
  } catch (cause) {
    if (unmounted || fileSession.value !== sessionId) return
    toast.push({ tone: "danger", title: t("chat.openFailed"), description: cause instanceof Error ? cause.message : String(cause) })
  }
}
function onThinkingFileClick(path: string, event?: MouseEvent): void {
  if (event?.altKey) {
    event.preventDefault()
    mentionThinkingFile(path)
    return
  }
  void openThinkingFile(path)
}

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

/** Compact token figure for the live streaming capsule. */
function compactTokens(tokens: number): string {
  if (tokens >= 1_000_000) return `${Math.round(tokens / 100_000) / 10}M`
  if (tokens >= 1000) return `${Math.round(tokens / 100) / 10}K`
  return String(tokens)
}
/** Live streaming token count and estimated speed once a thought has been running for 1.5s. */
const liveStats = computed(() => {
  if (!props.item.running || props.item.startedAt === undefined) return undefined
  const current = now?.value ?? Date.now()
  const elapsedMs = Math.max(0, current - props.item.startedAt)
  if (elapsedMs < 1500) return undefined
  const tokens = Math.round(analysis.value.stats.approxTokens)
  if (tokens <= 0) return undefined
  const speed = new Intl.NumberFormat(locale.value, { maximumFractionDigits: 1 }).format(tokens / (elapsedMs / 1000))
  return t("work.thinkingLiveStats", { tokens: compactTokens(tokens), speed })
})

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
const collapsedSections = computed(() => props.item.running || isOpen.value ? [] : analysis.value.sections.slice(0, 2))
const showDuration = computed(() => !props.item.running && !isOpen.value && thinkingDuration.value !== "")
const showTokens = computed(() => !props.item.running && !isOpen.value && analysis.value.stats.approxTokens >= 80)

function expandOnly(): void {
  if (hasContent.value) {
    if (props.live) liveExpanded.value = true
    else emit("toggle")
  }
}
function toggleOpen(): void {
  if (!hasContent.value) return
  if (props.live) liveExpanded.value = !liveExpanded.value
  emit("toggle")
}

/** The latest lines of a thought under way, as readable prose with its paragraph breaks. */
const previewText = computed(() => {
  if (!props.item.running || isOpen.value) return ""
  const plain = thoughtPlain(throttledContent.value).replace(/\n{3,}/g, "\n\n").trim()
  if (plain.length <= PREVIEW_CHARS) return plain
  const tail = plain.slice(-PREVIEW_CHARS)
  const start = tail.search(/\s/)
  return start < 0 ? tail : tail.slice(start + 1)
})
const previewBox = ref<HTMLElement | null>(null)
const previewClipped = ref(false)
const previewFollowing = ref(true)
const previewPaused = ref(false)
let smoothPreview = false
let smoothPreviewTimer: ReturnType<typeof setTimeout> | undefined

function notePreviewScroll(box: HTMLElement): void {
  previewFollowing.value = box.scrollHeight - box.scrollTop - box.clientHeight <= FOLLOW_THRESHOLD
  previewPaused.value = props.item.running && !previewFollowing.value
  previewClipped.value = box.scrollHeight > box.clientHeight + 1 && box.scrollTop > 0
}

async function followPreview(): Promise<void> {
  await nextTick()
  const box = previewBox.value
  if (box === null) return
  if (previewFollowing.value) box.scrollTop = box.scrollHeight
  previewClipped.value = box.scrollHeight > box.clientHeight + 1 && box.scrollTop > 0
}

watch(previewBox, (box) => {
  previewFollowing.value = true
  previewPaused.value = false
  if (box !== null) void followPreview()
})
watch(previewText, () => void followPreview(), { immediate: true })

function onPreviewScroll(): void {
  const box = previewBox.value
  if (box === null) return
  if (smoothPreview) {
    previewClipped.value = box.scrollHeight > box.clientHeight + 1 && box.scrollTop > 0
    return
  }
  notePreviewScroll(box)
}

const bodyRef = ref<HTMLElement | null>(null)
const bodyFollowing = ref(true)
const bodyPaused = ref(false)
let smoothBody = false
let smoothBodyTimer: ReturnType<typeof setTimeout> | undefined

function onBodyScroll(): void {
  const box = bodyRef.value
  if (box === null) return
  if (!smoothBody) {
    bodyFollowing.value = box.scrollHeight - box.scrollTop - box.clientHeight <= FOLLOW_THRESHOLD
    bodyPaused.value = props.item.running && !bodyFollowing.value
  }
  updateActiveSection()
}

async function followBody(): Promise<void> {
  await nextTick()
  const box = bodyRef.value
  if (box === null) return
  if (bodyFullHeight.value) {
    bodyFollowing.value = true
    bodyPaused.value = false
  } else if (props.item.running && bodyFollowing.value) {
    box.scrollTop = box.scrollHeight
  }
  updateActiveSection()
}

watch(bodyRef, (box) => {
  if (box === null) return
  bodyFollowing.value = true
  bodyPaused.value = false
  void followBody()
  attachSearchObserver()
})
watch([thinkingText, () => props.item.running, isOpen, bodyFullHeight], () => void followBody())

watch(() => props.item.running, (running) => {
  previewFollowing.value = true
  previewPaused.value = false
  bodyFollowing.value = true
  bodyPaused.value = false
  smoothPreview = false
  smoothBody = false
  clearTimeout(smoothPreviewTimer)
  clearTimeout(smoothBodyTimer)
  if (running) updateActiveSection()
})

function prefersReducedMotion(): boolean {
  return typeof window !== "undefined" && typeof window.matchMedia === "function" && window.matchMedia("(prefers-reduced-motion: reduce)").matches
}

/** Jumps to the bottom of the live preview or the expanded body and resumes auto-follow. */
function followLatest(): void {
  if (isOpen.value) {
    const box = bodyRef.value
    bodyFollowing.value = true
    bodyPaused.value = false
    if (box === null) return
    if (prefersReducedMotion() || typeof box.scrollTo !== "function") {
      box.scrollTop = box.scrollHeight
      updateActiveSection()
      return
    }
    smoothBody = true
    clearTimeout(smoothBodyTimer)
    box.scrollTo({ top: box.scrollHeight, behavior: "smooth" })
    smoothBodyTimer = setTimeout(() => {
      smoothBody = false
      bodyFollowing.value = true
      bodyPaused.value = false
    }, 480)
    return
  }
  const box = previewBox.value
  previewFollowing.value = true
  previewPaused.value = false
  if (box === null) return
  if (prefersReducedMotion() || typeof box.scrollTo !== "function") {
    box.scrollTop = box.scrollHeight
    previewClipped.value = box.scrollHeight > box.clientHeight + 1 && box.scrollTop > 0
    return
  }
  smoothPreview = true
  clearTimeout(smoothPreviewTimer)
  box.scrollTo({ top: box.scrollHeight, behavior: "smooth" })
  smoothPreviewTimer = setTimeout(() => {
    smoothPreview = false
    previewFollowing.value = true
    previewPaused.value = false
  }, 480)
}

const copied = ref(false)
let copiedTimer: ReturnType<typeof setTimeout> | undefined
let outlineTimer: ReturnType<typeof setTimeout> | undefined
let outlineTargetElement: HTMLElement | undefined

function clearOutlineTarget(): void {
  outlineTargetElement?.classList?.remove("is-outline-target")
  outlineTargetElement = undefined
}

const searchOpen = ref(false)
const searchQuery = ref("")
const searchIndex = ref(0)
const searchCount = ref(0)
const searchInput = ref<HTMLInputElement>()
const searchOwner = Symbol("thinking-search")
let searchRanges: Range[] = []
let searchObserver: MutationObserver | undefined
let searchTimer: ReturnType<typeof setTimeout> | undefined

const canSearch = computed(() => isOpen.value && analysis.value.stats.lines >= 6)

function revealSearchMatch(range: Range | undefined): void {
  if (range === undefined) return
  const body = bodyRef.value
  if (body === null || typeof body.getBoundingClientRect !== "function" || typeof range.getBoundingClientRect !== "function") return
  const rect = range.getBoundingClientRect()
  const box = body.getBoundingClientRect()
  const behavior: ScrollBehavior = prefersReducedMotion() ? "auto" : "smooth"
  if (bodyFullHeight.value) {
    const element = range.startContainer.parentElement
    if (element !== null && typeof element.scrollIntoView === "function") element.scrollIntoView({ block: "center", behavior })
    return
  }
  if (rect.top >= box.top + 8 && rect.bottom <= box.bottom - 8) return
  const top = Math.max(0, body.scrollTop + rect.top - box.top - Math.max(16, (body.clientHeight - (rect.bottom - rect.top)) / 3))
  if (typeof body.scrollTo === "function") body.scrollTo({ top, behavior })
  else body.scrollTop = top
}

function applySearch(keepIndex: boolean): void {
  clearTimeout(searchTimer)
  searchTimer = undefined
  const body = bodyRef.value
  let ranges: Range[] = []
  if (searchOpen.value && searchQuery.value.trim() !== "" && body !== null && typeof body.querySelectorAll === "function") {
    try {
      ranges = findTextRanges([body], searchQuery.value, false)
    } catch {
      ranges = []
    }
  }
  searchRanges = ranges
  searchCount.value = ranges.length
  if (ranges.length === 0) {
    searchIndex.value = 0
    clearMatches(searchOwner)
    return
  }
  searchIndex.value = keepIndex ? Math.max(0, Math.min(searchIndex.value, ranges.length - 1)) : 0
  paintMatches(searchOwner, ranges, ranges[searchIndex.value])
  if (!keepIndex) revealSearchMatch(ranges[searchIndex.value])
}

function stepSearch(delta: 1 | -1): void {
  if (searchCount.value === 0) return
  searchIndex.value = (searchIndex.value + delta + searchCount.value) % searchCount.value
  const current = searchRanges[searchIndex.value]
  paintMatches(searchOwner, searchRanges, current)
  revealSearchMatch(current)
}

function attachSearchObserver(): void {
  searchObserver?.disconnect()
  searchObserver = undefined
  const body = bodyRef.value
  if (!searchOpen.value || body === null || typeof MutationObserver === "undefined" || typeof body.querySelectorAll !== "function") return
  try {
    searchObserver = new MutationObserver(() => {
      if (!searchOpen.value || searchQuery.value.trim() === "" || searchTimer !== undefined) return
      searchTimer = setTimeout(() => {
        searchTimer = undefined
        if (searchOpen.value && canSearch.value) applySearch(true)
      }, 120)
    })
    searchObserver.observe(body, { childList: true, subtree: true, characterData: true })
  } catch {
    searchObserver = undefined
  }
}

function closeSearch(): void {
  searchOpen.value = false
  searchQuery.value = ""
  searchIndex.value = 0
  searchCount.value = 0
  searchRanges = []
  clearTimeout(searchTimer)
  searchTimer = undefined
  searchObserver?.disconnect()
  searchObserver = undefined
  clearMatches(searchOwner)
}

async function toggleSearch(): Promise<void> {
  if (searchOpen.value) {
    closeSearch()
    return
  }
  if (!canSearch.value) return
  searchOpen.value = true
  searchQuery.value = ""
  searchIndex.value = 0
  searchCount.value = 0
  attachSearchObserver()
  await nextTick()
  searchInput.value?.focus()
  searchInput.value?.select?.()
}

function onSearchKey(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229) return
  if (event.key === "Enter") {
    event.preventDefault()
    event.stopPropagation()
    stepSearch(event.shiftKey ? -1 : 1)
    return
  }
  if (event.key === "Escape") {
    event.preventDefault()
    event.stopPropagation()
    if (searchQuery.value !== "") {
      searchQuery.value = ""
      applySearch(false)
      void nextTick(() => searchInput.value?.focus())
    } else {
      closeSearch()
    }
  }
}

watch(searchQuery, () => {
  searchIndex.value = 0
  applySearch(false)
}, { flush: "post" })

const activeSectionId = ref<string>()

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

function updateActiveSection(): void {
  const body = bodyRef.value
  if (body === null || typeof body.getBoundingClientRect !== "function") return
  const sections = analysis.value.sections
  if (sections.length < 2) {
    activeSectionId.value = undefined
    return
  }
  const targets = outlineTargets()
  if (targets.size === 0) return
  const box = body.getBoundingClientRect()
  const threshold = box.top + 20
  let active: string | undefined
  for (const section of sections) {
    const target = targets.get(section.id)
    if (target === undefined) continue
    const rect = typeof target.getBoundingClientRect === "function" ? target.getBoundingClientRect() : undefined
    if (rect !== undefined && rect.top <= threshold) active = section.id
  }
  activeSectionId.value = active ?? sections[0]?.id
}

watch([isOpen, () => analysis.value.sections.length], async () => {
  await nextTick()
  updateActiveSection()
})

function normalizedText(text: string): string {
  return text.replace(/\s+/g, " ").trim().toLowerCase()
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
  activeSectionId.value = section.id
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

async function jumpWhenReady(section: ThinkingSection): Promise<void> {
  const frame = (): Promise<void> => new Promise((resolve) => {
    if (typeof requestAnimationFrame === "function") requestAnimationFrame(() => resolve())
    else setTimeout(resolve, 16)
  })
  for (let attempt = 0; attempt < 12; attempt++) {
    await nextTick()
    if (!isOpen.value) return
    if (outlineTargets().get(section.id) !== undefined) {
      jumpToSection(section)
      return
    }
    await frame()
  }
}

let pendingSection: string | undefined

function openSection(section: ThinkingSection): void {
  if (!isOpen.value) {
    pendingSection = section.id
    if (props.live) liveExpanded.value = true
    else emit("toggle")
    return
  }
  void jumpWhenReady(section)
}

const activePhaseSection = computed<ThinkingSection | undefined>(() => {
  const phase = analysis.value.activePhase
  if (phase === "") return undefined
  const sections = analysis.value.sections
  return sections.find((section) => section.title === phase)
    ?? sections.find((section) => section.title.startsWith(phase) || phase.startsWith(section.title))
    ?? sections.at(-1)
})

function openPhase(): void {
  const section = activePhaseSection.value
  if (section !== undefined) openSection(section)
  else expandOnly()
}

watch(isOpen, async (open) => {
  if (!open) {
    pendingSection = undefined
    activeSectionId.value = undefined
    if (searchOpen.value) closeSearch()
    return
  }
  attachSearchObserver()
  if (searchOpen.value && canSearch.value) applySearch(true)
  if (pendingSection === undefined) {
    await nextTick()
    updateActiveSection()
    return
  }
  const section = analysis.value.sections.find((entry) => entry.id === pendingSection)
  pendingSection = undefined
  if (section !== undefined) void jumpWhenReady(section)
})

onBeforeUnmount(() => {
  unmounted = true
  clearTimeout(copiedTimer)
  clearTimeout(outlineTimer)
  clearTimeout(smoothPreviewTimer)
  clearTimeout(smoothBodyTimer)
  clearTimeout(searchTimer)
  searchObserver?.disconnect()
  searchObserver = undefined
  clearAnalysisTimer()
  clearOutlineTarget()
  clearMatches(searchOwner)
})
onDeactivated(() => {
  clearTimeout(copiedTimer)
  clearTimeout(outlineTimer)
  clearTimeout(smoothPreviewTimer)
  clearTimeout(smoothBodyTimer)
  clearTimeout(searchTimer)
  searchTimer = undefined
  clearAnalysisTimer()
  clearOutlineTarget()
  searchObserver?.disconnect()
  searchObserver = undefined
  clearMatches(searchOwner)
})
onActivated(() => {
  syncAnalysis()
  if (searchOpen.value && canSearch.value) {
    attachSearchObserver()
    applySearch(true)
  }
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
  closeSearch()
  pendingSection = undefined
  activeSectionId.value = undefined
  previewFollowing.value = true
  previewPaused.value = false
  bodyFollowing.value = true
  bodyPaused.value = false
  smoothPreview = false
  smoothBody = false
  clearTimeout(smoothPreviewTimer)
  clearTimeout(smoothBodyTimer)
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
        <span v-if="liveStats" class="thinking-card-live-stats" aria-live="off">{{ liveStats }}</span>
        <span v-if="showDuration" class="thinking-card-meta">{{ thinkingDuration }}</span>
        <span v-if="showTokens" class="thinking-card-token-badge" :title="t('work.thinkingTokens', { count: analysis.stats.approxTokens })">{{ tokenSize }}</span>
        <ChevronRight v-if="hasContent && !live" :size="14" class="thinking-card-chevron" :class="{ 'is-expanded': isOpen }" aria-hidden="true" />
      </button>
      <button
        v-if="item.running && analysis.activePhase !== ''"
        type="button"
        class="thinking-card-phase thinking-card-phase-btn"
        :title="t('work.thinkingOutline')"
        @click.stop="openPhase"
      >{{ analysis.activePhase }}</button>
      <span v-if="showHighlights" class="thinking-card-highlights">
        <button
          v-for="section in collapsedSections"
          :key="section.id"
          type="button"
          class="thinking-card-chip thinking-card-chip-btn"
          :title="section.title"
          @click.stop="openSection(section)"
        >{{ section.title }}</button>
      </span>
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

    <div v-if="!item.running && (analysis.takeaway !== '' || analysis.files.length > 0)" class="thinking-card-summary-strip">
      <p v-if="analysis.takeaway !== ''" class="thinking-card-takeaway" :title="analysis.takeaway">
        <span class="thinking-card-takeaway-label">{{ t("work.thinkingTakeaway") }}</span>
        <span class="thinking-card-takeaway-text">{{ analysis.takeaway }}</span>
      </p>
      <span v-if="analysis.files.length > 0" class="thinking-card-files" :aria-label="t('work.thinkingFiles')">
        <template v-for="file in analysis.files" :key="file">
          <button
            v-if="fileSession"
            type="button"
            class="thinking-card-file thinking-card-file-btn"
            :title="t('work.thinkingFileHint')"
            v-tooltip="{ text: t('work.thinkingFileHint'), keys: 'Alt' }"
            @click="onThinkingFileClick(file, $event)"
          >
            <FileText aria-hidden="true" />{{ file }}
          </button>
          <span v-else class="thinking-card-file" :title="file">
            <FileText aria-hidden="true" />{{ file }}
          </span>
        </template>
      </span>
    </div>

    <div v-if="item.running && !isOpen && previewText !== ''" class="thinking-preview-wrap">
      <div
        ref="previewBox"
        class="thinking-preview"
        :class="{ 'is-clipped': previewClipped }"
        aria-hidden="true"
        @scroll.passive="onPreviewScroll"
      >
        <span>{{ previewText }}</span>
      </div>
      <button v-if="previewPaused" type="button" class="thinking-follow-pill" @click="followLatest">
        <ArrowDown :size="12" aria-hidden="true" />{{ t("work.thinkingFollowLatest") }}
      </button>
    </div>

    <div v-if="isOpen" class="thinking-card-panel">
      <div class="thinking-card-toolbar">
        <div class="thinking-card-toolbar-meta">
          <span class="thinking-card-tokens" :title="t('work.thinkingTokens', { count: analysis.stats.approxTokens })">{{ tokenSize }}</span>
          <span v-if="analysis.stats.lines > 0" class="thinking-card-lines">· {{ t("work.thinkingLines", { count: analysis.stats.lines }, analysis.stats.lines) }}</span>
        </div>
        <div class="thinking-card-actions">
          <button
            v-if="canSearch"
            type="button"
            class="ui-icon-button thinking-card-search-toggle"
            data-variant="ghost"
            data-size="xs"
            :aria-pressed="searchOpen"
            :aria-label="t('work.thinkingSearch')"
            v-tooltip="t('work.thinkingSearch')"
            @click="toggleSearch"
          >
            <Search aria-hidden="true" />
          </button>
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
      <div v-if="searchOpen && canSearch" class="thinking-card-search" role="search" :aria-label="t('work.thinkingSearch')">
        <Search :size="13" class="thinking-card-search-icon" aria-hidden="true" />
        <input
          ref="searchInput"
          v-model="searchQuery"
          class="thinking-card-search-input"
          type="text"
          :placeholder="t('work.thinkingSearchPlaceholder')"
          :aria-label="t('work.thinkingSearchPlaceholder')"
          autocomplete="off"
          autocapitalize="off"
          spellcheck="false"
          @keydown="onSearchKey"
        >
        <span class="thinking-card-search-count" aria-live="polite">{{ searchCount > 0 ? `${searchIndex + 1} / ${searchCount}` : "0 / 0" }}</span>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :disabled="searchCount === 0" :aria-label="t('find.previous')" v-tooltip="t('find.previous')" @click="stepSearch(-1)">
          <ChevronUp aria-hidden="true" />
        </button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :disabled="searchCount === 0" :aria-label="t('find.next')" v-tooltip="t('find.next')" @click="stepSearch(1)">
          <ChevronDown aria-hidden="true" />
        </button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('find.close')" v-tooltip="t('find.close')" @click="closeSearch">
          <X aria-hidden="true" />
        </button>
      </div>
      <nav v-if="analysis.sections.length >= 2" class="thinking-card-outline" :aria-label="t('work.thinkingOutline')">
        <button
          v-for="(section, index) in analysis.sections"
          :key="section.id"
          type="button"
          class="thinking-card-outline-pill"
          :class="{ 'is-active': activeSectionId === section.id }"
          :data-active="activeSectionId === section.id || undefined"
          :aria-current="activeSectionId === section.id ? 'true' : undefined"
          :title="section.title"
          @click="openSection(section)"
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
      <button v-if="item.running && bodyPaused && !bodyFullHeight" type="button" class="thinking-follow-pill" @click="followLatest">
        <ArrowDown :size="12" aria-hidden="true" />{{ t("work.thinkingFollowLatest") }}
      </button>
    </div>
  </div>
</template>
