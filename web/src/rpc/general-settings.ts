import { ProtocolError, readSummaries } from "./read"
import type { ModelId, SessionSummary } from "./protocol"

type ObjectValue = Record<string, unknown>

function object(value: unknown): ObjectValue {
  if (value === null || typeof value !== "object" || Array.isArray(value)) throw new ProtocolError("Invalid settings reply: expected object")
  return value as ObjectValue
}
function string(value: unknown): string {
  if (typeof value !== "string") throw new ProtocolError("Invalid settings reply: expected string")
  return value
}
function boolean(value: unknown): boolean {
  if (typeof value !== "boolean") throw new ProtocolError("Invalid settings reply: expected boolean")
  return value
}
function number(value: unknown): number {
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0) throw new ProtocolError("Invalid settings reply: expected nonnegative integer")
  return value
}
function array<T>(value: unknown, read: (item: unknown) => T): T[] {
  if (!Array.isArray(value)) throw new ProtocolError("Invalid settings reply: expected array")
  return value.map(read)
}
function optionalString(value: unknown): string | undefined {
  return value === undefined || value === null ? undefined : string(value)
}
function choice<const T extends readonly string[]>(value: unknown, choices: T): T[number] {
  const text = string(value)
  if (!choices.includes(text)) throw new ProtocolError("Invalid settings reply: unknown option")
  return text as T[number]
}

export interface DefaultSelection extends ModelId { version: number }
export function readDefaultSelection(value: unknown): DefaultSelection | undefined {
  const source = object(value)
  return source.selection === null ? undefined : readSelectedModel(source.selection)
}
export function readSelectedModel(value: unknown): DefaultSelection {
  const source = object(value)
  return { providerId: string(source.provider_id), modelId: string(source.model_id), version: number(source.version) }
}

export type ModelPolicy = { mode: "agent" | "inherit" } | { mode: "fixed"; model: ModelId }
export type ModelPolicyView = { revision: string; policy: ModelPolicy }
export function readModelPolicy(value: unknown): ModelPolicyView {
  const source = object(value)
  const policy = object(source.policy)
  const mode = choice(policy.mode, ["agent", "inherit", "fixed"])
  if (mode !== "fixed") return { revision: string(source.revision), policy: { mode } }
  const model = object(policy.model)
  return { revision: string(source.revision), policy: { mode, model: { providerId: string(model.providerId), modelId: string(model.modelId) } } }
}

export type ExecShellView = { revision: string; executablePath: string | undefined; configError: string | undefined; shells: { executablePath: string; name: string }[] }
export function readExecShell(value: unknown): ExecShellView {
  const source = object(value)
  return { revision: string(source.revision), executablePath: optionalString(source.executablePath), configError: optionalString(source.configError), shells: array(source.shells, (item) => {
    const shell = object(item)
    return { executablePath: string(shell.executablePath), name: string(shell.name) }
  }) }
}

export type CommandRule = { command: string; match: "exact" | "prefix"; decision: "allow" | "deny" }
export type RulesView = { revision: string; commandRules: CommandRule[] }
export function readRules(value: unknown): RulesView {
  const source = object(value)
  return { revision: string(source.revision), commandRules: array(source.commandRules, (item) => {
    const rule = object(item)
    return { command: string(rule.command), match: choice(rule.match, ["exact", "prefix"]), decision: choice(rule.decision, ["allow", "deny"]) }
  }) }
}
export function readRevision(value: unknown): string { return string(object(value).revision) }

/** `source` is where the skill was found: `user`, `project` or `plugin:<name>`. */
export type SkillEntry = { id: string; source: string; name: string; description: string; filePath: string; allowedTools: string[]; enabled: boolean; shadowedBy: string | undefined; argumentHint: string | undefined; userInvocable: boolean; modelInvocable: boolean }
export type SkillIssue = { path: string; message: string }
export type SkillsView = { version: number; entries: SkillEntry[]; issues: SkillIssue[] }
export function readSkills(value: unknown): SkillsView {
  const source = object(value)
  return { version: number(source.version), entries: array(source.entries, (item) => {
    const skill = object(item)
    return { id: string(skill.id), source: string(skill.source), name: string(skill.name), description: string(skill.description), filePath: string(skill.filePath), allowedTools: array(skill.allowedTools, string), enabled: boolean(skill.enabled), shadowedBy: optionalString(skill.shadowedBy), argumentHint: optionalString(skill.argumentHint), userInvocable: skill.userInvocable === undefined ? true : boolean(skill.userInvocable), modelInvocable: skill.modelInvocable === undefined ? true : boolean(skill.modelInvocable) }
  }), issues: array(source.issues, (item) => {
    const issue = object(item)
    return { path: string(issue.path), message: string(issue.message) }
  }) }
}

