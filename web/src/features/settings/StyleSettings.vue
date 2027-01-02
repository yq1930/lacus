<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue"
import { Plus, X } from "lucide-vue-next"
import ConfirmDialog from "../../components/ConfirmDialog.vue"
import { useDialogImeGuard } from "../../components/dialog-ime"
import { useSettingsText } from "../../i18n/settings-general"
import { OWN_STYLE_PREFIX, ownOutputStylesDocument, readOutputStyleSettings, readOwnOutputStylesSettings, type OutputStyleSettings, type OwnOutputStyle, type OwnOutputStylesSettings } from "../../rpc/general-settings"
import { useConnectionStore } from "../../stores/connection"
import GeneralSettingsStatus from "./GeneralSettingsStatus.vue"
import { bindSettingsDirty, messageFrom, reloadSettingsOnReconnect } from "./context"
import { builtInStyles, styleFile } from "./output-styles"

/** A style being written; `use` chooses it once it is saved. */
type Draft = { name: string; description: string; instructions: string; use: boolean }

const NAME_MAX = 40
const DESCRIPTION_MAX = 300

const s = useSettingsText()
const ime = useDialogImeGuard()
const connection = useConnectionStore()
const confirm = ref<InstanceType<typeof ConfirmDialog>>()
const editor = ref<HTMLDialogElement>()
const choice = ref<OutputStyleSettings>()
const own = ref<OwnOutputStylesSettings>()
const busy = ref(false)
const error = ref("")
/** The radio the user picked, which follows the stored choice and goes back to it when a write fails. */
const selected = ref("")
const draft = ref<Draft>()
/** The name of the style the draft edits; "" while it makes a new one. */
const editing = ref("")
const original = ref("")
const dialogError = ref("")
/** What a pasted Claude Code style file filled in. */
const filled = ref("")
let mounted = true
const dirty = computed(() => draft.value !== undefined && JSON.stringify(draft.value) !== original.value)
bindSettingsDirty(dirty)
const writable = computed(() => connection.supports("settings.edit"))
const builtIn = computed(() => builtInStyles(s))
const chosen = computed(() => choice.value?.style ?? "")
watch(chosen, (style) => { selected.value = style }, { immediate: true })
/** The style the choice names when it is gone, as after an edit of the file by hand: replies then follow the default. */
const missing = computed(() => {
  if (!own.value || !chosen.value.startsWith(OWN_STYLE_PREFIX)) return undefined
  const name = chosen.value.slice(OWN_STYLE_PREFIX.length)
  return own.value.styles.some((style) => style.name === name) ? undefined : name
})
/** Whether the style being edited is the one in use, so saving keeps it chosen. */
const editingChosen = computed(() => editing.value !== "" && chosen.value === ownValue(editing.value))

/** The choice's value for one of the user's own styles. */
function ownValue(name: string): string {
  return `${OWN_STYLE_PREFIX}${name}`
}
/** What a style without a description shows: the start of its instructions. */
function summary(style: OwnOutputStyle): string {
  return style.description || style.instructions.split("\n").find((line) => line.trim() !== "")?.trim() || ""
}

async function load(): Promise<void> {
  if (!mounted || busy.value) return
  busy.value = true
  error.value = ""
  try {
    if (!connection.supports("settings.view")) throw new Error(s("This server has no output styles.", "此服务器不支持回复风格。"))
    const [nextChoice, nextOwn] = await Promise.all([
      connection.client.call("settings.view", { source: "output-style", scope: "user" }, readOutputStyleSettings),
      connection.client.call("settings.view", { source: "output-styles", scope: "user" }, readOwnOutputStylesSettings),
    ])
    if (!mounted) return
    choice.value = nextChoice
    own.value = nextOwn
    selected.value = nextChoice.style
  } catch (cause) { if (mounted) error.value = messageFrom(cause) }
  finally { if (mounted) busy.value = false }
}

/** Stores the choice, "" being the default style. */
async function writeChoice(style: string): Promise<void> {
  const current = choice.value
  if (!current || current.style === style) return
  const next = await connection.client.call("settings.edit", { source: "output-style", scope: "user", expectedRevision: current.revision, document: style ? { style } : {}, clear: [] }, readOutputStyleSettings)
  if (mounted) choice.value = next
}

