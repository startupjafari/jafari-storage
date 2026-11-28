import type { ReactNode } from 'react'
import { useMutation, useQuery, useQueryClient, type UseQueryResult } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import {
  CircleCheck,
  Boxes,
  ChevronRight,
  Files,
  HardDrive,
  HeartPulse,
  RefreshCw,
  TriangleAlert,
  Wrench,
} from 'lucide-react'
import { toast } from 'sonner'
import { api, keys } from 'shared/api/endpoints'
import { isNotConfigured } from 'shared/api/client'
import type {
  CacheTierStats,
  Cluster,
  GovernorMode,
  Info,
  Integrity,
  Usage,
} from 'shared/api/types'
import {
  Alert,
  AlertDescription,
  AlertTitle,
  Badge,
  Button,
  Code,
  ErrorState,
  Facts,
  Hint,
  MetricTile,
  NotConfigured,
  PageHeader,
  Progress,
  QueryView,
  RelativeTime,
  SectionPanel,
  Skeleton,
  Stat,
  buttonVariants,
  useConfirm,
  useNow,
  type BadgeProps,
} from 'shared/ui'
import { useErrorToast } from 'shared/lib'
import { usageTone } from 'features/edit-quota'
import { useCan } from 'entities/session'
import {
  formatBytes,
  formatDuration,
  formatNumber,
  formatPercent,
  formatRelative,
  hitRate,
} from 'shared/lib/format'
import { useI18n, type Key } from 'shared/i18n'
import { cn } from 'shared/lib/utils'

type BadgeVariant = NonNullable<BadgeProps['variant']>

const REFRESH = 10_000

export const MODE_TONE: Record<GovernorMode, BadgeVariant> = {
  performance: 'success',
  balanced: 'info',
  protection: 'warning',
  critical: 'destructive',
  recovery: 'warning',
}

const KNOWN_MODES: readonly string[] = [
  'performance',
  'balanced',
  'protection',
  'critical',
  'recovery',
]

const code = (chunks: ReactNode) => <Code>{chunks}</Code>
const bold = (chunks: ReactNode) => <strong className="font-medium">{chunks}</strong>

