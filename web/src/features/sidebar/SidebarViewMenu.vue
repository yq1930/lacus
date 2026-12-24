<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, useId } from "vue"
import { useI18n } from "vue-i18n"
import { Check, ChevronRight, ChevronsDownUp, ChevronsUpDown, ListFilter } from "lucide-vue-next"
import { useSubmenus } from "../../components/menu-submenus"
import { useSessionsStore } from "../../stores/sessions"
import { useUiStore, type SidebarGroupBy, type SidebarSortBy } from "../../stores/ui"

type Submenu = "group" | "sort" | "show"

const MENU_WIDTH = 220
const SUBMENU_WIDTH = 168
const GAP = 4
const MARGIN = 8
const GROUPS: readonly SidebarGroupBy[] = ["project", "date", "state", "none"]
const SORTS: readonly SidebarSortBy[] = ["recency", "alpha", "created"]

/**
 * The button beside the sidebar's Sessions heading and its menu, as Claude Code's filter there: how
 * Sessions are grouped and sorted, each a submenu that shows its current choice, and what else the
 * list shows; then the filter field, a new group, the way back to the view the sidebar starts with,
 * and the page of every Session. The menu opens beside the button, or under it when the window has
 * no room beside.
 */
const props = defineProps<{ filtering: boolean }>()
const emit = defineEmits<{ filter: []; newGroup: []; viewAll: [] }>()
const { t } = useI18n()
const ui = useUiStore()
const sessions = useSessionsStore()
const id = useId()
const workspaceCwds = computed(() => sessions.workspaces.map((workspace) => workspace.cwd))
const button = ref<HTMLButtonElement>()
const menu = ref<HTMLDialogElement>()
const expanded = ref(false)
const beside = ref(true)
const frame = ref({ left: 0, top: 0 })
const { submenu, submenuTop, inline, openSubmenu, hover, keepSubmenu, items, onKey, onCancel, reset } = useSubmenus<Submenu>({ menu, left: () => frame.value.left, top: () => frame.value.top, setTop: (top) => { frame.value.top = top }, id, width: SUBMENU_WIDTH })
/** The view the sidebar starts with: by folder, latest activity first, folders in their own order, empty ones shown, members not. */
const isDefault = computed(() => ui.sidebarGroupBy === "project" && ui.sidebarSortBy === "recency" && ui.workspaceOrder.length === 0 && ui.sidebarShowEmpty && !ui.sidebarShowMembers)

