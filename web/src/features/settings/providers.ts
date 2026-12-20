import { onMounted, ref, type Ref } from "vue"
import { readManagement, type ManagementProvider, type ManagementView } from "../../rpc/management"
import { useConnectionStore } from "../../stores/connection"
import { messageFrom, reloadSettingsOnReconnect } from "./context"

/** Whether a provider is set up: signed in, holding a credential, or switched on without needing one. */
export function configured(provider: ManagementProvider): boolean {
  return provider.account?.state.authenticated === true || provider.connection?.credentialConfigured === true || (provider.connection?.auth.type === "anonymous" && provider.enabled === true)
}

/** Whether the provider is the account, which the account page manages rather than the provider pages. */
export function isAccount(provider: ManagementProvider): boolean {
  return provider.credentialAuthority === "account"
}

/** Whether `query` appears in the provider's name or ID, ignoring case. */
export function matchesProvider(provider: ManagementProvider, query: string): boolean {
  return `${provider.displayName} ${provider.providerId}`.toLowerCase().includes(query.trim().toLowerCase())
}

/**
 * The provider pages' view of `provider.management`, for one provider or all.
 * It is read when the page opens and again after a reconnect, unless that
 * would replace an unsaved draft.
 */
export function useProviderManagement(providerId?: string, dirty?: Readonly<Ref<boolean>>) {
  const connection = useConnectionStore()
  const view = ref<ManagementView>()
  const loading = ref(true)
  const error = ref("")
  let loadSeq = 0
  async function load(): Promise<void> {
    const seq = ++loadSeq
    loading.value = true
    error.value = ""
    try {
      const next = await connection.client.call("provider.management", providerId ? { providerId } : {}, readManagement)
      if (seq !== loadSeq) return
      view.value = next
    } catch (cause) {
      if (seq !== loadSeq) return
      error.value = messageFrom(cause)
    } finally {
      if (seq === loadSeq) loading.value = false
    }
  }
  reloadSettingsOnReconnect(connection, load, dirty)
  onMounted(load)
  return { view, loading, error, load }
}
