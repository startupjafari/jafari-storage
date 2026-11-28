import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from 'react'
import { MOTION, prefersReducedMotion } from '../lib'
import { cn } from '../lib/utils'

/**
 * The element the menu grew from (long press on a phone): a message in the feed, a chat list
 * row, a notification card. The menu lifts its snapshot above a blurred backdrop, so it needs
 * both the live node (for the clone) and the on-screen geometry at the moment of the press.
 */
export interface MenuAnchor {
  node: HTMLElement
  rect: { top: number; left: number; width: number; height: number }
}

/** Take an anchor from a node. Geometry is captured at once: the list under the dim may shift. */
export function captureAnchor(node: HTMLElement | null | undefined): MenuAnchor | undefined {
  if (!node) return undefined
  const r = node.getBoundingClientRect()
  return { node, rect: { top: r.top, left: r.left, width: r.width, height: r.height } }
}

/** Inset from the screen edges and gap between layout blocks. */
const EDGE = 12
const GAP = 8
/** Below this the snapshot isn't squeezed further: it becomes scrollable. */
const MIN_SNAPSHOT = 96
/** Duration of the layer's exit: `useDismissAnimation` waits as long before unmounting. */
const EXIT_MS = MOTION.exit

/**
 * Snapshot of the element above the dim: a clone of the live node, not a markup rebuild.
 *
 * A clone, because the element is an already rendered piece of UI with everything it can
 * contain (attachments, quote, poll, avatar, counters), and repeating that assembly in a second
 * piece of code means inevitably diverging from the original. The clone is inert: React
 * handlers are not carried over, and buttons shown by `group-hover` stay invisible because
 * there is no parent group here.
 */
function Snapshot({ node }: { node: HTMLElement }) {
  const host = useRef<HTMLDivElement>(null)

  useLayoutEffect(() => {
    const el = host.current
    if (!el) return
    const clone = node.cloneNode(true) as HTMLElement
    // The width is set by the snapshot (measured on the original): relative constraints like
    // `max-w-[75%]` inside the clone would be computed from the overlay's width, and the element
    // would become wider than it was under the finger.
    clone.style.maxWidth = 'none'
    clone.style.width = '100%'
    clone.style.transform = ''
    clone.removeAttribute('id')
    el.replaceChildren(clone)
  }, [node])

  return <div ref={host} aria-hidden />
}

/** Where the snapshot, the top pill and the actions card are placed. */
interface Placement {
  snapshotTop: number
  snapshotHeight: number
  aboveTop: number
  cardTop: number
}

/**
 * A menu at the element itself (Telegram style): the mobile layer of context menus.
 *
 * The bottom sheet that used to be here detached the actions from what they relate to: the
 * finger on one edge of the screen, the message or row on the other, and half covered by the
 * sheet itself. Here the element stays in place and sharp above the blurred backdrop, and the
 * actions grow right out of it: the link "what exactly am I holding now" is not lost.
 *
 * The layout is computed from the anchor's rectangle: if there isn't enough room above or
 * below, the snapshot smoothly slides away to free space; if it doesn't fit in height, it is
 * squeezed and scrolls inside.
 */
