import { useId, useState, type FormEvent } from 'react';
import { api } from '../api/endpoints';
import { ApiError, errorMessage } from '../api/client';
import { setToken, signOutReason } from '../api/auth';

export function SignIn() {
  const [token, setTokenValue] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(() =>
    signOutReason() === 'expired' ? 'Your session ended: the token was rejected. Sign in again.' : null,
  );
  const inputId = useId();
  const errorId = useId();

  async function submit(event: FormEvent) {
    event.preventDefault();
    const candidate = token.trim();
    if (!candidate) {
      setError('Enter the admin token.');
      return;
    }
    setBusy(true);
    setError(null);
    try {
      // Check the token before keeping it.
      await api.info(candidate);
      setToken(candidate);
    } catch (e) {
      if (e instanceof ApiError && e.status === 401) setError('This token was not accepted.');
      else if (e instanceof ApiError && e.code === 'AdminApiDisabled') setError(e.message);
      else setError(errorMessage(e));
      setBusy(false);
    }
  }

  return (
    <div className="signin">
      <form className="card signin-card" onSubmit={submit} noValidate>
        <div className="brand brand-large">
          <span className="brand-mark" aria-hidden="true" />
          Jafari Storage
        </div>
        <h1>Admin console</h1>
        <p className="muted">
          Sign in with the node&apos;s admin token (<code>JAFARI_ADMIN__TOKEN</code>). It is kept only in this
          tab&apos;s session storage.
        </p>
        <div className="field">
          <label htmlFor={inputId}>Admin token</label>
          <input
            id={inputId}
            type="password"
            autoComplete="current-password"
            value={token}
            onChange={(e) => setTokenValue(e.target.value)}
            aria-invalid={error ? true : undefined}
            aria-describedby={error ? errorId : undefined}
            autoFocus
          />
        </div>
        {error && (
          <p id={errorId} className="form-error" role="alert">
            {error}
          </p>
        )}
        <button type="submit" className="button button-primary button-block" disabled={busy}>
          {busy ? 'Checking…' : 'Sign in'}
        </button>
      </form>
    </div>
  );
}
