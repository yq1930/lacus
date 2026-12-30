<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from "vue"
import { useRouter } from "vue-router"
import { useI18n } from "vue-i18n"
import { ChevronRight, Plus, Search } from "lucide-vue-next"
import { settingsMessages } from "../../i18n/settings"
import { useConnectionStore } from "../../stores/connection"
import { useModelsStore } from "../../stores/models"
import { configured, isAccount, matchesProvider, useProviderManagement } from "./providers"
import { reloadSettingsOnReconnect } from "./context"
import type { ModelId } from "../../rpc/protocol"

const { t } = useI18n({ messages: settingsMessages })
const router = useRouter()
const connection = useConnectionStore()
const models = useModelsStore()
const search = ref("")
const { view, loading, error, load } = useProviderManagement()
type ProviderFilter = "all" | "enabled" | "disabled" | "oauth"
const filter = ref<ProviderFilter>("all")
const allProviders = computed(() => (view.value?.providers ?? []).filter((provider) => !isAccount(provider) && configured(provider)))
const showFilters = computed(() => allProviders.value.length > 2)
const totalModels = computed(() => allProviders.value.reduce((sum, provider) => sum + (provider.models?.length ?? 0), 0))
const filterOptions = computed<Array<{ value: ProviderFilter; label: string }>>(() => [
  { value: "all", label: t("filterAll") },
  { value: "enabled", label: t("enabled") },
  { value: "disabled", label: t("disabled") },
  { value: "oauth", label: t("oauth") },
])
const providers = computed(() => allProviders.value.filter((provider) => {
  if (!matchesProvider(provider, search.value)) return false
  if (filter.value === "enabled") return provider.enabled !== false
  if (filter.value === "disabled") return provider.enabled === false
  if (filter.value === "oauth") return provider.account !== undefined
  return true
}))
const defaultModel = ref<ModelId>()
const defaultProviderId = computed(() => defaultModel.value?.providerId)
let mounted = true
let defaultSeq = 0
async function loadDefault(): Promise<void> {
  if (typeof models.defaultFor !== "function") return
  const seq = ++defaultSeq
  const value = await models.defaultFor("").catch(() => undefined)
  if (mounted && seq === defaultSeq) defaultModel.value = value
}
async function loadModelMeta(): Promise<void> {
  if (connection.phase !== "connected") return
  await Promise.all([
    typeof models.load === "function" ? models.load(models.providers === undefined, false).catch(() => undefined) : Promise.resolve(),
    loadDefault(),
  ])
}
reloadSettingsOnReconnect(connection, loadModelMeta)
onMounted(() => { void loadModelMeta() })
onBeforeUnmount(() => { mounted = false })
</script>

<template>
  <article class="settings-page">
    <header><h2 data-route-heading tabindex="-1">{{ t("providers") }}</h2><p>{{ t("providerDescription") }}</p></header>
    <p v-if="error" class="ui-banner settings-banner" data-tone="danger" role="alert">{{ error }} <button class="ui-button" data-variant="ghost" :disabled="loading || connection.phase !== 'connected'" @click="load">{{ t("retry") }}</button></p>
    <p v-for="failure in view?.errors" :key="failure.providerId" class="ui-banner settings-banner" data-tone="warning">{{ failure.providerId }}: {{ failure.message }}</p>
    <div class="settings-list-toolbar">
      <label class="ui-field-wrap"><Search aria-hidden="true" /><input v-model="search" class="ui-field" type="search" :placeholder="t('search')" :aria-label="t('search')" /></label>
      <div v-if="showFilters" class="settings-provider-overview">
        <div class="ui-segmented settings-provider-filter" role="group" :aria-label="t('providerFilter')">
          <button v-for="item in filterOptions" :key="item.value" type="button" :aria-pressed="filter === item.value" @click="filter = item.value">{{ item.label }}</button>
        </div>
        <span class="ui-badge settings-provider-total" data-size="sm" :title="t('models')">{{ t("modelCount", { count: totalModels }) }}</span>
      </div>
      <button class="ui-button" data-variant="primary" :disabled="loading || connection.phase !== 'connected'" @click="router.push({ name: 'settings-provider-new' })"><Plus aria-hidden="true" />{{ t("add") }}</button>
    </div>
    <p v-if="loading && !view" class="ui-banner" role="status">{{ t("loading") }}</p>
    <div v-if="view" class="settings-panel settings-list">
      <button v-for="provider in providers" :key="provider.providerId" type="button" class="settings-row" @click="router.push({ name: 'settings-provider-detail', params: { providerId: provider.providerId } })">
        <span class="settings-status" :data-connected="provider.enabled !== false" aria-hidden="true" /><span class="settings-row-main"><strong>{{ provider.displayName }} <span v-if="provider.account" class="ui-badge">{{ t("oauth") }}</span> <span v-if="defaultProviderId === provider.providerId" class="ui-badge provider-default-badge" data-size="sm">{{ t("default") }}</span></strong><small>{{ provider.connection?.driverKind ?? provider.providerId }}</small></span><span class="settings-meta">{{ provider.enabled === false ? t("disabled") : t("connected") }} · {{ provider.models?.length ?? 0 }} {{ t("models") }}</span><ChevronRight :size="16" aria-hidden="true" />
      </button>
      <p v-if="!providers.length" class="settings-empty" role="status">{{ t(search.trim() || filter !== 'all' ? 'noResults' : 'noProviders') }}</p>
    </div>
  </article>
</template>

<style scoped>
.settings-provider-overview { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); }
.settings-provider-total { background: var(--primary-soft); color: var(--primary-ink); }
.provider-default-badge { background: var(--primary-soft); color: var(--primary-ink); }
</style>
