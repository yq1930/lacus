<script setup lang="ts">
import { computed, defineAsyncComponent, onBeforeUnmount, onMounted, watch } from "vue"
import { useI18n } from "vue-i18n"
import AppShell from "./AppShell.vue"
import BrandMark from "../components/BrandMark.vue"
import { closeDesktopWindow, closeQuickEntry, quickWindow } from "../desktop"
import { useConnectionStore } from "../stores/connection"

/** The quick entry window shows only its box, loaded on its own. */
const QuickEntryPage = defineAsyncComponent(() => import("../features/quick/QuickEntryPage.vue"))

const { t } = useI18n()
const connection = useConnectionStore()

/** Once connected, the shell stays up through reconnects and shows a banner instead. */
const showShell = computed(() => connection.everConnected && connection.phase !== "unauthenticated" && connection.phase !== "version-mismatch")
const title = computed(() => {
  if (connection.phase === "unauthenticated") return t("auth.expiredTitle")
  if (connection.phase === "version-mismatch") return t("auth.versionTitle")
  return t("auth.connectingTitle")
})

watch([showShell, title], ([shell, next]) => {
  if (!shell) document.title = `${next} — ${t("brand.product")}`
}, { immediate: true })

function onCommand(event: Event): void {
  if (showShell.value && !quickWindow) return
  const detail = (event as CustomEvent<string>).detail
  if (detail !== "closeTabOrWindow" && detail !== "closeTab") return
  if (quickWindow) closeQuickEntry()
  else void closeDesktopWindow().catch(() => undefined)
}

function onKeydown(event: KeyboardEvent): void {
  if (showShell.value || !quickWindow || event.key !== "Escape") return
  if (event.defaultPrevented || event.isComposing || event.keyCode === 229) return
  event.preventDefault()
  closeQuickEntry()
}

onMounted(() => {
  window.addEventListener("lacus:command", onCommand)
  window.addEventListener("keydown", onKeydown)
})

onBeforeUnmount(() => {
  window.removeEventListener("lacus:command", onCommand)
  window.removeEventListener("keydown", onKeydown)
})
</script>

<template>
  <QuickEntryPage v-if="quickWindow && showShell" />
  <template v-else>
    <a v-if="!quickWindow" class="skip-link" href="#main">{{ t("common.skipToContent") }}</a>
    <AppShell v-if="showShell" />
    <main v-else-if="connection.phase === 'connecting' || connection.phase === 'reconnecting'" id="main" class="boot-page" tabindex="-1" aria-busy="true">
      <BrandMark animated class="boot-mark" />
      <h1 class="sr-only">{{ title }}</h1>
    </main>
    <main v-else id="main" class="auth-page" tabindex="-1">
      <span class="auth-signal" aria-hidden="true" />
      <p class="eyebrow">{{ t("brand.webHost") }}</p>
      <h1>{{ title }}</h1>
      <p v-if="connection.phase === 'unauthenticated'">{{ t("auth.expiredDescription") }}</p>
      <p v-else>{{ t("auth.versionDescription") }}</p>
    </main>
  </template>
</template>