/** Stores the styles as given; the server checks them against the source's schema. */
async function writeStyles(styles: OwnOutputStyle[]): Promise<void> {
  const current = own.value
  if (!current) return
  const next = await connection.client.call("settings.edit", { source: "output-styles", scope: "user", expectedRevision: current.revision, document: ownOutputStylesDocument(styles), clear: [] }, readOwnOutputStylesSettings)
  if (mounted) own.value = next
}

/** Reads both sources again after a write failed, so the next write starts from what is stored, then says why it failed unless the read failed too. */
async function reloadAfter(message: string): Promise<void> {
  await load()
  if (mounted && !error.value) error.value = message
}

async function choose(): Promise<void> {
  if (!mounted || busy.value) return
  busy.value = true
  error.value = ""
  let message = ""
  try { await writeChoice(selected.value) }
  catch (cause) {
    if (!mounted) return
    message = messageFrom(cause)
    selected.value = chosen.value
  } finally { if (mounted) busy.value = false }
  if (message && mounted) await reloadAfter(message)
}

function open(style?: OwnOutputStyle): void {
  draft.value = { name: style?.name ?? "", description: style?.description ?? "", instructions: style?.instructions ?? "", use: style === undefined }
  editing.value = style?.name ?? ""
  original.value = JSON.stringify(draft.value)
  ime.composing.value = false
  dialogError.value = ""
  filled.value = ""
  if (editor.value && !editor.value.open) editor.value.showModal()
}

function finishEditing(): void {
  editor.value?.close()
  onDialogClose()
}

function onDialogClose(): void {
  draft.value = undefined
  editing.value = ""
  original.value = ""
  dialogError.value = ""
  filled.value = ""
}

async function closeEditor(): Promise<void> {
  if (!mounted || busy.value) return
  if (dirty.value && await confirm.value?.open(s("Discard unsaved changes?", "放弃未保存的更改？"), { confirmLabel: s("Discard", "放弃") }) !== true) return
  if (!mounted || busy.value) return
  finishEditing()
}

/** Text pasted from a Claude Code style file fills in the name and description where they are empty, and its body becomes the instructions. */
function readStyleFile(): void {
  const current = draft.value
  const file = current ? styleFile(current.instructions) : undefined
  if (!current || !file) return
  current.instructions = file.instructions
  const name = !current.name.trim() && file.name ? file.name.slice(0, NAME_MAX) : undefined
  const description = !current.description.trim() && file.description ? file.description.slice(0, DESCRIPTION_MAX) : undefined
  if (name) current.name = name
  if (description) current.description = description
  filled.value = name || description
    ? s("Read the Claude Code style file: its name and description are filled in above, and the rest is the instructions.", "已读取 Claude Code 风格文件：名称和说明填在上面，其余作为指令。")
    : s("Read the Claude Code style file: its header is left out of the instructions.", "已读取 Claude Code 风格文件：开头的信息没有放进指令。")
}

async function save(): Promise<void> {
  const current = draft.value
  if (!current || !own.value || !choice.value || busy.value) return
  dialogError.value = ""
  const name = current.name.trim()
  if (name === "") {
    dialogError.value = s("Enter a name.", "请填写名称。")
    return
  }
  const instructions = current.instructions.trim()
  if (instructions === "") {
    dialogError.value = s("Write the style's instructions.", "请填写指令。")
    return
  }
  if (name !== editing.value && own.value.styles.some((style) => style.name === name)) {
    dialogError.value = s(`A style named “${name}” already exists.`, `已经有名为“${name}”的风格。`)
    return
  }
  const style: OwnOutputStyle = { name, description: current.description.trim(), instructions }
  const others = own.value.styles.filter((existing) => existing.name !== editing.value)
  const useIt = current.use || editingChosen.value
  busy.value = true
  let failed = false
  try {
    await writeStyles([...others, style])
    if (!mounted) return
    // The style is stored under its new name, so a retry after a failed choice edits it and still chooses it.
    editing.value = name
    current.use = useIt
    if (useIt) await writeChoice(ownValue(name))
    if (!mounted) return
    finishEditing()
  } catch (cause) {
    if (!mounted) return
    dialogError.value = messageFrom(cause)
    failed = true
  } finally { if (mounted) busy.value = false }
  if (failed && mounted) await load()
}