export function OverviewPage() {
  const { t, locale } = useI18n()
  const queryClient = useQueryClient()
  const info = useQuery({
    queryKey: keys.info,
    queryFn: () => api.info(),
    refetchInterval: REFRESH,
  })
  const usage = useQuery({ queryKey: keys.usage, queryFn: api.usage, refetchInterval: REFRESH })
  const governor = useQuery({
    queryKey: keys.governor,
    queryFn: api.governor,
    refetchInterval: REFRESH,
  })
  const integrity = useQuery({
    queryKey: keys.integrity,
    queryFn: () => api.integrity(undefined, 20),
    refetchInterval: REFRESH,
  })
  const cache = useQuery({ queryKey: keys.cache, queryFn: api.cache, refetchInterval: REFRESH })
  const cluster = useQuery({
    queryKey: keys.cluster,
    queryFn: api.cluster,
    refetchInterval: REFRESH,
  })
  const encryption = useQuery({
    queryKey: keys.encryption,
    queryFn: api.encryption,
    refetchInterval: REFRESH,
  })
  const jobs = useQuery({
    queryKey: keys.jobs({ summary: true }),
    queryFn: () => api.jobs({ limit: 1 }),
    refetchInterval: REFRESH,
  })
  const migrations = useQuery({
    queryKey: keys.migrations,
    queryFn: api.migrations,
    refetchInterval: REFRESH,
  })

  const objects = usage.data?.buckets.reduce((n, b) => n + b.objects, 0)
  const logical = usage.data?.buckets.reduce((n, b) => n + b.bytes, 0)
  const enc = encryption.data
  const saved =
    enc && enc.logicalBytes > 0 ? Math.max(0, 1 - enc.storedBytes / enc.logicalBytes) : null
  const damaged = integrity.data
    ? integrity.data.summary.corrupted + integrity.data.summary.missing
    : null
  const quotas = usage.data ? usage.data.buckets.filter((b) => b.quota).length : 0
  const refreshing = [info, usage, governor, integrity].some((q) => q.isFetching)
  const now = useNow()

  return (
    <div className="flex w-full flex-1 flex-col gap-4">
      <PageHeader
        title={t('overview.title')}
        subtitle={t('overview.subtitle')}
        actions={
          <Button
            variant="outline"
            size="md"
            onClick={() => void queryClient.invalidateQueries()}
            disabled={refreshing}
          >
            <RefreshCw aria-hidden className={cn(refreshing && 'animate-spin')} />
            {t('common.refresh')}
          </Button>
        }
      />

      <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 xl:grid-cols-4">
        <MetricTile
          icon={Files}
          label={t('overview.objects')}
          href="/buckets"
          index={0}
          loading={usage.isPending}
          value={objects === undefined ? '—' : formatNumber(objects)}
          hint={
            info.data
              ? t('overview.versionsKept', { count: info.data.store.objectVersions })
              : undefined
          }
        />
        <MetricTile
          icon={HardDrive}
          tone="text-info"
          index={1}
          label={t('overview.storageUsed')}
          loading={usage.isPending}
          value={logical === undefined ? '—' : formatBytes(logical)}
          hint={
            enc
              ? saved !== null
                ? t('overview.onDiskSaved', {
                    size: formatBytes(enc.storedBytes),
                    percent: formatPercent(saved, 0),
                  })
                : t('overview.onDisk', { size: formatBytes(enc.storedBytes) })
              : undefined
          }
        />
        <MetricTile
          icon={Boxes}
          tone="text-chart-3"
          label={t('overview.buckets')}
          href="/buckets"
          index={2}
          loading={info.isPending}
          value={info.data ? formatNumber(info.data.store.buckets) : '—'}
          hint={
            usage.data
              ? quotas
                ? t('overview.bucketsWithQuota', { count: quotas })
                : t('overview.noBucketQuota')
              : undefined
          }
        />
        <MetricTile
          icon={HeartPulse}
          tone={damaged ? 'text-destructive' : 'text-success'}
          label={t('overview.dataHealth')}
          index={3}
          loading={integrity.isPending}
          value={
            damaged === null
              ? '—'
              : damaged === 0
                ? t('overview.healthy')
                : t('overview.damaged', { count: damaged })
          }
          valueTone={damaged ? 'text-destructive' : undefined}
          hint={
            integrity.data
              ? t('overview.blobsVerified', {
                  count: integrity.data.summary.healthy,
                  time: formatRelative(integrity.data.summary.oldestVerification, now, locale),
                })
              : undefined
          }
        />
      </div>

      <Attention
        info={info.data}
        usage={usage.data}
        integrity={integrity.data}
        cluster={cluster.data}
        failedJobs={jobs.data?.counts.failed ?? 0}
        failedMigrations={
          migrations.data?.migrations.filter((m) => m.state === 'failed').length ?? 0
        }
        governorMode={governor.data?.mode}
        ready={info.isSuccess && usage.isSuccess && integrity.isSuccess}
      />

      <div className="grid grid-cols-1 gap-4 lg:grid-cols-3">
        <SectionPanel
          className="lg:col-span-2"
          bodyClassName="flex flex-col gap-3"
          title={t('overview.load')}
          subtitle={t('overview.loadSubtitle')}
          actions={governor.data && <ModeBadge mode={governor.data.mode} />}
        >
          <QueryView query={governor} skeleton={<FactsSkeleton />}>
            {(g) => (
              <>
                <p className="text-sm">
                  {KNOWN_MODES.includes(g.mode)
                    ? t(`overview.modeExplain.${g.mode}`)
                    : t('overview.unknownMode')}{' '}
                  <span className="text-muted-foreground">
                    {t('overview.inModeFor', { duration: formatDuration(g.sinceSecs) })} ·{' '}
                    {t('overview.modeChanges', { count: g.transitions })}
                  </span>
                </p>
                <div className="flex flex-col gap-1.5">
                  <div className="flex items-center justify-between gap-2 text-xs">
                    <span className="font-medium">{t('overview.overallPressure')}</span>
                    <span className="tabular-nums text-muted-foreground">
                      {formatPercent(g.pressure, 0)}
                    </span>
                  </div>
                  <Progress
                    aria-label={t('overview.overallPressure')}
                    value={clampPct(g.pressure * 100)}
                    indicatorClassName={usageTone(g.pressure * 100)}
                  />
                </div>
                <div className="grid grid-cols-2 gap-2 md:grid-cols-4">
                  <Signal label={t('overview.cpu')} value={g.signals.cpu} />
                  <Signal label={t('overview.memory')} value={g.signals.memory} />
                  <Signal label={t('overview.disk')} value={g.signals.disk} />
                  <Stat
                    label={t('overview.latency')}
                    value={
                      g.signals.latencyMs === null
                        ? '—'
                        : t('units.ms', { n: Math.round(g.signals.latencyMs) })
                    }
                  />
                </div>
                <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-muted-foreground">
                  <span>
                    {t('overview.uploadsInFlight')}{' '}
                    <span className="font-medium text-foreground tabular-nums">
                      {g.transfers.uploadsInFlight} / {g.transfers.maxConcurrentUploads}
                    </span>
                  </span>
                  <span>
                    {t('overview.downloadsInFlight')}{' '}
                    <span className="font-medium text-foreground tabular-nums">
                      {g.transfers.downloadsInFlight} / {g.transfers.maxConcurrentDownloads}
                    </span>
                  </span>
                  {g.background.map((b) => (
                    <span key={b.class}>
                      {t('overview.background', { name: b.class })}{' '}
                      <span className="font-medium text-foreground tabular-nums">
                        {b.running} / {b.slots}
                      </span>
                    </span>
                  ))}
                </div>
              </>
            )}
          </QueryView>
        </SectionPanel>

        <SectionPanel
          title={t('overview.thisNode')}
          subtitle={t('overview.thisNodeSubtitle')}
          bodyClassName="flex flex-col gap-3"
        >
          <QueryView query={info} skeleton={<FactsSkeleton />}>
            {(i) => <NodeFacts i={i} />}
          </QueryView>
        </SectionPanel>
      </div>

      <div className="grid grid-cols-1 gap-4 lg:grid-cols-3">
        <IntegrityPanel query={integrity} />
        <CachePanel query={cache} />
        <ClusterPanel query={cluster} />
      </div>
    </div>
  )
}

