import { useId, useState, type FormEvent } from 'react'
import { Link } from '@tanstack/react-router'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { toast } from 'sonner'
import {
  Activity,
  Archive,
  ArrowRight,
  Boxes,
  Check,
  Circle,
  Eye,
  FileClock,
  KeyRound,
  Layers,
  LockKeyhole,
  LogOut,
  Palette,
  ScrollText,
  Server,
  ShieldCheck,
  Sparkles,
  Ticket,
  UserCog,
  UserRound,
  Users,
  Wrench,
  type LucideIcon,
} from 'lucide-react'
import {
  endSession,
  hasPermission,
  identityName,
  initialsOf,
  KIND_LABEL,
  useWhoami,
  type AdminPermission,
} from 'entities/session'
import { ApiError } from 'shared/api/client'
import { api, keys } from 'shared/api/endpoints'
import type { Account, AuditEvent, WhoAmI } from 'shared/api/types'
import { LOCALE_FLAG, MENU_LOCALES, THEME_OPTIONS } from 'shared/config/preferences'
import { LOCALE_INFO, useI18n, type Key, type Locale } from 'shared/i18n'
import { formatDateTime } from 'shared/lib/format'
import { useErrorToast, useScrollRow } from 'shared/lib'
import { useTheme, type ThemeChoice } from 'shared/lib/theme'
import { cn } from 'shared/lib/utils'
import {
  Avatar,
  AvatarFallback,
  Badge,
  Button,
  Card,
  EmptyState,
  ErrorState,
  FieldError,
  Flag,
  Input,
  Label,
  RelativeTime,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
  SettingRow,
  SettingsSection,
  Skeleton,
} from 'shared/ui'

// The account settings (StudentHub widgets/account-settings): a column of sections on the
// left (a scrolling row on phones), the active section on the right, each section one Card
// with rows (DESIGN_SYSTEM §10.6). Profile and password belong to console users (password
// sign-in); the admin token and OIDC identities see who they are and why it is not edited
// here.

type Section = 'profile' | 'access' | 'security' | 'activity' | 'preferences'

const NAV: { id: Section; label: Key; icon: LucideIcon }[] = [
  { id: 'profile', label: 'account.navProfile', icon: UserRound },
  { id: 'access', label: 'account.navAccess', icon: KeyRound },
  { id: 'security', label: 'account.navSecurity', icon: ShieldCheck },
  { id: 'activity', label: 'account.navActivity', icon: Activity },
  { id: 'preferences', label: 'account.navPreferences', icon: Palette },
]

/** Password policy of the node: 12 to 256 characters, not the username. */
const PASSWORD_MIN = 12
const PASSWORD_MAX = 256

/**
 * "My actions" needs the audit log and an identity the log can name: console users and
 * OIDC users have one, the admin token does not.
 */
function canSeeActivity(who: WhoAmI | undefined): boolean {
  return (
    !!who &&
    who.kind !== 'admin-token' &&
    !!who.id &&
    hasPermission(who.permissions, 'admin:ReadAudit')
  )
}

