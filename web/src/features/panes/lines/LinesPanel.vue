<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref } from "vue"
import { useI18n } from "vue-i18n"
import { Ban, Copy, GitBranch, ListTree, Plus, X } from "lucide-vue-next"
import { copyText } from "../../../clipboard"
import RowActionMenu from "../../../components/RowActionMenu.vue"
import { MAIN_BRANCH } from "../../../rpc/protocol"
import { useSecretMask } from "../../../secret-mask"
import { useChatStore } from "../../../stores/chat"
import { useToastStore } from "../../../stores/toast"
import { usePanesStore } from "../../../stores/panes"
import { useUiStore } from "../../../stores/ui"
import LineConversation from "./LineConversation.vue"
import LinesTree from "./LinesTree.vue"
import { lineName, lineStateTone, shortId } from "./line-state"

const props = defineProps<{ sessionId: string }>()
const { t } = useI18n()
const shown = useSecretMask()
const chat = useChatStore()
const ui = useUiStore()
const panes = usePanesStore()
const toast = useToastStore()
const tablist = ref<HTMLElement>()
const tabMenu = ref<InstanceType<typeof RowActionMenu>>()
const menuTarget = ref<{ branchId: string }>()
let unmounted = false
onBeforeUnmount(() => { unmounted = true })

const view = computed(() => chat.views[props.sessionId])
const tabs = computed(() => panes.lineTabs[props.sessionId] ?? [])
const active = computed(() => panes.activeLine[props.sessionId])
const lineCount = computed(() => view.value?.lines.filter((line) => line.id !== MAIN_BRANCH).length ?? 0)

function line(branchId: string) {
  return view.value?.lines.find((candidate) => candidate.id === branchId)
}

function title(branchId: string): string {
  return shown.value(lineName(t, line(branchId), branchId))
}

function tone(branchId: string): "primary" | "warning" | "danger" | undefined {
  if (view.value?.approvals.some((request) => request.branchId === branchId) === true) return "warning"
  const found = line(branchId)
  return found === undefined ? undefined : lineStateTone(found.state)
}

function busy(branchId: string): boolean {
  const branch = view.value?.branches[branchId]
  return branch?.running === true || view.value?.approvals.some((request) => request.branchId === branchId) === true
}

function showDot(branchId: string): boolean {
  const state = line(branchId)?.state.kind
  return busy(branchId) || state === "ended-itself" || state === "ended-by-operation" || state === "ended-with" || state === "creation-failed"
}

function openLines(): void {
  panes.openLines(props.sessionId)
}

function activate(branchId: string): void {
  chat.ensureLine(props.sessionId, branchId)
  panes.openLine(props.sessionId, branchId)
}

function closeTab(branchId: string): void {
  panes.closeLineTab(props.sessionId, branchId)
}

function closeOtherTabs(branchId: string): void {
  for (const id of [...tabs.value]) {
    if (id !== branchId) panes.closeLineTab(props.sessionId, id)
  }
  activate(branchId)
}

