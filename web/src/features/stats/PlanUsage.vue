<script setup lang="ts">
import { computed, ref, watch } from "vue"
import { RouterLink } from "vue-router"
import { useI18n } from "vue-i18n"
import { ExternalLink } from "lucide-vue-next"
import { settingsMessages } from "../../i18n/settings"
import { useSettingsText } from "../../i18n/settings-general"
import { readUsage, type AccountUsage } from "../../rpc/management"
import { useAccountStore } from "../../stores/account"
import { useConnectionStore } from "../../stores/connection"
import { formatTokens } from "../session/composer/usage-format"
import { messageFrom } from "../settings/context"
import { planPrice, planStatus, usageMeters } from "../settings/plan"
import UsageCard from "./UsageCard.vue"

/** The signed-in account's plan and the usage it allows. */
const { t } = useI18n()
const { t: settingsText, locale } = useI18n({ messages: settingsMessages })
const text = useSettingsText()
const account = useAccountStore()
const connection = useConnectionStore()
const usage = ref<AccountUsage>()
const loading = ref(false)
const error = ref("")
const meters = computed(() => usage.value === undefined ? [] : usageMeters(usage.value, {
  credits: settingsText("credits"),
  hours: (n) => settingsText("windowHours", { n }),
  days: (n) => settingsText("windowDays", { n }),
}))
function validDate(value: string | undefined): Date | undefined {
  if (value === undefined) return undefined
  const date = new Date(value)
  return Number.isNaN(date.getTime()) ? undefined : date
}
function formatDate(value: string | undefined): string | undefined {
  const date = validDate(value)
  return date === undefined ? undefined : date.toLocaleDateString(locale.value)
}
function formatDateTime(value: string | undefined): string | undefined {
  const date = validDate(value)
  return date === undefined ? undefined : date.toLocaleString(locale.value)
}
function amount(value: number, unit: string | undefined): string {
  return unit === "tokens" ? formatTokens(value) : value.toLocaleString(locale.value)
}
const facts = computed(() => {
  const plan = usage.value?.plan
  if (plan === undefined) return ""
  const expires = formatDate(plan.expiresAt)
  return [
    plan.status === undefined ? undefined : planStatus(plan.status, text),
    expires === undefined ? undefined : `${text("until", "到期")} ${expires}`,
    plan.priceAmount === undefined ? undefined : planPrice(plan, locale.value, text),
    plan.cancelAtPeriodEnd ? text("Cancels at the end of this term", "将在本期结束后取消") : undefined,
  ].filter((fact) => fact !== undefined).join(" · ")
})
let generation = 0

async function load(): Promise<void> {
  const providerId = account.providerId
  const request = ++generation
  if (connection.phase !== "connected" || providerId === undefined || account.name === undefined) {
    usage.value = undefined
    error.value = ""
    loading.value = false
    return
  }
  loading.value = true
  usage.value = undefined
  error.value = ""
  try {
    const value = await connection.client.call("account.usage", { providerId }, readUsage)
    if (request !== generation) return
    usage.value = value
    error.value = ""
  } catch (cause) {
    if (request === generation) error.value = messageFrom(cause)
  } finally {
    if (request === generation) loading.value = false
  }
}

watch([() => connection.phase, () => account.providerId, () => account.name], () => void load(), { immediate: true })
</script>

