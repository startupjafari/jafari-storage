import {
  useEffect,
  useId,
  useRef,
  useState,
  type FormEvent,
  type PointerEvent,
  type ReactNode,
} from 'react'
import { Database, KeyRound, LogIn, ShieldCheck } from 'lucide-react'
import { api } from 'shared/api/endpoints'
import { ApiError, errorMessage } from 'shared/api/client'
import { setToken, signOutReason } from 'shared/api/auth'
import type { AuthConfig } from 'shared/api/types'
import { Button } from 'shared/ui/legacy/button'
import { Input } from 'shared/ui/legacy/input'
import { Label } from 'shared/ui/legacy/label'
import { FieldError } from 'shared/ui/legacy/field-error'
import { Alert } from 'shared/ui/legacy/alert'
import { LanguageSwitch, ThemeSwitch } from 'widgets/app-shell/ui/app-shell'
import { useI18n, type Key } from 'shared/i18n'
import type { LoginRedirect } from '../model/login-redirect'

/** What went wrong: a translated lead, and the server's own words as detail. */
interface Problem {
  lead: Key
  detail?: string
}

/** A node that does not answer the sign-in options (older versions) only knows the token. */
const TOKEN_ONLY: AuthConfig = { tokenLogin: true, oidc: null }

const LOGIN_ERROR: Record<NonNullable<LoginRedirect['error']>['reason'], Key> = {
  denied: 'signIn.oidcDenied',
  failed: 'signIn.oidcFailed',
  expired: 'signIn.oidcExpired',
  idp: 'signIn.oidcIdp',
}

/** The sign-in options of this node; while they load, the token form is shown. */
function useAuthConfig(): AuthConfig | null {
  const [config, setConfig] = useState<AuthConfig | null>(null)
  useEffect(() => {
    let live = true
    api
      .authConfig()
      .then((c) => {
        if (live) setConfig(c ?? TOKEN_ONLY)
      })
      .catch(() => {
        if (live) setConfig(TOKEN_ONLY)
      })
    return () => {
      live = false
    }
  }, [])
  return config
}

export function SignIn({ login }: { login?: LoginRedirect }) {
  const { t, rich } = useI18n()
  const config = useAuthConfig()
  const [token, setTokenValue] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<Problem | null>(() =>
    signOutReason() === 'expired' ? { lead: 'signIn.expired' } : null,
  )
  const inputId = useId()
  const errorId = useId()
  const hintId = useId()
  const oidc = config?.oidc ?? null
  const tokenForm = config?.tokenLogin ?? true
  const loginError = login?.error ?? null

  async function submit(event: FormEvent) {
    event.preventDefault()
    const candidate = token.trim()
    if (!candidate) {
      setError({ lead: 'signIn.empty' })
      return
    }
    setBusy(true)
    setError(null)
    try {
      // Check the token before keeping it.
      await api.info(candidate)
      setToken(candidate)
    } catch (e) {
      if (e instanceof ApiError && e.status === 401) setError({ lead: 'signIn.rejected' })
      else if (e instanceof ApiError && e.code === 'AdminApiDisabled')
        setError({ lead: 'signIn.apiDisabled', detail: e.message })
      else setError({ lead: 'signIn.failed', detail: errorMessage(e) })
      setBusy(false)
    }
  }

  return (
    <div className="flex h-dvh overflow-hidden">
      <BrandPanel />

      <main className="auth-backdrop relative flex min-w-0 flex-1 flex-col overflow-hidden bg-muted/30">
        <div className="absolute top-4 right-4 z-20 flex items-center gap-2">
          <LanguageSwitch />
          <ThemeSwitch />
        </div>
        <div className="relative z-10 flex min-h-0 flex-1 flex-col overflow-y-auto overscroll-contain px-4 pt-16 pb-8 sm:px-6">
          {/* On narrow screens the brand panel is hidden: name and logo sit above the form. */}
          <div className="flex items-center justify-center gap-3 lg:hidden">
            <span className="flex size-10 items-center justify-center rounded-xl bg-primary text-primary-foreground">
              <Database className="size-5" aria-hidden />
            </span>
            <span className="text-xl font-bold">Jafari Storage</span>
          </div>
          <div className="flex flex-1 items-center justify-center py-6 lg:py-10">
            <form
              className="sh-stagger flex w-full max-w-md flex-col gap-5 rounded-2xl border border-border bg-card p-6 shadow-sm sm:p-8"
              onSubmit={submit}
              noValidate
            >
              <div className="flex flex-col gap-1.5">
                <h1 className="text-2xl font-semibold tracking-tight">{t('signIn.formTitle')}</h1>
                <p className="text-sm text-muted-foreground">
                  {oidc
                    ? tokenForm
                      ? t('signIn.formSubtitleOidc')
                      : t('signIn.formSubtitleOidcOnly')
                    : t('signIn.formSubtitle')}
                </p>
              </div>
              {loginError && (
                <Alert variant="destructive" role="alert" title={t(LOGIN_ERROR[loginError.reason])}>
                  {loginError.detail}
                </Alert>
              )}
              {login?.exchanging && (
                <p role="status" className="text-sm text-muted-foreground">
                  {t('signIn.oidcExchanging')}
                </p>
              )}
              {oidc && (
                <Button
                  type="button"
                  size="xl"
                  variant={tokenForm ? 'outline' : 'default'}
                  className="w-full"
                  disabled={login?.exchanging}
                  onClick={() => window.location.assign(oidc.loginUrl)}
                >
                  <ShieldCheck aria-hidden />
                  {t('signIn.oidcButton', { name: oidc.displayName })}
                </Button>
              )}
              {oidc && tokenForm && (
                <div className="flex items-center gap-3 text-xs text-muted-foreground" aria-hidden>
                  <span className="h-px flex-1 bg-border" />
                  {t('signIn.or')}
                  <span className="h-px flex-1 bg-border" />
                </div>
              )}
              {tokenForm && (
                <TokenFields>
                  <div className="flex flex-col gap-2">
                    <Label htmlFor={inputId}>{t('signIn.tokenLabel')}</Label>
                    <div className="relative">
                      <KeyRound
                        className="pointer-events-none absolute top-1/2 left-3.5 size-4 -translate-y-1/2 text-muted-foreground"
                        aria-hidden
                      />
                      <Input
                        id={inputId}
                        type="password"
                        className="pl-10"
                        autoComplete="current-password"
                        value={token}
                        onChange={(e) => setTokenValue(e.target.value)}
                        aria-invalid={error ? true : undefined}
                        aria-describedby={
                          error
                            ? `${errorId}${error.detail ? ` ${errorId}-detail` : ''} ${hintId}`
                            : hintId
                        }
                        autoFocus={!oidc}
                      />
                    </div>
                    {error?.detail && (
                      <p
                        id={`${errorId}-detail`}
                        className="text-xs break-words text-destructive/80"
                      >
                        {error.detail}
                      </p>
                    )}
                    <p id={hintId} className="text-xs leading-relaxed text-muted-foreground">
                      {rich('signIn.hint', {
                        code: (chunks) => (
                          <code className="font-mono whitespace-nowrap text-foreground">
                            {chunks}
                          </code>
                        ),
                      })}
                    </p>
                    <FieldError id={errorId}>{error && t(error.lead)}</FieldError>
                  </div>
                  <Button type="submit" size="xl" loading={busy} className="w-full">
                    <LogIn aria-hidden />
                    {t('signIn.submit')}
                  </Button>
                </TokenFields>
              )}
            </form>
          </div>
        </div>
      </main>
    </div>
  )
}