async function copyBranchId(branchId: string): Promise<void> {
  try {
    await copyText(branchId)
    if (!unmounted) toast.push({ tone: "success", title: t("lines.branchIdCopied"), description: shortId(branchId) })
  } catch {
    if (!unmounted) toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

function endBranch(branchId: string): void {
  ui.requestEndLine({ sessionId: props.sessionId, branchId, purpose: title(branchId) })
}

function canEnd(branchId: string): boolean {
  const kind = line(branchId)?.state.kind
  return kind === "working" || kind === "waiting"
}

function openTabMenu(event: MouseEvent, branchId: string): void {
  menuTarget.value = { branchId }
  void tabMenu.value?.open(event)
}

function newLine(): void {
  const at = view.value?.lastTurnEnd
  if (at === undefined) {
    toast.push({ tone: "info", title: t("lines.noFinishedTurn") })
    return
  }
  ui.requestNewLine({ sessionId: props.sessionId, parentBranchId: MAIN_BRANCH, at, text: "" })
}

function onKeydown(event: KeyboardEvent): void {
  if (event.defaultPrevented || event.isComposing || event.keyCode === 229 || event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) return
  if (event.key !== "ArrowLeft" && event.key !== "ArrowRight" && event.key !== "Home" && event.key !== "End") return
  if (typeof Element !== "undefined" && event.target instanceof Element && event.target.closest(".lines-tab-close") !== null) return
  const order = [undefined, ...tabs.value]
  const index = order.findIndex((id) => id === active.value)
  const next = event.key === "Home"
    ? order[0]
    : event.key === "End"
      ? order[order.length - 1]
      : order[(index + (event.key === "ArrowRight" ? 1 : -1) + order.length) % order.length]
  event.preventDefault?.()
  if (next === undefined) openLines()
  else activate(next)
  void nextTick(() => {
    const element = tablist.value
    if (element === undefined || typeof element.querySelector !== "function") return
    element.querySelector<HTMLElement>('[role="tab"][aria-selected="true"]')?.focus?.()
  })
}
</script>

<template>
  <div class="lines-panel" role="region" :aria-label="t('lines.panelAria')">
    <RowActionMenu ref="tabMenu" :label="t('lines.tabActions', { name: menuTarget === undefined ? '' : title(menuTarget.branchId) })">
      <template #trigger />
      <template v-if="menuTarget">
        <button type="button" class="ui-menu-item" @click="closeTab(menuTarget.branchId)"><X aria-hidden="true" />{{ t("lines.closeTabAction") }}</button>
        <button type="button" class="ui-menu-item" @click="closeOtherTabs(menuTarget.branchId)"><X aria-hidden="true" />{{ t("lines.closeOtherTabs") }}</button>
        <button type="button" class="ui-menu-item" @click="copyBranchId(menuTarget.branchId)"><Copy aria-hidden="true" />{{ t("lines.copyBranchId") }}</button>
        <template v-if="canEnd(menuTarget.branchId)">
          <hr class="ui-menu-separator">
          <button type="button" class="ui-menu-item" data-tone="danger" @click="endBranch(menuTarget.branchId)"><Ban aria-hidden="true" />{{ t("lines.endBranch") }}</button>
        </template>
      </template>
    </RowActionMenu>
    <header class="lines-tabs">
      <div ref="tablist" class="lines-tablist" role="tablist" :aria-label="t('lines.title')" @keydown="onKeydown">
        <button
          type="button"
          class="lines-tab"
          role="tab"
          :aria-selected="active === undefined"
          :tabindex="active === undefined ? 0 : -1"
          :class="{ 'is-active': active === undefined }"
          @click="openLines"
        >
          <ListTree :size="14" aria-hidden="true" />
          <span class="lines-tab-title">{{ t("lines.title") }}</span>
          <span v-if="lineCount > 0" class="ui-badge" data-size="sm">{{ lineCount }}</span>
        </button>
        <div v-for="branchId in tabs" :key="branchId" class="lines-tab-wrap" :class="{ 'is-active': active === branchId }" @contextmenu.prevent="openTabMenu($event, branchId)">
          <button type="button" class="lines-tab" role="tab" :aria-selected="active === branchId" :tabindex="active === branchId ? 0 : -1" @mousedown.middle.prevent @auxclick.middle.prevent="closeTab(branchId)" @click="activate(branchId)">
            <GitBranch :size="14" aria-hidden="true" :class="{ 'is-running': busy(branchId) }" />
            <span class="lines-tab-title">{{ title(branchId) }}</span>
            <span class="lines-tab-id">{{ shortId(branchId) }}</span>
            <span v-if="showDot(branchId)" class="lines-tab-dot" :data-tone="tone(branchId)" aria-hidden="true" />
          </button>
          <button type="button" class="lines-tab-close" :aria-label="t('lines.closeTab')" @click.stop="closeTab(branchId)">
            <X :size="12" aria-hidden="true" />
          </button>
        </div>
      </div>
      <div class="lines-tab-actions">
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('lines.newLine')" v-tooltip="t('lines.newLine')" @click="newLine">
          <Plus aria-hidden="true" />
        </button>
      </div>
    </header>

    <div class="lines-body">
      <div v-if="!view || view.status === 'loading'" class="lines-loading" role="status">{{ t("common.loading") }}</div>
      <LinesTree v-else-if="active === undefined" :session-id="sessionId" />
      <LineConversation v-else :key="active" :session-id="sessionId" :branch-id="active" />
    </div>
  </div>
</template>

<style scoped>
.lines-panel { display: flex; min-width: 0; min-height: 0; flex-direction: column; background: var(--background); }
.lines-tabs { display: flex; min-width: 0; height: 40px; flex: none; align-items: center; gap: var(--space-1); padding: 0 var(--space-2) 0 var(--space-3); border-bottom: 1px solid var(--border); }
.lines-tablist { display: flex; min-width: 0; flex: 1; align-items: center; gap: 2px; overflow-x: auto; scrollbar-width: none; }
.lines-tablist::-webkit-scrollbar { display: none; }
.lines-tab-wrap { display: flex; min-width: 0; align-items: center; border-radius: var(--control-sm-radius); transition: background-color var(--duration-hover) ease; }
.lines-tab-wrap.is-active, .lines-tab.is-active { background: var(--hover); }
.lines-tab { display: flex; min-width: 0; height: 28px; align-items: center; justify-content: center; gap: 6px; padding: 0 var(--space-2); border: 0; border-radius: var(--control-sm-radius); background: transparent; color: var(--muted-foreground); font: inherit; font-size: var(--text-sm); line-height: 1.2; white-space: nowrap; cursor: pointer; transition: background-color var(--duration-hover) ease, color var(--duration-hover) ease; }
.lines-tab-wrap > .lines-tab { padding-right: var(--space-1); }
.lines-tab:hover, .lines-tab.is-active { color: var(--foreground); }
.lines-tab:focus-visible, .lines-tab-close:focus-visible { outline: none; box-shadow: inset 0 0 0 2px var(--ring); }
.lines-tab > svg { flex: none; color: var(--muted-foreground); }
.lines-tab > svg.is-running { color: var(--primary); }
.lines-tab-title { max-width: 150px; overflow: hidden; text-overflow: ellipsis; }
.lines-tab-id { color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-2xs); }
.lines-tab-dot { width: 6px; height: 6px; flex: none; border-radius: 50%; background: var(--warning); }
.lines-tab-dot[data-tone="primary"] { background: var(--primary); }
.lines-tab-dot[data-tone="danger"] { background: var(--danger); }
.lines-tab-close { display: grid; width: 22px; height: 22px; flex: none; place-items: center; margin-right: 3px; border: 0; border-radius: var(--control-xs-radius); background: transparent; color: var(--muted-foreground); cursor: pointer; transition: background-color var(--duration-hover) ease, color var(--duration-hover) ease; }
.lines-tab-close:hover { background: var(--hover); color: var(--foreground); }
.lines-tab-actions { display: flex; flex: none; align-items: center; gap: 1px; }
.lines-body { display: flex; min-width: 0; min-height: 0; flex: 1; flex-direction: column; }
.lines-loading { display: flex; flex: 1; align-items: center; justify-content: center; color: var(--muted-foreground); font-size: var(--text-sm); }
@media (prefers-reduced-motion: reduce) {
  .lines-tab-wrap, .lines-tab, .lines-tab-close { transition: none; }
}
</style>
