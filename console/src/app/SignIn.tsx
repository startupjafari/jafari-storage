import { useId, useState, type FormEvent } from 'react';
import { Database, KeyRound, LogIn } from 'lucide-react';
import { api } from '../api/endpoints';
import { ApiError, errorMessage } from '../api/client';
import { setToken, signOutReason } from '../api/auth';
import { Button } from '../components/ui/button';
import { Input, Label } from '../components/ui/input';
import { LanguageSwitch, ThemeSwitch } from './Shell';
import { useI18n, type Key } from '../i18n';

/** What went wrong: a translated lead, and the server's own words as detail. */
interface Problem {
  lead: Key;
  detail?: string;
}

export function SignIn() {
  const { t, rich } = useI18n();
  const [token, setTokenValue] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Problem | null>(() =>
    signOutReason() === 'expired' ? { lead: 'signIn.expired' } : null,
  );
  const inputId = useId();
  const errorId = useId();
  const hintId = useId();

  async function submit(event: FormEvent) {
    event.preventDefault();
    const candidate = token.trim();
    if (!candidate) {
      setError({ lead: 'signIn.empty' });
      return;
    }
    setBusy(true);
    setError(null);
    try {
      // Check the token before keeping it.
      await api.info(candidate);
      setToken(candidate);
    } catch (e) {
      if (e instanceof ApiError && e.status === 401) setError({ lead: 'signIn.rejected' });
      else if (e instanceof ApiError && e.code === 'AdminApiDisabled') setError({ lead: 'signIn.apiDisabled', detail: e.message });
      else setError({ lead: 'signIn.failed', detail: errorMessage(e) });
      setBusy(false);
    }
  }

  return (
    <div className="auth-backdrop relative flex min-h-dvh flex-col items-center justify-center overflow-hidden bg-muted/30 px-4 pt-16 pb-10">
      <div className="absolute top-4 right-4 z-10 flex items-center gap-2">
        <LanguageSwitch />
        <ThemeSwitch />
      </div>
      <div className="relative z-10 flex w-full max-w-sm flex-col items-center gap-6 sh-stagger">
        <div className="flex flex-col items-center gap-3 text-center">
          <span className="flex size-12 items-center justify-center rounded-2xl bg-primary text-primary-foreground">
            <Database className="size-6" aria-hidden />
          </span>
          <div className="flex flex-col gap-1">
            <p className="text-lg font-bold">Jafari Storage</p>
            <h1 className="text-2xl font-semibold tracking-tight">{t('app.adminConsole')}</h1>
          </div>
        </div>
        <form
          className="flex w-full flex-col gap-4 rounded-2xl bg-card p-6 ring-1 ring-foreground/10"
          onSubmit={submit}
          noValidate
        >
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
                aria-describedby={error ? `${errorId} ${hintId}` : hintId}
                autoFocus
              />
            </div>
            {error && (
              <p id={errorId} className="flex flex-col gap-0.5 text-sm text-destructive" role="alert">
                <span>{t(error.lead)}</span>
                {error.detail && <span className="text-xs break-words opacity-80">{error.detail}</span>}
              </p>
            )}
            <p id={hintId} className="text-xs leading-relaxed text-muted-foreground">
              {rich('signIn.hint', {
                code: (chunks) => <code className="font-mono break-all text-foreground">{chunks}</code>,
              })}
            </p>
          </div>
          <Button type="submit" size="xl" loading={busy} className="w-full">
            <LogIn aria-hidden />
            {t('signIn.submit')}
          </Button>
        </form>
      </div>
    </div>
  );
}
