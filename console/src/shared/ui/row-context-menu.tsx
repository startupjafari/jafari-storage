import { useEffect, useLayoutEffect, useRef, useState } from 'react'
import { Check, ChevronLeft, ChevronRight, type LucideIcon } from 'lucide-react'
import { useBodyScrollLock } from '../lib/use-body-scroll-lock'
import { useDismissAnimation } from '../lib/use-dismiss-animation'
import { cn } from '../lib/utils'
import { AnchoredMenuLayer, MENU_EXIT_MS, type MenuAnchor } from './anchored-menu'
import { MenuSeparator, splitDanger } from './menu-separator'

export interface RowContextMenuItem {
  key: string
  label: string
  icon: LucideIcon
  onClick?: () => void
  danger?: boolean
  /** The item expands a nested list inside the menu (chat folders) instead of acting itself. */
  items?: RowContextMenuItem[]
  /** Checkmark on the right: the item shows a state, not just an action. */
  checked?: boolean
  /** Keep the menu open after a press: a toggle that is pressed several times in a row. */
  keepOpen?: boolean
}

/**
 * Actions for a list row: right click (desktop) and long press (touch).
 *
 * Previously, both chats and notifications hid them behind a "three dots" button that popped up
 * on hover over the row's right edge: it overlapped the time and the unread counter, and it
 * never appeared on touch screens at all. Right click is the same contract as the message menu
 * (`entities/chat/message-context-menu`): a menu at the pointer on desktop, a menu at the row
 * itself on a phone.
 *
 * On a phone the row is lifted as a snapshot above a blurred backdrop and the actions grow right
 * below it (`AnchoredMenuLayer`), as in Telegram. The bottom sheet that used to be here detached
 * the actions from the row: in a long list, by the time the sheet opened it was no longer
 * visible which chat was being deleted.
 *
 * The caller must highlight the row the menu belongs to for the menu's whole lifetime, for the
 * same reason. The highlight lives outside, not here: the menu doesn't know what the row looks
 * like or what background it already has (active, unread).
 *
 * On desktop the nested list (`items`) is a second menu to the side, opened on hover, as in
 * Telegram Desktop: the chat folders are visible at once without losing sight of the other
 * actions, and a chat can be put into several folders without going back. On a phone there is
 * nothing to hover with and nowhere to fly sideways, so the list expands in place on the same
 * canvas, with a back header.
 */