export function ModeBadge({ mode }: { mode: GovernorMode }) {
  const { t, e } = useI18n()
  return (
    <Badge variant={MODE_TONE[mode] ?? 'secondary'}>
      <span className="sr-only">{t('overview.governorMode')} </span>
      {e('governorMode', mode)}
    </Badge>
  )
}

function Signal({ label, value }: { label: string; value: number | null }) {
  return (
    <div className="flex min-w-0 flex-col gap-1.5 rounded-lg bg-muted/40 px-3 py-2">
      <div className="flex items-baseline justify-between gap-2">
        <span className="truncate text-xs text-muted-foreground" title={label}>
          {label}
        </span>
        <span className="shrink-0 text-sm font-semibold tabular-nums">
          {formatPercent(value, 0)}
        </span>
      </div>
      <Progress
        aria-label={label}
        value={value === null ? 0 : clampPct(value * 100)}
        className="h-1.5"
        indicatorClassName={usageTone(value === null ? null : value * 100)}
      />
    </div>
  )
}

function NodeFacts({ i }: { i: Info }) {
  const { t, e } = useI18n()
  const used =
    i.capacity && i.capacity.totalBytes > 0
      ? (1 - i.capacity.availableBytes / i.capacity.totalBytes) * 100
      : null
  return (
    <>
      <Facts
        items={[
          [t('overview.version'), `${i.product} ${i.version}`],
          [t('overview.mode'), e('nodeMode', i.mode)],
          [t('overview.region'), i.region],
          [t('overview.uptime'), formatDuration(i.uptimeSeconds)],
          [t('overview.metadataStore'), i.backends.metadata],
          [t('overview.blobStore'), i.backends.blobs],
        ]}
      />
      {i.capacity && (
        <div className="flex flex-col gap-1.5 rounded-lg bg-muted/40 px-3 py-2.5">
          <div className="flex items-baseline justify-between gap-2 text-xs">
            <span className="font-medium">{t('overview.disk')}</span>
            <span className="text-right text-muted-foreground tabular-nums">
              {t('overview.diskUsedOf', {
                used: formatBytes(i.capacity.totalBytes - i.capacity.availableBytes),
                total: formatBytes(i.capacity.totalBytes),
              })}
            </span>
          </div>
          <Progress
            aria-label={t('overview.diskUsed')}
            value={used === null ? 0 : clampPct(used)}
            indicatorClassName={usageTone(used)}
          />
          <span className="text-[0.6875rem] text-muted-foreground">
            {t('overview.diskFree', { size: formatBytes(i.capacity.availableBytes) })}
          </span>
        </div>
      )}
    </>
  )
}

