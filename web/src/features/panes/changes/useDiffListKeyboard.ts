import type { Ref } from "vue"

export type DiffKeyboardHandlers = {
  root?: Ref<HTMLElement | undefined>
  disabled?: () => boolean
  onMoveFile?: (step: 1 | -1) => void
  onMoveHunk?: (step: 1 | -1) => void
  onStage?: () => void
  onUnstage?: () => void
  onToggleReviewed?: () => void
  onToggleDiffMode?: () => void
  onToggleWrap?: () => void
  onToggleChangesOnly?: () => void
  onToggleFold?: () => void
  onOpen?: () => void
  onToggleHelp?: () => void
  helpOpen?: Ref<boolean>
}

function isEditableTarget(target: EventTarget | null): boolean {
  if (typeof Element === "undefined" || !(target instanceof Element)) return false
  if (target.closest("input, textarea, select, [contenteditable='true']") !== null) return true
  return target instanceof HTMLElement && target.isContentEditable
}

/**
 * Shared IDE-style diff review keyboard handler:
 * `j`/`k` files, `]`/`[` hunks, `s`/`u` stage/unstage, `v` mark reviewed,
 * `d` unified/split toggle, `o` open file, `Enter`/`Space` fold, `?` legend.
 */
export function useDiffListKeyboard(handlers: DiffKeyboardHandlers): (event: KeyboardEvent) => void {
  return (event: KeyboardEvent): void => {
    if (event.defaultPrevented || event.isComposing || event.keyCode === 229) return
    if (event.altKey || event.ctrlKey || event.metaKey) return
    if (handlers.disabled?.() === true) return
    const target = event.target
    if (isEditableTarget(target)) return
    if (typeof document !== "undefined" && typeof document.querySelector === "function" && document.querySelector("dialog[open]") !== null) return
    const root = handlers.root?.value
    if (root !== undefined && typeof Node !== "undefined" && target instanceof Node && !root.contains(target)) return

    if (event.key === "Escape" && handlers.helpOpen?.value === true) {
      event.preventDefault()
      event.stopPropagation()
      handlers.helpOpen.value = false
      return
    }
    if (event.key === "?") {
      if (handlers.onToggleHelp !== undefined) {
        event.preventDefault()
        handlers.onToggleHelp()
      }
      return
    }
    if (event.shiftKey) return

    switch (event.key) {
      case "j":
        if (handlers.onMoveFile !== undefined) {
          event.preventDefault()
          handlers.onMoveFile(1)
        }
        break
      case "k":
        if (handlers.onMoveFile !== undefined) {
          event.preventDefault()
          handlers.onMoveFile(-1)
        }
        break
      case "]":
        if (handlers.onMoveHunk !== undefined) {
          event.preventDefault()
          handlers.onMoveHunk(1)
        }
        break
      case "[":
        if (handlers.onMoveHunk !== undefined) {
          event.preventDefault()
          handlers.onMoveHunk(-1)
        }
        break
      case "s":
        if (handlers.onStage !== undefined) {
          event.preventDefault()
          handlers.onStage()
        }
        break
      case "u":
        if (handlers.onUnstage !== undefined) {
          event.preventDefault()
          handlers.onUnstage()
        }
        break
      case "v":
        if (handlers.onToggleReviewed !== undefined) {
          event.preventDefault()
          handlers.onToggleReviewed()
        }
        break
      case "d":
        if (handlers.onToggleDiffMode !== undefined) {
          event.preventDefault()
          handlers.onToggleDiffMode()
        }
        break
      case "w":
        if (handlers.onToggleWrap !== undefined) {
          event.preventDefault()
          handlers.onToggleWrap()
        }
        break
      case "c":
        if (handlers.onToggleChangesOnly !== undefined) {
          event.preventDefault()
          handlers.onToggleChangesOnly()
        }
        break
      case "o":
        if (handlers.onOpen !== undefined) {
          event.preventDefault()
          handlers.onOpen()
        }
        break
      case "Enter":
      case " ":
        if (handlers.onToggleFold === undefined) return
        if (typeof Element !== "undefined" && target instanceof Element && target.closest("button, a, [role='button'], [role='checkbox'], summary") !== null) return
        event.preventDefault()
        handlers.onToggleFold()
        break
    }
  }
}
