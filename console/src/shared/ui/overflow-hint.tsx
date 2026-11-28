import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { useI18n } from 'shared/i18n'
import { Copy } from 'lucide-react'
import { toast } from 'sonner'

// A hint on truncated text — across the whole app with a single handler.
//
// Text with an ellipsis (`truncate`, `line-clamp-*`, any `text-overflow: ellipsis`) shows the
// full text with a "Copy" button on mouse hover or focus — like
// `TableText` in tables. The hint appears only on actually truncated text: on every row it
// would be a nuisance. A separate component at each of the three hundred places — same behavior,
// but a new place would again be left without a hint; here it is picked up automatically.
//
// Mounted once in providers. An element with its own hint (TableText), or one that shouldn't
// have it, uses `data-overflow-hint="off"` on itself or an ancestor. Touch isn't handled:
// there is no hover on a phone, and a long press is taken by system text selection.

/** Delay before showing, ms: like the other hints (TooltipProvider). */
const SHOW_DELAY = 200
/** Delay before hiding, ms: time to move the cursor to the "Copy" button. */
const HIDE_DELAY = 150
/** How long after scrolling not to look for truncated text under the cursor, ms. */
const SCROLL_QUIET = 150
/**
 * How many ancestors to check from the element under the cursor: the cursor may be on a nested
 * span.
 */
const MAX_DEPTH = 4
/** Offset of the hint from the text and from the window edges, px. */
const GAP = 6
const EDGE = 8

interface Hint {
  text: string
  rect: DOMRect
}

/**
 * How an element's text is truncated: to a line (`text-overflow: ellipsis`), by number of
 * lines (`line-clamp`), or not at all.
 */
function clipKind(style: CSSStyleDeclaration): 'line' | 'lines' | null {
  if (style.textOverflow === 'ellipsis') return 'line'
  const clamp = style.getPropertyValue('-webkit-line-clamp')
  return clamp && clamp !== 'none' ? 'lines' : null
}

/** The nearest truncated element from `start` upward, if it deserves a hint. */
function findClipped(start: Element | null): HTMLElement | null {
  let el = start instanceof HTMLElement ? start : (start?.parentElement ?? null)
  for (let depth = 0; el && depth < MAX_DEPTH; depth++, el = el.parentElement) {
    if (el.matches('input, textarea, select, [contenteditable="true"]')) return null
    const kind = clipKind(getComputedStyle(el))
    if (!kind) continue
    // An ellipsis is set but the text fits — no hint needed, and no reason to look higher.
    const clipped =
      kind === 'line' ? el.scrollWidth > el.clientWidth + 1 : el.scrollHeight > el.clientHeight + 1
    if (!clipped || el.closest('[data-overflow-hint="off"]')) return null
    return el.innerText.trim() ? el : null
  }
  return null
}

