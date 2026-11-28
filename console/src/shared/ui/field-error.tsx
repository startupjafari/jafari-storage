import { useLayoutEffect, useRef, useState, type CSSProperties, type ReactNode } from 'react';
import { cn } from 'shared/lib/utils';

// A field's error (StudentHub shared/ui/field-error.tsx, DESIGN_SYSTEM §10.3). It sits in
// the label's row, on the right: a field column whose first child is a label is laid out
// as a "label | error" grid by the `[data-field-error]` rule in styles.css, so the error
// adds no row under the field and the form does not jump. In the markup it stays after
// the control, so a screen reader reads the field first, then what is wrong with it.
//
// Text that does not fit scrolls like a marquee (to the end and back); with reduced
// motion it is cut with an ellipsis and the full text is in the tooltip.
//
// `role="alert"` makes a screen reader announce it. An empty value renders nothing, so the
// call can stay unconditional: <FieldError>{error}</FieldError>.

/** Scroll speed, px per second; plus pauses at both ends (keyframes). */
const MARQUEE_SPEED = 40;
const MARQUEE_MIN_SECONDS = 4;

export function FieldError({
  children,
  className,
  id,
}: {
  children?: ReactNode;
  className?: string;
  /** Console addition: lets the control point at the error with `aria-describedby`. */
  id?: string;
}) {
  const box = useRef<HTMLParagraphElement>(null);
  const text = useRef<HTMLSpanElement>(null);
  const [overflow, setOverflow] = useState(0);
  const visible = Boolean(children);

  useLayoutEffect(() => {
    const boxEl = box.current;
    const textEl = text.current;
    if (!visible || !boxEl || !textEl) return;
    const measure = (): void => {
      const extra = textEl.scrollWidth - boxEl.clientWidth;
      setOverflow(extra > 1 ? Math.ceil(extra) : 0);
    };
    measure();
    // Without ResizeObserver (old browsers, jsdom) measure once when shown.
    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(measure);
    observer.observe(boxEl);
    observer.observe(textEl);
    return () => observer.disconnect();
  }, [visible, children]);

  if (!visible) return null;
  const style =
    overflow > 0
      ? ({
          '--sh-marquee-shift': `-${overflow}px`,
          '--sh-marquee-duration': `${Math.max(MARQUEE_MIN_SECONDS, overflow / MARQUEE_SPEED + 3)}s`,
        } as CSSProperties)
      : undefined;
  return (
    <p
      ref={box}
      id={id}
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
  );
}
