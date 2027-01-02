<script setup lang="ts">
import { computed, onActivated, onBeforeUnmount, onDeactivated, ref, useId, watch } from "vue"
import { RouterLink } from "vue-router"
import { useI18n } from "vue-i18n"
import { Box, Copy, FileDiff, FileText, Files, Fingerprint, Folder, GitBranch, Laptop, ShieldAlert, Sparkles, SquareTerminal, Zap } from "lucide-vue-next"
import { copyText } from "../../../clipboard"
import type { BoostLevelSetting } from "../../../rpc/general-settings"
import type { ModelId, UsagePrice } from "../../../rpc/protocol"
import { readSessionStats } from "../../../rpc/read"
import { useSecretMask } from "../../../secret-mask"
import { useChatStore } from "../../../stores/chat"
import { useConnectionStore } from "../../../stores/connection"
import { useFilesStore } from "../../../stores/files"
import { useGitStore } from "../../../stores/git"
import { useModelsStore } from "../../../stores/models"
import { usePanesStore } from "../../../stores/panes"
import { useSessionsStore, workspaceName } from "../../../stores/sessions"
import { useToastStore } from "../../../stores/toast"
import { useTerminalsStore } from "../../../stores/terminals"
import { useUiStore } from "../../../stores/ui"
import { cacheHitRatio, formatShare, formatTokens, formatUsd } from "../../session/composer/usage-format"
import { computeContextBreakdown, type HeavyContextItem } from "../../sidebar/context-breakdown"
import { currentIntelligenceBoost, editIntelligenceBoost, hydrateIntelligenceBoost, supportsIntelligenceBoost } from "../../settings/intelligence-boost"
import { currentEfficiency, editModelEfficiency, supportsModelEfficiency } from "../../settings/model-efficiency"
import { modelKey, reportCacheSavings, reportCost } from "../../stats/stats"
import { sessionChanges, workspacePath } from "../changes/session-changes"

/**
 * A Session's details, as Claude Code's session panel: where it works and what it has changed.
 * What fills its context window opens from the composer's dial, and its model usage from the
 * usage button at the foot of the sidebar.
 */
const props = defineProps<{ sessionId: string }>()
const { t, locale } = useI18n()
const shown = useSecretMask()
const chat = useChatStore()
const connection = useConnectionStore()
const files = useFilesStore()
const git = useGitStore()
const models = useModelsStore()
const panes = usePanesStore()
const sessions = useSessionsStore()
const toast = useToastStore()
const terminals = useTerminalsStore()
const ui = useUiStore()
const usageHeadingId = useId()
const boostHeadingId = useId()
let unmounted = false
let priceReading = 0
const BOOST_LEVELS: readonly BoostLevelSetting[] = ["off", "balanced", "max"]
const savingBoost = ref(false)
const boostAvailable = computed(() => supportsIntelligenceBoost() && connection.phase === "connected")
const boostLevel = computed<BoostLevelSetting | undefined>(() => currentIntelligenceBoost.value?.level)
watch(boostAvailable, (available) => {
  if (available && currentIntelligenceBoost.value === undefined) void hydrateIntelligenceBoost()
}, { immediate: true })
function boostLevelLabel(level: BoostLevelSetting): string {
  if (level === "off") return t("composer.boostOff")
  if (level === "max") return t("composer.boostMax")
  return t("composer.boostBalanced")
}
const activeBoostFlags = computed(() => {
  const settings = currentIntelligenceBoost.value
  if (settings === undefined || settings.level === "off") return []
  const flags: string[] = []
  if (settings.preCompletionGate !== false) flags.push(t("details.boostFlagGate"))
  if (settings.criticReview !== false) {
    flags.push(settings.criticModel !== undefined
      ? `${t("details.boostFlagCritic")}:${models.nameOf(settings.criticModel)}`
      : settings.toolEnabledCritic !== false
        ? t("details.boostFlagToolCritic")
        : t("details.boostFlagCritic"))
  }
  if (settings.autoEscalation !== false) flags.push(t("details.boostFlagEscalation"))
  if (settings.bestOfN >= 2) flags.push(`Best-of-${settings.bestOfN}`)
  if (settings.smartContextCeiling !== false) flags.push(t("details.boostFlagCeiling"))
  if (settings.modelAwareGuidance !== false) flags.push(t("details.boostFlagGuidance"))
  return flags
})
async function setBoostLevel(level: BoostLevelSetting): Promise<void> {
  if (savingBoost.value || (currentIntelligenceBoost.value !== undefined && level === boostLevel.value) || !boostAvailable.value) return
  savingBoost.value = true
  try {
    await editIntelligenceBoost({ level })
    if (!unmounted) toast.push({ tone: "success", title: t("switcher.optionSet", { setting: t("switcher.intelligenceBoost"), option: boostLevelLabel(level) }) })
  } catch (cause) {
    if (!unmounted) toast.push({ tone: "danger", title: t("composer.boostFailed"), description: message(cause) })
  } finally {
    if (!unmounted) savingBoost.value = false
  }
}