export type SkillSource = { path: string } | { git: string; ref: string | undefined; commit: string }
function readSkillSource(value: unknown): SkillSource {
  const source = object(value)
  const path = optionalString(source.path)
  if (path !== undefined) return { path }
  return { git: string(source.git), ref: optionalString(source.ref), commit: string(source.commit) }
}
export function readSkillSourceText(source: SkillSource): string {
  if ("path" in source) return source.path
  return `${source.git}${source.ref === undefined ? "" : ` (${source.ref})`} @${source.commit.slice(0, 8)}`
}
export type SkillPreviewSkill = { path: string; name: string; description: string; revision: string }
export type SkillPreviewNamed = { path: string; name: string; by: string }
export type SkillPreview = { source: SkillSource; skills: SkillPreviewSkill[]; conflicts: SkillPreviewNamed[]; shadows: SkillPreviewNamed[]; issues: SkillIssue[] }
export function readSkillPreview(value: unknown): SkillPreview {
  const preview = object(value)
  const named = (item: unknown) => {
    const entry = object(item)
    return { path: string(entry.path), name: string(entry.name), by: string(entry.by) }
  }
  return {
    source: readSkillSource(preview.source),
    skills: array(preview.skills, (item) => {
      const skill = object(item)
      return { path: string(skill.path), name: string(skill.name), description: string(skill.description), revision: string(skill.revision) }
    }),
    conflicts: array(preview.conflicts, named),
    shadows: array(preview.shadows, named),
    issues: array(preview.issues, (item) => {
      const issue = object(item)
      return { path: string(issue.path), message: string(issue.message) }
    }),
  }
}
export type SkillInstallation = { id: string; source: SkillSource; revision: string; skills: { path: string; id: string }[] }
function readSkillInstallation(value: unknown): SkillInstallation {
  const installation = object(value)
  return {
    id: string(installation.id), source: readSkillSource(installation.source), revision: string(installation.revision),
    skills: array(installation.skills, (item) => {
      const skill = object(item)
      return { path: string(skill.path), id: string(skill.id) }
    }),
  }
}
export function readSkillInstallations(value: unknown): SkillInstallation[] {
  return array(object(value).installations, readSkillInstallation)
}
export type SkillInstallResult = { installation: SkillInstallation; previous: SkillInstallation | undefined; version: number; issues: SkillIssue[] }
export function readSkillInstall(value: unknown): SkillInstallResult {
  const result = object(value)
  return {
    installation: readSkillInstallation(result.installation),
    previous: result.previous === undefined ? undefined : readSkillInstallation(result.previous),
    version: number(result.version),
    issues: array(result.issues, (item) => {
      const issue = object(item)
      return { path: string(issue.path), message: string(issue.message) }
    }),
  }
}

export type PluginEntry = {
  name: string; use: string | undefined; off: boolean; locked: boolean; status: string | undefined; error: string | undefined
  candidates: { id: string; kinds: string[]; git: string | undefined; origin: { market: string; plugin: string } | undefined }[]
  refused: { kind: string; error: string }[]
}
export function readPlugins(value: unknown): PluginEntry[] {
  return array(value, (item) => {
    const plugin = object(item)
    return {
      name: string(plugin.name), use: optionalString(plugin.use), off: boolean(plugin.off), locked: boolean(plugin.locked), status: optionalString(plugin.status), error: optionalString(plugin.error),
      candidates: array(plugin.candidates, (item) => {
        const candidate = object(item)
        const source = candidate.source === undefined ? undefined : object(candidate.source)
        const origin = candidate.origin === undefined || candidate.origin === null ? undefined : object(candidate.origin)
        return {
          id: string(candidate.id), kinds: array(candidate.kinds, string), git: source === undefined ? undefined : optionalString(source.git),
          origin: origin === undefined ? undefined : { market: string(origin.market), plugin: string(origin.plugin) },
        }
      }),
      refused: plugin.refused === undefined ? [] : array(plugin.refused, (item) => {
        const refusal = object(item)
        return { kind: string(refusal.kind), error: string(refusal.error) }
      }),
    }
  })
}

