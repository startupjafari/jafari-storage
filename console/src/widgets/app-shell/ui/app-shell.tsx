import { useEffect, useState, type ReactNode } from 'react'
import { Link, useRouterState } from '@tanstack/react-router'
import { useQuery } from '@tanstack/react-query'
import {
  ArrowRightLeft,
  Boxes,
  Cloud,
  Database,
  KeyRound,
  LayoutDashboard,
  ListChecks,
  LogOut,
  Menu,
  Monitor,
  Moon,
  Network,
  ScrollText,
  Search,
  ShieldCheck,
  Sun,
  UserCog,
  UserRound,
  X,
  Zap,
  type LucideIcon,
} from 'lucide-react'
import { api, keys } from 'shared/api/endpoints'
import { signOut } from 'shared/api/auth'
import { useTheme, type ThemeChoice } from 'shared/lib/theme'
import { LOCALE_INFO, useI18n, type Key, type Locale } from 'shared/i18n'
import { Flag, type FlagCode } from 'shared/ui/legacy/flag'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from 'shared/ui/legacy/select'
import { cn } from 'shared/lib/utils'
import { formatDateTime } from 'shared/lib/format'
import { Button } from 'shared/ui/legacy/button'
import { Sheet, SheetClose, SheetContent } from 'shared/ui/legacy/sheet'

interface NavItem {
  to: string
  label: Key
  icon: LucideIcon
  exact?: boolean
}

const NAV: { group?: Key; items: NavItem[] }[] = [
  { items: [{ to: '/', label: 'nav.overview', icon: LayoutDashboard, exact: true }] },
  {
    group: 'nav.groupData',
    items: [
      { to: '/buckets', label: 'nav.buckets', icon: Boxes },
      { to: '/search', label: 'nav.search', icon: Search },
      { to: '/intents', label: 'nav.intents', icon: ListChecks },
    ],
  },
  {
    group: 'nav.groupAccess',
    items: [
      { to: '/access-keys', label: 'nav.accessKeys', icon: KeyRound },
      { to: '/roles', label: 'nav.roles', icon: UserCog },
      { to: '/encryption', label: 'nav.encryption', icon: ShieldCheck },
      { to: '/audit', label: 'nav.audit', icon: ScrollText },
    ],
  },
  {
    group: 'nav.groupPlacement',
    items: [
      { to: '/cluster', label: 'nav.cluster', icon: Network },
      { to: '/backends', label: 'nav.backends', icon: Cloud },
      { to: '/migrations', label: 'nav.migrations', icon: ArrowRightLeft },
      { to: '/cache', label: 'nav.cache', icon: Zap },
    ],
  },
]

const THEMES: { value: ThemeChoice; label: Key; short: Key; icon: LucideIcon }[] = [
  { value: 'light', label: 'theme.light', short: 'theme.lightShort', icon: Sun },
  { value: 'dark', label: 'theme.dark', short: 'theme.darkShort', icon: Moon },
  { value: 'system', label: 'theme.system', short: 'theme.systemShort', icon: Monitor },
]

function Brand() {
  const { t } = useI18n()
  return (
    <Link
      to="/"
      className="-ml-1.5 flex min-w-0 items-center gap-2.5 rounded-lg px-1.5 py-1 outline-none hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring/30"
    >
      <span className="flex size-8 shrink-0 items-center justify-center rounded-lg bg-primary text-primary-foreground">
        <Database className="size-4.5" aria-hidden />
      </span>
      <span className="flex min-w-0 flex-col">
        <span className="truncate text-base leading-tight font-bold">Jafari Storage</span>
        <span className="truncate text-xs leading-tight text-muted-foreground">
          {t('app.adminConsole')}
        </span>
      </span>
    </Link>
  )
}

