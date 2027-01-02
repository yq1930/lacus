import { inDesktopShell as inDesktop } from "../desktop"
import type { TranslationKey } from "../i18n"

/**
 * The app's keyboard shortcuts as one table in the shape of Claude Code's: each
 * binding names the command it runs and its keys, with `cmd` read as Ctrl off
 * the Mac. The shell runs the commands; the shortcuts dialog lists them beside
 * the keys components handle themselves.
 */
export type ShortcutCommand =
  | "showShortcuts" | "toggleSidebar" | "newSession" | "searchSessions" | "switchPreviousSession" | "nextAttentionSession" | "openAttentionDock" | "openSettings" | "cycleTranscriptMode" | "toggleAllWork" | "copyLastReply" | "openOutline"
  | "prevTurn" | "nextTurn" | "jumpNextError"
  | "toggleDiff" | "toggleFiles" | "togglePreview" | "togglePlan" | "toggleTerminal" | "toggleGit" | "closePane" | "toggleExpandPane"
  | "newTerminal" | "nextTerminal" | "prevTerminal" | "toggleFileList" | "goToFile" | "goToSymbol"
  | "openModeMenu" | "openModelMenu" | "cycleEffort" | "attachFiles" | "switchPane" | "findInSession" | "moveToBackground"

type Binding = {
  command: ShortcutCommand
  /** Modifiers and the key, joined by "+". */
  key: string
  /** The physical key, matched unless the key types the binding's character. */
  code: string
  /** "char": by the character the key types, so letters follow the keyboard layout. */
  matchBy?: "char"
  /** Only on the Mac, or only elsewhere. */
  mac?: boolean
  /** Only in the desktop app, or only in a browser, which keeps some keys for itself. */
  when?: "desktop" | "browser"
}