export function AccountSettingsPanels() {
  const { t } = useI18n()
  const [tab, setTab] = useState<Section>('profile')
  const me = useWhoami()
  const account = useQuery({ queryKey: keys.account, queryFn: api.account })
  // On phones the sections are a scrolling row (a column from `lg`): it drags and fades
  // at its edges.
  const row = useScrollRow<HTMLElement>()
  const nav = NAV.filter((item) => item.id !== 'activity' || canSeeActivity(me.data))

  return (
    <div className="flex w-full flex-col gap-4">
      {me.data && <AccountSummary who={me.data} account={account.data} />}
      <div className="grid w-full items-start gap-4 lg:grid-cols-[230px_minmax(0,1fr)]">
        <nav
          ref={row.ref}
          aria-label={t('account.sections')}
          className={cn(
            'flex gap-1 overflow-x-auto rounded-xl border border-border bg-muted/40 p-2 lg:sticky lg:top-6 lg:flex-col lg:overflow-visible',
            '[scrollbar-width:none] [&::-webkit-scrollbar]:hidden',
            row.overflowing && 'cursor-grab',
            row.dragging && 'cursor-grabbing select-none',
          )}
          style={{ maskImage: row.fadeMask, WebkitMaskImage: row.fadeMask }}
        >
          {nav.map((item) => {
            const Icon = item.icon
            const active = tab === item.id
            return (
              <button
                key={item.id}
                type="button"
                aria-current={active ? 'true' : undefined}
                onClick={() => setTab(item.id)}
                className={cn(
                  'flex min-h-11 shrink-0 items-center gap-2 rounded-lg px-3 text-sm font-medium transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring/40 lg:min-h-9',
                  active
                    ? 'bg-primary/10 text-primary'
                    : 'text-muted-foreground hover:bg-muted hover:text-foreground',
                )}
              >
                <Icon className="size-4 shrink-0" aria-hidden />
                <span className="whitespace-nowrap">{t(item.label)}</span>
              </button>
            )
          })}
        </nav>

        <div className="flex min-w-0 flex-col gap-4">
          {tab === 'preferences' ? (
            <PreferencesSection />
          ) : account.isPending || me.isPending ? (
            <div className="flex flex-col gap-6">
              <Skeleton className="h-56 w-full rounded-xl" />
            </div>
          ) : account.isError ? (
            <ErrorState
              error={account.error}
              title={t('account.loadFailed')}
              onRetry={() => void account.refetch()}
            />
          ) : me.isError ? (
            <ErrorState error={me.error} onRetry={() => void me.refetch()} />
          ) : (
            <>
              {tab === 'profile' && <ProfileSection account={account.data} who={me.data} />}
              {tab === 'access' && <AccessSection who={me.data} />}
              {tab === 'security' && <SecuritySection account={account.data} who={me.data} />}
              {tab === 'activity' && canSeeActivity(me.data) && <ActivitySection who={me.data} />}
            </>
          )}
        </div>
      </div>
    </div>
  )
}

// ── Summary ─────────────────────────────────────────────────────────────────────

/**
 * Who is signed in, at a glance: the avatar, the name, how they signed in, their roles
 * on this node and until when the session lasts.
 */
function AccountSummary({ who, account }: { who: WhoAmI; account: Account | undefined }) {
  const { t, locale } = useI18n()
  const name = identityName(who, t('shell.adminToken'))
  const full = hasPermission(who.permissions, 'admin:ManageRoles') && who.permissions.includes('*')
  return (
    <Card className="flex flex-col gap-4 p-5 sm:flex-row sm:items-center">
      <Avatar className="size-14 text-lg">
        <AvatarFallback>{initialsOf(name)}</AvatarFallback>
      </Avatar>
      <div className="flex min-w-0 flex-1 flex-col gap-1.5">
        <div className="flex min-w-0 flex-wrap items-baseline gap-x-2 gap-y-0.5">
          <p className="truncate text-lg font-semibold">{name}</p>
          {account?.username && account.username !== name && (
            <span className="font-mono text-sm text-muted-foreground">@{account.username}</span>
          )}
        </div>
        <div className="flex flex-wrap items-center gap-1.5">
          <Badge variant="secondary">{t(KIND_LABEL[who.kind])}</Badge>
          {who.roles.map((r) => (
            <Badge key={r} variant="outline">
              {r}
            </Badge>
          ))}
          {!who.roles.length && (
            <Badge variant={full ? 'default' : 'warning'}>
              {full ? t('account.fullAccess') : t('account.noRolesShort')}
            </Badge>
          )}
        </div>
      </div>
      <div className="flex shrink-0 flex-col gap-0.5 text-sm sm:items-end">
        <span className="text-muted-foreground">{t('account.expires')}</span>
        <span className="font-medium">
          {who.expiresAt ? formatDateTime(who.expiresAt, locale) : t('account.noExpiry')}
        </span>
      </div>
    </Card>
  )
}

