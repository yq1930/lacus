<script setup lang="ts">
import { computed } from "vue"
import { useI18n } from "vue-i18n"
import { Check, ChevronsUpDown, Star } from "lucide-vue-next"
import { usePanesStore } from "../../../stores/panes"
import { TRANSCRIPT_VIEWS, usePreferencesStore } from "../../../stores/preferences"
import { useUiStore } from "../../../stores/ui"
import { shortcutText } from "../../../app/shortcuts"

/** The Session's transcript views as items of the session header's menu, as Claude Code's Transcript view menu. */
const props = defineProps<{ sessionId: string }>()
const { t } = useI18n()
const preferences = usePreferencesStore()
const panes = usePanesStore()
const ui = useUiStore()
const current = computed(() => panes.transcriptOf(props.sessionId))
const cycleKey = shortcutText("cycleTranscriptMode")
const toggleAllWorkKey = shortcutText("toggleAllWork")
</script>

<template>
  <p class="ui-menu-label transcript-label">{{ t("transcript.title") }}<kbd class="ui-menu-meta">{{ cycleKey }}</kbd></p>
  <button v-for="mode in TRANSCRIPT_VIEWS" :key="mode" type="button" role="menuitemradio" class="ui-menu-item" :aria-checked="current === mode" @click="panes.setTranscript(sessionId, mode)">
    <span>{{ t(`transcript.${mode}`) }}</span>
    <Check v-if="current === mode" class="ui-menu-check" aria-hidden="true" />
  </button>
  <button type="button" class="ui-menu-item" @click="ui.requestWorkToggle('main')">
    <ChevronsUpDown aria-hidden="true" /><span>{{ t("shortcuts.toggleAllWork") }}</span><kbd v-if="toggleAllWorkKey" class="ui-menu-meta">{{ toggleAllWorkKey }}</kbd>
  </button>
  <template v-if="current !== preferences.transcriptView">
    <button type="button" class="ui-menu-item" @click="panes.makeTranscriptDefault(sessionId)"><Star aria-hidden="true" />{{ t("transcript.makeDefault", { view: t(`transcript.${current}`) }) }}</button>
  </template>
</template>

<style scoped>
.transcript-label { display: flex; align-items: center; }
</style>
