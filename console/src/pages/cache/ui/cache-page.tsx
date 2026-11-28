import { useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { HardDrive, MemoryStick, Trash2 } from 'lucide-react'
import { api, keys } from 'shared/api/endpoints'
import type { CacheTierStats } from 'shared/api/types'
import { Page, PageHeader } from 'shared/ui/legacy/page-header'
import { SectionPanel } from 'shared/ui/legacy/section-panel'
import { Button } from 'shared/ui/legacy/button'
import { Progress } from 'shared/ui/legacy/progress'
import { QueryView } from 'shared/ui/legacy/query-state'
import { Hint, Stat } from 'shared/ui/legacy/legacy-data'
import { ConfirmDialog } from 'shared/ui/legacy/legacy-dialog'
import { useToast } from 'shared/ui/legacy/legacy-toast'
import { formatBytes, formatNumber, formatPercent, hitRate } from 'shared/lib/format'
import { useI18n } from 'shared/i18n'

export function CachePage() {
  const { t, rich } = useI18n()
  const toast = useToast()
  const queryClient = useQueryClient()
  const cache = useQuery({ queryKey: keys.cache, queryFn: api.cache, refetchInterval: 10_000 })
  const [confirm, setConfirm] = useState(false)
  const purge = useMutation({
    mutationFn: api.purgeCache,
    onSuccess: (r) => {
      toast.success(t('cache.purged'), t('cache.purgedDetail', { count: r.l2Removed }))
      void queryClient.invalidateQueries({ queryKey: keys.cache })
    },
    onError: (error) => toast.error(error, t('cache.purgeFailed')),
    onSettled: () => setConfirm(false),
  })

  return (
    <Page>
      <PageHeader
        title={t('cache.title')}
        subtitle={t('cache.subtitle')}
        actions={
          cache.isSuccess && (
            <Button
              variant="destructive"
              size="md"
              onClick={() => setConfirm(true)}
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
      <QueryView query={cache} feature={t('cache.title')} skeleton="tiles">
        {(c) => (
          <div className="grid grid-cols-1 gap-4 lg:grid-cols-2">
            <Tier
              title={t('cache.l1Title')}
              subtitle={t('cache.l1Subtitle')}
              icon={<MemoryStick aria-hidden />}
              tier={c.l1}
            />
            <Tier
              title={t('cache.l2Title')}
              subtitle={t('cache.l2Subtitle')}
              icon={<HardDrive aria-hidden />}
              tier={c.l2}
            />
          </div>
        )}
      </QueryView>
      {confirm && (
        <ConfirmDialog
          title={t('cache.confirmTitle')}
          confirmLabel={t('cache.confirm')}
          danger
          busy={purge.isPending}
          onCancel={() => setConfirm(false)}
          onConfirm={() => purge.mutate()}
        >
          {t('cache.confirmBody')}
        </ConfirmDialog>
      )}
    </Page>
  )
}

function Tier({
  title,
  subtitle,
  icon,
  tier,
}: {
  title: string
  subtitle: string
  icon: React.ReactNode
  tier: CacheTierStats
}) {
  const { t } = useI18n()
  const rate = hitRate(tier.hits, tier.misses)
  const fill = tier.capacityBytes > 0 ? (tier.bytes / tier.capacityBytes) * 100 : null
  return (
    <SectionPanel title={title} subtitle={subtitle} icon={icon}>
      <div className="flex items-end justify-between gap-3">
        <div>
          <p className="text-xs text-muted-foreground">{t('cache.hitRate')}</p>
          <p className="text-3xl leading-tight font-semibold tabular-nums">
            {rate === null ? '—' : formatPercent(rate, 0)}
          </p>
        </div>
        <p className="text-right text-xs text-muted-foreground">
          {rate === null
            ? t('cache.noReads')
            : t('cache.reads', { hits: formatNumber(tier.hits), count: tier.hits + tier.misses })}
        </p>
      </div>
      <Progress
        label={t('cache.hitRateOf', { tier: title })}
        value={rate === null ? null : rate * 100}
        indicatorClassName="bg-info"
      />
      <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
        <Stat label={t('cache.hits')} value={formatNumber(tier.hits)} />
        <Stat label={t('cache.misses')} value={formatNumber(tier.misses)} />
        <Stat label={t('cache.admitted')} value={formatNumber(tier.admissions)} />
        <Stat label={t('cache.evicted')} value={formatNumber(tier.evictions)} />
      </div>
      <div className="flex flex-col gap-1.5 rounded-lg bg-muted/40 px-3 py-2.5">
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
          label={t('cache.usedOf', { tier: title })}
          value={fill}
          indicatorClassName="bg-primary"
        />
      </div>
    </SectionPanel>
  )
}
