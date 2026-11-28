import { useEffect, useRef, useState, type MouseEvent, type ReactNode } from 'react'
import { createPortal } from 'react-dom'
import { Check, ChevronDown, type LucideIcon } from 'lucide-react'
import { useMediaQuery } from 'shared/lib/use-media-query'
import { useScrollRow } from 'shared/lib/use-scroll-row'
import { cn } from 'shared/lib/utils'

// StudentHub's section switch (shared/ui/segmented-tabs.tsx): a track `bg-muted/50` with
// the active item raised `bg-background shadow-sm`, the others muted.
//
// A row that does not fit a phone has two modes:
//  · It (nearly) fits: a scrolling track, dragged by finger (native) and mouse
//    (`useScrollRow`), fading at its edges; the active item slides into view.
//  · A narrow screen and a row wider than the track: it collapses into one selector, a
//    line with the current item; pressing it brings the list up as an island at the bottom.

/** Narrower than this a list is more honest than scrolling: two or three chips fit. */
const COLLAPSE_QUERY = '(max-width: 25rem)'

export interface SegmentedTabItem<T extends string> {
  value: T
  label: ReactNode
  /** A counter right of the label. 0 is not shown. */
  count?: number
  /** The counter's tone: `accent` (waiting for an answer) or `muted`. Neutral by default. */
  countTone?: 'accent' | 'muted'
  icon?: LucideIcon
}

export interface SegmentedTabsProps<T extends string> {
  items: readonly SegmentedTabItem<T>[]
  value: T
  onChange: (value: T) => void
  /** The accessible name of the group. */
  'aria-label'?: string
  /** Collapse into a selector on a narrow screen. Off where the whole list must be visible. */
  collapsible?: boolean
  /** A denser row, one step down the scale (40 px for a finger, 28 px for a pointer). */
  compact?: boolean
  /** Right click (and the context-menu key) on an item; the row draws no menu itself. */
  onItemContextMenu?: (value: T, event: MouseEvent<HTMLElement>) => void
  /** Items share the row's width equally: a switch spanning a dialog's width. */
  stretch?: boolean
  className?: string
}