/** Where a marketplace came from: its folder, or the Git repository it was cloned from. */
export type MarketSource = { path: string } | { git: string; ref: string | undefined; commit: string }
/** Where a marketplace entry installs from: the marketplace itself, another Git repository, or a source Lacus does not install. */
export type MarketPluginSource = { kind: "market" } | { kind: "git"; url: string; subdir: string | undefined } | { kind: "unsupported"; type: string }
/** What a marketplace entry's own files hold that Lacus runs. */
export type MarketComponents = { manifest: boolean; skills: number; mcp: boolean; hooks: boolean; code: boolean; commands: number; agents: number; lsp: boolean }
export type MarketPluginReason = "unsupported_source" | "nothing_usable"
export type MarketPlugin = {
  name: string
  displayName: string | undefined
  description: string | undefined
  version: string | undefined
  category: string | undefined
  author: string | undefined
  homepage: string | undefined
  keywords: string[]
  source: MarketPluginSource
  components: MarketComponents | undefined
  installable: boolean
  reason: MarketPluginReason | undefined
  installed: string[]
}
export type Market = {
  name: string
  description: string | undefined
  owner: string | undefined
  source: MarketSource
  updated: number
  plugins: MarketPlugin[]
  error: string | undefined
}
function readMarketSource(value: unknown): MarketSource {
  const source = object(value)
  const path = optionalString(source.path)
  if (path !== undefined) return { path }
  return { git: string(source.git), ref: optionalString(source.ref), commit: string(source.commit) }
}
function readMarketPluginSource(value: unknown): MarketPluginSource {
  const source = object(value)
  const kind = string(source.kind)
  if (kind === "market") return { kind }
  if (kind === "git") return { kind, url: string(source.url), subdir: optionalString(source.subdir) }
  if (kind === "unsupported") return { kind, type: string(source.type) }
  return { kind: "unsupported", type: kind }
}
function readMarketComponents(value: unknown): MarketComponents {
  const source = object(value)
  return {
    manifest: boolean(source.manifest),
    skills: number(source.skills),
    mcp: boolean(source.mcp),
    hooks: boolean(source.hooks),
    code: boolean(source.code),
    commands: number(source.commands),
    agents: number(source.agents),
    lsp: boolean(source.lsp),
  }
}
function readMarketPlugin(value: unknown): MarketPlugin {
  const plugin = object(value)
  const reason = optionalString(plugin.reason)
  return {
    name: string(plugin.name),
    displayName: optionalString(plugin.displayName),
    description: optionalString(plugin.description),
    version: optionalString(plugin.version),
    category: optionalString(plugin.category),
    author: optionalString(plugin.author),
    homepage: optionalString(plugin.homepage),
    keywords: plugin.keywords === undefined || plugin.keywords === null ? [] : array(plugin.keywords, string),
    source: readMarketPluginSource(plugin.source),
    components: plugin.components === undefined || plugin.components === null ? undefined : readMarketComponents(plugin.components),
    installable: boolean(plugin.installable),
    reason: reason === "unsupported_source" || reason === "nothing_usable" ? reason : undefined,
    installed: plugin.installed === undefined || plugin.installed === null ? [] : array(plugin.installed, string),
  }
}
export function readMarkets(value: unknown): Market[] {
  return array(object(value).markets, (item) => {
    const market = object(item)
    return {
      name: string(market.name),
      description: optionalString(market.description),
      owner: optionalString(market.owner),
      source: readMarketSource(market.source),
      updated: number(market.updated),
      plugins: array(market.plugins, readMarketPlugin),
      error: optionalString(market.error),
    }
  })
}
/** What `plugin.market.add` and `plugin.market.update` report: the marketplace's name, its plugin count and, for an update, whether it changed. */
export type MarketResult = { name: string; plugins: number; changed: boolean | undefined }
export function readMarketResult(value: unknown): MarketResult {
  const result = object(value)
  return { name: string(result.name), plugins: number(result.plugins), changed: result.changed === undefined ? undefined : boolean(result.changed) }
}

export type McpEntry = { id: string; source: "user" | "project" | "plugin"; enabled: boolean; transport: string; auth: string | undefined; referencedVariables: string[]; unsetVariables: string[] }
export type McpInvalidEntry = { id: string; source: "user" | "project" | "plugin"; error: string }
export type McpView = { userRevision: string; projectRevision: string | undefined; servers: McpEntry[]; invalid: McpInvalidEntry[]; errors: string[] }
export function readMcp(value: unknown): McpView {
  const source = object(value)
  return {
    userRevision: string(source.userRevision), projectRevision: optionalString(source.projectRevision),
    servers: array(source.servers, (item) => {
      const server = object(item)
      // A daemon older than these fields reports none.
      const variables = (value: unknown) => value === undefined ? [] : array(value, string)
      return { id: string(server.id), source: choice(server.source, ["user", "project", "plugin"]), enabled: boolean(server.enabled), transport: string(server.transport), auth: server.auth === undefined ? undefined : string(object(server.auth).status), referencedVariables: variables(server.referencedVariables), unsetVariables: variables(server.unsetVariables) }
    }),
    // A daemon older than this list reports no broken entries.
    invalid: source.invalid === undefined ? [] : array(source.invalid, (item) => {
      const entry = object(item)
      return { id: string(entry.id), source: choice(entry.source, ["user", "project", "plugin"]), error: string(entry.error) }
    }),
    errors: [source.userApplication, source.pluginApplication, source.projectApplication].flatMap((item) => {
      if (item === null) return []
      const state = object(item)
      return [optionalString(state.error), optionalString(state.cleanupError)].filter((error): error is string => error !== undefined)
    }),
  }
}

export type McpOAuthConfiguration = { clientId: string | undefined; callbackPort: number | undefined; scopes: string | undefined; metadataConfigured: boolean }
export type McpOAuthInput = { clientId?: string; callbackPort?: number; scopes?: string; authServerMetadataUrl?: string }
export type McpConfigurationPatch = {
  command?: string; args?: string[]; cwd?: string; url?: string; timeout?: number | null
  env?: Record<string, string | null>; headers?: Record<string, string | null>
  bearer?: { action: "set"; token: string } | { action: "remove" }
  oauth?: { action: "remove" } | { action: "set"; clientId?: string | null; callbackPort?: number | null; scopes?: string | null; authServerMetadataUrl?: string | null }
}
export type McpServerInput =
  | { type: "stdio"; command: string; args: string[]; cwd?: string; env: Record<string, string>; enabled: boolean; timeout?: number }
  | { type: "http" | "sse"; url: string; headers: Record<string, string>; enabled: boolean; auth?: { type: "bearer"; token: string }; oauth?: McpOAuthInput; timeout?: number }
