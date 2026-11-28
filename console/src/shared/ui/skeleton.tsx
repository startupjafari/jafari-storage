import * as React from 'react'

import { cn } from 'shared/lib/utils'

/**
 * Placeholder shown while loading.
 *
 * `fill` — a block or list row that takes all the available height of its shell
 * (DESIGN_SYSTEM §10.4): the placeholder gets `flex-1`, and the `data-skeleton-fill` marker
 * stretches the whole chain of parents to the bottom of the content area (`.sh-page-fill` in
 * globals.css) — while loading. A minimum height is set with `min-h-*`, not
 * `h-*`: in normal flow (modal, popover) the placeholder stays at that height. List rows
 * with `fill` share the height equally. Without `fill` — an inline placeholder: a text line, an
 * avatar.
 */
function Skeleton({
  className,
  fill = false,
  ...props
}: React.ComponentProps<'div'> & { fill?: boolean }) {
  return (
    <div
      data-slot="skeleton"
      data-skeleton-fill={fill ? '' : undefined}
      className={cn('animate-pulse rounded-md bg-muted', fill && 'w-full flex-1', className)}
      {...props}
    />
  )
}

export { Skeleton }
