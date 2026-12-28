<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from "vue"
import { useRoute, useRouter } from "vue-router"
import { useI18n } from "vue-i18n"
import { ChevronRight, CircleGauge } from "lucide-vue-next"
import { settingsMessages } from "../../i18n/settings"
import { readUsage, type AccountUsage } from "../../rpc/management"
import { useAccountStore } from "../../stores/account"
import { useChatStore } from "../../stores/chat"
import { useConnectionStore } from "../../stores/connection"
import { useUiStore } from "../../stores/ui"
import { formatTokens } from "../session/composer/usage-format"
import { messageFrom } from "../settings/context"
import { usageMeters, type Meter } from "../settings/plan"
import SessionUsageReport from "./SessionUsageReport.vue"

const WIDTH = 320
const GAP = 6
const MARGIN = 8

/**
 * The usage button beside the sidebar's account chip and its popover, as Claude Code desktop's: the
 * signed-in account's plan usage, then the model usage of the Session on screen, and a link to the
 * Usage page.
 */
const props = defineProps<{ sessionId?: string }>()
const emit = defineEmits<{ navigate: [] }>()
const { t } = useI18n()
const { t: settingsText, locale } = useI18n({ messages: settingsMessages })
const router = useRouter()
const route = useRoute()
const account = useAccountStore()
const chat = useChatStore()
const connection = useConnectionStore()
const ui = useUiStore()
const trigger = ref<HTMLButtonElement>()
const dialog = ref<HTMLDialogElement>()
const shown = ref(false)
const frame = ref({ left: 0, bottom: 0, width: WIDTH, maxHeight: 0 })
const plan = ref<AccountUsage>()
const planError = ref("")
const planLoading = ref(false)
let generation = 0

/** A build with an account provider has a plan to show, or to sign in for. */
const hasPlan = computed(() => account.providerId !== undefined)
const signedIn = computed(() => account.name !== undefined)
const statsShown = computed(() => signedIn.value || connection.supports("session.stats"))
const sessionShown = computed(() => props.sessionId !== undefined && chat.views[props.sessionId]?.methods.includes("session.usage.report") === true)
const heading = computed(() => {
  if (!signedIn.value) return t("usage.title")
  const name = plan.value?.plan?.name ?? account.plan
  return name ? `${t("usage.plan")} · ${name}` : t("usage.plan")
})

/** A meter as Claude Code's: its share and a bar where the plan caps it, else what was used; and when it resets. */
type Row = { id: string; label: string; value: string; ratio?: number; resets?: string; detail?: string }
const meters = computed<Row[]>(() => plan.value === undefined ? [] : usageMeters(plan.value, {
  credits: settingsText("credits"),
  hours: (n) => settingsText("windowHours", { n }),
  days: (n) => settingsText("windowDays", { n }),
}).map(row))

function amount(value: number, unit: string | undefined): string {
  return unit === "tokens" ? `${formatTokens(value)} tokens` : `${value.toLocaleString(locale.value)}${unit ? ` ${unit}` : ""}`
}

function row(meter: Meter): Row {
  const capped = !meter.unlimited && meter.used !== undefined && meter.total !== undefined && meter.total > 0
  const ratio = capped ? Math.min(1, meter.used! / meter.total!) : undefined
  const value = meter.unlimited ? settingsText("unlimited")
    : ratio !== undefined ? `${Math.round(ratio * 100)}%`
      : meter.used !== undefined ? amount(meter.used, meter.unit) : "—"
  const detail = capped ? `${amount(meter.used!, meter.unit)} / ${amount(meter.total!, meter.unit)}` : undefined
  return { id: meter.id, label: meter.label, value, ratio, resets: meter.expires === undefined ? undefined : resetAt(meter.expires), detail }
}

