import { useEffect, useRef } from 'react'

/**
 * The system "back" button closes the overlay, not the app.
 *
 * In an installed Android PWA, "back" from the root exits the whole app. If a modal that is
 * not in the history is open, the gesture closes everything and the person loses the screen
 * instead of closing the window. So for the lifetime of the overlay we push a placeholder
 * entry into the history (the URL does not change) and close on `popstate`.
 *
 * Closing with the cross or Esc removes the entry again, otherwise "back" would lead to an
 * empty step. If by the time of unmount the top entry is no longer ours, the user left the
 * window via a link and the history must not be touched: `back()` would cancel the navigation.
 *
 * Removing the entry is deferred to a macrotask because of StrictMode. In dev
 * (`reactStrictMode: true`) React mounts the effect twice: setup, cleanup, setup, on the same
 * component instance. If the entry were removed synchronously in cleanup, `history.back()`
 * would go into the browser queue and its `popstate` would arrive during the SECOND setup,
 * which calls `onClose`, and the window would close in the same frame it opened. From outside
 * this looks like "modals do not open at all". The second setup manages to cancel the deferred
 * removal (the timer lives in a `ref`, which is preserved for the remounted instance); on a
 * real close there is nobody to cancel it, and the entry is removed as before.
 *
 * Windows can be nested: from a post you open a forward or a report. `popstate` reaches all
 * open windows at once, and removing the nested window's entry (closed with the cross) is
 * also a `popstate`. Previously the post underneath closed on it too. So the entry holds the
 * whole chain of open windows (`shOverlays`), and a window closes only if its id is no longer
 * in the current entry: "back" removes exactly the top window and the parent stays.
 */

type OverlayState = { shOverlay?: string; shOverlays?: string[] } | null

function overlayStack(): string[] {
  return (window.history.state as OverlayState)?.shOverlays ?? []
}

let counter = 0

export function useBackClose(onClose: () => void): void {
  const onCloseRef = useRef(onClose)
  onCloseRef.current = onClose

  // These outlive a single effect run: the id of our history entry and its deferred removal.
  const idRef = useRef<string | null>(null)
  const undoRef = useRef<ReturnType<typeof setTimeout> | null>(null)

  useEffect(() => {
    if (typeof window === 'undefined') return

    if (undoRef.current) {
      // Remount of the same instance: the entry from the previous setup is still in the
      // history, so cancel its removal and reuse it without a new pushState.
      clearTimeout(undoRef.current)
      undoRef.current = null
    } else {
      const id = `overlay-${++counter}`
      idRef.current = id
      // Same URL: the address bar and route do not change, only the history length does.
      window.history.pushState(
        { ...window.history.state, shOverlay: id, shOverlays: [...overlayStack(), id] },
        '',
      )
    }

    let closedByBack = false
    const onPop = (): void => {
      // The entry of a window above ours was removed: ours is still in the history, not our turn.
      if (idRef.current && overlayStack().includes(idRef.current)) return
      closedByBack = true
      onCloseRef.current()
    }
    window.addEventListener('popstate', onPop)

    return () => {
      window.removeEventListener('popstate', onPop)
      // Left via "back": the browser already removed the entry, nothing to do.
      if (closedByBack) {
        idRef.current = null
        return
      }
      undoRef.current = setTimeout(() => {
        undoRef.current = null
        const current = (window.history.state as OverlayState)?.shOverlay
        if (current === idRef.current) window.history.back()
        idRef.current = null
      }, 0)
    }
  }, [])
}

/**
 * An action that navigates away from the page (`router.push`), right after a window closes.
 *
 * The window removes its history entry with `history.back()` only after unmount. On `push`,
 * Next carries the current `history.state` into the new entry, along with the window's mark,
 * and the deferred `back()` takes the new entry for its own: the address rolls back even
 * though the screen already shows the new page. So the navigation waits for the `popstate`
 * from that `back()`; if the window did not remove an entry (it was closed with "back"), a
 * safety timer fires.
 */
export function afterOverlayClose(action: () => void): void {
  let done = false
  const run = (): void => {
    if (done) return
    done = true
    window.removeEventListener('popstate', run)
    action()
  }
  window.addEventListener('popstate', run)
  window.setTimeout(run, 300)
}
