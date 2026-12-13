/**
 * Global shortcuts as the desktop app registers them: accelerators such as
 * `Control+Alt+KeyL`, modifiers then one key named by its physical position
 * (`KeyboardEvent.code`), so a keyboard layout or input method does not
 * change which key it is.
 */

type Modifier = "control" | "alt" | "shift" | "super"

/** The modifiers in the order the Mac shows them, with their key caps and accelerator names. */
const MODIFIERS: readonly { name: Modifier; cap: string; token: string }[] = [
  { name: "control", cap: "⌃", token: "Control" },
  { name: "alt", cap: "⌥", token: "Alt" },
  { name: "shift", cap: "⇧", token: "Shift" },
  { name: "super", cap: "⌘", token: "Super" },
]

/** The keys a shortcut may end in. */
const KEY = /^(Key[A-Z]|Digit[0-9]|F([1-9]|1[0-9]|20)|Space|Enter|Tab|Arrow(Up|Down|Left|Right)|Minus|Equal|BracketLeft|BracketRight|Backslash|Semicolon|Quote|Comma|Period|Slash|Backquote)$/

const KEY_CAPS: Record<string, string> = {
  Space: "Space", Enter: "↩", Tab: "⇥", ArrowUp: "↑", ArrowDown: "↓", ArrowLeft: "←", ArrowRight: "→",
  Minus: "-", Equal: "=", BracketLeft: "[", BracketRight: "]", Backslash: "\\", Semicolon: ";", Quote: "'",
  Comma: ",", Period: ".", Slash: "/", Backquote: "`",
}

function modifierOf(token: string): Modifier | undefined {
  switch (token.toLowerCase()) {
    case "control": case "ctrl": return "control"
    case "alt": case "option": return "alt"
    case "shift": return "shift"
    case "super": case "cmd": case "command": case "meta": return "super"
    default: return undefined
  }
}

/** An accelerator's key caps, ⌃⌥L as ["⌃", "⌥", "L"]; none for one that is not well formed. */
export function acceleratorCaps(accelerator: string): string[] {
  const tokens = accelerator.split("+").map((token) => token.trim()).filter(Boolean)
  const key = tokens.pop()
  if (key === undefined || !KEY.test(key)) return []
  const held = new Set(tokens.map(modifierOf))
  if (held.has(undefined)) return []
  const cap = key.startsWith("Key") || key.startsWith("Digit") ? key.slice(key.startsWith("Key") ? 3 : 5) : KEY_CAPS[key] ?? key
  return [...MODIFIERS.filter(({ name }) => held.has(name)).map(({ cap: symbol }) => symbol), cap]
}

/** What a key press makes as a shortcut: the accelerator, or why it cannot be one. */
export type Recorded = { accelerator: string } | { rejected: "modifiers" | "key" }

/**
 * The accelerator a key press makes. It needs two of ⌃ ⌥ ⌘, plus ⇧ if you
 * like: one alone would take keys apps and text fields use everywhere, as ⌘C
 * or ⌃A. Returns `undefined` while only modifiers are down.
 */
export function recordAccelerator(event: KeyboardEvent): Recorded | undefined {
  if (["Shift", "Control", "Alt", "Meta", "CapsLock", "Fn"].includes(event.key)) return undefined
  if (!KEY.test(event.code)) return { rejected: "key" }
  const strong = [event.ctrlKey, event.altKey, event.metaKey].filter(Boolean).length
  if (strong < 2) return { rejected: "modifiers" }
  const held: Record<Modifier, boolean> = { control: event.ctrlKey, alt: event.altKey, shift: event.shiftKey, super: event.metaKey }
  return { accelerator: [...MODIFIERS.filter(({ name }) => held[name]).map(({ token }) => token), event.code].join("+") }
}
