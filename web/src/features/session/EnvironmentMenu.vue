<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, useId } from "vue"
import { useI18n } from "vue-i18n"
import { Check, ChevronDown, ChevronRight, Laptop, LoaderCircle, Plus, Search, Server, Settings2 } from "lucide-vue-next"
import { canChooseWorkspace, remoteHost, type SshHost } from "../../desktop"
import { useSessionsStore, workspaceName, type Workspace } from "../../stores/sessions"
import { useSshHostsStore } from "../../stores/ssh-hosts"
import { clampPopoverX } from "../../components/popover-clamp"
import { moveInMenu } from "../../components/menu-keys"
import { useDialogImeGuard } from "../../components/dialog-ime"

/**
 * The environments a new Session can start in, opened from the composer as Claude Code lists
 * them: a search, no folder and the latest three, the rest under More, then New environment;
 * in the desktop app the SSH hosts after them, each opening a window of its own.
 */
const props = defineProps<{
  /** The folder chosen; empty for no folder. */
  cwd: string
  /** `card`: a row of the new-session card, the menu opening from it rather than over the composer. */
  variant?: "card"
}>()
const emit = defineEmits<{ select: [cwd: string]; create: []; edit: [cwd: string]; addHost: []; editHost: [host: SshHost] }>()
const { t } = useI18n()
const ime = useDialogImeGuard()
const sessions = useSessionsStore()
const ssh = useSshHostsStore()
const id = useId()
const details = ref<HTMLDetailsElement>()
const content = ref<HTMLElement>()
const search = ref<HTMLInputElement>()
const query = ref("")

/** How many environments the menu lists before More. */
const SHOWN = 3
const MORE_WIDTH = 260
const MORE_GAP = 3
const MORE_MAX_HEIGHT = 320
const SUBMENU_CLOSE_DELAY = 150
/** The submenu keeps this far from the window's edges. */
const VIEWPORT_MARGIN = 8
const moreOpen = ref(false)
const shiftX = ref(0)
const contentStyle = computed(() => shiftX.value === 0 ? undefined : { translate: `${shiftX.value}px 0` })
let closeTimer: ReturnType<typeof setTimeout> | undefined
function keepSubmenu(): void {
  clearTimeout(closeTimer)
  closeTimer = undefined
}
function scheduleCloseMore(): void {
  clearTimeout(closeTimer)
  closeTimer = setTimeout(() => {
    closeTimer = undefined
    moreOpen.value = false
  }, SUBMENU_CLOSE_DELAY)
}
/** Beside the menu, level with its row (top to top under a card row, else bottom to bottom); in the menu on a window too narrow for either side. */
const morePlacement = ref<{ side: "left" | "right" | "inline"; left: number; top?: number; bottom?: number; maxHeight: number }>({ side: "right", left: 0, bottom: 0, maxHeight: MORE_MAX_HEIGHT })
const moreStyle = computed(() => morePlacement.value.side === "inline"
  ? undefined
  : { left: `${morePlacement.value.left}px`, top: px(morePlacement.value.top), bottom: px(morePlacement.value.bottom), maxHeight: `${morePlacement.value.maxHeight}px` })
/** A card row's menu is placed in the window, under the row or, with more room there, over it; a scrolling page would clip it otherwise. */
const cardPlacement = ref<{ side: "below" | "above"; left: number; width: number; top?: number; bottom?: number; maxHeight: number }>()
const cardStyle = computed(() => cardPlacement.value && { left: `${cardPlacement.value.left}px`, width: `${cardPlacement.value.width}px`, top: px(cardPlacement.value.top), bottom: px(cardPlacement.value.bottom), maxHeight: `${cardPlacement.value.maxHeight}px` })
/** The menu under a card row wants this much room before it opens over the row instead. */
const CARD_ROOM = 320
function px(value: number | undefined): string { return value === undefined ? "auto" : `${value}px` }