// ── Profile ─────────────────────────────────────────────────────────────────────

function ProfileSection({ account, who }: { account: Account; who: WhoAmI }) {
  const { t, locale } = useI18n()
  const date = (iso: string | null) => (iso ? formatDateTime(iso, locale) : t('common.never'))

  return (
    <SettingsSection
      icon={UserRound}
      title={t('account.profileTitle')}
      desc={t('account.profileDesc')}
    >
      {account.canEditProfile ? (
        <DisplayNameForm account={account} />
      ) : (
        <p className="pb-3.5 text-sm text-muted-foreground">
          {who.kind === 'oidc' ? t('account.profileOidc') : t('account.profileToken')}
        </p>
      )}
      <div className={cn(account.canEditProfile && 'mt-6 border-t border-border pt-2')}>
        <SettingRow title={t('account.signInMethod')}>
          <Badge variant="secondary">{t(KIND_LABEL[who.kind])}</Badge>
        </SettingRow>
        {account.username && (
          <SettingRow title={t('account.username')} desc={t('account.usernameHint')}>
            <span className="font-mono text-sm">{account.username}</span>
          </SettingRow>
        )}
        {who.kind === 'oidc' && (
          <SettingRow title={t('account.name')}>
            <span className="text-sm">{identityName(who, t('shell.adminToken'))}</span>
          </SettingRow>
        )}
        {account.createdAt && (
          <SettingRow title={t('account.createdAt')}>
            <span className="text-sm">{date(account.createdAt)}</span>
          </SettingRow>
        )}
        {account.kind === 'password' && (
          <SettingRow title={t('account.lastLogin')}>
            <span className="text-sm">
              <RelativeTime iso={account.lastLoginAt} />
            </span>
          </SettingRow>
        )}
      </div>
    </SettingsSection>
  )
}

function DisplayNameForm({ account }: { account: Account }) {
  const { t } = useI18n()
  const queryClient = useQueryClient()
  const inputId = useId()
  const initial = account.displayName ?? ''
  const [value, setValue] = useState(initial)
  const [submitted, setSubmitted] = useState(false)
  const { show } = useErrorToast('account-profile')
  const dirty = value.trim() !== initial
  const error = value.trim()
    ? value.trim().length > 128
      ? t('account.displayNameTooLong')
      : null
    : t('account.displayNameRequired')

  const save = useMutation({
    mutationFn: (displayName: string) => api.updateAccount({ displayName }),
    onSuccess: (next) => {
      queryClient.setQueryData(keys.account, next)
      // The sidebar shows the name from whoami.
      void queryClient.invalidateQueries({ queryKey: keys.whoami })
      setValue(next.displayName ?? '')
      setSubmitted(false)
      toast.success(t('account.profileSaved'))
    },
    onError: (e) => show(e, t('account.profileSaveFailed')),
  })

  function submit(event: FormEvent) {
    event.preventDefault()
    setSubmitted(true)
    if (error) return
    save.mutate(value.trim())
  }

  return (
    <form onSubmit={submit} noValidate className="flex flex-col gap-4">
      <div className="flex max-w-md flex-col gap-2">
        <Label htmlFor={inputId}>{t('account.displayName')}</Label>
        <Input
          id={inputId}
          value={value}
          maxLength={256}
          onChange={(e) => setValue(e.target.value)}
          aria-invalid={submitted && !!error}
        />
        <p className="text-xs text-muted-foreground">{t('account.displayNameHint')}</p>
        <FieldError>{submitted && error}</FieldError>
      </div>
      <div className="flex items-center justify-between gap-2">
        <Button
          type="button"
          variant="ghost"
          disabled={!dirty || save.isPending}
          onClick={() => {
            setValue(initial)
            setSubmitted(false)
          }}
        >
          {t('common.cancel')}
        </Button>
        <Button type="submit" loading={save.isPending} disabled={!dirty}>
          <Check className="size-4" aria-hidden />
          {t('account.saveChanges')}
        </Button>
      </div>
    </form>
  )
}