interface Problem {
  key: string
  tone: 'warning' | 'destructive'
  text: ReactNode
  to?: string
  search?: Record<string, string | undefined>
  params?: Record<string, string>
  linkLabel?: Key
}

/** Problems worth a look, each with a link to where it can be dealt with. */
function Attention({
  info,
  usage,
  integrity,
  cluster,
  failedJobs,
  failedMigrations,
  governorMode,
  ready,
}: {
  info: Info | undefined
  usage: Usage | undefined
  integrity: Integrity | undefined
  cluster: Cluster | undefined
  failedJobs: number
  failedMigrations: number
  governorMode: GovernorMode | undefined
  ready: boolean
}) {
  const { t, rich, e } = useI18n()
  const problems: Problem[] = []
  for (const b of integrity?.damaged.slice(0, 3) ?? []) {
    const ref = b.affects[0]
    problems.push({
      key: `blob:${b.blobId}`,
      tone: 'destructive',
      text: (
        <>
          {rich('overview.attention.blob', { health: e('health', b.health), b: bold })}
          {ref ? (
            <>
              {rich('overview.attention.blobHolds', {
                object: <Code>{`${ref.bucket}/${ref.key}`}</Code>,
              })}
              {b.affects.length > 1 &&
                t('overview.attention.andMore', { count: b.affects.length - 1 })}
            </>
          ) : null}
        </>
      ),
      ...(ref
        ? {
            to: '/buckets/$bucket',
            params: { bucket: ref.bucket },
            search: {
              prefix: ref.key.includes('/')
                ? ref.key.slice(0, ref.key.lastIndexOf('/') + 1)
                : undefined,
              key: ref.key,
            },
            linkLabel: 'overview.attention.openObject',
          }
        : {}),
    })
  }
  const extraDamaged =
    (integrity?.summary.corrupted ?? 0) +
    (integrity?.summary.missing ?? 0) -
    Math.min(3, integrity?.damaged.length ?? 0)
  if (extraDamaged > 0) {
    problems.push({
      key: 'more-damaged',
      tone: 'destructive',
      text: t('overview.attention.moreDamaged', { count: extraDamaged }),
    })
  }
  const down = cluster?.nodes.filter((n) => !n.live && n.state !== 'removed') ?? []
  if (down.length > 0) {
    problems.push({
      key: 'nodes-down',
      tone: 'destructive',
      text: t('overview.attention.nodesDown', {
        count: down.length,
        ids: down.map((n) => n.id).join(t('common.listSeparator')),
      }),
      to: '/cluster',
      linkLabel: 'overview.attention.openCluster',
    })
  }
  if (failedJobs > 0) {
    problems.push({
      key: 'jobs',
      tone: 'warning',
      text: t('overview.attention.jobsFailed', { count: failedJobs }),
      to: '/intents',
      linkLabel: 'overview.attention.reviewJobs',
    })
  }
  if (failedMigrations > 0) {
    problems.push({
      key: 'migrations',
      tone: 'warning',
      text: t('overview.attention.migrationsFailed', { count: failedMigrations }),
      to: '/migrations',
      linkLabel: 'overview.attention.openMigrations',
    })
  }
  for (const b of usage?.buckets ?? []) {
    const q = b.quota
    if (!q || !b.name) continue
    const share = Math.max(
      q.maxBytes ? b.bytes / q.maxBytes : 0,
      q.maxObjects ? b.objects / q.maxObjects : 0,
    )
    if (share >= 0.9) {
      problems.push({
        key: `quota:${b.name}`,
        tone: share >= 1 ? 'destructive' : 'warning',
        text: rich('overview.attention.quota', {
          name: b.name,
          percent: formatPercent(share, 0),
          code,
        }),
        to: '/buckets/$bucket',
        params: { bucket: b.name },
        // Straight to the bucket's quota tab: that is what needs the attention.
        search: { tab: 'quota' },
        linkLabel: 'overview.attention.openBucket',
      })
    }
  }
  if (info?.capacity && info.capacity.totalBytes > 0) {
    const used = 1 - info.capacity.availableBytes / info.capacity.totalBytes
    if (used >= 0.9) {
      problems.push({
        key: 'disk',
        tone: used >= 0.97 ? 'destructive' : 'warning',
        text: t('overview.attention.disk', { percent: formatPercent(used, 0) }),
      })
    }
  }
  if (governorMode === 'critical' || governorMode === 'protection') {
    problems.push({
      key: 'governor',
      tone: governorMode === 'critical' ? 'destructive' : 'warning',
      text:
        governorMode === 'critical'
          ? t('overview.attention.critical')
          : t('overview.attention.protection'),
    })
  }
  if (!ready) return null
  if (problems.length === 0) {
    return (
      <Alert variant="success" role="status">
        <CircleCheck aria-hidden />
        <AlertTitle>{t('overview.attention.allClear')}</AlertTitle>
        <AlertDescription>{t('overview.attention.allClearBody')}</AlertDescription>
      </Alert>
    )
  }
  return (
    <SectionPanel
      title={t('overview.attention.title')}
      subtitle={t('overview.attention.subtitle')}
      bodyClassName="p-0"
    >
      <ul className="divide-y divide-border">
        {problems.map((p) => (
          <li key={p.key} className="flex items-center gap-3 px-4 py-3">
            <span
              className={cn(
                'flex size-8 shrink-0 items-center justify-center rounded-lg',
                p.tone === 'destructive'
                  ? 'bg-destructive/10 text-destructive'
                  : 'bg-warning/15 text-warning',
              )}
            >
              <TriangleAlert className="size-4" aria-hidden />
            </span>
            <span className="min-w-0 flex-1 text-sm">{p.text}</span>
            {p.to && (
              <Link
                to={p.to}
                params={p.params}
                search={p.search}
                className={cn(buttonVariants({ variant: 'ghost', size: 'sm' }), 'shrink-0')}
              >
                <span className="hidden sm:inline">{p.linkLabel && t(p.linkLabel)}</span>
                <span className="sr-only sm:hidden">{p.linkLabel && t(p.linkLabel)}</span>
                <ChevronRight aria-hidden />
              </Link>
            )}
          </li>
        ))}
      </ul>
    </SectionPanel>
  )
}

