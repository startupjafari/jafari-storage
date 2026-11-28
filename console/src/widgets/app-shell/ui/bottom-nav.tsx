import { useCallback, useEffect, useState } from 'react'
import { Link, useRouterState } from '@tanstack/react-router'
import { LogOut, MoreHorizontal, Settings, X } from 'lucide-react'
import { endSession, identityName, initialsOf, useWhoami } from 'entities/session'
import { useI18n } from 'shared/i18n'
import { cn } from 'shared/lib/utils'
import { Avatar, AvatarFallback } from 'shared/ui'
import { isNavHrefActive, isNavItemActive, type NavItem } from '../model/nav'
import { KIND_LABEL } from './account-menu'

// StudentHub's phone navigation (widgets/app-shell/ui/app-shell.tsx, `BottomNav`): floating
// islands instead of a full-width bar — a capsule with the first four sections and a round
// "More" button. "More" does not open a full-width sheet: a second island of the same
// material grows right above the navigation from the button's corner (Telegram's
// reference), with rows "icon + label" for the remaining sections, the account and — last,
// behind its own line — sign out. The button turns into a cross meanwhile: one target opens
// and closes the menu. Below `lg` only; from `lg` the sidebar takes over.

export function BottomNav({ nav }: { nav: NavItem[] }) {
  const { t } = useI18n()
  const pathname = useRouterState({ select: (s) => s.location.pathname })
  const me = useWhoami()
  const [moreOpen, setMoreOpen] = useState(false)
  // Closing animates like opening: the island fades and settles towards its button, and
  // only then unmounts — otherwise the menu would vanish with a jerk.
  const [closing, setClosing] = useState(false)

  const closeMore = useCallback(() => {
    setClosing(true)
    window.setTimeout(() => {
      setMoreOpen(false)
      setClosing(false)
    }, 200)
  }, [])

  // Any navigation closes the menu.
  useEffect(() => {
    setMoreOpen(false)
    setClosing(false)
  }, [pathname])

  // Escape closes what is open: the "More" button is in the tab order.
  useEffect(() => {
    if (!moreOpen) return
    function onKey(e: KeyboardEvent): void {
      if (e.key !== 'Escape') return
      // The press stays here: the global "Esc = back" would otherwise close the island and
      // leave the page with the same press.
      e.preventDefault()
      closeMore()
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [moreOpen, closeMore])

  const tabs = nav.slice(0, 4)
  const overflow = nav.slice(4) // sections that do not fit the capsule
  const accountActive = pathname === '/account'
  const name = me.data ? identityName(me.data, t('shell.adminToken')) : null

  // A menu row: icon + label, 44 px high — the finger hits it without aiming.
  const menuRow =
    'flex min-h-11 w-full cursor-pointer items-center gap-3 rounded-2xl px-3 py-2 text-left text-sm font-medium transition-colors outline-none hover:bg-foreground/[0.06] active:bg-foreground/[0.09] focus-visible:ring-2 focus-visible:ring-ring/40'
  const hairline = 'my-1 h-px bg-border/60'
  const islandPanel =
    'material-island pointer-events-auto flex max-h-[min(70dvh,28rem)] flex-col overflow-y-auto overscroll-contain rounded-3xl border border-border/60 p-1.5 shadow-lg motion-reduce:animate-none'

  return (
    <>
      {/* Catches taps outside the navigation: below it by z, so the islands stay clickable,
          and a tap on the content closes the menu. No dimming — the island is set apart by
          its material and shadow, like a popover, not like a modal sheet. */}
      {moreOpen && <div className="fixed inset-0 z-30 lg:hidden" onClick={closeMore} />}

      <nav className="pointer-events-none fixed inset-x-0 bottom-[var(--kb-inset,0px)] z-40 flex flex-col gap-2 px-3 pb-[max(0.5rem,calc(0.5rem+env(safe-area-inset-bottom)-var(--kb-inset,0px)))] lg:hidden">
        {moreOpen && (
          <div
            id="bottom-nav-more"
            className={cn(
              islandPanel,
              'ml-auto w-[min(17rem,100%)]',
              // The island grows out of the "More" button — from its corner, not from the
              // middle of the screen: it is visible what opened it.
              'origin-bottom-right',
              closing
                ? 'duration-200 animate-out fade-out zoom-out-95 slide-out-to-bottom-1 fill-mode-forwards'
                : 'duration-200 animate-in fade-in zoom-in-95 slide-in-from-bottom-1',
            )}
          >
            {overflow.map((item) => {
              const Icon = item.icon
              const active = isNavItemActive(item, pathname)
              // A section with pages: its label and its pages under it. Folding them here
              // is pointless — the menu is open to choose, an extra tap is in the way.
              if (item.children) {
                return (
                  <div key={item.key} role="group" aria-label={t(item.key)}>
                    <div
                      className={cn(
                        menuRow,
                        'cursor-default hover:bg-transparent active:bg-transparent',
                        active && 'text-primary',
                      )}
                    >
                      <Icon className="size-5 shrink-0 opacity-80" aria-hidden />
                      <span className="min-w-0 truncate">{t(item.key)}</span>
                    </div>
                    {item.children.map((child) => {
                      const childActive = isNavHrefActive(child.href, pathname, child.exact)
                      return (
                        <Link
                          key={child.href}
                          to={child.href}
                          onClick={() => setMoreOpen(false)}
                          aria-current={childActive ? 'page' : undefined}
                          className={cn(
                            menuRow,
                            'pl-11',
                            childActive && 'bg-primary/10 text-primary',
                          )}
                        >
                          <span className="min-w-0 truncate">{t(child.key)}</span>
                        </Link>
                      )
                    })}
                  </div>
                )
              }
              return (
                <Link
                  key={item.key}
                  to={item.href}
                  onClick={() => setMoreOpen(false)}
                  aria-current={active ? 'page' : undefined}
                  className={cn(menuRow, active && 'bg-primary/10 text-primary')}
                >
                  <Icon className="size-5 shrink-0 opacity-80" aria-hidden />
                  <span className="min-w-0 truncate">{t(item.key)}</span>
                </Link>
              )
            })}

            {overflow.length > 0 && <div className={hairline} aria-hidden />}

            {/* The account is not a section: its own group, before sign out. */}
            {me.data && name && (
              <div className="flex items-center gap-3 px-3 py-2">
                <Avatar className="size-9">
                  <AvatarFallback>{initialsOf(name)}</AvatarFallback>
                </Avatar>
                <div className="min-w-0 flex-1">
                  <p className="truncate text-sm font-medium">{name}</p>
                  <p className="truncate text-xs text-muted-foreground">
                    {t(KIND_LABEL[me.data.kind])}
                  </p>
                </div>
              </div>
            )}
            <Link
              to="/account"
              onClick={() => setMoreOpen(false)}
              aria-current={accountActive ? 'page' : undefined}
              className={cn(menuRow, accountActive && 'bg-primary/10 text-primary')}
            >
              <Settings className="size-5 shrink-0 opacity-80" aria-hidden />
              {t('shell.accountSettings')}
            </Link>
            {/* Sign out is dangerous: last, behind its own line (the rule of every menu). */}
            <div className={hairline} aria-hidden />
            <button type="button" onClick={endSession} className={cn(menuRow, 'text-destructive')}>
              <LogOut className="size-5 shrink-0 opacity-80" aria-hidden />
              {t('shell.signOut')}
            </button>
          </div>
        )}

        <div className="flex items-end gap-2">
          <div className="material-island pointer-events-auto flex min-w-0 flex-1 items-stretch gap-0.5 rounded-full border border-border/60 p-1 shadow-lg">
            {tabs.map((item) => {
              const active = isNavItemActive(item, pathname)
              const Icon = item.icon
              return (
                <Link
                  key={item.key}
                  to={item.children?.[0]?.href ?? item.href}
                  aria-current={active ? 'page' : undefined}
                  className={cn(
                    'flex min-h-12 min-w-0 flex-1 flex-col items-center justify-center gap-0.5 rounded-full px-1 py-1 text-[0.625rem] font-medium transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring/40',
                    // The active section is a filled pill inside the capsule: on the
                    // translucent material one text colour is not enough to read "I am here".
                    active ? 'bg-foreground/[0.08] text-primary' : 'text-muted-foreground',
                  )}
                >
                  <Icon className="size-5 shrink-0" aria-hidden />
                  {/* A 10 px label on the pill: blue does not reach 4.5:1 there, so the icon
                      carries the section colour and the active label is the main text. */}
                  <span
                    className={cn(
                      'w-full truncate text-center leading-tight',
                      active && 'text-foreground',
                    )}
                  >
                    {t(item.key)}
                  </span>
                </Link>
              )
            })}
          </div>
          {/* "More" — its own round island: it opens a menu instead of going to a section,
              and inside the capsule it would read as a fifth tab. */}
          <button
            type="button"
            onClick={() => (moreOpen ? closeMore() : setMoreOpen(true))}
            aria-expanded={moreOpen}
            aria-controls={moreOpen ? 'bottom-nav-more' : undefined}
            aria-label={moreOpen ? t('ui.close') : t('nav.more')}
            className={cn(
              'material-island pointer-events-auto flex size-14 shrink-0 cursor-pointer items-center justify-center rounded-full border border-border/60 shadow-lg transition-[color,transform] outline-none active:scale-95 focus-visible:ring-2 focus-visible:ring-ring/40',
              moreOpen ? 'text-primary' : 'text-muted-foreground',
            )}
          >
            <span className="relative flex size-6 items-center justify-center">
              {/* Dots and cross lie on top of each other and cross-fade: the button reads as
                  one element in two states. */}
              <MoreHorizontal
                className={cn(
                  'absolute size-6 transition-[opacity,transform] duration-150 motion-reduce:transition-none',
                  moreOpen ? 'scale-75 opacity-0' : 'scale-100 opacity-100',
                )}
                aria-hidden
              />
              <X
                className={cn(
                  'absolute size-6 transition-[opacity,transform] duration-150 motion-reduce:transition-none',
                  moreOpen ? 'scale-100 opacity-100' : 'scale-75 opacity-0',
                )}
                aria-hidden
              />
            </span>
          </button>
        </div>
      </nav>
    </>
  )
}
