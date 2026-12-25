<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from "vue"
import { useI18n } from "vue-i18n"
import UiSelect, { type UiSelectOption } from "../../components/UiSelect.vue"
import { useSettingsText } from "../../i18n/settings-general"
import { readModalitySnapshot, type ModalityOperation, type ModalitySnapshot } from "../../rpc/general-settings"
import type { ModelId } from "../../rpc/protocol"
import { RpcError } from "../../rpc/client"
import { useConnectionStore } from "../../stores/connection"
import { useModelsStore } from "../../stores/models"
import GeneralSettingsStatus from "./GeneralSettingsStatus.vue"
import { messageFrom, reloadSettingsOnReconnect } from "./context"
import { localizeBackendText } from "../session/backend-text"

const s = useSettingsText()
const { t } = useI18n()
const connection = useConnectionStore()
const models = useModelsStore()
const snapshot = ref<ModalitySnapshot>()
const drafts = ref<Record<string, string>>({})
const loading = ref(false)
const writing = ref(false)
const busy = computed(() => loading.value || writing.value)
const error = ref("")
let loadSeq = 0
let mounted = true
const rows = computed(() => snapshot.value?.categories.find((category) => category.category === "image")?.operations ?? [])
function keyOf(model: ModelId): string { return JSON.stringify([model.providerId, model.modelId]) }
function baseline(row: ModalityOperation): string {
  const latest = rows.value.find((item) => item.key === row.key)
  return latest?.default ? keyOf(latest.default) : ""
}
function label(model: ModelId & { name?: string; providerName?: string }): string {
  const provider = models.providers?.find((item) => item.providerId === model.providerId)
  const providerLabel = provider?.name ?? model.providerName ?? model.providerId
  const modelLabel = provider?.models.find((item) => item.id === model.modelId)?.name ?? model.name ?? model.modelId
  return `${providerLabel} / ${modelLabel}`
}
function title(operation: string): string {
  switch (operation) {
    case "generate": return s('Image generation', '图像生成')
    case "edit": return s('Image editing', '图像编辑')
    case "enhance": return s('Image enhancement', '图像增强')
    case "understand": return s('Image understanding', '图像理解')
    default: return operation
  }
}
function description(operation: string): string {
  switch (operation) {
    case "generate": return s('Used by the image_generate tool to create images from text prompts and save them to the workspace.', '供会话中的图像生成工具使用，根据文字描述生成图片并保存到工作区。')
    case "edit": return s('Used by the image_edit tool to modify existing images with instructions and optional masks.', '供会话中的图像编辑工具使用，按指令和可选蒙版对现有图片进行修改。')
    case "enhance": return s('Used by the image_enhance tool for upscaling, restoration, denoising, sharpening, background removal, and colorization.', '供会话中的图像增强工具使用，支持高清放大、修复、降噪、锐化、去背与上色。')
    case "understand": return s('Used by the image_understand tool and automatically bridges image inputs when the active chat model does not support vision.', '供会话中的图像理解工具使用；当当前对话模型不支持视觉时，也会自动调用此模型解析图片内容。')
    default: return ''
  }
}
function reasons(operation: ModalityOperation): string {
  return operation.reasons.map((reason) => localizeBackendText(t, reason.detail)).join("; ")
}
function effective(operation: ModalityOperation): string {
  if (!operation.effective) {
    return operation.default
      ? s('None. The configured default is unavailable and is never replaced by another model.', '无。已配置的默认值不可用，且不会被其他模型替代。')
      : s('None. No model serves this operation now.', '无。当前没有模型服务此操作。')
  }
  const name = label(operation.effective)
  return operation.effective.source === "automatic" ? `${name} (${s('automatic', '自动')})` : `${name} (${s('configured', '已配置')})`
}
function modelFrom(draft: string): ModelId | null {
  if (draft === "") return null
  try {
    const parsed: unknown = JSON.parse(draft)
    if (!Array.isArray(parsed) || typeof parsed[0] !== "string" || typeof parsed[1] !== "string") return null
    return { providerId: parsed[0], modelId: parsed[1] }
  } catch {
    return null
  }
}
function optionsFor(row: ModalityOperation): UiSelectOption[] {
  return [
    { value: "", label: s("Automatic", "自动") },
    ...row.options.map((option) => ({
      value: keyOf(option),
      label: `${label(option)}${option.available ? "" : ` (${s("unavailable", "不可用")})`}`,
      disabled: !option.available,
    })),
  ]
}
function fill(next: ModalitySnapshot): void {
  const operations = next.categories.find((category) => category.category === "image")?.operations ?? []
  drafts.value = Object.fromEntries(operations.filter((operation) => operation.key !== undefined).map((operation) => [operation.key!, operation.default ? keyOf(operation.default) : ""]))
}
async function load(): Promise<void> {
  if (!mounted || busy.value) return
  const seq = ++loadSeq
  loading.value = true
  error.value = ""
  try {
    if (!connection.supports("modality.capabilities")) throw new Error(s('Modality settings are not available on this server.', '此服务器不支持多模态设置。'))
    const [next] = await Promise.all([connection.client.call("modality.capabilities", {}, readModalitySnapshot), models.load()])
    if (!mounted || seq !== loadSeq) return
    if (!next.categories.some((category) => category.category === "image")) throw new Error(s('The server reports no image category for Modality.', '服务器未返回多模态的图像类别。'))
    snapshot.value = next
    fill(next)
    if (models.error) error.value = models.error
  } catch (cause) { if (mounted && seq === loadSeq) error.value = messageFrom(cause) }
  finally { if (mounted && seq === loadSeq) loading.value = false }
}
/** Writes an operation's default when it is chosen; a failure shows why and puts the choice back, and a change made elsewhere reloads the page. */
async function choose(row: ModalityOperation, value: string): Promise<void> {
  if (!mounted || row.key === undefined || !snapshot.value || busy.value) return
  drafts.value[row.key] = value
  if (value === baseline(row)) return
  writing.value = true
  error.value = ""
  let conflict = false
  try {
    const next = await connection.client.call("modality.configure", { expectedRevision: snapshot.value.revision, category: "image", operation: row.operation, model: modelFrom(value) }, readModalitySnapshot)
    if (!mounted) return
    snapshot.value = next
  } catch (cause) {
    if (!mounted) return
    conflict = cause instanceof RpcError && cause.appError === "modality_conflict"
    error.value = conflict ? s('Modality defaults changed elsewhere and were reloaded. Choose again.', '多模态默认设置在别处改过，已重新载入，请再选一次。') : messageFrom(cause)
  } finally {
    if (mounted) {
      writing.value = false
      if (snapshot.value) fill(snapshot.value)
    }
  }
  if (!conflict || !mounted) return
  const message = error.value
  await load()
  if (mounted && !error.value) error.value = message
}
reloadSettingsOnReconnect(connection, load)
onMounted(load)
onBeforeUnmount(() => { mounted = false })
</script>

