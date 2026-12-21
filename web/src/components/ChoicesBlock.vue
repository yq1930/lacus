<script setup lang="ts">
import { computed, inject, ref } from "vue"
import { useI18n } from "vue-i18n"
import { LoaderCircle, MessageSquarePlus } from "lucide-vue-next"
import { parseChoices, QUICK_REPLY } from "../quick-replies"
import { useToastStore } from "../stores/toast"
import { WIDGET_PROMPT } from "../widgets"

/**
 * A reply's ```choices block, which markstream hands here in place of its code
 * block: the replies the user is likely to send to the question the reply ends
 * with, as buttons that send one. Only the Session's latest reply shows them,
 * while the user may answer it; on any other reply, and while the block
 * streams, it shows nothing. A block that holds no replies stays code.
 */
defineOptions({ inheritAttrs: false })
const props = defineProps<{ node: { code?: string; raw?: string; loading?: boolean }; loading?: boolean }>()

const { t } = useI18n()
const toast = useToastStore()
const reply = inject(QUICK_REPLY, undefined)
const insertPrompt = inject(WIDGET_PROMPT, undefined)

const code = computed(() => (props.node.code ?? "").trim())
const streaming = computed(() => props.loading === true || props.node.loading === true)
const choices = computed(() => streaming.value ? undefined : parseChoices(code.value))
const send = computed(() => reply?.value)
/** The choice being sent: the buttons wait for it, and a failure leaves them to try again. */
const sending = ref<string>()

function insertToComposer(choice: string): void {
  if (insertPrompt === undefined) return
  insertPrompt(choice)
}

function onChoiceClick(choice: string, event?: MouseEvent): void {
  if (event?.altKey && insertPrompt !== undefined) {
    insertToComposer(choice)
    return
  }
  void choose(choice)
}

async function choose(choice: string): Promise<void> {
  const submit = send.value
  if (submit === undefined || sending.value !== undefined) return
  sending.value = choice
  try {
    await submit(choice)
  } catch (cause) {
    toast.push({ tone: "danger", title: t("quickReply.failed"), description: cause instanceof Error ? cause.message : String(cause) })
  } finally {
    sending.value = undefined
  }
}
</script>

<template>
  <pre v-if="!streaming && choices === undefined" class="choices-code"><code>{{ code }}</code></pre>
  <div v-else-if="choices !== undefined && send !== undefined" class="choices" role="group" :aria-label="t('quickReply.label')">
    <div
      v-for="(choice, index) in choices"
      :key="choice"
      class="choice-item"
    >
      <button
        type="button"
        class="ui-button choice"
        data-variant="secondary"
        data-size="sm"
        :disabled="sending !== undefined"
        :aria-busy="sending === choice"
        @click="onChoiceClick(choice, $event)"
      >
        <LoaderCircle v-if="sending === choice" class="is-spinning" aria-hidden="true" />
        <kbd v-else-if="index < 9" class="ui-kbd choice-key" aria-hidden="true">{{ index + 1 }}</kbd>
        <span class="choice-text">{{ choice }}</span>
      </button>
      <button
        v-if="insertPrompt !== undefined"
        type="button"
        class="ui-icon-button choice-insert"
        data-variant="ghost"
        data-size="xs"
        :disabled="sending !== undefined"
        :aria-label="t('quickReply.insert')"
        v-tooltip="t('quickReply.insert')"
        @click="insertToComposer(choice)"
      >
        <MessageSquarePlus aria-hidden="true" />
      </button>
    </div>
  </div>
</template>

<style scoped>
.choices { display: flex; flex-wrap: wrap; gap: var(--space-2); margin: var(--space-3) 0 var(--space-1); }
.choice-item { display: inline-flex; max-width: 100%; align-items: center; gap: 2px; }
/* A choice is the user's own words: a long one wraps inside its button instead of running out of the reply. */
.choice { max-width: 100%; height: auto; min-height: var(--_h); padding-block: 5px; line-height: var(--leading-snug); white-space: normal; text-align: start; }
.choice-key { min-width: 16px; height: 16px; padding: 0 3px; font-size: var(--text-2xs); }
.choice-text { min-width: 0; overflow-wrap: anywhere; }
.choice-insert { flex: none; opacity: 0; color: var(--muted-foreground); transition: opacity var(--duration-hover) ease; }
.choice-item:is(:hover, :focus-within) .choice-insert, .choice-insert:focus-visible { opacity: 1; }
@media (hover: none) { .choice-insert { opacity: 1; } }
@media (prefers-reduced-motion: reduce) { .choice-insert { transition: none; } }
.choices-code { max-height: 360px; margin: var(--space-3) 0; overflow: auto; padding: var(--space-3); border-radius: var(--radius-lg); background: var(--muted); font: var(--text-sm)/var(--leading-mono) var(--font-mono); white-space: pre-wrap; overflow-wrap: anywhere; }
</style>
