import { computed, type ComputedRef, type Ref } from "vue"
import { useRouter } from "vue-router"
import { useI18n } from "vue-i18n"
import { copyText } from "../../clipboard"
import { soloWindow } from "../../desktop"
import { replyWords } from "../../reply-words"
import { maskSecrets } from "../../secret-mask"
import { goalCall, goalJudge, goalObjective, parseGoalRequest, type Goal } from "../../goal"
import { parseLoopRequest } from "../../repeat"
import { MAIN_BRANCH, type ContextUsage, type SessionSummary } from "../../rpc/protocol"
import { useChatStore, type SessionView } from "../../stores/chat"
import { useConnectionStore } from "../../stores/connection"
import { useModelsStore } from "../../stores/models"
import { usePreferencesStore } from "../../stores/preferences"
import { useSessionsStore } from "../../stores/sessions"
import { useToastStore } from "../../stores/toast"
import { usePanesStore } from "../../stores/panes"
import { useUiStore, type Pane } from "../../stores/ui"
import { useComposerDrafts } from "./composer/composer-drafts"
import { formatTokens } from "./composer/usage-format"
import { goalStatusWords } from "./goal-words"
import { loopInterval, loopNext, loopPace } from "./loop-words"

export type ReplyCodeBlock = {
  index: number
  language: string
  code: string
  lines: number
  preview: string
}