<template>
  <article class="settings-page">
    <header>
      <h2 data-route-heading tabindex="-1">{{ s('Modality', '多模态') }}</h2>
      <p>{{ s('Set a default model for each image operation. Choose Automatic to let Lacus select a model. Changes apply immediately.', '为每种图像操作选择默认模型。选择「自动」后由 Lacus 选用模型。更改立即生效。') }}</p>
    </header>
    <GeneralSettingsStatus :busy="loading" :error="error" @reload="load" />
    <div v-if="snapshot && rows.length" class="settings-panel">
      <section v-for="row in rows" :key="row.operation" class="settings-control-line" :aria-labelledby="`modality-${row.operation}`">
        <div class="settings-control-label">
          <h3 :id="`modality-${row.operation}`">{{ title(row.operation) }}</h3>
          <p :id="`modality-${row.operation}-effective`">{{ s('Currently effective', '当前生效') }}: {{ effective(row) }}</p>
          <p v-if="row.reasons.length" class="ui-field-hint" data-tone="warning">{{ reasons(row) }}</p>
          <p v-if="row.default && !row.default.available" class="ui-field-hint" data-tone="danger">{{ row.default.reason && localizeBackendText(t, row.default.reason.detail) }}</p>
          <p v-if="description(row.operation)" class="ui-field-hint">{{ description(row.operation) }}</p>
        </div>
        <UiSelect :model-value="drafts[row.key!] ?? ''" :options="optionsFor(row)" size="md" :aria-labelledby="`modality-${row.operation}`" :aria-describedby="`modality-${row.operation}-effective`" :disabled="busy || !connection.supports('modality.configure')" @change="choose(row, $event)" />
      </section>
    </div>
  </article>
</template>
