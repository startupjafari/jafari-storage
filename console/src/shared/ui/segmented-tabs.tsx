import { useEffect, useRef, useState, type ReactNode } from 'react'
import { createPortal } from 'react-dom'
import { Check, ChevronDown } from 'lucide-react'
import type { LucideIcon } from 'lucide-react'
import { useMediaQuery } from 'shared/lib/use-media-query'
import { useScrollRow } from 'shared/lib/use-scroll-row'
import { cn } from 'shared/lib/utils'

// A section switcher for the header (PageHeader). Previously every screen
// built such tabs by hand: a `bg-muted/50` container + the active tab in solid
// `bg-primary` — a heavy blue block inside the header. Here is a single component in the same
// visual language as sidebar items: the active one highlighted `bg-primary/10 text-primary`,
// inactive ones muted, with no container outline.
//
// A row almost never fits on a phone on its own: it has two modes.
//  · It fits or almost fits — a scrolling track: dragged by finger (natively) and by mouse
//    (`useScrollRow`), fading at the edges as a "there's more" hint, the active tab slides into
//    view by itself after the value changes.
//  · A narrow screen and a row wider than the track — collapses into a single selector: a row with
//    the current section, on press the list of sections arrives as an island above the bottom
//    navigation (the same place as the "More" menu). Looking for a section by dragging a 44-pixel
//    strip is work that shouldn't exist.

/**
 * Below this, picking from a list is more honest than scrolling: the track fits two or three chips.
 */
const COLLAPSE_QUERY = '(max-width: 25rem)'

export interface SegmentedTabItem<T extends string> {
  value: T
  label: ReactNode
  /** Counter to the right of the label (e.g. the number of new complaints). 0 isn't shown. */
  count?: number
  /**
   * Counter tone. Without it — the neutral default (in the active tab — a shade of the accent).
   * `accent` — solid accent: "a reply is awaited here" (chat folders, as in Telegram);
   * `muted` — solid gray: there is unread, but all of it is in muted chats.
   */
  countTone?: 'accent' | 'muted'
  icon?: LucideIcon
}

export interface SegmentedTabsProps<T extends string> {
  items: readonly SegmentedTabItem<T>[]
  value: T
  onChange: (value: T) => void
  /** Accessible name of the switcher group. */
  'aria-label'?: string
  /**
   * Collapse the row into a selector on a narrow screen. Turn off where the row has only two
   * items anyway or where the list must be fully visible.
   */
  collapsible?: boolean
  /**
   * Dense row: one step lower on the scale in height (40 px for touch, 28 px for a cursor). For
   * rows that sit not in the page header but as a strip above a list — chat folders, notification
   * filters: there a tab sits next to list rows, and growing to 52 px eats the screen.
   */
  compact?: boolean
  /**
   * Right click (and the "context menu" key) on a tab. The row draws no menu itself — it
   * only reports which tab was pressed: the menu content depends on what kind of row it is,
   * and handling that inside a shared component would pull foreign domains into it.
   */
  onItemContextMenu?: (value: T, event: React.MouseEvent<HTMLElement>) => void
  /**
   * Tabs share the row width equally — a switcher inside a window (friends and requests), where
   * the row spans the full width: items of equal width, and the active backdrop doesn't jump with
   * the label length when switching.
   */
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
  // We remember "the row didn't fit": in the collapsed form there's nothing left to measure, and
  // the decision must be stable — otherwise the selector and the track would flicker into each
  // other.
  const [tooWide, setTooWide] = useState(false)
  useEffect(() => {
    if (row.overflowing) setTooWide(true)
  }, [row.overflowing])

  const collapsed = collapsible && narrow && tooWide
  const active = items.find((item) => item.value === value)

  // The active section doesn't stay cut off: after the value changes (including from the selector)
  // the track brings it into view.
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
              {/* Tap trap: the list closes by tapping outside, without dimming — it is
                  a popover, not a modal sheet. */}
              {/* data-overlay — a marker for the global Esc (shared/lib/use-escape-back):
                  while the list is open, Esc closes it instead of navigating back. */}
              {/* pointer-events-auto on both layers: inside a modal (Radix Dialog) the body
                  has pointer-events: none, the portal inherited it, and a press on a section
                  went through to the dialog backdrop — the window closed. */}
              <div
                data-overlay
                className="pointer-events-auto fixed inset-0 z-[199]"
                onClick={() => setMenuOpen(false)}
              />
              {/* An island above the bottom navigation — the same place and material as the
                  "More" menu. A layer like `DropdownMenu` (§5.3): the selector opens both from the page
                  header and from a modal. */}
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
      // The list may not fit a narrow screen — scrolling without a visible bar, but with
      // fading at the edges and dragging (see useScrollRow).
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
            // aria-pressed, not role="tab": this is a filter switcher, and there is no associated
            // tabpanel region with an id here — incomplete tab semantics are worse than an honest
            // button.
            aria-pressed={isActive}
            onClick={() => onChange(item.value)}
            onContextMenu={onItemContextMenu ? (e) => onItemContextMenu(item.value, e) : undefined}
            className={cn(
              // 44 px for touch (§13) and a compact 32 px where there's a cursor: one and the same
              // row of tabs serves as both a mobile screen header and a desktop filter.
              // `compact` lowers both steps one level on the scale — 40 and 28 px.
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