export type McpConfiguration =
  | { type: "stdio"; command: string; argsCount: number; cwd: string | undefined; envNames: string[]; timeout: number | undefined; referencedVariables: string[]; unsetVariables: string[] }
  | { type: "http" | "sse"; endpoint: string; headerNames: string[]; authConfigured: boolean; oauthConfigured: boolean; oauth: McpOAuthConfiguration | undefined; timeout: number | undefined; referencedVariables: string[]; unsetVariables: string[] }
export function readMcpConfiguration(value: unknown): McpConfiguration {
  const source = object(value)
  const type = choice(source.type, ["stdio", "http", "sse"])
  const referencedVariables = source.referencedVariables === undefined ? [] : array(source.referencedVariables, string)
  const unsetVariables = source.unsetVariables === undefined ? [] : array(source.unsetVariables, string)
  const timeout = source.timeout === undefined || source.timeout === null ? undefined : number(source.timeout)
  if (type === "stdio") return { type, command: string(source.command), argsCount: number(source.argsCount), cwd: optionalString(source.cwd), envNames: array(source.envNames, string), timeout, referencedVariables, unsetVariables }
  const oauth = source.oauth === null ? undefined : object(source.oauth)
  return { type, endpoint: string(source.endpoint), headerNames: array(source.headerNames, string), authConfigured: boolean(source.authConfigured), oauthConfigured: boolean(source.oauthConfigured), oauth: oauth === undefined ? undefined : { clientId: optionalString(oauth.clientId), callbackPort: oauth.callbackPort === null ? undefined : number(oauth.callbackPort), scopes: optionalString(oauth.scopes), metadataConfigured: boolean(oauth.metadataConfigured) }, timeout, referencedVariables, unsetVariables }
}
export type McpEditableEntry = { revision: string | undefined; enabled: boolean; secretsInUserScope: boolean; configuration: McpConfiguration }
export function readMcpEditableEntry(value: unknown): McpEditableEntry {
  const source = object(value)
  return { revision: optionalString(source.revision), enabled: boolean(source.enabled), secretsInUserScope: source.secretsInUserScope === true, configuration: readMcpConfiguration(source.configuration) }
}
export type McpTool = { name: string; description: string | undefined }
function readMcpTool(value: unknown): McpTool {
  const source = object(value)
  return { name: string(source.name), description: optionalString(source.description) }
}
export type McpInspection = { enabled: boolean; configuration: McpConfiguration; connections: { state: string; expired: boolean | undefined; tools: McpTool[] | undefined }[] }
export function readMcpInspection(value: unknown): McpInspection {
  const source = object(value)
  return { enabled: boolean(source.enabled), configuration: readMcpConfiguration(source.configuration), connections: array(source.connections, (value) => {
    const connection = object(value)
    const state = object(connection.state)
    const status = choice(state.status, ["disconnected", "connecting", "connected", "failed", "closed", "auth_required"])
    return { state: status, expired: status === "auth_required" ? boolean(state.expired) : undefined, tools: connection.tools === null ? undefined : array(connection.tools, readMcpTool) }
  }) }
}
export type McpProbe = {
  status: "connected" | "authRequired" | "failed"; latencyMs: number
  tools: McpTool[] | undefined; expired: boolean | undefined; missingScopes: string[] | undefined
  reason: string | undefined; message: string | undefined
}
export function readMcpTest(value: unknown): McpProbe {
  const source = object(value)
  return {
    status: choice(source.status, ["connected", "authRequired", "failed"]),
    latencyMs: number(source.latencyMs),
    tools: source.tools === null ? undefined : array(source.tools, readMcpTool),
    expired: source.expired === undefined ? undefined : boolean(source.expired),
    missingScopes: source.missingScopes === undefined ? undefined : array(source.missingScopes, string),
    reason: optionalString(source.reason), message: optionalString(source.message),
  }
}
export function readMcpAuthStart(value: unknown): { attemptId: string; authorizationUrl: string; redirectUri: string; expiresAt: number } {
  const source = object(value)
  const authorizationUrl = string(source.authorizationUrl)
  const url = new URL(authorizationUrl)
  if (!["https:", "http:"].includes(url.protocol) || url.username || url.password) throw new ProtocolError("Invalid MCP authorization URL")
  return { attemptId: string(source.attemptId), authorizationUrl, redirectUri: string(source.redirectUri), expiresAt: number(source.expiresAt) }
}

export type SavedSessions = { sessions: SessionSummary[]; nextCursor: string | undefined }
export function readSavedSessions(value: unknown): SavedSessions {
  const source = object(value)
  return { sessions: readSummaries(source.sessions), nextCursor: optionalString(source.nextCursor) }
}
export function readPing(value: unknown): { sessions: number; connections: number; serverVersion: string } {
  const source = object(value)
  return { sessions: number(source.sessions), connections: number(source.connections), serverVersion: string(source.serverVersion) }
}

export type ModelRecording = { revision: string; enabled: boolean }
export function readModelRecording(value: unknown): ModelRecording {
  const source = object(value)
  return { revision: string(source.revision), enabled: boolean(object(source.document).enabled) }
}

