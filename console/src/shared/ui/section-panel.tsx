import type { ReactNode } from 'react'
import { Card } from './card'
import { cn } from '../lib/utils'

/**
 * Section panel: a header with a title and an explanation, content below it.
 *
 * `subtitle` is required on purpose. A summary panel shows an aggregate, and without a
 * "why is this here" line the reader sees numbers but doesn't know what decision to make
 * from them. One sentence in the header is cheaper than any documentation.
 *
 * `gap-0 py-0` on the card: the content draws its own padding, otherwise there is an extra
 * strip between the header line and the chart.
 */
export function SectionPanel({
  title,
  subtitle,
  actions,
  bodyClassName,
  className,
  children,
}: {
  title: ReactNode
  subtitle: ReactNode
  /** Controls on the right of the header: a period switcher, an "all" link. */
  actions?: ReactNode
  bodyClassName?: string
  className?: string
  children: ReactNode
}) {
  return (
    <Card className={cn('gap-0 py-0', className)}>
      <div className="flex items-start gap-3 border-b border-border px-4 py-3">
        <div className="min-w-0 flex-1">
          <p className="text-sm font-semibold">{title}</p>
          <p className="text-xs text-muted-foreground">{subtitle}</p>
        </div>
        {actions}
      </div>
      <div className={cn('px-4 py-3', bodyClassName)}>{children}</div>
    </Card>
  )
}
