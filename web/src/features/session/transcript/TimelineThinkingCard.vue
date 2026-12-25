<script setup lang="ts">
import { computed, inject, nextTick, onBeforeUnmount, onDeactivated, ref, watch } from "vue"
import { ArrowDown, Check, ChevronRight, Copy, LoaderCircle } from "lucide-vue-next"
import { useI18n } from "vue-i18n"
import { copyText } from "../../../clipboard"
import ChatMarkdown from "../../../components/ChatMarkdown.vue"
import { useSecretMask } from "../../../secret-mask"
import { useToastStore } from "../../../stores/toast"
import { formatElapsedSeconds, TIMELINE_NOW } from "./timeline-time"
import { thoughtHeading, thoughtSummary, TRANSCRIPT_VIEW, type WorkItem } from "./work"

type ThinkingItem = Extract<WorkItem, { kind: "thinking" }>

const props = withDefaults(defineProps<{ item: ThinkingItem; expanded: boolean; live?: boolean; inGroup?: boolean }>(), { live: false, inGroup: false })
const emit = defineEmits<{ toggle: [] }>()
const { t, locale } = useI18n()
const now = inject(TIMELINE_NOW, undefined)
const view = inject(TRANSCRIPT_VIEW, undefined)
const toast = useToastStore()
const shown = useSecretMask()

const FOLLOW_THRESHOLD = 24

/** ChatMarkdown masks its own content (with a stand-in that keeps masks out of emphasis), so it gets the raw text. */
const thinkingText = computed(() => props.item.content.trim())
const hasContent = computed(() => thinkingText.value !== "")
const liveExpanded = ref(props.item.running)
const isOpen = computed(() => hasContent.value && (props.live ? liveExpanded.value : props.expanded))
const canInnerScroll = computed(() => view === undefined || view.value === "normal")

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
/** Inline synopsis: folded thoughts always surface their key takeaway; streaming expanded thoughts show their live heading if any. */
const headerPreview = computed(() => {
  if (!hasContent.value) return ""
  if (!isOpen.value) {
    const summary = thoughtSummary(thinkingText.value, props.item.running)
    return summary === "" ? "" : shown.value(summary)
  }
  if (props.item.running) {
    const topic = thoughtHeading(thinkingText.value, "last")
    return topic === "" ? "" : shown.value(topic)
  }
  return ""
})
const headerTooltip = computed(() => headerPreview.value === "" ? undefined : `${thinkingTitle.value} · ${headerPreview.value}`)

function toggleOpen(): void {
  if (!hasContent.value) return
  if (props.live) liveExpanded.value = !liveExpanded.value
  emit("toggle")
}

const bodyRef = ref<HTMLElement | null>(null)
const bodyFollowing = ref(true)
const bodyPaused = ref(false)
let smoothBody = false
let smoothBodyTimer: ReturnType<typeof setTimeout> | undefined
let followFrame: number | undefined

function stopSmoothBody(): void {
  clearTimeout(smoothBodyTimer)
  smoothBodyTimer = undefined
  smoothBody = false
}

function cancelFollowFrame(): void {
  if (followFrame !== undefined && typeof cancelAnimationFrame === "function") cancelAnimationFrame(followFrame)
  followFrame = undefined
}

function onBodyScroll(): void {
  if (smoothBody) return
  const box = bodyRef.value
  if (box === null) return
  const atBottom = box.scrollHeight - box.scrollTop - box.clientHeight <= FOLLOW_THRESHOLD
  bodyFollowing.value = atBottom
  bodyPaused.value = props.item.running && !atBottom
}

function applyFollowBody(): void {
  const box = bodyRef.value
  if (box === null) return
  if (!canInnerScroll.value) {
    bodyFollowing.value = true
    bodyPaused.value = false
    return
  }
  if (props.item.running && bodyFollowing.value) box.scrollTop = box.scrollHeight
}

function followBody(): void {
  if (typeof requestAnimationFrame !== "function") {
    void nextTick(applyFollowBody)
    return
  }
  if (followFrame !== undefined) return
  followFrame = requestAnimationFrame(() => {
    followFrame = undefined
    applyFollowBody()
  })
}

watch(bodyRef, (box) => {
  if (box === null) return
  bodyFollowing.value = true
  bodyPaused.value = false
  followBody()
})
watch([thinkingText, () => props.item.running, isOpen, canInnerScroll], () => followBody())
watch(() => props.item.running, (running) => {
  bodyFollowing.value = true
  bodyPaused.value = false
  stopSmoothBody()
  if (running) followBody()
})