// ── Access ──────────────────────────────────────────────────────────────────────

/** What a console identity may do on this node, area by area (the RBAC vocabulary). */
const CAPABILITIES: { permission: AdminPermission; icon: LucideIcon; title: Key; desc: Key }[] = [
  { permission: 'admin:Read', icon: Eye, title: 'account.capRead', desc: 'account.capReadDesc' },
  {
    permission: 'admin:ManageAccessKeys',
    icon: KeyRound,
    title: 'account.capKeys',
    desc: 'account.capKeysDesc',
  },
  {
    permission: 'admin:ManageQuotas',
    icon: Archive,
    title: 'account.capQuotas',
    desc: 'account.capQuotasDesc',
  },
  {
    permission: 'admin:ManageIntents',
    icon: Sparkles,
    title: 'account.capIntents',
    desc: 'account.capIntentsDesc',
  },
  {
    permission: 'admin:ManageEncryption',
    icon: LockKeyhole,
    title: 'account.capEncryption',
    desc: 'account.capEncryptionDesc',
  },
  {
    permission: 'admin:ManageCluster',
    icon: Server,
    title: 'account.capCluster',
    desc: 'account.capClusterDesc',
  },
  {
    permission: 'admin:RunMaintenance',
    icon: Wrench,
    title: 'account.capMaintenance',
    desc: 'account.capMaintenanceDesc',
  },
  {
    permission: 'admin:ReadAudit',
    icon: ScrollText,
    title: 'account.capAudit',
    desc: 'account.capAuditDesc',
  },
  {
    permission: 'admin:ManageUsers',
    icon: Users,
    title: 'account.capUsers',
    desc: 'account.capUsersDesc',
  },
  {
    permission: 'admin:ManageRoles',
    icon: UserCog,
    title: 'account.capRoles',
    desc: 'account.capRolesDesc',
  },
  {
    permission: 'admin:ManageStsSessions',
    icon: Ticket,
    title: 'account.capSts',
    desc: 'account.capStsDesc',
  },
]

function AccessSection({ who }: { who: WhoAmI }) {
  const { t } = useI18n()
  const canManageRoles = hasPermission(who.permissions, 'admin:ManageRoles')
  const canManageKeys = hasPermission(who.permissions, 'admin:ManageAccessKeys')
  return (
    <>
      <SettingsSection
        icon={KeyRound}
        title={t('account.accessTitle')}
        desc={t('account.accessDesc')}
      >
        <SettingRow
          title={t('account.roles')}
          desc={
            who.kind === 'admin-token'
              ? t('account.tokenRoles')
              : who.kind === 'oidc'
                ? t('account.rolesOidc')
                : t('account.rolesPassword')
          }
        >
          <div className="flex max-w-xs flex-wrap justify-end gap-1">
            {who.roles.length ? (
              who.roles.map((r) => (
                <Badge key={r} variant="outline">
                  {r}
                </Badge>
              ))
            ) : (
              <span className="text-sm text-muted-foreground">
                {who.permissions.includes('*') ? t('account.fullAccess') : t('account.noRoles')}
              </span>
            )}
          </div>
        </SettingRow>
        <ul className="flex flex-col">
          {CAPABILITIES.map(({ permission, icon: Icon, title, desc }) => {
            const allowed = hasPermission(who.permissions, permission)
            return (
              <li
                key={permission}
                className="flex items-center gap-3 border-b border-border py-3 last:border-b-0"
              >
                <span
                  className={cn(
                    'flex size-9 shrink-0 items-center justify-center rounded-lg',
                    allowed ? 'bg-primary/10 text-primary' : 'bg-muted text-muted-foreground',
                  )}
                >
                  <Icon className="size-4" aria-hidden />
                </span>
                <div className="min-w-0 flex-1">
                  <p className="text-sm font-medium">{t(title)}</p>
                  <p className="text-xs text-muted-foreground">{t(desc)}</p>
                </div>
                <Badge variant={allowed ? 'success' : 'secondary'}>
                  {allowed ? t('account.allowed') : t('account.notAllowed')}
                </Badge>
              </li>
            )
          })}
        </ul>
        {canManageRoles && (
          <div className="flex justify-end pt-3">
            <Button asChild variant="outline" size="sm">
              <Link to="/roles">
                {t('account.manageRoles')}
                <ArrowRight className="size-4" aria-hidden />
              </Link>
            </Button>
          </div>
        )}
      </SettingsSection>

      <SettingsSection icon={Boxes} title={t('account.dataTitle')} desc={t('account.dataDesc')}>
        <div className="flex items-start gap-3 pb-3.5">
          <span className="flex size-10 shrink-0 items-center justify-center rounded-lg bg-primary/10 text-primary">
            <Layers className="size-5" aria-hidden />
          </span>
          <div className="flex min-w-0 flex-1 flex-col gap-1">
            <p className="text-sm font-medium">{t('account.dataKeysTitle')}</p>
            <p className="text-sm text-muted-foreground">{t('account.dataKeysDesc')}</p>
            {canManageKeys && (
              <div className="pt-2">
                <Button asChild variant="outline" size="sm">
                  <Link to="/access-keys">
                    {t('account.openAccessKeys')}
                    <ArrowRight className="size-4" aria-hidden />
                  </Link>
                </Button>
              </div>
            )}
          </div>
        </div>
      </SettingsSection>
    </>
  )
}

