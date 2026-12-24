<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, useId } from "vue"
import { useRouter, type RouteLocationRaw } from "vue-router"
import { useI18n } from "vue-i18n"
import { Activity, ChartColumn, Check, ChevronDown, ChevronRight, CircleQuestionMark, Globe, Keyboard, LogIn, LogOut, Settings } from "lucide-vue-next"
import BrandMark from "../../components/BrandMark.vue"
import ConfirmDialog from "../../components/ConfirmDialog.vue"
import { useSubmenus } from "../../components/menu-submenus"
import { shortcutText } from "../../app/shortcuts"
import { settingsMessages } from "../../i18n/settings"
import { useAccountStore } from "../../stores/account"
import { useAppearanceStore } from "../../stores/appearance"
import { useConnectionStore } from "../../stores/connection"
import { useToastStore } from "../../stores/toast"
import { useUiStore } from "../../stores/ui"
import { reloadSettingsOnReconnect } from "../settings/context"

type Submenu = "language" | "help"
type Language = "" | "zh-CN" | "en"

const SUBMENU_WIDTH = 200
const GAP = 4
const MARGIN = 8

/** The sidebar's account chip and its menu, as Claude Code desktop's: who is signed in and on what plan, and what opens from there. */
const emit = defineEmits<{ navigate: [] }>()
const { t } = useI18n()
const { t: settingsText } = useI18n({ messages: settingsMessages })
const router = useRouter()
const account = useAccountStore()
const appearance = useAppearanceStore()
const connection = useConnectionStore()
const ui = useUiStore()
const id = useId()
const chip = ref<HTMLButtonElement>()
const menu = ref<HTMLDialogElement>()
const confirm = ref<InstanceType<typeof ConfirmDialog>>()
const expanded = ref(false)
const frame = ref({ left: 0, top: 0, width: 0 })
const { submenu, submenuTop, inline, openSubmenu, hover, keepSubmenu, items, onKey, onCancel, reset } = useSubmenus<Submenu>({ menu, left: () => frame.value.left, top: () => frame.value.top, setTop: (top) => { frame.value.top = top }, id, width: SUBMENU_WIDTH })
const settingsKeys = shortcutText("openSettings")
const shortcutsKeys = shortcutText("showShortcuts")
const signedIn = computed(() => account.name !== undefined)
/** An email address is shown by the part before its @. */
const shortName = computed(() => account.name?.split("@")[0] || account.name)
const languages = computed<{ value: Language; label: string }[]>(() => [
  { value: "", label: t("sidebar.languageSystem") },
  { value: "zh-CN", label: "简体中文" },
  { value: "en", label: "English" },
])

async function open(): Promise<void> {
  const element = menu.value
  const anchor = chip.value?.getBoundingClientRect()
  if (!element || !anchor) return
  reset()
  const width = Math.min(Math.max(anchor.width, 220), window.innerWidth - 2 * MARGIN)
  frame.value = { left: Math.max(MARGIN, Math.min(anchor.left, window.innerWidth - width - MARGIN)), top: anchor.top, width }
  if (!element.open) element.showModal()
  expanded.value = true
  if (typeof window !== "undefined") window.addEventListener?.("resize", onResize)
  await nextTick()
  if (!element.open) return
  // The chip sits at the bottom of the sidebar: the menu opens above it, or below it when there is no room above.
  const above = anchor.top - GAP - element.offsetHeight
  frame.value.top = above >= MARGIN ? above : Math.max(MARGIN, Math.min(anchor.bottom + GAP, window.innerHeight - element.offsetHeight - MARGIN))
  items(element)[0]?.focus()
}

function onResize(): void {
  close()
}

function close(): void {
  if (typeof window !== "undefined") window.removeEventListener?.("resize", onResize)
  reset()
  menu.value?.close()
}

function onClosed(): void {
  if (typeof window !== "undefined") window.removeEventListener?.("resize", onResize)
  reset()
  expanded.value = false
}

/** A click outside the menu lands on the dialog's backdrop. */
function onClick(event: MouseEvent): void {
  event.stopPropagation()
  const element = menu.value
  if (!element || event.target !== element) return
  const box = element.getBoundingClientRect()
  if (event.clientX < box.left || event.clientX > box.right || event.clientY < box.top || event.clientY > box.bottom) {
    event.preventDefault()
    close()
  }
}

