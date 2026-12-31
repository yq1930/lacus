import { computed, onBeforeUnmount, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import type { GitCheck, GitPullRequest } from "../rpc/git"
import { MAIN_BRANCH } from "../rpc/protocol"
import { useChatStore } from "../stores/chat"
import { useConnectionStore } from "../stores/connection"
import { useGitStore } from "../stores/git"
import { SubmitUnconfirmed } from "../stores/session-calls"
import { sessionName, useSessionsStore } from "../stores/sessions"
import { adopt, onStoredElsewhere } from "../stores/storage-sync"
import { useToastStore } from "../stores/toast"

/**
 * CI auto-fix, as Claude Code's desktop app offers it. For each Session the
 * operator turned it on for, the branch's pull request is read every few
 * minutes; once its checks have all finished and some failed, the Session is
 * asked to fix them. One set of failed runs is asked about once, a running
 * Session waits for a later round, and a pull request that merges or closes
 * ends the watch.
 */
const STORAGE_KEY = "lacus-web.autoFix.v1"
const FIRST_ROUND_MS = 20_000
const ROUND_MS = 2 * 60_000

/** A watched Session and the failed runs it was last asked about. */
type Watch = { handled?: string }

function readWatched(): Record<string, Watch> {
  try {
    const value: unknown = JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "{}")
    if (value === null || typeof value !== "object" || Array.isArray(value)) return {}
    return Object.fromEntries(Object.entries(value).flatMap(([sessionId, item]) => {
      if (item === null || typeof item !== "object") return []
      const handled = (item as Record<string, unknown>).handled
      return [[sessionId, typeof handled === "string" ? { handled } : {}]]
    }))
  } catch {
    return {}
  }
}

const watched = ref<Record<string, Watch>>(readWatched())
watch(watched, (value) => {
  try { localStorage.setItem(STORAGE_KEY, JSON.stringify(value)) } catch { /* best effort */ }
}, { deep: true })
onStoredElsewhere(STORAGE_KEY, () => { adopt(watched, readWatched()) })

export function autoFixOn(sessionId: string): boolean {
  return watched.value[sessionId] !== undefined
}

export function setAutoFix(sessionId: string, on: boolean): void {
  const { [sessionId]: current, ...rest } = watched.value
  watched.value = on ? { ...rest, [sessionId]: current ?? {} } : rest
}

/** The failed checks once every check has finished, else undefined. */
export function failedChecks(pullRequest: GitPullRequest): GitCheck[] | undefined {
  if (pullRequest.state !== "open" || pullRequest.checks.some((check) => check.state === "pending")) return undefined
  const failed = pullRequest.checks.filter((check) => check.state === "failure")
  return failed.length === 0 ? undefined : failed
}

/** Names this set of failed runs: a new push runs the checks again under new links. */
function signature(failed: readonly GitCheck[]): string {
  return failed.map((check) => check.url ?? check.name).sort().join("\n")
}

