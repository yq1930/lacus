import { nextTick, onBeforeUnmount, ref, type Ref } from "vue"

const GAP = 4
const MARGIN = 8
/** With a submenu open, another row takes over only once the pointer rests on it, so the pointer can cross rows on its way into the submenu. */
const SUBMENU_DELAY = 150

type Options = {
  /** The menu: a modal dialog, the only part of the page it leaves clickable, so its submenus sit inside it. */
  menu: Ref<HTMLDialogElement | undefined>
  /** Where the menu sits in the window. */
  left: () => number
  top: () => number
  /** The prefix of the submenus' element ids: `${id}-${kind}`. */
  id: string
  /** How wide a submenu is, to tell whether it fits beside the menu. */
  width: number
  /** Moves the menu when an inline submenu makes it taller than the room left below. */
  setTop?: (top: number) => void
}

/**
 * The submenus of a menu, as the account menu's and the sidebar's view menu: one opens beside the
 * menu, its first item level with its row, or inside the menu under its row when the window is too
 * narrow for it beside. The pointer resting on a row opens that row's submenu, → and ← open and
 * close one from the keyboard, ↑ and ↓ move within the menu or the submenu, and Escape closes an
 * open submenu before the menu. A submenu is an element with `data-panel` and the id above; its
 * row carries `data-submenu` with the submenu's kind.
 */
export function useSubmenus<Kind extends string>(options: Options) {
  const submenu = ref<Kind>()
  const submenuTop = ref(0)
  /** A window too narrow for the submenu beside the menu shows it inside the menu, under its row. */
  const inline = ref(false)
  let hoverTimer: number | undefined

  /** Opens a submenu beside the menu, its first item level with its row. */
  async function openSubmenu(kind: Kind, row: HTMLElement, focus = false): Promise<void> {
    window.clearTimeout(hoverTimer)
    const element = options.menu.value
    if (!element) return
    inline.value = typeof window !== "undefined" && typeof window.innerWidth === "number" && window.innerWidth > 0
      && options.left() + (element.offsetWidth || 0) + GAP + options.width > window.innerWidth - MARGIN
    submenu.value = kind
    await nextTick()
    if (submenu.value !== kind || !element.isConnected || !element.open) return
    if (inline.value && typeof window !== "undefined" && typeof window.innerHeight === "number" && window.innerHeight > 0) {
      const clamped = Math.max(MARGIN, Math.min(options.top(), Math.max(MARGIN, window.innerHeight - (element.offsetHeight || 0) - MARGIN)))
      options.setTop?.(clamped)
    }
    const panel = typeof document !== "undefined" && typeof document.getElementById === "function" ? document.getElementById(`${options.id}-${kind}`) : null
    if (!panel) return
    if (!inline.value) {
      const origin = options.top() + (element.clientTop || 0)
      const first = typeof panel.querySelector === "function" ? panel.querySelector<HTMLElement>("button") : null
      const wanted = (row.offsetTop || 0) - (panel.clientTop || 0) - (first?.offsetTop ?? 0)
      submenuTop.value = typeof window !== "undefined" && typeof window.innerHeight === "number" && window.innerHeight > 0
        ? Math.max(MARGIN - origin, Math.min(wanted, window.innerHeight - MARGIN - (panel.offsetHeight || 0) - origin))
        : wanted
    }
    if (focus && typeof panel.querySelector === "function") (panel.querySelector<HTMLElement>('[aria-checked="true"]') ?? panel.querySelector<HTMLElement>("button"))?.focus()
  }

  function closeSubmenu(restoreFocus = false): void {
    if (typeof window !== "undefined") window.clearTimeout(hoverTimer)
    const kind = submenu.value
    submenu.value = undefined
    if (restoreFocus && kind !== undefined) options.menu.value?.querySelector<HTMLElement>(`[data-submenu="${kind}"]`)?.focus()
  }

  /** The pointer on a row opens that row's submenu, or closes the open one. */
  function hover(kind?: Kind, row?: HTMLElement): void {
    window.clearTimeout(hoverTimer)
    if (kind === submenu.value) return
    const change = () => kind === undefined || row === undefined ? closeSubmenu() : void openSubmenu(kind, row)
    if (submenu.value === undefined) change()
    else hoverTimer = window.setTimeout(change, SUBMENU_DELAY)
  }

  function keepSubmenu(): void {
    window.clearTimeout(hoverTimer)
  }

  /** The enabled buttons of the menu itself, or of one submenu. */
  function items(scope: HTMLElement): HTMLElement[] {
    const owner = typeof scope.hasAttribute === "function" && scope.hasAttribute("data-panel") ? scope : null
    if (typeof scope.querySelectorAll !== "function") return []
    return [...scope.querySelectorAll<HTMLElement>("button:not(:disabled)")].filter((item) => (typeof item.closest === "function" ? item.closest("[data-panel]") : null) === owner)
  }

  function onKey(event: KeyboardEvent): void {
    if (event.isComposing || event.keyCode === 229) return
    const target = event.target as HTMLElement
    const panel = target.closest<HTMLElement>("[data-panel]")
    const kind = target.dataset.submenu as Kind | undefined
    if (event.key === "ArrowLeft" && panel) {
      event.preventDefault()
      closeSubmenu(true)
      return
    }
    if (event.key === "ArrowRight" && kind !== undefined) {
      event.preventDefault()
      void openSubmenu(kind, target, true)
      return
    }
    const menu = options.menu.value
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key) || !menu) return
    const list = items(panel ?? menu)
    if (list.length === 0) return
    event.preventDefault()
    const index = list.indexOf(target)
    const next = event.key === "Home"
      ? list[0]
      : event.key === "End"
        ? list[list.length - 1]
        : index === -1
          ? list[event.key === "ArrowDown" ? 0 : list.length - 1]
          : list[(index + (event.key === "ArrowDown" ? 1 : -1) + list.length) % list.length]
    next?.focus()
    if (!panel && submenu.value !== undefined && next?.dataset.submenu !== submenu.value) closeSubmenu()
  }

  /** Escape closes an open submenu first, then the menu. */
  function onCancel(event: Event): void {
    if (submenu.value === undefined) return
    event.preventDefault()
    closeSubmenu(true)
  }

  /** The menu opened or closed: no submenu stays open, nor one about to open. */
  function reset(): void {
    if (typeof window !== "undefined") window.clearTimeout(hoverTimer)
    submenu.value = undefined
  }

  onBeforeUnmount(reset)

  return { submenu, submenuTop, inline, openSubmenu, closeSubmenu, hover, keepSubmenu, items, onKey, onCancel, reset }
}
