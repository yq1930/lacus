<script setup lang="ts">
import { computed, onBeforeUnmount, provide, ref } from "vue"
import { useI18n } from "vue-i18n"
import { Check, Copy } from "lucide-vue-next"
import ChatMarkdown from "../../../components/ChatMarkdown.vue"
import { copyText } from "../../../clipboard"
import { QUICK_REPLY } from "../../../quick-replies"
import { replyWords } from "../../../reply-words"
import { useToastStore } from "../../../stores/toast"

/**
 * `actions: false` leaves the copy button to the turn footer below the reply. `reply` sends a quick reply
 * (§4.16): given to the Session's latest reply while the user may answer it, the buttons of its ```choices block.
 */
const props = withDefaults(defineProps<{ text: string; final: boolean; messageId: string; actions?: boolean; reply?: (text: string) => Promise<void> }>(), { actions: true, reply: undefined })
const { t } = useI18n()
const toast = useToastStore()
const copied = ref(false)
provide(QUICK_REPLY, computed(() => props.reply))
let copiedTimer: ReturnType<typeof setTimeout> | undefined

onBeforeUnmount(() => clearTimeout(copiedTimer))

async function copy(): Promise<void> {
  try {
    await copyText(replyWords(props.text, t))
    copied.value = true
    clearTimeout(copiedTimer)
    copiedTimer = setTimeout(() => { copied.value = false }, 1500)
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}
</script>

<template>
  <article class="timeline-row" data-role="assistant">
    <strong class="sr-only">{{ t("chat.assistant") }}</strong>
    <ChatMarkdown :content="text" :final="final" :message-id="messageId" data-find />
    <div v-if="actions" class="turn-actions">
      <button class="ui-icon-button" data-variant="ghost" data-size="sm" type="button" v-tooltip="t('message.copyMarkdown')" :aria-label="t('message.copyMarkdown')" @click="copy">
        <Check v-if="copied" class="is-copied" aria-hidden="true" />
        <Copy v-else aria-hidden="true" />
      </button>
    </div>
  </article>
</template>

<style scoped>
.is-copied { color: var(--success); }
</style>
