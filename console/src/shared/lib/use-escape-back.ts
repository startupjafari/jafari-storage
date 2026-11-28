import { useEffect, useRef } from 'react'
import { useRouter, useRouterState } from '@tanstack/react-router'

/**
 * Esc goes back to the previous screen.
 *
 * People bring the "Esc = back" expectation from desktop programs, so on nested screens
 * (a job card, settings, a section tab) there is no need to look for a "back" button.
 *
 * Esc is an overloaded key, so the right to it is yielded in turn:
 *   1) an open layer (dialog, menu, popover, media viewer): Esc closes it;
 *   2) focus in an input: Esc leaves the field but does not leave the page;
 *   3) everything else: navigate back.
 *
 * Convention for layers: if you handled Esc, call `preventDefault()`. Listener order does not
 * help here: this hook subscribes at app start, i.e. BEFORE any panel, and without the
 * convention a panel would close while the page went back on the same keypress. So the
 * decision to navigate is deferred to a macrotask, by which time all other listeners have run
 * and have had a chance to mark the event.
 *
 * Radix layers do not call `preventDefault`, so there is a second signal: a node in the DOM
 * (`role="dialog"`, the popper wrapper). We capture it SYNCHRONOUSLY, before unmount: in the
 * macrotask the closed panel will already be gone from the page.
 */

/** Signs of an open layer: dialog role (radix, custom modals), radix poppers, own marker. */
const OVERLAY_SELECTOR =
  '[role="dialog"],[role="alertdialog"],[data-radix-popper-content-wrapper],[data-overlay]'

function isEditable(element: Element | null): element is HTMLElement {
  if (!(element instanceof HTMLElement)) return false
  if (element.isContentEditable) return true
  return element.tagName === 'INPUT' || element.tagName === 'TEXTAREA'
}

export function useEscapeBack(): void {
  const router = useRouter()
  const pathname = useRouterState({ select: (s) => s.location.pathname })
  // Whether there has been at least one navigation inside the app. Without it, Esc on a page
  // opened by a direct link would leave the app entirely, to search results or a blank tab.
  const navigated = useRef(false)
  const entry = useRef(pathname)

  useEffect(() => {
    if (pathname !== entry.current) navigated.current = true
  }, [pathname])

  useEffect(() => {
    function onKey(event: KeyboardEvent): void {
      if (event.key !== 'Escape' || event.defaultPrevented) return
      // Esc with a modifier is not ours: it is a shortcut, not a cancel.
      if (event.ctrlKey || event.metaKey || event.altKey || event.shiftKey) return
      // Snapshot before the layer has a chance to unmount.
      const hadOverlay = document.querySelector(OVERLAY_SELECTOR) !== null

      const active = document.activeElement
      if (isEditable(active)) {
        active.blur()
        return
      }

      setTimeout(() => {
        // A layer was open or someone already handled the press: the page stays where it is.
        if (hadOverlay || event.defaultPrevented) return
        if (!navigated.current || window.history.length <= 1) return
        router.history.back()
      }, 0)
    }

    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [router])
}