async function remove(name: string): Promise<void> {
  if (!mounted || busy.value) return
  const inUse = chosen.value === ownValue(name)
  if (await confirm.value?.open(s(`Delete the style “${name}”?`, `删除风格“${name}”？`), { confirmLabel: s("Delete", "删除"), detail: inUse ? s("It is in use, so replies go back to the default style.", "它正在使用，删除后回复改回默认风格。") : undefined }) !== true) return
  if (!mounted || !own.value || busy.value) return
  const inDialog = editing.value === name
  busy.value = true
  if (inDialog) dialogError.value = ""
  else error.value = ""
  let message = ""
  try {
    await writeStyles(own.value.styles.filter((style) => style.name !== name))
    if (!mounted) return
    if (inUse) await writeChoice("")
    if (!mounted) return
    if (inDialog) finishEditing()
  } catch (cause) { message = messageFrom(cause) }
  finally { if (mounted) busy.value = false }
  if (!message || !mounted) return
  if (inDialog) {
    dialogError.value = message
    await load()
  } else if (mounted) await reloadAfter(message)
}

reloadSettingsOnReconnect(connection, load, dirty)
onMounted(() => void load())
onBeforeUnmount(() => {
  mounted = false
  editor.value?.close()
})
</script>

<template>
  <article class="settings-page">
    <ConfirmDialog ref="confirm" />
    <header>
      <h2 data-route-heading tabindex="-1">{{ s('Output styles', '回复风格') }}</h2>
      <p>{{ s('How the agent writes to you while it works. Besides the built-in styles you can write your own, such as conclusions first, fewer lists, or always naming the files it changed. A change applies to sessions started afterwards.', '决定 Agent 干活时怎么跟你说话。除了内置的三种，也可以自己写，比如先给结论、少用列表、每次都列出改了哪些文件。改动对之后新开的会话生效。') }}</p>
    </header>
    <GeneralSettingsStatus :busy="busy" :error="error" @reload="load" />
    <template v-if="choice && own">
      <p v-if="missing" class="ui-banner style-missing" data-tone="warning" role="status">{{ s(`The style in use, “${missing}”, is gone, so replies follow the default style. Choose another one.`, `正在用的风格“${missing}”已经不在了，回复会按默认风格写。请另选一种。`) }}</p>
      <h3 class="settings-section-title">{{ s('Built in', '内置') }}</h3>
      <div class="settings-panel">
        <div v-for="option in builtIn" :key="option.value" class="settings-item">
          <label class="style-choice">
            <input v-model="selected" class="ui-radio" type="radio" name="output-style" :value="option.value" :disabled="busy || !writable" @change="choose">
            <span class="settings-item-main">
              <span class="settings-item-title">{{ option.name }}</span>
              <span class="settings-item-desc">{{ option.note }}</span>
            </span>
          </label>
        </div>
      </div>
      <div class="settings-list-toolbar">
        <h3>{{ s('Your styles', '你的风格') }}</h3>
        <button class="ui-button" type="button" data-size="md" data-variant="primary" :disabled="busy || !writable" @click="open()"><Plus aria-hidden="true" />{{ s('New style', '新建风格') }}</button>
      </div>
      <div class="settings-panel">
        <p v-if="own.styles.length === 0" class="settings-empty" role="status">{{ s('No styles of your own yet. Write one for the way you like to be answered, or paste one from Claude Code.', '还没有自己的风格。可以按你喜欢的回复方式写一种，也可以把 Claude Code 的风格粘贴过来。') }}</p>
        <div v-for="style in own.styles" :key="style.name" class="settings-item">
          <label class="style-choice">
            <input v-model="selected" class="ui-radio" type="radio" name="output-style" :value="ownValue(style.name)" :disabled="busy || !writable" @change="choose">
            <span class="settings-item-main">
              <span class="settings-item-title">{{ style.name }}</span>
              <span class="settings-item-desc">{{ summary(style) }}</span>
            </span>
          </label>
          <div class="settings-item-actions">
            <button type="button" class="ui-button" data-size="md" data-variant="ghost" :disabled="busy" @click="open(style)">{{ s('Edit', '编辑') }}</button>
            <button type="button" class="ui-button" data-size="md" data-variant="ghost" :disabled="busy || !writable" @click="remove(style.name)">{{ s('Delete', '删除') }}</button>
          </div>
        </div>
      </div>
    </template>

    <dialog ref="editor" class="ui-dialog" data-size="lg" aria-labelledby="style-editor-title" @cancel="ime.cancel($event, closeEditor)" @close="onDialogClose" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" @focusout="ime.composing.value = false">
      <template v-if="draft">
        <header class="ui-dialog-header">
          <div>
            <h2 id="style-editor-title" class="ui-dialog-title">{{ editing ? editing : s('New style', '新建风格') }}</h2>
            <p class="ui-dialog-description">{{ s('Sessions started after you save write in it while it is chosen.', '保存后，选着它时之后新开的会话就按它写回复。') }}</p>
          </div>
          <button class="ui-icon-button ui-dialog-close" type="button" data-variant="close" data-size="sm" :aria-label="s('Close', '关闭')" :disabled="busy" @click="closeEditor"><X aria-hidden="true" /></button>
        </header>
        <form class="settings-form style-form" @keydown="ime.onFormKeydown" @submit.prevent="save">
          <fieldset class="settings-fieldset" :disabled="busy">
            <label>
              <span>{{ s('Name', '名称') }}</span>
              <input v-model="draft.name" class="ui-field" data-size="md" :maxlength="NAME_MAX" required pattern=".*\S.*" autocomplete="off" :placeholder="s('Conclusions first', '先结论后细节')">
            </label>
            <label>
              <span>{{ s('Description', '说明') }}</span>
              <input v-model="draft.description" class="ui-field" data-size="md" :maxlength="DESCRIPTION_MAX" autocomplete="off" aria-describedby="style-description-hint" :placeholder="s('Answers first, then the reasons, in a few points.', '先给结论，再分几点列出依据。')">
              <small id="style-description-hint" class="ui-field-hint">{{ s('Optional. Shown under its name when you choose a style.', '可不填。选风格时显示在名称下面。') }}</small>
            </label>
            <label>
              <span>{{ s('Instructions', '指令') }}</span>
              <textarea v-model="draft.instructions" class="ui-field style-instructions" rows="12" maxlength="32000" required spellcheck="false" aria-describedby="style-instructions-hint" :placeholder="s('Start every reply with the conclusion in a sentence or two, then give the key reasons as a short list. Keep code explanations brief unless I ask for more.', '每次回复先用一两句话给出结论，再用简短的列表列出关键依据。除非我追问，代码解释点到为止。')" @input="readStyleFile" />
              <small id="style-instructions-hint" class="ui-field-hint">{{ s('The agent follows these when it writes to you: ask for any tone, structure, length or format. Moving from Claude Code? Paste a whole style file from ~/.claude/output-styles and its name and description fill in.', 'Agent 给你写回复时照这段话做，语气、结构、长短和格式都可以要求。从 Claude Code 迁移时，把 ~/.claude/output-styles 里的风格文件整个粘贴进来，名称和说明会自动填好。') }}</small>
              <small v-if="filled" class="ui-field-hint" role="status">{{ filled }}</small>
            </label>
            <label v-if="!editingChosen" class="ui-choice">
              <input v-model="draft.use" class="ui-check" type="checkbox">{{ s('Use this style once saved', '保存后使用这种风格') }}
            </label>
          </fieldset>
          <p v-if="dialogError" class="ui-banner" data-tone="danger" role="alert">{{ dialogError }}</p>
          <footer class="ui-dialog-footer">
            <button v-if="editing" type="button" class="ui-button style-delete" data-variant="danger" :disabled="busy || !writable" @click="remove(editing)">{{ s('Delete', '删除') }}</button>
            <button type="button" class="ui-button" data-variant="secondary" :disabled="busy" @click="closeEditor">{{ s('Cancel', '取消') }}</button>
            <button type="submit" class="ui-button" data-variant="primary" :disabled="busy || !dirty || !writable">{{ s('Save', '保存') }}</button>
          </footer>
        </form>
      </template>
    </dialog>
  </article>
</template>

<style scoped>
.style-choice { display: flex; min-width: 0; flex: 1; align-items: flex-start; gap: var(--space-3); cursor: pointer; }
.style-choice:has(:disabled) { cursor: default; }
.style-choice .ui-radio { flex: none; margin-top: 3px; }
.style-missing { margin-bottom: var(--space-4); }
.style-instructions { min-height: 220px; font-family: var(--font-mono); font-size: var(--text-sm); resize: vertical; }
.style-delete { margin-right: auto; }
.style-form { margin-top: var(--space-4); }
</style>
