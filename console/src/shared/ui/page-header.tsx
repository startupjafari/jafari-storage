import type { ReactNode } from 'react'
import { ArrowLeft } from 'lucide-react'
import { Button } from './button'
import { cn } from '../lib/utils'

export interface PageHeaderProps {
  title: ReactNode
  /** Subtitle under the title (small, muted). */
  subtitle?: ReactNode
  /** "Back" button on the left (detail/nested pages). */
  onBack?: () => void
  backLabel?: string
  /** Section switcher — usually `SegmentedTabs`. On the right, before the actions. */
  tabs?: ReactNode
  /**
   * A long selection strip (e.g. cameras on a wall). On the right, before the actions, and
   * it doesn't grow wider than half the header: the rest scrolls horizontally instead of wrapping.
   */
  nav?: ReactNode
  /** Actions on the right (buttons, search, download). */
  actions?: ReactNode
  /**
   * Stretch the header to the full width of the content area, cancelling `main`'s inner padding
   * (default). Turn off where the header isn't at the top level of the page —
   * for example inside a grid column: negative margins would pull it out of the column.
   */
  bleed?: boolean
  className?: string
}

// The page header is a standalone horizontal strip in the same visual language
// as the sidebar: a `bg-sidebar` surface, a divider line below. Inside, in one
// row: [back] [strip] Title(+description) … on the right: tabs + actions.
//
// The strip runs flush against the sidebar and the top of the content area, with no rounding or
// outer margins. `main` in AppShell sets its own padding (p-4 / md:p-6 + safe-area on top),
// so the header cancels it with negative margins — the values must match main.
// The styling is defined here in one place: all pages already use PageHeader.
export function PageHeader({
  title,
  subtitle,
  onBack,
  backLabel,
  tabs,
  nav,
  actions,
  bleed = true,
  className,
}: PageHeaderProps) {
  return (
    <header
      className={cn(
        'flex flex-wrap items-center gap-x-4 gap-y-2 border-b border-border bg-sidebar px-4 py-2 md:px-6',
        // The values mirror `main`'s padding: p-4 / md:p-6 on the sides and
        // pt-[calc(1rem+env(safe-area-inset-top))] / md:pt-6 on top.
        bleed && 'mt-[calc(-1rem-env(safe-area-inset-top))] -mx-4 md:-mx-6 md:-mt-6',
        className,
      )}
    >
      {onBack && (
        <Button
          variant="ghost"
          size="sm"
          icon
          className="-ml-1.5 shrink-0"
          onClick={onBack}
          aria-label={backLabel}
        >
          <ArrowLeft className="size-5" aria-hidden />
        </Button>
      )}
      <div className="flex min-w-0 items-center gap-3">
        {/* A vertical strip instead of a section icon: the same anchor for the title, but without
            an image, which differs on every page and competes with the icon of the same section
            in the sidebar. */}
        <span className="h-8 w-1 shrink-0 rounded-full bg-primary" aria-hidden />
        {/* `leading-tight` — the header strip must not grow: with the normal line height
            a title with a subtitle adds an extra ~6 px to it. */}
        <div className="min-w-0">
          <h1 className="truncate text-lg leading-tight font-bold">{title}</h1>
          {subtitle && (
            <p className="truncate text-xs leading-tight text-muted-foreground">{subtitle}</p>
          )}
        </div>
      </div>
      {/* On a phone the strip goes on a separate row under the title. On a wide screen —
          in the row on the right, as wide as its pills, but no wider than half the header: the
          title keeps its room, and a long list scrolls. A short strip is simply pushed
          to the right. */}
      {nav && (
        <div className="order-last -mx-4 w-[calc(100%+2rem)] min-w-0 overflow-x-auto px-4 md:order-none md:mx-0 md:ml-auto md:w-auto md:max-w-1/2 md:px-0">
          {nav}
        </div>
      )}
      {/* Tabs and actions are one right-hand zone: the strip reads as "on the left who I am, on the
          right what I control". `max-w-full` + `flex-wrap`: a set of tabs, search and a button
          doesn't fit in a row on a phone — it wraps inside the header instead of sticking out
          past its edge. */}
      {(tabs || actions) && (
        <div
          className={cn(
            'flex max-w-full shrink-0 flex-wrap items-center justify-end gap-2',
            // With a selection strip, it pushes right — a second `ml-auto` would split the space in
            // half.
            nav ? 'md:ml-0 ml-auto' : 'ml-auto',
          )}
        >
          {tabs}
          {actions}
        </div>
      )}
    </header>
  )
}
