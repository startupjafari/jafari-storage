import { useEffect, useState } from 'react'
import { Link, useRouterState } from '@tanstack/react-router'
import { ChevronDown } from 'lucide-react'
import { BRAND_NAME, BrandIcon } from 'shared/config/brand'
import { useI18n } from 'shared/i18n'
import { cn } from 'shared/lib/utils'
import { isNavHrefActive, isNavItemActive, toSections, type NavItem } from '../model/nav'
import { AccountPlate } from './account-plate'

// StudentHub's desktop sidebar (widgets/app-shell/ui/app-sidebar.tsx): `w-72` on the
// sidebar surface from `lg`, the product mark in a `h-16` header, sections with a heading,
// rows `rounded-xl px-3 py-2.5` with a `size-5` icon, the active row `bg-primary/10
// text-primary`, sections with pages that unfold under their row, and the account plate
// right under the dividing line at the bottom (it leads to the account page; sign-out
// is the button next to it).

/**
 * A section with pages of its own: its row unfolds the list of pages. While one of them is
 * open the section is unfolded by itself — people see where they are and what is next to
 * it — and can still be folded: it is their sidebar, not an imposed state.
 */
function NavSection({ item, pathname }: { item: NavItem; pathname: string }) {
  const { t } = useI18n()
  const active = isNavItemActive(item, pathname)
  const [open, setOpen] = useState(active)
  // Arrived in the section from elsewhere (a link on a page) — unfold it.
  useEffect(() => {
    if (active) setOpen(true)
  }, [active])
  const Icon = item.icon
  const listId = `nav-section-${item.href.replace(/\W/g, '')}`

  return (
    <div className="flex flex-col gap-1">
      <button
        type="button"
        aria-expanded={open}
        aria-controls={listId}
        onClick={() => setOpen((o) => !o)}
        className={cn(
          'flex w-full cursor-pointer items-center gap-3 rounded-xl px-3 py-2.5 text-sm font-medium transition-colors outline-none hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring/40',
          active ? 'text-foreground' : 'text-muted-foreground hover:text-foreground',
        )}
      >
        <Icon className="size-5 shrink-0" aria-hidden />
        <span className="min-w-0 flex-1 truncate text-left">{t(item.key)}</span>
        <ChevronDown
          className={cn('size-4 shrink-0 transition-transform duration-200', open && 'rotate-180')}
          aria-hidden
        />
      </button>
      {/* The line on the left sits under the centre of the section's icon: the pages read
          as its branch. */}
      {open && (
        <ul id={listId} className="ml-5 flex flex-col gap-0.5 border-l border-border pl-3">
          {item.children?.map((child) => {
            const childActive = isNavHrefActive(child.href, pathname, child.exact)
            return (
              <li key={child.href}>
                <Link
                  to={child.href}
                  aria-current={childActive ? 'page' : undefined}
                  className={cn(
                    'flex items-center gap-2 rounded-lg px-3 py-2 text-sm font-medium transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring/40',
                    childActive
                      ? 'bg-primary/10 text-primary'
                      : 'text-muted-foreground hover:bg-muted hover:text-foreground',
                  )}
                >
                  <span className="min-w-0 flex-1 truncate">{t(child.key)}</span>
                </Link>
              </li>
            )
          })}
        </ul>
      )}
    </div>
  )
}

export function AppSidebar({ nav }: { nav: NavItem[] }) {
  const { t } = useI18n()
  const pathname = useRouterState({ select: (s) => s.location.pathname })

  return (
    <aside className="hidden w-72 shrink-0 flex-col border-r border-border bg-sidebar lg:flex">
      <div className="flex h-16 items-center gap-2 px-6">
        <Link
          to="/"
          className="-ml-1.5 flex shrink-0 items-center gap-2 rounded-lg px-1.5 py-1 whitespace-nowrap outline-none transition-colors hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring/30"
        >
          <BrandIcon className="size-6 shrink-0 text-primary" aria-hidden />
          <span className="flex flex-col leading-none">
            <span className="text-lg font-bold">{BRAND_NAME}</span>
            <span className="mt-0.5 text-[0.6875rem] font-semibold tracking-wide text-primary uppercase">
              {t('app.adminConsole')}
            </span>
          </span>
        </Link>
      </div>
      <nav
        aria-label={t('nav.main')}
        className="flex flex-1 flex-col gap-1 overflow-y-auto px-3 py-2"
      >
        {toSections(nav).map((section) => (
          <div key={section.group ?? 'top'} className="flex flex-col gap-1">
            {section.group && (
              <p className="px-3 pt-3 pb-0.5 text-xs font-semibold tracking-wide text-muted-foreground/70 uppercase">
                {t(section.group)}
              </p>
            )}
            {section.items.map((item) => {
              if (item.children) {
                return <NavSection key={item.key} item={item} pathname={pathname} />
              }
              const Icon = item.icon
              const active = isNavItemActive(item, pathname)
              return (
                <Link
                  key={item.key}
                  to={item.href}
                  aria-current={active ? 'page' : undefined}
                  className={cn(
                    'flex items-center gap-3 rounded-xl px-3 py-2.5 text-sm font-medium transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring/40',
                    active
                      ? 'bg-primary/10 text-primary'
                      : 'text-muted-foreground hover:bg-muted hover:text-foreground',
                  )}
                >
                  <Icon className="size-5 shrink-0" aria-hidden />
                  <span className="min-w-0 flex-1 truncate">{t(item.key)}</span>
                </Link>
              )
            })}
          </div>
        ))}
      </nav>

      {/* The account plate — right under the dividing line, no outer spacing. */}
      <div className="border-t border-border">
        <AccountPlate />
      </div>
    </aside>
  )
}
