import type { ReactNode } from 'react'
import { Link } from '@tanstack/react-router'
import { ArrowLeft } from 'lucide-react'
import { cn } from 'shared/lib/utils'
import { buttonVariants } from './button'
import { CONTROL_SQUARE } from './control-size'

/**
 * The header of every page (StudentHub PageHeader): a band on the sidebar
 * surface, flush with the sidebar and the top of the content area. Left: an
 * accent bar, the title and one line saying what the page is for. Right: the
 * page's actions, the primary one last.
 */
export function PageHeader({
  title,
  subtitle,
  actions,
  back,
  className,
}: {
  title: ReactNode
  subtitle?: ReactNode
  actions?: ReactNode
  /** A link back to the parent page (nested pages). */
  back?: { to: string; label: string }
  className?: string
}) {
  return (
    <header
      className={cn(
        '-mx-4 -mt-4 flex flex-wrap items-center gap-x-4 gap-y-3 border-b border-border bg-sidebar px-4 py-3 md:-mx-6 md:-mt-6 md:px-6',
        className,
      )}
    >
      {back && (
        <Link
          to={back.to}
          aria-label={back.label}
          title={back.label}
          className={cn(
            buttonVariants({ variant: 'ghost', size: 'sm' }),
            CONTROL_SQUARE.sm,
            '-ml-1.5 shrink-0',
          )}
        >
          <ArrowLeft className="size-5" aria-hidden />
        </Link>
      )}
      <div className="flex min-w-0 flex-1 items-center gap-3">
        <span className="h-8 w-1 shrink-0 self-stretch rounded-full bg-primary" aria-hidden />
        <div className="min-w-0">
          <h1
            className="truncate text-lg leading-tight font-bold"
            title={typeof title === 'string' ? title : undefined}
          >
            {title}
          </h1>
          {subtitle && (
            <p className="mt-0.5 text-xs leading-snug text-muted-foreground">{subtitle}</p>
          )}
        </div>
      </div>
      {actions && (
        <div className="ml-auto flex max-w-full shrink-0 flex-wrap items-center justify-end gap-2">
          {actions}
        </div>
      )}
    </header>
  )
}

/** The frame of a page: header first, sections below, 16 px apart. */
export function Page({ children, className }: { children: ReactNode; className?: string }) {
  return (
    <div className={cn('flex w-full min-w-0 flex-1 flex-col gap-4', className)}>{children}</div>
  )
}
