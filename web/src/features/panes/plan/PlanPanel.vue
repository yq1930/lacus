<script setup lang="ts">
import { computed, defineAsyncComponent, onBeforeUnmount, onDeactivated, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { Check, Copy, ListChecks, MessageSquarePlus } from "lucide-vue-next"
import { copyText } from "../../../clipboard"
import { useSecretMask } from "../../../secret-mask"
import { useChatStore } from "../../../stores/chat"
import { useToastStore } from "../../../stores/toast"
import { useUiStore } from "../../../stores/ui"
import ChatMarkdown from "../../../components/ChatMarkdown.vue"
import { diffLines } from "../../session/transcript/tool-display"
import { extractSymbols, type FileSymbol } from "../files/file-symbols"
import TodoPanel from "./TodoPanel.vue"

const DiffLines = defineAsyncComponent(() => import("../../../components/DiffLines.vue"))

/**
 * The detail panel's plan of a Session's main line: the plan its latest
 * `exit_plan_mode` call submitted, with the operator's decision on it, and
 * the task list Planning keeps.
 */
type PlanState = "awaiting" | "approved" | "revised"
type PlanVersion = { key: string; text: string; state: PlanState }
const props = defineProps<{ sessionId: string }>()
const { t } = useI18n()
const shown = useSecretMask()
const chat = useChatStore()
const toast = useToastStore()
const ui = useUiStore()
const view = computed(() => chat.views[props.sessionId])
const todos = computed(() => view.value?.todos ?? [])
const plans = computed<PlanVersion[]>(() => {
  const found: PlanVersion[] = []
  for (const row of view.value?.structuralRows ?? view.value?.rows ?? []) {
    if (row?.kind !== "tool" || row.name !== "exit_plan_mode" || typeof row.input.plan !== "string") continue
    const state: PlanState = row.result === undefined ? "awaiting" : row.result.approved === true ? "approved" : "revised"
    found.push({ key: row.key, text: row.input.plan, state })
  }
  if (found.length === 0 && view.value?.approvedPlan !== undefined) {
    found.push({ key: "approved-baseline", text: view.value.approvedPlan, state: "approved" })
  }
  return found
})
const selectedKey = ref<string>()
let lastLatestKey: string | undefined
watch(plans, (list) => {
  const latest = list.at(-1)
  if (latest === undefined) {
    selectedKey.value = undefined
    lastLatestKey = undefined
    return
  }
  if (selectedKey.value === undefined || !list.some((entry) => entry.key === selectedKey.value) || selectedKey.value === lastLatestKey) selectedKey.value = latest.key
  lastLatestKey = latest.key
}, { immediate: true })
const plan = computed(() => plans.value.find((entry) => entry.key === selectedKey.value) ?? plans.value.at(-1))
const selectedIndex = computed(() => {
  const current = plan.value
  return current === undefined ? -1 : plans.value.findIndex((entry) => entry.key === current.key)
})
const previousPlan = computed(() => selectedIndex.value > 0 ? plans.value[selectedIndex.value - 1] : undefined)
const viewMode = ref<"plan" | "diff">("plan")
watch(() => props.sessionId, () => { viewMode.value = "plan" })
watch(previousPlan, (prev) => { if (prev === undefined) viewMode.value = "plan" })
const planDiffLines = computed(() => {
  const prev = previousPlan.value
  const current = plan.value
  if (prev === undefined || current === undefined || prev.text === current.text) return []
  return diffLines({ oldText: prev.text, newText: current.text }, undefined)
})
const planDiffStats = computed(() => {
  let added = 0
  let removed = 0
  for (const line of planDiffLines.value) {
    if (line.sign === "+") added++
    else if (line.sign === "-") removed++
  }
  return { added, removed }
})
const headings = computed(() => plan.value === undefined ? [] : extractSymbols(plan.value.text, "plan.md"))
const doneTodos = computed(() => todos.value.filter((todo) => todo.status === "completed").length)
const todoPercent = computed(() => todos.value.length === 0 ? 0 : Math.round(doneTodos.value / todos.value.length * 100))
const planBody = ref<HTMLElement>()
let flashTimer: ReturnType<typeof setTimeout> | undefined

/** Scrolls the plan to a heading and briefly tints it lake blue; reduced-motion keeps the plain jump. */
function jumpToHeading(symbol: FileSymbol, index: number): void {
  const container = planBody.value
  if (container === undefined) return
  const rendered = [...container.querySelectorAll<HTMLElement>("h1, h2, h3")]
  const name = symbol.name.trim()
  const target = rendered[index]?.textContent?.trim() === name
    ? rendered[index]
    : rendered.find((heading) => heading.textContent?.trim() === name) ?? rendered[index]
  if (target === undefined) return
  const reduce = typeof window !== "undefined" && typeof window.matchMedia === "function" && window.matchMedia("(prefers-reduced-motion: reduce)").matches
  target.scrollIntoView?.({ behavior: reduce ? "auto" : "smooth", block: "start" })
  for (const heading of rendered) heading.classList.remove("is-plan-heading-flash")
  target.classList.add("is-plan-heading-flash")
  clearTimeout(flashTimer)
  flashTimer = setTimeout(() => target.classList.remove("is-plan-heading-flash"), 900)
}

function discussPlan(): void {
  if (selectedIndex.value < 0) return
  ui.requestComposerInsert(props.sessionId, t("plan.discussPrompt", { version: selectedIndex.value + 1 }))
}

async function copyPlan(): Promise<void> {
  const text = plan.value?.text
  if (text === undefined) return
  try {
    await copyText(shown.value(text))
    toast.push({ tone: "success", title: t("plan.copied") })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

onDeactivated(() => {
  clearTimeout(flashTimer)
  flashTimer = undefined
})
onBeforeUnmount(() => {
  clearTimeout(flashTimer)
  flashTimer = undefined
})
</script>

<template>
  <div class="plan-panel app-scroll-viewport">
    <p v-if="!plan && todos.length === 0" class="panel-empty">{{ t(view?.planning ? "plan.planning" : "plan.empty") }}</p>
    <article v-if="plan" class="plan-document">
      <header class="plan-document-header">
        <ListChecks :size="14" aria-hidden="true" />
        <strong>{{ t("plan.panel") }}</strong>
        <span class="plan-document-actions">
          <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('plan.discuss')" v-tooltip="t('plan.discuss')" @click="discussPlan">
            <MessageSquarePlus aria-hidden="true" />
          </button>
          <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('plan.copy')" v-tooltip="t('plan.copy')" @click="copyPlan">
            <Copy aria-hidden="true" />
          </button>
          <span class="ui-badge" data-size="sm" :data-tone="plan.state === 'approved' ? 'success' : plan.state === 'awaiting' ? 'warning' : undefined">{{ t(`plan.state.${plan.state}`) }}</span>
        </span>
      </header>
      <div v-if="plans.length >= 2" class="plan-version-bar">
        <div class="plan-versions" role="group" :aria-label="t('plan.versions')">
          <button
            v-for="(entry, index) in plans"
            :key="entry.key"
            type="button"
            class="ui-chip plan-version"
            :aria-pressed="entry.key === plan.key"
            :aria-label="t('plan.versionLabel', { version: index + 1, state: t(`plan.state.${entry.state}`) })"
            v-tooltip="t('plan.versionLabel', { version: index + 1, state: t(`plan.state.${entry.state}`) })"
            @click="selectedKey = entry.key"
          >
            <span>v{{ index + 1 }}</span>
            <Check v-if="entry.state === 'approved'" aria-hidden="true" />
            <span v-if="index === plans.length - 1" class="plan-version-latest">{{ t("plan.latest") }}</span>
          </button>
        </div>
        <div v-if="previousPlan" class="plan-diff-controls">
          <span v-if="planDiffLines.length > 0" class="plan-diff-stats" aria-hidden="true">
            <span v-if="planDiffStats.added > 0" class="is-added">+{{ planDiffStats.added }}</span>
            <span v-if="planDiffStats.removed > 0" class="is-removed">−{{ planDiffStats.removed }}</span>
          </span>
          <div class="ui-segmented plan-view-switch" role="group" :aria-label="t('files.viewMode')">
            <button type="button" :aria-pressed="viewMode === 'plan'" @click="viewMode = 'plan'">{{ t("plan.viewPlan") }}</button>
            <button type="button" :aria-pressed="viewMode === 'diff'" @click="viewMode = 'diff'">{{ t("plan.diffWithPrev", { version: selectedIndex }) }}</button>
          </div>
        </div>
      </div>
      <nav v-if="viewMode === 'plan' && headings.length >= 2" class="plan-toc" :aria-label="t('plan.sections')">
        <button v-for="(heading, index) in headings" :key="`${heading.line}:${index}`" type="button" class="ui-chip plan-toc-chip" :data-depth="heading.depth" :title="heading.name" @click="jumpToHeading(heading, index)">
          <span class="plan-toc-label">{{ heading.name }}</span>
        </button>
      </nav>
      <div ref="planBody" class="plan-body">
        <template v-if="viewMode === 'diff' && previousPlan">
          <DiffLines v-if="planDiffLines.length > 0" :lines="planDiffLines" lang="markdown" numbered view-switch />
          <p v-else class="plan-diff-empty">{{ t("plan.noDiff") }}</p>
        </template>
        <ChatMarkdown v-else :content="plan.text" :final="true" :message-id="`plan-panel-${plan.key}`" />
      </div>
    </article>
    <div v-if="todos.length > 0" class="plan-progress">
      <div class="ui-progress" role="progressbar" :aria-label="t('plan.progress', { done: doneTodos, total: todos.length })" :aria-valuenow="doneTodos" aria-valuemin="0" :aria-valuemax="todos.length">
        <span :style="{ '--value': `${todoPercent}%` }" />
      </div>
      <span class="plan-progress-count">{{ doneTodos }}/{{ todos.length }}</span>
    </div>
    <TodoPanel v-if="todos.length" :session-id="sessionId" :todos="todos" />
  </div>
</template>

<style scoped>
.plan-panel { display: flex; min-width: 0; min-height: 0; flex-direction: column; gap: var(--space-3); padding: var(--space-3); overflow-y: auto; }
.plan-document { flex: none; padding: var(--space-3) var(--space-4); border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--card); }
.plan-document-header { display: flex; align-items: center; gap: var(--space-2); margin-bottom: var(--space-2); font-size: var(--text-sm); }
.plan-document-header > svg { flex: none; color: var(--muted-foreground); }
.plan-document-actions { display: inline-flex; flex: none; align-items: center; gap: var(--space-1); margin-left: auto; }
.plan-version-bar { display: flex; min-width: 0; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: var(--space-2); margin-bottom: var(--space-2); }
.plan-versions { display: flex; min-width: 0; flex-wrap: wrap; align-items: center; gap: var(--space-1); }
.plan-diff-controls { display: inline-flex; flex: none; align-items: center; gap: var(--space-2); margin-left: auto; }
.plan-diff-stats { display: inline-flex; align-items: center; gap: 4px; font-family: var(--font-mono); font-size: var(--text-xs); font-variant-numeric: tabular-nums; }
.plan-diff-stats .is-added { color: var(--success); }
.plan-diff-stats .is-removed { color: var(--danger); }
.plan-view-switch { height: var(--control-xs); padding: 2px; border-radius: var(--control-sm-radius); }
.plan-view-switch > button { height: 20px; padding: 0 var(--space-2); border-radius: var(--control-xs-radius); font-size: var(--text-xs); }
.plan-diff-empty { margin: var(--space-3) 0; color: var(--muted-foreground); font-size: var(--text-sm); text-align: center; }
.plan-version { height: 22px; padding: 0 var(--space-2); font-family: var(--font-mono); font-size: var(--text-xs); }
.plan-version-latest { color: var(--primary-ink); font-family: var(--font-sans); font-size: var(--text-2xs); }
.plan-toc { position: sticky; top: 0; z-index: 1; display: flex; min-width: 0; max-width: 100%; align-items: center; gap: var(--space-1); margin: 0 calc(-1 * var(--space-4)) var(--space-2); padding: var(--space-1) var(--space-4); overflow-x: auto; overscroll-behavior: contain; border-bottom: 1px solid var(--border); background: var(--card); scrollbar-width: none; white-space: nowrap; }
.plan-toc::-webkit-scrollbar { display: none; }
.plan-toc-chip { height: 22px; padding: 0 var(--space-2); font-size: var(--text-xs); }
.plan-toc-chip[data-depth="1"] { padding-left: var(--space-3); }
.plan-toc-chip[data-depth="2"] { padding-left: var(--space-4); }
.plan-toc-label { min-width: 0; max-width: 200px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.plan-body { min-width: 0; }
.plan-body :deep(.is-plan-heading-flash) { border-radius: var(--control-xs-radius); background-color: color-mix(in oklab, var(--primary) 22%, transparent); box-shadow: inset 3px 0 0 var(--primary); animation: plan-heading-flash 900ms var(--ease-out); }
.plan-progress { display: flex; flex: none; align-items: center; gap: var(--space-2); }
.plan-progress .ui-progress { min-width: 0; flex: 1; }
.plan-progress-count { flex: none; color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-xs); font-variant-numeric: tabular-nums; }
@keyframes plan-heading-flash {
  from { background-color: color-mix(in oklab, var(--primary) 22%, transparent); box-shadow: inset 3px 0 0 var(--primary); }
  to { background-color: transparent; box-shadow: inset 3px 0 0 transparent; }
}
@media (prefers-reduced-motion: reduce) {
  .plan-body :deep(.is-plan-heading-flash) { animation: none; }
}
</style>