export function OverflowHint() {
  const { t } = useI18n()
  const [hint, setHint] = useState<Hint | null>(null)
  const [pos, setPos] = useState<{ top: number; left: number } | null>(null)
  const box = useRef<HTMLDivElement>(null)
  const target = useRef<HTMLElement | null>(null)
  const showTimer = useRef<number | undefined>(undefined)
  const hideTimer = useRef<number | undefined>(undefined)

  const hide = useCallback(() => {
    window.clearTimeout(showTimer.current)
    window.clearTimeout(hideTimer.current)
    target.current = null
    setHint(null)
    setPos(null)
  }, [])

  const scheduleHide = useCallback(() => {
    window.clearTimeout(showTimer.current)
    window.clearTimeout(hideTimer.current)
    hideTimer.current = window.setTimeout(hide, HIDE_DELAY)
  }, [hide])

  const scheduleShow = useCallback((el: HTMLElement) => {
    window.clearTimeout(hideTimer.current)
    if (target.current === el) return
    window.clearTimeout(showTimer.current)
    target.current = el
    showTimer.current = window.setTimeout(() => {
      if (target.current !== el || !el.isConnected) return
      setPos(null)
      setHint({ text: el.innerText.trim(), rect: el.getBoundingClientRect() })
    }, SHOW_DELAY)
  }, [])

  useEffect(() => {
    const inHint = (node: EventTarget | null): boolean =>
      node instanceof Node && !!box.current?.contains(node)

    // Wheel scrolling moves text under a stationary cursor, and pointerover fires for every
    // element that passes by — with getComputedStyle on each. During scrolling and right after it
    // the hint isn't needed anyway (scroll hides it), so we skip such events.
    let scrolledAt = 0
    const onScroll = (): void => {
      scrolledAt = performance.now()
      hide()
    }
    const onOver = (e: PointerEvent): void => {
      if (e.pointerType === 'touch' || inHint(e.target)) return
      if (performance.now() - scrolledAt < SCROLL_QUIET) return
      const el = findClipped(e.target as Element)
      if (el) scheduleShow(el)
      else if (target.current && !target.current.contains(e.target as Node)) scheduleHide()
    }
    const onFocus = (e: FocusEvent): void => {
      if (inHint(e.target)) return
      const node = e.target as Element
      // Focus is usually on a link, while the nested text is truncated.
      const el =
        findClipped(node) ?? findClipped(node.querySelector?.('.truncate, [class*="line-clamp-"]'))
      if (el) scheduleShow(el)
      else scheduleHide()
    }
    const onKey = (e: KeyboardEvent): void => {
      if (e.key === 'Escape') hide()
    }
    const onDown = (e: PointerEvent): void => {
      if (!inHint(e.target)) hide()
    }

    document.addEventListener('pointerover', onOver, true)
    document.addEventListener('focusin', onFocus, true)
    document.addEventListener('keydown', onKey, true)
    document.addEventListener('pointerdown', onDown, true)
    // The text moved out from under the hint — it's no longer about that place.
    window.addEventListener('scroll', onScroll, true)
    window.addEventListener('resize', hide)
    return () => {
      document.removeEventListener('pointerover', onOver, true)
      document.removeEventListener('focusin', onFocus, true)
      document.removeEventListener('keydown', onKey, true)
      document.removeEventListener('pointerdown', onDown, true)
      window.removeEventListener('scroll', onScroll, true)
      window.removeEventListener('resize', hide)
      window.clearTimeout(showTimer.current)
      window.clearTimeout(hideTimer.current)
    }
  }, [hide, scheduleHide, scheduleShow])

  // We position by the hint's final size: below the text, and if it doesn't fit — above it;
  // horizontally — from the start of the text, but not past the window edge.
  useLayoutEffect(() => {
    const el = box.current
    if (!hint || !el) return
    const { width, height } = el.getBoundingClientRect()
    const { rect } = hint
    const below = rect.bottom + GAP
    const top =
      below + height <= window.innerHeight - EDGE ? below : Math.max(EDGE, rect.top - GAP - height)
    const left = Math.min(Math.max(EDGE, rect.left), window.innerWidth - width - EDGE)
    setPos({ top, left })
  }, [hint])

  function copy(): void {
    if (!hint) return
    navigator.clipboard.writeText(hint.text).then(
      () => toast.success(t('ui.copied')),
      () => toast.error(t('ui.copyFailed')),
    )
  }

  if (!hint) return null
  return createPortal(
    <div
      ref={box}
      role="tooltip"
      data-overflow-hint="off"
      onPointerEnter={() => window.clearTimeout(hideTimer.current)}
      onPointerLeave={scheduleHide}
      style={{
        top: pos?.top ?? 0,
        left: pos?.left ?? 0,
        visibility: pos ? 'visible' : 'hidden',
      }}
      className="fixed z-[300] flex max-w-sm items-start gap-2 rounded-lg bg-foreground px-2.5 py-1.5 text-xs text-background shadow-md animate-in fade-in-0 zoom-in-95"
    >
      <span className="break-words whitespace-pre-line select-text">{hint.text}</span>
      <button
        type="button"
        onClick={copy}
        aria-label={t('ui.copy')}
        className="shrink-0 cursor-pointer rounded p-0.5 opacity-70 transition-opacity hover:opacity-100"
      >
        <Copy className="size-3.5" aria-hidden />
      </button>
    </div>,
    document.body,
  )
}