function IntegrityPanel({ query }: { query: UseQueryResult<Integrity> }) {
  const { t, rich, e } = useI18n()
  const { show } = useErrorToast('reconcile')
  const confirm = useConfirm()
  const canRun = useCan('admin:RunMaintenance')
  const queryClient = useQueryClient()
  const reconcile = useMutation({
    mutationFn: api.reconcile,
    onSuccess: (r) => {
      toast.success(t('overview.integrity.done'), {
        description: t('overview.integrity.summary', {
          scanned: r.blobsScanned,
          fixed: r.refcountsFixed,
          merged: r.duplicatesMerged,
          bytes: formatBytes(r.bytesReclaimable),
        }),
      })
      void queryClient.invalidateQueries({ queryKey: keys.info })
      void queryClient.invalidateQueries({ queryKey: keys.integrity })
    },
    onError: (error) => show(error, t('overview.integrity.failed')),
  })
  async function run() {
    const ok = await confirm({
      title: t('overview.integrity.confirmTitle'),
      description: `${t('overview.integrity.confirmBody')} ${t('overview.integrity.confirmNote')}`,
      confirmLabel: t('overview.integrity.confirm'),
    })
    if (ok) reconcile.mutate()
  }
  return (
    <SectionPanel
      title={t('overview.integrity.title')}
      subtitle={t('overview.integrity.subtitle')}
      bodyClassName="flex flex-col gap-3"
      actions={
        canRun && (
          <Button
            variant="outline"
            size="sm"
            onClick={() => void run()}
            loading={reconcile.isPending}
          >
            <Wrench aria-hidden />
            {t('overview.integrity.reconcileNow')}
          </Button>
        )
      }
    >
      <QueryView query={query} skeleton={<FactsSkeleton />}>
        {(d) => (
          <>
            <div className="grid grid-cols-2 gap-2">
              <Stat
                label={t('overview.integrity.healthy')}
                value={formatNumber(d.summary.healthy)}
                tone="text-success"
              />
              <Stat
                label={t('overview.integrity.unverified')}
                value={formatNumber(d.summary.unverified)}
              />
              <Stat
                label={t('overview.integrity.corrupted')}
                value={formatNumber(d.summary.corrupted)}
                tone={d.summary.corrupted ? 'text-destructive' : undefined}
              />
              <Stat
                label={t('overview.integrity.missing')}
                value={formatNumber(d.summary.missing)}
                tone={d.summary.missing ? 'text-destructive' : undefined}
              />
            </div>
            <p className="text-xs text-muted-foreground">
              {rich('overview.integrity.oldestCheck', {
                time: <RelativeTime iso={d.summary.oldestVerification} />,
              })}
            </p>
            {d.damaged.length > 0 && (
              <ul className="flex flex-col gap-1.5 text-xs">
                {d.damaged.slice(0, 5).map((b) => (
                  <li key={b.blobId} className="flex min-w-0 flex-wrap items-center gap-1.5">
                    <Badge variant="destructive">{e('health', b.health)}</Badge>
                    <Code>{b.blobId}</Code>
                    <span className="text-muted-foreground">{formatBytes(b.size)}</span>
                  </li>
                ))}
              </ul>
            )}
          </>
        )}
      </QueryView>
    </SectionPanel>
  )
}

