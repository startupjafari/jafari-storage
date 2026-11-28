import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { Link, getRouteApi, useNavigate } from '@tanstack/react-router'
import { Boxes, Gauge, HardDrive } from 'lucide-react'
import { api, keys } from 'shared/api/endpoints'
import type { LifecycleReport, ResidencyPutResult } from 'shared/api/types'
import {
  EmptyState,
  MetricTile,
  PageHeader,
  RelativeTime,
  ScrollRow,
  SegmentedTabs,
  buttonVariants,
} from 'shared/ui'
import { usageTone } from 'features/edit-quota'
import { formatBytes, formatNumber, formatPercent } from 'shared/lib/format'
import { useI18n } from 'shared/i18n'
import { cn } from 'shared/lib/utils'
import type { BucketTab } from '../model/search'
import { ObjectBrowser } from './object-browser'
import { LifecyclePanel, QuotaPanel, ResidencyPanel } from './bucket-settings'

const route = getRouteApi('/buckets/$bucket')

type Section = 'objects' | BucketTab

// The bucket page: the object browser, and the bucket's settings in tabs of the header (the
// selected tab is in the address, `?tab=`). The object browser takes the page's free height;
// an object's details open in a sheet over it.
export function BucketPage() {
  const { t, rich, e } = useI18n()
  const navigate = useNavigate()
  const { bucket } = route.useParams()
  const search = route.useSearch()
  const section: Section = search.tab ?? 'objects'
  const buckets = useQuery({ queryKey: keys.buckets, queryFn: api.buckets })
  const found = buckets.data?.buckets.find((b) => b.name === bucket)
  const missing = buckets.isSuccess && !found
  // Results of the last runs, kept here so that they survive switching tabs.
  const [residencyResult, setResidencyResult] = useState<ResidencyPutResult | null>(null)
  const [lifecycleReport, setLifecycleReport] = useState<LifecycleReport | null>(null)

  // Switching tabs keeps the browsed folder and closes an open object.
  const switchTo = (next: Section) =>
    void navigate({
      to: '/buckets/$bucket',
      params: { bucket },
      search: { prefix: search.prefix, tab: next === 'objects' ? undefined : next },
    })

  return (
    // The objects (and a lifecycle report's table) take the free height from `lg`; on a
    // phone the page scrolls as a whole.
    <div
      className={cn(
        'flex w-full flex-1 flex-col gap-4',
        (section === 'objects' || section === 'lifecycle') && 'lg:min-h-0',
      )}
    >
      <PageHeader
        title={bucket}
        onBack={() => void navigate({ to: '/buckets' })}
        backLabel={t('bucket.back')}
        subtitle={
          found ? (
            <>
              {/* On a phone the whole line would push the title under the back button. */}
              <span className="sm:hidden">
                {t('bucket.subtitleShort', {
                  versioning: e('versioning', found.versioning),
                  region: found.region,
                })}
              </span>
              <span className="hidden sm:inline">
                {rich('bucket.subtitle', {
                  tenant: found.tenantId,
                  versioning: e('versioning', found.versioning),
                  region: found.region,
                  time: <RelativeTime iso={found.createdAt} />,
                })}
              </span>
            </>
          ) : (
            t('bucket.subtitleFallback')
          )
        }
        tabs={
          !missing && (
            <SegmentedTabs<Section>
              items={[
                { value: 'objects', label: t('bucket.objects') },
                { value: 'quota', label: t('bucket.quota.title') },
                { value: 'residency', label: t('bucket.residency.title') },
                { value: 'lifecycle', label: t('bucket.lifecycle.title') },
              ]}
              value={section}
              onChange={switchTo}
              collapsible={false}
              aria-label={t('bucket.sections')}
            />
          )
        }
      />
      {missing ? (
        <EmptyState
          icon={<Boxes className="size-6" aria-hidden />}
          title={t('bucket.notFoundTitle', { bucket })}
          description={t('bucket.notFoundDescription')}
          action={
            <Link to="/buckets" className={buttonVariants({ variant: 'outline' })}>
              {t('bucket.backToAll')}
            </Link>
          }
        />
      ) : section === 'quota' ? (
        <QuotaPanel bucket={bucket} />
      ) : section === 'residency' ? (
        <ResidencyPanel bucket={bucket} result={residencyResult} onResult={setResidencyResult} />
      ) : section === 'lifecycle' ? (
        <LifecyclePanel bucket={bucket} report={lifecycleReport} onReport={setLifecycleReport} />
      ) : (
        <>
          <UsageTiles bucket={bucket} />
          <ObjectBrowser bucket={bucket} />
        </>
      )}
    </div>
  )
}

/** Objects, bytes stored and the share of the quota used. */
function UsageTiles({ bucket }: { bucket: string }) {
  const { t } = useI18n()
  const usage = useQuery({ queryKey: keys.usage, queryFn: api.usage })
  const entry = usage.data?.buckets.find((b) => b.name === bucket)
  const quotaShare =
    entry?.quota && entry.quota.maxBytes
      ? entry.bytes / entry.quota.maxBytes
      : entry?.quota && entry.quota.maxObjects
        ? entry.objects / entry.quota.maxObjects
        : null
  return (
    // One row everywhere: on a phone the tiles scroll sideways instead of stacking three
    // cards above the list.
    <ScrollRow className="shrink-0 gap-3 *:w-56 *:shrink-0 sm:grid sm:grid-cols-3 sm:overflow-visible sm:*:w-auto">
      <MetricTile
        icon={Boxes}
        index={0}
        label={t('bucket.objects')}
        loading={usage.isPending}
        value={entry ? formatNumber(entry.objects) : '—'}
        hint={
          entry?.deleteMarkers
            ? t('bucket.deleteMarkers', { count: entry.deleteMarkers })
            : undefined
        }
      />
      <MetricTile
        icon={HardDrive}
        index={1}
        tone="text-info"
        label={t('bucket.sizeStored')}
        loading={usage.isPending}
        value={entry ? formatBytes(entry.bytes) : '—'}
      />
      <MetricTile
        icon={Gauge}
        index={2}
        tone={quotaShare !== null && quotaShare >= 0.9 ? 'text-destructive' : 'text-chart-3'}
        label={t('bucket.quotaUsed')}
        loading={usage.isPending}
        value={quotaShare === null ? t('bucket.noQuota') : formatPercent(quotaShare, 0)}
        progress={quotaShare === null ? undefined : Math.min(100, quotaShare * 100)}
        progressTone={quotaShare === null ? undefined : usageTone(quotaShare * 100)}
      />
    </ScrollRow>
  )
}
