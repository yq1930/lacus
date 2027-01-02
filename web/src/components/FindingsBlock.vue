<script setup lang="ts">
import { computed, inject, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { Copy, Crosshair, LoaderCircle, MessageSquarePlus, SearchCheck, Wrench } from "lucide-vue-next"
import { copyText } from "../clipboard"
import { useSecretMask } from "../secret-mask"
import { LINK_CONTEXT } from "./link-context"
import { QUICK_REPLY } from "../quick-replies"
import { findingHref, findingWhere, parseFindings, type Finding, type Severity } from "../review-findings"
import { useFilesStore } from "../stores/files"
import { usePanesStore } from "../stores/panes"
import { useToastStore } from "../stores/toast"
import { useUiStore } from "../stores/ui"

/**
 * A reply's ```findings block, which markstream hands here in place of its code
 * block: what a code review found, as one card per finding with its severity,
 * its location as a link that opens the file at the line (ChatMarkdown handles
 * the click like any link of the reply), what goes wrong and the fix. On the
 * Session's latest reply, while the user may answer it, the user ticks the
 * findings to fix, every confirmed one at first, and one button asks the model
 * to fix them. While the block streams, a line saying the findings are being
 * written; a block that holds no findings stays code.
 */
defineOptions({ inheritAttrs: false })
const props = defineProps<{ node: { code?: string; raw?: string; loading?: boolean }; loading?: boolean }>()

const { t } = useI18n()
const mask = useSecretMask()
const toast = useToastStore()
const files = useFilesStore()
const panes = usePanesStore()
const ui = useUiStore()
const reply = inject(QUICK_REPLY, undefined)
const link = inject(LINK_CONTEXT, undefined)
const context = computed(() => link?.value)

/** How a severity's badge reads: the two worst in the danger colour, critical filled. */
const TONES: Record<Severity, string | undefined> = { critical: "danger", high: "danger", medium: "warning", low: undefined }

const code = computed(() => (props.node.code ?? "").trim())
const streaming = computed(() => props.loading === true || props.node.loading === true)
const findings = computed(() => streaming.value ? undefined : parseFindings(code.value))
const send = computed(() => reply?.value)
/** The findings ticked to fix, by index. */
const chosen = ref(new Set<number>())
const sending = ref(false)
const copying = ref(false)
const activeSeverities = ref<Set<Severity>>(new Set())
const SEVERITY_ORDER: readonly Severity[] = ["critical", "high", "medium", "low"]
const severityCounts = computed(() => {
  const counts: Partial<Record<Severity, number>> = {}
  for (const finding of findings.value ?? []) {
    if (finding.severity !== undefined) counts[finding.severity] = (counts[finding.severity] ?? 0) + 1
  }
  return counts
})
const severityKeys = computed(() => SEVERITY_ORDER.filter((key) => (severityCounts.value[key] ?? 0) > 0))
const showSeverityFilter = computed(() => (findings.value?.length ?? 0) >= 4 && severityKeys.value.length >= 2)
const showCriticalHigh = computed(() => (severityCounts.value.critical ?? 0) > 0 && (severityCounts.value.high ?? 0) > 0)
const criticalHighActive = computed(() => activeSeverities.value.size === 2 && activeSeverities.value.has("critical") && activeSeverities.value.has("high"))
const visibleFindings = computed(() => (findings.value ?? []).flatMap((finding, index) => activeSeverities.value.size === 0 || (finding.severity !== undefined && activeSeverities.value.has(finding.severity)) ? [{ finding, index }] : []))
const visibleChosen = computed(() => visibleFindings.value.filter((item) => chosen.value.has(item.index)))
const visibleIndexSet = computed(() => new Set(visibleFindings.value.map((item) => item.index)))
const hiddenChosen = computed(() => (findings.value ?? []).reduce((count, _, index) => chosen.value.has(index) && !visibleIndexSet.value.has(index) ? count + 1 : count, 0))

watch(() => findings.value?.map((finding) => finding.unsure).join(), () => {
  chosen.value = new Set((findings.value ?? []).flatMap((finding, index) => finding.unsure ? [] : [index]))
}, { immediate: true })
watch(severityKeys, (keys) => {
  const next = new Set([...activeSeverities.value].filter((key) => keys.includes(key)))
  if (next.size !== activeSeverities.value.size) activeSeverities.value = next
})
watch(showSeverityFilter, (show) => { if (!show) activeSeverities.value = new Set() })

const all = computed(() => findings.value !== undefined && chosen.value.size === findings.value.length)
const visibleAll = computed(() => visibleFindings.value.length > 0 && visibleChosen.value.length === visibleFindings.value.length)
const visibleIndeterminate = computed(() => visibleChosen.value.length > 0 && !visibleAll.value)
const copyTargets = computed(() => {
  const list = findings.value ?? []
  if (activeSeverities.value.size > 0) return (visibleChosen.value.length > 0 ? visibleChosen.value : visibleFindings.value).map((item) => item.finding)
  return send.value !== undefined && chosen.value.size > 0 ? list.filter((_, index) => chosen.value.has(index)) : list
})
const copyLabel = computed(() => activeSeverities.value.size > 0
  ? t("findings.copyChecklistCount", { count: copyTargets.value.length }, copyTargets.value.length)
  : t("findings.copyChecklist"))

function toggle(index: number): void {
  const next = new Set(chosen.value)
  if (!next.delete(index)) next.add(index)
  chosen.value = next
}

function toggleAll(): void {
  const next = new Set(chosen.value)
  if (visibleAll.value) for (const item of visibleFindings.value) next.delete(item.index)
  else for (const item of visibleFindings.value) next.add(item.index)
  chosen.value = next
}

function toggleSeverity(key: Severity): void {
  const next = new Set(activeSeverities.value)
  if (next.has(key)) next.delete(key)
  else next.add(key)
  activeSeverities.value = next
}

function severityActive(key: Severity): boolean {
  return activeSeverities.value.has(key)
}

function toggleCriticalHigh(): void {
  activeSeverities.value = criticalHighActive.value ? new Set() : new Set<Severity>(["critical", "high"])
}

function checklist(list: readonly Finding[]): string {
  return list.map((finding) => {
    const mark = finding.severity
    const where = findingWhere(finding)
    const head = mark === undefined ? finding.title : `[${mark}] ${finding.title}`
    return where === undefined ? `- ${head}` : `- ${head} (${where})`
  }).join("\n")
}

async function copyChecklist(): Promise<void> {
  const list = findings.value
  const picked = copyTargets.value
  if (list === undefined || list.length === 0 || picked.length === 0 || copying.value) return
  copying.value = true
  try {
    await copyText(mask.value(checklist(picked)))
    toast.push({ tone: "success", title: t("findings.checklistCopied") })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  } finally {
    copying.value = false
  }
}

function severity(finding: Finding): string | undefined {
  return finding.severity === undefined ? undefined : t(`findings.severity.${finding.severity}`)
}

/** The message that asks for the ticked findings, each on its line with its severity and location. */
function request(picked: readonly Finding[], every: boolean): string {
  const lines = picked.map((finding) => {
    const where = findingWhere(finding)
    const mark = severity(finding)
    return `- ${mark === undefined ? "" : `[${mark}] `}${where === undefined ? finding.title : t("findings.item", { title: finding.title, where })}`
  })
  return `${t(every ? "findings.fixAllRequest" : "findings.fixRequest", { count: picked.length }, picked.length)}\n${lines.join("\n")}`
}

async function fix(): Promise<void> {
  const submit = send.value
  const list = findings.value
  if (submit === undefined || list === undefined || sending.value || visibleChosen.value.length === 0) return
  const picked = visibleChosen.value.map((item) => item.finding)
  sending.value = true
  try {
    await submit(request(picked, picked.length === list.length))
  } catch (cause) {
    toast.push({ tone: "danger", title: t("findings.failed"), description: cause instanceof Error ? cause.message : String(cause) })
  } finally {
    sending.value = false
  }
}

/** Opens the finding's file at its lines, or inserts a focused follow-up in the composer when there is no file. */
async function locate(item: { finding: Finding }): Promise<void> {
  const current = context.value
  const finding = item.finding
  if (current === undefined) return
  if (finding.file !== undefined) {
    const base = current.base.replace(/\/+$/, "")
    const path = /^[/~]|^[A-Za-z]:[\\/]/.test(finding.file) || base === "" ? finding.file : `${base}/${finding.file.replace(/^(\.\/)+/, "")}`
    const lines = finding.line === undefined ? undefined : { line: finding.line, ...(finding.endLine === undefined ? {} : { endLine: finding.endLine }) }
    try {
      if (await files.open(current.sessionId, path, lines, true)) panes.show(current.sessionId, "files")
      else toast.push({ tone: "danger", title: t("terminal.fileNotInWorkspace"), description: path })
    } catch (cause) {
      toast.push({ tone: "danger", title: t("chat.openFailed"), description: cause instanceof Error ? cause.message : String(cause) })
    }
    return
  }
  const where = findingWhere(finding)
  const title = where === undefined ? finding.title : `${finding.title} (${where})`
  ui.requestComposerInsert(current.sessionId, t("findings.followUpText", { title }))
}
</script>

<template>
  <div v-if="streaming" class="findings-pending" role="status">
    <LoaderCircle class="is-spinning" aria-hidden="true" />
    <span>{{ t("findings.writing") }}</span>
  </div>
  <pre v-else-if="findings === undefined" class="findings-code"><code>{{ code }}</code></pre>
  <section v-else class="findings" :aria-label="t('findings.label')">
    <header class="findings-head">
      <input
        v-if="send !== undefined && findings.length > 1"
        class="ui-check"
        type="checkbox"
        :checked="visibleAll"
        :indeterminate="visibleIndeterminate"
        :disabled="sending"
        :aria-label="t('findings.chooseAll')"
        @change="toggleAll"
      >
      <SearchCheck v-else aria-hidden="true" />
      <span>{{ t("findings.label") }}</span>
      <span class="findings-count">{{ t("findings.count", { count: findings.length }, findings.length) }}</span>
      <button type="button" class="ui-icon-button findings-copy" data-variant="ghost" data-size="xs" :disabled="copying" :aria-label="copyLabel" v-tooltip="copyLabel" @click="copyChecklist"><Copy aria-hidden="true" /></button>
    </header>
    <div v-if="showSeverityFilter" class="findings-filters" role="group" :aria-label="t('findings.filter')">
      <button v-if="showCriticalHigh" type="button" class="ui-chip" :aria-pressed="criticalHighActive" @click="toggleCriticalHigh">
        <span class="findings-severity-dot" data-severity="critical" aria-hidden="true" />
        {{ t("findings.filterCriticalHigh") }}<span class="findings-filter-count">{{ (severityCounts.critical ?? 0) + (severityCounts.high ?? 0) }}</span>
      </button>
      <button v-for="key in severityKeys" :key="key" type="button" class="ui-chip" :aria-pressed="severityActive(key)" @click="toggleSeverity(key)">
        <span class="findings-severity-dot" :data-severity="key" aria-hidden="true" />
        {{ t(`findings.severity.${key}`) }}<span class="findings-filter-count">{{ severityCounts[key] }}</span>
      </button>
    </div>
    <ol class="findings-list">
      <li v-for="item in visibleFindings" :key="item.index" class="finding" :data-choosable="send !== undefined || undefined">
        <input
          v-if="send !== undefined"
          class="ui-check finding-check"
          type="checkbox"
          :checked="chosen.has(item.index)"
          :disabled="sending"
          :aria-label="t('findings.choose', { title: item.finding.title })"
          @change="toggle(item.index)"
        >
        <div class="finding-body">
          <div class="finding-head">
            <p class="finding-title">
              <span v-if="item.finding.severity !== undefined" class="ui-badge finding-severity" data-size="sm" :data-tone="TONES[item.finding.severity]" :data-severity="item.finding.severity">{{ severity(item.finding) }}</span>
              <span v-if="item.finding.unsure" class="ui-badge finding-unsure" data-size="sm">{{ t("findings.unsure") }}</span>
              <span class="finding-title-text">{{ item.finding.title }}</span>
            </p>
            <button
              v-if="context?.sessionId !== undefined"
              type="button"
              class="ui-icon-button finding-quick"
              data-variant="ghost"
              data-size="xs"
              :aria-label="item.finding.file !== undefined ? t('findings.locate') : t('findings.askFollowUp')"
              v-tooltip="item.finding.file !== undefined ? t('findings.locate') : t('findings.askFollowUp')"
              @click="locate(item)"
            >
              <Crosshair v-if="item.finding.file !== undefined" aria-hidden="true" />
              <MessageSquarePlus v-else aria-hidden="true" />
            </button>
          </div>
          <a v-if="findingHref(item.finding) !== undefined" class="finding-where" :href="findingHref(item.finding)">{{ findingWhere(item.finding) }}</a>
          <span v-else-if="findingWhere(item.finding) !== undefined" class="finding-where">{{ findingWhere(item.finding) }}</span>
          <p v-if="item.finding.failure !== undefined" class="finding-note"><span class="finding-note-label">{{ t("findings.failure") }}</span>{{ item.finding.failure }}</p>
          <p v-if="item.finding.fix !== undefined" class="finding-note"><span class="finding-note-label">{{ t("findings.fix") }}</span>{{ item.finding.fix }}</p>
        </div>
      </li>
    </ol>
    <footer v-if="send !== undefined" class="findings-actions">
      <button type="button" class="ui-button" data-variant="primary" data-size="sm" :disabled="visibleChosen.length === 0 || sending" :aria-busy="sending" @click="fix">
        <LoaderCircle v-if="sending" class="is-spinning" aria-hidden="true" />
        <Wrench v-else aria-hidden="true" />
        {{ all && hiddenChosen === 0 ? t("findings.fixAll", { count: visibleChosen.length }, visibleChosen.length) : t("findings.fixChosen", { count: visibleChosen.length }, visibleChosen.length) }}
      </button>
      <span v-if="hiddenChosen > 0" class="findings-hint">{{ t("findings.hiddenChosen", { count: hiddenChosen }, hiddenChosen) }}</span>
      <span v-if="visibleChosen.length === 0" class="findings-hint">{{ t("findings.noneChosen") }}</span>
    </footer>
  </section>
</template>

<style scoped>
.findings-pending { display: flex; align-items: center; gap: var(--space-2); min-height: var(--control-lg); margin: var(--space-3) 0; padding: 0 var(--space-3); border: 1px dashed var(--border); border-radius: var(--radius-lg); color: var(--muted-foreground); font-size: var(--text-sm); }
.findings-pending > svg { width: 14px; height: 14px; flex: none; }
.findings-code { max-height: 360px; margin: var(--space-3) 0; overflow: auto; padding: var(--space-3); border-radius: var(--radius-lg); background: var(--muted); font: var(--text-sm)/var(--leading-mono) var(--font-mono); white-space: pre-wrap; overflow-wrap: anywhere; }
.findings { margin: var(--space-3) 0; padding: var(--space-2) 14px; border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--card); box-shadow: var(--shadow-xs); }
.findings-head { display: flex; align-items: center; gap: var(--space-2); min-height: var(--control-sm); color: var(--primary-ink); font-size: var(--text-xs); font-weight: var(--weight-medium); }
.findings-head > svg { width: 14px; height: 14px; flex: none; }
.findings-count { color: var(--muted-foreground); font-weight: var(--weight-regular); }
.findings-copy { margin-left: auto; }
.findings-filters { display: flex; flex-wrap: wrap; gap: var(--space-1); padding: var(--space-1) 0 var(--space-2); }
.findings-filter-count { color: var(--muted-foreground); font-variant-numeric: tabular-nums; }
.findings-filters .ui-chip[aria-pressed="true"] .findings-filter-count { color: inherit; }
.findings-filters .ui-chip[aria-pressed="true"] { border: 1px solid var(--primary); background: var(--primary-soft); color: var(--primary-ink); }
.findings-severity-dot { width: 6px; height: 6px; flex: none; border-radius: 50%; background: var(--muted-foreground); }
.findings-severity-dot[data-severity="critical"] { background: var(--danger); }
.findings-severity-dot[data-severity="high"] { background: var(--danger); }
.findings-severity-dot[data-severity="medium"] { background: var(--warning); }
.findings-severity-dot[data-severity="low"] { background: var(--muted-foreground); }
.findings-list { margin: 0; padding: 0; list-style: none; }
/* A ticked finding's box sits in a column of its own, so the title, location and notes line up beside it. */
.finding { display: grid; grid-template-columns: minmax(0, 1fr); padding: var(--space-2) 0; border-top: 1px solid var(--border); }
.finding[data-choosable] { grid-template-columns: auto minmax(0, 1fr); column-gap: var(--space-2); }
.finding-check { margin-top: 3px; }
.finding-body { display: grid; gap: 2px; min-width: 0; }
.finding-head { display: flex; min-width: 0; align-items: flex-start; gap: var(--space-1); }
.finding-title { margin: 0; color: var(--foreground); font-size: var(--text-sm); font-weight: var(--weight-medium); line-height: var(--leading-snug); overflow-wrap: anywhere; }
.finding-head > .finding-title { min-width: 0; flex: 1; }
.finding-quick { flex: none; margin-top: -2px; }
.finding-title > .ui-badge { margin-right: 6px; vertical-align: middle; }
.finding-severity[data-severity="critical"] { background: var(--danger); color: var(--danger-foreground); }
.finding-where { justify-self: start; max-width: 100%; color: var(--primary-ink); font: var(--text-xs)/var(--leading-snug) var(--font-mono); overflow-wrap: anywhere; text-decoration: none; }
a.finding-where:hover { text-decoration: underline; }
.finding-note { margin: 0; color: var(--fg-2); font-size: var(--text-sm); line-height: var(--leading-snug); white-space: pre-wrap; overflow-wrap: anywhere; }
.finding-note-label { margin-right: 6px; color: var(--muted-foreground); font-size: var(--text-xs); }
.findings-actions { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); padding: var(--space-2) 0 var(--space-1); border-top: 1px solid var(--border); }
.findings-hint { color: var(--muted-foreground); font-size: var(--text-xs); }
</style>
