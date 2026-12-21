<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onDeactivated, ref, useId } from "vue"
import { RotateCcw, X } from "lucide-vue-next"
import { acceleratorCaps, recordAccelerator } from "../../app/accelerator"
import { recordingShortcut } from "../../app/quick-entry"
import { useSettingsText } from "../../i18n/settings-general"

/**
 * A global shortcut as key caps, recorded by pressing it: click the caps,
 * press the keys, and the field keeps them; Escape leaves it as it was and
 * Delete clears it. While it records, the shortcut in use is off, so its own
 * keys reach the field.
 */
const props = defineProps<{ value: string; fallback: string; failed: boolean; labelledby: string; describedby?: string }>()
const emit = defineEmits<{ change: [value: string] }>()
const s = useSettingsText()
const button = ref<HTMLButtonElement>()
const recording = ref(false)
const hint = ref<"modifiers" | "key">()
const caps = computed(() => acceleratorCaps(props.value))
/** What the field says to a screen reader after the setting's name: the keys by name, not their symbols. */
const valueId = `${useId()}-value`
const SPOKEN: Readonly<Record<string, string>> = { "⌃": "Control", "⌥": "Option", "⇧": "Shift", "⌘": "Command" }
const spoken = computed(() => recording.value
  ? s("Press the keys…", "按下新的快捷键…")
  : caps.value.length > 0 ? caps.value.map((cap) => SPOKEN[cap] ?? cap).join(" ") : s("Off", "未设置"))

function start(): void {
  if (recording.value) return
  recording.value = true
  recordingShortcut.value = true
  hint.value = undefined
  attachBlur()
  void nextTick(() => button.value?.focus())
}

function stop(): void {
  detachBlur()
  recording.value = false
  recordingShortcut.value = false
}

function attachBlur(): void {
  if (typeof window !== "undefined") window.addEventListener?.("blur", stop)
}

function detachBlur(): void {
  if (typeof window !== "undefined") window.removeEventListener?.("blur", stop)
}

function choose(value: string): void {
  stop()
  if (value !== props.value) emit("change", value)
}

function onKeydown(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229) return
  if (!recording.value) return
  event.preventDefault()
  event.stopPropagation()
  if (event.key === "Escape") return stop()
  if (event.key === "Backspace" || event.key === "Delete") return choose("")
  const recorded = recordAccelerator(event)
  if (recorded === undefined) return
  if ("rejected" in recorded) hint.value = recorded.rejected
  else choose(recorded.accelerator)
}

onDeactivated(() => { if (recording.value) stop() })
onBeforeUnmount(() => { if (recording.value) stop() })
</script>

<template>
  <div class="shortcut-field">
    <div class="shortcut-field-controls">
      <button
        ref="button"
        type="button"
        class="ui-button shortcut-field-keys"
        data-variant="secondary"
        data-size="md"
        :data-recording="recording || undefined"
        :aria-labelledby="`${labelledby} ${valueId}`"
        :aria-describedby="describedby"
        @click="start"
        @keydown="onKeydown"
        @blur="recording && stop()"
      >
        <span :id="valueId" class="sr-only">{{ spoken }}</span>
        <span v-if="recording" class="shortcut-field-prompt" aria-hidden="true">{{ s('Press the keys…', '按下新的快捷键…') }}</span>
        <span v-else-if="caps.length" class="shortcut-field-caps" aria-hidden="true"><kbd v-for="cap in caps" :key="cap" class="ui-kbd">{{ cap }}</kbd></span>
        <span v-else class="shortcut-field-prompt" aria-hidden="true">{{ s('Off', '未设置') }}</span>
      </button>
      <button v-if="!recording && value !== ''" type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="s('Turn off the shortcut', '关闭快捷键')" v-tooltip="s('Turn off', '关闭')" @click="choose('')">
        <X aria-hidden="true" />
      </button>
      <button v-if="!recording && value !== fallback" type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="s('Restore the default shortcut', '恢复默认快捷键')" v-tooltip="s('Restore the default', '恢复默认')" @click="choose(fallback)">
        <RotateCcw aria-hidden="true" />
      </button>
    </div>
    <p v-if="recording" class="shortcut-field-note" role="status">
      {{ hint === "key"
        ? s('That key cannot end a shortcut. Use a letter, a digit, a function key, Space or an arrow.', '这个键不能作为快捷键的最后一个键，请用字母、数字、F 键、空格或方向键。')
        : hint === "modifiers"
          ? s('Hold two of ⌃ ⌥ ⌘ (⇧ may join them), then press a key.', '请同时按住 ⌃ ⌥ ⌘ 中的两个（可再加 ⇧），再按一个键。')
          : s('Esc keeps the current shortcut, Delete turns it off.', '按 Esc 保留原快捷键，按 Delete 关闭。') }}
    </p>
    <p v-else-if="failed && value !== ''" class="shortcut-field-note" data-tone="danger" role="alert">
      {{ s('macOS did not take this shortcut. Choose another.', '系统没有接受这个快捷键，请换一个。') }}
    </p>
  </div>
</template>

<style scoped>
.shortcut-field { display: grid; justify-items: end; gap: var(--space-1); }
.shortcut-field-controls { display: flex; align-items: center; gap: var(--space-1); }
.shortcut-field-keys { min-width: 132px; justify-content: center; }
.shortcut-field-keys[data-recording] { border-color: var(--primary); box-shadow: 0 0 0 3px var(--primary-soft); }
.shortcut-field-caps { display: inline-flex; gap: 3px; }
.shortcut-field-prompt { color: var(--muted-foreground); }
.shortcut-field-note { max-width: 300px; margin: 0; color: var(--muted-foreground); font-size: var(--text-sm); text-align: right; }
.shortcut-field-note[data-tone="danger"] { color: var(--danger); }
</style>