const view = computed(() => chat.views[props.sessionId])
const summary = computed(() => sessions.byId.get(props.sessionId))
const cwd = computed(() => summary.value?.cwd)
const workspace = computed(() => cwd.value === undefined ? undefined : git.linkedMain(cwd.value) ?? cwd.value)
const place = computed(() => cwd.value === undefined ? undefined : git.places[cwd.value])
const branch = computed(() => place.value?.root === undefined ? undefined : place.value.branch ?? t("git.detached"))
const model = computed(() => {
  const id = view.value?.model ?? summary.value?.model
  return id === undefined ? undefined : { id, name: models.nameOf(id), provider: models.providers?.find((provider) => provider.providerId === id.providerId)?.name }
})
const contextUsage = computed(() => view.value?.contextUsage)
const usageReport = computed(() => view.value?.usageReport)
/** The window the meter warns and compacts against: the Session's threshold when it has one. */
const effectiveLimit = computed(() => {
  const usage = contextUsage.value
  if (usage === undefined) return 0
  return usage.thresholdTokens > 0 ? usage.thresholdTokens : usage.contextWindow
})
const contextPercent = computed(() => {
  const usage = contextUsage.value
  const limit = effectiveLimit.value
  if (usage === undefined || limit <= 0) return undefined
  return Math.min(100, Math.max(0, usage.estimatedInputTokens / limit * 100))
})
const contextPercentLabel = computed(() => contextPercent.value === undefined ? "" : `${Math.round(contextPercent.value)}%`)
const contextTone = computed<"primary" | "warning" | "danger">(() => {
  if (contextPercent.value === undefined) return "primary"
  return contextPercent.value >= 90 ? "danger" : contextPercent.value >= 75 ? "warning" : "primary"
})
const contextUsageLabel = computed(() => {
  const usage = contextUsage.value
  if (usage === undefined) return ""
  const base = `${formatTokens(usage.estimatedInputTokens)} / ${formatTokens(usage.contextWindow)}`
  return usage.thresholdTokens > 0 && usage.thresholdTokens < usage.contextWindow
    ? `${base} · ${t("details.compactAt", { threshold: formatTokens(usage.thresholdTokens) })}`
    : base
})
const contextUsageTitle = computed(() => {
  const usage = contextUsage.value
  if (usage === undefined) return ""
  const base = `${Math.round(usage.estimatedInputTokens).toLocaleString(locale.value)} / ${Math.round(usage.contextWindow).toLocaleString(locale.value)}`
  return usage.thresholdTokens > 0 && usage.thresholdTokens < usage.contextWindow
    ? `${base} · ${t("details.compactAt", { threshold: Math.round(usage.thresholdTokens).toLocaleString(locale.value) })}`
    : base
})
const hasReport = computed(() => {
  const report = usageReport.value
  return report !== undefined && (report.calls > 0 || report.totalTokens > 0)
})
const hasUsage = computed(() => contextPercent.value !== undefined || hasReport.value)
const sessionIdle = computed(() => {
  const session = view.value
  return session?.status === "ready" && !session.sessionRunning && !session.running && !session.stopping
})
const canCompact = computed(() => contextPercent.value !== undefined && contextPercent.value >= 70 && sessionIdle.value && view.value?.methods.includes("session.context.compact") === true)
const compacting = ref(false)
const enablingCache = ref(false)
const panelActive = ref(true)
const frozenRows = ref<readonly import("../../../projection").TimelineRow[]>([])
onActivated(() => { panelActive.value = true })
onDeactivated(() => {
  frozenRows.value = view.value?.structuralRows ?? view.value?.rows ?? []
  panelActive.value = false
})
const breakdown = computed(() => computeContextBreakdown(
  panelActive.value ? (view.value?.structuralRows ?? view.value?.rows ?? []) : frozenRows.value,
  { user: t("usage.heavyUser"), assistant: t("usage.heavyAssistant"), thinking: t("usage.thinking") },
  3,
))
const auditStats = computed(() => {
  const rows = panelActive.value ? (view.value?.structuralRows ?? view.value?.rows ?? []) : frozenRows.value
  let gate = 0
  let critic = 0
  let escalation = 0
  let latestKey: string | undefined
  for (const row of rows) {
    if (row.kind !== "intelligence-audit") continue
    if (row.stage === "verification-gate") gate++
    else if (row.stage === "escalation-rescue") escalation++
    else critic++
    latestKey = row.key
  }
  return { gate, critic, escalation, total: gate + critic + escalation, latestKey }
})
const lastAuditSummary = computed(() => {
  const last = view.value?.lastAuditOutcome
  if (last === undefined) return undefined
  const parts: string[] = [
    last.phase === "gate" ? t("details.boostFlagGate") : last.phase === "escalation" ? t("details.boostFlagEscalation") : t("details.boostFlagCritic"),
    last.verdict,
  ]
  if (last.gapsCount !== undefined && last.gapsCount > 0) parts.push(`${last.gapsCount}`)
  if (last.model !== undefined && last.model !== "") parts.push(last.model)
  if (last.toolSteps !== undefined && last.toolSteps > 0) parts.push(`${last.toolSteps} steps`)
  if (last.durationMs !== undefined && last.durationMs > 0) parts.push(`${(last.durationMs / 1000).toFixed(1)}s`)
  return parts.join(" · ")
})
function jumpToLatestAudit(): void {
  const key = auditStats.value.latestKey
  if (key === undefined) return
  ui.requestTranscriptJump(props.sessionId, { key })
}
const compositionSegments = computed(() => {
  const { conversation, tools, thinking, total } = breakdown.value
  if (total <= 0) return []
  return [
    { key: "conversation", label: t("details.compositionConversation"), tokens: conversation, share: conversation / total * 100 },
    { key: "tools", label: t("details.compositionTools"), tokens: tools, share: tools / total * 100 },
    { key: "thinking", label: t("details.compositionThinking"), tokens: thinking, share: thinking / total * 100 },
  ].filter((segment) => segment.tokens > 0)
})
const showCacheSuggestion = computed(() => {
  const report = usageReport.value
  const rate = cacheHit.value
  if (report === undefined || rate === undefined || report.calls < 3 || rate >= 0.4) return false
  return supportsModelEfficiency() && currentEfficiency.value?.cacheRetention !== "extended"
})

