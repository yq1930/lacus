/**
 * Whether a drag carries files from outside the page, the only drag a Session pane takes as attachments.
 * A picture or link dragged out of the page lists files too, so a drag that started here is never one.
 */
let pageDrag = false
let dragSeq = 0
if (typeof document !== "undefined") {
  document.addEventListener("dragstart", () => {
    dragSeq += 1
    pageDrag = true
  }, true)
  // `pointermove` fires only once a drag is over; it clears a source that never sent `dragend`.
  for (const type of ["dragend", "pointermove"]) {
    document.addEventListener(type, () => { pageDrag = false }, true)
  }
  // Defer clearing on capture-phase `drop` to a macrotask (NOT a microtask, which
  // real browsers flush between capture and target/bubble listeners for native UI
  // events) so target/bubble `@drop` handlers still see `pageDrag === true`.
  document.addEventListener("drop", () => {
    const seq = dragSeq
    setTimeout(() => { if (dragSeq === seq) pageDrag = false }, 0)
  }, true)
}

export function carriesFiles(event: DragEvent): boolean {
  return !pageDrag && [...(event.dataTransfer?.types ?? [])].includes("Files")
}
