<script setup lang="ts">
import { computed, onBeforeUnmount, ref } from "vue"
import { useRoute, useRouter } from "vue-router"
import { useI18n } from "vue-i18n"
import { RefreshCw } from "lucide-vue-next"
import ConfirmDialog from "../../components/ConfirmDialog.vue"
import { settingsMessages } from "../../i18n/settings"
import type { ManagementProvider } from "../../rpc/management"
import { readAck } from "../../rpc/read"
import { useConnectionStore } from "../../stores/connection"
import { useModelsStore } from "../../stores/models"
import ProviderAuthFlow from "./ProviderAuthFlow.vue"
import ProviderConnectionForm from "./ProviderConnectionForm.vue"
import ProviderModels from "./ProviderModels.vue"
import SettingsSubpageHeader from "./SettingsSubpageHeader.vue"
import { bindSettingsDirty, messageFrom } from "./context"
import { configured, useProviderManagement } from "./providers"

const { t } = useI18n({ messages: settingsMessages })
const route = useRoute()
const router = useRouter()
const connection = useConnectionStore()
const providerId = typeof route.params.providerId === "string" ? route.params.providerId : ""
const busy = ref(false)
const tab = ref<"connection" | "models">("connection")
const connectionDirty = ref(false)
const modelDirty = ref(false)
const formKey = ref(0)
const confirm = ref<InstanceType<typeof ConfirmDialog>>()
let unmounted = false
const dirty = computed(() => connectionDirty.value || modelDirty.value)
bindSettingsDirty(dirty)
const { view, loading, error, load } = useProviderManagement(providerId, dirty)
const detail = computed(() => view.value?.providers.find((provider) => provider.providerId === providerId))
const missing = computed(() => view.value && !detail.value ? view.value.errors.find((failure) => failure.providerId === providerId)?.message ?? t("unavailable") : "")
const locked = computed(() => busy.value || dirty.value || connection.phase !== "connected")
const deleteLocked = computed(() => busy.value || connection.phase !== "connected")
const canDelete = computed(() => {
  const current = detail.value
  if (!current || !current.actions.includes("delete")) return false
  if (current.credentialAuthority !== "static") return false
  return current.source !== "builtin" || configured(current)
})

async function updated(provider: ManagementProvider): Promise<void> {
  const providers = view.value?.providers
  if (!providers) return
  const index = providers.findIndex((p) => p.providerId === provider.providerId)
  if (index >= 0) providers[index] = provider
  else providers.push(provider)
  if (!unmounted) await useModelsStore().load(true)
}
async function saved(provider: ManagementProvider): Promise<void> {
  connectionDirty.value = false
  await updated(provider)
  if (unmounted) return
  ++formKey.value
}
async function discard(): Promise<boolean> {
  if (dirty.value && !await confirm.value?.open(t("discard"))) return false
  connectionDirty.value = false
  modelDirty.value = false
  return true
}
async function changeTab(next: "connection" | "models"): Promise<void> {
  if (unmounted || busy.value || tab.value === next) return
  if (!await discard() || unmounted || busy.value) return
  tab.value = next
}
async function reload(): Promise<void> {
  if (unmounted || busy.value) return
  if (!await discard() || unmounted || busy.value) return
  await load()
  if (!unmounted) ++formKey.value
}
async function refresh(): Promise<void> {
  if (!detail.value || locked.value) return
  busy.value = true
  error.value = ""
  try {
    await connection.client.call("provider.refresh", { providerId }, readAck)
    if (!unmounted) await Promise.all([load(), useModelsStore().load(true)])
  } catch (cause) { if (!unmounted) error.value = messageFrom(cause) }
  finally { if (!unmounted) busy.value = false }
}
async function remove(logout = false): Promise<void> {
  const current = detail.value
  const namespace = current?.account?.namespace
  const actionLocked = logout ? locked.value : deleteLocked.value
  if (!current || actionLocked || (logout && !namespace) || !await confirm.value?.open(t(logout ? "signOutConfirm" : "deleteConfirm"), { confirmLabel: t(logout ? "signOut" : "remove") })) return
  const latest = detail.value
  if (unmounted || (logout ? locked.value : deleteLocked.value) || latest?.providerId !== current.providerId || latest.version !== current.version) return
  busy.value = true
  error.value = ""
  try {
    if (logout) await connection.client.call(`${namespace}.logout`, namespace === "account" ? { providerId } : {}, readAck)
    else await connection.client.call("provider.delete", { providerId, expectedVersion: current.version }, readAck)
    if (!unmounted) {
      if (!logout) {
        connectionDirty.value = false
        modelDirty.value = false
      }
      await useModelsStore().load(true)
      if (!unmounted) {
        if (logout) await load()
        else await router.push({ name: "settings-providers" })
      }
    }
  } catch (cause) { if (!unmounted) error.value = messageFrom(cause) }
  finally { if (!unmounted) busy.value = false }
}
onBeforeUnmount(() => {
  unmounted = true
})
</script>