function CacheTierRow({
  name,
  explain,
  tier,
}: {
  name: string
  explain: string
  tier: CacheTierStats
}) {
  const { t } = useI18n()
  const rate = hitRate(tier.hits, tier.misses)
  return (
    <div className="flex flex-col gap-1.5">
      <div className="flex items-baseline justify-between gap-2">
        <span className="min-w-0 text-xs">
          <span className="font-medium">{name}</span>{' '}
          <span className="text-muted-foreground">{explain}</span>
        </span>
        <span className="shrink-0 text-right text-sm font-semibold tabular-nums">
          {rate === null ? t('overview.cache.noReads') : formatPercent(rate, 0)}
        </span>
      </div>
      <Progress
        aria-label={t('overview.cache.hitRate', { tier: name })}
        value={rate === null ? 0 : clampPct(rate * 100)}
        indicatorClassName="bg-info"
      />
      <span className="text-[0.6875rem] text-muted-foreground tabular-nums">
        {t('overview.cache.served', {
          hits: formatNumber(tier.hits),
          count: tier.hits + tier.misses,
        })}
      </span>
    </div>
  )
}

function PanelLink({ to, label }: { to: string; label: string }) {
  return (
    <Link to={to} className={cn(buttonVariants({ variant: 'ghost', size: 'sm' }))}>
      {label}
      <ChevronRight aria-hidden />
    </Link>
  )
}