/** The admin-token part of the form (a fragment: the form's gap spaces its children). */
function TokenFields({ children }: { children: ReactNode }) {
  return <>{children}</>
}

/**
 * The left half of the sign-in screen (StudentHub's brand panel): product name and logo,
 * what the console is for, and a dot mesh that lights up around the pointer. Hidden below
 * the `lg` breakpoint. The pointer position goes into CSS variables through a ref, so moving
 * the mouse never re-renders React.
 */
function BrandPanel() {
  const { t } = useI18n()
  const ref = useRef<HTMLElement>(null)

  function move(event: PointerEvent<HTMLElement>) {
    const el = ref.current
    if (!el) return
    const rect = el.getBoundingClientRect()
    el.style.setProperty('--mx', `${event.clientX - rect.left}px`)
    el.style.setProperty('--my', `${event.clientY - rect.top}px`)
  }

  function leave() {
    const el = ref.current
    if (!el) return
    el.style.setProperty('--mx', '-9999px')
    el.style.setProperty('--my', '-9999px')
  }

  return (
    <aside
      ref={ref}
      onPointerMove={move}
      onPointerLeave={leave}
      className="relative hidden w-1/2 flex-col justify-between overflow-hidden bg-primary p-10 text-primary-foreground lg:flex"
    >
      <div aria-hidden className="mesh-base pointer-events-none absolute inset-0" />
      <div aria-hidden className="mesh-glow pointer-events-none absolute inset-0" />
      <div aria-hidden className="mesh-halo pointer-events-none absolute inset-0" />
      <div
        aria-hidden
        className="pointer-events-none absolute inset-0 bg-gradient-to-t from-black/25 to-transparent"
      />

      <div className="relative flex items-center gap-3">
        <span className="flex size-10 items-center justify-center rounded-xl bg-white/15 ring-1 ring-white/25">
          <Database className="size-5" aria-hidden />
        </span>
        <div className="flex flex-col leading-tight">
          <span className="text-xl font-bold">Jafari Storage</span>
          <span className="text-sm text-primary-foreground/75">{t('app.adminConsole')}</span>
        </div>
      </div>

      <div className="relative">
        <p className="max-w-lg text-3xl leading-tight font-bold">{t('signIn.brandTitle')}</p>
        <p className="mt-3 max-w-md text-primary-foreground/80">{t('signIn.brandSubtitle')}</p>
      </div>

      <p className="relative text-sm text-primary-foreground/60">
        {t('signIn.copyright', { year: String(new Date().getFullYear()) })}
      </p>
    </aside>
  )
}