/** The `prompt-suggestion` source (PromptSuggestion §10). */
export type PromptSuggestionSetting = { revision: string; enabled: boolean; maxChars: number }
export function readPromptSuggestionSetting(value: unknown): PromptSuggestionSetting {
  const source = object(value)
  const document = object(source.document)
  return { revision: string(source.revision), enabled: boolean(document.enabled), maxChars: number(document.maxChars) }
}

/** The `web` source as `settings.view` shows it: the API key and the proxy are write-only, so only whether each is set. */
export type WebSearchSettings = { revision: string; document: Record<string, unknown>; kind?: string; endpoint: string; keySet: boolean; proxySet: boolean }
export function readWebSearchSettings(value: unknown): WebSearchSettings {
  const source = object(value)
  const document = object(source.document)
  const service = document.searchService === undefined ? {} : object(document.searchService)
  const set = array(source.writeOnlySet, string)
  return {
    revision: string(source.revision),
    document,
    ...(service.kind === undefined ? {} : { kind: string(service.kind) }),
    endpoint: service.endpoint === undefined ? "" : string(service.endpoint),
    keySet: set.includes("/searchService/apiKey"),
    proxySet: set.includes("/proxy"),
  }
}

/** `web.test`: the hits one test search returned from the saved `web` settings. */
export type WebTestResult = { results: { title: string; url: string; snippet: string }[] }
export function readWebTest(value: unknown): WebTestResult {
  const source = object(value)
  return {
    results: array(source.results, (item) => {
      const hit = object(item)
      return {
        title: string(hit.title),
        url: string(hit.url),
        snippet: hit.snippet === undefined || hit.snippet === null ? "" : string(hit.snippet),
      }
    }),
  }
}

/** The `gitlab` source as `settings.view` shows it: the token is write-only, so only whether it is set. */
export type GitLabSettings = { revision: string; url: string; tokenSet: boolean }
export function readGitLabSettings(value: unknown): GitLabSettings {
  const source = object(value)
  const document = object(source.document)
  return {
    revision: string(source.revision),
    url: document.url === undefined ? "" : string(document.url),
    tokenSet: array(source.writeOnlySet, string).includes("/token"),
  }
}

/** The `auxiliary-model` source: the model titles and auto review use; absent follows each Session's model. */
export type AuxiliaryModelSettings = { revision: string; model?: ModelId }
export function readAuxiliaryModelSettings(value: unknown): AuxiliaryModelSettings {
  const source = object(value)
  const model = object(source.document).model
  if (model === undefined || model === null) return { revision: string(source.revision) }
  const id = object(model)
  return { revision: string(source.revision), model: { providerId: string(id.providerId), modelId: string(id.modelId) } }
}

/** The `reply-language` source: the interface locale code replies are written in; empty leaves it to the user's messages. */
export type ReplyLanguageSettings = { revision: string; language: string }
export function readReplyLanguageSettings(value: unknown): ReplyLanguageSettings {
  const source = object(value)
  const language = object(source.document).language
  return { revision: string(source.revision), language: language === undefined || language === null ? "" : string(language) }
}

/** The output style new Sessions write in: "" for the default, `explanatory` or `learning`, or one of the user's own as `custom:` and its name. */
export type OutputStyleSettings = { revision: string; style: string }
export function readOutputStyleSettings(value: unknown): OutputStyleSettings {
  const source = object(value)
  const style = object(source.document).style
  return { revision: string(source.revision), style: style === undefined || style === null ? "" : string(style) }
}

export type CacheRetentionSetting = "default" | "extended"
export type SubagentEffortSetting = "inherit" | "step_down" | "low" | "none"
/** The `model-efficiency` source: prompt cache retention, default auto-compaction window and subagent reasoning effort. */
export type ModelEfficiencySettings = {
  revision: string
  cacheRetention: CacheRetentionSetting
  autoCompactWindow: number | null
  subagentEffort: SubagentEffortSetting
}
export function readModelEfficiencySettings(value: unknown): ModelEfficiencySettings {
  const source = object(value)
  const document = object(source.document)
  const cacheRetention = document.cacheRetention === undefined || document.cacheRetention === null
    ? "default"
    : choice(document.cacheRetention, ["default", "extended"])
  const autoCompactWindow = document.autoCompactWindow === undefined || document.autoCompactWindow === null
    ? null
    : number(document.autoCompactWindow)
  const subagentEffort = document.subagentEffort === undefined || document.subagentEffort === null
    ? "step_down"
    : choice(document.subagentEffort, ["inherit", "step_down", "low", "none"])
  return { revision: string(source.revision), cacheRetention, autoCompactWindow, subagentEffort }
}

