<script setup lang="ts">
import { computed, onActivated, onBeforeUnmount, onDeactivated, provide, ref } from "vue"
import { useI18n } from "vue-i18n"
import { Check, Copy, TextQuote } from "lucide-vue-next"
import ChatMarkdown from "../../../components/ChatMarkdown.vue"
import { copyText } from "../../../clipboard"
import { QUICK_REPLY } from "../../../quick-replies"
import { replyWords } from "../../../reply-words"
import { useSecretMask } from "../../../secret-mask"
import { useToastStore } from "../../../stores/toast"

/**
 * `actions: false` leaves the copy button to the turn footer below the reply. `reply` sends a quick reply
 * (§4.16): given to the Session's latest reply while the user may answer it, the buttons of its ```choices block.
 */
const props = withDefaults(defineProps<{ text: string; final: boolean; messageId: string; actions?: boolean; reply?: (text: string) => Promise<void>; quote?: (text: string) => void }>(), { actions: true, reply: undefined, quote: undefined })
const { t } = useI18n()
const shown = useSecretMask()
const toast = useToastStore()
const copied = ref(false)
provide(QUICK_REPLY, computed(() => props.reply))
let copiedTimer: ReturnType<typeof setTimeout> | undefined
let active = true

function clearCopied(): void {
  clearTimeout(copiedTimer)
  copiedTimer = undefined
  copied.value = false
}
onActivated(() => {
  active = true
})
onBeforeUnmount(() => {
  active = false
  clearCopied()
})
onDeactivated(() => {
  active = false
  clearCopied()
})

async function copy(): Promise<void> {
  const id = props.messageId
  try {
    await copyText(shown.value(replyWords(props.text, t)))
    if (!active || props.messageId !== id) return
    copied.value = true
    clearTimeout(copiedTimer)
    copiedTimer = setTimeout(() => { copied.value = false }, 1500)
  } catch {
    if (active) toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

function quoteReply(): void {
  if (props.quote === undefined) return
  const text = shown.value(replyWords(props.text, t))
  if (text.trim() === "") return
  props.quote(text)
}
</script>

<template>
  <article class="timeline-row" data-role="assistant" :data-streaming="!final ? 'true' : undefined">
    <strong class="sr-only">{{ t("chat.assistant") }}</strong>
    <ChatMarkdown :content="text" :final="final" :message-id="messageId" data-find />
    <span v-if="!final && text.trim() !== ''" class="stream-caret" aria-hidden="true" />
    <div v-if="actions" class="turn-actions">
      <button class="ui-icon-button" data-variant="ghost" data-size="sm" type="button" v-tooltip="t('message.copyMarkdown')" :aria-label="t('message.copyMarkdown')" @click="copy">
        <Check v-if="copied" class="is-copied" aria-hidden="true" />
        <Copy v-else aria-hidden="true" />
      </button>
      <button v-if="quote !== undefined" class="ui-icon-button" data-variant="ghost" data-size="sm" type="button" v-tooltip="t('timeline.quoteSelection')" :aria-label="t('timeline.quoteSelection')" @click="quoteReply">
        <TextQuote aria-hidden="true" />
      </button>
    </div>
  </article>
</template>

<style scoped>
.is-copied { color: var(--success); }
.stream-caret { display: inline-block; width: 6px; height: 14px; margin-top: 2px; border-radius: 2px; background: var(--primary); vertical-align: middle; animation: stream-caret-pulse 1.05s var(--ease-out) infinite; }
@keyframes stream-caret-pulse {
  0%, 100% { opacity: 0.85; transform: scaleY(1); }
  50% { opacity: 0.25; transform: scaleY(0.86); }
}
@media (prefers-reduced-motion: reduce) {
  .stream-caret { animation: none; opacity: 0.65; }
}
</style>