// ── Security ────────────────────────────────────────────────────────────────────

function SecuritySection({ account, who }: { account: Account; who: WhoAmI }) {
  const { t, locale } = useI18n()
  return (
    <SettingsSection
      icon={ShieldCheck}
      title={t('account.securityTitle')}
      desc={t('account.securityDesc')}
    >
      {account.canChangePassword ? (
        <>
          <PasswordForm username={account.username ?? ''} />
          {account.passwordChangedAt && (
            <p className="mt-4 text-xs text-muted-foreground">
              {t('account.passwordChangedAt', {
                time: formatDateTime(account.passwordChangedAt, locale),
              })}
            </p>
          )}
        </>
      ) : (
        <div className="flex items-start gap-3">
          <span className="flex size-10 shrink-0 items-center justify-center rounded-lg bg-primary/10 text-primary">
            <KeyRound className="size-5" aria-hidden />
          </span>
          <div className="flex min-w-0 flex-col gap-1">
            <p className="text-sm font-medium">{t('account.passwordNotHere')}</p>
            <p className="text-sm text-muted-foreground">
              {who.kind === 'oidc' ? t('account.passwordOidc') : t('account.passwordToken')}
            </p>
          </div>
        </div>
      )}
      <div className="mt-6 border-t border-border pt-2">
        <p className="pt-2 text-sm font-semibold">{t('account.sessionTitle')}</p>
        <SettingRow title={t('account.signInMethod')}>
          <Badge variant="secondary">{t(KIND_LABEL[who.kind])}</Badge>
        </SettingRow>
        <SettingRow title={t('account.expires')} desc={t('account.sessionHint')}>
          <span className="text-sm">
            {who.expiresAt ? formatDateTime(who.expiresAt, locale) : t('account.noExpiry')}
          </span>
        </SettingRow>
        <SettingRow title={t('shell.signOut')} desc={t('account.signOutHint')}>
          <Button variant="outline" size="md" onClick={endSession}>
            <LogOut className="size-4" aria-hidden />
            {t('shell.signOut')}
          </Button>
        </SettingRow>
      </div>
    </SettingsSection>
  )
}

function PolicyLine({ ok, children }: { ok: boolean; children: string }) {
  return (
    <li className={cn('flex items-center gap-1.5', ok ? 'text-success' : 'text-muted-foreground')}>
      {ok ? (
        <Check className="size-3.5 shrink-0" aria-hidden />
      ) : (
        <Circle className="size-3.5 shrink-0" aria-hidden />
      )}
      {children}
    </li>
  )
}

