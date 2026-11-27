import { useEffect, useState, type ReactNode } from 'react';
import { Link, useRouterState } from '@tanstack/react-router';
import { useQuery } from '@tanstack/react-query';
import { api, keys } from '../api/endpoints';
import { signOut } from '../api/auth';
import { applyTheme, loadTheme, nextTheme, type ThemeChoice } from '../lib/theme';

const NAV: { to: string; label: string; exact?: boolean }[] = [
  { to: '/', label: 'Overview', exact: true },
  { to: '/buckets', label: 'Buckets' },
  { to: '/access-keys', label: 'Access keys' },
  { to: '/intents', label: 'Intents & jobs' },
  { to: '/audit', label: 'Audit log' },
  { to: '/encryption', label: 'Encryption' },
  { to: '/cluster', label: 'Cluster' },
  { to: '/backends', label: 'Backends' },
  { to: '/migrations', label: 'Migrations' },
  { to: '/search', label: 'Search' },
  { to: '/cache', label: 'Cache' },
];

const THEME_LABEL: Record<ThemeChoice, string> = {
  system: 'Theme: system',
  light: 'Theme: light',
  dark: 'Theme: dark',
};

export function Shell({ children }: { children: ReactNode }) {
  const [menuOpen, setMenuOpen] = useState(false);
  const [theme, setTheme] = useState<ThemeChoice>(() => loadTheme());
  const pathname = useRouterState({ select: (s) => s.location.pathname });
  const info = useQuery({ queryKey: keys.info, queryFn: () => api.info(), staleTime: 30_000 });

  // Close the mobile menu after navigating.
  useEffect(() => setMenuOpen(false), [pathname]);

  return (
    <div className="shell">
      <a className="skip-link" href="#main">
        Skip to content
      </a>
      <header className="topbar">
        <button
          type="button"
          className="icon-button menu-button"
          aria-expanded={menuOpen}
          aria-controls="sidebar"
          aria-label={menuOpen ? 'Close navigation' : 'Open navigation'}
          onClick={() => setMenuOpen((o) => !o)}
        >
          <span aria-hidden="true">☰</span>
        </button>
        <Link to="/" className="brand">
          <span className="brand-mark" aria-hidden="true" />
          Jafari Storage
        </Link>
        {info.data && (
          <span className="node-chip" title={`started ${info.data.startedAt}`}>
            v{info.data.version} · {info.data.mode} · {info.data.region}
          </span>
        )}
        <div className="topbar-actions">
          <button
            type="button"
            className="button button-small button-ghost"
            onClick={() => {
              const next = nextTheme(theme);
              applyTheme(next);
              setTheme(next);
            }}
            aria-label={`${THEME_LABEL[theme]}. Switch theme`}
          >
            {theme === 'dark' ? '☾' : theme === 'light' ? '☀' : '◐'}
            <span className="hide-sm"> {theme}</span>
          </button>
          <button type="button" className="button button-small" onClick={() => signOut('manual')}>
            Sign out
          </button>
        </div>
      </header>
      <nav id="sidebar" className={`sidebar${menuOpen ? ' open' : ''}`} aria-label="Main">
        <ul>
          {NAV.map((item) => (
            <li key={item.to}>
              <Link
                to={item.to}
                activeOptions={{ exact: item.exact ?? false }}
                activeProps={{ className: 'active', 'aria-current': 'page' }}
              >
                {item.label}
              </Link>
            </li>
          ))}
        </ul>
      </nav>
      {menuOpen && <div className="sidebar-scrim" onClick={() => setMenuOpen(false)} aria-hidden="true" />}
      <main id="main" className="main" tabIndex={-1}>
        {children}
      </main>
    </div>
  );
}
