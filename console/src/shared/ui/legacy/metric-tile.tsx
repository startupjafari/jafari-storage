import type { ReactNode } from 'react'
import { Link } from '@tanstack/react-router'
import { ChevronRight, type LucideIcon } from 'lucide-react'
import { cn } from 'shared/lib/utils'
import { Card, CardContent } from './card'
import { Progress } from './progress'
import { Skeleton } from './skeleton'

/**
 * A figure in a summary (StudentHub MetricTile): icon chip, number, label,
 * an optional hint and share bar. With `to` it is a link to the data behind
 * the number and shows a chevron.
 */
export function MetricTile({
  icon: Icon,
  tone = 'text-primary',
  label,
  value,
  valueTone,
  hint,
  loading,
  to,
  progress,
  progressTone,
  badge,
}: {
  icon: LucideIcon
  /** Text class for the icon chip; the chip background is `bg-current/10`. */
  tone?: string
  label: string
  value: ReactNode
  valueTone?: string
  hint?: ReactNode
  loading?: boolean
  to?: string
  /** Share 0..100 under the number. */
  progress?: number | null
  progressTone?: string
  badge?: ReactNode
}) {
  const tile = (
    <Card
      size="sm"
      className={cn(
        'h-full gap-2',
        to ? 'group-hover/tile:bg-muted/40' : 'transition-[box-shadow] hover:ring-ring/50',
      )}
    >
      <CardContent className="flex items-center gap-3">
        <span
          className={cn(
            'flex size-9 shrink-0 items-center justify-center rounded-lg bg-current/10',
            tone,
          )}
        >
          <Icon className="size-4" aria-hidden />
        </span>
        <span className="min-w-0 flex-1">
          <span className="flex min-w-0 items-center gap-2">
            <span
              className={cn(
                'block truncate text-xl leading-tight font-semibold tabular-nums',
                valueTone,
              )}
            >
              {loading ? <Skeleton className="my-0.5 h-5 w-16" /> : value}
            </span>
            {!loading && badge}
          </span>
          <span className="block truncate text-xs text-muted-foreground" title={label}>
            {label}
          </span>
        </span>
        {to && (
          <ChevronRight
            className="size-4 shrink-0 text-muted-foreground transition-transform group-hover/tile:translate-x-0.5"
            aria-hidden
          />
        )}
      </CardContent>
      {(hint || typeof progress === 'number') && !loading && (
        <div className="flex flex-col gap-1.5 px-3">
          {typeof progress === 'number' && (
            <Progress
              value={progress}
              label={label}
              className="h-1.5"
              indicatorClassName={progressTone}
            />
          )}
          {hint && (
            <span className="block text-[0.6875rem] leading-snug text-muted-foreground">
              {hint}
            </span>
          )}
        </div>
      )}
    </Card>
  )
  return to ? (
    <Link
      to={to}
      className="group/tile block h-full rounded-xl outline-none focus-visible:ring-2 focus-visible:ring-ring/40"
    >
      {tile}
    </Link>
  ) : (
    tile
  )
}