<template>
  <div class="plan-usage">
    <p v-if="error" class="ui-banner" data-tone="danger" role="alert">{{ error }}</p>
    <div v-if="account.name === undefined" class="plan-sign-in">
      <p>{{ t("stats.planSignIn") }}</p>
      <RouterLink class="ui-button" data-variant="secondary" data-size="md" :to="{ name: 'settings-account' }">{{ settingsText("login") }}</RouterLink>
    </div>
    <div v-else-if="loading && !usage && !error" class="ui-card plan-skeleton" role="status" :aria-label="t('common.loading')">
      <span class="ui-skeleton plan-skeleton-title" />
      <div class="plan-skeleton-meters">
        <div v-for="index in 3" :key="index" class="plan-skeleton-meter">
          <span class="ui-skeleton plan-skeleton-line" />
          <span class="ui-skeleton plan-skeleton-bar" />
        </div>
      </div>
    </div>
    <UsageCard v-else-if="usage" :title="usage.plan?.name ?? settingsText('plan')">
      <template v-if="usage.subscriptionUrl || usage.pricingUrl" #actions>
        <div class="plan-links">
          <a v-if="usage.subscriptionUrl" class="ui-button" data-variant="secondary" data-size="md" :href="usage.subscriptionUrl" target="_blank" rel="noopener noreferrer">{{ settingsText("viewPlan") }}<ExternalLink aria-hidden="true" /></a>
          <a v-if="usage.pricingUrl" class="ui-button" data-variant="ghost" data-size="md" :href="usage.pricingUrl" target="_blank" rel="noopener noreferrer">{{ settingsText("choosePlan") }}<ExternalLink aria-hidden="true" /></a>
        </div>
      </template>
      <p v-if="facts" class="plan-facts">{{ facts }}</p>
      <div class="plan-meters">
        <div v-for="meter in meters" :key="meter.id" class="settings-meter">
          <div class="settings-meter-label">
            <span>{{ meter.label }}</span>
            <span v-if="meter.unlimited">{{ settingsText("unlimited") }}</span>
            <span v-else><template v-if="meter.used !== undefined">{{ amount(meter.used, meter.unit) }}</template><template v-if="meter.total !== undefined"> / {{ amount(meter.total, meter.unit) }}</template><template v-if="meter.unit">&nbsp;{{ meter.unit }}</template><template v-if="meter.remaining !== undefined"> · {{ settingsText("remaining") }} {{ amount(meter.remaining, meter.unit) }}</template></span>
          </div>
          <div
            v-if="!meter.unlimited && meter.total !== undefined && meter.total > 0 && meter.used !== undefined"
            class="ui-progress"
            data-size="md"
            role="progressbar"
            :aria-valuenow="meter.used"
            :aria-valuemin="0"
            :aria-valuemax="meter.total"
            :aria-label="meter.label"
            :data-tone="meter.used / meter.total >= 0.98 ? 'danger' : meter.used / meter.total >= 0.85 ? 'warning' : undefined"
          >
            <span :style="{ '--value': `${Math.min(100, Math.max(0, (meter.used / meter.total) * 100))}%` }" />
          </div>
          <small v-if="formatDateTime(meter.expires)" class="settings-meta">{{ settingsText("expires") }}: {{ formatDateTime(meter.expires) }}</small>
        </div>
      </div>
    </UsageCard>
  </div>
</template>

<style scoped>
.plan-usage { display: grid; gap: var(--space-4); }
.plan-sign-in { display: grid; justify-items: center; gap: var(--space-4); padding: var(--space-8) 0; color: var(--muted-foreground); font-size: var(--text-sm); }
.plan-sign-in > p { margin: 0; }
.plan-links { display: flex; flex-wrap: wrap; gap: var(--space-2); }
.plan-facts { margin: calc(-1 * var(--space-2)) 0 var(--space-5); color: var(--muted-foreground); font-size: var(--text-sm); }
.plan-meters { display: grid; gap: var(--space-5); }
.plan-skeleton { display: grid; gap: var(--space-5); }
.plan-skeleton-title { width: 34%; height: 18px; border-radius: var(--radius-pill); }
.plan-skeleton-meters { display: grid; gap: var(--space-4); }
.plan-skeleton-meter { display: grid; gap: var(--space-2); }
.plan-skeleton-line { width: 45%; height: 12px; border-radius: var(--radius-pill); }
.plan-skeleton-bar { width: 100%; height: 6px; border-radius: var(--radius-pill); }
</style>
