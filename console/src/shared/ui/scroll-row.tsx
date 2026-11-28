import type { ComponentProps } from 'react'
import { useScrollRow } from 'shared/lib/use-scroll-row'
import { cn } from 'shared/lib/utils'

// A horizontal row that may not fit on the screen: chips, thumbnails, a toolbar, steps.
// Such rows don't show a scrollbar (it covers the content's edge), so
// on their own they don't signal that they scroll, or how to do it with a mouse. Here
// everything is combined: hidden scrolling, mouse drag with inertia (on a touch screen —
// native scrolling, §7.1) and edge fading as a "there's more" hint.
//
// Tabs with a selected value use `SegmentedTabs` instead: on top of the row it also has
// scrolling the active item into view and collapsing into a select on a narrow screen.

export interface ScrollRowProps extends ComponentProps<'div'> {
  /** Edge fading. Turn off if the row sits on a non-uniform background and the mask cuts it. */
  fade?: boolean
}

export function ScrollRow({ className, style, fade = true, children, ...props }: ScrollRowProps) {
  const row = useScrollRow<HTMLDivElement>()
  const mask = fade ? row.fadeMask : undefined

  return (
    <div
      ref={row.ref}
      className={cn(
        'flex min-w-0 max-w-full overflow-x-auto [scrollbar-width:none] [&::-webkit-scrollbar]:hidden',
        // A hand cursor only where there is a mouse and somewhere to drag.
        row.overflowing && 'cursor-grab',
        row.dragging && 'cursor-grabbing select-none',
        className,
      )}
      style={{ maskImage: mask, WebkitMaskImage: mask, ...style }}
      {...props}
    >
      {children}
    </div>
  )
}
