// The admin token lives in sessionStorage only: it is gone when the tab
// closes and is never written anywhere else.

const KEY = 'jafari.admin.token';

export type SignOutReason = 'manual' | 'expired';

type Listener = () => void;
const listeners = new Set<Listener>();
let lastReason: SignOutReason | null = null;

function storage(): Storage | null {
  try {
    return window.sessionStorage;
  } catch {
    return null;
  }
}

export function getToken(): string | null {
  try {
    return storage()?.getItem(KEY) ?? null;
  } catch {
    return null;
  }
}

export function setToken(token: string): void {
  try {
    storage()?.setItem(KEY, token);
  } catch {
    // Storage blocked: the session lasts until reload.
  }
  memoryToken = token;
  lastReason = null;
  emit();
}

export function signOut(reason: SignOutReason = 'manual'): void {
  try {
    storage()?.removeItem(KEY);
  } catch {
    // ignore
  }
  memoryToken = null;
  lastReason = reason;
  emit();
}

/** Why the user was last signed out (shown on the sign-in screen). */
export function signOutReason(): SignOutReason | null {
  return lastReason;
}

// Fallback when sessionStorage is unavailable (private modes, sandboxes).
let memoryToken: string | null = null;

export function currentToken(): string | null {
  return getToken() ?? memoryToken;
}

export function subscribe(listener: Listener): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function emit(): void {
  for (const listener of listeners) listener();
}
