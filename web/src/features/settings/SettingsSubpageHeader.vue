<script setup lang="ts">
import { computed } from "vue"
import { RouterLink, type RouteLocationRaw } from "vue-router"
import { useI18n } from "vue-i18n"
import { ArrowLeft } from "lucide-vue-next"
import { settingsMessages } from "../../i18n/settings"
import { useUiStore } from "../../stores/ui"

/** A settings sub-page's heading, leading back to `back`; on a narrow window the settings bar above leads back instead. */
defineProps<{ title: string; subtitle?: string; back: RouteLocationRaw }>()
const { t } = useI18n({ messages: settingsMessages })
const ui = useUiStore()
const compact = computed(() => ui.shellMode === "compact")
</script>

<template>
  <header class="settings-subpage-header">
    <RouterLink v-if="!compact" class="ui-icon-button settings-subpage-back" data-variant="ghost" data-size="sm" :to="back" :aria-label="t('back')" v-tooltip="t('back')"><ArrowLeft :size="16" aria-hidden="true" /></RouterLink>
    <div class="settings-subpage-heading">
      <h2 data-route-heading tabindex="-1">{{ title }}</h2>
      <p v-if="subtitle">{{ subtitle }}</p>
    </div>
    <div v-if="$slots.actions" class="settings-subpage-header-actions">
      <slot name="actions" />
    </div>
  </header>
</template>
