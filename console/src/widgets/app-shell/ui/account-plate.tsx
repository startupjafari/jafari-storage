import { Link, useRouterState } from '@tanstack/react-router'
import { LogOut, UserRound } from 'lucide-react'
import { endSession, identityName, initialsOf, KIND_LABEL, useWhoami } from 'entities/session'
import { useI18n } from 'shared/i18n'
import { cn } from 'shared/lib/utils'
import { Avatar, AvatarFallback, Skeleton } from 'shared/ui'

/**
 * The account at the bottom of the sidebar — StudentHub's profile plate
 * (widgets/app-shell/ui/app-sidebar.tsx): right under the dividing line, `px-4 py-3`, the
 * avatar `size-9` with initials, the name and a second line lead to the account page, and
 * a `size-8` sign-out button sits on the right. No menu: language, theme and everything
 * else about the account live on the account page.
 */
export function AccountPlate() {
  const { t } = useI18n()
  const me = useWhoami()
  const pathname = useRouterState({ select: (s) => s.location.pathname })
  const active = pathname === '/account'

  return (
    <div
      className={cn(
        'flex items-center gap-3 px-4 py-3 transition-colors',
        active ? 'bg-primary/10' : 'hover:bg-muted',
      )}
    >
      {me.data ? (
        <AccountLink active={active} />
      ) : (
        // Until the identity is known: a user icon and two placeholder lines, not "·" and
        // "—", which would read as a failure (StudentHub's plate does the same).
        <div
          className="flex min-w-0 flex-1 items-center gap-3"
          aria-busy
          aria-label={t('ui.loading')}
        >
          <span className="flex size-9 shrink-0 items-center justify-center rounded-full bg-muted text-muted-foreground">
            <UserRound className="size-5" aria-hidden />
          </span>
          <div className="min-w-0 flex-1 space-y-1.5">
            <Skeleton className="h-3.5 w-28" />
            <Skeleton className="h-3 w-16" />
          </div>
        </div>
      )}
      <button
        type="button"
        onClick={endSession}
        aria-label={t('shell.signOut')}
        title={t('shell.signOut')}
        className="flex size-8 shrink-0 cursor-pointer items-center justify-center rounded-lg text-muted-foreground transition-colors outline-none hover:bg-muted hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring/40"
      >
        <LogOut className="size-4" aria-hidden />
      </button>
    </div>
  )
}

function AccountLink({ active }: { active: boolean }) {
  const { t } = useI18n()
  const me = useWhoami()
  const who = me.data
  if (!who) return null
  const name = identityName(who, t('shell.adminToken'))
  const second =
    who.kind === 'password' && who.id && who.id !== name ? `@${who.id}` : t(KIND_LABEL[who.kind])

  return (
    <Link
      to="/account"
      aria-current={active ? 'page' : undefined}
      aria-label={t('shell.openAccount', { name })}
      className="flex min-w-0 flex-1 items-center gap-3 rounded-lg outline-none focus-visible:ring-2 focus-visible:ring-ring/40"
    >
      <Avatar className="size-9">
        <AvatarFallback>{initialsOf(name)}</AvatarFallback>
      </Avatar>
      <div className="min-w-0 flex-1">
        <p className="truncate text-sm font-medium">{name}</p>
        <p className="truncate text-xs text-muted-foreground">{second}</p>
      </div>
    </Link>
  )
}
