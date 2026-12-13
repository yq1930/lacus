<script setup lang="ts">
import { computed, inject, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { LoaderCircle, SearchCheck, Wrench } from "lucide-vue-next"
import { QUICK_REPLY } from "../quick-replies"
import { findingHref, findingWhere, parseFindings, type Finding, type Severity } from "../review-findings"
import { useToastStore } from "../stores/toast"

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
const toast = useToastStore()
const reply = inject(QUICK_REPLY, undefined)

/** How a severity's badge reads: the two worst in the danger colour, critical filled. */
const TONES: Record<Severity, string | undefined> = { critical: "danger", high: "danger", medium: "warning", low: undefined }

const code = computed(() => (props.node.code ?? "").trim())
const streaming = computed(() => props.loading === true || props.node.loading === true)
const findings = computed(() => streaming.value ? undefined : parseFindings(code.value))
const send = computed(() => reply?.value)
/** The findings ticked to fix, by index. */
const chosen = ref(new Set<number>())
const sending = ref(false)

watch(() => findings.value?.map((finding) => finding.unsure).join(), () => {
  chosen.value = new Set((findings.value ?? []).flatMap((finding, index) => finding.unsure ? [] : [index]))
}, { immediate: true })

const all = computed(() => findings.value !== undefined && chosen.value.size === findings.value.length)

function toggle(index: number): void {
  const next = new Set(chosen.value)
  if (!next.delete(index)) next.add(index)
  chosen.value = next
}

function toggleAll(): void {
  chosen.value = all.value ? new Set() : new Set((findings.value ?? []).map((_, index) => index))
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
  if (submit === undefined || list === undefined || sending.value || chosen.value.size === 0) return
  const picked = list.filter((_, index) => chosen.value.has(index))
  sending.value = true
  try {
    await submit(request(picked, picked.length === list.length))
  } catch (cause) {
    toast.push({ tone: "danger", title: t("findings.failed"), description: cause instanceof Error ? cause.message : String(cause) })
  } finally {
    sending.value = false
  }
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
        :checked="all"
        :indeterminate="chosen.size > 0 && !all"
        :disabled="sending"
        :aria-label="t('findings.chooseAll')"
        @change="toggleAll"
      >
      <SearchCheck v-else aria-hidden="true" />
      <span>{{ t("findings.label") }}</span>
      <span class="findings-count">{{ t("findings.count", { count: findings.length }, findings.length) }}</span>
    </header>
    <ol class="findings-list">
      <li v-for="(finding, index) in findings" :key="index" class="finding" :data-choosable="send !== undefined || undefined">
        <input
          v-if="send !== undefined"
          class="ui-check finding-check"
          type="checkbox"
          :checked="chosen.has(index)"
          :disabled="sending"
          :aria-label="t('findings.choose', { title: finding.title })"
          @change="toggle(index)"
        >
        <div class="finding-body">
          <p class="finding-title">
            <span v-if="finding.severity !== undefined" class="ui-badge finding-severity" data-size="sm" :data-tone="TONES[finding.severity]" :data-severity="finding.severity">{{ severity(finding) }}</span>
            <span v-if="finding.unsure" class="ui-badge finding-unsure" data-size="sm">{{ t("findings.unsure") }}</span>
            <span class="finding-title-text">{{ finding.title }}</span>
          </p>
          <a v-if="findingHref(finding) !== undefined" class="finding-where" :href="findingHref(finding)">{{ findingWhere(finding) }}</a>
          <span v-else-if="findingWhere(finding) !== undefined" class="finding-where">{{ findingWhere(finding) }}</span>
          <p v-if="finding.failure !== undefined" class="finding-note"><span class="finding-note-label">{{ t("findings.failure") }}</span>{{ finding.failure }}</p>
          <p v-if="finding.fix !== undefined" class="finding-note"><span class="finding-note-label">{{ t("findings.fix") }}</span>{{ finding.fix }}</p>
        </div>
      </li>
    </ol>
    <footer v-if="send !== undefined" class="findings-actions">
      <button type="button" class="ui-button" data-variant="primary" data-size="sm" :disabled="chosen.size === 0 || sending" :aria-busy="sending" @click="fix">
        <LoaderCircle v-if="sending" class="is-spinning" aria-hidden="true" />
        <Wrench v-else aria-hidden="true" />
        {{ all ? t("findings.fixAll", { count: chosen.size }, chosen.size) : t("findings.fixChosen", { count: chosen.size }, chosen.size) }}
      </button>
      <span v-if="chosen.size === 0" class="findings-hint">{{ t("findings.noneChosen") }}</span>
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
.findings-list { margin: 0; padding: 0; list-style: none; }
/* A ticked finding's box sits in a column of its own, so the title, location and notes line up beside it. */
.finding { display: grid; grid-template-columns: minmax(0, 1fr); padding: var(--space-2) 0; border-top: 1px solid var(--border); }
.finding[data-choosable] { grid-template-columns: auto minmax(0, 1fr); column-gap: var(--space-2); }
.finding-check { margin-top: 3px; }
.finding-body { display: grid; gap: 2px; min-width: 0; }
.finding-title { margin: 0; color: var(--foreground); font-size: var(--text-sm); font-weight: var(--weight-medium); line-height: var(--leading-snug); overflow-wrap: anywhere; }
.finding-title > .ui-badge { margin-right: 6px; vertical-align: 1px; }
.finding-severity[data-severity="critical"] { background: var(--danger); color: var(--danger-foreground); }
.finding-where { justify-self: start; max-width: 100%; color: var(--primary-ink); font: var(--text-xs)/var(--leading-snug) var(--font-mono); overflow-wrap: anywhere; text-decoration: none; }
a.finding-where:hover { text-decoration: underline; }
.finding-note { margin: 0; color: var(--fg-2); font-size: var(--text-sm); line-height: var(--leading-snug); white-space: pre-wrap; overflow-wrap: anywhere; }
.finding-note-label { margin-right: 6px; color: var(--muted-foreground); font-size: var(--text-xs); }
.findings-actions { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); padding: var(--space-2) 0 var(--space-1); border-top: 1px solid var(--border); }
.findings-hint { color: var(--muted-foreground); font-size: var(--text-xs); }
</style>