/** Light / dark / system: StudentHub's theme select (account settings), icon and name. */
export function ThemeSwitch({ className }: { className?: string }) {
  const { choice, setChoice } = useTheme()
  const { t } = useI18n()
  return (
    <Select value={choice} onValueChange={(v) => setChoice(v as ThemeChoice)}>
      <SelectTrigger aria-label={t('theme.label')} className={cn('h-10 w-44 gap-1.5', className)}>
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        {THEMES.map(({ value, short, icon: Icon }) => (
          <SelectItem key={value} value={value}>
            <span className="flex items-center gap-2">
              <Icon className="size-4" aria-hidden />
              {t(short)}
            </span>
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  )
}

/**
 * The interface language: StudentHub's language select, a flag and each language's own
 * name (endonyms are never translated). Same order as StudentHub.
 */
export function LanguageSwitch({ className }: { className?: string }) {
  const { locale, setLocale, t } = useI18n()
  return (
    <Select value={locale} onValueChange={(v) => setLocale(v as Locale)}>
      <SelectTrigger
        aria-label={t('language.label')}
        lang={locale}
        className={cn('h-10 w-44 gap-1.5', className)}
      >
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        {MENU_LOCALES.map((l) => (
          <SelectItem key={l} value={l} lang={l}>
            <span className="flex items-center gap-2">
              <Flag code={FLAG[l]} />
              {LOCALE_INFO[l].name}
            </span>
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  )
}

/** StudentHub's flag codes: Kazakh is the Kazakhstan flag (`kz`). */
const FLAG: Record<Locale, FlagCode> = { en: 'en', ru: 'ru', kk: 'kz' }
const MENU_LOCALES: Locale[] = ['ru', 'kk', 'en']

function NodeChip() {
  const { t, e, locale } = useI18n()
  const info = useQuery({ queryKey: keys.info, queryFn: () => api.info(), staleTime: 30_000 })
  if (!info.data) return null
  const i = info.data
  const text = `v${i.version} · ${e('nodeMode', i.mode)} · ${i.region}`
  return (
    <div
      className="flex min-w-0 items-center gap-2 px-1 text-xs text-muted-foreground"
      title={`${text}\n${t('shell.startedAt', { time: formatDateTime(i.startedAt, locale) })}`}
    >
      <span className="size-2 shrink-0 rounded-full bg-success" aria-hidden />
      <span className="truncate">
        <span className="sr-only">{t('shell.nodeOnline')} </span>
        {text}
      </span>
    </div>
  )
}

/** Who is signed in: a person (OIDC) by name, or the node's admin token. */
function Identity() {
  const { t, locale } = useI18n()
  const me = useQuery({
    queryKey: keys.whoami,
    queryFn: api.whoami,
    staleTime: 60_000,
    retry: false,
  })
  if (!me.data) return null
  const who = me.data
  const label =
    who.kind === 'oidc' ? (who.name ?? who.id ?? t('shell.signedIn')) : t('shell.adminToken')
  const details = [
    who.roles.length
      ? t('shell.roles', { roles: who.roles.join(t('common.listSeparator')) })
      : null,
    who.expiresAt ? t('shell.sessionUntil', { time: formatDateTime(who.expiresAt, locale) }) : null,
  ].filter(Boolean)
  return (
    <div
      className="flex min-w-0 items-center gap-2 px-1 text-xs"
      title={details.join('\n') || undefined}
    >
      {who.kind === 'oidc' ? (
        <UserRound className="size-3.5 shrink-0 text-muted-foreground" aria-hidden />
      ) : (
        <KeyRound className="size-3.5 shrink-0 text-muted-foreground" aria-hidden />
      )}
      <span className="truncate">
        <span className="sr-only">{t('shell.signedInAs')} </span>
        {label}
      </span>
    </div>
  )
}

/** Ends the server session (OIDC) without waiting for it, then forgets the token. */
function signOutNow() {
  void api.logout().catch(() => undefined)
  signOut('manual')
}

function SidebarBody({ inSheet = false }: { inSheet?: boolean }) {
  const { t } = useI18n()
  return (
    <>
      <div className="flex h-16 shrink-0 items-center justify-between gap-2 px-5">
        <Brand />
        {inSheet && (
          <SheetClose asChild>
            <Button variant="ghost" size="md" icon aria-label={t('nav.close')} className="-mr-2">
              <X className="size-5" aria-hidden />
            </Button>
          </SheetClose>
        )}
      </div>
      <nav
        aria-label={t('nav.main')}
        className="flex flex-1 flex-col gap-1 overflow-y-auto px-3 pb-3"
      >
        {NAV.map((section) => (
          <div key={section.group ?? 'top'} className="flex flex-col gap-0.5">
            {section.group && (
              <p className="px-3 pt-4 pb-1 text-[0.6875rem] font-semibold tracking-wide text-muted-foreground/80 uppercase">
                {t(section.group)}
              </p>
            )}
            {section.items.map((item) => (
              <Link
                key={item.to}
                to={item.to}
                activeOptions={{ exact: item.exact ?? false }}
                activeProps={{ className: 'bg-primary/10 text-primary', 'aria-current': 'page' }}
                inactiveProps={{
                  className: 'text-muted-foreground hover:bg-muted hover:text-foreground',
                }}
                className="flex items-center gap-3 rounded-xl px-3 py-2 text-sm font-medium outline-none focus-visible:ring-4 focus-visible:ring-ring/20"
              >
                <item.icon className="size-[1.125rem] shrink-0" aria-hidden />
                <span className="min-w-0 flex-1 truncate" title={t(item.label)}>
                  {t(item.label)}
                </span>
              </Link>
            ))}
          </div>
        ))}
      </nav>
      <div className="flex shrink-0 flex-col gap-3 border-t border-sidebar-border px-4 py-3">
        <NodeChip />
        <Identity />
        <div className="grid grid-cols-1 gap-2">
          <LanguageSwitch className="w-full" />
          <ThemeSwitch className="w-full" />
        </div>
        <Button variant="ghost" size="sm" className="justify-start self-start" onClick={signOutNow}>
          <LogOut aria-hidden />
          {t('shell.signOut')}
        </Button>
      </div>
    </>
  )
}

/**
 * App shell (StudentHub AppShell): a full-height sidebar on the sidebar
 * surface from `lg`; below that, a slim top bar and the same sidebar in a
 * sheet. The sidebar is sticky at the viewport's height, so its background
 * always spans the page however long the content is.
 */
export function Shell({ children }: { children: ReactNode }) {
  const { t } = useI18n()
  const [menuOpen, setMenuOpen] = useState(false)
  const pathname = useRouterState({ select: (s) => s.location.pathname })

  // Close the mobile menu after navigating.
  useEffect(() => setMenuOpen(false), [pathname])

  return (
    <div className="flex min-h-dvh w-full bg-muted/30">
      <a
        href="#main"
        className="sr-only z-[400] rounded-xl bg-primary px-4 py-2 text-sm font-medium text-primary-foreground focus:not-sr-only focus:fixed focus:top-3 focus:left-3"
      >
        {t('nav.skip')}
      </a>
      {/* The column stretches to the full height of the page (its background
          spans however long the content is); the sidebar inside sticks to the
          viewport. */}
      <div className="hidden w-64 shrink-0 border-r border-sidebar-border bg-sidebar text-sidebar-foreground lg:block">
        <aside className="sticky top-0 flex h-dvh flex-col">
          <SidebarBody />
        </aside>
      </div>
      <div className="flex min-w-0 flex-1 flex-col">
        <header className="sticky top-0 z-40 flex h-14 shrink-0 items-center gap-2 border-b border-sidebar-border bg-sidebar px-2 lg:hidden">
          <Button
            variant="ghost"
            size="lg"
            icon
            aria-label={t('nav.open')}
            aria-expanded={menuOpen}
            onClick={() => setMenuOpen(true)}
          >
            <Menu className="size-5" aria-hidden />
          </Button>
          <Brand />
        </header>
        <main
          id="main"
          tabIndex={-1}
          className="flex min-w-0 flex-1 flex-col p-4 outline-none md:p-6"
        >
          {children}
        </main>
      </div>
      <Sheet open={menuOpen} onOpenChange={setMenuOpen}>
        <SheetContent
          title={t('nav.navigation')}
          onOpenAutoFocus={(e) => {
            // Start on the current page's link rather than the first control.
            const current = (e.currentTarget as HTMLElement | null)?.querySelector<HTMLElement>(
              '[aria-current="page"]',
            )
            if (current) {
              e.preventDefault()
              current.focus()
            }
          }}
        >
          <SidebarBody inSheet />
        </SheetContent>
      </Sheet>
    </div>
  )
}
