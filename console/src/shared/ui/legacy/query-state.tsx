import type { ReactNode } from 'react'
import type { UseQueryResult } from '@tanstack/react-query'
import { CircleAlert, PlugZap, RotateCcw } from 'lucide-react'
import { ApiError, errorMessage, isForbidden, isNotConfigured } from 'shared/api/client'
import { Button } from './button'
import { Skeleton } from './skeleton'
import { cn } from 'shared/lib/utils'
import { useI18n } from 'shared/i18n'

/** The shape of the content that is coming: rows, facts, tiles or a block. */
export type SkeletonShape = 'rows' | 'facts' | 'tiles' | 'block' | 'table'

export function LoadingState({ shape = 'rows', label }: { shape?: SkeletonShape; label?: string }) {
  const { t } = useI18n()
  return (
    <div role="status" aria-live="polite" aria-busy="true" className="flex w-full flex-col gap-2">
      <span className="sr-only">{label ?? t('common.loading')}</span>
      {shape === 'tiles' && (
        <div className="grid grid-cols-2 gap-3 md:grid-cols-4">
          {[0, 1, 2, 3].map((i) => (
            <Skeleton key={i} className="h-16 rounded-xl" />
          ))}
        </div>
      )}
      {shape === 'facts' &&
        ['w-24', 'w-32', 'w-20', 'w-28'].map((w) => (
          <div key={w} className="flex items-center justify-between gap-4 py-1.5">
            <Skeleton className="h-3.5 w-20" />
            <Skeleton className={cn('h-3.5', w)} />
          </div>
        ))}
      {shape === 'rows' &&
        ['92%', '78%', '85%'].map((w) => <Skeleton key={w} className="h-4" style={{ width: w }} />)}
      {shape === 'table' && (
        <div className="flex flex-col gap-0 px-4 py-2">
          {['88%', '72%', '80%', '66%', '76%'].map((w) => (
            <div
              key={w}
              className="flex items-center gap-4 border-b border-border py-3 last:border-b-0"
            >
              <Skeleton className="h-4" style={{ width: w }} />
              <Skeleton className="ml-auto h-4 w-16" />
            </div>
          ))}
        </div>
      )}
      {shape === 'block' && <Skeleton className="h-32 w-full rounded-xl" />}
    </div>
  )
}

/**
 * A failed request: the server's message, its code, and a way to try again. A 403 says
 * the signed-in identity lacks the permission (its roles), not that something broke.
 */
export function ErrorState({
  error,
  onRetry,
  className,
}: {
  error: unknown
  onRetry?: () => void
  className?: string
}) {
  const { t } = useI18n()
  const code = error instanceof ApiError ? error.code : null
  return (
    <div
      role="alert"
      className={cn(
        'flex flex-col items-center gap-3 rounded-xl border border-dashed border-destructive/30 px-6 py-8 text-center',
        className,
      )}
    >
      <span className="flex size-10 items-center justify-center rounded-full bg-destructive/10 text-destructive">
        <CircleAlert className="size-5" aria-hidden />
      </span>
      <div className="flex flex-col gap-1">
        <p className="font-semibold">
          {isForbidden(error) ? t('states.forbidden') : t('states.loadFailed')}
        </p>
        <p className="max-w-md text-sm break-words text-muted-foreground">
          {errorMessage(error)}
          {code && <span className="text-muted-foreground/80"> ({code})</span>}
        </p>
      </div>
      {onRetry && (
        <Button variant="outline" size="sm" onClick={onRetry}>
          <RotateCcw aria-hidden />
          {t('common.retry')}
        </Button>
      )}
    </div>
  )
}

/** 501 from the server: the feature exists but this node does not run it. */
export function NotConfigured({
  feature,
  detail,
  compact,
}: {
  feature: string
  detail?: ReactNode
  compact?: boolean
}) {
  const { t } = useI18n()
  return (
    <div
      role="status"
      className={cn(
        'flex items-start gap-3 rounded-xl bg-muted/50 text-left',
        compact ? 'px-3 py-3' : 'px-4 py-4 sm:items-center',
      )}
    >
      <span className="flex size-9 shrink-0 items-center justify-center rounded-lg bg-info/10 text-info">
        <PlugZap className="size-4" aria-hidden />
      </span>
      <div className="flex min-w-0 flex-col gap-0.5">
        <p className="text-sm font-medium">{t('states.notConfigured', { feature })}</p>
        <p className="text-xs text-muted-foreground">{detail ?? t('states.notConfiguredDetail')}</p>
      </div>
    </div>
  )
}

/**
 * Loading / error / "not configured" handling for one query; renders
 * `children(data)` once data is there.
 */
export function QueryView<T>({
  query,
  feature,
  notConfiguredDetail,
  skeleton = 'rows',
  children,
}: {
  query: UseQueryResult<T>
  /** Name shown when the endpoint answers 501 NotImplemented. */
  feature?: string
  notConfiguredDetail?: ReactNode
  skeleton?: SkeletonShape
  children: (data: T) => ReactNode
}) {
  if (query.isPending) return <LoadingState shape={skeleton} />
  if (query.isError) {
    if (feature && isNotConfigured(query.error)) {
      return <NotConfigured feature={feature} detail={notConfiguredDetail} />
    }
    return <ErrorState error={query.error} onRetry={() => void query.refetch()} />
  }
  return <>{children(query.data)}</>
}
