import { useEffect, useState, type ReactNode } from 'react';
import { Link, useRouterState } from '@tanstack/react-router';
import { useQuery } from '@tanstack/react-query';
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
  X,
  Zap,
  type LucideIcon,
} from 'lucide-react';
import { api, keys } from '../api/endpoints';
import { signOut } from '../api/auth';
import { useTheme, type ThemeChoice } from '../lib/theme';
import { cn } from '../lib/utils';
import { Button } from '../components/ui/button';
import { Sheet, SheetClose, SheetContent } from '../components/ui/sheet';
import { Tooltip, TooltipContent, TooltipTrigger } from '../components/ui/tooltip';

interface NavItem {
  to: string;
  label: string;
  icon: LucideIcon;
  exact?: boolean;
}

const NAV: { group?: string; items: NavItem[] }[] = [
  { items: [{ to: '/', label: 'Overview', icon: LayoutDashboard, exact: true }] },
  {
    group: 'Data',
    items: [
      { to: '/buckets', label: 'Buckets', icon: Boxes },
      { to: '/search', label: 'Search', icon: Search },
      { to: '/intents', label: 'Intents & jobs', icon: ListChecks },
    ],
  },
  {
    group: 'Access & security',
    items: [
      { to: '/access-keys', label: 'Access keys', icon: KeyRound },
      { to: '/encryption', label: 'Encryption', icon: ShieldCheck },
      { to: '/audit', label: 'Audit log', icon: ScrollText },
    ],
  },
  {
    group: 'Placement',
    items: [
      { to: '/cluster', label: 'Cluster', icon: Network },
      { to: '/backends', label: 'Backends', icon: Cloud },
      { to: '/migrations', label: 'Migrations', icon: ArrowRightLeft },
      { to: '/cache', label: 'Smart Cache', icon: Zap },
    ],
  },
];

const THEMES: { value: ThemeChoice; label: string; icon: LucideIcon }[] = [
  { value: 'light', label: 'Light theme', icon: Sun },
  { value: 'dark', label: 'Dark theme', icon: Moon },
  { value: 'system', label: 'System theme', icon: Monitor },
];

function Brand() {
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
        <span className="truncate text-xs leading-tight text-muted-foreground">Admin console</span>
      </span>
    </Link>
  );
}

export function ThemeSwitch() {
  const { choice, setChoice } = useTheme();
  return (
    <div role="group" aria-label="Theme" className="flex items-center gap-0.5 rounded-xl border border-border bg-muted/50 p-0.5">
      {THEMES.map((t) => (
        <Tooltip key={t.value}>
          <TooltipTrigger asChild>
            <button
              type="button"
              aria-label={t.label}
              aria-pressed={choice === t.value}
              onClick={() => setChoice(t.value)}
              className={cn(
                'flex size-7 items-center justify-center rounded-lg outline-none focus-visible:ring-4 focus-visible:ring-ring/20',
                choice === t.value
                  ? 'bg-background text-foreground shadow-sm'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              <t.icon className="size-3.5" aria-hidden />
            </button>
          </TooltipTrigger>
          <TooltipContent>{t.label}</TooltipContent>
        </Tooltip>
      ))}
    </div>
  );
}

function NodeChip() {
  const info = useQuery({ queryKey: keys.info, queryFn: () => api.info(), staleTime: 30_000 });
  if (!info.data) return null;
  const i = info.data;
  return (
    <div className="flex min-w-0 items-center gap-2 px-1 text-xs text-muted-foreground" title={`Started ${i.startedAt}`}>
      <span className="size-2 shrink-0 rounded-full bg-success" aria-hidden />
      <span className="truncate">
        <span className="sr-only">Node online: </span>v{i.version} · {i.mode} · {i.region}
      </span>
    </div>
  );
}

function SidebarBody({ inSheet = false }: { inSheet?: boolean }) {
  return (
    <>
      <div className="flex h-16 shrink-0 items-center justify-between gap-2 px-5">
        <Brand />
        {inSheet && (
          <SheetClose asChild>
            <Button variant="ghost" size="md" icon aria-label="Close navigation" className="-mr-2">
              <X className="size-5" aria-hidden />
            </Button>
          </SheetClose>
        )}
      </div>
      <nav aria-label="Main" className="flex flex-1 flex-col gap-1 overflow-y-auto px-3 pb-3">
        {NAV.map((section) => (
          <div key={section.group ?? 'top'} className="flex flex-col gap-0.5">
            {section.group && (
              <p className="px-3 pt-4 pb-1 text-[0.6875rem] font-semibold tracking-wide text-muted-foreground/80 uppercase">
                {section.group}
              </p>
            )}
            {section.items.map((item) => (
              <Link
                key={item.to}
                to={item.to}
                activeOptions={{ exact: item.exact ?? false }}
                activeProps={{ className: 'bg-primary/10 text-primary', 'aria-current': 'page' }}
                inactiveProps={{ className: 'text-muted-foreground hover:bg-muted hover:text-foreground' }}
                className="flex items-center gap-3 rounded-xl px-3 py-2 text-sm font-medium outline-none focus-visible:ring-4 focus-visible:ring-ring/20"
              >
                <item.icon className="size-[1.125rem] shrink-0" aria-hidden />
                <span className="min-w-0 flex-1 truncate">{item.label}</span>
              </Link>
            ))}
          </div>
        ))}
      </nav>
      <div className="flex shrink-0 flex-col gap-3 border-t border-sidebar-border px-4 py-3">
        <NodeChip />
        <div className="flex items-center justify-between gap-2">
          <ThemeSwitch />
          <Button variant="ghost" size="sm" onClick={() => signOut('manual')}>
            <LogOut aria-hidden />
            Sign out
          </Button>
        </div>
      </div>
    </>
  );
}

/**
 * App shell (StudentHub AppShell): a full-height sidebar on the sidebar
 * surface from `lg`; below that, a slim top bar and the same sidebar in a
 * sheet. The sidebar is sticky at the viewport's height, so its background
 * always spans the page however long the content is.
 */
export function Shell({ children }: { children: ReactNode }) {
  const [menuOpen, setMenuOpen] = useState(false);
  const pathname = useRouterState({ select: (s) => s.location.pathname });

  // Close the mobile menu after navigating.
  useEffect(() => setMenuOpen(false), [pathname]);

  return (
    <div className="flex min-h-dvh w-full bg-muted/30">
      <a
        href="#main"
        className="sr-only z-[400] rounded-xl bg-primary px-4 py-2 text-sm font-medium text-primary-foreground focus:not-sr-only focus:fixed focus:top-3 focus:left-3"
      >
        Skip to content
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
            aria-label="Open navigation"
            aria-expanded={menuOpen}
            onClick={() => setMenuOpen(true)}
          >
            <Menu className="size-5" aria-hidden />
          </Button>
          <Brand />
        </header>
        <main id="main" tabIndex={-1} className="flex min-w-0 flex-1 flex-col p-4 outline-none md:p-6">
          {children}
        </main>
      </div>
      <Sheet open={menuOpen} onOpenChange={setMenuOpen}>
        <SheetContent
          title="Navigation"
          onOpenAutoFocus={(e) => {
            // Start on the current page's link rather than the first control.
            const current = (e.currentTarget as HTMLElement | null)?.querySelector<HTMLElement>('[aria-current="page"]');
            if (current) {
              e.preventDefault();
              current.focus();
            }
          }}
        >
          <SidebarBody inSheet />
        </SheetContent>
      </Sheet>
    </div>
  );
}