const offersNone = computed(() => sessions.scratchRoot !== undefined)
const environments = computed(() => sessions.folders.filter((workspace) => workspace.cwd !== ""))
const needle = computed(() => query.value.trim().toLocaleLowerCase())
function matches(workspace: Workspace): boolean {
  return workspace.name.toLocaleLowerCase().includes(needle.value) || workspace.cwd.toLocaleLowerCase().includes(needle.value)
}
/** The latest three; every match while searching. */
const shown = computed(() => needle.value === "" ? environments.value.slice(0, SHOWN) : environments.value.filter(matches))
const more = computed(() => needle.value === "" ? environments.value.slice(SHOWN) : [])
const noneShown = computed(() => offersNone.value && (needle.value === "" || t("workspace.none").toLocaleLowerCase().includes(needle.value)))
const hosts = computed(() => ssh.hosts.filter((host) => needle.value === "" || host.name.toLocaleLowerCase().includes(needle.value) || host.destination.toLocaleLowerCase().includes(needle.value)))
const label = computed(() => props.cwd !== "" || offersNone.value ? workspaceName(props.cwd) : t("newThread.selectEnvironment"))

const onResize = () => {
  keepSubmenu()
  moreOpen.value = false
  if (props.variant === "card") close()
  else if (details.value?.open === true) shiftX.value = clampPopoverX(content.value)
}
/** A card row's menu is placed in the window, so it follows the row when the page under it scrolls; More, placed by its row, closes. */
const onScroll = (event: Event) => {
  if (props.variant !== "card" || details.value?.open !== true) return
  const target = event.target instanceof Node ? event.target : null
  if (target && document.getElementById(`${id}-more`)?.contains(target)) return
  keepSubmenu()
  moreOpen.value = false
  if (!target || !content.value?.contains(target)) placeUnderRow()
}
onMounted(() => {
  if (typeof window !== "undefined") {
    window.addEventListener?.("resize", onResize)
    window.addEventListener?.("scroll", onScroll, true)
  }
})
onBeforeUnmount(() => {
  keepSubmenu()
  if (typeof window !== "undefined") {
    window.removeEventListener?.("resize", onResize)
    window.removeEventListener?.("scroll", onScroll, true)
  }
})

function close(): void {
  keepSubmenu()
  ime.composing.value = false
  shiftX.value = 0
  moreOpen.value = false
  if (details.value) details.value.open = false
}

function choose(cwd: string): void {
  close()
  emit("select", cwd)
}

function create(): void {
  close()
  emit("create")
}

function edit(cwd: string): void {
  close()
  emit("edit", cwd)
}

function addHost(): void {
  close()
  emit("addHost")
}

function editHost(host: SshHost): void {
  close()
  emit("editHost", host)
}

/** A host opens in its own window, so the menu closes and this composer keeps its folder. */
function openHost(host: SshHost): void {
  close()
  void ssh.open(host.id)
}

/** Enter in the search field takes the first folder that matches, else no folder, unless an input method is committing text. */
function chooseFirst(event: KeyboardEvent): void {
  if (ime.active(event)) {
    event.preventDefault()
    return
  }
  event.preventDefault()
  const first = shown.value[0]?.cwd ?? (noneShown.value ? "" : undefined)
  if (first !== undefined) choose(first)
}

function placeUnderRow(): void {
  const row = details.value?.querySelector("summary")?.getBoundingClientRect()
  if (row === undefined) return
  const width = Math.min(row.width, Math.max(0, window.innerWidth - 2 * VIEWPORT_MARGIN))
  const left = Math.max(VIEWPORT_MARGIN, Math.min(row.left, Math.max(VIEWPORT_MARGIN, window.innerWidth - width - VIEWPORT_MARGIN)))
  const below = Math.max(0, window.innerHeight - row.bottom - MORE_GAP - VIEWPORT_MARGIN)
  const above = Math.max(0, row.top - MORE_GAP - VIEWPORT_MARGIN)
  cardPlacement.value = below >= CARD_ROOM || below >= above
    ? { side: "below", left, width, top: row.bottom + MORE_GAP, maxHeight: below }
    : { side: "above", left, width, bottom: window.innerHeight - row.top + MORE_GAP, maxHeight: above }
}