/** `text` in a Markdown code fence longer than any run of backticks in it. */
function fenced(text: string): string {
  const fence = "`".repeat(Math.max(3, ...Array.from(text.matchAll(/`+/g), (run) => run[0].length + 1)))
  return `${fence}\n${text}\n${fence}`
}

/**
 * Asks `sessionId` to fix the failed checks of its pull request, and notes
 * them as asked about, so the watch does not ask again. The agent has no
 * GitLab token, so for a merge request the service reads the end of each
 * failed job's log and the prompt quotes it.
 */
export function useCiFix() {
  const { t } = useI18n()
  const chat = useChatStore()
  const connection = useConnectionStore()
  const git = useGitStore()
  const sessions = useSessionsStore()

  async function jobLogs(sessionId: string): Promise<string> {
    const cwd = sessions.byId.get(sessionId)?.cwd
    if (cwd === undefined || !connection.supports("git.pr.logs")) return ""
    const logs = await git.jobLogs(cwd).catch(() => [])
    return logs.map((job) => [`### ${job.name}`, ...(job.url ? [job.url] : []), job.error === undefined ? fenced(job.log) : t("autoFix.noLog", { error: job.error })].join("\n")).join("\n\n")
  }

  async function prompt(sessionId: string, pullRequest: GitPullRequest, checks: string): Promise<string> {
    if (pullRequest.provider !== "gitlab") return t("autoFix.prompt", { number: pullRequest.number, checks })
    const logs = await jobLogs(sessionId)
    const ask = t("autoFix.promptMr", { number: pullRequest.number, checks })
    return logs === "" ? ask : `${ask}\n\n${t("autoFix.logsMr")}\n\n${logs}`
  }

  async function requestFix(
    sessionId: string,
    pullRequest: GitPullRequest,
    failed: readonly GitCheck[],
    canSubmit?: () => boolean,
  ): Promise<boolean> {
    const checks = failed.map((check) => check.name).join(t("autoFix.separator"))
    const message = await prompt(sessionId, pullRequest, checks)
    if (canSubmit !== undefined && !canSubmit()) return false
    try {
      await chat.submit(sessionId, MAIN_BRANCH, message)
    } catch (cause) {
      if (cause instanceof SubmitUnconfirmed) {
        const current = watched.value[sessionId]
        if (current !== undefined) watched.value = { ...watched.value, [sessionId]: { ...current, handled: signature(failed) } }
      }
      throw cause
    }
    const current = watched.value[sessionId]
    if (current !== undefined) watched.value = { ...watched.value, [sessionId]: { ...current, handled: signature(failed) } }
    return true
  }

  return { requestFix }
}

/** Runs the rounds while some Session is watched. */
export function useAutoFix(): void {
  const { t } = useI18n()
  const chat = useChatStore()
  const connection = useConnectionStore()
  const sessions = useSessionsStore()
  const git = useGitStore()
  const toast = useToastStore()
  const { requestFix } = useCiFix()
  let timer: ReturnType<typeof setTimeout> | undefined
  let busy = false
  let unmounted = false

  function isSessionBusy(sessionId: string): boolean {
    const session = sessions.byId.get(sessionId)
    if (session?.running) return true
    const view = chat.views[sessionId]
    if (view === undefined) return (session?.pendingApprovals ?? 0) > 0
    return view.running
      || view.sessionRunning
      || view.criticActive !== undefined
      || view.approvals.length > 0
      || view.questions.length > 0
      || view.reviews.length > 0
      || (view.status !== "ready" && (session?.pendingApprovals ?? 0) > 0)
  }

  const enabled = computed(() => Object.keys(watched.value).length > 0 && connection.phase === "connected" && connection.supports("git.pr"))

  function schedule(delay: number): void {
    if (unmounted) return
    clearTimeout(timer)
    timer = enabled.value ? setTimeout(() => { void round() }, delay) : undefined
  }

  async function round(): Promise<void> {
    if (busy) return
    busy = true
    try {
      for (const sessionId of Object.keys(watched.value)) {
        if (unmounted || !enabled.value) break
        const session = sessions.byId.get(sessionId)
        if (session === undefined) {
          // Deleted or archived: the watch ends with it.
          if (sessions.loaded) setAutoFix(sessionId, false)
          continue
        }
        if (isSessionBusy(sessionId)) continue
        const view = await git.pullRequest(session.cwd).catch(() => undefined)
        if (unmounted || !enabled.value) break
        if (view?.available !== true || view.pullRequest === null) continue
        const pullRequest = view.pullRequest
        if (pullRequest.state !== "open") {
          setAutoFix(sessionId, false)
          continue
        }
        const failed = failedChecks(pullRequest)
        const sig = failed === undefined ? undefined : signature(failed)
        if (failed === undefined || sig === watched.value[sessionId]?.handled) continue
        const live = sessions.byId.get(sessionId)
        if (live === undefined || live.archived === true || isSessionBusy(sessionId)) continue
        try {
          const sent = await requestFix(
            sessionId,
            pullRequest,
            failed,
            () => {
              const currentSession = sessions.byId.get(sessionId)
              return !unmounted
                && enabled.value
                && watched.value[sessionId] !== undefined
                && watched.value[sessionId]?.handled !== sig
                && currentSession !== undefined
                && currentSession.archived !== true
                && !isSessionBusy(sessionId)
            },
          )
          if (!sent) continue
          if (unmounted || !enabled.value) break
          toast.push({ tone: "info", title: t(pullRequest.provider === "gitlab" ? "autoFix.sentMr" : "autoFix.sent", { number: pullRequest.number, name: sessionName(session) }) })
        } catch { /* asked again next round */ }
      }
    } finally {
      busy = false
      if (!unmounted) schedule(ROUND_MS)
    }
  }

  watch(enabled, () => schedule(FIRST_ROUND_MS), { immediate: true })
  onBeforeUnmount(() => {
    unmounted = true
    clearTimeout(timer)
    timer = undefined
  })
}