export type BoostLevelSetting = "off" | "balanced" | "max"
export type BestOfNSetting = 1 | 2 | 3
/** The `intelligence-boost` source: harness-level verification gate, heterogeneous/tool-enabled Critic, Auto-Escalation, anti-rot ceiling and Best-of-N parallel solving. */
export type IntelligenceBoostSettings = {
  revision: string
  level: BoostLevelSetting
  preCompletionGate: boolean
  criticReview: boolean
  smartContextCeiling: boolean
  modelAwareGuidance: boolean
  criticModel: ModelId | undefined
  toolEnabledCritic: boolean
  specVerificationGate: boolean
  autoEscalation: boolean
  escalationModel: ModelId | undefined
  bestOfN: BestOfNSetting
}
function readOptionalBoostModel(value: unknown): ModelId | undefined {
  if (value === undefined || value === null) return undefined
  const model = object(value)
  const providerId = string(model.providerId).trim()
  const modelId = string(model.modelId).trim()
  return providerId !== "" && modelId !== "" ? { providerId, modelId } : undefined
}
export function readIntelligenceBoostSettings(value: unknown): IntelligenceBoostSettings {
  const source = object(value)
  const document = object(source.document)
  const level = document.level === undefined || document.level === null
    ? "balanced"
    : choice(document.level, ["off", "balanced", "max"])
  const rawBest = document.bestOfN === undefined || document.bestOfN === null ? 1 : number(document.bestOfN)
  const bestOfN: BestOfNSetting = rawBest >= 3 ? 3 : rawBest === 2 ? 2 : 1
  return {
    revision: string(source.revision),
    level,
    preCompletionGate: document.preCompletionGate === undefined || document.preCompletionGate === null ? true : boolean(document.preCompletionGate),
    criticReview: document.criticReview === undefined || document.criticReview === null ? true : boolean(document.criticReview),
    smartContextCeiling: document.smartContextCeiling === undefined || document.smartContextCeiling === null ? true : boolean(document.smartContextCeiling),
    modelAwareGuidance: document.modelAwareGuidance === undefined || document.modelAwareGuidance === null ? true : boolean(document.modelAwareGuidance),
    criticModel: readOptionalBoostModel(document.criticModel),
    toolEnabledCritic: document.toolEnabledCritic === undefined || document.toolEnabledCritic === null ? true : boolean(document.toolEnabledCritic),
    specVerificationGate: document.specVerificationGate === undefined || document.specVerificationGate === null ? true : boolean(document.specVerificationGate),
    autoEscalation: document.autoEscalation === undefined || document.autoEscalation === null ? true : boolean(document.autoEscalation),
    escalationModel: readOptionalBoostModel(document.escalationModel),
    bestOfN,
  }
}

/** How the output style names one of the user's own: this, then its name. */
export const OWN_STYLE_PREFIX = "custom:"
/** An output style the user wrote: a line on what it does, shown when choosing, and the instructions the agent follows. */
export type OwnOutputStyle = { name: string; description: string; instructions: string }
export type OwnOutputStylesSettings = { revision: string; styles: OwnOutputStyle[] }
export function readOwnOutputStylesSettings(value: unknown): OwnOutputStylesSettings {
  const source = object(value)
  const styles = object(object(source.document).styles ?? {})
  return {
    revision: string(source.revision),
    styles: Object.entries(styles).map(([name, item]) => {
      const style = object(item)
      return { name, description: style.description === undefined || style.description === null ? "" : string(style.description), instructions: string(style.instructions) }
    }).sort((left, right) => left.name.localeCompare(right.name)),
  }
}
/** The stored document of the user's own styles: each by name, its description only when it has one. */
export function ownOutputStylesDocument(styles: readonly OwnOutputStyle[]): Record<string, unknown> {
  return { styles: Object.fromEntries(styles.map(({ name, description, instructions }) => [name, { ...(description ? { description } : {}), instructions }])) }
}

/** An agent the user defined for one kind of work: what it is for, its instructions, and the tools and model it is limited to, when it is. */
export type DefinedAgent = { name: string; description: string; instructions: string; tools: string[] | undefined; model: ModelId | undefined }
export type DefinedAgentsSettings = { revision: string; agents: DefinedAgent[] }
export function readDefinedAgentsSettings(value: unknown): DefinedAgentsSettings {
  const source = object(value)
  const agents = object(object(source.document).agents ?? {})
  return {
    revision: string(source.revision),
    agents: Object.entries(agents).map(([name, item]) => {
      const agent = object(item)
      const model = agent.model === undefined || agent.model === null ? undefined : object(agent.model)
      return {
        name,
        description: string(agent.description),
        instructions: string(agent.instructions),
        tools: agent.tools === undefined || agent.tools === null ? undefined : array(agent.tools, string),
        model: model ? { providerId: string(model.providerId), modelId: string(model.modelId) } : undefined,
      }
    }).sort((left, right) => left.name.localeCompare(right.name)),
  }
}
/** The stored document of the agents: each by name, with the fields the user set. */
export function definedAgentsDocument(agents: readonly DefinedAgent[]): Record<string, unknown> {
  return { agents: Object.fromEntries(agents.map(({ name, description, instructions, tools, model }) => [name, { description, instructions, ...(tools ? { tools } : {}), ...(model ? { model } : {}) }])) }
}

