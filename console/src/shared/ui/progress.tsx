import { cn } from 'shared/lib/utils';

/**
 * A share of a whole (disk used, quota used, hit rate). `value` is 0..100.
 * Rendered as a `meter`: it reports a level, not the progress of a task.
 */
export function Progress({
  value,
  label,
  className,
  indicatorClassName,
}: {
  value: number | null;
  label: string;
  className?: string;
  indicatorClassName?: string;
}) {
  const pct = value === null ? 0 : Math.max(0, Math.min(100, value));
  return (
    <div
      role="meter"
      aria-label={label}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={value === null ? undefined : Math.round(pct)}
      className={cn('relative h-2 w-full overflow-hidden rounded-full bg-muted', className)}
    >
      <div
        className={cn(
          'h-full w-full rounded-full bg-primary transition-transform duration-(--motion-large)',
          indicatorClassName,
        )}
        style={{ transform: `translateX(-${100 - pct}%)` }}
      />
    </div>
  );
}

/** Tone for a "used" share: calm below 75 %, warning from 75 %, alarm from 90 %. */
export function usageTone(pct: number | null): string {
  if (pct === null) return 'bg-muted-foreground/40';
  if (pct >= 90) return 'bg-destructive';
  if (pct >= 75) return 'bg-warning';
  return 'bg-primary';
}
