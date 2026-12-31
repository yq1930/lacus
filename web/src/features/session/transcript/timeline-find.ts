import { computed, nextTick, onBeforeUnmount, ref, watch, type Ref } from "vue"
import { clearMatches, findMatches, findRoots, findTextRanges, paintMatches, revealRange, rowParts, ROW_SCOPE, type FindContext, type FindMatch, type FindPart } from "./find"
import type { DisplayRow, WorkItem } from "./work"

export type FindScope = "all" | "replies" | "tools" | "mine"

type Options = {
  settled: Readonly<Ref<readonly DisplayRow[]>>
  active: Readonly<Ref<readonly DisplayRow[]>>
  context: () => FindContext
  viewport: Readonly<Ref<HTMLElement | undefined>>
  list: Readonly<Ref<HTMLElement | undefined>>
  /** Brings the row at `index` into view, which renders it. */
  scrollToRow: (index: number) => void
  /** The first row on screen: a new search starts from there. */
  firstShown: () => number
  expandedGroups: Ref<Record<string, boolean>>
  expandedItems: Ref<Record<string, boolean>>
  expandedAudits?: Ref<Record<string, boolean>>
  itemExpanded: (item: WorkItem) => boolean
  /** The view stops following new output while the reader looks at a match. */
  stopFollowing: () => void
  /** How far the find bar reaches down over the view, which a match should clear. */
  topInset: () => number
}

/** Waits for the next frame, when the rows a change mounts have been laid out. */
function frame(): Promise<void> {
  return new Promise((resolve) => requestAnimationFrame(() => resolve()))
}

/**
 * A transcript's find bar: what it searches for, the matches in the rows and the current one,
 * which it opens the folded work group or step of and brings into view, painting the matches on
 * screen. What it opens for a match it closes again when it moves on, unless the reader took it over.
 */
