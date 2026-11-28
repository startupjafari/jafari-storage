import { useEffect, useState } from 'react'
import { Link, useRouter } from '@tanstack/react-router'
import { BRAND_NAME, BrandIcon } from 'shared/config/brand'
import { useI18n } from 'shared/i18n'
import { ArrowLeft, Home, RotateCcw, type LucideIcon } from 'lucide-react'
import { Button, buttonVariants } from './button'
import { cn } from '../lib/utils'

export interface StatusScreenProps {
  // HTTP code (403/404/…). Optional — for an error boundary only the icon is shown.
  code?: string
  title: string
  description?: string
  icon: LucideIcon
  showHome?: boolean
  showBack?: boolean
  onRetry?: () => void
  /**
   * A technical incident marker (the error digest) — it is quoted to support. Separate from
   * `description`: that explains to a person what happened, while this is for whoever will fix it.
   */
  detail?: { label: string; value: string }
  /**
   * An extra way out instead of a dead end: e.g. "enter the room code manually" on a "QR not found"
   * screen.
   */
  action?: { href: string; label: string; icon?: LucideIcon }
}

// A unified system status screen (403/404/offline/error). Takes all the allotted space
// entirely — a single panel across the full width and height, without a business-card in the middle
// of emptiness.
//
// The screen takes its height from the place where it is rendered, not from the window (class
// `.status-screen`, globals.css): as a standalone page — the window height, inside the app shell —
// the free height of `main`. It used to have `min-h-dvh` here, and inside the shell the screen
// ended up taller than the available area by exactly its padding — an extra scroll appeared.
//
// The product label is needed only outside the shell: next to the sidebar it would duplicate
// the logo in the header. The same CSS hook hides it.
//
// The large code is the only exception on font size (§3: `text-3xl`+ only here). It
// says what happened faster than any heading, and so comes first.
export function StatusScreen({
  code,
  title,
  description,
  icon: Icon,
  showHome = true,
  showBack = false,
  onRetry,
  detail,
  action,
}: StatusScreenProps) {
  const { t } = useI18n()
  const router = useRouter()
  // A page opened by a direct link (bookmark, link from a chat or email) can't go
  // back: the tab has no history, and the button did nothing. We only find out
  // in the browser — we don't show the button before mounting, so the markup matches the server's.
  const [canGoBack, setCanGoBack] = useState(false)
  useEffect(() => {
    setCanGoBack(window.history.length > 1)
  }, [])

  return (
    <div className="status-screen relative flex w-full flex-1 flex-col overflow-hidden bg-muted/30">
      {/* Decorative backdrop: a dot grid and a soft glow in the brand tone.
          Both layers are pseudo-elements of a class from globals.css, so media queries can turn
          them off (reduced-transparency / contrast: more), rather than a condition in React. */}
      <div className="status-backdrop pointer-events-none absolute inset-0" aria-hidden />

      {/* The same logo as in the sidebar header (ProductSwitcher): an `size-6` icon and
          `text-lg font-bold`. The status screen is shown outside the shell, with nothing next to it
          to compare against — a reduced label read as another site, not as the same
          system. There is no expandable product switcher here: nothing to choose. */}
      <div className="status-brand relative flex items-center gap-2 px-6 pt-6">
        <BrandIcon className="size-6 shrink-0 text-primary" aria-hidden />
        <span className="text-lg font-bold">{BRAND_NAME}</span>
      </div>

      {/* Content centered in the free space: the panel is stretched, while the readable column
          stays narrow — a line across the full width of a monitor is unreadable. */}
      <div className="status-in relative flex min-h-0 flex-1 flex-col items-center justify-center gap-6 px-6 py-10 text-center">
        {/* The icon in a halo of concentric rings: on an empty panel a lone chip
            got lost, while the rings set the center of the composition. */}
        <div className="relative flex items-center justify-center">
          <span
            className="status-halo absolute size-44 rounded-full bg-primary/[0.07]"
            aria-hidden
          />
          <span className="absolute size-28 rounded-full bg-primary/10" aria-hidden />
          <span className="relative flex size-20 items-center justify-center rounded-2xl bg-primary/15 text-primary ring-1 ring-primary/20">
            <Icon className="size-10" aria-hidden />
          </span>
        </div>

        {code && (
          // A single large number — in proportional figures (§3), not tabular.
          <span className="bg-gradient-to-b from-primary to-primary/45 bg-clip-text text-6xl leading-none font-bold tracking-tight text-transparent sm:text-7xl">
            {code}
          </span>
        )}

        <div className="flex max-w-md flex-col items-center gap-2">
          <h1 className="text-2xl font-semibold tracking-tight text-balance text-foreground">
            {title}
          </h1>
          {description && (
            <p className="text-sm leading-relaxed text-pretty text-muted-foreground">
              {description}
            </p>
          )}
        </div>

        {detail && (
          <p className="inline-flex max-w-full items-center gap-1.5 rounded-lg bg-muted px-2 py-1 text-xs text-muted-foreground">
            <span className="shrink-0">{detail.label}</span>
            {/* The value is selectable: it gets copied into a support request. */}
            <code className="min-w-0 truncate font-mono text-foreground/80 select-all">
              {detail.value}
            </code>
          </p>
        )}

        <div className="flex w-full max-w-sm flex-col gap-2 sm:w-auto sm:flex-row sm:justify-center">
          {onRetry && (
            <Button onClick={onRetry}>
              <RotateCcw className="size-4" aria-hidden />
              {t('ui.retry')}
            </Button>
          )}
          {showHome && (
            <Link
              to="/"
              className={cn(buttonVariants({ variant: onRetry ? 'outline' : 'default' }))}
            >
              <Home className="size-4" aria-hidden />
              {t('ui.goHome')}
            </Link>
          )}
          {showBack && canGoBack && (
            <Button variant="outline" onClick={() => router.history.back()}>
              <ArrowLeft className="size-4" aria-hidden />
              {t('ui.goBack')}
            </Button>
          )}
          {action && (
            <Link to={action.href} className={cn(buttonVariants({ variant: 'outline' }))}>
              {action.icon && <action.icon className="size-4" aria-hidden />}
              {action.label}
            </Link>
          )}
        </div>
      </div>
    </div>
  )
}
