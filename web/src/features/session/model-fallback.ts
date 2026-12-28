import { watch } from "vue"
import { useI18n } from "vue-i18n"
import type { ModelId } from "../../rpc/protocol"
import { useChatStore, type SessionView } from "../../stores/chat"
import { useModelsStore } from "../../stores/models"
import { useToastStore } from "../../stores/toast"

const STALE = /Model route changed|Model capabilities are not adopted|Managed account or model route changed/
const PROVIDER = /Provider not found|Provider credential is required|Invalid provider credential type|OAuth credential is missing|No current managed catalog|\bno_such_provider:|\btoken_expired:|ApiCall: HTTP 40[12]\b|\b(?:insufficient_quota|quota_exceeded|billing_error|credit_exhausted|invalid_api_key|authentication_error)\b/
const MODEL = /\b[Mm]odel is unavailable\b|Model has no declared|\bno_such_model:|ApiCall: HTTP 40[34]\b/

/**
 * What a failed request says about its model, from the App Server's resolver errors and the
 * provider failures it passes on (`ApiCall: HTTP …`, `(provider code: …)`): `stale` when the model
 * has to be selected again (its route or adopted capabilities changed), `model` when that model
 * cannot serve, `provider` when its provider cannot serve any (gone, or its credential, account or
 * quota failed). Undefined for every other failure (a long context, a refused prompt, a dropped
 * connection), which another model would not fix.
 */
export function unavailability(text: string): "stale" | "model" | "provider" | undefined {
  if (STALE.test(text)) return "stale"
  if (PROVIDER.test(text)) return "provider"
  if (MODEL.test(text)) return "model"
  return undefined
}

function same(left: ModelId, right: ModelId): boolean {
  return left.providerId === right.providerId && left.modelId === right.modelId
}

/** Sessions whose model is being replaced, so two pages of one Session do not both replace it. */
const switching = new Set<string>()
/** Live failures already weighed, by Session and turn: each is acted on once. */
const weighed = new Set<string>()
/** Weighed failures whose catalog re-read failed: revisited once the catalog loads again. */
const unverified = new Set<string>()
/**
 * What failed in this page, which no later switch picks: a provider id, or a provider and model id.
 * The catalog may still list them (an exhausted quota); the model menu still offers them.
 */
const failing = new Set<string>()
const failingKey = (model: ModelId) => `${model.providerId}\n${model.modelId}`

/**
 * Keeps a shown Session on a model that works. When its model is known to be unusable (the models
 * store read every catalog and the model is not among them), or its main line's turn failed live
 * because that model or its provider cannot serve, main takes a usable model (`models.fallback`, or
 * the same one again when it only has to be selected again) and a toast names it. Only while main is
 * idle, and nothing is sent again: the operator resends. The App Server never substitutes a model.
 */
export function useModelFallback(options: { view: () => SessionView | undefined; cwd: () => string | undefined }): void {
  const chat = useChatStore()
  const models = useModelsStore()
  const toast = useToastStore()
  const { t } = useI18n()
  /** Switches the App Server refused, per Session and target, so none is retried in a loop. */
  const refused = new Set<string>()

  watch([
    () => {
      const view = options.view()
      if (view?.status !== "ready") return ""
      return [view.sessionId, view.running, view.failedTurn?.turnId, view.model?.providerId, view.model?.modelId].join("\n")
    },
    () => models.providers,
    () => models.error,
  ], () => { void settle() }, { immediate: true })

  async function settle(): Promise<void> {
    const view = options.view()
    const current = view?.model
    if (view?.status !== "ready" || view.running || current === undefined || switching.has(view.sessionId)) return
    const sessionId = view.sessionId
    let reason: ReturnType<typeof unavailability>
    const failed = view.failedTurn
    const failureKey = failed === undefined ? undefined : `${sessionId}\n${failed.turnId}`
    if (failureKey !== undefined && unverified.has(failureKey) && models.error === "") {
      weighed.delete(failureKey)
      unverified.delete(failureKey)
    }
    if (failed !== undefined && failureKey !== undefined && !weighed.has(failureKey)) {
      weighed.add(failureKey)
      if (failed.model === undefined || same(failed.model, current)) reason = unavailability(failed.error)
    }
    if (reason === "provider") failing.add(current.providerId)
    if (reason === "model") failing.add(failingKey(current))
    if (reason === undefined && !models.unusable(current)) return
    switching.add(sessionId)
    try {
      // A failure can come from a change the store has not read yet: read the catalogs again.
      await models.load()
      // Without the catalogs the switch cannot be decided: revisit this failure once a load succeeds.
      if (failureKey !== undefined && models.error !== "") unverified.add(failureKey)
      let next: ModelId | undefined
      if (reason === "stale" && models.usable(current)) next = current
      else if (reason !== undefined || models.unusable(current)) next = await models.fallback(options.cwd() ?? "", current, (model) => failing.has(model.providerId) || failing.has(failingKey(model)))
      const now = options.view()
      if (next === undefined || now?.sessionId !== sessionId || now.running || now.model === undefined || !same(now.model, current)) return
      const target = `${sessionId}\n${next.providerId}\n${next.modelId}`
      if (refused.has(target)) return
      try {
        await chat.setModel(sessionId, next)
      } catch {
        refused.add(target)
        return
      }
      toast.push({
        tone: "info",
        title: same(next, current)
          ? t("composer.modelReselected", { model: models.nameOf(next) })
          : t("composer.modelSwitched", { from: models.nameOf(current), to: models.nameOf(next) }),
      })
    } catch {
      // The model menu still offers every usable model.
    } finally {
      switching.delete(sessionId)
    }
  }
}
