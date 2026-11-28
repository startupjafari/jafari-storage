import type { ReactNode } from 'react'
import { useWhoami } from 'entities/session'
import { useI18n } from 'shared/i18n'
import { useEscapeBack } from 'shared/lib'
import { navFor } from '../model/nav'
import { AppSidebar } from './app-sidebar'
import { BottomNav } from './bottom-nav'

/**
 * StudentHub's AppShell: the whole viewport, the sidebar on the left from `lg`, the
 * floating bottom navigation below it, and `main` as the one scrolling area. `main` sets
 * the content padding (`p-4 md:p-6`, the safe area on top, room for the bottom navigation
 * below until `lg`) — pages set none, and `PageHeader` cancels it to run edge to edge. It is
 * a flex column, so a page with a full-height table can take the free height.
 */
export function AppShell({ children }: { children: ReactNode }) {
  const { t } = useI18n()
  const me = useWhoami()
  // Esc goes back on nested screens (StudentHub: shared/lib/use-escape-back).
  useEscapeBack()
  const nav = navFor(me.data?.permissions)

  return (
    <div className="fixed inset-0 flex h-[calc(100dvh-var(--kb-inset,0px))] w-full overflow-hidden bg-muted/30">
      <a
        href="#main"
        className="sr-only z-[400] rounded-xl bg-primary px-4 py-2 text-sm font-medium text-primary-foreground focus:not-sr-only focus:fixed focus:top-3 focus:left-3"
      >
        {t('nav.skip')}
      </a>
      <AppSidebar nav={nav} />
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        {/* `sh-scroll` keeps room for the scrollbar: moving from a short page to a long one
            no longer shifts the layout by its width. */}
        <main
          id="main"
          tabIndex={-1}
          className="sh-scroll sh-page-fill flex min-h-0 flex-1 flex-col overflow-y-auto overscroll-contain p-4 pt-[calc(1rem+env(safe-area-inset-top))] pb-28 outline-none md:p-6 md:pt-6 md:pb-28 lg:pb-6"
        >
          {children}
        </main>
      </div>
      <BottomNav nav={nav} />
    </div>
  )
}