/** Menu width (w-56): the second menu sits flush against the first by it. */
const MENU_WIDTH = 224
export function RowContextMenu({
  x,
  y,
  anchor,
  items,
  ariaLabel,
  onClose,
}: {
  x: number
  y: number
  /** The row under the finger: only present for a long press (touch). */
  anchor?: MenuAnchor | null
  items: RowContextMenuItem[]
  ariaLabel: string
  onClose: () => void
}) {
  const rootRef = useRef<HTMLDivElement>(null)
  const ref = useRef<HTMLDivElement>(null)
  const [pos, setPos] = useState({ left: x, top: y })
  // The open nested list. Stored by key, not by item reference: the items array is recreated
  // on every parent render, and by key the checkmarks inside update right after an action,
  // without closing the menu.
  const [openKey, setOpenKey] = useState<string | null>(null)
  // Desktop: the second menu to the side: whose list it is and at which row it stands.
  const [fly, setFly] = useState<{ key: string; left: number; top: number } | null>(null)
  const flyRef = useRef<HTMLDivElement>(null)
  // The menu doesn't vanish in one frame: first the exit, then the parent unmounts it.
  const { closing, dismiss } = useDismissAnimation(onClose, MENU_EXIT_MS)

  // The menu doesn't overflow the viewport: for the bottom rows of a long list the press point
  // is close to the bottom edge, and without a shift half the items would be off screen.
  useLayoutEffect(() => {
    const el = ref.current
    if (!el) return
    const { width, height } = el.getBoundingClientRect()
    if (!width || !height) return
    setPos({
      left: Math.max(8, Math.min(x, window.innerWidth - width - 8)),
      top: Math.max(8, Math.min(y, window.innerHeight - height - 8)),
    })
    // `openKey` is in the dependencies: the nested list is taller or shorter than the root, and
    // without recalculation the expanded folders would slide past the bottom edge of the screen.
  }, [x, y, openKey])

  // Items of the menu that currently has focus (or the first visible one): desktop and phone
  // have their own markup, and the copy hidden via display:none is skipped.
  const menuItems = (): HTMLElement[] => {
    const active = document.activeElement
    const scope =
      (active instanceof HTMLElement && rootRef.current?.contains(active)
        ? active.closest('[role="menu"]')
        : null) ?? rootRef.current
    return Array.from(scope?.querySelectorAll<HTMLElement>('[role^="menuitem"]') ?? []).filter(
      (el) => el.getClientRects().length > 0,
    )
  }

  // A menu opened from the keyboard (menu key, Shift+F10) must receive focus: otherwise it
  // would stay on the row under the overlay and the items would be unreachable. When it closes,
  // focus returns to where the menu was opened from.
  useEffect(() => {
    const opener = document.activeElement instanceof HTMLElement ? document.activeElement : null
    menuItems()[0]?.focus({ preventScroll: true })
    return () => opener?.focus({ preventScroll: true })
    // Only on open: after that the arrow keys control focus.
  }, [])

  useEffect(() => {
    const onKey = (e: KeyboardEvent): void => {
      if (e.key === 'Escape') {
        e.preventDefault()
        dismiss()
        return
      }
      if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(e.key)) return
      const all = menuItems()
      if (all.length === 0) return
      e.preventDefault()
      const at = all.indexOf(document.activeElement as HTMLElement)
      const next =
        e.key === 'Home'
          ? 0
          : e.key === 'End'
            ? all.length - 1
            : e.key === 'ArrowDown'
              ? (at + 1) % all.length
              : (at - 1 + all.length) % all.length
      all[next]?.focus({ preventScroll: true })
    }
    document.addEventListener('keydown', onKey)
    return () => document.removeEventListener('keydown', onKey)
  }, [dismiss])

  // The second argument disables selection across the whole page: the overlay is dragged,
  // and without it the browser selects the text lying UNDER it (see the hook).
  useBodyScrollLock(true, true)

  // The second menu doesn't overflow the bottom of the screen: for the bottom items a long list
  // of folders would otherwise go past the edge. Shift up by exactly what didn't fit.
  useLayoutEffect(() => {
    const el = flyRef.current
    if (!el || !fly) return
    const { height } = el.getBoundingClientRect()
    const top = Math.max(8, Math.min(fly.top, window.innerHeight - height - 8))
    if (top !== fly.top) setFly({ ...fly, top })
  }, [fly])

  /** Open the second menu at `row`: to the right of the menu, or to the left if it won't fit. */
  const openFly = (it: RowContextMenuItem, row: HTMLElement): void => {
    const menu = ref.current?.getBoundingClientRect()
    const r = row.getBoundingClientRect()
    if (!menu) return
    const right = menu.right - 4
    const left = right + MENU_WIDTH > window.innerWidth - 8 ? menu.left - MENU_WIDTH + 4 : right
    // -4: the second menu's first item lines up with the row, not an inset lower.
    setFly({ key: it.key, left, top: r.top - 4 })
  }

  const run = (it: RowContextMenuItem) => () => {
    if (it.items) {
      setOpenKey(it.key)
      return
    }
    it.onClick?.()
    if (!it.keepOpen) dismiss()
  }

  // Expanding in place is only for the phone canvas. On desktop the menu root doesn't change,
  // the nested list lives in the second menu (`fly`).
  const open = openKey ? items.find((it) => it.key === openKey) : undefined
  const flyItems = fly ? items.find((it) => it.key === fly.key)?.items : undefined

  const list = (variant: 'menu' | 'card' | 'fly'): React.ReactNode => {
    const drill = variant === 'card' ? open : undefined
    const shown = variant === 'fly' ? (flyItems ?? []) : (drill?.items ?? items)
    const card = variant === 'card'
    const row = (it: RowContextMenuItem): React.ReactNode => {
      const Icon = it.icon
      const parentOnDesktop = variant === 'menu' && !!it.items
      return (
        <button
          key={it.key}
          type="button"
          role={it.checked === undefined ? 'menuitem' : 'menuitemcheckbox'}
          aria-checked={it.checked}
          aria-haspopup={it.items ? 'menu' : undefined}
          aria-expanded={parentOnDesktop ? fly?.key === it.key : undefined}
          onClick={parentOnDesktop ? (e) => openFly(it, e.currentTarget as HTMLElement) : run(it)}
          // Desktop: hovering an item with a nested list opens the second menu, hovering any
          // other root item closes it, as in system menus.
          onMouseEnter={
            variant === 'menu'
              ? (e) => {
                  if (it.items) openFly(it, e.currentTarget)
                  else setFly(null)
                }
              : undefined
          }
          className={cn(
            'flex w-full cursor-pointer items-center text-left outline-none transition-colors hover:bg-muted focus-visible:bg-muted active:bg-muted',
            card ? 'gap-3 px-4 py-2.5 text-[15px]' : 'gap-2 px-3 py-2 text-sm',
            it.danger ? 'text-destructive' : 'text-foreground',
            parentOnDesktop && fly?.key === it.key && 'bg-muted',
          )}
        >
          <Icon className={cn('shrink-0 opacity-80', card ? 'size-5' : 'size-4')} aria-hidden />
          <span className="truncate">{it.label}</span>
          {it.items && <ChevronRight className="ml-auto size-4 shrink-0 opacity-60" aria-hidden />}
          {it.checked && <Check className="ml-auto size-4 shrink-0 text-primary" aria-hidden />}
        </button>
      )
    }
    // Dangerous items always go last and behind a line (see MenuSeparator).
    const { safe, danger } = splitDanger(shown)
    return (
      <>
        {drill && (
          <button
            type="button"
            onClick={() => setOpenKey(null)}
            className="flex w-full cursor-pointer items-center gap-3 border-b border-border px-4 py-2.5 text-left text-[15px] font-medium text-foreground transition-colors hover:bg-muted active:bg-muted"
          >
            <ChevronLeft className="size-5 shrink-0 opacity-80" aria-hidden />
            <span className="truncate">{drill.label}</span>
          </button>
        )}
        {safe.map(row)}
        {safe.length > 0 && danger.length > 0 && <MenuSeparator />}
        {danger.map(row)}
      </>
    )
  }

  return (
    <div
      ref={rootRef}
      // Marker for the global Esc (shared/lib/use-escape-back).
      data-overlay
      className={cn(
        'fixed inset-0 z-50 bg-overlay/40 backdrop-blur-sm duration-150 md:bg-transparent md:backdrop-blur-none',
        // During exit the layer no longer catches presses: a second tap repeats nothing.
        closing ? 'pointer-events-none animate-out fade-out' : 'animate-in fade-in',
      )}
      onClick={dismiss}
      onContextMenu={(e) => {
        // A second right click closes the menu instead of opening the system one over it.
        e.preventDefault()
        dismiss()
      }}
    >
      {/* Desktop: the menu at the press point. */}
      {/* role="menu" is on the menus themselves, not on the overlay: on the overlay the second
          menu (folders) ended up nested inside the first. */}
      <div
        ref={ref}
        role="menu"
        aria-label={ariaLabel}
        style={{ left: pos.left, top: pos.top }}
        onClick={(e) => e.stopPropagation()}
        className={cn(
          'absolute hidden max-h-[70vh] w-56 overflow-y-auto rounded-2xl border border-border bg-popover py-1 shadow-lg duration-150 md:block',
          closing ? 'animate-out fade-out zoom-out-95' : 'animate-in fade-in zoom-in-95',
        )}
      >
        {list('menu')}
      </div>

      {/* Desktop: the second menu is a nested list beside its item. Outside the first menu, not
          inside it: that one has `overflow-y-auto`, and a sliding-out panel would be clipped. */}
      {fly && flyItems && (
        <div
          ref={flyRef}
          role="menu"
          aria-label={items.find((it) => it.key === fly.key)?.label}
          style={{ left: fly.left, top: fly.top }}
          onClick={(e) => e.stopPropagation()}
          className={cn(
            'absolute hidden max-h-[70vh] w-56 overflow-y-auto rounded-2xl border border-border bg-popover py-1 shadow-lg duration-150 md:block',
            closing ? 'animate-out fade-out zoom-out-95' : 'animate-in fade-in zoom-in-95',
          )}
        >
          {list('fly')}
        </div>
      )}

      {/* Phone: the row is lifted as a snapshot, the actions grow below it. */}
      <AnchoredMenuLayer
        anchor={anchor}
        fallbackY={y}
        align="start"
        closing={closing}
        onBackdropTap={dismiss}
        snapshotClassName="rounded-2xl shadow-xl"
        card={
          <div role="menu" aria-label={ariaLabel} className="py-1">
            {list('card')}
          </div>
        }
      />
    </div>
  )
}
