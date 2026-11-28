import { useCallback, useEffect, useRef, useState } from 'react'
import {
  createSpring,
  prefersReducedMotion,
  projectMomentum,
  velocityFrom,
  type SpringHandle,
} from './spring'

// A horizontal row that may not fit: tabs, filter chips, thumbnails, a toolbar.
//
// What the hook takes care of:
//  1. Dragging the row with the mouse: on desktop such rows have no scrollbar (it would
//     cover the edge of the content), so without dragging the far items are unreachable.
//     On release there is spring inertia (DESIGN_SYSTEM §7.1: start from the on-screen
//     value, the gesture velocity is passed into the animation, decision by projection).
//  2. Scrolling the row with the mouse wheel while the cursor is over it. The vertical wheel
//     is the most common way to scroll on a PC, and "scrolled over the row and nothing
//     happened" reads as a dead element. Shift+wheel is left alone: it is the system
//     horizontal gesture, and Ctrl zooms the page. At the row's edges the wheel is handed
//     to the page, otherwise the page gets stuck.
//  3. Knowing that the row really scrolls and which edge it is at: the fade mask is built
//     from this, so "there is more" is visible rather than guessed.
//  4. Bringing a given element into the visible area (`reveal`), so the active tab does not
//     stay behind the clip.
//  5. Scrolling the row by a page (`scrollPage`), for arrows at the row's edges.
//
// On touch screens the gesture is NOT intercepted: native inertial scrolling is
// interruptible, knows its edges, tells horizontal from vertical pan (a finger on the row
// may be dragging the page) and respects system settings. A custom version would be
// strictly worse.

/** Below this offset the gesture is a click, not a drag. */
const DRAG_SLOP = 4
/** Fade width at the edge, px. */
const FADE = 24
/** Margin when bringing an element into view: it must not stick to the clip edge. */
const REVEAL_PAD = 16
/** Window of points for computing the release velocity. */
const HISTORY = 10
/**
 * Arrow step as a fraction of the visible width. Not the whole screen: the edge items stay
 * in view, so it is clear where the row continued from.
 */
const PAGE = 0.8

export interface ScrollRowController<T extends HTMLElement> {
  /**
   * Ref of the track itself. A callback, not an object: the row may appear later than its
   * parent (in StudentHub, chat folders arrive together with the chats), and a one-off binding
   * to `ref.current` would never wait for the node.
   */
  ref: (node: T | null) => void
  /** The content is wider than the track: the row really scrolls. */
  overflowing: boolean
  atStart: boolean
  atEnd: boolean
  /** The mouse is dragging the row right now: "grabbing" cursor, text is not selected. */
  dragging: boolean
  /** Bring a row element into the visible area. */
  reveal: (child: HTMLElement | null) => void
  /** Scroll the row by one page left (-1) or right (1). */
  scrollPage: (dir: -1 | 1) => void
  /** Edge fade mask for `mask-image`; `undefined` when the row fits entirely. */
  fadeMask: string | undefined
}