/** `13:50 重置` today, `12月18日 16:00 重置` after. */
function resetAt(iso: string): string | undefined {
  const date = new Date(iso)
  if (Number.isNaN(date.getTime())) return undefined
  const today = new Date().toDateString() === date.toDateString()
  const time = date.toLocaleString(locale.value, today ? { hour: "2-digit", minute: "2-digit" } : { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" })
  return t("usage.resets", { time })
}

async function loadPlan(): Promise<void> {
  const providerId = account.providerId
  const request = ++generation
  planError.value = ""
  if (providerId === undefined || !signedIn.value) {
    plan.value = undefined
    planLoading.value = false
    return
  }
  planLoading.value = true
  plan.value = undefined
  try {
    const value = await connection.client.call("account.usage", { providerId }, readUsage)
    if (request !== generation) return
    plan.value = value
    planError.value = ""
  } catch (cause) {
    if (request === generation) planError.value = messageFrom(cause)
  } finally {
    if (request === generation) planLoading.value = false
  }
}

/** Above the button, its left edge with the account chip's; it grows upward as what it reads arrives. */
function place(): void {
  const anchor = trigger.value?.getBoundingClientRect()
  if (anchor === undefined) return
  const footer = trigger.value?.closest<HTMLElement>(".sidebar-footer")
  const start = footer ? footer.getBoundingClientRect().left + (parseFloat(getComputedStyle(footer).paddingLeft) || 0) : anchor.left
  const width = Math.min(WIDTH, window.innerWidth - 2 * MARGIN)
  frame.value = {
    left: Math.max(MARGIN, Math.min(start, window.innerWidth - width - MARGIN)),
    bottom: Math.max(MARGIN, window.innerHeight - anchor.top + GAP),
    width,
    maxHeight: Math.max(160, anchor.top - GAP - MARGIN),
  }
}

function open(): void {
  const element = dialog.value
  if (!element || element.open) return
  place()
  shown.value = true
  element.showModal()
  void loadPlan()
}

function close(): void {
  ++generation
  dialog.value?.close()
}

function onClosed(): void {
  ++generation
  shown.value = false
}

/** A Top-5 jump closes the popover and, from another page, opens the Session so the jump lands. */
function onJumped(): void {
  const sessionId = props.sessionId
  close()
  if (sessionId === undefined) return
  if (route.name !== "chat-session" || route.params.sessionId !== sessionId) void router.push({ name: "chat-session", params: { sessionId } })
  emit("navigate")
}

/** A click outside the popover lands on the dialog's backdrop. */
function onClick(event: MouseEvent): void {
  event.stopPropagation()
  const element = dialog.value
  if (!element || event.target !== element) return
  const box = element.getBoundingClientRect()
  if (event.clientX < box.left || event.clientX > box.right || event.clientY < box.top || event.clientY > box.bottom) {
    event.preventDefault()
    close()
  }
}

async function go(name: string, tab?: "app" | "plan"): Promise<void> {
  close()
  if (tab !== undefined) ui.statsTab = tab
  await router.push({ name })
  emit("navigate")
}

function onResize(): void {
  if (shown.value) place()
}
watch(shown, (value) => {
  if (value) window.addEventListener("resize", onResize)
  else window.removeEventListener("resize", onResize)
})
// Signing in or out while it is open reads the plan again.
watch(() => [account.providerId, account.name] as const, () => { if (shown.value) void loadPlan() })
onBeforeUnmount(() => {
  ++generation
  window.removeEventListener("resize", onResize)
  close()
})
</script>

<template>
  <button ref="trigger" type="button" class="ui-icon-button usage-trigger" data-variant="ghost" data-size="md" aria-haspopup="dialog" :aria-expanded="shown" :aria-label="t('usage.title')" v-tooltip="t('usage.title')" @click.stop="open">
    <CircleGauge aria-hidden="true" />
  </button>
  <dialog
    ref="dialog"
    class="usage-popover ui-popover"
    tabindex="-1"
    autofocus
    :aria-label="t('usage.title')"
    :style="{ left: `${frame.left}px`, bottom: `${frame.bottom}px`, width: `${frame.width}px`, maxHeight: `${frame.maxHeight}px` }"
    @close="onClosed"
    @click.stop="onClick"
    @contextmenu.prevent.stop="$event.target === dialog && close()"
  >
    <template v-if="shown">
      <header class="usage-popover-heading">
        <h2>{{ heading }}</h2>
        <button v-if="statsShown" type="button" class="usage-view-all" @click="go('stats', signedIn ? 'plan' : 'app')">{{ t("usage.viewAll") }}<ChevronRight aria-hidden="true" /></button>
      </header>
      <template v-if="hasPlan">
        <p v-if="!signedIn" class="usage-popover-note">
          <span>{{ t("stats.planSignIn") }}</span>
          <button type="button" class="ui-button" data-variant="secondary" data-size="sm" @click="go('settings-account')">{{ settingsText("login") }}</button>
        </p>
        <p v-else-if="planError" class="usage-popover-note" role="alert">{{ planError }}</p>
        <ul v-else-if="meters.length" class="usage-meters">
          <li v-for="meter in meters" :key="meter.id" :title="meter.detail">
            <p class="usage-meter-row"><span>{{ meter.label }}</span><small v-if="meter.resets">{{ meter.resets }}</small><strong>{{ meter.value }}</strong></p>
            <div v-if="meter.ratio !== undefined" class="usage-meter-bar" role="meter" :aria-label="meter.label" aria-valuemin="0" aria-valuemax="100" :aria-valuenow="Math.round(meter.ratio * 100)"><span :style="{ width: `${meter.ratio * 100}%` }" /></div>
          </li>
        </ul>
        <p v-else-if="planLoading" class="usage-popover-note">{{ settingsText("loading") }}</p>
      </template>
      <SessionUsageReport v-if="sessionShown && sessionId" class="usage-popover-session" :data-divided="hasPlan || undefined" :session-id="sessionId" @jumped="onJumped" />
      <p v-else-if="!hasPlan" class="usage-popover-note">{{ t("usage.noSession") }}</p>
    </template>
  </dialog>
</template>

<style scoped>
.usage-trigger { flex: none; color: var(--muted-foreground); }
.usage-trigger[aria-expanded="true"] { background: var(--hover); color: var(--foreground); }
.usage-trigger > svg { width: 16px; height: 16px; }
/* Fixed in the top layer, so the sidebar's clipping does not cut it; it grows upward from its bottom edge. */
.usage-popover { position: fixed; inset: auto; max-width: calc(100vw - 16px); margin: 0; overflow-y: auto; padding: var(--space-3) var(--space-4) var(--space-4); transform-origin: bottom left; --popover-enter-y: 4px; }
.usage-popover:focus { outline: none; }
.usage-popover::backdrop { background: transparent; }
.usage-popover-heading { display: flex; align-items: center; justify-content: space-between; gap: var(--space-2); margin-bottom: var(--space-3); }
.usage-popover-heading h2 { min-width: 0; margin: 0; overflow: hidden; font-size: var(--text-md); font-weight: var(--weight-medium); text-overflow: ellipsis; white-space: nowrap; }
.usage-view-all { display: inline-flex; flex: none; align-items: center; gap: 2px; padding: 2px var(--space-1); border: 0; border-radius: var(--control-xs-radius); background: transparent; color: var(--muted-foreground); font: inherit; font-size: var(--text-sm); line-height: 1.2; cursor: pointer; transition: color var(--duration-hover) ease; }
.usage-view-all:hover { color: var(--foreground); }
.usage-view-all:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.usage-view-all > svg { width: 14px; height: 14px; }
.usage-popover-note { display: flex; align-items: center; justify-content: space-between; gap: var(--space-2); margin: 0; color: var(--muted-foreground); font-size: var(--text-sm); }
.usage-meters { display: grid; gap: var(--space-3); margin: 0; padding: 0; list-style: none; }
.usage-meter-row { display: flex; align-items: baseline; gap: var(--space-2); margin: 0; font-size: var(--text-sm); }
.usage-meter-row > span { min-width: 0; overflow: hidden; color: var(--fg-2); text-overflow: ellipsis; white-space: nowrap; }
.usage-meter-row > small { flex: none; color: var(--muted-foreground); font-size: var(--text-xs); }
.usage-meter-row > strong { flex: none; margin-left: auto; font-weight: var(--weight-medium); font-variant-numeric: tabular-nums; }
.usage-meter-bar { height: 4px; margin-top: 6px; overflow: hidden; border-radius: var(--radius-pill); background: var(--muted); }
.usage-meter-bar > span { display: block; height: 100%; border-radius: inherit; background: var(--primary); transition: width var(--duration-slow) var(--ease-out); }
.usage-popover-session[data-divided] { margin-top: var(--space-4); padding-top: var(--space-3); border-top: 1px solid var(--border); }
@media (prefers-reduced-motion: reduce) {
  .usage-view-all, .usage-meter-bar > span { transition: none; }
}
</style>