async function onToggle(): Promise<void> {
  moreOpen.value = false
  query.value = ""
  ime.composing.value = false
  keepSubmenu()
  shiftX.value = 0
  if (details.value?.open !== true) return
  if (props.variant === "card") placeUnderRow()
  void ssh.refresh()
  await nextTick()
  if (props.variant !== "card") shiftX.value = clampPopoverX(content.value)
  if (!(typeof matchMedia === "function" && matchMedia("(pointer: coarse)").matches)) search.value?.focus()
}

/** Escape closes the open menu; with it closed, the key goes on. */
function dismiss(event: KeyboardEvent): void {
  if (details.value?.open !== true) return
  if (ime.active(event)) {
    event.preventDefault()
    event.stopPropagation()
    return
  }
  event.preventDefault()
  event.stopPropagation()
  close()
  details.value.querySelector("summary")?.focus()
}

async function openMore(row: EventTarget | null, focus = false): Promise<void> {
  keepSubmenu()
  const box = typeof content.value?.getBoundingClientRect === "function" ? content.value.getBoundingClientRect() : undefined
  const rect = row !== null && typeof row === "object" && typeof (row as { getBoundingClientRect?: unknown }).getBoundingClientRect === "function"
    ? (row as HTMLElement).getBoundingClientRect()
    : undefined
  if (box !== undefined && rect !== undefined && typeof window !== "undefined" && typeof window.innerWidth === "number" && typeof window.innerHeight === "number") {
    const right = box.right + MORE_GAP
    const left = box.left - MORE_GAP - MORE_WIDTH
    const side = window.innerWidth < 720 ? "inline"
      : right + MORE_WIDTH <= window.innerWidth - VIEWPORT_MARGIN ? "right"
        : left >= VIEWPORT_MARGIN ? "left" : "inline"
    const leftEdge = side === "left" ? left : right
    const roomAbove = rect.bottom - VIEWPORT_MARGIN
    const roomBelow = window.innerHeight - Math.max(VIEWPORT_MARGIN, rect.top) - VIEWPORT_MARGIN
    if (props.variant === "card" && cardPlacement.value?.side === "below") {
      const top = Math.max(VIEWPORT_MARGIN, rect.top)
      const availBelow = Math.max(0, window.innerHeight - top - VIEWPORT_MARGIN)
      morePlacement.value = { side, left: leftEdge, top, maxHeight: Math.min(MORE_MAX_HEIGHT, availBelow) }
    } else if (roomAbove < 180 && roomBelow > roomAbove) {
      const top = Math.max(VIEWPORT_MARGIN, rect.top)
      const availBelow = Math.max(0, window.innerHeight - top - VIEWPORT_MARGIN)
      morePlacement.value = { side, left: leftEdge, top, maxHeight: Math.min(MORE_MAX_HEIGHT, availBelow) }
    } else {
      const bottom = Math.max(VIEWPORT_MARGIN, window.innerHeight - rect.bottom)
      const availAbove = Math.max(0, window.innerHeight - bottom - VIEWPORT_MARGIN)
      morePlacement.value = { side, left: leftEdge, bottom, maxHeight: Math.min(MORE_MAX_HEIGHT, availAbove) }
    }
  }
  moreOpen.value = true
  if (!focus) return
  await nextTick()
  const panel = typeof document !== "undefined" && typeof document.getElementById === "function" ? document.getElementById(`${id}-more`) : null
  const first = typeof panel?.querySelector === "function"
    ? (panel.querySelector<HTMLElement>('[aria-checked="true"]') ?? panel.querySelector<HTMLElement>("button"))
    : undefined
  first?.focus()
}

function closeMore(): void {
  keepSubmenu()
  moreOpen.value = false
  if (typeof content.value?.querySelector === "function") content.value.querySelector<HTMLElement>(".environment-more-row")?.focus()
}

