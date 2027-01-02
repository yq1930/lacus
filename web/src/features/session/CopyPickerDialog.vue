<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onDeactivated, ref, useId } from "vue"
import { useI18n } from "vue-i18n"
import { Code2, Copy, FileText, X } from "lucide-vue-next"
import { copyText } from "../../clipboard"
import { useDialogImeGuard } from "../../components/dialog-ime"
import { maskSecrets } from "../../secret-mask"
import { usePreferencesStore } from "../../stores/preferences"
import { useToastStore } from "../../stores/toast"
import { extractCodeBlocks, type ReplyCodeBlock } from "./session-commands"

const { t } = useI18n()
const preferences = usePreferencesStore()
const toast = useToastStore()
const ime = useDialogImeGuard()
const id = useId()
const dialog = ref<HTMLDialogElement>()
const fullText = ref("")
const blocks = ref<ReplyCodeBlock[]>([])
const activeIndex = ref(0)
let unmounted = false
let openSeq = 0

type Choice = { key: string; kind: "full" } | { key: string; kind: "block"; block: ReplyCodeBlock }
const choices = computed<Choice[]>(() => [
  { key: "full", kind: "full" },
  ...blocks.value.map((block): Choice => ({ key: `block:${block.index}`, kind: "block", block })),
])

const fullLines = computed(() => fullText.value === "" ? 0 : fullText.value.replace(/\r\n?/g, "\n").split("\n").length)
function shown(text: string): string {
  return preferences.maskSecrets ? maskSecrets(text) : text
}

async function open(markdown: string, extracted?: ReplyCodeBlock[]): Promise<void> {
  const seq = ++openSeq
  fullText.value = markdown
  blocks.value = extracted ?? extractCodeBlocks(markdown)
  activeIndex.value = 0
  ime.composing.value = false
  if (dialog.value?.isConnected !== true) await nextTick()
  if (unmounted || seq !== openSeq) return
  if (dialog.value?.isConnected === true && !dialog.value.open) dialog.value.showModal()
  await nextTick()
  if (unmounted || seq !== openSeq) return
  dialog.value?.querySelector<HTMLButtonElement>("[data-choice='0']")?.focus()
}

function close(): void {
  ++openSeq
  ime.composing.value = false
  dialog.value?.close()
}

async function pick(choice: Choice): Promise<void> {
  const raw = choice.kind === "full" ? fullText.value : choice.block.code
  const value = shown(raw)
  close()
  try {
    await copyText(value)
    toast.push({
      tone: "success",
      title: choice.kind === "full" ? t("copy.done") : t("copy.blockCopied", { index: choice.block.index }),
    })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

function onKeydown(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229 || ime.composing.value || ime.recentlyComposing()) return
  const count = choices.value.length
  if (count === 0) return
  if (event.key === "ArrowDown" || event.key === "ArrowUp" || event.key === "Home" || event.key === "End") {
    event.preventDefault()
    activeIndex.value = event.key === "Home"
      ? 0
      : event.key === "End"
        ? count - 1
        : (activeIndex.value + (event.key === "ArrowDown" ? 1 : -1) + count) % count
    dialog.value?.querySelector<HTMLButtonElement>(`[data-choice='${activeIndex.value}']`)?.focus()
    return
  }
  if (!event.metaKey && !event.ctrlKey && !event.altKey) {
    if (event.key === "0") {
      event.preventDefault()
      void pick(choices.value[0]!)
      return
    }
    const digit = Number(event.key)
    if (Number.isInteger(digit) && digit >= 1 && digit <= blocks.value.length) {
      event.preventDefault()
      const choice = choices.value[digit]
      if (choice !== undefined) void pick(choice)
    }
  }
}

function onBackdropClick(event: MouseEvent): void {
  const element = dialog.value
  if (element === undefined || event.target !== element) return
  const box = element.getBoundingClientRect()
  if (box.width === 0 && box.height === 0) {
    close()
    return
  }
  if (event.clientX < box.left || event.clientX > box.right || event.clientY < box.top || event.clientY > box.bottom) close()
}

onDeactivated(close)
onBeforeUnmount(() => {
  unmounted = true
  close()
})
defineExpose({ open, close })
</script>

<template>
  <dialog ref="dialog" class="ui-dialog copy-picker-dialog" data-size="md" :aria-labelledby="id" @cancel="ime.cancel($event, close)" @close="ime.composing.value = false" @keydown="onKeydown" @click="onBackdropClick">
    <header class="ui-dialog-header">
      <h2 :id="id" class="ui-dialog-title">{{ t("copyPicker.title") }}</h2>
      <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('common.close')" @click="close"><X aria-hidden="true" /></button>
    </header>
    <div class="copy-picker-list" role="menu" :aria-label="t('copyPicker.title')">
      <button
        v-for="(choice, idx) in choices"
        :key="choice.key"
        type="button"
        role="menuitem"
        class="ui-menu-item copy-picker-item"
        :data-choice="idx"
        :data-highlighted="idx === activeIndex ? '' : undefined"
        @mouseenter="activeIndex = idx"
        @click="pick(choice)"
      >
        <FileText v-if="choice.kind === 'full'" :size="15" aria-hidden="true" />
        <Code2 v-else :size="15" aria-hidden="true" />
        <span class="copy-picker-main">
          <span class="copy-picker-head">
            <strong>{{ choice.kind === "full" ? t("copyPicker.fullReply") : t("copyPicker.codeBlock", { index: choice.block.index }) }}</strong>
            <span v-if="choice.kind === 'block' && choice.block.language" class="ui-badge" data-size="sm" data-mono>{{ choice.block.language }}</span>
            <span class="ui-badge" data-size="sm" data-mono>{{ t("copyPicker.lines", { count: choice.kind === "full" ? fullLines : choice.block.lines }, choice.kind === "full" ? fullLines : choice.block.lines) }}</span>
          </span>
          <code v-if="choice.kind === 'block' && choice.block.preview" class="copy-picker-preview">{{ shown(choice.block.preview) }}</code>
        </span>
        <kbd v-if="idx <= 9" class="ui-kbd copy-picker-key">{{ idx }}</kbd>
        <Copy v-else :size="13" aria-hidden="true" />
      </button>
    </div>
  </dialog>
</template>

<style scoped>
.copy-picker-list { display: grid; gap: 4px; max-height: min(56dvh, 420px); overflow-y: auto; margin-top: var(--space-3); }
.copy-picker-item { display: flex; min-width: 0; height: auto; align-items: flex-start; gap: var(--space-2); padding: var(--space-2) var(--space-3); text-align: left; }
.copy-picker-item > svg { flex: none; margin-top: 2px; color: var(--muted-foreground); }
.copy-picker-main { display: grid; min-width: 0; flex: 1; gap: 3px; }
.copy-picker-head { display: flex; min-width: 0; flex-wrap: wrap; align-items: center; gap: var(--space-1); }
.copy-picker-head > strong { font-size: var(--text-sm); font-weight: var(--weight-medium); }
.copy-picker-preview { min-width: 0; overflow: hidden; color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-xs); text-overflow: ellipsis; white-space: nowrap; }
.copy-picker-key { flex: none; margin-top: 1px; }
</style>
