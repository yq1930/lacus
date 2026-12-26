import { ref } from "vue"
import { defineStore } from "pinia"
import { readManagement, readUsage } from "../rpc/management"
import { readAck } from "../rpc/read"
import { ConnectionLost, RequestTimeout } from "../rpc/client"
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
  let refreshSeq = 0
  let planOwner: string | undefined

  /** Reads the account provider's identity and plan. A setup without one, or signed out, leaves them unset. */
  async function refresh(): Promise<void> {
    const seq = ++refreshSeq
    try {
      const view = await connection.client.call("provider.management", {}, readManagement)
      if (seq !== refreshSeq) return
      const provider = view.providers.find((candidate) => candidate.credentialAuthority === "account")
      const state = provider?.account?.state
      const nextName = state?.authenticated ? state.identity?.name ?? state.identity?.email ?? state.preview : undefined
      providerId.value = provider?.providerId
      name.value = nextName
      email.value = state?.authenticated ? state.identity?.email : undefined
      // The plan comes from the account service, which may be out of reach:
      // a failed read leaves the plan unknown, not the operator signed out.
      if (nextName === undefined || provider === undefined) {
        plan.value = undefined
        planOwner = undefined
        return
      }
      const identity = state?.identity
      const owner = identity !== undefined
        ? JSON.stringify(["identity", provider.providerId, identity.issuer, identity.subject])
        : JSON.stringify(["display", provider.providerId, nextName, email.value])
      // A plan belongs to one account; do not show the previous one while the new usage is loading.
      if (planOwner !== owner) {
        plan.value = undefined
        planOwner = owner
      }
      const usage = await connection.client.call("account.usage", { providerId: provider.providerId }, readUsage).then(
        (value) => ({ ok: true as const, plan: value.plan?.name }),
        (cause: unknown) => ({ ok: false as const, transient: cause instanceof ConnectionLost || cause instanceof RequestTimeout }),
      )
      if (seq !== refreshSeq) return
      if (usage.ok) plan.value = usage.plan
      else if (!usage.transient) plan.value = undefined
    } catch (cause) {
      if (seq !== refreshSeq) return
      if (!(cause instanceof ConnectionLost || cause instanceof RequestTimeout)) {
        providerId.value = undefined
        name.value = undefined
        email.value = undefined
        plan.value = undefined
        planOwner = undefined
      }
    } finally { if (seq === refreshSeq) loaded.value = true }
  }

  async function signOut(): Promise<void> {
    if (providerId.value === undefined) return
    await connection.client.call("account.logout", { providerId: providerId.value }, readAck)
    await Promise.all([refresh(), useModelsStore().load()])
  }

  return { providerId, name, email, plan, loaded, refresh, signOut }
})
