import { Link, useRouterState } from '@tanstack/react-router'
import { ChevronsUpDown, Languages, LogOut, Palette, Settings, UserRound } from 'lucide-react'
import { endSession, identityName, initialsOf, useWhoami } from 'entities/session'
import type { IdentityKind } from 'shared/api/types'
import { LOCALE_FLAG, MENU_LOCALES, THEME_OPTIONS } from 'shared/config/preferences'
import { LOCALE_INFO, useI18n, type Key, type Locale } from 'shared/i18n'
import { useTheme, type ThemeChoice } from 'shared/lib/theme'
import { cn } from 'shared/lib/utils'
import {
  Avatar,
  AvatarFallback,
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger,
  DropdownMenuTrigger,
  Flag,
  Skeleton,
} from 'shared/ui'

export const KIND_LABEL: Record<IdentityKind, Key> = {
  'admin-token': 'shell.kindAdminToken',
  oidc: 'shell.kindOidc',
  password: 'shell.kindPassword',
}

/**
 * The account at the bottom of the sidebar (StudentHub's profile plate: avatar `size-9`
 * with initials, name and a second line, `px-4 py-3` right under the dividing line). The
 * plate opens the account menu: account settings, language, theme and — last, behind its
 * own line, as every menu's dangerous item — sign out.
 */
export function AccountMenu() {
  const { t, locale, setLocale } = useI18n()
  const { choice, setChoice } = useTheme()
  const me = useWhoami()
  const pathname = useRouterState({ select: (s) => s.location.pathname })
  const active = pathname === '/account'

  if (!me.data) {
    // Until the identity is known: a user icon and two placeholder lines, not "·" and "—",
    // which would read as a failure (StudentHub's plate does the same).
    return (
      <div className="flex items-center gap-3 px-4 py-3" aria-busy aria-label={t('ui.loading')}>
        <span className="flex size-9 shrink-0 items-center justify-center rounded-full bg-muted text-muted-foreground">
          <UserRound className="size-5" aria-hidden />
        </span>
        <div className="min-w-0 flex-1 space-y-1.5">
          <Skeleton className="h-3.5 w-28" />
          <Skeleton className="h-3 w-16" />
        </div>
      </div>
    )
  }

  const who = me.data
  const name = identityName(who, t('shell.adminToken'))
  const second =
    who.kind === 'password' && who.id && who.id !== name ? `@${who.id}` : t(KIND_LABEL[who.kind])

  return (
    <DropdownMenu>
      <DropdownMenuTrigger
        aria-label={t('shell.accountMenu', { name })}
        className={cn(
          'flex w-full cursor-pointer items-center gap-3 px-4 py-3 text-left outline-none transition-colors focus-visible:ring-2 focus-visible:ring-ring/40 focus-visible:ring-inset data-[state=open]:bg-muted',
          active ? 'bg-primary/10' : 'hover:bg-muted',
        )}
      >
        <Avatar className="size-9">
          <AvatarFallback>{initialsOf(name)}</AvatarFallback>
        </Avatar>
        <div className="min-w-0 flex-1">
          <p className="truncate text-sm font-medium">{name}</p>
          <p className="truncate text-xs text-muted-foreground">{second}</p>
        </div>
        <ChevronsUpDown className="size-4 shrink-0 text-muted-foreground" aria-hidden />
      </DropdownMenuTrigger>
      <DropdownMenuContent
        side="top"
        align="start"
        alignOffset={8}
        className="w-[calc(var(--radix-dropdown-menu-trigger-width)-1rem)] min-w-56"
      >
        <DropdownMenuLabel className="flex flex-col gap-0.5">
          <span className="truncate text-sm font-medium text-foreground">{name}</span>
          <span className="truncate">{t(KIND_LABEL[who.kind])}</span>
        </DropdownMenuLabel>
        <DropdownMenuSeparator />
        <DropdownMenuItem asChild>
          <Link to="/account">
            <Settings aria-hidden />
            {t('shell.accountSettings')}
          </Link>
        </DropdownMenuItem>
        <DropdownMenuSub>
          <DropdownMenuSubTrigger>
            <Languages className="size-4 opacity-70" aria-hidden />
            {t('language.label')}
            <span className="ml-auto text-xs text-muted-foreground">
              {LOCALE_INFO[locale].short}
            </span>
          </DropdownMenuSubTrigger>
          <DropdownMenuSubContent>
            <DropdownMenuRadioGroup value={locale} onValueChange={(v) => setLocale(v as Locale)}>
              {MENU_LOCALES.map((l) => (
                <DropdownMenuRadioItem key={l} value={l} lang={l}>
                  <Flag code={LOCALE_FLAG[l]} />
                  {LOCALE_INFO[l].name}
                </DropdownMenuRadioItem>
              ))}
            </DropdownMenuRadioGroup>
          </DropdownMenuSubContent>
        </DropdownMenuSub>
        <DropdownMenuSub>
          <DropdownMenuSubTrigger>
            <Palette className="size-4 opacity-70" aria-hidden />
            {t('theme.label')}
          </DropdownMenuSubTrigger>
          <DropdownMenuSubContent>
            <DropdownMenuRadioGroup
              value={choice}
              onValueChange={(v) => setChoice(v as ThemeChoice)}
            >
              {THEME_OPTIONS.map(({ value, label, icon: Icon }) => (
                <DropdownMenuRadioItem key={value} value={value}>
                  <Icon className="size-4 opacity-70" aria-hidden />
                  {t(label)}
                </DropdownMenuRadioItem>
              ))}
            </DropdownMenuRadioGroup>
          </DropdownMenuSubContent>
        </DropdownMenuSub>
        <DropdownMenuSeparator />
        <DropdownMenuItem variant="destructive" onSelect={endSession}>
          <LogOut aria-hidden />
          {t('shell.signOut')}
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}