async function go(to: RouteLocationRaw): Promise<void> {
  close()
  await router.push(to)
  emit("navigate")
}

function showShortcuts(): void {
  close()
  ui.shortcutsOpen = true
}

function chooseLanguage(value: Language): void {
  close()
  void appearance.selectLanguage(value)
}

async function signOut(): Promise<void> {
  close()
  if (!await confirm.value?.open(t("sidebar.signOutConfirm"), { confirmLabel: t("sidebar.signOut") })) return
  try {
    await account.signOut()
  } catch (cause) {
    useToastStore().push({ tone: "danger", title: t("sidebar.signOutFailed"), description: cause instanceof Error ? cause.message : String(cause) })
  }
}

reloadSettingsOnReconnect(connection, account.refresh)
onMounted(() => { void account.refresh() })
onBeforeUnmount(close)
</script>

<template>
  <button ref="chip" type="button" class="account-chip" aria-haspopup="dialog" :aria-expanded="expanded" @click.stop="open">
    <BrandMark class="account-avatar" aria-hidden="true" />
    <span class="account-name">{{ signedIn ? shortName : t("sidebar.signIn") }}</span>
    <span v-if="signedIn && account.plan" class="account-plan">· {{ account.plan }}</span>
    <ChevronDown aria-hidden="true" />
  </button>
  <dialog
    ref="menu"
    class="account-menu ui-popover"
    :data-inline-open="inline && submenu !== undefined || undefined"
    :style="{ left: `${frame.left}px`, top: `${frame.top}px`, width: `${frame.width}px` }"
    :aria-label="t('sidebar.account')"
    @cancel="onCancel"
    @close="onClosed"
    @keydown="onKey"
    @click.stop="onClick"
    @contextmenu.prevent.stop="$event.target === menu && close()"
  >
    <p v-if="signedIn" class="account-menu-email">{{ account.email ?? account.name }}</p>
    <button type="button" class="ui-menu-item" @mouseenter="hover()" @click="go('/settings')">
      <Settings aria-hidden="true" /><span>{{ settingsText("settings") }}</span><kbd v-if="settingsKeys" class="ui-menu-meta">{{ settingsKeys }}</kbd>
    </button>
    <button v-if="signedIn || connection.supports('session.stats')" type="button" class="ui-menu-item" @mouseenter="hover()" @click="go({ name: 'stats' })">
      <ChartColumn aria-hidden="true" /><span>{{ t("stats.title") }}</span>
    </button>
    <button
      type="button"
      class="ui-menu-item"
      aria-haspopup="menu"
      :aria-expanded="submenu === 'language'"
      :aria-controls="submenu === 'language' ? `${id}-language` : undefined"
      :data-highlighted="submenu === 'language' ? '' : undefined"
      data-submenu="language"
      @mouseenter="hover('language', $event.currentTarget as HTMLElement)"
      @click="openSubmenu('language', $event.currentTarget as HTMLElement, true)"
    >
      <Globe aria-hidden="true" /><span>{{ t("sidebar.language") }}</span><ChevronRight aria-hidden="true" />
    </button>
    <div
      v-if="submenu === 'language'"
      :id="`${id}-language`"
      data-panel
      class="account-submenu ui-popover"
      :data-inline="inline || undefined"
      role="menu"
      :aria-label="t('sidebar.language')"
      :style="inline ? undefined : { top: `${submenuTop}px` }"
      @mouseenter="keepSubmenu"
    >
      <button v-for="option in languages" :key="option.value" type="button" role="menuitemradio" class="ui-menu-item" :aria-checked="appearance.language === option.value" @click="chooseLanguage(option.value)">
        <span>{{ option.label }}</span><Check v-if="appearance.language === option.value" class="ui-menu-check" aria-hidden="true" />
      </button>
    </div>
    <button
      type="button"
      class="ui-menu-item"
      aria-haspopup="menu"
      :aria-expanded="submenu === 'help'"
      :aria-controls="submenu === 'help' ? `${id}-help` : undefined"
      :data-highlighted="submenu === 'help' ? '' : undefined"
      data-submenu="help"
      @mouseenter="hover('help', $event.currentTarget as HTMLElement)"
      @click="openSubmenu('help', $event.currentTarget as HTMLElement, true)"
    >
      <CircleQuestionMark aria-hidden="true" /><span>{{ t("sidebar.help") }}</span><ChevronRight aria-hidden="true" />
    </button>
    <div
      v-if="submenu === 'help'"
      :id="`${id}-help`"
      data-panel
      class="account-submenu ui-popover"
      :data-inline="inline || undefined"
      role="menu"
      :aria-label="t('sidebar.help')"
      :style="inline ? undefined : { top: `${submenuTop}px` }"
      @mouseenter="keepSubmenu"
    >
      <button type="button" class="ui-menu-item" @click="showShortcuts">
        <Keyboard aria-hidden="true" /><span>{{ t("shortcuts.title") }}</span><kbd v-if="shortcutsKeys" class="ui-menu-meta">{{ shortcutsKeys }}</kbd>
      </button>
      <button type="button" class="ui-menu-item" @click="go({ name: 'settings-diagnostics' })">
        <Activity aria-hidden="true" /><span>{{ settingsText("diagnostics") }}</span>
      </button>
    </div>
    <hr class="ui-menu-separator">
    <button v-if="signedIn" type="button" class="ui-menu-item" @mouseenter="hover()" @click="signOut">
      <LogOut aria-hidden="true" /><span>{{ t("sidebar.signOut") }}</span>
    </button>
    <button v-else type="button" class="ui-menu-item" @mouseenter="hover()" @click="go({ name: 'settings-account' })">
      <LogIn aria-hidden="true" /><span>{{ t("sidebar.signIn") }}</span>
    </button>
  </dialog>
  <ConfirmDialog ref="confirm" />
