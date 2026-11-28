import type { ReactNode } from 'react'
import { cn } from 'shared/lib/utils'

/**
 * A titled section: a header with the title and a one-line explanation (why
 * it is here, what to decide from it), the content below. The subtitle is
 * required on purpose.
 */
export function SectionPanel({
  title,
  subtitle,
  actions,
  icon,
  bodyClassName,
  className,
  children,
  flush = false,
  actionsInline = false,
  id,
}: {
  title: ReactNode
  subtitle: ReactNode
  actions?: ReactNode
  icon?: ReactNode
  bodyClassName?: string
  className?: string
  children: ReactNode
  /** No padding around the body: tables and lists that reach the edges. */
  flush?: boolean
  /** Keep small actions (an icon button) beside the title on phones too. */
  actionsInline?: boolean
  id?: string
}) {
  return (
    <section
      id={id}
      className={cn(
        'flex min-w-0 flex-col overflow-hidden rounded-xl bg-card text-sm text-card-foreground ring-1 ring-foreground/10',
        className,
      )}
    >
      <div
        className={cn(
          'flex items-start gap-x-3 gap-y-2 border-b border-border px-4 py-3',
          actionsInline ? 'flex-nowrap' : 'flex-wrap sm:flex-nowrap',
        )}
      >
        {icon && (
          <span className="flex size-8 shrink-0 items-center justify-center rounded-lg bg-primary/10 text-primary [&_svg]:size-4">
            {icon}
          </span>
        )}
        <div className="min-w-0 flex-1 basis-56 sm:basis-0">
          <h2 className="text-sm font-semibold">{title}</h2>
          <p className="text-xs text-muted-foreground">{subtitle}</p>
        </div>
        {actions && <div className="flex shrink-0 flex-wrap items-center gap-2">{actions}</div>}
      </div>
      <div
        className={cn(
          flush ? 'flex min-w-0 flex-1 flex-col' : 'flex min-w-0 flex-1 flex-col gap-3 px-4 py-3',
          bodyClassName,
        )}
      >
        {children}
      </div>
    </section>
  )
}
