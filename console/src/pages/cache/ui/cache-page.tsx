import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Trash2 } from 'lucide-react'
import { toast } from 'sonner'
import { api, keys } from 'shared/api/endpoints'
import type { CacheTierStats } from 'shared/api/types'
import { useCan } from 'entities/session'
import {
  Button,
  Hint,
  PageHeader,
  Progress,
  QueryView,
  SectionPanel,
  Skeleton,
  Stat,
  useConfirm,
} from 'shared/ui'
import { useErrorToast } from 'shared/lib'
import { formatBytes, formatNumber, formatPercent, hitRate } from 'shared/lib/format'
import { useI18n } from 'shared/i18n'

/** The skeleton of the two tier panels: header line, the big number, the stats row. */
function TiersSkeleton() {
  return (
    <div className="grid grid-cols-1 gap-4 lg:grid-cols-2">
      <Skeleton className="h-80 rounded-xl" />
      <Skeleton className="h-80 rounded-xl" />
    </div>
  )
}

export function CachePage() {
  const { t, rich } = useI18n()
  const confirm = useConfirm()
  const canManage = useCan('admin:ManageCluster')
  const { show } = useErrorToast('cache-purge')
  const queryClient = useQueryClient()
  const cache = useQuery({ queryKey: keys.cache, queryFn: api.cache, refetchInterval: 10_000 })
  const purge = useMutation({
    mutationFn: api.purgeCache,
    onSuccess: (r) => {
      toast.success(t('cache.purged'), {
        description: t('cache.purgedDetail', { count: r.l2Removed }),
      })
      void queryClient.invalidateQueries({ queryKey: keys.cache })
    },
    onError: (error) => show(error, t('cache.purgeFailed')),
  })

  async function askPurge() {
    const ok = await confirm({
      title: t('cache.confirmTitle'),
      description: t('cache.confirmBody'),
      confirmLabel: t('cache.confirm'),
      destructive: true,
    })
    if (ok) purge.mutate()
  }

  return (
    <div className="flex w-full flex-1 flex-col gap-4">
      <PageHeader
        title={t('cache.title')}
        subtitle={t('cache.subtitle')}
        actions={
          cache.isSuccess &&
          canManage && (
            <Button
              variant="destructive"
              size="md"
              onClick={() => void askPurge()}
              loading={purge.isPending}
            >
              <Trash2 aria-hidden />
              {t('cache.purge')}
            </Button>
          )
        }
      />
      <Hint title={t('cache.tiersTitle')}>
        {rich('cache.tiers', {
          b: (chunks) => <strong className="font-medium text-foreground">{chunks}</strong>,
          em: (chunks) => <em>{chunks}</em>,
        })}
      </Hint>
      <QueryView query={cache} feature={t('cache.title')} skeleton={<TiersSkeleton />}>
        {(c) => (
          // The tiers take the free height of the page from `lg`; their content stays on top.
          <div className="grid grid-cols-1 gap-4 lg:flex-1 lg:grid-cols-2">
            <Tier title={t('cache.l1Title')} subtitle={t('cache.l1Subtitle')} tier={c.l1} />
            <Tier title={t('cache.l2Title')} subtitle={t('cache.l2Subtitle')} tier={c.l2} />
          </div>
        )}
      </QueryView>
    </div>
  )
}

function Tier({
  title,
  subtitle,
  tier,
}: {
  title: string
  subtitle: string
  tier: CacheTierStats
}) {
  const { t } = useI18n()
  const rate = hitRate(tier.hits, tier.misses)
  const fill = tier.capacityBytes > 0 ? (tier.bytes / tier.capacityBytes) * 100 : null
  return (
    <SectionPanel title={title} subtitle={subtitle} bodyClassName="flex flex-col gap-4">
      <div className="flex items-end justify-between gap-3">
        <div>
          <p className="text-xs text-muted-foreground">{t('cache.hitRate')}</p>
          <p className="text-2xl leading-none font-semibold">
            {rate === null ? t('cache.noReads') : formatPercent(rate, 0)}
          </p>
        </div>
        {rate !== null && (
          <p className="text-right text-xs text-muted-foreground">
            {t('cache.reads', { hits: formatNumber(tier.hits), count: tier.hits + tier.misses })}
          </p>
        )}
      </div>
      <Progress
        aria-label={t('cache.hitRateOf', { tier: title })}
        value={rate === null ? 0 : rate * 100}
        indicatorClassName="bg-info"
      />
      <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
        <Stat label={t('cache.hits')} value={formatNumber(tier.hits)} />
        <Stat label={t('cache.misses')} value={formatNumber(tier.misses)} />
        <Stat label={t('cache.admitted')} value={formatNumber(tier.admissions)} />
        <Stat label={t('cache.evicted')} value={formatNumber(tier.evictions)} />
      </div>
      <div className="flex flex-col gap-1.5 rounded-lg bg-muted/40 px-3 py-2">
        <div className="flex items-baseline justify-between gap-2 text-xs">
          <span className="font-medium">{t('cache.spaceUsed')}</span>
          <span className="text-right text-muted-foreground tabular-nums">
            {t('cache.spaceOf', {
              used: formatBytes(tier.bytes),
              total: formatBytes(tier.capacityBytes),
            })}{' '}
            · {t('cache.entries', { count: tier.entries })}
          </span>
        </div>
        <Progress
          aria-label={t('cache.usedOf', { tier: title })}
          value={fill ?? 0}
          className="h-1.5"
        />
      </div>
    </SectionPanel>
  )
}
