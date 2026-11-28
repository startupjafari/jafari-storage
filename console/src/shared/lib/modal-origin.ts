import type { Ref, RefCallback } from 'react'

// The window grows out of whatever was pressed (as in iOS and Telegram): a "Delete" button
// opens the window from the button, a tile from the tile, and it returns to the same place on
// close. This shows where the window came from and where focus will go back to.
//
// How it works. All windows in the system (`Modal`, `Dialog`, `AlertDialog`, `PromptDialog`,
// and therefore `useConfirm`) enter via tw-animate-css keyframes: the start offset and scale
// come from the `--tw-enter-translate-*` and `--tw-enter-scale` variables, and the end state
// on exit from `--tw-exit-*`. The window sits at the centre of the screen, so it is enough to
// write "where the element was relative to the centre" into these variables when it appears:
// the entrance starts from the element and the exit returns into it. No per-frame measuring,
// no custom animation.
//
// How the element is known. A single document-wide listener (in the capture phase) remembers
// the last press: the nearest interactive element under the pointer, or the press point if
// there is none. A window opened without a press (seconds later, by a timer, by a socket
// event) gets the normal entrance from the centre: a record counts as fresh only briefly.
//
// Reduced motion: the global rule in globals.css zeroes these variables with `!important`,
// leaving a crossfade; an inline style without `!important` does not override it.

/** What counts as the "pressed element": the window grows from all of it, not from a point. */
const INTERACTIVE =
  'button, a[href], [role="button"], [role="menuitem"], [role="tab"], [role="option"], summary, label, input, select'
/** A window opened later than this after a press is not a response to it: normal entrance. */
const FRESH_MS = 1000
/** Start-scale limits: an icon never starts the window as a dot, a tile never at full size. */
const MIN_SCALE = 0.15
const MAX_SCALE = 0.6

interface Origin {
  x: number
  y: number
  width: number
  at: number
}

let last: Origin | null = null
let installed = false
/**
 * Nodes whose start is already recorded. The ref callback runs on every re-render of the
 * window, but only the first appearance decides the entry point: a press inside the window
 * must not retarget the exit.
 */
const configured = new WeakSet<HTMLElement>()

function remember(el: Element | null, x: number, y: number): void {
  const r = el?.getBoundingClientRect()
  last =
    r && r.width > 0 && r.height > 0
      ? { x: r.left + r.width / 2, y: r.top + r.height / 2, width: r.width, at: performance.now() }
      : { x, y, width: 0, at: performance.now() }
}

/** Attach the press listeners once to the document. Calling it again does nothing. */
export function installModalOriginTracker(): void {
  if (installed || typeof document === 'undefined') return
  installed = true
  document.addEventListener(
    'pointerdown',
    (e) => {
      const target = e.target instanceof Element ? e.target.closest(INTERACTIVE) : null
      remember(target, e.clientX, e.clientY)
    },
    true,
  )
  // From the keyboard a window opens with Enter or Space on the focused element: grow from it.
  document.addEventListener(
    'keydown',
    (e) => {
      if (e.key !== 'Enter' && e.key !== ' ') return
      const el = document.activeElement
      if (!el || el === document.body) return
      const r = el.getBoundingClientRect()
      remember(el, r.left + r.width / 2, r.top + r.height / 2)
    },
    true,
  )
}

/** Write the animation start and end into the window node from the last press (if fresh). */
function applyOrigin(node: HTMLElement): void {
  if (configured.has(node)) return
  configured.add(node)
  if (!last || performance.now() - last.at > FRESH_MS) return
  const dx = last.x - window.innerWidth / 2
  const dy = last.y - window.innerHeight / 2
  const width = node.offsetWidth || 1
  const scale = Math.min(MAX_SCALE, Math.max(MIN_SCALE, last.width / width))
  const set = (name: string, value: string): void => node.style.setProperty(name, value)
  set('--tw-enter-translate-x', `${dx}px`)
  set('--tw-enter-translate-y', `${dy}px`)
  set('--tw-enter-scale', String(scale))
  set('--tw-exit-translate-x', `${dx}px`)
  set('--tw-exit-translate-y', `${dy}px`)
  set('--tw-exit-scale', String(scale))
}

/**
 * Ref for the window content: when the node appears, the window is set up to grow from the
 * pressed element. A foreign ref (if one was passed to the window) receives the node as usual.
 */
export function modalOriginRef<T extends HTMLElement>(ref?: Ref<T>): RefCallback<T> {
  return (node) => {
    if (node) applyOrigin(node)
    if (typeof ref === 'function') ref(node)
    else if (ref) (ref as { current: T | null }).current = node
  }
}

// The listener is needed from the first press, not from the first opened window: the window
// module is often loaded as a separate chunk after the click. So it is installed as a side
// effect of the import, and the shell imports the module early (app/providers.tsx).
if (typeof document !== 'undefined') installModalOriginTracker()