function PasswordForm({ username }: { username: string }) {
  const { t } = useI18n()
  const ids = { current: useId(), next: useId(), confirm: useId(), policy: useId() }
  const [current, setCurrent] = useState('')
  const [next, setNext] = useState('')
  const [confirm, setConfirm] = useState('')
  const [submitted, setSubmitted] = useState(false)
  const [server, setServer] = useState<{ current?: string; next?: string }>({})
  const { show } = useErrorToast('account-password')

  const policy = {
    length: next.length >= PASSWORD_MIN && next.length <= PASSWORD_MAX,
    username: next.length > 0 && next.toLowerCase() !== username.toLowerCase(),
  }
  const errors = {
    current: current ? (server.current ?? null) : t('account.currentPasswordRequired'),
    next: !next
      ? t('account.newPasswordRequired')
      : !policy.length || !policy.username
        ? t('account.passwordPolicy')
        : (server.next ?? null),
    confirm: confirm === next ? null : t('account.passwordMismatch'),
  }

  const change = useMutation({
    mutationFn: () => api.changePassword({ currentPassword: current, newPassword: next }),
    onSuccess: () => {
      setCurrent('')
      setNext('')
      setConfirm('')
      setSubmitted(false)
      toast.success(t('account.passwordChanged'))
    },
    onError: (e) => {
      // A wrong current password and a weak new one are errors of one field each.
      if (e instanceof ApiError && e.code === 'InvalidCredentials') {
        setServer({ current: t('account.currentPasswordWrong') })
      } else if (e instanceof ApiError && e.code === 'WeakPassword') {
        setServer({ next: e.message || t('account.passwordPolicy') })
      } else {
        show(e, t('account.passwordChangeFailed'))
      }
    },
  })

  function submit(event: FormEvent) {
    event.preventDefault()
    setSubmitted(true)
    if (errors.current || errors.next || errors.confirm) return
    change.mutate()
  }

  return (
    <form onSubmit={submit} noValidate className="flex max-w-md flex-col gap-4">
      {/* The username field lets password managers file the new password under it. */}
      <input type="text" autoComplete="username" value={username} readOnly hidden />
      <div className="flex flex-col gap-2">
        <Label htmlFor={ids.current}>{t('account.currentPassword')}</Label>
        <Input
          id={ids.current}
          type="password"
          autoComplete="current-password"
          value={current}
          onChange={(e) => {
            setCurrent(e.target.value)
            setServer((s) => ({ ...s, current: undefined }))
          }}
          aria-invalid={(submitted || !!server.current) && !!errors.current}
        />
        <FieldError>{(submitted || server.current) && errors.current}</FieldError>
      </div>
      <div className="flex flex-col gap-2">
        <Label htmlFor={ids.next}>{t('account.newPassword')}</Label>
        <Input
          id={ids.next}
          type="password"
          autoComplete="new-password"
          value={next}
          onChange={(e) => {
            setNext(e.target.value)
            setServer((s) => ({ ...s, next: undefined }))
          }}
          aria-invalid={(submitted || !!server.next) && !!errors.next}
          aria-describedby={ids.policy}
        />
        <ul id={ids.policy} className="flex flex-col gap-1 text-xs">
          <PolicyLine ok={policy.length}>
            {t('account.policyLength', { min: PASSWORD_MIN, max: PASSWORD_MAX })}
          </PolicyLine>
          <PolicyLine ok={policy.username}>{t('account.policyUsername')}</PolicyLine>
        </ul>
        <FieldError>{(submitted || server.next) && errors.next}</FieldError>
      </div>
      <div className="flex flex-col gap-2">
        <Label htmlFor={ids.confirm}>{t('account.confirmPassword')}</Label>
        <Input
          id={ids.confirm}
          type="password"
          autoComplete="new-password"
          value={confirm}
          onChange={(e) => setConfirm(e.target.value)}
          aria-invalid={submitted && !!errors.confirm}
        />
        <FieldError>{submitted && errors.confirm}</FieldError>
      </div>
      <Button type="submit" loading={change.isPending} className="w-full">
        {t('account.changePassword')}
      </Button>
    </form>
  )
}

