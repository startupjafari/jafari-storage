import { useEffect, useState, type ReactNode } from 'react'
import { Check, Copy, Lightbulb } from 'lucide-react'
import { Button } from './button'
import { formatBytes, formatDateTime, formatRelative } from 'shared/lib/format'
import { cn } from 'shared/lib/utils'
import { useI18n } from 'shared/i18n'

// Console data display (no StudentHub counterpart: an object store shows bytes, ids, JSON
// and facts that StudentHub never does). Built from the same tokens and type scale.

/** Re-renders every `ms` so relative times stay fresh. */
export function useNow(ms = 15000): Date {
  const [now, setNow] = useState(() => new Date())
  useEffect(() => {
    const id = window.setInterval(() => setNow(new Date()), ms)
    return () => window.clearInterval(id)
  }, [ms])
  return now
}

export function RelativeTime({
  iso,
  className,
}: {
  iso: string | null | undefined
  className?: string
}) {
  const now = useNow()
  const { t, locale } = useI18n()
  if (!iso) return <span className="text-muted-foreground">{t('common.never')}</span>
  return (
    <time
      dateTime={iso}
      title={formatDateTime(iso, locale)}
      className={cn('whitespace-nowrap', className)}
    >
      {formatRelative(iso, now, locale)}
    </time>
  )
}

export function Bytes({ value }: { value: number | null | undefined }) {
  const { t, locale } = useI18n()
  return (
    <span
      className="whitespace-nowrap tabular-nums"
      title={value === null || value === undefined ? undefined : t('units.bytes', { count: value })}
    >
      {formatBytes(value, locale)}
    </span>
  )
}

/** An identifier, a key or a path: monospace on a muted chip. */
export function Code({ children, className }: { children: ReactNode; className?: string }) {
  return (
    <code
      className={cn(
        'rounded-md bg-muted px-1.5 py-0.5 font-mono text-[0.8em] break-all text-foreground',
        className,
      )}
    >
      {children}
    </code>
  )
}

/** "None" in a cell: a word, not a dash a screen reader skips. */
export function None({ children }: { children?: ReactNode }) {
  const { t } = useI18n()
  return <span className="text-muted-foreground">{children ?? t('common.none')}</span>
}

export function CopyButton({ text, label }: { text: string; label?: string }) {
  const { t } = useI18n()
  const [copied, setCopied] = useState(false)
  return (
    <Button
      variant="outline"
      size="sm"
      onClick={async () => {
        try {
          await navigator.clipboard.writeText(text)
          setCopied(true)
          window.setTimeout(() => setCopied(false), 2000)
        } catch {
          setCopied(false)
        }
      }}
    >
      {copied ? <Check aria-hidden className="text-success" /> : <Copy aria-hidden />}
      {copied ? t('common.copied') : (label ?? t('common.copy'))}
    </Button>
  )
}

export function JsonBlock({ value, className }: { value: unknown; className?: string }) {
  return (
    <pre
      className={cn(
        'max-h-[28rem] overflow-auto rounded-xl bg-muted/60 p-3 font-mono text-xs leading-relaxed text-foreground',
        className,
      )}
    >
      {JSON.stringify(value, null, 2)}
    </pre>
  )
}

/** Label/value rows, like a settings panel. */
export function Facts({ items, className }: { items: [string, ReactNode][]; className?: string }) {
  return (
    <dl className={cn('flex flex-col', className)}>
      {items.map(([k, v]) => (
        <div
          key={k}
          className="flex items-baseline justify-between gap-4 border-b border-border py-1.5 last:border-b-0"
        >
          <dt className="max-w-[55%] shrink-0 text-muted-foreground">{k}</dt>
          <dd className="min-w-0 text-right break-words">{v}</dd>
        </div>
      ))}
    </dl>
  )
}

/** A short explanation of a concept that is not obvious (what it is, why it matters). */
export function Hint({
  title,
  children,
  className,
}: {
  title?: ReactNode
  children: ReactNode
  className?: string
}) {
  return (
    <div
      className={cn(
        'flex items-start gap-2.5 rounded-xl bg-muted/50 px-3 py-2.5 text-xs text-muted-foreground',
        className,
      )}
    >
      <Lightbulb className="mt-px size-4 shrink-0 text-primary" aria-hidden />
      <div className="min-w-0 leading-relaxed">
        {title && <span className="font-medium text-foreground">{title} </span>}
        {children}
      </div>
    </div>
  )
}

/** A small number with a caption, for compact stat rows inside panels. */
export function Stat({
  label,
  value,
  hint,
  tone,
}: {
  label: string
  value: ReactNode
  hint?: ReactNode
  tone?: string
}) {
  return (
    <div className="flex min-w-0 flex-col gap-0.5 rounded-lg bg-muted/40 px-3 py-2">
      <span
        className="line-clamp-2 text-xs leading-tight break-words text-muted-foreground"
        title={label}
      >
        {label}
      </span>
      <span className={cn('truncate text-base font-semibold tabular-nums', tone)}>{value}</span>
      {hint && <span className="truncate text-[0.6875rem] text-muted-foreground">{hint}</span>}
    </div>
  )
}
