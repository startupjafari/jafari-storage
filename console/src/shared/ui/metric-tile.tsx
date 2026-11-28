import { Link } from '@tanstack/react-router'
import type { LucideIcon } from 'lucide-react'
import { ChevronRight } from 'lucide-react'
import { Card, CardContent } from './card'
import { Progress } from './progress'
import { Skeleton } from './skeleton'
import { useCountUp } from '../lib/use-count-up'
import { staggerDelay } from '../lib/motion'
import { cn } from '../lib/utils'

/**
 * Metric tile: an icon in a chip on the left, the number and label on the right.
 *
 * One scale for all of the platform's summaries — the university dashboard, faculty analytics,
 * document overview. Previously each screen built it anew: in some the icon sat above the
 * number and the tile doubled in height, in others the font size differed. Promoted into the
 * system per DESIGN_SYSTEM §17 ("need such an element on a new screen — don't copy it").
 *
 * `tone` colors only the icon chip: the number stays a text token, otherwise the value
 * would start carrying data color. The exception is `valueTone` for a metric that is
 * alarming in itself (attendance below the threshold).
 *
 * `href` makes the tile a link: on operational screens (a dean's "Today" in StudentHub) a
 * counter with no way to the data itself is a dead end. Such a tile must look pressable: a
 * chevron on the right, hover and a focus ring per §8. A tile without `href` doesn't get them —
 * promising a navigation that isn't there is worse than looking modest.
 *
 * `progress` adds a bar under the number — where the metric is a share (performance,
 * attendance, earned credits): "68%" and "68% of 100 with a threshold of 75" read differently.
 */
export function MetricTile({
  icon: Icon,
  tone = 'text-primary',
  label,
  value,
  valueTone,
  hint,
  delta,
  loading,
  href,
  progress,
  progressTone,
  index = 0,
}: {
  icon: LucideIcon
  /** Tone of the icon chip — a text class; the background is taken as `bg-current/10`. */
  tone?: string
  label: string
  value: number | string | null
  /** Tone of the number itself. Plain text by default. */
  valueTone?: string
  /** Explanation under the label: what the number refers to (period, threshold). */
  hint?: string
  /** Change from the previous period. The calling screen decides `good`: more complaints is bad. */
  delta?: { text: string; good: boolean } | null
  loading?: boolean
  /** When set, the tile becomes a link to the section with this data. */
  href?: string
  /** Share 0–100 under the number. `null` — no data yet, no bar will be shown. */
  progress?: number | null
  /** Fill class of the bar: the "good/bad" threshold is known to the calling screen. */
  progressTone?: string
  /** Sequence number in the row — sets the entrance delay, tiles appear in a wave. */
  index?: number
}) {
  // Counting up from zero is for numbers only: "85%" or "12 of 30" can't be counted, and
  // a string value is usually composite, not a single quantity.
  const numeric = typeof value === 'number' ? value : null
  const counted = useCountUp(numeric ?? 0, !Number.isInteger(numeric ?? 0))
  const shown = loading ? null : numeric !== null ? counted : (value ?? '—')

  const tile = (
    <Card
      size="sm"
      style={{ animationDelay: `${staggerDelay(index)}ms` }}
      className={cn(
        'h-full gap-2',
        'animate-in fade-in-0 slide-in-from-bottom-2 fill-mode-both duration-(--motion-large) motion-reduce:animate-none',
        href
          ? // Clickable card (§8): a backdrop on hover. The focus ring is drawn by
            // the wrapping link — it has to be outside, and the card has overflow-hidden.
            'transition-colors group-hover/tile:bg-muted/40'
          : // Non-clickable tile: only a hint on the ring, no lift — it would promise navigation.
            'transition-[box-shadow] hover:ring-ring/50',
      )}
    >
      <CardContent className="flex items-center gap-3">
        <span
          className={cn(
            'flex size-9 shrink-0 items-center justify-center rounded-lg bg-current/10 transition-colors',
            href && 'group-hover/tile:bg-current/20',
            tone,
          )}
        >
          <Icon className="size-4" aria-hidden />
        </span>
        <span className="min-w-0 flex-1">
          <span className="flex items-baseline gap-1.5">
            <span
              className={cn('block text-xl leading-tight font-semibold tabular-nums', valueTone)}
            >
              {loading ? <Skeleton className="h-5 w-10" /> : shown}
            </span>
            {delta && !loading && (
              <span
                className={cn(
                  'shrink-0 text-xs font-medium tabular-nums',
                  delta.good ? 'text-success' : 'text-destructive',
                )}
              >
                {delta.text}
              </span>
            )}
          </span>
          <span className="block truncate text-xs text-muted-foreground">{label}</span>
          {hint && (
            <span className="block truncate text-[0.6875rem] text-muted-foreground">{hint}</span>
          )}
        </span>
        {href && (
          // The chevron is the only static sign of "you can go here": there is no hover on
          // a touch screen, and a counter tile and a link tile would otherwise look the same.
          <ChevronRight
            className="size-4 shrink-0 text-muted-foreground transition-transform group-hover/tile:translate-x-0.5"
            aria-hidden
          />
        )}
      </CardContent>
      {typeof progress === 'number' && !loading && (
        <div className="px-3">
          <Progress
            value={progress}
            aria-label={`${label}: ${String(value ?? '')}`}
            className="h-1.5"
            indicatorClassName={progressTone}
          />
        </div>
      )}
    </Card>
  )
  return href ? (
    <Link
      to={href}
      className="group/tile block h-full rounded-xl outline-none focus-visible:ring-2 focus-visible:ring-ring/40"
    >
      {tile}
    </Link>
  ) : (
    tile
  )
}