function CachePanel({
  query,
}: {
  query: UseQueryResult<{ l1: CacheTierStats; l2: CacheTierStats }>
}) {
  const { t } = useI18n()
  return (
    <SectionPanel
      title={t('nav.cache')}
      subtitle={t('overview.cache.subtitle')}
      bodyClassName="flex flex-col gap-3"
      actions={<PanelLink to="/cache" label={t('common.details')} />}
    >
      {query.isPending ? (
        <FactsSkeleton />
      ) : query.isError ? (
        isNotConfigured(query.error) ? (
          <NotConfigured feature={t('nav.cache')} detail={t('overview.cache.notConfigured')} />
        ) : (
          <ErrorState error={query.error} onRetry={() => void query.refetch()} />
        )
      ) : (
        <>
          <CacheTierRow name="L1" explain={t('overview.cache.l1')} tier={query.data.l1} />
          <CacheTierRow name="L2" explain={t('overview.cache.l2')} tier={query.data.l2} />
        </>
      )}
    </SectionPanel>
  )
}

function ClusterPanel({ query }: { query: UseQueryResult<Cluster> }) {
  const { t } = useI18n()
  return (
    <SectionPanel
      title={t('nav.cluster')}
      subtitle={t('overview.cluster.subtitle')}
      bodyClassName="flex flex-col gap-3"
      actions={<PanelLink to="/cluster" label={t('common.details')} />}
    >
      {query.isPending ? (
        <FactsSkeleton />
      ) : query.isError ? (
        isNotConfigured(query.error) ? (
          <NotConfigured feature={t('nav.cluster')} detail={t('overview.cluster.notConfigured')} />
        ) : (
          <ErrorState error={query.error} onRetry={() => void query.refetch()} />
        )
      ) : (
        <>
          <div className="grid grid-cols-3 gap-2">
            <Stat
              label={t('overview.cluster.nodesUp')}
              value={`${query.data.nodes.filter((n) => n.live).length} / ${query.data.nodes.length}`}
              tone={
                query.data.nodes.some((n) => !n.live && n.state !== 'removed')
                  ? 'text-destructive'
                  : undefined
              }
            />
            <Stat label={t('overview.cluster.copies')} value={query.data.replicas} />
            <Stat label={t('cluster.writeQuorum')} value={query.data.writeQuorum} />
          </div>
          <Hint>
            {t('cluster.hintReplicas', { count: query.data.replicas })}{' '}
            {t('cluster.hintQuorum', { count: query.data.writeQuorum })}
          </Hint>
          {!query.data.enabled && (
            <p className="text-xs text-muted-foreground">{t('overview.cluster.off')}</p>
          )}
        </>
      )}
    </SectionPanel>
  )
}

const clampPct = (v: number): number => Math.min(100, Math.max(0, v))

/** The skeleton of a facts panel: label/value rows of the coming content. */
function FactsSkeleton() {
  return (
    <div className="flex flex-col gap-2" aria-hidden>
      {['w-24', 'w-32', 'w-20', 'w-28'].map((w) => (
        <div key={w} className="flex items-center justify-between gap-4 py-1.5">
          <Skeleton className="h-3.5 w-20" />
          <Skeleton className={cn('h-3.5', w)} />
        </div>
      ))}
    </div>
  )
}