function prefersReducedMotion(): boolean {
  return typeof window !== "undefined" && typeof window.matchMedia === "function" && window.matchMedia("(prefers-reduced-motion: reduce)").matches
}

/** Jumps to the bottom of the expanded body and resumes auto-follow. */
function followLatest(): void {
  const box = bodyRef.value
  bodyFollowing.value = true
  bodyPaused.value = false
  if (box === null) return
  if (prefersReducedMotion() || typeof box.scrollTo !== "function") {
    box.scrollTop = box.scrollHeight
    return
  }
  smoothBody = true
  clearTimeout(smoothBodyTimer)
  box.scrollTo({ top: box.scrollHeight, behavior: "smooth" })
  smoothBodyTimer = setTimeout(() => {
    stopSmoothBody()
    bodyFollowing.value = true
    bodyPaused.value = false
  }, 480)
}

const copied = ref(false)
let copiedTimer: ReturnType<typeof setTimeout> | undefined
let unmounted = false

function clearCopiedTimer(): void {
  clearTimeout(copiedTimer)
  copiedTimer = undefined
}

async function copy(): Promise<void> {
  const id = props.item.id
  try {
    await copyText(props.item.content.trim())
  } catch {
    if (!unmounted) toast.push({ tone: "danger", title: t("chat.copyFailed") })
    return
  }
  if (unmounted || props.item.id !== id) return
  copied.value = true
  clearCopiedTimer()
  copiedTimer = setTimeout(() => {
    copied.value = false
    copiedTimer = undefined
  }, 1500)
}

watch(() => props.item.id, () => {
  liveExpanded.value = props.item.running
  copied.value = false
  clearCopiedTimer()
  bodyFollowing.value = true
  bodyPaused.value = false
  stopSmoothBody()
  cancelFollowFrame()
})

onBeforeUnmount(() => {
  unmounted = true
  clearCopiedTimer()
  stopSmoothBody()
  cancelFollowFrame()
})
onDeactivated(() => {
  clearCopiedTimer()
  copied.value = false
  stopSmoothBody()
  cancelFollowFrame()
})
</script>

<template>
  <div class="thinking-card" :class="{ 'is-running': item.running, 'is-in-group': inGroup }">
    <button
      type="button"
      class="thinking-card-header"
      :class="{ 'is-running': item.running, 'is-in-group': inGroup }"
      :aria-expanded="hasContent ? isOpen : undefined"
      :disabled="!hasContent"
      :title="headerTooltip"
      @click="toggleOpen"
    >
      <span v-if="inGroup" class="thinking-rail-node" :class="{ 'is-running': item.running }" aria-hidden="true">
        <LoaderCircle v-if="item.running" :size="14" class="timeline-work-icon is-spinning" />
        <span v-else class="thinking-rail-dot" />
      </span>
      <span class="thinking-card-label">
        <span class="thinking-card-title">{{ thinkingTitle }}</span>
        <template v-if="headerPreview">
          <span class="thinking-card-sep" aria-hidden="true">·</span>
          <span class="thinking-card-preview">{{ headerPreview }}</span>
        </template>
      </span>
      <ChevronRight v-if="hasContent" :size="14" class="thinking-card-chevron" :class="{ 'is-expanded': isOpen }" aria-hidden="true" />
    </button>

    <div v-if="isOpen" class="thinking-card-panel">
      <div
        ref="bodyRef"
        class="thinking-card-body"
        :class="{ 'is-streaming': item.running }"
        data-find
        @scroll.passive="onBodyScroll"
      >
        <ChatMarkdown :content="thinkingText" :final="!item.running" :message-id="item.id" />
      </div>
      <button
        type="button"
        class="ui-icon-button thinking-card-copy"
        data-variant="ghost"
        data-size="xs"
        :data-copied="copied || undefined"
        :aria-label="t('work.thinkingCopy')"
        v-tooltip="t('work.thinkingCopy')"
        @click="copy"
      >
        <Check v-if="copied" class="is-copied" aria-hidden="true" />
        <Copy v-else aria-hidden="true" />
      </button>
      <button v-if="item.running && bodyPaused && canInnerScroll" type="button" class="thinking-follow-pill" @click="followLatest">
        <ArrowDown :size="12" aria-hidden="true" />{{ t("work.thinkingFollowLatest") }}
      </button>
    </div>
  </div>
</template>