<template>
  <article class="settings-page">
    <ConfirmDialog ref="confirm" />
    <div class="provider-sticky-header settings-sticky-top">
      <SettingsSubpageHeader :title="detail?.displayName ?? providerId" :subtitle="detail?.providerId" :back="{ name: 'settings-providers' }">
        <template #actions>
          <button v-if="detail?.actions.includes('refresh')" type="button" class="ui-button" data-variant="secondary" :disabled="locked" @click="refresh"><RefreshCw :size="14" aria-hidden="true" />{{ t("refresh") }}</button>
          <button v-if="canDelete" type="button" class="ui-button" data-variant="danger-ghost" :disabled="deleteLocked" @click="remove()">{{ t("remove") }}</button>
        </template>
      </SettingsSubpageHeader>
      <nav v-if="detail" class="provider-tabs ui-segmented" :aria-label="t('providers')"><button type="button" :disabled="busy" :aria-pressed="tab === 'connection'" @click="changeTab('connection')">{{ t("connection") }}</button><button type="button" :disabled="busy" :aria-pressed="tab === 'models'" @click="changeTab('models')">{{ t("models") }} ({{ detail.models?.length ?? 0 }})</button></nav>
    </div>
    <p v-if="connection.phase === 'reconnecting'" class="ui-banner settings-banner" role="status">{{ t("page.reconnecting") }}</p>
    <p v-if="loading || busy" class="ui-banner settings-banner" role="status">{{ t(busy ? "working" : "loading") }}</p>
    <p v-if="error || missing" class="ui-banner settings-banner" data-tone="danger" role="alert">{{ error || missing }} <button class="ui-button" data-variant="ghost" :disabled="loading || connection.phase !== 'connected'" @click="load">{{ t("retry") }}</button></p>
    <template v-if="detail">
      <template v-if="tab === 'connection'">
        <section v-if="detail.account" class="settings-card">
          <div v-if="detail.account.state.authenticated" class="settings-list-toolbar"><span>{{ detail.account.state.identity?.email ?? detail.account.state.preview ?? t("connected") }}</span><button type="button" class="ui-button" data-variant="secondary" :disabled="locked" @click="remove(true)">{{ t("signOut") }}</button></div>
          <ProviderAuthFlow v-else :key="detail.providerId" :provider="detail" @finished="load" />
        </section>
        <ProviderConnectionForm v-if="detail.connection && view" :key="`${detail.providerId}-${formKey}`" v-model:dirty="connectionDirty" :provider="detail" :drivers="view.drivers" @saved="saved" @reload="reload" />
      </template>
      <ProviderModels v-else :key="detail.providerId" v-model:dirty="modelDirty" :provider="detail" @updated="updated" />
    </template>
  </article>
</template>

<style scoped>
.provider-sticky-header { display: grid; gap: var(--space-3); margin: calc(-1 * var(--space-3)) calc(-1 * var(--settings-page-pad-x)) var(--space-5); padding: var(--space-3) var(--settings-page-pad-x); border-bottom: 1px solid var(--border); }
.provider-sticky-header :deep(.settings-subpage-header) { margin: 0; padding-bottom: var(--space-3); border-bottom: 1px solid var(--border); }
.provider-tabs { margin-bottom: 0; }
</style>