// ── Preferences ─────────────────────────────────────────────────────────────────

function PreferencesSection() {
  const { t, locale, setLocale } = useI18n()
  const { choice, setChoice } = useTheme()
  return (
    <SettingsSection
      icon={Palette}
      title={t('account.preferencesTitle')}
      desc={t('account.preferencesDesc')}
    >
      <SettingRow title={t('language.label')} desc={t('account.languageHint')}>
        <Select value={locale} onValueChange={(v) => setLocale(v as Locale)}>
          <SelectTrigger
            aria-label={t('language.label')}
            lang={locale}
            className="h-10 w-44 gap-1.5"
          >
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {MENU_LOCALES.map((l) => (
              <SelectItem key={l} value={l} lang={l}>
                <span className="flex items-center gap-2">
                  <Flag code={LOCALE_FLAG[l]} />
                  {LOCALE_INFO[l].name}
                </span>
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      </SettingRow>
      <SettingRow title={t('theme.label')} desc={t('account.themeHint')}>
        <Select value={choice} onValueChange={(v) => setChoice(v as ThemeChoice)}>
          <SelectTrigger aria-label={t('theme.label')} className="h-10 w-44 gap-1.5">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {THEME_OPTIONS.map(({ value, label, icon: Icon }) => (
              <SelectItem key={value} value={value}>
                <span className="flex items-center gap-2">
                  <Icon className="size-4" aria-hidden />
                  {t(label)}
                </span>
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      </SettingRow>
    </SettingsSection>
  )
}

// ── Activity ────────────────────────────────────────────────────────────────────

const OUTCOME_BADGE: Record<AuditEvent['outcome'], 'success' | 'destructive' | 'warning'> = {
  success: 'success',
  failure: 'destructive',
  denied: 'warning',
}

/** The latest audit entries this identity caused on the node. */
function ActivitySection({ who }: { who: WhoAmI }) {
  const { t, locale } = useI18n()
  const actorId = who.id ?? ''
  const events = useQuery({
    queryKey: keys.audit({ actorId, limit: 15, mine: true }),
    queryFn: () => api.audit({ actorId, limit: 15 }),
  })
  return (
    <SettingsSection
      icon={FileClock}
      title={t('account.activityTitle')}
      desc={t('account.activityDesc')}
    >
      {events.isPending ? (
        <div className="flex flex-col gap-2 pb-3">
          {Array.from({ length: 4 }, (_, i) => (
            <Skeleton key={i} className="h-10 w-full" />
          ))}
        </div>
      ) : events.isError ? (
        <ErrorState error={events.error} onRetry={() => void events.refetch()} />
      ) : events.data.events.length === 0 ? (
        <EmptyState
          icon={<FileClock className="size-5" aria-hidden />}
          title={t('account.activityEmpty')}
          className="mb-3 p-6"
        />
      ) : (
        <ul className="flex flex-col">
          {events.data.events.map((e) => (
            <li
              key={e.id}
              className="flex items-center gap-3 border-b border-border py-2.5 last:border-b-0"
            >
              <div className="min-w-0 flex-1">
                <p className="truncate font-mono text-sm">{e.action}</p>
                {e.resource && (
                  <p className="truncate text-xs text-muted-foreground">{e.resource}</p>
                )}
              </div>
              <Badge variant={OUTCOME_BADGE[e.outcome]}>{t(`enums.outcome.${e.outcome}`)}</Badge>
              <span
                className="w-28 shrink-0 text-right text-xs text-muted-foreground"
                title={formatDateTime(e.occurredAt, locale)}
              >
                <RelativeTime iso={e.occurredAt} />
              </span>
            </li>
          ))}
        </ul>
      )}
      <div className="flex justify-end pt-3">
        <Button asChild variant="outline" size="sm">
          <Link to="/audit">
            {t('account.openAudit')}
            <ArrowRight className="size-4" aria-hidden />
          </Link>
        </Button>
      </div>
    </SettingsSection>
  )
}