export const SHORTCUTS: readonly Binding[] = [
  { command: "showShortcuts", key: "cmd+/", code: "Slash", matchBy: "char" },
  { command: "toggleSidebar", key: "cmd+b", code: "KeyB", matchBy: "char" },
  { command: "newSession", key: "cmd+n", code: "KeyN", matchBy: "char", when: "desktop" },
  { command: "newSession", key: "cmd+shift+o", code: "KeyO", matchBy: "char", when: "browser" },
  { command: "searchSessions", key: "cmd+k", code: "KeyK", matchBy: "char" },
  { command: "switchPreviousSession", key: "cmd+alt+k", code: "KeyK", matchBy: "char", mac: true },
  { command: "switchPreviousSession", key: "ctrl+alt+k", code: "KeyK", matchBy: "char", mac: false },
  { command: "nextAttentionSession", key: "cmd+shift+a", code: "KeyA", matchBy: "char" },
  { command: "openAttentionDock", key: "cmd+shift+e", code: "KeyE", matchBy: "char" },
  { command: "findInSession", key: "cmd+f", code: "KeyF", matchBy: "char" },
  { command: "openSettings", key: "cmd+,", code: "Comma", matchBy: "char", when: "desktop" },
  { command: "cycleTranscriptMode", key: "ctrl+o", code: "KeyO", matchBy: "char" },
  { command: "toggleAllWork", key: "cmd+alt+c", code: "KeyC", matchBy: "char", mac: true },
  { command: "toggleAllWork", key: "ctrl+alt+c", code: "KeyC", matchBy: "char", mac: false },
  { command: "copyLastReply", key: "cmd+alt+y", code: "KeyY", matchBy: "char", mac: true },
  { command: "copyLastReply", key: "ctrl+alt+y", code: "KeyY", matchBy: "char", mac: false },
  { command: "openOutline", key: "cmd+alt+j", code: "KeyJ", matchBy: "char", mac: true },
  { command: "openOutline", key: "ctrl+alt+j", code: "KeyJ", matchBy: "char", mac: false },
  { command: "prevTurn", key: "cmd+alt+up", code: "ArrowUp", mac: true },
  { command: "nextTurn", key: "cmd+alt+down", code: "ArrowDown", mac: true },
  { command: "prevTurn", key: "ctrl+alt+up", code: "ArrowUp", mac: false },
  { command: "nextTurn", key: "ctrl+alt+down", code: "ArrowDown", mac: false },
  { command: "jumpNextError", key: "f8", code: "F8" },
  { command: "jumpNextError", key: "alt+e", code: "KeyE", matchBy: "char" },
  // Off the Mac, Ctrl+B is the sidebar's.
  { command: "moveToBackground", key: "ctrl+b", code: "KeyB", matchBy: "char", mac: true },
  { command: "toggleDiff", key: "cmd+shift+d", code: "KeyD", matchBy: "char", when: "desktop" },
  { command: "toggleDiff", key: "ctrl+shift+d", code: "KeyD", matchBy: "char", when: "browser" },
  { command: "toggleFiles", key: "cmd+shift+f", code: "KeyF", matchBy: "char" },
  { command: "togglePreview", key: "cmd+shift+p", code: "KeyP", matchBy: "char", when: "desktop" },
  { command: "togglePreview", key: "cmd+alt+p", code: "KeyP", matchBy: "char", when: "browser" },
  { command: "togglePlan", key: "cmd+alt+b", code: "KeyB", matchBy: "char", mac: true },
  { command: "togglePlan", key: "ctrl+alt+b", code: "KeyB", matchBy: "char", mac: false },
  { command: "toggleTerminal", key: "cmd+j", code: "KeyJ", matchBy: "char", when: "desktop", mac: true },
  { command: "toggleTerminal", key: "ctrl+`", code: "Backquote" },
  { command: "toggleGit", key: "ctrl+shift+g", code: "KeyG", matchBy: "char" },
  { command: "closePane", key: "cmd+\\", code: "Backslash" },
  { command: "toggleExpandPane", key: "cmd+shift+\\", code: "Backslash" },
  { command: "switchPane", key: "cmd+alt+\\", code: "Backslash" },
  { command: "newTerminal", key: "ctrl+shift+`", code: "Backquote" },
  { command: "nextTerminal", key: "ctrl+shift+]", code: "BracketRight", mac: true },
  { command: "prevTerminal", key: "ctrl+shift+[", code: "BracketLeft", mac: true },
  { command: "nextTerminal", key: "ctrl+pagedown", code: "PageDown", mac: false, when: "desktop" },
  { command: "prevTerminal", key: "ctrl+pageup", code: "PageUp", mac: false, when: "desktop" },
  { command: "toggleFileList", key: "cmd+shift+y", code: "KeyY", matchBy: "char", when: "desktop" },
  { command: "toggleFileList", key: "ctrl+shift+y", code: "KeyY", matchBy: "char", when: "browser" },
  { command: "goToFile", key: "cmd+p", code: "KeyP", matchBy: "char" },
  { command: "goToSymbol", key: "cmd+shift+o", code: "KeyO", matchBy: "char", when: "desktop" },
  { command: "goToSymbol", key: "cmd+alt+o", code: "KeyO", matchBy: "char", when: "browser" },
  { command: "openModeMenu", key: "cmd+shift+m", code: "KeyM", matchBy: "char", when: "desktop" },
  { command: "openModeMenu", key: "cmd+alt+m", code: "KeyM", matchBy: "char" },
  { command: "openModelMenu", key: "cmd+shift+i", code: "KeyI", matchBy: "char" },
  { command: "cycleEffort", key: "cmd+alt+e", code: "KeyE", matchBy: "char", mac: true },
  { command: "cycleEffort", key: "ctrl+alt+e", code: "KeyE", matchBy: "char", mac: false },
  { command: "attachFiles", key: "cmd+u", code: "KeyU", matchBy: "char" },
]

export type ShortcutContext = { mac: boolean; desktop: boolean }

export function shortcutContext(): ShortcutContext {
  return { mac: typeof navigator !== "undefined" && navigator.userAgent.includes("Mac"), desktop: inDesktop }
}

type Modifiers = { cmd: boolean; ctrl: boolean; alt: boolean; shift: boolean }

function modifiers(key: string): Modifiers {
  const names = key.split("+").slice(0, -1)
  return { cmd: names.includes("cmd"), ctrl: names.includes("ctrl"), alt: names.includes("alt"), shift: names.includes("shift") }
}

function applies(binding: Binding, context: ShortcutContext): boolean {
  return (binding.mac === undefined || binding.mac === context.mac) && (binding.when === undefined || (binding.when === "desktop") === context.desktop)
}