export function useTimelineFind(options: Options) {
  const owner = Symbol("timeline-find")
  const open = ref(false)
  const query = ref("")
  /** The query a moment after typing stops, which the search runs on. */
  const term = ref("")
  const matchCase = ref(false)
  const useRegex = ref(false)
  const scope = ref<FindScope>("all")
  const index = ref(0)
  /** The user message the current match falls in, which opens past its clipped height. */
  const revealedUser = ref<string>()
  /** The shell run row the current match falls in, which expands its collapsed output. */
  const revealedShell = ref<{ key: string; seq: number }>()
  let revealShellSeq = 0
  /** The work item the current match falls in, which opens past progressive batching/filters. */
  const revealedWorkItem = ref<string>()
  const opened = { groups: new Set<string>(), items: new Set<string>(), audits: new Set<string>() }
  /** The current match by where it falls, so new output does not move it. */
  let current: { key: string; scope: string; ordinal: number } | undefined
  /** What the last search ran on: a new one starts from the view, new output keeps the current match. */
  let searched: { term: string; matchCase: boolean; useRegex: boolean; scope: FindScope } | undefined
  let navigation = 0
  let typing: ReturnType<typeof setTimeout> | undefined
  let paintFrame = 0
  let observer: MutationObserver | undefined

  const rows = computed(() => [...options.settled.value, ...options.active.value])
  function scopedParts(entry: DisplayRow, context: FindContext, current: FindScope): FindPart[] {
    if (current === "all") return rowParts(entry, context)
    if (current === "tools") {
      if (entry.kind === "work") {
        const items = entry.items.filter((item) => item.kind === "tool")
        return items.length === 0 ? [] : rowParts({ ...entry, items }, context)
      }
      return entry.kind === "row" && entry.row.kind === "shell" ? rowParts(entry, context) : []
    }
    if (entry.kind !== "row") return []
    if (current === "replies") return entry.row.kind === "assistant" ? rowParts(entry, context) : []
    return entry.row.kind === "user" ? rowParts(entry, context) : []
  }
  // Apart, so a reply streaming in reads only the rows under way again.
  const settledParts = computed(() => open.value ? options.settled.value.map((row) => scopedParts(row, options.context(), scope.value)) : [])
  const activeParts = computed(() => open.value ? options.active.value.map((row) => scopedParts(row, options.context(), scope.value)) : [])
  const result = computed(() => {
    if (!open.value) return { matches: [] as FindMatch[], capped: false, invalid: false }
    return findMatches([...settledParts.value, ...activeParts.value], rows.value.map((row) => row.key), term.value, matchCase.value, undefined, useRegex.value)
  })
  const total = computed(() => result.value.matches.length)

  watch(query, (value) => {
    clearTimeout(typing)
    typing = undefined
    if (value === "" || value === term.value) term.value = value
    else typing = setTimeout(() => { term.value = value }, 120)
  })

  watch(result, (next) => {
    // Closed, the bar keeps no search: opening it again starts a new one from the view.
    if (!open.value) return
    const fresh = searched === undefined || searched.term !== term.value || searched.matchCase !== matchCase.value || searched.useRegex !== useRegex.value || searched.scope !== scope.value
    searched = { term: term.value, matchCase: matchCase.value, useRegex: useRegex.value, scope: scope.value }
    if (fresh) {
      current = undefined
      index.value = 0
      if (next.matches.length === 0) {
        schedulePaint()
        return
      }
      void goTo(startIndex(next.matches))
      return
    }
    const kept = current === undefined ? -1 : next.matches.findIndex((match) => match.key === current!.key && match.scope === current!.scope && match.ordinal === current!.ordinal)
    index.value = kept !== -1 ? kept : Math.min(index.value, Math.max(0, next.matches.length - 1))
    schedulePaint()
  })

  function rowElement(row: number): Element | null {
    return options.list.value?.querySelector(`.virtual-timeline-row[data-index="${row}"]`) ?? null
  }

  /** The range of a match on screen, if its row is rendered and shows it. */
  function matchRange(match: FindMatch | undefined): Range | undefined {
    if (match === undefined) return undefined
    const element = rowElement(match.row)
    const scope = match.scope === ROW_SCOPE ? element : element?.querySelector(`[data-find-item="${CSS.escape(match.scope)}"]`)
    if (scope === null || scope === undefined) return undefined
    const ranges = findTextRanges(findRoots(scope), term.value, matchCase.value, useRegex.value, match.ordinal + 1)
    return ranges.length === 0 ? undefined : ranges[Math.min(match.ordinal, ranges.length - 1)]
  }

  function currentRange(): Range | undefined {
    return matchRange(result.value.matches[index.value])
  }

  /**
   * Where a new search starts: the first match from the top of the view down. The first row on
   * screen may begin above it, so its matches up there are passed over.
   */
  function startIndex(matches: readonly FindMatch[]): number {
    const first = options.firstShown()
    const from = matches.findIndex((match) => match.row >= first)
    if (from === -1) return 0
    const viewport = options.viewport.value
    if (matches[from]!.row !== first || viewport === undefined) return from
    const firstRowEl = rowElement(first)
    if (firstRowEl === null) return from
    const top = viewport.getBoundingClientRect().top + options.topInset()
    const maxOrdinalByScope = new Map<string, number>()
    for (let position = from; position < matches.length && matches[position]!.row === first; position++) {
      const match = matches[position]!
      const prev = maxOrdinalByScope.get(match.scope) ?? -1
      if (match.ordinal > prev) maxOrdinalByScope.set(match.scope, match.ordinal)
    }
    const rangesByScope = new Map<string, Range[]>()
    for (let position = from; position < matches.length && matches[position]!.row === first; position++) {
      const match = matches[position]!
      let ranges = rangesByScope.get(match.scope)
      if (ranges === undefined) {
        const scopeEl = match.scope === ROW_SCOPE
          ? firstRowEl
          : firstRowEl.querySelector(`[data-find-item="${CSS.escape(match.scope)}"]`)
        ranges = scopeEl === null
          ? []
          : findTextRanges(findRoots(scopeEl), term.value, matchCase.value, useRegex.value, (maxOrdinalByScope.get(match.scope) ?? 0) + 1)
        rangesByScope.set(match.scope, ranges)
      }
      const range = ranges.length === 0 ? undefined : ranges[Math.min(match.ordinal, ranges.length - 1)]
      if (range === undefined || range.getBoundingClientRect().bottom > top) return position
    }
    const after = matches.findIndex((match) => match.row > first)
    return after === -1 ? from : after
  }

  function scopedRoots(list: HTMLElement): Iterable<Element> {
    if (scope.value === "all") return list.querySelectorAll("[data-find]")
    const roots: Element[] = []
    const currentScope = scope.value
    for (const rowEl of list.querySelectorAll(".virtual-timeline-row[data-index]")) {
      const idx = Number((rowEl as HTMLElement).dataset.index)
      const entry = Number.isInteger(idx) ? rows.value[idx] : undefined
      if (entry === undefined) continue
      if (currentScope === "tools") {
        if (entry.kind === "work") {
          for (const item of entry.items) {
            if (item.kind !== "tool") continue
            const itemEl = rowEl.querySelector(`[data-find-item="${CSS.escape(item.id)}"]`)
            if (itemEl !== null) roots.push(...findRoots(itemEl))
          }
        } else if (entry.kind === "row" && entry.row.kind === "shell") {
          roots.push(...findRoots(rowEl))
        }
      } else if (entry.kind === "row") {
        if ((currentScope === "replies" && entry.row.kind === "assistant")
          || (currentScope === "mine" && entry.row.kind === "user")) {
          roots.push(...findRoots(rowEl))
        }
      }
    }
    return roots
  }

  function paint(): void {
    const list = options.list.value
    if (!open.value || list === undefined || term.value.trim() === "" || result.value.invalid || result.value.matches.length === 0) {
      clearMatches(owner)
      return
    }
    paintMatches(owner, findTextRanges(scopedRoots(list), term.value, matchCase.value, useRegex.value), currentRange())
  }

  function schedulePaint(): void {
    if (paintFrame !== 0) return
    paintFrame = requestAnimationFrame(() => {
      paintFrame = 0
      paint()
    })
  }

  /** Opens the group and the step a match falls in; closes what an earlier match opened. */
  function reveal(match: FindMatch): void {
    const entry = rows.value[match.row]
    const group = entry?.kind === "work" && entry.items.length > 1 ? entry.key : undefined
    const item = entry?.kind === "work" ? entry.items.find((candidate) => candidate.id === match.scope) : undefined
    const step = item !== undefined && match.opens ? item.id : undefined
    const audit = entry?.kind === "row" && entry.row.kind === "intelligence-audit" && match.opens ? entry.row.key : undefined
    for (const key of opened.groups) {
      if (key === group) continue
      delete options.expandedGroups.value[key]
      opened.groups.delete(key)
    }
    for (const id of opened.items) {
      if (id === step) continue
      delete options.expandedItems.value[id]
      opened.items.delete(id)
    }
    if (options.expandedAudits !== undefined) {
      for (const key of opened.audits) {
        if (key === audit) continue
        delete options.expandedAudits.value[key]
        opened.audits.delete(key)
      }
    }
    if (group !== undefined && options.expandedGroups.value[group] !== true) {
      options.expandedGroups.value[group] = true
      opened.groups.add(group)
    }
    if (item !== undefined && step !== undefined && !options.itemExpanded(item)) {
      options.expandedItems.value[step] = true
      opened.items.add(step)
    }
    if (options.expandedAudits !== undefined && audit !== undefined && options.expandedAudits.value[audit] !== true) {
      options.expandedAudits.value[audit] = true
      opened.audits.add(audit)
    }
    revealedUser.value = entry?.kind === "row" && entry.row.kind === "user" ? entry.row.key : undefined
    revealedShell.value = entry?.kind === "row" && entry.row.kind === "shell" && match.opens
      ? { key: entry.row.key, seq: ++revealShellSeq }
      : undefined
    revealedWorkItem.value = entry?.kind === "work" ? item?.id : undefined
  }

  /** Makes match `position` current: opens what hides it, brings it into view and paints it apart. */
  async function goTo(position: number): Promise<void> {
    const match = result.value.matches[position]
    if (match === undefined) return
    const token = ++navigation
    index.value = position
    current = { key: match.key, scope: match.scope, ordinal: match.ordinal }
    reveal(match)
    options.stopFollowing()
    await nextTick()
    // Rows render at an estimated height until measured: look again until the match holds still.
    // A row off screen is not rendered, so it is scrolled to first.
    let last: number | undefined
    let scrolls = 0
    for (let attempt = 0; attempt < 8; attempt++) {
      const range = currentRange()
      const viewport = options.viewport.value
      if (range === undefined || viewport === undefined) {
        if (scrolls < 2) {
          options.scrollToRow(match.row)
          scrolls++
        }
      } else {
        revealRange(range, viewport, options.topInset())
        paint()
        const top = range.getBoundingClientRect().top
        if (last !== undefined && Math.abs(top - last) < 1) return
        last = top
      }
      await frame()
      if (token !== navigation || !open.value) return
    }
    paint()
  }

  function step(delta: number): void {
    const count = total.value
    if (count === 0) return
    void goTo((index.value + delta + count) % count)
  }

  /** The words selected in this transcript, as a search to start from: one short line. */
  function selectedText(): string | undefined {
    const selection = window.getSelection()
    const viewport = options.viewport.value
    if (selection === null || selection.isCollapsed || viewport === undefined || !viewport.contains(selection.anchorNode)) return undefined
    const text = selection.toString().trim()
    return text === "" || text.length > 200 || text.includes("\n") ? undefined : text
  }

  function show(): void {
    const selected = selectedText()
    if (selected !== undefined && selected !== query.value) {
      query.value = selected
      clearTimeout(typing)
      typing = undefined
      term.value = selected
    } else {
      clearTimeout(typing)
      typing = undefined
      if (term.value !== query.value) term.value = query.value
    }
    if (open.value) return
    open.value = true
    observer = new MutationObserver(schedulePaint)
    if (options.list.value !== undefined) observer.observe(options.list.value, { childList: true, subtree: true, characterData: true })
  }

  /** Closes the bar; what it opened for the current match stays open, where the reader is. */
  function close(): void {
    open.value = false
    clearTimeout(typing)
    typing = undefined
    if (paintFrame !== 0 && typeof cancelAnimationFrame === "function") cancelAnimationFrame(paintFrame)
    paintFrame = 0
    observer?.disconnect()
    observer = undefined
    navigation++
    opened.groups.clear()
    opened.items.clear()
    opened.audits.clear()
    revealedWorkItem.value = undefined
    revealedShell.value = undefined
    revealedUser.value = undefined
    current = undefined
    searched = undefined
    clearMatches(owner)
  }

  /** The reader opened or closed this group or step themselves: the bar leaves it as they set it. */
  function release(id: string): void {
    opened.groups.delete(id)
    opened.items.delete(id)
    opened.audits.delete(id)
  }

  onBeforeUnmount(() => {
    clearTimeout(typing)
    typing = undefined
    if (paintFrame !== 0 && typeof cancelAnimationFrame === "function") cancelAnimationFrame(paintFrame)
    paintFrame = 0
    observer?.disconnect()
    clearMatches(owner)
  })

  return {
    open, query, matchCase, useRegex, scope, index, total, revealedUser, revealedShell, revealedWorkItem,
    capped: computed(() => result.value.capped),
    invalidRegex: computed(() => result.value.invalid),
    /** Whether the search has caught up with what was typed. */
    settledQuery: computed(() => term.value === query.value),
    show, close, release, schedulePaint,
    next: () => step(1),
    previous: () => step(-1),
  }
}
