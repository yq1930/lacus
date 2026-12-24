/**
 * True only when a pointer click landed outside a native `<dialog>`'s visible
 * bounding box (on its `::backdrop`), never on its inner padding or gaps.
 */
export function isBackdropClick(dialog: HTMLDialogElement | undefined, event: MouseEvent): boolean {
  if (dialog === undefined || event.target !== dialog) return false
  const box = typeof dialog.getBoundingClientRect === "function" ? dialog.getBoundingClientRect() : undefined
  if (box === undefined || box.width === 0 || box.height === 0) return false
  return event.clientX < box.left || event.clientX > box.right || event.clientY < box.top || event.clientY > box.bottom
}
