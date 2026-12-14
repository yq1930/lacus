import { ref } from "vue"
import { defineStore } from "pinia"
import { readManagement, readUsage } from "../rpc/management"
import { readAck } from "../rpc/read"
import { useConnectionStore } from "./connection"
import { useModelsStore } from "./models"

/** The signed-in account and its plan as shown in the sidebar. */
export const useAccountStore = defineStore("account", () => {
  const connection = useConnectionStore()
  const providerId = ref<string>()
  const name = ref<string>()
  const email = ref<string>()
  const plan = ref<string>()
  const loaded = ref(false)

  /** Reads the account provider's identity and plan. A setup without one, or signed out, leaves them unset. */
  async function refresh(): Promise<void> {
    try {
      const view = await connection.client.call("provider.management", {}, readManagement)
      const provider = view.providers.find((candidate) => candidate.credentialAuthority === "account")
      const state = provider?.account?.state
      providerId.value = provider?.providerId
      name.value = state?.authenticated ? state.identity?.name ?? state.identity?.email ?? state.preview : undefined
      email.value = state?.authenticated ? state.identity?.email : undefined
      // The plan comes from the account service, which may be out of reach:
      // a failed read leaves the plan unknown, not the operator signed out.
      plan.value = name.value === undefined || provider === undefined ? undefined
        : await connection.client.call("account.usage", { providerId: provider.providerId }, readUsage).then((usage) => usage.plan?.name, () => undefined)
    } catch {
      providerId.value = undefined
      name.value = undefined
      email.value = undefined
      plan.value = undefined
    } finally { loaded.value = true }
  }

  async function signOut(): Promise<void> {
    if (providerId.value === undefined) return
    await connection.client.call("account.logout", { providerId: providerId.value }, readAck)
    await Promise.all([refresh(), useModelsStore().load()])
  }

  return { providerId, name, email, plan, loaded, refresh, signOut }
})