/** An agent a plugin brings: its name with the plugin's prefix, what it is for, and the Lacus tools it is limited to, when it is. */
export type PluginAgent = { name: string; description: string; instructions: string; tools: string[] | undefined }
function readAgentView(item: unknown): PluginAgent {
  const agent = object(item)
  return {
    name: string(agent.name),
    description: string(agent.description),
    instructions: string(agent.instructions),
    tools: agent.tools === undefined || agent.tools === null ? undefined : array(agent.tools, string),
  }
}
/** `agents.plugins`: each plugin's agents, by plugin id. */
export function readPluginAgents(value: unknown): PluginAgent[] {
  const source = object(value)
  return array(source.plugins, (item) => {
    const plugin = object(item)
    return array(plugin.agents, readAgentView)
  }).flat()
}
/** `agents.files`: the agent files in the user's `~/.claude/agents`, and the files it could not use. */
export type AgentFiles = { dir: string; agents: PluginAgent[]; issues: string[] }
export function readAgentFiles(value: unknown): AgentFiles {
  const source = object(value)
  return { dir: string(source.dir), agents: array(source.agents, readAgentView), issues: array(source.issues, string) }
}

/** The moments a hook runs at, in the order the Hooks page offers them. */
export const HOOK_EVENTS = ["PreToolUse", "PermissionRequest", "PostToolUse", "PostToolUseFailure", "UserPromptSubmit", "Stop", "SessionStart", "Notification"] as const
export type HookEvent = typeof HOOK_EVENTS[number]
export type HookState = "ok" | "unsupported" | "invalid"
/** One handler as `hooks.catalog` lists it, in source and document order. */
export type HookEntry = { source: string; event: string; matcher: string | undefined; command: string | undefined; timeout: number; onFailure: "continue" | "block"; async: boolean; state: HookState }
/** A hook source: `user`, `project` or `plugin:<id>`. */
export type HookSource = { source: string; path: string | undefined; enabled: boolean; state: "ok" | "missing" | "invalid"; message: string | undefined }
export type HooksCatalog = {
  userRevision: string
  /** The user's document as stored, which `hooks.save` replaces whole. */
  userDocument: Record<string, unknown>
  projectsRevision: string
  disableAllHooks: boolean
  sources: HookSource[]
  hooks: HookEntry[]
}
export function readHooksCatalog(value: unknown): HooksCatalog {
  const source = object(value)
  return {
    userRevision: string(source.userRevision),
    userDocument: object(source.userDocument),
    projectsRevision: string(source.projectsRevision),
    disableAllHooks: boolean(source.disableAllHooks),
    sources: array(source.sources, (item) => {
      const entry = object(item)
      return { source: string(entry.source), path: optionalString(entry.path), enabled: boolean(entry.enabled), state: choice(entry.state, ["ok", "missing", "invalid"]), message: optionalString(entry.message) }
    }),
    hooks: array(source.hooks, (item) => {
      const entry = object(item)
      return {
        source: string(entry.source), event: string(entry.event),
        matcher: optionalString(entry.matcher),
        command: optionalString(entry.command),
        timeout: number(entry.timeout), onFailure: choice(entry.onFailure, ["continue", "block"]),
        async: boolean(entry.async), state: choice(entry.state, ["ok", "unsupported", "invalid"]),
      }
    }),
  }
}
export function readHooksRevision(value: unknown): string { return string(object(value).revision) }

export type ComputerApp = { bundleId: string; name: string }
export type ComputerSettings = { revision: string; document: Record<string, unknown>; enabled: boolean; apps: ComputerApp[] }
export function readComputerSettings(value: unknown): ComputerSettings {
  const source = object(value)
  const document = object(source.document)
  return {
    revision: string(source.revision),
    document,
    enabled: boolean(document.enabled),
    apps: array(document.apps, (item) => {
      const app = object(item)
      return { bundleId: string(app.bundleId), name: string(app.name) }
    }),
  }
}

export type ComputerStatus = { supported: boolean; accessibility: boolean; screenRecording: boolean; screenRecordingRestartRequired?: boolean }
export function readComputerStatus(value: unknown): ComputerStatus {
  const source = object(value)
  const restartRequired = source.screenRecordingRestartRequired
  return {
    supported: boolean(source.supported),
    accessibility: boolean(source.accessibility),
    screenRecording: boolean(source.screenRecording),
    ...(restartRequired === undefined ? {} : { screenRecordingRestartRequired: boolean(restartRequired) }),
  }
}

export type MemorySettings = { revision: string; document: Record<string, unknown>; enabled: boolean }
export function readMemorySettings(value: unknown): MemorySettings {
  const source = object(value)
  const document = object(source.document)
  return { revision: string(source.revision), document, enabled: boolean(document.enabled) }
}

export const MEMORY_TYPES = ["user", "feedback", "project", "reference"] as const
export type MemoryType = typeof MEMORY_TYPES[number]
export type MemoryEntry = { name: string; description: string; type?: MemoryType }
export type Memory = MemoryEntry & { content: string }
export type MemoryList = { user: MemoryEntry[]; project?: { root: string; entries: MemoryEntry[] } }
function readMemoryEntry(value: unknown): MemoryEntry {
  const source = object(value)
  return { name: string(source.name), description: string(source.description), ...(source.type === undefined ? {} : { type: choice(source.type, MEMORY_TYPES) }) }
}
export function readMemoryList(value: unknown): MemoryList {
  const source = object(value)
  const project = source.project === undefined ? undefined : object(source.project)
  return {
    user: array(source.user, readMemoryEntry),
    ...(project === undefined ? {} : { project: { root: string(project.root), entries: array(project.entries, readMemoryEntry) } }),
  }
}
export function readMemory(value: unknown): Memory {
  return { ...readMemoryEntry(value), content: string(object(value).content) }
}