function onMoreKey(event: KeyboardEvent): void {
  if (ime.active(event) || event.defaultPrevented) return
  const panel = event.currentTarget
  if (panel instanceof HTMLElement) moveInMenu(event, panel)
}

function onMenuKey(event: KeyboardEvent): void {
  if (ime.active(event) || event.defaultPrevented) return
  const menu = content.value
  if (menu === undefined || typeof menu.querySelectorAll !== "function") return
  const field = search.value
  const items = [...menu.querySelectorAll<HTMLElement>('[role^="menuitem"]')].filter((item) => item.closest('[role="menu"]') === menu && !item.matches(":disabled"))
  if (event.target === field) {
    if (event.key === "ArrowDown" && items.length > 0) {
      event.preventDefault()
      items[0]?.focus()
    } else if (event.key === "ArrowUp" && items.length > 0) {
      event.preventDefault()
      items[items.length - 1]?.focus()
    }
    return
  }
  if (event.key === "ArrowUp" && field !== undefined && items.length > 0 && items[0] === event.target) {
    event.preventDefault()
    field.focus()
    return
  }
  if (moveInMenu(event, menu)) return
  if (field !== undefined && event.key.length === 1 && event.key !== " " && !event.metaKey && !event.ctrlKey && !event.altKey) {
    field.focus()
  }
}
</script>

