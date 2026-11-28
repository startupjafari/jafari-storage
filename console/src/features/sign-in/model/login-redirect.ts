// The end of an OIDC sign-in. The node sends the browser back to
// `/console/?login=<one-time code>` (or `?loginError=<reason>`); the console
// exchanges the code for a session token, keeps it like the admin token, and
// removes the parameter from the address so it is never reused or shared.

import { useEffect, useRef, useState } from 'react';
import { useRouter } from '@tanstack/react-router';
import { api } from 'shared/api/endpoints';
import { ApiError, errorMessage } from 'shared/api/client';
import { setToken } from 'shared/api/auth';

/** Why an OIDC sign-in did not end in a session. */
export type LoginErrorReason = 'denied' | 'failed' | 'expired' | 'idp';

const REASONS: readonly LoginErrorReason[] = ['denied', 'failed', 'expired', 'idp'];

export interface LoginRedirect {
  /** The code is being exchanged for a session. */
  exchanging: boolean;
  error: { reason: LoginErrorReason; detail?: string } | null;
}

function reasonOf(raw: string): LoginErrorReason {
  return (REASONS as readonly string[]).includes(raw) ? (raw as LoginErrorReason) : 'failed';
}

export function useLoginRedirect(): LoginRedirect {
  const router = useRouter();
  // Read once: the parameters are removed right after.
  const [found] = useState(() => {
    const params = new URLSearchParams(router.history.location.search);
    return { code: params.get('login'), error: params.get('loginError') };
  });
  const [state, setState] = useState<LoginRedirect>(() => ({
    exchanging: Boolean(found.code),
    error: found.error !== null && !found.code ? { reason: reasonOf(found.error) } : null,
  }));
  // A one-time code is exchanged once, also when effects run twice (StrictMode).
  const started = useRef(false);

  useEffect(() => {
    if (started.current || (found.code === null && found.error === null)) return;
    started.current = true;
    const { pathname, search, hash } = router.history.location;
    const params = new URLSearchParams(search);
    params.delete('login');
    params.delete('loginError');
    const rest = params.toString();
    router.history.replace(`${pathname}${rest ? `?${rest}` : ''}${hash}`);

    const code = found.code;
    if (!code) return;
    api
      .createSession(code)
      .then((session) => {
        setState({ exchanging: false, error: null });
        setToken(session.token);
      })
      .catch((e: unknown) => {
        const expired = e instanceof ApiError && e.code === 'InvalidLoginCode';
        setState({
          exchanging: false,
          error: expired ? { reason: 'expired' } : { reason: 'failed', detail: errorMessage(e) },
        });
      });
  }, [found, router]);

  return state;
}