</template>

<style scoped>
.account-chip { display: flex; width: 100%; min-width: 0; height: var(--control-md); align-items: center; gap: var(--space-2); padding: 0 var(--space-2); border: 0; border-radius: var(--control-md-radius); background: transparent; color: inherit; font: inherit; font-size: var(--text-base); line-height: 1.3; text-align: left; cursor: pointer; }
.account-chip:is(:hover, [aria-expanded="true"]) { background: var(--hover); }
.account-chip:focus-visible { outline: none; box-shadow: inset 0 0 0 2px var(--ring); }
.account-avatar { width: 20px; height: 20px; flex: none; }
.account-name { min-width: 0; overflow: hidden; font-weight: var(--weight-medium); text-overflow: ellipsis; white-space: nowrap; }
.account-plan { flex: none; margin-left: calc(-1 * var(--space-1)); color: var(--muted-foreground); font-size: var(--text-sm); white-space: nowrap; }
/* The chevron; the avatar is an svg too. */
.account-chip > svg:not(.account-avatar) { width: 14px; height: 14px; flex: none; margin-left: auto; color: var(--muted-foreground); transition: transform var(--duration-press) var(--ease-out); }
.account-chip[aria-expanded="true"] > svg:not(.account-avatar) { transform: rotate(180deg); }
/* The submenus sit beside the menu but inside its dialog, the only part of the page a modal dialog leaves clickable. */
.account-menu { position: fixed; max-width: calc(100vw - 16px); margin: 0; overflow: visible; transform-origin: bottom left; --popover-enter-y: 4px; }
.account-menu[data-inline-open] { max-height: calc(100dvh - 16px); overflow-y: auto; overscroll-behavior: contain; }
.account-menu::backdrop { background: transparent; }
.account-menu-email { margin: 0; padding: 6px var(--space-2) var(--space-1); overflow: hidden; color: var(--muted-foreground); font-size: var(--text-sm); text-overflow: ellipsis; white-space: nowrap; }
.account-submenu { position: absolute; left: calc(100% + 4px); width: 200px; max-height: calc(100dvh - 16px); overflow-y: auto; overscroll-behavior: contain; transform-origin: top left; --popover-enter-x: -5px; --popover-enter-y: 0; }
.account-submenu[data-inline] { position: static; width: auto; margin: 0 0 var(--space-1) var(--space-5); border: 0; box-shadow: none; padding: 0; --popover-enter-x: 0; --popover-enter-y: -4px; }
@media (prefers-reduced-motion: reduce) {
  .account-chip > svg:not(.account-avatar) { transition: none; }
}
</style>
