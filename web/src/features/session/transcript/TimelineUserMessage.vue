<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { Check, ChevronDown, Copy, GitBranch, Quote, Repeat, Undo2 } from "lucide-vue-next"
import { copyText } from "../../../clipboard"
import type { ImageBlock } from "../../../rpc/protocol"
import { useSecretMask } from "../../../secret-mask"
import { withoutLoadedReferences } from "../../../skill-references"
import { formatTimelineTimestamp } from "./timeline-time"

/**
 * `reveal`: the find bar's current match falls in the message, which opens past its clipped height.
 * `loopRun`: the message is that run of the line's `/loop`, which a label above it says.
 * `rewindable`: the Session can go back to before the message (rewind.ts), its code, its conversation or both.
 */
const props = defineProps<{ text: string; skills?: string[]; images?: readonly ImageBlock[]; at: number; quotable: boolean; branchable: boolean; rewindable?: boolean; reveal?: boolean; loopRun?: number }>()
const emit = defineEmits<{ quote: [text: string]; branch: [text: string]; rewind: []; openImage: [src: string] }>()
const { t, locale } = useI18n()
const shown = useSecretMask()
const content = ref<HTMLElement>()
const overflows = ref(false)
const expanded = ref(false)
watch(() => props.reveal, (reveal) => { if (reveal) expanded.value = true }, { immediate: true })
const copied = ref(false)
let copiedTimer: ReturnType<typeof setTimeout> | undefined

const sentTime = computed(() => formatTimelineTimestamp(new Date(props.at), locale.value))
const hasText = computed(() => props.text.trim() !== "")
/** What the bubble shows: the text without the references of the Skills the message loaded, which the lines under it name. */
const words = computed(() => withoutLoadedReferences(props.text, props.skills ?? []))
const sources = computed(() => (props.images ?? []).map((image) => `data:${image.source.mediaType};base64,${image.source.data}`))

onMounted(async () => {
  await nextTick()
  // Long messages clip at 300px until expanded.
  overflows.value = (content.value?.scrollHeight ?? 0) > 300
})
onBeforeUnmount(() => clearTimeout(copiedTimer))

async function copy(): Promise<void> {
  await copyText(props.text)
  copied.value = true
  clearTimeout(copiedTimer)
  copiedTimer = setTimeout(() => { copied.value = false }, 1500)
}
</script>

<template>
  <article class="user-message" data-role="user">
    <strong class="sr-only">{{ t("chat.you") }}</strong>
    <span v-if="loopRun !== undefined" class="user-loop"><Repeat :size="12" aria-hidden="true" />{{ t("loop.runLabel", { count: loopRun }) }}</span>
    <div v-if="sources.length" class="user-images">
      <button v-for="(src, index) in sources" :key="index" type="button" class="user-image" :aria-label="t('message.viewImage')" aria-haspopup="dialog" @click="emit('openImage', src)">
        <img :src="src" :alt="t('message.image')" width="96" height="96" decoding="async" draggable="false">
      </button>
    </div>
    <div v-if="words.trim() !== ''" class="user-bubble">
      <div ref="content" class="user-bubble-content" :class="{ 'is-clipped': overflows && !expanded }" data-find>{{ shown(words) }}</div>
      <button v-if="overflows" type="button" class="ui-button user-bubble-expand" data-variant="ghost" data-size="xs" :aria-expanded="expanded" @click="expanded = !expanded">
        <ChevronDown aria-hidden="true" :class="{ 'is-expanded': expanded }" />
        <span>{{ expanded ? t("message.collapse") : t("message.expand") }}</span>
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
      <button v-if="rewindable" class="ui-icon-button" data-variant="ghost" data-size="sm" type="button" v-tooltip="t('message.rewind')" :aria-label="t('message.rewind')" @click="emit('rewind')">
        <Undo2 aria-hidden="true" />
      </button>
      <button v-if="branchable && hasText" class="ui-icon-button" data-variant="ghost" data-size="sm" type="button" v-tooltip="t('message.branch')" :aria-label="t('message.branch')" @click="emit('branch', text)">
        <GitBranch aria-hidden="true" />
      </button>
      <button v-if="quotable && hasText" class="ui-icon-button" data-variant="ghost" data-size="sm" type="button" v-tooltip="t('message.quote')" :aria-label="t('message.quote')" @click="emit('quote', text)">
        <Quote aria-hidden="true" />
      </button>
    </div>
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
.user-bubble-content.is-clipped { max-height: 300px; overflow: hidden; }
.user-bubble-expand { margin: var(--space-1) auto 0; }
.user-bubble-expand svg { transition: transform var(--duration-press) var(--ease-out); }
.user-bubble-expand svg.is-expanded { transform: rotate(180deg); }
.user-actions { display: flex; height: var(--control-sm); align-items: center; gap: var(--space-1); color: var(--muted-foreground); opacity: 0; transition: opacity var(--duration-hover) ease; }
.user-message:hover .user-actions, .user-message:focus-within .user-actions { opacity: 1; }
.user-skill { color: var(--muted-foreground); font-size: var(--text-xs); }
.user-sent-time { margin-right: var(--space-1); white-space: nowrap; }
.is-copied { color: var(--success); }
@media (hover: none) { .user-actions { opacity: 1; } }
</style>