/** Extracts top-level fenced code blocks (backtick or tilde) from Markdown text. */
export function extractCodeBlocks(markdown: string): ReplyCodeBlock[] {
  const lines = markdown.replace(/\r\n?/g, "\n").split("\n")
  const blocks: ReplyCodeBlock[] = []
  let fenceChar: "`" | "~" | undefined
  let fenceLen = 0
  let language = ""
  let body: string[] = []
  for (const line of lines) {
    const trimmed = line.trimStart()
    if (fenceChar === undefined) {
      const match = /^(`{3,}|~{3,})(.*)$/.exec(trimmed)
      if (match !== null) {
        const marker = match[1]!
        const ch = marker[0] as "`" | "~"
        const rest = match[2]!.trim()
        // Skip single-line inline spans like ```code``` on backtick fences.
        if (ch === "`" && rest.includes("`")) continue
        fenceChar = ch
        fenceLen = marker.length
        language = rest.split(/\s+/)[0] ?? ""
        body = []
      }
      continue
    }
    const closeMatch = fenceChar === "`" ? /^`{3,}\s*$/.exec(trimmed) : /^~{3,}\s*$/.exec(trimmed)
    if (closeMatch !== null && trimmed.trim().length >= fenceLen) {
      const code = body.join("\n")
      const previewLine = body.find((item) => item.trim() !== "")?.trim() ?? ""
      blocks.push({
        index: blocks.length + 1,
        language,
        code,
        lines: body.length,
        preview: previewLine.length > 72 ? `${previewLine.slice(0, 72)}…` : previewLine,
      })
      fenceChar = undefined
      fenceLen = 0
      language = ""
      body = []
      continue
    }
    body.push(line)
  }
  return blocks
}

export type Aside = { id: number; question: string; wire?: string; answer?: string; error?: string }
const MAX_ASIDE_HISTORY = 20
/** Side questions asked on this page, counted across its Session pages so an answer finds its own. */
let asked = 0

/**
 * The Session page's own composer commands — /compact, /usage, /fork, /goal,
 * /effort, /rename, /btw, /status, /copy, /diff, /export and /workflow — each offered only where
 * the Session serves what it needs, with results and failures reported as
 * notices; `review` is the next steps' Review, which sends what a typed /review
 * does. `confirm` asks before a fork; `askTitle` opens the rename dialog;
 * `askExport` the export dialog, with the file name typed after /export;
 * `contextUsage` is the composer's meter, which /compact refreshes.
 */
export function useSessionCommands(options: {
  sessionId: () => string
  pane?: () => Pane | undefined
  view: ComputedRef<SessionView | undefined>
  summary: ComputedRef<SessionSummary | undefined>
  contextUsage: Ref<ContextUsage | undefined>
  confirm: (message: string, options: { confirmLabel: string }) => Promise<boolean | undefined>
  askTitle: () => void
  askExport: (fileName: string) => void
  askCopy?: (markdown: string, blocks: ReplyCodeBlock[]) => void
}) {
  const { sessionId, pane, view, summary, contextUsage, confirm, askTitle, askExport, askCopy } = options
  const { t, locale } = useI18n()
  const chat = useChatStore()
  const connection = useConnectionStore()
  const models = useModelsStore()
  const preferences = usePreferencesStore()
  const sessions = useSessionsStore()
  const toast = useToastStore()
  const panes = usePanesStore()
  const ui = useUiStore()
  const router = useRouter()
  const drafts = useComposerDrafts()

  /** The reasoning effort values the main line's model accepts; undefined until the models are read or when it has none. */
  const effortChoices = computed(() => {
    const model = view.value?.model
    if (model === undefined) return undefined
    const entry = models.providers?.find((provider) => provider.providerId === model.providerId)?.models.find((candidate) => candidate.id === model.modelId)
    return entry?.reasoningEfforts
  })
  /** The service tiers the main line's model accepts; undefined until the models are read or when it has none. */
  const tierChoices = computed(() => {
    const model = view.value?.model
    if (model === undefined) return undefined
    return models.infoOf(model)?.serviceTiers
  })
  const commands = computed(() => {
    const session = view.value
    if (session?.status !== "ready") return undefined
    return {
      compact: session.methods.includes("session.context.compact") ? compact : undefined,
      usage: session.methods.includes("session.context.usage") ? usage : undefined,
      fork: connection.supports("session.fork") && session.lastTurnEnd !== undefined ? fork : undefined,
      goal: session.methods.includes("session.goal.set") ? goal : undefined,
      loop: session.methods.includes("session.repeat.set") ? loop : undefined,
      effort: effortChoices.value !== undefined && effortChoices.value.length > 0 ? effort : undefined,
      tier: tierChoices.value !== undefined && tierChoices.value.length > 0 && connection.supports("session.model.update") ? tier : undefined,
      review,
      rename: session.methods.includes("session.rename") ? rename : undefined,
      btw: session.methods.includes("session.btw.ask") ? btw : undefined,
      status,
      copy: copyLastReply,
      diff: () => panes.show(sessionId(), "changes"),
      export: (words: string) => askExport(words.trim()),
      workflow: !soloWindow && (connection.supports("runtime.list") || connection.supports("workflow.list")) ? workflow : undefined,
    }
  })

  function failure(cause: unknown): void {
    toast.push({ tone: "danger", title: t("command.failed"), description: cause instanceof Error ? cause.message : String(cause) })
  }

  async function compact(words = ""): Promise<boolean> {
    const id = sessionId()
    const focus = words.trim() || undefined
    try {
      const result = await chat.compact(id, focus)
      if (result.status === "completed") {
        toast.push({ tone: "success", title: t("command.compacted") })
        if (sessionId() === id && view.value?.methods.includes("session.context.usage")) {
          try {
            const reading = await chat.usage(id)
            if (sessionId() === id) contextUsage.value = reading
          } catch {
            // Compaction already succeeded; leave the last usage reading until the next refresh.
          }
        }
      }
      else toast.push({ tone: "info", title: t("command.compactSkipped"), description: result.reason })
      return true
    } catch (cause) {
      failure(cause)
      return false
    }
  }

  /** `/usage`'s one line, as the TUI words it. */
  function usageLine(reading: ContextUsage): string {
    const input = Math.round(reading.estimatedInputTokens)
    const window = Math.round(reading.contextWindow)
    return t("command.usage", {
      input: input.toLocaleString(),
      window: window.toLocaleString(),
      percent: window > 0 ? Math.floor((input * 100) / window) : 0,
      basis: reading.baselineSource === "provider_baseline" ? t("command.basisProvider") : t("command.basisEstimated"),
      output: Math.round(reading.outputTokens).toLocaleString(),
      threshold: Math.round(reading.thresholdTokens).toLocaleString(),
    })
  }

  async function usage(): Promise<boolean> {
    try {
      toast.push({ tone: "info", title: t("command.usageTitle"), description: usageLine(await chat.usage(sessionId())) })
      return true
    } catch (cause) {
      failure(cause)
      return false
    }
  }

  /** `/goal` with no words: the goal in force on main. */
  function showGoal(current: Goal | undefined): void {
    if (current === undefined) {
      toast.push({ tone: "info", title: t("goal.none") })
      return
    }
    toast.push({
      tone: "info",
      title: `${t("goal.line", { status: goalStatusWords(current.status, t) })}${current.evaluator ? ` · ${t("goal.evaluator")}` : ""}`,
      description: current.objective,
    })
  }

  async function goal(words: string): Promise<boolean> {
    const request = parseGoalRequest(words)
    if (request === undefined) {
      toast.push({ tone: "info", title: t("goal.usage") })
      return false
    }
    const current = view.value?.goal
    const call = goalCall(request, current)
    if (call === undefined) {
      showGoal(current)
      return true
    }
    try {
      const judge = goalJudge(request)
      await chat.writeGoal(sessionId(), call, goalObjective(request), judge)
      toast.push({ tone: "success", title: `${t("goal.sent", { action: t(`goal.action.${call}`) })}${judge === "evaluator" ? ` · ${t("goal.evaluator")}` : ""}` })
      return true
    } catch (cause) {
      failure(cause)
      return false
    }
  }

  /**
   * `/loop` with no words shows the main line's loop; `/loop stop` ends it; `/loop 5m PROMPT` runs the
   * prompt now and every five minutes, and `/loop PROMPT` lets the model pick when it runs again.
   */
  async function loop(words: string): Promise<boolean> {
    const request = parseLoopRequest(words)
    if (request === undefined) {
      toast.push({ tone: "info", title: t("loop.usage") })
      return false
    }
    const current = view.value?.loop
    if (request.form === "show") {
      if (current === undefined) toast.push({ tone: "info", title: t("loop.none"), description: t("loop.usage") })
      else {
        const runs = t("loop.runs", { count: current.runs })
        const next = loopNext(current, view.value?.running === true, Date.now(), locale.value, t)
        toast.push({ tone: "info", title: t("loop.line", { pace: loopPace(current, t), runs, next }), description: current.prompt })
      }
      return true
    }
    try {
      if (request.form === "stop") {
        if (current === undefined) {
          toast.push({ tone: "info", title: t("loop.none") })
          return true
        }
        await chat.writeLoop(sessionId(), { call: "clear" })
        toast.push({ tone: "success", title: t("loop.stopped") })
        return true
      }
      await chat.writeLoop(sessionId(), { call: "set", prompt: request.prompt, ...(request.every === undefined ? {} : { everySeconds: request.every }) })
      toast.push({ tone: "success", title: request.every === undefined ? t("loop.startedPaced") : t("loop.started", { interval: loopInterval(request.every, t) }) })
      return true
    } catch (cause) {
      failure(cause)
      return false
    }
  }

  /** `/effort` with no words lists the choices; `/effort VALUE` sets the main line's reasoning effort. */
  async function effort(words: string): Promise<boolean> {
    const choices = effortChoices.value
    const value = words.trim()
    if (choices === undefined) {
      toast.push({ tone: "info", title: t("command.effortUnavailable") })
      return false
    }
    if (value === "") {
      toast.push({ tone: "info", title: t("command.effortChoices", { choices: choices.join(", ") }) })
      return true
    }
    if (/\s/.test(value)) {
      toast.push({ tone: "info", title: t("command.effortUsage") })
      return false
    }
    if (value !== "default" && !choices.includes(value)) {
      toast.push({ tone: "danger", title: t("command.effortUnknown") })
      return false
    }
    const target = value === "default" && !choices.includes("default") ? undefined : value
    try {
      const outcome = await chat.setEffort(sessionId(), target)
      toast.push({ tone: "success", title: t("command.effortSet", { outcome, value: target ?? t("status.defaultEffort") }) })
      return true
    } catch (cause) {
      failure(cause)
      return false
    }
  }

  /** `/tier` with no words shows the current tier and choices; `/tier VALUE` sets the main line's service tier. */
  async function tier(words: string): Promise<boolean> {
    const choices = tierChoices.value
    const value = words.trim().toLowerCase()
    if (choices === undefined || choices.length === 0) {
      toast.push({ tone: "info", title: t("command.tierUnavailable") })
      return false
    }
    if (value === "") {
      const current = view.value?.serviceTier ?? t("status.defaultEffort")
      toast.push({ tone: "info", title: t("command.tierCurrent", { tier: current, choices: choices.join(", ") }) })
      return true
    }
    if (/\s/.test(value) || value.includes(",")) {
      toast.push({ tone: "info", title: t("command.tierUsage") })
      return false
    }
    if (value !== "default" && !choices.includes(value)) {
      toast.push({ tone: "danger", title: t("command.tierUnknown", { choices: choices.join(", ") }) })
      return false
    }
    const target = value === "default" && !choices.includes("default") ? undefined : value
    try {
      const outcome = await chat.setServiceTier(sessionId(), target)
      toast.push({ tone: "success", title: t("command.tierSet", { outcome, value: target ?? t("status.defaultEffort") }) })
      return true
    } catch (cause) {
      failure(cause)
      return false
    }
  }

  /** The next steps' Review: asks the main line for the review a typed `/review [focus]` asks for, as Codex's /review does. */
  async function review(focus: string): Promise<boolean> {
    const prompt = focus === "" ? t("review.prompt") : `${t("review.prompt")}\n\n${t("review.focus", { focus })}`
    try {
      await chat.submit(sessionId(), MAIN_BRANCH, prompt)
      return true
    } catch (cause) {
      failure(cause)
      return false
    }
  }

  /** `/rename` with no words asks for the title; `/rename TITLE` sets it. */
  async function rename(words: string): Promise<boolean> {
    const title = words.trim()
    if (title === "") {
      askTitle()
      return true
    }
    try {
      await sessions.rename(sessionId(), title)
      toast.push({ tone: "success", title: t("command.renamed", { title }) })
      return true
    } catch (cause) {
      failure(cause)
      return false
    }
  }

  /** Multi-turn `/btw` history stack for this Session; survives dismiss and page switches. */
  const shown = computed(() => drafts.keep(`session:${sessionId()}:aside`, () => ({
    open: false,
    history: [] as Aside[],
    index: -1,
  })))
  const aside = computed<Aside | undefined>({
    get: () => {
      const slot = shown.value
      if (!slot.open || slot.index < 0 || slot.index >= slot.history.length) return undefined
      return slot.history[slot.index]
    },
    set: (value) => {
      const slot = shown.value
      if (value === undefined) {
        slot.open = false
      } else {
        const existing = slot.history.findIndex((item) => item.id === value.id)
        if (existing >= 0) {
          slot.history[existing] = value
          slot.index = existing
        } else {
          slot.history.push(value)
          if (slot.history.length > MAX_ASIDE_HISTORY) slot.history.shift()
          slot.index = slot.history.length - 1
        }
        slot.open = true
      }
    },
  })
  const asideHistory = computed(() => {
    const slot = shown.value
    const count = slot.history.length
    const index = slot.index
    return {
      count,
      index,
      canPrev: index > 0,
      canNext: index >= 0 && index < count - 1,
      prev: () => { if (slot.index > 0) slot.index -= 1 },
      next: () => { if (slot.index < slot.history.length - 1) slot.index += 1 },
      reopen: () => {
        if (slot.history.length === 0) return false
        if (slot.index < 0 || slot.index >= slot.history.length) slot.index = slot.history.length - 1
        slot.open = true
        return true
      },
    }
  })

  /** `/btw QUESTION`: asks beside the work; optional `wireQuestion` carries prior `/btw` Q&A context for follow-ups. */
  async function askAsideWords(question: string, wireQuestion?: string): Promise<boolean> {
    const slot = shown.value
    const id = ++asked
    const wire = wireQuestion === undefined ? {} : { wire: wireQuestion }
    slot.history.push({ id, question, ...wire })
    if (slot.history.length > MAX_ASIDE_HISTORY) slot.history.shift()
    slot.index = slot.history.length - 1
    slot.open = true
    const updateEntry = (next: Aside): void => {
      const idx = slot.history.findIndex((item) => item.id === id)
      if (idx >= 0) slot.history[idx] = next
    }
    try {
      const answer = await chat.askAside(sessionId(), wireQuestion ?? question)
      updateEntry({ id, question, ...wire, answer })
      return true
    } catch (cause) {
      updateEntry({ id, question, ...wire, error: cause instanceof Error ? cause.message : String(cause) })
      return false
    }
  }

  async function btw(words: string): Promise<boolean> {
    const question = words.trim()
    if (question === "") {
      if (asideHistory.value.reopen()) return true
      toast.push({ tone: "info", title: t("aside.empty") })
      return false
    }
    return askAsideWords(question)
  }

  /** `/status`: the main line's model, mode, context and workspace in one notice. */
  function status(): void {
    const session = view.value
    if (session === undefined) return
    const model = session.model
    const provider = models.providers?.find((candidate) => candidate.providerId === model?.providerId)
    const modelName = provider?.models.find((candidate) => candidate.id === model?.modelId)?.name ?? model?.modelId
    const mode = session.planning ? t("composer.mode.plan") : session.permission ? t(`composer.mode.${session.permission.preset}`) : undefined
    const reading = contextUsage.value
    const lines = [
      t("status.model", { model: [provider?.name, modelName].filter(Boolean).join(" / ") || "—", effort: session.reasoningEffort ?? t("status.defaultEffort") }),
      ...(mode === undefined ? [] : [t("status.mode", { mode })]),
      ...(reading === undefined || reading.contextWindow <= 0 ? [] : [t("status.context", { input: formatTokens(reading.estimatedInputTokens), window: formatTokens(reading.contextWindow), percent: Math.floor((reading.estimatedInputTokens * 100) / reading.contextWindow) })]),
      ...(reading === undefined || reading.thresholdTokens <= 0 ? [] : [t("status.compactAt", { threshold: formatTokens(reading.thresholdTokens) })]),
      ...(summary.value ? [t("status.workspace", { cwd: summary.value.cwd })] : []),
      t("status.session", { id: sessionId().slice(0, 8), version: connection.hello?.serverVersion ?? "" }),
    ]
    toast.push({ tone: "info", title: t("status.title"), description: lines.join("\n") })
  }

  /** `/copy [block]`: copies the last reply as Markdown, a numbered code block, or opens the block picker. */
  async function copyLastReply(words = ""): Promise<boolean> {
    const reply = [...(view.value?.rows ?? [])].reverse().find((row) => row.kind === "assistant" && row.text.trim() !== "")
    if (reply?.kind !== "assistant") {
      toast.push({ tone: "info", title: t("copy.none") })
      return true
    }
    const markdown = replyWords(reply.text, t)
    const blocks = extractCodeBlocks(markdown)
    const arg = words.trim()
    if (arg !== "" && arg !== "0" && arg.toLowerCase() !== "full") {
      const index = Number(arg)
      if (!Number.isInteger(index) || index < 1 || index > blocks.length) {
        toast.push({ tone: "info", title: t("copy.blockOutOfRange", { count: blocks.length }) })
        return false
      }
      const chosen = blocks[index - 1]!.code
      try {
        await copyText(preferences.maskSecrets ? maskSecrets(chosen) : chosen)
        toast.push({ tone: "success", title: t("copy.blockCopied", { index }) })
        return true
      } catch (cause) {
        failure(cause)
        return false
      }
    }
    if (arg === "" && blocks.length > 0 && askCopy !== undefined) {
      askCopy(markdown, blocks)
      return true
    }
    try {
      await copyText(preferences.maskSecrets ? maskSecrets(markdown) : markdown)
      toast.push({ tone: "success", title: t("copy.done") })
      return true
    } catch (cause) {
      failure(cause)
      return false
    }
  }

  /** `/workflow`: the Workflows page for this Session's workspace; a run started there reports to this Session. */
  function workflow(): void {
    const cwd = summary.value?.cwd
    void router.push({ name: "workflows", query: { ...(cwd === undefined || sessions.isScratch(cwd) ? {} : { cwd }), session: sessionId() } })
  }

  async function fork(): Promise<boolean> {
    const at = view.value?.lastTurnEnd
    if (at === undefined) return true
    if (!await confirm(t("fork.confirm"), { confirmLabel: t("fork.confirmLabel") })) return true
    return forkAt(at)
  }

  /** Forks the Session at `at`, a turn's end on main, and opens the new Session; false when it failed. */
  async function forkAt(at: number): Promise<boolean> {
    try {
      const forked = await chat.fork(sessionId(), at)
      sessions.announce()
      if (pane?.() === "split") {
        await sessions.refresh(true)
        ui.openSplit(forked)
      } else {
        void sessions.refresh()
        await router.push({ name: "chat-session", params: { sessionId: forked } })
      }
      return true
    } catch (cause) {
      failure(cause)
      return false
    }
  }

  return { commands, failure, forkAt, aside, asideHistory, askAside: askAsideWords }
}
