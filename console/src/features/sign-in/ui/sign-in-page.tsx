import { useEffect, useId, useState, type FormEvent } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { toast } from 'sonner'
import { Eye, EyeOff, KeyRound, ShieldCheck } from 'lucide-react'
import { api, keys } from 'shared/api/endpoints'
import { ApiError, errorMessage } from 'shared/api/client'
import { setToken, signOutReason } from 'shared/api/auth'
import type { AuthConfig } from 'shared/api/types'
import { LOCALE_FLAG, MENU_LOCALES } from 'shared/config/preferences'
import { LOCALE_INFO, useI18n, type Key, type Locale } from 'shared/i18n'
import {
  AuthSplitLayout,
  Button,
  FieldError,
  Flag,
  Input,
  Label,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from 'shared/ui'
import type { LoginRedirect } from '../model/login-redirect'

/** A node that does not answer the sign-in options (older versions) only knows the token. */
const TOKEN_ONLY: AuthConfig = { tokenLogin: true, passwordLogin: false, oidc: null }

const LOGIN_ERROR: Record<NonNullable<LoginRedirect['error']>['reason'], Key> = {
  denied: 'signIn.oidcDenied',
  failed: 'signIn.oidcFailed',
  expired: 'signIn.oidcExpired',
  idp: 'signIn.oidcIdp',
}

/** One toast id for every sign-in failure: a repeated refusal replaces it, never stacks. */
const TOAST_ID = 'login-error'

/** "1 min 30 s" style wait for a 429, in the reader's language. */
function waitText(seconds: number, t: ReturnType<typeof useI18n>['t']): string {
  const s = Math.max(1, Math.ceil(seconds))
  if (s < 60) return t('signIn.waitSeconds', { count: s })
  return t('signIn.waitMinutes', { count: Math.ceil(s / 60) })
}

/**
 * The sign-in screen: StudentHub's split layout (the brand panel on the left from `lg`, the
 * form in a card on the right) and its login form rules — label → field → error in the
 * label row, a show/hide button in the password field, an `xl` submit button with a loading
 * state, "or" and the alternative ways under it, a refusal from the server as a toast.
 *
 * Username and password is the main way in when the node has console users. The node's
 * organisation sign-in (OIDC), when configured, is the second button. The admin token stays
 * as the break-glass way: a link to its own short form.
 */
export function SignIn({ login }: { login?: LoginRedirect }) {
  const { t } = useI18n()
  const config = useQuery({
    queryKey: keys.authConfig,
    queryFn: () => api.authConfig().then((c) => c ?? TOKEN_ONLY),
    retry: false,
    staleTime: 60_000,
  })
  const settings = config.data ?? (config.isError ? TOKEN_ONLY : null)
  const passwordLogin = settings?.passwordLogin === true
  const tokenLogin = settings?.tokenLogin ?? true
  const oidc = settings?.oidc ?? null
  const [tokenMode, setTokenMode] = useState(false)

  // Why this screen is shown again: the session ended, or the OIDC round trip failed. These
  // are not field errors, so they arrive as toasts (StudentHub DESIGN_SYSTEM §10.3).
  useEffect(() => {
    if (signOutReason() === 'expired') {
      toast.info(t('signIn.expired'), { id: 'session-expired' })
    }
    // Once per mount: the reason belongs to the sign-out that led here.
  }, [])
  const loginError = login?.error ?? null
  useEffect(() => {
    if (loginError) {
      toast.error(t(LOGIN_ERROR[loginError.reason]), {
        id: TOAST_ID,
        description: loginError.detail,
      })
    }
  }, [loginError, t])

  // Leave the toast of a failed attempt behind once signed in (the screen unmounts).
  useEffect(() => () => void toast.dismiss(TOAST_ID), [])

  const showToken = tokenLogin && (tokenMode || (settings !== null && !passwordLogin))

  return (
    <AuthSplitLayout
      title={t('signIn.brandTitle')}
      subtitle={t('signIn.brandSubtitle')}
      copyright={t('signIn.copyright', { year: String(new Date().getFullYear()) })}
    >
      <div className="flex flex-col gap-6">
        {login?.exchanging ? (
          <p role="status" className="text-sm text-muted-foreground">
            {t('signIn.oidcExchanging')}
          </p>
        ) : settings === null ? (
          <p role="status" className="text-sm text-muted-foreground">
            {t('ui.loading')}
          </p>
        ) : showToken ? (
          <TokenForm
            onBack={passwordLogin ? () => setTokenMode(false) : undefined}
            oidc={passwordLogin ? null : oidc}
          />
        ) : (
          <PasswordForm oidc={oidc} onToken={tokenLogin ? () => setTokenMode(true) : undefined} />
        )}
        <LanguageRow />
      </div>
    </AuthSplitLayout>
  )
}

function Divider() {
  const { t } = useI18n()
  return (
    <div className="relative my-1 flex items-center" aria-hidden>
      <span className="h-px flex-1 bg-border" />
      <span className="px-3 text-xs text-muted-foreground">{t('signIn.or')}</span>
      <span className="h-px flex-1 bg-border" />
    </div>
  )
}

function OidcButton({
  oidc,
  primary,
}: {
  oidc: NonNullable<AuthConfig['oidc']>
  primary?: boolean
}) {
  const { t } = useI18n()
  return (
    <Button
      type="button"
      size="xl"
      variant={primary ? 'default' : 'outline'}
      className="w-full"
      onClick={() => window.location.assign(oidc.loginUrl)}
    >
      <ShieldCheck className="size-4" aria-hidden />
      {t('signIn.oidcButton', { name: oidc.displayName })}
    </Button>
  )
}

/** Username and password, with OIDC and the admin token as the ways under "or". */
function PasswordForm({ oidc, onToken }: { oidc: AuthConfig['oidc']; onToken?: () => void }) {
  const { t } = useI18n()
  const queryClient = useQueryClient()
  const ids = { user: useId(), password: useId() }
  const [username, setUsername] = useState('')
  const [password, setPassword] = useState('')
  const [showPassword, setShowPassword] = useState(false)
  const [submitted, setSubmitted] = useState(false)
  const [busy, setBusy] = useState(false)
  const errors = {
    username: username.trim() ? null : t('signIn.usernameRequired'),
    password: password ? null : t('signIn.passwordRequired'),
  }

  async function submit(event: FormEvent) {
    event.preventDefault()
    setSubmitted(true)
    if (errors.username || errors.password) return
    setBusy(true)
    try {
      const session = await api.login(username.trim(), password)
      toast.dismiss(TOAST_ID)
      // The identity came with the session: the shell shows it at once.
      queryClient.setQueryData(keys.whoami, session.identity)
      setToken(session.token)
    } catch (e) {
      setBusy(false)
      if (e instanceof ApiError && e.status === 401) {
        // Never say which of the two was wrong.
        toast.error(t('signIn.invalidCredentials'), { id: TOAST_ID })
      } else if (e instanceof ApiError && e.status === 429) {
        toast.error(t('signIn.tooManyAttempts'), {
          id: TOAST_ID,
          description:
            e.retryAfter !== undefined
              ? t('signIn.retryIn', { time: waitText(e.retryAfter, t) })
              : undefined,
        })
      } else if (e instanceof ApiError && e.code === 'NetworkError') {
        toast.error(t('errors.network'), { id: TOAST_ID })
      } else {
        const code = e instanceof ApiError && e.status > 0 ? ` (${e.code})` : ''
        toast.error(t('signIn.failed'), { id: TOAST_ID, description: `${errorMessage(e)}${code}` })
      }
    }
  }

  return (
    <div className="flex flex-col gap-6">
      <div className="flex flex-col gap-1">
        <h1 className="text-2xl font-semibold">{t('signIn.formTitle')}</h1>
        <p className="text-sm text-muted-foreground">{t('signIn.formSubtitlePassword')}</p>
      </div>

      <form onSubmit={submit} noValidate className="flex flex-col gap-4">
        <div className="flex flex-col gap-2">
          <Label htmlFor={ids.user}>{t('signIn.username')}</Label>
          <Input
            id={ids.user}
            type="text"
            autoComplete="username"
            autoCapitalize="none"
            spellCheck={false}
            autoFocus
            value={username}
            onChange={(e) => setUsername(e.target.value)}
            aria-invalid={submitted && !!errors.username}
          />
          <FieldError>{submitted && errors.username}</FieldError>
        </div>

        <div className="flex flex-col gap-2">
          <Label htmlFor={ids.password}>{t('signIn.password')}</Label>
          <div className="relative">
            <Input
              id={ids.password}
              type={showPassword ? 'text' : 'password'}
              autoComplete="current-password"
              className="pr-10"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              aria-invalid={submitted && !!errors.password}
            />
            <button
              type="button"
              onClick={() => setShowPassword((v) => !v)}
              aria-label={showPassword ? t('signIn.hidePassword') : t('signIn.showPassword')}
              className="absolute inset-y-0 right-0 flex cursor-pointer items-center px-3 text-muted-foreground transition-colors hover:text-foreground"
            >
              {showPassword ? <EyeOff className="size-4" /> : <Eye className="size-4" />}
            </button>
          </div>
          <FieldError>{submitted && errors.password}</FieldError>
        </div>

        <Button type="submit" size="xl" loading={busy} className="mt-2 w-full">
          {t('signIn.submit')}
        </Button>

        {(oidc || onToken) && <Divider />}
        {oidc && <OidcButton oidc={oidc} />}
        {onToken && (
          <Button type="button" variant="outline" size="xl" className="w-full" onClick={onToken}>
            <KeyRound className="size-4" aria-hidden />
            {t('signIn.withToken')}
          </Button>
        )}
      </form>
    </div>
  )
}

/**
 * The node's admin token (`JAFARI_ADMIN__TOKEN`): checked against `/admin/v1/info` before it
 * is kept. A rejected token is an error of the one field, so it stands in the label row.
 */
function TokenForm({ onBack, oidc }: { onBack?: () => void; oidc: AuthConfig['oidc'] }) {
  const { t, rich } = useI18n()
  const inputId = useId()
  const hintId = useId()
  const [token, setTokenValue] = useState('')
  const [submitted, setSubmitted] = useState(false)
  const [rejected, setRejected] = useState<Key | null>(null)
  const [busy, setBusy] = useState(false)
  const error: Key | null = !token.trim() ? 'signIn.empty' : rejected

  async function submit(event: FormEvent) {
    event.preventDefault()
    setSubmitted(true)
    const candidate = token.trim()
    if (!candidate) return
    setBusy(true)
    try {
      await api.info(candidate)
      toast.dismiss(TOAST_ID)
      setToken(candidate)
    } catch (e) {
      setBusy(false)
      if (e instanceof ApiError && e.status === 401) setRejected('signIn.rejected')
      else if (e instanceof ApiError && e.code === 'AdminApiDisabled')
        toast.error(t('signIn.apiDisabled'), { id: TOAST_ID, description: e.message })
      else if (e instanceof ApiError && e.code === 'NetworkError')
        toast.error(t('errors.network'), { id: TOAST_ID })
      else toast.error(t('signIn.failed'), { id: TOAST_ID, description: errorMessage(e) })
    }
  }

  return (
    <div className="flex flex-col gap-6">
      <div className="flex flex-col gap-1">
        <h1 className="text-2xl font-semibold">
          {onBack ? t('signIn.tokenTitle') : t('signIn.formTitle')}
        </h1>
        <p className="text-sm text-muted-foreground">
          {oidc ? t('signIn.formSubtitleOidc') : t('signIn.formSubtitle')}
        </p>
      </div>

      <form onSubmit={submit} noValidate className="flex flex-col gap-4">
        {oidc && (
          <>
            <OidcButton oidc={oidc} primary />
            <Divider />
          </>
        )}
        <div className="flex flex-col gap-2">
          <Label htmlFor={inputId}>{t('signIn.tokenLabel')}</Label>
          <Input
            id={inputId}
            type="password"
            autoComplete="current-password"
            autoFocus={!oidc}
            value={token}
            onChange={(e) => {
              setTokenValue(e.target.value)
              setRejected(null)
            }}
            aria-invalid={submitted && !!error}
            aria-describedby={hintId}
          />
          <p id={hintId} className="text-xs leading-relaxed text-muted-foreground">
            {rich('signIn.hint', {
              code: (chunks) => (
                <code className="font-mono whitespace-nowrap text-foreground">{chunks}</code>
              ),
            })}
          </p>
          <FieldError>{submitted && error ? t(error) : null}</FieldError>
        </div>
        <Button type="submit" size="xl" loading={busy} className="mt-2 w-full">
          {t('signIn.submit')}
        </Button>
        {onBack && (
          <button
            type="button"
            onClick={onBack}
            className="cursor-pointer rounded text-sm font-medium text-muted-foreground underline-offset-4 outline-none transition-colors hover:text-foreground hover:underline focus-visible:ring-2 focus-visible:ring-ring/30"
          >
            {t('signIn.backToPassword')}
          </button>
        )}
      </form>
    </div>
  )
}

/** The interface language, before anyone is signed in: a flag and the language's own name. */
function LanguageRow() {
  const { t, locale, setLocale } = useI18n()
  return (
    <div className="flex justify-center">
      <Select value={locale} onValueChange={(v) => setLocale(v as Locale)}>
        <SelectTrigger
          size="sm"
          aria-label={t('language.label')}
          lang={locale}
          className="w-auto gap-1.5 border-transparent bg-transparent shadow-none"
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
    </div>
  )
}