<template>
  <details ref="details" class="composer-popover environment-menu" :data-variant="variant" @toggle="onToggle" @keydown.esc="dismiss">
    <summary v-if="variant === 'card'" class="ui-menu-item environment-choose">
      <span>{{ t("newThread.selectEnvironment") }}</span>
      <ChevronDown class="environment-chevron" aria-hidden="true" />
    </summary>
    <summary v-else class="ui-button environment-trigger" data-variant="ghost" data-size="sm" :title="cwd || undefined">
      <Laptop aria-hidden="true" />
      <span class="environment-trigger-label">{{ label }}</span>
      <ChevronDown class="environment-chevron" aria-hidden="true" />
    </summary>
    <div ref="content" class="composer-popover-content ui-popover environment-content" role="menu" :aria-label="t('newThread.selectEnvironment')" :data-side="variant === 'card' ? cardPlacement?.side : undefined" :style="variant === 'card' ? cardStyle : contentStyle" @keydown="onMenuKey">
      <label class="ui-menu-search">
        <Search aria-hidden="true" />
        <input ref="search" v-model="query" type="text" spellcheck="false" autocapitalize="off" :placeholder="t('environment.search')" :aria-label="t('environment.search')" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" @blur="ime.composing.value = false" @input="keepSubmenu(); moreOpen = false" @keydown.enter="chooseFirst">
      </label>
      <p class="ui-menu-label">{{ remoteHost ?? t("environment.local") }}</p>
      <div class="environment-list">
        <button v-if="noneShown" type="button" role="menuitemradio" class="ui-menu-item" :aria-checked="cwd === ''" @mouseenter="scheduleCloseMore" @click="choose('')">
          <span>{{ t("workspace.none") }}</span>
          <Check v-if="cwd === ''" class="ui-menu-check" aria-hidden="true" />
        </button>
        <div v-for="workspace in shown" :key="workspace.cwd" class="environment-option" role="none" @mouseenter="scheduleCloseMore">
          <button type="button" role="menuitemradio" class="ui-menu-item" :aria-checked="workspace.cwd === cwd" :title="workspace.cwd" @click="choose(workspace.cwd)">
            <span>{{ workspace.name }}</span>
            <Check v-if="workspace.cwd === cwd" class="ui-menu-check" aria-hidden="true" />
          </button>
          <button type="button" role="menuitem" class="ui-icon-button environment-edit" data-variant="ghost" data-size="xs" :aria-label="t('environment.editNamed', { name: workspace.name })" @click="edit(workspace.cwd)"><Settings2 aria-hidden="true" /></button>
        </div>
        <p v-if="!noneShown && !shown.length" class="menu-empty">{{ t("newThread.noMatch") }}</p>
      </div>
      <div v-if="more.length" class="environment-more">
        <button
          type="button"
          role="menuitem"
          class="ui-menu-item environment-more-row"
          aria-haspopup="menu"
          :aria-expanded="moreOpen"
          :data-highlighted="moreOpen ? '' : undefined"
          :aria-controls="moreOpen ? `${id}-more` : undefined"
          @mouseenter="keepSubmenu(); openMore($event.currentTarget)"
          @click="openMore($event.currentTarget, true)"
          @keydown.right.prevent="openMore($event.currentTarget, true)"
        >
          <span>{{ t("environment.more") }}</span>
          <span class="environment-more-count">{{ more.length }}</span>
          <ChevronRight aria-hidden="true" />
        </button>
        <Teleport to="body" :disabled="morePlacement.side === 'inline'">
          <div
            v-if="moreOpen"
            :id="`${id}-more`"
            class="ui-popover environment-more-panel"
            role="menu"
            :aria-label="t('environment.more')"
            :data-side="morePlacement.side"
            :style="moreStyle"
            data-popover-part
            @mouseenter="keepSubmenu"
            @keydown="onMoreKey"
            @keydown.esc.prevent.stop="closeMore"
            @keydown.left.prevent="closeMore"
          >
            <div v-for="workspace in more" :key="workspace.cwd" class="environment-option" role="none">
              <button type="button" role="menuitemradio" class="ui-menu-item" :aria-checked="workspace.cwd === cwd" :title="workspace.cwd" @click="choose(workspace.cwd)">
                <span>{{ workspace.name }}</span>
                <Check v-if="workspace.cwd === cwd" class="ui-menu-check" aria-hidden="true" />
              </button>
              <button type="button" role="menuitem" class="ui-icon-button environment-edit" data-variant="ghost" data-size="xs" :aria-label="t('environment.editNamed', { name: workspace.name })" @click="edit(workspace.cwd)"><Settings2 aria-hidden="true" /></button>
            </div>
          </div>
        </Teleport>
      </div>
      <template v-if="canChooseWorkspace && (needle === '' || hosts.length)">
        <p class="ui-menu-label" @mouseenter="scheduleCloseMore">{{ t("ssh.section") }}</p>
        <div class="environment-list">
          <div v-for="host in hosts" :key="host.id" class="environment-option" role="none" @mouseenter="scheduleCloseMore">
            <button type="button" role="menuitem" class="ui-menu-item" :title="ssh.failures[host.id] ?? host.destination" :aria-busy="ssh.connecting.includes(host.id)" @click="openHost(host)">
              <Server aria-hidden="true" />
              <span>{{ host.name }}</span>
              <LoaderCircle v-if="ssh.connecting.includes(host.id)" class="is-spinning environment-host-state" :aria-label="t('ssh.connecting')" />
              <span v-else-if="host.connected" class="environment-host-state environment-host-dot" :aria-label="t('ssh.connected')" />
            </button>
            <button type="button" role="menuitem" class="ui-icon-button environment-edit" data-variant="ghost" data-size="xs" :aria-label="t('ssh.editNamed', { name: host.name })" @click="editHost(host)"><Settings2 aria-hidden="true" /></button>
          </div>
          <button v-if="needle === ''" type="button" role="menuitem" class="ui-menu-item" @mouseenter="scheduleCloseMore" @click="addHost">
            <Plus aria-hidden="true" />
            <span>{{ t("ssh.add") }}</span>
          </button>
        </div>
      </template>
      <hr class="ui-menu-separator">
      <button type="button" role="menuitem" class="ui-menu-item" @mouseenter="scheduleCloseMore" @click="create">
        <Plus aria-hidden="true" />
        <span>{{ t("environment.new") }}</span>
      </button>
    </div>
  </details>
</template>