export function useScrollRow<T extends HTMLElement = HTMLDivElement>(): ScrollRowController<T> {
  const [node, setNode] = useState<T | null>(null)
  const [overflowing, setOverflowing] = useState(false)
  const [atStart, setAtStart] = useState(true)
  const [atEnd, setAtEnd] = useState(false)
  const [dragging, setDragging] = useState(false)
  const springRef = useRef<SpringHandle | null>(null)
  // The row was just dragged: suppress the click born from the fling, otherwise it hits a tab.
  const draggedRef = useRef(false)

  const ref = useCallback((next: T | null): void => {
    setNode(next)
  }, [])

  const measure = useCallback((): void => {
    if (!node) return
    const max = node.scrollWidth - node.clientWidth
    setOverflowing(max > 1)
    setAtStart(node.scrollLeft <= 1)
    setAtEnd(node.scrollLeft >= max - 1)
  }, [node])

  // After every render: the row content changes without its size changing (counters arrived,
  // a filter was added), and ResizeObserver does not see that.
  useEffect(() => {
    measure()
  })

  useEffect(() => {
    if (!node) return
    // ResizeObserver is not available everywhere (jsdom in tests): without it we still
    // re-measure on scroll and after render, so the row will not break, it just will not
    // notice container size changes.
    const observer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(measure)
    observer?.observe(node)
    node.addEventListener('scroll', measure, { passive: true })
    return () => {
      observer?.disconnect()
      node.removeEventListener('scroll', measure)
    }
  }, [node, measure])

  /** Spring-driven `scrollLeft` easing. `velocity` is the scroll velocity, px/s. */
  const glide = useCallback((el: T, target: number, velocity?: number): void => {
    springRef.current?.stop()
    if (Math.abs(target - el.scrollLeft) < 1 && !velocity) return
    if (prefersReducedMotion()) {
      el.scrollLeft = target
      return
    }
    const spring = createSpring({
      from: el.scrollLeft,
      // No overshoot: a row bouncing back from the edge reads as a scrolling glitch, not as
      // liveliness.
      damping: 1,
      response: 0.4,
      onChange: (value) => {
        el.scrollLeft = value
      },
    })
    springRef.current = spring
    spring.to(target, velocity)
  }, [])

  useEffect(() => {
    if (!node) return

    let startX = 0
    let base = 0
    let active = false
    let moved = false
    let history: { position: number; time: number }[] = []

    const maxScroll = (): number => node.scrollWidth - node.clientWidth

    const onPointerDown = (e: PointerEvent): void => {
      // Mouse only and left button only: touch is left to native scrolling, pen and the
      // right button to system gestures.
      if (e.pointerType !== 'mouse' || e.button !== 0) return
      if (maxScroll() < 1) return
      springRef.current?.stop()
      // Clear the flag here, not only in the click handler: if the mouse is released outside
      // the row there will be no click on it, and a left-set flag would swallow the next press.
      draggedRef.current = false
      active = true
      moved = false
      startX = e.clientX
      base = node.scrollLeft
      history = [{ position: e.clientX, time: performance.now() }]
    }

    const onPointerMove = (e: PointerEvent): void => {
      if (!active) return
      const dx = e.clientX - startX
      if (!moved) {
        if (Math.abs(dx) < DRAG_SLOP) return
        moved = true
        draggedRef.current = true
        setDragging(true)
      }
      node.scrollLeft = base - dx
      history.push({ position: e.clientX, time: performance.now() })
      if (history.length > HISTORY) history.shift()
      // Dragging the row is not text selection in the captions.
      e.preventDefault()
    }

    const onPointerUp = (): void => {
      if (!active) return
      active = false
      if (!moved) return
      setDragging(false)
      // Mouse velocity is opposite to scrolling: dragging right makes scrollLeft decrease.
      const scrollVelocity = -velocityFrom(history)
      const target = Math.max(
        0,
        Math.min(node.scrollLeft + projectMomentum(scrollVelocity), maxScroll()),
      )
      glide(node, target, scrollVelocity)
    }

    const onClick = (e: MouseEvent): void => {
      if (!draggedRef.current) return
      draggedRef.current = false
      e.preventDefault()
      e.stopPropagation()
    }

    // The wheel over the row scrolls the row, not the page. A trackpad horizontal gesture
    // (|deltaX| > |deltaY|) is left to the browser: it already does exactly what is needed.
    const onWheel = (e: WheelEvent): void => {
      if (e.ctrlKey || e.shiftKey) return
      if (Math.abs(e.deltaX) > Math.abs(e.deltaY)) return
      const max = maxScroll()
      if (max < 1 || e.deltaY === 0) return
      // deltaMode: 0 is pixels, 1 is lines, 2 is screens. A line counts as 16px.
      const unit = e.deltaMode === 1 ? 16 : e.deltaMode === 2 ? node.clientWidth : 1
      const delta = e.deltaY * unit
      const at = node.scrollLeft
      // Do not intercept at the edge: otherwise the wheel over the row paralyses page scrolling.
      if ((delta < 0 && at <= 0) || (delta > 0 && at >= max - 1)) return
      e.preventDefault()
      springRef.current?.stop()
      node.scrollLeft = Math.max(0, Math.min(at + delta, max))
    }

    node.addEventListener('pointerdown', onPointerDown)
    // passive: false, otherwise preventDefault is ignored and the page scrolls along with the row.
    node.addEventListener('wheel', onWheel, { passive: false })
    // Move and release go on the window: the mouse leaves the row while the gesture continues.
    window.addEventListener('pointermove', onPointerMove)
    window.addEventListener('pointerup', onPointerUp)
    window.addEventListener('pointercancel', onPointerUp)
    // Capture: suppress the click before it reaches a button inside the row.
    node.addEventListener('click', onClick, true)
    return () => {
      node.removeEventListener('pointerdown', onPointerDown)
      node.removeEventListener('wheel', onWheel)
      window.removeEventListener('pointermove', onPointerMove)
      window.removeEventListener('pointerup', onPointerUp)
      window.removeEventListener('pointercancel', onPointerUp)
      node.removeEventListener('click', onClick, true)
      springRef.current?.stop()
    }
  }, [node, glide])

  const reveal = useCallback(
    (child: HTMLElement | null): void => {
      if (!node || !child) return
      const max = node.scrollWidth - node.clientWidth
      if (max < 1) return
      // Via rectangles rather than offsetLeft: the row need not be the element's offsetParent.
      const row = node.getBoundingClientRect()
      const box = child.getBoundingClientRect()
      const overLeft = box.left - row.left - REVEAL_PAD
      const overRight = box.right - row.right + REVEAL_PAD
      let target = node.scrollLeft
      if (overLeft < 0) target = node.scrollLeft + overLeft
      else if (overRight > 0) target = node.scrollLeft + overRight
      glide(node, Math.max(0, Math.min(target, max)))
    },
    [node, glide],
  )

  const scrollPage = useCallback(
    (dir: -1 | 1): void => {
      if (!node) return
      const max = node.scrollWidth - node.clientWidth
      if (max < 1) return
      glide(node, Math.max(0, Math.min(node.scrollLeft + dir * node.clientWidth * PAGE, max)))
    },
    [node, glide],
  )

  const fadeMask = overflowing
    ? `linear-gradient(to right, transparent 0, black ${atStart ? 0 : FADE}px, black calc(100% - ${
        atEnd ? 0 : FADE
      }px), transparent 100%)`
    : undefined

  return { ref, overflowing, atStart, atEnd, dragging, reveal, scrollPage, fadeMask }
}