function jumpToHeavy(item: HeavyContextItem): void {
  ui.requestTranscriptJump(props.sessionId, { key: item.key, ...(item.sequence === undefined ? {} : { sequence: item.sequence }) })
}

async function enableExtendedCache(): Promise<void> {
  if (enablingCache.value || !supportsModelEfficiency()) return
  enablingCache.value = true
  try {
    await editModelEfficiency({ cacheRetention: "extended" })
    if (!unmounted) toast.push({ tone: "success", title: t("usage.extendedCacheEnabled") })
  } catch (cause) {
    if (!unmounted) toast.push({ tone: "danger", title: t("sidebar.actionFailed"), description: message(cause) })
  } finally {
    if (!unmounted) enablingCache.value = false
  }
}
const prices = ref<Map<string, UsagePrice>>(new Map())
let priceRequestKey = ""

/** The catalog price first; the Session stats fallback map only for models it lacks. */
function priceOf(id: ModelId): UsagePrice | undefined {
  return models.priceOf(id) ?? prices.value.get(modelKey(id))
}

/** The provider/model pairs the Session actually used, from `byModel` or its current model. */
const usedModels = computed<ModelId[]>(() => {
  const report = usageReport.value
  if (report?.byModel !== undefined && report.byModel.length > 0) {
    return [...new Map(report.byModel.map((slice) => [modelKey(slice), { providerId: slice.providerId, modelId: slice.modelId }])).values()]
  }
  const id = model.value?.id
  return id === undefined ? [] : [id]
})
const missingCatalogPrices = computed(() => usedModels.value.filter((id) => models.priceOf(id) === undefined))

async function loadPrices(): Promise<void> {
  const key = missingCatalogPrices.value.map(modelKey).join("|")
  if (key === "" || key === priceRequestKey) return
  if (typeof connection.supports !== "function" || !connection.supports("session.stats")) return
  const client = connection.client
  if (client === undefined || typeof client.call !== "function") return
  priceRequestKey = key
  const reading = ++priceReading
  try {
    const stats = await client.call("session.stats", {}, readSessionStats)
    if (unmounted || reading !== priceReading) return
    const next = new Map<string, UsagePrice>()
    for (const entry of stats.models) if (entry.price !== undefined) next.set(modelKey(entry), entry.price)
    prices.value = next
  } catch {
    priceRequestKey = ""
  }
}
watch(() => props.sessionId, () => { compacting.value = false })
watch([() => props.sessionId, () => connection.phase, () => models.providers, () => models.error, missingCatalogPrices], () => {
  if (connection.phase !== "connected") return
  if (models.available && models.providers === undefined && models.error === "") {
    void models.load()
    return
  }
  if (missingCatalogPrices.value.length > 0) void loadPrices()
}, { immediate: true })
const cacheHit = computed(() => {
  const report = usageReport.value
  return report === undefined ? undefined : cacheHitRatio(report)
})
const cacheHitHighlight = computed(() => cacheHit.value !== undefined && cacheHit.value >= 0.6)
const cacheHitLabel = computed(() => cacheHit.value === undefined ? "—" : formatShare(cacheHit.value))
const totalTokensLabel = computed(() => {
  const report = usageReport.value
  return report === undefined ? "—" : formatTokens(report.totalTokens)
})
function money(value: number): string {
  if (!Number.isFinite(value) || value <= 0) return "—"
  return formatUsd(value, locale.value) ?? "—"
}
const costLabel = computed(() => {
  const report = usageReport.value
  if (report === undefined) return "—"
  const value = reportCost(report, priceOf, model.value?.id)
  return value === undefined ? "—" : money(value)
})
const savingsLabel = computed(() => {
  const report = usageReport.value
  if (report === undefined) return "—"
  const value = reportCacheSavings(report, priceOf, model.value?.id)
  if (value !== undefined) return money(value)
  return report.cacheReadTokens === undefined ? "—" : formatTokens(report.cacheReadTokens)
})
const canFiles = computed(() => files.readable(props.sessionId))
const canGit = computed(() => git.available && cwd.value !== undefined && place.value?.root !== undefined)
const canTerminal = computed(() => terminals.available)

