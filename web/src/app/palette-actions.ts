import { computed, type Component, type ComputedRef } from "vue"
import { useI18n } from "vue-i18n"
import { useRoute, type RouteLocationRaw } from "vue-router"
import { AppWindow, ArrowLeftRight, Bell, BellRing, Brain, CalendarClock, ChevronsUpDown, CircleAlert, Copy, Eye, FileDiff, FileSearch, Files, FolderOpen, Gauge, GitPullRequest, History, Keyboard, ListChecks, ListTree, Maximize2, PanelLeft, PanelRightClose, Paperclip, Plus, Settings, ShieldCheck, SlidersHorizontal, Sparkles, SquareSlash, SquareTerminal, TableOfContents, TextSearch, Wrench } from "lucide-vue-next"
import { canChooseWorkspace, openSessionWindow, openWorkspacePath } from "../desktop"
import en, { type TranslationKey } from "../i18n/en"
import { settingsMessages } from "../i18n/settings"
import { useSettingsText } from "../i18n/settings-general"
import { SETTINGS, SETTINGS_PAGES, type Bilingual, type SettingOption } from "../features/settings/registry"
import { applyEfficiencyPreset, supportsModelEfficiency } from "../features/settings/model-efficiency"
import { currentIntelligenceBoost, editIntelligenceBoost, supportsIntelligenceBoost } from "../features/settings/intelligence-boost"
import type { BoostLevelSetting } from "../rpc/general-settings"
import { useChatStore } from "../stores/chat"
import { useConnectionStore } from "../stores/connection"
import { useModelsStore } from "../stores/models"
import { usePromptSuggestionStore } from "../stores/prompt-suggestion"
import { useToastStore } from "../stores/toast"
import { useSessionsStore } from "../stores/sessions"
import { useUiStore, type Pane } from "../stores/ui"
import { SHORTCUT_HELP, keyText, shortcutContext, shortcutKeys, type ShortcutCommand } from "./shortcuts"

/**
 * The command palette's actions, in the shape of Claude Code desktop's: the shell's commands, the
 * active pane's `/` commands, the preferences and the Settings pages, each a row that runs or opens
 * something rather than a Session.
 */
export type PaletteAction = {
  key: string
  icon: Component
  label: string
  /** The keys that run it too, shown as a key cap. */
  keys?: string
  /** Its `/` command, or a switch's state, shown after the label. */
  meta?: string
  /** The option in force, of a preference's options. */
  current?: boolean
  /** Its other names, which the search ranks as the label: its English name, its command. */
  aliases: string
  /** Words that only hint at it, ranked after the names: a setting's or a page's keywords. */
  keywords?: string
  /** Runs it within the key press or click that chose it, as a file chooser and the clipboard need. */
  run?: () => void
  /** The page it opens, for one that only navigates. */
  to?: RouteLocationRaw
  /** It shows or hides the sidebar itself, so choosing it leaves the narrow layout's drawer to it. */
  keepsDrawer?: boolean
}

export type ActionGroup = { id: "shell" | "efficiency" | "commands" | "preferences" | "pages"; label: string; rows: PaletteAction[] }

/** The shell commands the palette lists, in this order, each only where it does something. */
const SHELL_COMMANDS: readonly { command: ShortcutCommand; icon: Component }[] = [
  { command: "findInSession", icon: TextSearch },
  { command: "jumpNextError", icon: CircleAlert },
  { command: "switchPreviousSession", icon: History },
  { command: "nextAttentionSession", icon: Bell },
  { command: "openAttentionDock", icon: BellRing },
  { command: "toggleDiff", icon: FileDiff },
  { command: "toggleFiles", icon: Files },
  { command: "togglePreview", icon: AppWindow },
  { command: "togglePlan", icon: ListChecks },
  { command: "toggleTerminal", icon: SquareTerminal },
  { command: "toggleGit", icon: GitPullRequest },
  { command: "newTerminal", icon: Plus },
  { command: "goToFile", icon: FileSearch },
  { command: "goToSymbol", icon: ListTree },
  { command: "toggleExpandPane", icon: Maximize2 },
  { command: "closePane", icon: PanelRightClose },
  { command: "switchPane", icon: ArrowLeftRight },
  { command: "openModeMenu", icon: ShieldCheck },
  { command: "openModelMenu", icon: Brain },
  { command: "cycleEffort", icon: Sparkles },
  { command: "attachFiles", icon: Paperclip },
  { command: "cycleTranscriptMode", icon: Eye },
  { command: "toggleAllWork", icon: ChevronsUpDown },
  { command: "copyLastReply", icon: Copy },
  { command: "openOutline", icon: TableOfContents },
  { command: "toggleSidebar", icon: PanelLeft },
  { command: "showShortcuts", icon: Keyboard },
  { command: "openSettings", icon: Settings },
]