<style scoped>
.environment-trigger { gap: var(--space-1); }
.environment-trigger-label { max-width: clamp(70px, 16vw, 200px); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.environment-chevron { transition: transform var(--duration-press) var(--ease-out); }
.environment-menu[open] .environment-chevron { transform: rotate(180deg); }
.environment-menu[open] .environment-trigger { background: var(--press); color: var(--foreground); }
.environment-menu[data-variant="card"] { display: flex; width: 100%; }
.environment-choose { min-height: 36px; font-size: var(--text-base); font-weight: var(--weight-regular); list-style: none; }
.environment-choose::-webkit-details-marker { display: none; }
.environment-choose > span { flex: 0 1 auto; }
.environment-menu[open] > .environment-choose { background: var(--hover); }
.environment-menu[data-variant="card"] > .environment-content { position: fixed; overflow-y: auto; transform-origin: top left; --popover-enter-y: -4px; }
.environment-menu[data-variant="card"] > .environment-content[data-side="above"] { transform-origin: bottom left; --popover-enter-y: 4px; }
.environment-content { border-radius: var(--radius-xl); padding: var(--space-1) var(--space-2); }
.environment-menu:not([data-variant="card"]) > .environment-content { max-height: min(480px, calc(100dvh - 100px)); overflow-y: auto; overscroll-behavior: contain; }
.environment-content .ui-menu-label { text-transform: none; letter-spacing: 0; }
.environment-content .ui-menu-check, .environment-more-panel .ui-menu-check { color: var(--info); }
.environment-list { display: flex; max-height: min(240px, 36dvh); flex-direction: column; gap: 2px; overflow-y: auto; }
/* A row's edit button shows on hover, over the row's end. */
.environment-option { position: relative; display: flex; min-width: 0; }
.environment-option > .ui-menu-item { min-width: 0; flex: 1; }
.environment-option:is(:hover, :focus-within) > .ui-menu-item { padding-right: calc(var(--control-xs) + var(--space-2)); }
.environment-edit { position: absolute; top: 50%; right: var(--space-1); opacity: 0; transform: translateY(-50%); transition: opacity var(--duration-hover) ease; }
.environment-option:is(:hover, :focus-within) .environment-edit { opacity: 1; }
.environment-option:is(:hover, :focus-within) :is(.ui-menu-check, .environment-host-state) { visibility: hidden; }
.environment-host-state { width: 14px; height: 14px; flex: none; margin-left: auto; color: var(--muted-foreground); }
.environment-host-dot { width: 7px; height: 7px; margin-right: 4px; border-radius: var(--radius-pill); background: var(--success); }
.environment-more-row > :first-child { flex: 1; }
.environment-more-count { flex: none; color: var(--muted-foreground); font-size: var(--text-sm); }
/* With the submenu inside it, the menu scrolls rather than run off the window. */
.environment-content:has(.environment-more-panel[data-side="inline"]) { max-height: calc(100dvh - 84px); overflow-y: auto; }
/* Beside the menu the submenu is in <body>, placed in the window, so no pane clips it. */
.environment-more-panel { position: fixed; display: flex; width: 260px; flex-direction: column; gap: 2px; overflow-y: auto; border-radius: var(--radius-xl); padding: var(--space-1) var(--space-2); transform-origin: bottom left; --popover-enter-x: -5px; --popover-enter-y: 0; }
.environment-more-panel[data-side="left"] { transform-origin: bottom right; --popover-enter-x: 5px; --popover-enter-y: 0; }
.environment-more-panel[data-side="inline"] { position: static; width: auto; max-height: 220px; margin: 2px 0 var(--space-1) var(--space-3); border: 0; box-shadow: none; padding: 0; --popover-enter-x: 0; --popover-enter-y: -4px; animation: ui-reveal-in var(--duration-hover) var(--ease-out) both; }
@media (prefers-reduced-motion: reduce) {
  .environment-chevron, .environment-edit { transition: none; }
  .environment-more-panel[data-side="inline"] { animation: none; }
}
</style>