type KeyPress = Pick<KeyboardEvent, "key" | "code" | "metaKey" | "ctrlKey" | "altKey" | "shiftKey">

function matches(event: KeyPress, binding: Binding, mac: boolean): boolean {
  const wanted = modifiers(binding.key)
  if (event.metaKey !== (mac && wanted.cmd) || event.ctrlKey !== (wanted.ctrl || (!mac && wanted.cmd)) || event.altKey !== wanted.alt || event.shiftKey !== wanted.shift) return false
  const last = binding.key.split("+").at(-1)
  // A key that types no ASCII character (another script, or Option on the Mac) is matched where it sits;
  // an event without a physical key (a virtual keyboard) by its character.
  if ((binding.matchBy === "char" && /^[ -~]$/.test(event.key)) || event.code === "") return event.key.toLowerCase() === last
  return event.code === binding.code
}

/** The command a key press runs, if any. */
export function matchShortcut(event: KeyPress, context: ShortcutContext): ShortcutCommand | undefined {
  return SHORTCUTS.find((binding) => applies(binding, context) && matches(event, binding, context.mac))?.command
}

/** The keys that run `command` here, the preferred first. */
export function shortcutKeys(command: ShortcutCommand, context: ShortcutContext): string[] {
  return SHORTCUTS.filter((binding) => binding.command === command && applies(binding, context)).map((binding) => binding.key)
}

const MAC_MODIFIERS = [["ctrl", "⌃"], ["alt", "⌥"], ["shift", "⇧"], ["cmd", "⌘"]] as const
const KEY_NAMES: Record<string, string> = { enter: "Enter", esc: "Esc", tab: "Tab", up: "↑", down: "↓", pageup: "PgUp", pagedown: "PgDn" }

/** A key combination as the key caps to show, in the platform's order and names; a sequence (`esc esc`) shows each press. */
export function keyCaps(key: string, mac: boolean): string[] {
  if (key.includes(" ")) return key.split(" ").flatMap((press) => keyCaps(press, mac))
  const wanted = modifiers(key)
  const last = key.split("+").at(-1) ?? ""
  const held = mac
    ? MAC_MODIFIERS.filter(([name]) => wanted[name]).map(([, cap]) => cap)
    : [...(wanted.ctrl || wanted.cmd ? ["Ctrl"] : []), ...(wanted.alt ? ["Alt"] : []), ...(wanted.shift ? ["Shift"] : [])]
  return [...held, KEY_NAMES[last] ?? last.toUpperCase()]
}

/** A key combination as one piece of text: ⌘⇧D on the Mac, Ctrl+Shift+D elsewhere. */
export function keyText(key: string, mac: boolean): string {
  return key.split(" ").map((press) => keyCaps(press, mac).join(mac ? "" : "+")).join(" ")
}

/** The preferred keys of `command` here as text, if it has any. */
export function shortcutText(command: ShortcutCommand): string | undefined {
  const context = shortcutContext()
  const key = shortcutKeys(command, context)[0]
  return key === undefined ? undefined : keyText(key, context.mac)
}

/** A tooltip naming a control and the keys of the command it runs. */
export function withKeys(text: string, command: ShortcutCommand): { text: string; keys?: string } {
  const keys = shortcutText(command)
  return keys === undefined ? { text } : { text, keys }
}

export type ShortcutGroup = "general" | "panes" | "composer"
export const SHORTCUT_GROUPS: readonly ShortcutGroup[] = ["general", "panes", "composer"]

/** A row of the shortcuts dialog: a command of the table, or the keys a component handles itself. */
export type ShortcutHelp = { group: ShortcutGroup; label: TranslationKey } & ({ command: ShortcutCommand } | { keys: readonly string[] })