export function SegmentedTabs<T extends string>({
  items,
  value,
  onChange,
  'aria-label': ariaLabel,
  collapsible = true,
  compact = false,
  onItemContextMenu,
  stretch = false,
  className,
}: SegmentedTabsProps<T>) {
  const row = useScrollRow<HTMLDivElement>()
  const { reveal } = row
  const narrow = useMediaQuery(COLLAPSE_QUERY)
  const activeRef = useRef<HTMLButtonElement | null>(null)
  const [menuOpen, setMenuOpen] = useState(false)
  // "The row did not fit" is remembered: collapsed there is nothing to measure, and the
  // decision must be stable or the selector and the track would flicker into each other.
  const [tooWide, setTooWide] = useState(false)
  useEffect(() => {
    if (row.overflowing) setTooWide(true)
  }, [row.overflowing])

  const collapsed = collapsible && narrow && tooWide
  const active = items.find((item) => item.value === value)

  // The active item never stays cut off: after a change the track brings it into view.
  useEffect(() => {
    if (!collapsed) reveal(activeRef.current)
  }, [value, collapsed, reveal])

  useEffect(() => {
    if (!menuOpen) return
    function onKey(e: KeyboardEvent): void {
      if (e.key === 'Escape') {
        e.preventDefault()
        setMenuOpen(false)
      }
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [menuOpen])

  function countPill(isActive: boolean, tone?: SegmentedTabItem<T>['countTone']): string {
    return cn(
      'shrink-0 rounded-full px-1.5 py-px text-center text-[0.6875rem] font-semibold tabular-nums',
      tone === 'accent'
        ? 'bg-primary text-primary-foreground'
        : tone === 'muted'
          ? 'bg-muted-foreground/60 text-white'
          : isActive
            ? 'bg-primary/15 text-primary'
            : 'bg-foreground/10 text-muted-foreground',
    )
  }

  if (collapsed) {
    const ActiveIcon = active?.icon
    return (
      <div role="group" aria-label={ariaLabel} className={cn('min-w-0', className)}>
        <button
          type="button"
          aria-expanded={menuOpen}
          onClick={() => setMenuOpen(true)}
          className={cn(
            'flex w-full cursor-pointer items-center gap-2 rounded-2xl border border-border bg-muted/50 px-3.5 text-sm font-medium transition-colors',
            compact ? 'min-h-10' : 'min-h-11',
          )}
        >
          {ActiveIcon && <ActiveIcon className="size-4 shrink-0" aria-hidden />}
          <span className="min-w-0 truncate">{active?.label}</span>
          {!!active?.count && (
            <span className={countPill(true, active.countTone)}>
              {active.count > 99 ? '99+' : active.count}
            </span>
          )}
          <ChevronDown className="ml-auto size-4 shrink-0 text-muted-foreground" aria-hidden />
        </button>

        {menuOpen &&
          typeof document !== 'undefined' &&
          createPortal(
            <>
              {/* Click catcher: the list closes on a tap elsewhere, without dimming. Both
                  layers take pointer events: inside a Radix dialog the body has
                  pointer-events: none. */}
              <div
                data-overlay
                className="pointer-events-auto fixed inset-0 z-[199]"
                onClick={() => setMenuOpen(false)}
              />
              <div
                className={cn(
                  'material-island pointer-events-auto fixed inset-x-3 bottom-[calc(var(--bottom-nav-offset)+var(--kb-inset,0px))] z-[200]',
                  'flex max-h-[min(60dvh,24rem)] flex-col overflow-y-auto overscroll-contain',
                  'rounded-3xl border border-border/60 p-1.5 shadow-lg',
                  'origin-bottom duration-200 animate-in fade-in zoom-in-95 slide-in-from-bottom-1 motion-reduce:animate-none',
                )}
              >
                {items.map((item) => {
                  const isActive = item.value === value
                  const Icon = item.icon
                  return (
                    <button
                      key={item.value}
                      type="button"
                      aria-pressed={isActive}
                      onClick={() => {
                        setMenuOpen(false)
                        onChange(item.value)
                      }}
                      onContextMenu={
                        onItemContextMenu
                          ? (e) => {
                              setMenuOpen(false)
                              onItemContextMenu(item.value, e)
                            }
                          : undefined
                      }
                      className={cn(
                        'flex min-h-11 w-full cursor-pointer items-center gap-3 rounded-2xl px-3 text-left text-sm font-medium transition-colors hover:bg-foreground/[0.06] active:bg-foreground/[0.09]',
                        isActive && 'bg-primary/10 text-primary',
                      )}
                    >
                      {Icon && <Icon className="size-5 shrink-0 opacity-80" aria-hidden />}
                      <span className="min-w-0 flex-1 truncate">{item.label}</span>
                      {!!item.count && (
                        <span className={countPill(isActive, item.countTone)}>
                          {item.count > 99 ? '99+' : item.count}
                        </span>
                      )}
                      {isActive && <Check className="size-4 shrink-0 text-primary" aria-hidden />}
                    </button>
                  )
                })}
              </div>
            </>,
            document.body,
          )}
      </div>
    )
  }

  return (
    <div
      ref={row.ref}
      role="group"
      aria-label={ariaLabel}
      // The row may not fit a narrow screen: it scrolls without a visible bar, with an edge
      // fade and mouse dragging (see useScrollRow).
      className={cn(
        'flex min-w-0 max-w-full items-center gap-1 overflow-x-auto rounded-2xl border border-border bg-muted/50 lg:rounded-xl',
        compact ? 'p-0.5' : 'p-1',
        stretch && 'w-full',
        '[scrollbar-width:none] [&::-webkit-scrollbar]:hidden',
        row.overflowing && 'cursor-grab',
        row.dragging && 'cursor-grabbing select-none',
        className,
      )}
      style={{ maskImage: row.fadeMask, WebkitMaskImage: row.fadeMask }}
    >
      {items.map((item) => {
        const isActive = item.value === value
        const Icon = item.icon
        return (
          <button
            key={item.value}
            ref={isActive ? activeRef : undefined}
            type="button"
            // aria-pressed, not role="tab": a filter switch with no tabpanel; partial tab
            // semantics are worse than an honest button.
            aria-pressed={isActive}
            onClick={() => onChange(item.value)}
            onContextMenu={onItemContextMenu ? (e) => onItemContextMenu(item.value, e) : undefined}
            className={cn(
              // 44 px for a finger (§13), a compact 32 px for a pointer; `compact` takes both
              // one step down, to 40 and 28 px.
              'flex shrink-0 cursor-pointer items-center gap-2 rounded-xl text-sm font-medium whitespace-nowrap transition-colors outline-none focus-visible:ring-4 focus-visible:ring-ring/20 lg:rounded-lg',
              compact ? 'min-h-10 px-3 lg:min-h-7 lg:px-2.5' : 'min-h-11 px-3.5 lg:min-h-8 lg:px-3',
              stretch && 'flex-1 justify-center',
              isActive
                ? 'bg-background text-foreground shadow-sm'
                : 'text-muted-foreground hover:text-foreground',
            )}
          >
            {Icon && <Icon className="size-4 shrink-0" aria-hidden />}
            {item.label}
            {!!item.count && (
              <span className={countPill(isActive, item.countTone)}>
                {item.count > 99 ? '99+' : item.count}
              </span>
            )}
          </button>
        )
      })}
    </div>
  )
}
