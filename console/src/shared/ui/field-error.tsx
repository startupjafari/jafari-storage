import { useLayoutEffect, useRef, useState, type CSSProperties, type ReactNode } from 'react'

import { cn } from 'shared/lib/utils'

// Field error (DESIGN_SYSTEM §10.3). Sits in the label row on the right: a field whose first
// child is a label is laid out as a "label | error" grid by the `[data-field-error]` rule in
// globals.css. So the error doesn't add a row under the field, and the form doesn't jump in
// height when it appears. Markup order is unchanged — after the control: a screen reader reads
// the field, then what's wrong with it. A field without a label as its first row (a checkbox
// with text on the right, a label with a "Forgot password?" link) keeps the error below it.
//
// Text that doesn't fit is a marquee: the component measures the width itself and, if the text
// is longer than the space, smoothly scrolls it to the end and back. Under "reduced motion"
// there is no scrolling — the text is truncated with an ellipsis, the full one in a tooltip.
//
// `role="alert"` is required, otherwise a screen reader won't announce the text that appears.
// An empty value renders nothing, so the call can be placed unconditionally:
// <FieldError>{errors.title?.message}</FieldError>.

/** Scroll speed — px per second; plus pauses at the start and end (keyframes). */
const MARQUEE_SPEED = 40
const MARQUEE_MIN_SECONDS = 4

export function FieldError({ children, className }: { children?: ReactNode; className?: string }) {
  const box = useRef<HTMLParagraphElement>(null)
  const text = useRef<HTMLSpanElement>(null)
  const [overflow, setOverflow] = useState(0)
  const visible = Boolean(children)

  useLayoutEffect(() => {
    const boxEl = box.current
    const textEl = text.current
    if (!visible || !boxEl || !textEl) return
    const measure = (): void => {
      const extra = textEl.scrollWidth - boxEl.clientWidth
      setOverflow(extra > 1 ? Math.ceil(extra) : 0)
    }
    measure()
    // Without ResizeObserver (old browser, jsdom in tests) we measure once on display.
    if (typeof ResizeObserver === 'undefined') return
    const observer = new ResizeObserver(measure)
    observer.observe(boxEl)
    observer.observe(textEl)
    return () => observer.disconnect()
  }, [visible, children])

  if (!visible) return null
  const style =
    overflow > 0
      ? ({
          '--sh-marquee-shift': `-${overflow}px`,
          '--sh-marquee-duration': `${Math.max(MARQUEE_MIN_SECONDS, overflow / MARQUEE_SPEED + 3)}s`,
        } as CSSProperties)
      : undefined
  return (
    <p
      ref={box}
      role="alert"
      data-field-error=""
      title={overflow > 0 && typeof children === 'string' ? children : undefined}
      className={cn('min-w-0 overflow-hidden text-xs leading-tight text-destructive', className)}
    >
      <span
        ref={text}
        data-marquee={overflow > 0 ? '' : undefined}
        className="inline-block max-w-none whitespace-nowrap"
        style={style}
      >
        {children}
      </span>
    </p>
  )
}