export const SHORTCUT_HELP: readonly ShortcutHelp[] = [
  { group: "general", label: "shortcuts.newSession", command: "newSession" },
  { group: "general", label: "shortcuts.searchSessions", command: "searchSessions" },
  { group: "general", label: "shortcuts.switchPreviousSession", command: "switchPreviousSession" },
  { group: "general", label: "shortcuts.nextAttentionSession", command: "nextAttentionSession" },
  { group: "general", label: "shortcuts.openAttentionDock", command: "openAttentionDock" },
  { group: "general", label: "shortcuts.toggleSidebar", command: "toggleSidebar" },
  { group: "general", label: "shortcuts.openSettings", command: "openSettings" },
  { group: "general", label: "shortcuts.findInSession", command: "findInSession" },
  { group: "general", label: "shortcuts.findNext", keys: ["cmd+g", "cmd+shift+g"] },
  { group: "general", label: "shortcuts.searchSettings", keys: ["cmd+f"] },
  { group: "general", label: "shortcuts.title", command: "showShortcuts" },
  { group: "general", label: "shortcuts.transcriptView", command: "cycleTranscriptMode" },
  { group: "general", label: "shortcuts.toggleAllWork", command: "toggleAllWork" },
  { group: "general", label: "shortcuts.copyLastReply", command: "copyLastReply" },
  { group: "general", label: "shortcuts.openOutline", command: "openOutline" },
  { group: "general", label: "shortcuts.prevTurn", command: "prevTurn" },
  { group: "general", label: "shortcuts.nextTurn", command: "nextTurn" },
  { group: "general", label: "shortcuts.jumpNextError", command: "jumpNextError" },
  { group: "general", label: "shortcuts.interrupt", keys: ["esc"] },
  { group: "general", label: "shortcuts.moveToBackground", command: "moveToBackground" },
  { group: "general", label: "shortcuts.allow", keys: ["enter", "y"] },
  { group: "general", label: "shortcuts.deny", keys: ["esc", "n"] },
  { group: "panes", label: "shortcuts.toggleChanges", command: "toggleDiff" },
  { group: "panes", label: "shortcuts.toggleFiles", command: "toggleFiles" },
  { group: "panes", label: "shortcuts.togglePreview", command: "togglePreview" },
  { group: "panes", label: "shortcuts.togglePlan", command: "togglePlan" },
  { group: "panes", label: "shortcuts.toggleTerminal", command: "toggleTerminal" },
  { group: "panes", label: "shortcuts.toggleGit", command: "toggleGit" },
  { group: "panes", label: "shortcuts.newTerminal", command: "newTerminal" },
  { group: "panes", label: "shortcuts.nextTerminal", command: "nextTerminal" },
  { group: "panes", label: "shortcuts.prevTerminal", command: "prevTerminal" },
  { group: "panes", label: "shortcuts.jumpTab", keys: ["cmd+1"] },
  { group: "panes", label: "shortcuts.toggleFileList", command: "toggleFileList" },
  { group: "panes", label: "shortcuts.goToFile", command: "goToFile" },
  { group: "panes", label: "shortcuts.goToSymbol", command: "goToSymbol" },
  { group: "panes", label: "shortcuts.closePane", command: "closePane" },
  { group: "panes", label: "shortcuts.expandPane", command: "toggleExpandPane" },
  { group: "panes", label: "shortcuts.switchPane", command: "switchPane" },
  { group: "panes", label: "shortcuts.saveFile", keys: ["cmd+s"] },
  { group: "composer", label: "shortcuts.send", keys: ["enter"] },
  { group: "composer", label: "shortcuts.newLine", keys: ["shift+enter"] },
  { group: "composer", label: "shortcuts.steer", keys: ["alt+enter"] },
  { group: "composer", label: "shortcuts.acceptSuggestion", keys: ["tab"] },
  { group: "composer", label: "shortcuts.shellMode", keys: ["!"] },
  { group: "composer", label: "shortcuts.modeMenu", command: "openModeMenu" },
  { group: "composer", label: "shortcuts.cycleMode", keys: ["shift+tab"] },
  { group: "composer", label: "shortcuts.modelMenu", command: "openModelMenu" },
  { group: "composer", label: "shortcuts.cycleEffort", command: "cycleEffort" },
  { group: "composer", label: "shortcuts.attachFiles", command: "attachFiles" },
  { group: "composer", label: "shortcuts.recall", keys: ["up"] },
  { group: "composer", label: "shortcuts.historySearch", keys: ["ctrl+r"] },
  { group: "composer", label: "shortcuts.expandDraft", keys: ["ctrl+g"] },
  { group: "composer", label: "shortcuts.stashDraft", keys: ["alt+s"] },
  { group: "composer", label: "shortcuts.rewind", keys: ["esc esc"] },
]
