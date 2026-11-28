import { useEffect } from 'react'

// Locks background scrolling while an overlay (modal/sheet/lightbox) is open.
// Reference counting: nested overlays (e.g. a menu inside a group-info panel) do not unlock
// the background prematurely; the lock is released only when the last one closes.
// The position:fixed technique with saving/restoring scrollY is reliable on iOS Safari, where
// overflow:hidden alone is not enough (the page still rubber-bands/scrolls under the modal).

let lockCount = 0
let savedScrollY = 0
let selectionCount = 0

function apply(): void {
  savedScrollY = window.scrollY
  const { style } = document.body
  style.position = 'fixed'
  style.top = `-${savedScrollY}px`
  style.left = '0'
  style.right = '0'
  style.width = '100%'
  style.overflow = 'hidden'
}

function restore(): void {
  const { style } = document.body
  style.position = ''
  style.top = ''
  style.left = ''
  style.right = ''
  style.width = ''
  style.overflow = ''
  window.scrollTo(0, savedScrollY)
}

// Disabling selection on the whole page. Counted separately from scrolling: not every
// overlay needs it (see the lockSelection parameter below).
function applySelection(): void {
  const { style } = document.body
  style.userSelect = 'none'
  // Safari before 18 does not know the unprefixed property; without the vendor one selection stays.
  style.webkitUserSelect = 'none'
}

function restoreSelection(): void {
  const { style } = document.body
  style.userSelect = ''
  style.webkitUserSelect = ''
}

/**
 * Locks body scrolling while active=true and the component is mounted.
 *
 * `lockSelection` additionally disables text selection on the whole page.
 *
 * Why a separate flag rather than always. `select-none` on the overlay itself does not help
 * and is exactly what causes the problem: the browser, skipping the unselectable top layer,
 * starts selecting what is UNDER it. Drag the mouse over an open viewer and the whole page in
 * the background lights up blue: sidebar, tabs, buttons. The background is neither clickable
 * nor visible at that moment, so there is nothing to select there.
 *
 * So the flag is raised by draggable overlays: viewer, lightbox, image editor, context menus.
 * Overlays with readable text (a profile article) keep selection: people copy from there.
 */
export function useBodyScrollLock(active = true, lockSelection = false): void {
  useEffect(() => {
    if (!active) return
    if (lockCount === 0) apply()
    lockCount += 1
    if (lockSelection) {
      if (selectionCount === 0) applySelection()
      selectionCount += 1
    }
    return () => {
      lockCount = Math.max(0, lockCount - 1)
      if (lockCount === 0) restore()
      if (lockSelection) {
        selectionCount = Math.max(0, selectionCount - 1)
        if (selectionCount === 0) restoreSelection()
      }
    }
  }, [active, lockSelection])
}
