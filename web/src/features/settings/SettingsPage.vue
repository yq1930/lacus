<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, provide, ref, watch } from "vue"
import { onBeforeRouteLeave, onBeforeRouteUpdate, RouterLink, RouterView, useRoute, useRouter } from "vue-router"
import { useI18n } from "vue-i18n"
import { ArrowLeft } from "lucide-vue-next"
import ConfirmDialog from "../../components/ConfirmDialog.vue"
import { settingsMessages } from "../../i18n/settings"
import { useConnectionStore } from "../../stores/connection"
import { useUiStore } from "../../stores/ui"
import { settingsDirtyKey } from "./context"
import { SETTINGS_GROUPS, SETTINGS_PAGES } from "./registry"
import SettingsSearch from "./SettingsSearch.vue"

const { t } = useI18n({ messages: settingsMessages })
const connection = useConnectionStore()
const ui = useUiStore()
const route = useRoute()
const router = useRouter()
const dirty = ref(false)
const confirm = ref<InstanceType<typeof ConfirmDialog>>()
const content = ref<HTMLFieldSetElement>()
const hasOpenDialog = ref(false)
let dialogObserver: MutationObserver | undefined
function syncOpenDialogs(): void {
  hasOpenDialog.value = content.value?.querySelector("dialog[open]") !== null
}
function observeDialogs(): void {
  dialogObserver?.disconnect()
  dialogObserver = undefined
  const el = content.value
  if (el === undefined) {
    hasOpenDialog.value = false
    return
  }
  syncOpenDialogs()
  if (typeof MutationObserver !== "function") return
  dialogObserver = new MutationObserver(syncOpenDialogs)
  dialogObserver.observe(el, { subtree: true, childList: true, attributes: true, attributeFilter: ["open"] })
}
provide(settingsDirtyKey, dirty)
const search = ref("")
const groups = SETTINGS_GROUPS.map((label) => ({
  label,
  pages: SETTINGS_PAGES.filter((page) => page.group === label),
}))
const compact = computed(() => ui.shellMode === "compact")
const index = computed(() => route.name === "settings-index")
const category = computed(() => route.path.split("/")[2])
const parent = computed(() => {
  const segments = route.path.split("/").filter((segment) => segment !== "")
  return segments.length > 2 ? `/${segments.slice(0, -1).join("/")}` : "/settings"
})
const offline = computed(() => SETTINGS_PAGES.find((page) => page.id === category.value)?.offline === true)
watch([compact, index], ([small, home]) => { if (!small && home) void router.replace("/settings/account") }, { immediate: true })
async function allowLeave(): Promise<boolean> {
  if (!dirty.value) return true
  const accepted = await confirm.value?.open(t("discard")) === true
  if (accepted) dirty.value = false
  return accepted
}
function beforeUnload(event: BeforeUnloadEvent): void {
  if (dirty.value) { event.preventDefault(); event.returnValue = "" }
}
onBeforeRouteLeave(allowLeave)
onBeforeRouteUpdate(allowLeave)
onMounted(() => {
  window.addEventListener("beforeunload", beforeUnload)
  observeDialogs()
})
watch(content, observeDialogs)
onBeforeUnmount(() => {
  window.removeEventListener("beforeunload", beforeUnload)
  dialogObserver?.disconnect()
  dialogObserver = undefined
})
</script>

<template>
  <section class="settings-shell">
    <ConfirmDialog ref="confirm" />
    <aside v-if="!compact || index" class="settings-nav app-scroll-viewport">
      <header class="settings-nav-heading">
        <RouterLink class="ui-icon-button settings-back" data-variant="ghost" data-size="sm" :to="{ name: 'root' }" :aria-label="t('back')" v-tooltip="t('back')"><ArrowLeft :size="16" aria-hidden="true" /></RouterLink>
        <strong>{{ t("settings") }}</strong>
      </header>
      <SettingsSearch v-model="search" />
      <nav v-show="search.trim() === ''" :aria-label="t('settings')">
        <section v-for="group in groups" :key="group.label" class="settings-nav-group">
          <h2>{{ t(group.label) }}</h2>
          <RouterLink v-for="item in group.pages" :key="item.id" :to="`/settings/${item.id}`" :class="{ 'is-active': category === item.id }" :aria-current="category === item.id ? 'page' : undefined">
            <component :is="item.icon" :size="16" aria-hidden="true" /><span>{{ t(item.id) }}</span>
          </RouterLink>
        </section>
      </nav>
    </aside>
    <div v-if="!compact || !index" class="settings-body app-scroll-viewport" :data-compact-bar="compact ? 'true' : undefined">
      <div v-if="compact" class="settings-compact-bar">
        <RouterLink class="ui-icon-button" data-variant="ghost" :to="parent" :aria-label="t('back')"><ArrowLeft aria-hidden="true" /></RouterLink>
        <span>{{ t(category ?? 'settings') }}</span>
      </div>
      <fieldset
        ref="content"
        class="settings-content"
        :disabled="connection.phase !== 'connected' && !offline && !hasOpenDialog"
      >
        <RouterView v-slot="{ Component }"><component :is="Component" :key="route.path" /></RouterView>
      </fieldset>
    </div>
  </section>
</template>