export type ExecutionSettings = { revision: string; sandbox: boolean; network: boolean }
export function readExecutionSettings(value: unknown): ExecutionSettings {
  const source = object(value)
  const document = object(source.document)
  return { revision: string(source.revision), sandbox: boolean(document.sandbox), network: boolean(document.network) }
}

export type SandboxBackend = { available: true } | { available: false; reason: string }
export function readSandboxBackend(value: unknown): SandboxBackend {
  const source = object(value)
  return boolean(source.available) ? { available: true } : { available: false, reason: string(source.reason) }
}

export type ModalityReason = { dimension: string; detail: string }
export type ModalityOption = ModelId & { name?: string; providerName?: string; available: boolean; reason?: ModalityReason }
export type ModalityEffective = ModelId & { name?: string; providerName?: string; source: "default" | "automatic" }
export type ModalityOperation = {
  operation: string
  key?: string
  available: boolean
  reasons: ModalityReason[]
  default?: ModalityOption
  effective?: ModalityEffective
  options: ModalityOption[]
}
export type ModalityCategory = { category: string; available: boolean; reasons: ModalityReason[]; operations: ModalityOperation[] }
export type ModalitySnapshot = { revision: string; categories: ModalityCategory[] }
function readModalityReason(value: unknown): ModalityReason {
  const source = object(value)
  return { dimension: string(source.dimension), detail: string(source.detail) }
}
function readModalityOption(value: unknown): ModalityOption {
  const source = object(value)
  const name = optionalString(source.name)
  const providerName = optionalString(source.providerName)
  const reason = source.reason === null || source.reason === undefined ? undefined : readModalityReason(source.reason)
  return {
    providerId: string(source.providerId),
    modelId: string(source.modelId),
    ...(name === undefined ? {} : { name }),
    ...(providerName === undefined ? {} : { providerName }),
    available: boolean(source.available),
    ...(reason === undefined ? {} : { reason }),
  }
}
function readModalityOperation(value: unknown): ModalityOperation {
  const source = object(value)
  const key = optionalString(source.key)
  const effective = source.effective === null || source.effective === undefined ? undefined : object(source.effective)
  const effectiveName = effective === undefined ? undefined : optionalString(effective.name)
  const effectiveProviderName = effective === undefined ? undefined : optionalString(effective.providerName)
  return {
    operation: string(source.operation),
    ...(key === undefined ? {} : { key }),
    available: boolean(source.available),
    reasons: array(source.reasons, readModalityReason),
    ...(source.default === null || source.default === undefined ? {} : { default: readModalityOption(source.default) }),
    ...(effective === undefined ? {} : {
      effective: {
        providerId: string(effective.providerId),
        modelId: string(effective.modelId),
        ...(effectiveName === undefined ? {} : { name: effectiveName }),
        ...(effectiveProviderName === undefined ? {} : { providerName: effectiveProviderName }),
        source: choice(effective.source, ["default", "automatic"]),
      },
    }),
    options: array(source.options, readModalityOption),
  }
}
export function readModalitySnapshot(value: unknown): ModalitySnapshot {
  const source = object(value)
  return {
    revision: string(source.revision),
    categories: array(source.categories, (item) => {
      const category = object(item)
      return {
        category: string(category.category),
        available: boolean(category.available),
        reasons: array(category.reasons, readModalityReason),
        operations: array(category.operations, readModalityOperation),
      }
    }),
  }
}

export const NOTIFICATION_CHANNELS = ["wecom", "feishu", "dingtalk"] as const
export type NotificationChannel = typeof NOTIFICATION_CHANNELS[number]
export const NOTIFICATION_EVENTS = ["turnCompleted", "turnFailed", "approvalPending", "questionPending", "scheduleEnded"] as const
export type NotificationEvent = typeof NOTIFICATION_EVENTS[number]
export type NotificationSettings = {
  revision: string
  document: Record<string, unknown>
  channels: Record<NotificationChannel, { enabled: boolean; webhookSet: boolean; secretSet: boolean }>
  events: Record<NotificationEvent, boolean>
}
export function readNotificationSettings(value: unknown): NotificationSettings {
  const source = object(value)
  const document = object(source.document)
  const set = array(source.writeOnlySet, string)
  const channels = object(document.channels)
  const events = object(document.events)
  return {
    revision: string(source.revision),
    document,
    channels: Object.fromEntries(NOTIFICATION_CHANNELS.map((id) => [id, {
      enabled: boolean(object(channels[id]).enabled),
      webhookSet: set.includes(`/channels/${id}/webhook`),
      secretSet: set.includes(`/channels/${id}/secret`),
    }])) as NotificationSettings["channels"],
    events: Object.fromEntries(NOTIFICATION_EVENTS.map((id) => [id, boolean(events[id])])) as NotificationSettings["events"],
  }
}
