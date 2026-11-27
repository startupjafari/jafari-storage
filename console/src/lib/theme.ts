// Light/dark theme: follows the system unless the user picks one. The
// choice is a per-browser convenience kept in localStorage. The resolved
// theme is the `.dark` / `.light` class on <html> (styles.css).

import { useSyncExternalStore } from 'react';

export type ThemeChoice = 'system' | 'light' | 'dark';
export type ResolvedTheme = 'light' | 'dark';

const KEY = 'jafari.console.theme';
const QUERY = '(prefers-color-scheme: dark)';

export function loadTheme(): ThemeChoice {
  try {
    const value = window.localStorage.getItem(KEY);
    if (value === 'light' || value === 'dark') return value;
  } catch {
    // ignore
  }
  return 'system';
}

function systemDark(): boolean {
  return typeof window.matchMedia === 'function' && window.matchMedia(QUERY).matches;
}

export function resolveTheme(choice: ThemeChoice): ResolvedTheme {
  if (choice === 'system') return systemDark() ? 'dark' : 'light';
  return choice;
}

let current: ThemeChoice = 'system';
const listeners = new Set<() => void>();
let watching = false;

function paint(): void {
  const resolved = resolveTheme(current);
  const root = document.documentElement;
  root.classList.toggle('dark', resolved === 'dark');
  root.classList.toggle('light', resolved === 'light');
}

export function applyTheme(choice: ThemeChoice): void {
  current = choice;
  paint();
  try {
    if (choice === 'system') window.localStorage.removeItem(KEY);
    else window.localStorage.setItem(KEY, choice);
  } catch {
    // ignore
  }
  if (!watching && typeof window.matchMedia === 'function') {
    watching = true;
    // Follow the system while the choice is "system".
    window.matchMedia(QUERY).addEventListener('change', () => {
      if (current === 'system') {
        paint();
        for (const l of listeners) l();
      }
    });
  }
  for (const l of listeners) l();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** The chosen and the resolved theme, and a setter. */
export function useTheme(): { choice: ThemeChoice; resolved: ResolvedTheme; setChoice: (c: ThemeChoice) => void } {
  const choice = useSyncExternalStore(subscribe, () => current, () => current);
  const resolved = useSyncExternalStore(
    subscribe,
    () => resolveTheme(current),
    () => 'light' as const,
  );
  return { choice, resolved, setChoice: applyTheme };
}
