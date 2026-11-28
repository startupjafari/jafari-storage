import type { ReactNode } from 'react'
import type { UseQueryResult } from '@tanstack/react-query'
import { CircleAlert, PlugZap, ShieldOff } from 'lucide-react'
import { ApiError, errorMessage, isForbidden, isNotConfigured } from 'shared/api/client'
import { useI18n } from 'shared/i18n'
import { Button } from './button'
import { EmptyState } from './empty-state'
import { Skeleton } from './skeleton'
import { cn } from '../lib/utils'

// The three states of an async area (StudentHub DESIGN_SYSTEM §10.4), in the same order
// everywhere: loading — a skeleton of the coming content; error — the reason and "Try
// again"; empty — a text and the next step (`EmptyState`, rendered by the screen). Errors
// and "not configured" are `EmptyState`s, as StudentHub's screens draw them: they take
// the whole height of the block and centre in it.
//
// Two console-specific readings of a failed request: 403 says the signed-in identity's
// roles do not allow it (nothing is broken), 501 says this node does not run the feature.

/** A failed request: what failed, the server's message and code, and "Try again". */
export function ErrorState({
  error,
  onRetry,
  title,
  className,
}: {
  error: unknown
  onRetry?: () => void
  /** What could not be loaded; defaults to a generic lead. */
  title?: string
  className?: string
}) {
  const { t } = useI18n()
  const forbidden = isForbidden(error)
  const code = error instanceof ApiError && error.status > 0 ? ` (${error.code})` : ''
  // `role="alert"`: the failure appears without a reload, a screen reader announces it.
  return (
    <div role="alert" className={cn('flex min-h-0 flex-1 flex-col', className)}>
      <EmptyState
        icon={
          forbidden ? (
            <ShieldOff className="size-6" aria-hidden />
          ) : (
            <CircleAlert className="size-6" aria-hidden />
          )
        }
        title={forbidden ? t('states.forbidden') : (title ?? t('states.loadFailed'))}
        description={`${errorMessage(error)}${code}`}
        action={
          onRetry && !forbidden ? (
            <Button variant="outline" onClick={onRetry}>
              {t('ui.retry')}
            </Button>
          ) : undefined
        }
      />
    </div>
  )
}

/** 501 from the server: the feature exists, but this node does not run it. */
export function NotConfigured({
  feature,
  detail,
  className,
}: {
  feature: string
  detail?: string
  className?: string
}) {
  const { t } = useI18n()
  return (
    <EmptyState
      className={className}
      icon={<PlugZap className="size-6" aria-hidden />}
      title={t('states.notConfigured', { feature })}
      description={detail ?? t('states.notConfiguredDetail')}
    />
  )
}

/**
 * Loading → error (or "not configured") → content for one query. The screen passes the
 * skeleton of its own content (§10.4: the skeleton repeats the geometry of what comes);
 * the empty state is the screen's, inside `children`.
 */
export function QueryView<T>({
  query,
  feature,
  notConfiguredDetail,
  errorTitle,
  skeleton,
  children,
}: {
  query: UseQueryResult<T>
  /** Name shown when the endpoint answers 501 NotImplemented. */
  feature?: string
  notConfiguredDetail?: string
  errorTitle?: string
  skeleton?: ReactNode
  children: (data: T) => ReactNode
}) {
  if (query.isPending) return <>{skeleton ?? <Skeleton fill className="min-h-24 rounded-xl" />}</>
  if (query.isError) {
    if (feature && isNotConfigured(query.error)) {
      return <NotConfigured feature={feature} detail={notConfiguredDetail} />
    }
    return (
      <ErrorState error={query.error} title={errorTitle} onRetry={() => void query.refetch()} />
    )
  }
  return <>{children(query.data)}</>
}