const changed = computed(() => sessionChanges(view.value?.structuralRows ?? view.value?.rows ?? [], cwd.value))
const added = computed(() => changed.value.reduce((total, file) => total + file.added, 0))
const removed = computed(() => changed.value.reduce((total, file) => total + file.removed, 0))
const CHANGED_SHOWN = 5
/** The first changed files, each named with the folder it sits in under the workspace. */
const shownChanges = computed(() => changed.value.slice(0, CHANGED_SHOWN).map((file) => {
  const shown = workspacePath(file.path, cwd.value)
  const cut = shown.lastIndexOf("/")
  return { path: file.path, name: shown.slice(cut + 1), folder: cut > 0 ? shown.slice(0, cut) : "" }
}))

function message(cause: unknown): string {
  return cause instanceof Error && cause.message ? cause.message : String(cause)
}

function openFile(path: string): void {
  void files.open(props.sessionId, path, undefined, true).catch((cause: unknown) => {
    toast.push({ tone: "danger", title: t("chat.openFailed"), description: message(cause) })
  })
}

async function copyField(value: string | undefined, titleKey: "chat.pathCopied" | "git.branchCopied" | "session.idCopied"): Promise<void> {
  if (value === undefined || value === "") return
  try {
    await copyText(value)
    toast.push({ tone: "success", title: t(titleKey), description: value })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

async function compactContext(): Promise<void> {
  if (compacting.value || !canCompact.value) return
  const sessionId = props.sessionId
  compacting.value = true
  try {
    const result = await chat.compact(sessionId)
    if (unmounted || props.sessionId !== sessionId) return
    toast.push({ tone: result.status === "completed" ? "success" : "info", title: t(result.status === "completed" ? "context.compacted" : "context.compactSkipped") })
    if (view.value?.methods.includes("session.context.usage") === true) {
      try {
        const reading = await chat.usage(sessionId)
        if (!unmounted && props.sessionId === sessionId && view.value?.sessionId === sessionId) view.value.contextUsage = reading
      } catch {
        // The compaction already succeeded; a failed usage refresh leaves the earlier reading in place.
      }
    }
  } catch (cause) {
    if (unmounted || props.sessionId !== sessionId) return
    toast.push({ tone: "danger", title: t("context.compactFailed"), description: message(cause) })
  } finally {
    if (!unmounted && props.sessionId === sessionId) compacting.value = false
  }
}

onBeforeUnmount(() => {
  unmounted = true
  ++priceReading
})
</script>

<template>
  <div class="session-details app-scroll-viewport">
    <section class="details-section" :aria-labelledby="`${sessionId}-environment`">
      <h3 :id="`${sessionId}-environment`">{{ t("details.environment") }}</h3>
      <p v-if="workspace !== undefined" class="details-row" :title="workspace"><Laptop aria-hidden="true" /><span>{{ workspaceName(workspace) }}</span></p>
      <div v-if="cwd" class="details-row details-copy-row" :title="cwd">
        <Folder aria-hidden="true" /><span class="details-path">{{ cwd }}</span>
        <button type="button" class="ui-icon-button details-copy" data-variant="ghost" data-size="xs" :aria-label="t('workspace.copyPath')" v-tooltip="t('workspace.copyPath')" @click="copyField(cwd, 'chat.pathCopied')"><Copy aria-hidden="true" /></button>
      </div>
      <div v-if="branch" class="details-row details-copy-row" :title="branch">
        <button type="button" class="details-branch-link" @click="panes.show(sessionId, 'git')"><GitBranch aria-hidden="true" /><span>{{ branch }}</span></button>
        <button v-if="place?.branch !== undefined" type="button" class="ui-icon-button details-copy" data-variant="ghost" data-size="xs" :aria-label="t('git.copyBranch')" v-tooltip="t('git.copyBranch')" @click="copyField(branch, 'git.branchCopied')"><Copy aria-hidden="true" /></button>
      </div>
      <div class="details-row details-copy-row" :title="sessionId">
        <Fingerprint aria-hidden="true" /><span class="details-mono">{{ sessionId }}</span>
        <button type="button" class="ui-icon-button details-copy" data-variant="ghost" data-size="xs" :aria-label="t('session.copyId')" v-tooltip="t('session.copyId')" @click="copyField(sessionId, 'session.idCopied')"><Copy aria-hidden="true" /></button>
      </div>
      <p v-if="model" class="details-row"><Box aria-hidden="true" /><span>{{ model.name }}</span><small v-if="model.provider">{{ model.provider }}</small></p>
    </section>

    <section v-if="boostAvailable || auditStats.total > 0 || view?.criticActive || lastAuditSummary" class="details-section" :aria-labelledby="boostHeadingId">
      <header class="details-heading">
        <h3 :id="boostHeadingId">{{ t("details.intelligenceBoost") }}</h3>
        <RouterLink class="details-full-stats" to="/settings/agent">{{ t("details.boostConfigure") }}</RouterLink>
      </header>
      <div class="details-boost">
        <div v-if="boostAvailable" class="ui-segmented details-boost-switch" role="radiogroup" :aria-label="t('details.intelligenceBoost')">
          <button
            v-for="level in BOOST_LEVELS"
            :key="level"
            type="button"
            role="radio"
            :aria-checked="boostLevel === level"
            :data-ultra="level === 'max' && boostLevel === 'max' ? '' : undefined"
            :disabled="savingBoost"
            @click="setBoostLevel(level)"
          >
            <Zap v-if="level === 'max'" :size="11" aria-hidden="true" />
            <span>{{ boostLevelLabel(level) }}</span>
          </button>
        </div>
        <div v-if="boostAvailable && activeBoostFlags.length > 0" class="details-boost-flags">
          <span v-for="flag in activeBoostFlags" :key="flag" class="ui-badge details-boost-flag" data-size="sm">{{ flag }}</span>
        </div>
        <div v-if="view?.criticActive" class="details-boost-live" role="status">
          <Sparkles :size="13" aria-hidden="true" />
          <span>{{ view.criticActive.phase === "escalation" ? t("timeline.escalationRunningShort") : t("timeline.criticRunningShort") }}</span>
        </div>
        <p v-else-if="lastAuditSummary" class="details-row details-last-audit" :title="lastAuditSummary">
          <Sparkles :size="13" aria-hidden="true" />
          <span>{{ t("details.lastAudit", { summary: lastAuditSummary }) }}</span>
        </p>
        <button v-if="auditStats.total > 0" type="button" class="details-audit-link" @click="jumpToLatestAudit">
          <ShieldAlert v-if="auditStats.critic === 0 && auditStats.escalation === 0" :size="13" class="is-gate" aria-hidden="true" />
          <Sparkles v-else :size="13" class="is-critic" aria-hidden="true" />
          <span>{{ auditStats.escalation > 0
            ? t("details.auditSummaryWithEscalation", { total: auditStats.total, gate: auditStats.gate, critic: auditStats.critic, escalation: auditStats.escalation })
            : t("details.auditSummary", { total: auditStats.total, gate: auditStats.gate, critic: auditStats.critic }) }}</span>
          <small>{{ t("details.auditJumpLatest") }}</small>
        </button>
      </div>
    </section>

    <section v-if="hasUsage" class="details-section" :aria-labelledby="usageHeadingId">
      <header class="details-heading details-usage-heading">
        <h3 :id="usageHeadingId">{{ t("details.usage") }}</h3>
        <div class="details-heading-actions">
          <button v-if="canCompact" type="button" class="ui-button details-compact" data-variant="secondary" data-size="xs" :disabled="compacting" :aria-busy="compacting" @click="compactContext">{{ t(compacting ? "context.compacting" : "details.compactContext") }}</button>
          <RouterLink class="details-full-stats" :to="{ name: 'stats' }">{{ t("details.fullStats") }}</RouterLink>
        </div>
      </header>
      <div class="details-usage">
        <template v-if="contextPercent !== undefined">
          <div class="ui-progress details-usage-progress" :data-tone="contextTone" role="progressbar" :aria-label="t('composer.contextUsage')" aria-valuemin="0" aria-valuemax="100" :aria-valuenow="Math.round(contextPercent)">
            <span :style="{ '--value': `${contextPercent}%` }" />
          </div>
          <div class="details-usage-row">
            <span>{{ t("composer.contextUsage") }}</span>
            <span class="details-usage-numbers"><small :title="contextUsageTitle">{{ contextUsageLabel }}</small><small>{{ contextPercentLabel }}</small></span>
          </div>
        </template>
        <div v-if="compositionSegments.length > 0" class="details-composition">
          <div class="details-composition-bar" role="img" :aria-label="t('details.contextComposition')">
            <span
              v-for="segment in compositionSegments"
              :key="segment.key"
              class="details-composition-seg"
              :data-kind="segment.key"
              :style="{ width: `${Math.max(segment.share, 2)}%` }"
              v-tooltip="`${segment.label}: ${formatTokens(segment.tokens)} (${Math.round(segment.share)}%)`"
            />
          </div>
          <div class="details-composition-legend">
            <span v-for="segment in compositionSegments" :key="segment.key" class="details-composition-item">
              <i class="details-composition-dot" :data-kind="segment.key" aria-hidden="true" />
              <span>{{ segment.label }}</span>
              <small>{{ Math.round(segment.share) }}%</small>
            </span>
          </div>
        </div>
        <div v-if="breakdown.heavy.length > 0" class="details-heavy">
          <span class="details-heavy-title">{{ t("details.topHeavyTitle") }}</span>
          <button
            v-for="item in breakdown.heavy"
            :key="item.key"
            type="button"
            class="details-heavy-row"
            :title="shown(item.label)"
            @click="jumpToHeavy(item)"
          >
            <span class="details-heavy-label">{{ shown(item.label) }}</span>
            <span class="details-heavy-tokens">{{ formatTokens(item.tokens) }}</span>
          </button>
          <p v-if="view?.hasOlder" class="details-loaded-note">{{ t("usage.loadedWindowNote") }}</p>
        </div>
        <div v-if="showCacheSuggestion" class="details-cache-tip">
          <span>{{ t("details.lowCacheTip", { share: cacheHitLabel }) }}</span>
          <button type="button" class="ui-button" data-variant="secondary" data-size="xs" :disabled="enablingCache" :aria-busy="enablingCache" @click="enableExtendedCache">{{ t("usage.enableExtendedCache") }}</button>
        </div>
        <div v-if="hasReport" class="details-usage-stats">
          <div class="details-usage-kpi" :data-highlight="cacheHitHighlight ? 'primary' : undefined">
            <small>{{ t("stats.hitRate") }}</small>
            <strong>{{ cacheHitLabel }}</strong>
          </div>
          <div class="details-usage-kpi">
            <small>{{ t("stats.total") }}</small>
            <strong>{{ totalTokensLabel }}</strong>
          </div>
          <div class="details-usage-kpi">
            <small>{{ t("usage.estimatedCost") }}</small>
            <strong>{{ costLabel }}</strong>
          </div>
          <div class="details-usage-kpi">
            <small>{{ t("details.cacheSaved") }}</small>
            <strong>{{ savingsLabel }}</strong>
          </div>
        </div>
      </div>
    </section>

    <section class="details-section details-shortcuts-section" :aria-label="t('details.shortcuts')">
      <div class="details-shortcuts" role="group" :aria-label="t('details.shortcuts')">
        <button type="button" class="ui-button" data-variant="secondary" data-size="xs" @click="panes.show(sessionId, 'changes')"><FileDiff aria-hidden="true" />{{ t("sessionChanges.title") }}</button>
        <button v-if="canGit" type="button" class="ui-button" data-variant="secondary" data-size="xs" @click="panes.show(sessionId, 'git')"><GitBranch aria-hidden="true" />{{ t("git.tab") }}</button>
        <button v-if="canTerminal" type="button" class="ui-button" data-variant="secondary" data-size="xs" @click="panes.show(sessionId, 'terminal')"><SquareTerminal aria-hidden="true" />{{ t("terminal.title") }}</button>
        <button v-if="canFiles" type="button" class="ui-button" data-variant="secondary" data-size="xs" @click="panes.show(sessionId, 'files')"><Files aria-hidden="true" />{{ t("files.title") }}</button>
      </div>
    </section>

    <section v-if="changed.length > 0" class="details-section" :aria-labelledby="`${sessionId}-changes`">
      <header class="details-heading">
        <h3 :id="`${sessionId}-changes`">{{ t("details.changes") }}</h3>
      </header>
      <button type="button" class="details-row details-file details-stat" @click="panes.show(sessionId, 'changes')"><FileDiff aria-hidden="true" /><span class="is-added">+{{ added.toLocaleString() }}</span><span class="is-removed">−{{ removed.toLocaleString() }}</span></button>
      <button v-for="file in shownChanges" :key="file.path" type="button" class="details-row details-file" :title="file.path" @click="openFile(file.path)">
        <FileText aria-hidden="true" /><span>{{ file.name }}</span><small v-if="file.folder">{{ file.folder }}</small>
      </button>
      <button v-if="changed.length > CHANGED_SHOWN" type="button" class="details-more" @click="panes.show(sessionId, 'changes')">{{ t("details.showAll", { count: changed.length }) }}</button>
    </section>
  </div>
</template>

<style scoped>
.session-details { display: flex; min-height: 0; flex-direction: column; overflow-y: auto; padding: 0 var(--space-4) var(--space-6); }
.details-section { display: grid; gap: 2px; padding-block: var(--space-4); }
.details-section + .details-section { border-top: 1px solid var(--border); }
.details-section h3 { margin: 0 0 var(--space-2); font-size: var(--text-md); font-weight: var(--weight-medium); }
.details-heading { display: flex; align-items: center; justify-content: space-between; gap: var(--space-2); }
.details-heading h3 { margin-bottom: var(--space-1); }
.details-heading-actions { display: inline-flex; flex-wrap: wrap; align-items: center; justify-content: flex-end; gap: var(--space-2); }
.details-full-stats { color: var(--primary-ink); font-size: var(--text-xs); font-weight: var(--weight-medium); white-space: nowrap; }
.details-full-stats:hover { text-decoration: underline; text-underline-offset: 3px; }
.details-full-stats:focus-visible { border-radius: var(--control-xs-radius); box-shadow: var(--focus-ring); outline: none; }
.details-compact[data-variant="secondary"] { border-color: color-mix(in oklab, var(--primary) 35%, var(--border)); background: var(--primary-soft); color: var(--primary-ink); }
.details-compact[data-variant="secondary"]:hover:not(:disabled) { border-color: color-mix(in oklab, var(--primary) 55%, var(--border)); background: color-mix(in oklab, var(--primary) 16%, var(--card)); color: var(--primary-ink); }
.details-row { display: flex; min-width: 0; min-height: var(--control-sm); align-items: center; gap: var(--space-3); margin: 0; padding: 0; color: var(--foreground); font: inherit; font-size: var(--text-md); }
.details-row > svg { width: 16px; height: 16px; flex: none; color: var(--muted-foreground); }
.details-row > span { min-width: 0; flex: none; max-width: 60%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.details-row > small { min-width: 0; flex: 1; overflow: hidden; color: var(--muted-foreground); font-size: var(--text-xs); text-overflow: ellipsis; white-space: nowrap; }
.details-row > .details-path { max-width: none; flex: 1; color: var(--muted-foreground); font-size: var(--text-sm); }
.details-row > .details-mono { max-width: none; flex: 1; color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-xs); }
.details-row.details-last-audit > span { max-width: none; flex: 1; color: var(--muted-foreground); font-size: var(--text-xs); }
.details-copy-row > .details-copy { flex: none; margin-left: auto; color: var(--muted-foreground); }
.details-loaded-note { margin: 4px 0 0; color: var(--muted-foreground); font-size: var(--text-2xs); line-height: var(--leading-snug); }
.details-branch-link { display: flex; min-width: 0; flex: 1; align-items: center; gap: var(--space-3); padding: 0; border: 0; background: transparent; color: var(--foreground); font: inherit; font-size: var(--text-md); text-align: left; cursor: pointer; }
.details-branch-link > svg { width: 16px; height: 16px; flex: none; color: var(--muted-foreground); }
.details-branch-link > span { min-width: 0; max-width: 100%; flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; transition: color var(--duration-hover) ease; }
.details-branch-link:hover > span { color: var(--primary-ink); }
.details-branch-link:focus-visible { outline: none; box-shadow: var(--focus-ring); border-radius: var(--control-xs-radius); }
.details-boost { display: grid; gap: var(--space-2); }
.details-boost-switch { width: 100%; height: var(--control-sm); padding: 2px; border-radius: var(--control-sm-radius); }
.details-boost-switch > button { flex: 1; min-width: 0; gap: 3px; height: 22px; padding: 0 var(--space-1); border-radius: var(--control-xs-radius); font-size: var(--text-xs); white-space: nowrap; }
.details-boost-switch > button[aria-checked="true"] { color: var(--primary-ink); }
.details-boost-switch > button[data-ultra] { color: color-mix(in oklab, var(--warning) 76%, var(--foreground)); }
.details-boost-flags { display: flex; flex-wrap: wrap; gap: 4px; }
.details-boost-flag { height: 18px; padding: 0 6px; font-size: var(--text-2xs); color: var(--muted-foreground); }
.details-boost-live { display: inline-flex; align-items: center; gap: 6px; padding: 5px 8px; border: 1px solid color-mix(in oklab, var(--primary) 34%, var(--border)); border-radius: var(--control-sm-radius); background: var(--primary-soft); color: var(--primary-ink); font-size: var(--text-xs); font-weight: var(--weight-medium); }
.details-boost-live > svg { flex: none; animation: ui-pulse 1.6s ease-in-out infinite; }
.details-audit-link { display: flex; min-width: 0; align-items: center; gap: 6px; padding: 5px 8px; border: 1px solid color-mix(in oklab, var(--border) 85%, transparent); border-radius: var(--control-sm-radius); background: var(--card); color: var(--foreground); font: inherit; font-size: var(--text-xs); text-align: left; cursor: pointer; transition: border-color var(--duration-hover) ease, background-color var(--duration-hover) ease; }
.details-audit-link:hover { border-color: color-mix(in oklab, var(--primary) 42%, var(--border)); background: var(--hover); }
.details-audit-link:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.details-audit-link > svg { flex: none; }
.details-audit-link > svg.is-gate { color: var(--warning); }
.details-audit-link > svg.is-critic { color: var(--primary); }
.details-audit-link > span { min-width: 0; flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.details-audit-link > small { flex: none; color: var(--primary-ink); font-size: var(--text-2xs); font-weight: var(--weight-medium); }
.details-usage { display: grid; gap: var(--space-2); }
.details-usage-progress { width: 100%; }
.details-usage-progress[data-tone="primary"] > span { background: var(--primary); }
.details-composition { display: grid; gap: 5px; }
.details-composition-bar { display: flex; height: 6px; width: 100%; overflow: hidden; border-radius: var(--radius-pill); background: var(--muted); gap: 1px; }
.details-composition-seg { height: 100%; min-width: 3px; transition: width var(--duration-slow) var(--ease-out); }
.details-composition-seg[data-kind="conversation"], .details-composition-dot[data-kind="conversation"] { background: var(--primary); }
.details-composition-seg[data-kind="tools"], .details-composition-dot[data-kind="tools"] { background: var(--series-2); }
.details-composition-seg[data-kind="thinking"], .details-composition-dot[data-kind="thinking"] { background: color-mix(in oklab, var(--muted-foreground) 65%, transparent); }
.details-composition-legend { display: flex; flex-wrap: wrap; gap: 4px var(--space-3); color: var(--muted-foreground); font-size: var(--text-2xs); }
.details-composition-item { display: inline-flex; align-items: center; gap: 4px; }
.details-composition-dot { width: 6px; height: 6px; border-radius: 50%; flex: none; }
.details-composition-item small { color: var(--foreground); font-family: var(--font-mono); font-variant-numeric: tabular-nums; }
.details-heavy { display: grid; gap: 2px; padding-top: 2px; }
.details-heavy-title { color: var(--muted-foreground); font-size: var(--text-2xs); font-weight: var(--weight-medium); }
.details-heavy-row { display: flex; min-width: 0; align-items: center; gap: var(--space-2); padding: 4px 6px; border: 0; border-radius: var(--control-xs-radius); background: transparent; color: var(--foreground); font: inherit; font-size: var(--text-xs); text-align: left; cursor: pointer; transition: background-color var(--duration-hover) ease, color var(--duration-hover) ease; }
.details-heavy-row:hover { background: var(--hover); color: var(--primary-ink); }
.details-heavy-row:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.details-heavy-label { min-width: 0; flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.details-heavy-tokens { flex: none; color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; }
.details-cache-tip { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: var(--space-2); padding: var(--space-2); border: 1px solid color-mix(in oklab, var(--primary) 30%, var(--border)); border-radius: var(--control-sm-radius); background: var(--primary-soft); color: var(--primary-ink); font-size: var(--text-xs); }
.details-usage-row { display: flex; flex-wrap: wrap; align-items: baseline; justify-content: space-between; gap: var(--space-2); color: var(--muted-foreground); font-size: var(--text-xs); }
.details-usage-numbers { display: inline-flex; align-items: baseline; gap: var(--space-2); }
.details-usage-row small { color: var(--foreground); font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; }
.details-usage-row .details-usage-numbers > small:first-child { color: var(--muted-foreground); }
.details-usage-stats { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: var(--space-2); }
.details-usage-kpi { display: grid; min-width: 0; gap: 1px; padding: var(--space-1) var(--space-2); border: 1px solid color-mix(in oklab, var(--border) 80%, transparent); border-radius: var(--control-sm-radius); background: var(--card); }
.details-usage-kpi[data-highlight="primary"] { border-color: color-mix(in oklab, var(--primary) 32%, var(--border)); background: var(--primary-soft); }
.details-usage-kpi[data-highlight="primary"] small { color: var(--primary-ink); }
.details-usage-kpi[data-highlight="primary"] strong { color: var(--primary-ink); }
.details-usage-kpi small { overflow: hidden; color: var(--muted-foreground); font-size: var(--text-2xs); text-overflow: ellipsis; white-space: nowrap; }
.details-usage-kpi strong { overflow: hidden; color: var(--foreground); font-family: var(--font-mono); font-size: var(--text-sm); font-weight: var(--weight-medium); font-variant-numeric: tabular-nums; text-overflow: ellipsis; white-space: nowrap; }
.details-shortcuts { display: flex; flex-wrap: wrap; gap: var(--space-1); }
.details-shortcuts .ui-button { flex: 1 1 auto; justify-content: center; }
.details-file { width: 100%; border: 0; border-radius: var(--control-sm-radius); background: transparent; cursor: pointer; text-align: left; transition: background-color var(--duration-hover) ease; }
.details-file:hover { background: var(--hover); }
.details-stat { gap: var(--space-2); font-variant-numeric: tabular-nums; }
.is-added { color: var(--success); }
.is-removed { color: var(--danger); }
.details-more { display: inline-flex; align-items: center; justify-self: start; margin-top: 2px; padding: 4px var(--space-1); border: 0; background: transparent; color: var(--muted-foreground); font: inherit; font-size: var(--text-sm); line-height: 1.2; cursor: pointer; transition: color var(--duration-hover) ease; }
.details-more:hover { color: var(--foreground); }
@media (prefers-reduced-motion: reduce) {
  .details-usage-progress > span, .details-composition-seg, .details-branch-link > span, .details-heavy-row, .details-file, .details-more { transition: none; }
}
</style>