async function open(): Promise<void> {
  const element = menu.value
  const anchor = button.value?.getBoundingClientRect()
  if (!element || !anchor) return
  reset()
  // Beside the button's group, so the buttons next to it stay in view.
  const right = button.value?.parentElement?.getBoundingClientRect().right ?? anchor.right
  beside.value = right + GAP + MENU_WIDTH <= window.innerWidth - MARGIN
  frame.value = beside.value
    ? { left: right + GAP, top: anchor.top }
    : { left: Math.max(MARGIN, Math.min(anchor.right - MENU_WIDTH, window.innerWidth - MENU_WIDTH - MARGIN)), top: anchor.bottom + GAP }
  if (!element.open) element.showModal()
  expanded.value = true
  if (typeof window !== "undefined") window.addEventListener?.("resize", onResize)
  await nextTick()
  if (!element.open) return
  const first = items(element)[0]
  // Beside the button, the first item is level with it.
  if (beside.value && first) frame.value.top = anchor.top + (anchor.height || 0) / 2 - (element.clientTop || 0) - (first.offsetTop || 0) - (first.offsetHeight || 0) / 2
  frame.value.top = Math.max(MARGIN, Math.min(frame.value.top, window.innerHeight - element.offsetHeight - MARGIN))
  first?.focus()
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

/** A choice closes the menu, as the menu's other items do. */
function act(run: () => void): void {
  close()
  run()
}

function restore(): void {
  ui.sidebarGroupBy = "project"
  ui.sidebarSortBy = "recency"
  ui.workspaceOrder = []
  ui.sidebarShowEmpty = true
  ui.sidebarShowMembers = false
}

onBeforeUnmount(close)
</script>

<template>
  <button
    ref="button"
    type="button"
    class="ui-icon-button view-trigger"
    data-variant="ghost"
    data-size="xs"
    :data-active="!isDefault || props.filtering || undefined"
    :aria-label="t('sidebar.view')"
    aria-haspopup="dialog"
    :aria-expanded="expanded"
    v-tooltip="t('sidebar.view')"
    @click.stop="open"
  >
    <ListFilter aria-hidden="true" />
  </button>
  <dialog
    ref="menu"
    class="view-menu ui-popover"
    :data-inline-open="inline && submenu !== undefined || undefined"
    :data-side="beside ? 'right' : 'below'"
    :style="{ left: `${frame.left}px`, top: `${frame.top}px` }"
    :aria-label="t('sidebar.view')"
    @cancel="onCancel"
    @close="onClosed"
    @keydown="onKey"
    @click.stop="onClick"
    @contextmenu.prevent.stop="$event.target === menu && close()"
  >
    <button
      type="button"
      class="ui-menu-item"
      aria-haspopup="menu"
      :aria-expanded="submenu === 'group'"
      :aria-controls="submenu === 'group' ? `${id}-group` : undefined"
      :data-highlighted="submenu === 'group' ? '' : undefined"
      data-submenu="group"
      @mouseenter="hover('group', $event.currentTarget as HTMLElement)"
      @click="openSubmenu('group', $event.currentTarget as HTMLElement, true)"
    >
      <span>{{ t("sidebar.groupBy") }}</span><span class="view-menu-value">{{ t(`sidebar.group.${ui.sidebarGroupBy}`) }}</span><ChevronRight aria-hidden="true" />
    </button>
    <div
      v-if="submenu === 'group'"
      :id="`${id}-group`"
      data-panel
      class="view-submenu ui-popover"
      :data-inline="inline || undefined"
      role="menu"
      :aria-label="t('sidebar.groupBy')"
      :style="inline ? undefined : { top: `${submenuTop}px` }"
      @mouseenter="keepSubmenu"
    >
      <button v-for="group in GROUPS" :key="group" type="button" role="menuitemradio" class="ui-menu-item" :aria-checked="ui.sidebarGroupBy === group" @click="act(() => ui.sidebarGroupBy = group)">
        <span>{{ t(`sidebar.group.${group}`) }}</span><Check v-if="ui.sidebarGroupBy === group" class="ui-menu-check" aria-hidden="true" />
      </button>
    </div>
    <button
      type="button"
      class="ui-menu-item"
      aria-haspopup="menu"
      :aria-expanded="submenu === 'sort'"
      :aria-controls="submenu === 'sort' ? `${id}-sort` : undefined"
      :data-highlighted="submenu === 'sort' ? '' : undefined"
      data-submenu="sort"
      @mouseenter="hover('sort', $event.currentTarget as HTMLElement)"
      @click="openSubmenu('sort', $event.currentTarget as HTMLElement, true)"
    >
      <span>{{ t("sidebar.sortBy") }}</span><span class="view-menu-value">{{ t(`sidebar.sort.${ui.sidebarSortBy}`) }}</span><ChevronRight aria-hidden="true" />
    </button>
    <div
      v-if="submenu === 'sort'"
      :id="`${id}-sort`"
      data-panel
      class="view-submenu ui-popover"
      :data-inline="inline || undefined"
      role="menu"
      :aria-label="t('sidebar.sortBy')"
      :style="inline ? undefined : { top: `${submenuTop}px` }"
      @mouseenter="keepSubmenu"
    >
      <button v-for="sort in SORTS" :key="sort" type="button" role="menuitemradio" class="ui-menu-item" :aria-checked="ui.sidebarSortBy === sort" @click="act(() => ui.sidebarSortBy = sort)">
        <span>{{ t(`sidebar.sort.${sort}`) }}</span><Check v-if="ui.sidebarSortBy === sort" class="ui-menu-check" aria-hidden="true" />
      </button>
    </div>
    <button
      type="button"
      class="ui-menu-item"
      aria-haspopup="menu"
      :aria-expanded="submenu === 'show'"
      :aria-controls="submenu === 'show' ? `${id}-show` : undefined"
      :data-highlighted="submenu === 'show' ? '' : undefined"
      data-submenu="show"
      @mouseenter="hover('show', $event.currentTarget as HTMLElement)"
      @click="openSubmenu('show', $event.currentTarget as HTMLElement, true)"
    >
      <span>{{ t("sidebar.show") }}</span><ChevronRight aria-hidden="true" />
    </button>
    <div
      v-if="submenu === 'show'"
      :id="`${id}-show`"
      data-panel
      class="view-submenu ui-popover"
      :data-inline="inline || undefined"
      role="menu"
      :aria-label="t('sidebar.show')"
      :style="inline ? undefined : { top: `${submenuTop}px` }"
      @mouseenter="keepSubmenu"
    >
      <button type="button" role="menuitemcheckbox" class="ui-menu-item" :aria-checked="ui.sidebarShowEmpty" @click="act(() => ui.sidebarShowEmpty = !ui.sidebarShowEmpty)">
        <span>{{ t("sidebar.showEmpty") }}</span><Check v-if="ui.sidebarShowEmpty" class="ui-menu-check" aria-hidden="true" />
      </button>
      <button type="button" role="menuitemcheckbox" class="ui-menu-item" :aria-checked="ui.sidebarShowMembers" @click="act(() => ui.sidebarShowMembers = !ui.sidebarShowMembers)">
        <span>{{ t("sidebar.showMembers") }}</span><Check v-if="ui.sidebarShowMembers" class="ui-menu-check" aria-hidden="true" />
      </button>
    </div>
    <button type="button" class="ui-menu-item" :disabled="workspaceCwds.length === 0" @mouseenter="hover()" @click="act(() => ui.setAllWorkspacesExpanded(workspaceCwds, true))">
      <ChevronsUpDown aria-hidden="true" /><span>{{ t("sidebar.expandAllWorkspaces") }}</span>
    </button>
    <button type="button" class="ui-menu-item" :disabled="workspaceCwds.length === 0" @mouseenter="hover()" @click="act(() => ui.setAllWorkspacesExpanded(workspaceCwds, false))">
      <ChevronsDownUp aria-hidden="true" /><span>{{ t("sidebar.collapseAllWorkspaces") }}</span>
    </button>
    <hr class="ui-menu-separator">
    <button type="button" class="ui-menu-item" role="menuitemcheckbox" :aria-checked="props.filtering" @mouseenter="hover()" @click="act(() => emit('filter'))">
      <span>{{ t("sidebar.filter") }}</span><Check v-if="props.filtering" class="ui-menu-check" aria-hidden="true" />
    </button>
    <button type="button" class="ui-menu-item" @mouseenter="hover()" @click="act(() => emit('newGroup'))">
      <span>{{ t("group.create") }}</span>
    </button>
    <hr class="ui-menu-separator">
    <button type="button" class="ui-menu-item" :disabled="isDefault" @mouseenter="hover()" @click="act(restore)">
      <span>{{ t("sidebar.restoreView") }}</span>
    </button>
    <hr class="ui-menu-separator">
    <button type="button" class="ui-menu-item" @mouseenter="hover()" @click="act(() => emit('viewAll'))">
      <span>{{ t("sidebar.viewAll") }}</span>
    </button>
  </dialog>
</template>

<style scoped>
.view-trigger { color: var(--muted-foreground); }
.view-trigger:is(:hover, [aria-expanded="true"]) { color: var(--foreground); }
.view-trigger[data-active] { color: var(--primary-ink); }
/* The submenus sit beside the menu but inside its dialog, the only part of the page a modal dialog leaves clickable. */
.view-menu { position: fixed; width: 220px; max-width: calc(100vw - 16px); margin: 0; overflow: visible; transform-origin: top left; }
.view-menu[data-side="right"] { --popover-enter-x: -5px; --popover-enter-y: 0; }
.view-menu[data-inline-open] { max-height: calc(100dvh - 16px); overflow-y: auto; overscroll-behavior: contain; }
.view-menu[data-side="below"] { transform-origin: top right; }
.view-menu::backdrop { background: transparent; }
.view-menu-value { flex: none; color: var(--muted-foreground); font-size: var(--text-sm); white-space: nowrap; }
.view-submenu { position: absolute; left: calc(100% + 4px); width: 168px; max-height: calc(100dvh - 16px); overflow-y: auto; overscroll-behavior: contain; transform-origin: top left; --popover-enter-x: -5px; --popover-enter-y: 0; }
.view-submenu[data-inline] { position: static; width: auto; margin: 0 0 var(--space-1) var(--space-5); border: 0; box-shadow: none; padding: 0; --popover-enter-x: 0; --popover-enter-y: -4px; animation: ui-reveal-in var(--duration-hover) var(--ease-out) both; }
@media (prefers-reduced-motion: reduce) {
  .view-submenu[data-inline] { animation: none; }
}
</style>