const SHORTCUT_LABELS = new Map(SHORTCUT_HELP.flatMap((help) => "command" in help ? [[help.command, help.label] as const] : []))
const EFFORT_LABELS: Record<string, TranslationKey> = {
  none: "composer.effortNone", minimal: "composer.effortMinimal", low: "composer.effortLow",
  medium: "composer.effortMedium", high: "composer.effortHigh", xhigh: "composer.effortXhigh",
  max: "composer.effortMax", ultra: "composer.effortUltra",
}
const PRESET_LABELS: Record<"economy" | "balanced" | "max", TranslationKey> = {
  economy: "switcher.presetEconomy",
  balanced: "switcher.presetBalanced",
  max: "switcher.presetMax",
}

/**
 * The palette's action groups for `pane`, the pane the operator is in. `command` runs a shell command
 * there, or with `dry` only says whether it would do anything, which leaves out the ones that would not.
 */
export function usePaletteActions(options: { pane: () => Pane; command: (command: ShortcutCommand, dry: boolean) => boolean }): ComputedRef<ActionGroup[]> {
  const { t } = useI18n()
  const { t: settingsText } = useI18n({ messages: settingsMessages })
  const s = useSettingsText()
  const ui = useUiStore()
  const route = useRoute()
  const sessions = useSessionsStore()
  const chat = useChatStore()
  const connection = useConnectionStore()
  const models = useModelsStore()
  const promptSuggestion = usePromptSuggestionStore()
  const keys = shortcutContext()
  const both = (text: Bilingual | undefined): string => text === undefined ? "" : `${text[0]} ${text[1]}`
  const optionLabel = (option: SettingOption): string => typeof option.label === "string" ? t(option.label) : s(option.label[0], option.label[1])
  const optionWords = (option: SettingOption): string => typeof option.label === "string" ? `${en[option.label]} ${t(option.label)}` : both(option.label)
  const announce = (title: string): void => { useToastStore().push({ tone: "info", title }) }
  const failed = (cause: unknown): void => {
    useToastStore().push({ tone: "danger", title: t("sidebar.actionFailed"), description: cause instanceof Error ? cause.message : String(cause) })
  }
  const effortName = (effort: string): string => {
    const key = EFFORT_LABELS[effort]
    return key === undefined ? effort : t(key)
  }
  const tierName = (tier: string): string => {
    if (tier === "flex") return t("composer.serviceTierFlex")
    if (tier === "standard" || tier === "default" || tier === "auto") return t("composer.serviceTierStandard")
    if (tier === "priority") return t("composer.serviceTierPriority")
    return tier
  }

  return computed(() => {
    const shellCommands = SHELL_COMMANDS.filter(({ command }) => options.command(command, true)).map(({ command, icon }): PaletteAction => {
      const label = SHORTCUT_LABELS.get(command)
      const key = shortcutKeys(command, keys)[0]
      return {
        key: `shell:${command}`, icon, label: label === undefined ? command : t(label),
        ...(key === undefined ? {} : { keys: keyText(key, keys.mac) }),
        aliases: `${command} ${label === undefined ? "" : en[label]}`,
        run: () => { options.command(command, false) },
        ...(command === "toggleSidebar" ? { keepsDrawer: true } : {}),
      }
    })
    const routeSessionId = typeof route.params.sessionId === "string" ? route.params.sessionId : undefined
    const activeSessionId = options.pane() === "split" ? (ui.visibleSplitSessionId ?? routeSessionId) : routeSessionId
    const sessionCwd = activeSessionId === undefined ? undefined : sessions.byId.get(activeSessionId)?.cwd
    const desktop: PaletteAction[] = canChooseWorkspace && activeSessionId !== undefined && sessionCwd !== undefined ? [
      {
        key: "desktop:open-session-window", icon: AppWindow, label: t("switcher.openSessionWindow"),
        aliases: "open session in new window desktop window",
        run: () => { void openSessionWindow(activeSessionId).catch(failed) },
      },
      {
        key: "desktop:reveal-workspace", icon: FolderOpen, label: t("switcher.revealWorkspace"),
        aliases: "reveal workspace folder in finder show",
        run: () => { void openWorkspacePath(sessionCwd, true).catch(failed) },
      },
    ] : []
    const shell = [...shellCommands, ...desktop]

    const session = activeSessionId === undefined ? undefined : chat.views[activeSessionId]
    const efficiencyActions: PaletteAction[] = []
    if (activeSessionId !== undefined) {
      if (session?.status === "ready" && !session.running && !session.stopping && session.methods.includes("session.context.compact") && connection.phase === "connected") {
        efficiencyActions.push({
          key: "efficiency:compact", icon: Gauge, label: t("switcher.compactContext"),
          aliases: "compact context compress summary /compact",
          keywords: "context compact compression tokens",
          run: () => {
            void chat.compact(activeSessionId).then((result) => {
              if (result.status === "completed") {
                announce(t("command.compacted"))
                if (chat.views[activeSessionId]?.methods.includes("session.context.usage")) {
                  void chat.usage(activeSessionId).then((reading) => {
                    const target = chat.views[activeSessionId]
                    if (target !== undefined) target.contextUsage = reading
                  }).catch(() => undefined)
                }
              } else {
                useToastStore().push({ tone: "info", title: t("command.compactSkipped"), description: result.reason })
              }
            }).catch(failed)
          },
        })
      }
      const model = session?.model
      const efforts = session?.status === "ready" && model !== undefined && connection.supports("session.model.update")
        ? models.infoOf(model)?.reasoningEfforts ?? []
        : []
      for (const effort of efforts) {
        const label = effortName(effort)
        efficiencyActions.push({
          key: `efficiency:effort:${effort}`, icon: Brain,
          label: t("switcher.effortOption", { effort: label }),
          ...(session?.reasoningEffort === effort ? { current: true } : {}),
          aliases: `effort reasoning effort ${effort} ${label} /effort`,
          keywords: "reasoning effort thinking model",
          run: () => {
            void chat.setEffort(activeSessionId, effort)
              .then(() => announce(t("switcher.optionSet", { setting: t("composer.reasoningEffort"), option: label })))
              .catch(failed)
          },
        })
      }
      const advertisedTiers = session?.status === "ready" && model !== undefined && connection.supports("session.model.update")
        ? models.infoOf(model)?.serviceTiers ?? []
        : []
      if (advertisedTiers.length > 0) {
        const tiers: string[] = ["standard"]
        for (const tier of advertisedTiers) {
          const normalized = tier === "default" || tier === "auto" ? "standard" : tier
          if (!tiers.includes(normalized)) tiers.push(normalized)
        }
        const currentTier = session?.serviceTier
        for (const tier of tiers) {
          const label = tierName(tier)
          const active = tier === "standard"
            ? currentTier === undefined || currentTier === "default" || currentTier === "auto" || currentTier === "standard"
            : currentTier === tier
          efficiencyActions.push({
            key: `efficiency:tier:${tier}`, icon: Wrench,
            label: t("switcher.serviceTierOption", { tier: label }),
            ...(active ? { current: true } : {}),
            aliases: `service tier ${tier} ${label} /tier`,
            keywords: "service tier flex priority pricing",
            run: () => {
              void chat.setServiceTier(activeSessionId, tier === "standard" ? undefined : tier)
                .then(() => announce(t("switcher.optionSet", { setting: t("composer.serviceTier"), option: label })))
                .catch(failed)
            },
          })
        }
      }
    }
    if (supportsModelEfficiency()) {
      for (const preset of ["economy", "balanced", "max"] as const) {
        const label = t(PRESET_LABELS[preset])
        efficiencyActions.push({
          key: `efficiency:preset:${preset}`, icon: Sparkles,
          label: t("switcher.efficiencyPresetOption", { preset: label }),
          aliases: `efficiency preset ${preset} ${label} cache retention auto compact`,
          keywords: "efficiency preset cost cache retention auto compact",
          run: () => {
            void (async () => {
              await applyEfficiencyPreset(preset, { promptSuggestion })
              announce(t("switcher.optionSet", { setting: t("switcher.efficiencyPreset"), option: label }))
            })().catch(failed)
          },
        })
      }
    }
    if (supportsIntelligenceBoost()) {
      const BOOST_LABELS: Record<BoostLevelSetting, TranslationKey> = {
        off: "composer.boostOff",
        balanced: "composer.boostBalanced",
        max: "composer.boostMax",
      }
      for (const level of ["off", "balanced", "max"] as const) {
        const label = t(BOOST_LABELS[level])
        efficiencyActions.push({
          key: `efficiency:boost:${level}`, icon: Sparkles,
          label: t("switcher.boostOption", { level: label }),
          current: currentIntelligenceBoost.value?.level === level,
          aliases: `intelligence boost ${level} ${label} ultra critic gate 智能增幅 提智 极限超频 关闭`,
          keywords: "intelligence boost critic verification gate anti rot ultra 智能增幅 提智 极限超频",
          run: () => {
            void editIntelligenceBoost({ level })
              .then(() => announce(t("switcher.optionSet", { setting: t("switcher.intelligenceBoost"), option: label })))
              .catch(failed)
          },
        })
      }
    }

    const pane = options.pane()
    const commands = (ui.composers[pane]?.commands() ?? []).map(({ name }): PaletteAction => {
      const description = `composer.command.${name}` as TranslationKey
      return {
        key: `command:${name}`, icon: SquareSlash, label: t(description), meta: `/${name}`,
        aliases: `${name} ${en[description] ?? ""}`,
        run: () => ui.composers[pane]?.run(name),
      }
    })

    const preferences = SETTINGS.filter((setting) => setting.available?.() ?? true).flatMap((setting): PaletteAction[] => {
      const name = s(setting.label[0], setting.label[1])
      const keywords = both(setting.keywords)
      if (setting.control === "switch") {
        const on = setting.get()
        return [{
          key: `preference:${setting.id}`, icon: SlidersHorizontal, label: name, meta: t(on ? "switcher.on" : "switcher.off"), aliases: both(setting.label), keywords,
          run: () => {
            setting.set(!on)
            announce(t(on ? "switcher.turnedOff" : "switcher.turnedOn", { name }))
          },
        }]
      }
      if (setting.control === "shortcut") return []
      const current = setting.get()
      return setting.options.map((option) => {
        const value = optionLabel(option)
        return {
          key: `preference:${setting.id}:${option.value}`, icon: option.icon ?? SlidersHorizontal,
          label: t("switcher.optionLabel", { setting: name, option: value }), current: option.value === current,
          // The option's own names rank it, so "dark" finds Dark ahead of the theme's other options.
          aliases: `${both(setting.label)} ${optionWords(option)}`, keywords,
          run: () => {
            setting.set(option.value)
            announce(t("switcher.optionSet", { setting: name, option: value }))
          },
        }
      })
    })

    const pages: PaletteAction[] = [
      ...(connection.supports("schedule.list") ? [{
        key: "page:schedules", icon: CalendarClock, label: t("schedules.title"),
        aliases: `${en["schedules.title"]} scheduled tasks cron 定时任务`,
        keywords: "schedule schedules cron timer recurring automation 定时任务 调度",
        to: { name: "schedules" },
      }] : []),
      ...SETTINGS_PAGES.map((page): PaletteAction => ({
        key: `page:${page.id}`, icon: page.icon, label: settingsText(page.id),
        aliases: `${settingsMessages.en[page.id]} ${settingsMessages["zh-CN"][page.id]}`, keywords: both(page.keywords),
        to: `/settings/${page.id}`,
      })),
    ]

    const groups: ActionGroup[] = [
      { id: "shell", label: t("switcher.quickActions"), rows: shell },
      { id: "efficiency", label: t("switcher.efficiency"), rows: efficiencyActions },
      { id: "commands", label: t("switcher.commands"), rows: commands },
      { id: "preferences", label: t("switcher.preferences"), rows: preferences },
      { id: "pages", label: t("switcher.settingsPages"), rows: pages },
    ]
    return groups.filter((group) => group.rows.length > 0)
  })
}