export function AnchoredMenuLayer({
  anchor,
  fallbackY,
  align,
  above,
  card,
  closing,
  snapshotClassName,
  onBackdropTap,
}: {
  /** The anchor exists only for a gesture on an element; otherwise the menu sits at the point. */
  anchor?: MenuAnchor | null
  /** Vertical position of the press point: a fallback zero-height anchor. */
  fallbackY: number
  /** The side the pill and card are pressed to: for own messages, the right one. */
  align: 'start' | 'end'
  /** Pill above the snapshot (quick reactions on a message). */
  above?: ReactNode
  /** Actions card below the snapshot. */
  card: ReactNode
  /** The layer is leaving: play the exit animation instead of the appearance. */
  closing?: boolean
  /** Snapshot styling: a list row gets a rounded card, a message bubble doesn't need one. */
  snapshotClassName?: string
  /** A tap on the snapshot = a tap outside the menu: the element under the finger is inert. */
  onBackdropTap: () => void
}) {
  const aboveRef = useRef<HTMLDivElement>(null)
  const cardRef = useRef<HTMLDivElement>(null)
  const [place, setPlace] = useState<Placement | null>(null)
  // Offset of the snapshot from its original place: an element at the screen edge slides away,
  // freeing room for the actions, but smoothly rather than teleporting.
  const [lift, setLift] = useState(0)
  // The first layout is applied as is; relocations (an expanded nested list changes the card's
  // height) use a transition. The flag is raised a frame after the first layout: enable the
  // transition at once and the blocks would arrive from off screen, where they were measured.
  const [settled, setSettled] = useState(false)

  const anchorTop = anchor?.rect.top ?? fallbackY
  const anchorHeight = anchor?.rect.height ?? 0

  useLayoutEffect(() => {
    const measure = (): void => {
      const cardEl = cardRef.current
      if (!cardEl) return
      const cardH = cardEl.offsetHeight
      // On desktop the layer is hidden (display:none): nothing to measure, no layout needed.
      if (!cardH) return
      const aboveH = aboveRef.current?.offsetHeight ?? 0
      const aboveBlock = aboveH ? aboveH + GAP : 0

      const vh = window.innerHeight
      const free = vh - 2 * EDGE - aboveBlock - cardH - GAP
      const snapshotHeight = Math.min(anchorHeight, Math.max(free, MIN_SNAPSHOT))
      const minTop = EDGE + aboveBlock
      const maxTop = Math.max(minTop, vh - EDGE - cardH - GAP - snapshotHeight)
      const snapshotTop = Math.min(Math.max(anchorTop, minTop), maxTop)

      setPlace({
        snapshotTop,
        snapshotHeight,
        aboveTop: snapshotTop - GAP - aboveH,
        cardTop: snapshotTop + snapshotHeight + GAP,
      })
    }

    measure()
    const cardEl = cardRef.current
    if (!cardEl || typeof ResizeObserver === 'undefined') return
    // The card changes height on the fly (the folder list expands in place); without an observer
    // it would slide past the bottom edge while the snapshot stayed at its old place.
    const ro = new ResizeObserver(measure)
    ro.observe(cardEl)
    if (aboveRef.current) ro.observe(aboveRef.current)
    return () => ro.disconnect()
  }, [anchorTop, anchorHeight])

  useEffect(() => {
    if (!place || settled) return
    const id = requestAnimationFrame(() => setSettled(true))
    return () => cancelAnimationFrame(id)
  }, [place, settled])

  useEffect(() => {
    if (!place) return
    const delta = place.snapshotTop - anchorTop
    if (prefersReducedMotion()) {
      setLift(delta)
      return
    }
    // The delay frame is required: set the final value in the same frame as the initial one and
    // the browser has nothing to interpolate between, so there is simply no transition.
    const id = requestAnimationFrame(() => setLift(delta))
    return () => cancelAnimationFrame(id)
  }, [place, anchorTop])

  const move = settled && !prefersReducedMotion()
  // Start the appearance ONLY once the place is known: otherwise the animation managed to play
  // while the block was still off screen, and the menu "appeared" after the dim, no transition.
  const enter = !place
    ? 'invisible'
    : closing
      ? 'animate-out fade-out zoom-out-95'
      : 'animate-in fade-in zoom-in-95'

  return (
    <div className="absolute inset-0 md:hidden">
      {anchor && (
        <div
          className={cn(
            'absolute overflow-y-auto overscroll-contain touch-pan-y',
            closing && 'duration-150 animate-out fade-out',
            snapshotClassName,
          )}
          style={{
            left: anchor.rect.left,
            top: anchor.rect.top,
            width: anchor.rect.width,
            maxHeight: place?.snapshotHeight,
            transform: lift ? `translateY(${lift}px)` : undefined,
            transition: move ? `transform ${MOTION.panel}ms ${MOTION.ease}` : undefined,
          }}
          onClick={onBackdropTap}
        >
          <Snapshot node={anchor.node} />
        </div>
      )}
      {/* Full-width wrappers only position things: a tap outside the pill must close the menu,
          so events are caught by the pill itself, not the wrapper. */}
      {above && (
        <div
          ref={aboveRef}
          style={{
            top: place?.aboveTop ?? 0,
            transition: move ? `top ${MOTION.menu}ms ${MOTION.ease}` : undefined,
          }}
          className={cn(
            'pointer-events-none absolute inset-x-3 flex',
            align === 'end' ? 'justify-end' : 'justify-start',
          )}
        >
          <div
            onClick={(e) => e.stopPropagation()}
            className={cn(
              'pointer-events-auto max-w-full duration-150',
              enter,
              align === 'end' ? 'origin-bottom-right' : 'origin-bottom-left',
            )}
          >
            {above}
          </div>
        </div>
      )}
      <div
        ref={cardRef}
        style={{
          top: place?.cardTop ?? 0,
          transition: move ? `top ${MOTION.menu}ms ${MOTION.ease}` : undefined,
        }}
        className={cn(
          'pointer-events-none absolute inset-x-3 flex',
          align === 'end' ? 'justify-end' : 'justify-start',
        )}
      >
        <div
          onClick={(e) => e.stopPropagation()}
          className={cn(
            // No backdrop-blur of its own: the dim under the card already provides the blur, and
            // a second filter on top of the first costs frames on a phone: the menu appeared late.
            'pointer-events-auto max-h-[80dvh] w-60 max-w-full overflow-y-auto overscroll-contain rounded-2xl border border-border bg-popover shadow-xl duration-150',
            enter,
            align === 'end' ? 'origin-top-right' : 'origin-top-left',
          )}
        >
          {card}
        </div>
      </div>
    </div>
  )
}

export { EXIT_MS as MENU_EXIT_MS }
