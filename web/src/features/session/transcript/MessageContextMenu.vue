<script setup lang="ts">
import { computed, ref } from "vue"
import { useI18n } from "vue-i18n"
import { Copy, Download, GitBranch, Image as ImageIcon, Link, Pencil, Quote, TextCursorInput, TextQuote, Undo2 } from "lucide-vue-next"
import RowActionMenu from "../../../components/RowActionMenu.vue"
import { copyText } from "../../../clipboard"
import { replyWords } from "../../../reply-words"
import { useSecretMask } from "../../../secret-mask"
import { useImageActions } from "../../../image-actions"
import type { TimelineRow } from "../../../projection"
import { useToastStore } from "../../../stores/toast"

type MessageRow = Extract<TimelineRow, { kind: "user" | "assistant" }>

/**
 * What a right click on a message offers, as Claude Code's: the selected text,
 * the whole message as it was written, and the link or picture under the pointer.
 * `editable`: a user message can be edited in place now (TimelineUserMessage `startEdit`).
 */
defineProps<{ quotable: boolean; branchable: boolean; rewindable: boolean; editable: boolean }>()
const emit = defineEmits<{ quote: [text: string]; branch: [text: string, cut: number]; rewind: [message: Extract<TimelineRow, { kind: "user" }>]; edit: [message: Extract<TimelineRow, { kind: "user" }>] }>()
const { t } = useI18n()
const toast = useToastStore()
const shown = useSecretMask()
const menu = ref<InstanceType<typeof RowActionMenu>>()
const images = useImageActions()
const target = ref<{ row: MessageRow; selection: string; link?: string; image?: string }>()
/** The whole message as it is copied or quoted: a reply without its quick replies (§4.16). */
const written = computed(() => {
  if (target.value === undefined) return ""
  const raw = target.value.row.kind === "user" ? target.value.row.text : replyWords(target.value.row.text, t)
  return shown.value(raw)
})

function open(event: MouseEvent, row: MessageRow): void {
  const message = event.currentTarget as Element
  const selection = window.getSelection()
  const selected = selection !== null && !selection.isCollapsed && message.contains(selection.anchorNode) && message.contains(selection.focusNode) ? selection.toString().trim() : ""
  const link = event.target instanceof Element ? event.target.closest("a[href]")?.getAttribute("href") ?? undefined : undefined
  const picture = event.target instanceof Element ? event.target.closest("img") : null
  const image = picture === null ? undefined : picture.currentSrc || picture.src || undefined
  target.value = { row, selection: selected, link, image }
  void menu.value?.open(event)
}

async function copy(text: string): Promise<void> {
  try {
    await copyText(text)
    toast.push({ tone: "success", title: t("timeline.copied") })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

defineExpose({ open })
</script>

<template>
  <RowActionMenu ref="menu" :label="t('message.actions')">
    <template #trigger />
    <template v-if="target">
      <template v-if="target.image">
        <button v-if="images.canCopy" type="button" class="ui-menu-item" @click="images.copy(target.image)"><ImageIcon aria-hidden="true" />{{ t("image.copy") }}</button>
        <button type="button" class="ui-menu-item" @click="images.save(target.image, 'image')"><Download aria-hidden="true" />{{ t("image.save") }}</button>
        <hr class="ui-menu-separator">
      </template>
      <template v-if="target.selection">
        <button type="button" class="ui-menu-item" @click="copy(target.selection)"><TextCursorInput aria-hidden="true" />{{ t("message.copySelection") }}</button>
        <button v-if="quotable" type="button" class="ui-menu-item" @click="emit('quote', target.selection)"><TextQuote aria-hidden="true" />{{ t("message.quoteSelection") }}</button>
        <hr class="ui-menu-separator">
      </template>
      <button type="button" class="ui-menu-item" @click="copy(written)"><Copy aria-hidden="true" />{{ t(target.row.kind === "user" ? "message.copy" : "message.copyMarkdown") }}</button>
      <button v-if="quotable" type="button" class="ui-menu-item" @click="emit('quote', written)"><Quote aria-hidden="true" />{{ t("message.quote") }}</button>
      <button v-if="branchable && target.row.kind === 'user'" type="button" class="ui-menu-item" @click="emit('branch', target.row.text, target.row.cut)"><GitBranch aria-hidden="true" />{{ t("message.branch") }}</button>
      <button v-if="editable && target.row.kind === 'user' && target.row.midTurn !== true" type="button" class="ui-menu-item" @click="emit('edit', target.row)"><Pencil aria-hidden="true" />{{ t("message.edit") }}</button>
      <button v-if="rewindable && target.row.kind === 'user' && target.row.midTurn !== true" type="button" class="ui-menu-item" @click="emit('rewind', target.row)"><Undo2 aria-hidden="true" />{{ t("message.rewind") }}</button>
      <template v-if="target.link">
        <hr class="ui-menu-separator">
        <button type="button" class="ui-menu-item" @click="copy(shown(target.link))"><Link aria-hidden="true" />{{ t("message.copyLink") }}</button>
      </template>
    </template>
  </RowActionMenu>
</template>
