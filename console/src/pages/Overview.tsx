import { useState, type ReactNode } from 'react';
import { useMutation, useQuery, useQueryClient, type UseQueryResult } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import {
  Activity,
  Boxes,
  ChevronRight,
  Files,
  HardDrive,
  HeartPulse,
  RefreshCw,
  TriangleAlert,
  Wrench,
} from 'lucide-react';
import { api, keys } from '../api/endpoints';
import { isNotConfigured } from '../api/client';
import type { CacheTierStats, Cluster, GovernorMode, Info, Integrity, Usage } from '../api/types';
import { Page, PageHeader } from '../components/ui/page-header';
import { MetricTile } from '../components/ui/metric-tile';
import { SectionPanel } from '../components/ui/section-panel';
import { Badge, type BadgeVariant } from '../components/ui/badge';
import { Button, buttonVariants } from '../components/ui/button';
import { Progress, usageTone } from '../components/ui/progress';
import { Alert } from '../components/ui/alert';
import { ErrorState, LoadingState, NotConfigured, QueryView } from '../components/states';
import { Code, Facts, Hint, RelativeTime, Stat } from '../components/data';
import { ConfirmDialog } from '../components/dialog';
import { useToast } from '../components/toast';
import { formatBytes, formatDuration, formatNumber, formatPercent, hitRate, plural } from '../lib/format';
import { cn } from '../lib/utils';

const REFRESH = 10_000;

export const MODE_TONE: Record<GovernorMode, BadgeVariant> = {
  performance: 'success',
  balanced: 'info',
  protection: 'warning',
  critical: 'destructive',
  recovery: 'warning',
};

/** What each governor mode means for the people using the node. */
export const MODE_EXPLAIN: Record<GovernorMode, string> = {
  performance: 'Plenty of headroom: requests and background work run at full speed.',
  balanced: 'Some load: background work is paced so that requests stay fast.',
  protection: 'High load: background work is held back and new transfers are limited to keep the node responsive.',
  critical: 'Overloaded: only essential traffic is let through until pressure drops.',
  recovery: 'Pressure is dropping: limits are lifted step by step.',
};

export function OverviewPage() {
  const queryClient = useQueryClient();
  const info = useQuery({ queryKey: keys.info, queryFn: () => api.info(), refetchInterval: REFRESH });
  const usage = useQuery({ queryKey: keys.usage, queryFn: api.usage, refetchInterval: REFRESH });
  const governor = useQuery({ queryKey: keys.governor, queryFn: api.governor, refetchInterval: REFRESH });
  const integrity = useQuery({
    queryKey: keys.integrity,
    queryFn: () => api.integrity(undefined, 20),
    refetchInterval: REFRESH,
  });
  const cache = useQuery({ queryKey: keys.cache, queryFn: api.cache, refetchInterval: REFRESH });
  const cluster = useQuery({ queryKey: keys.cluster, queryFn: api.cluster, refetchInterval: REFRESH });
  const encryption = useQuery({ queryKey: keys.encryption, queryFn: api.encryption, refetchInterval: REFRESH });
  const jobs = useQuery({ queryKey: keys.jobs({ summary: true }), queryFn: () => api.jobs({ limit: 1 }), refetchInterval: REFRESH });
  const migrations = useQuery({ queryKey: keys.migrations, queryFn: api.migrations, refetchInterval: REFRESH });

  const objects = usage.data?.buckets.reduce((n, b) => n + b.objects, 0);
  const logical = usage.data?.buckets.reduce((n, b) => n + b.bytes, 0);
  const enc = encryption.data;
  const saved = enc && enc.logicalBytes > 0 ? Math.max(0, 1 - enc.storedBytes / enc.logicalBytes) : null;
  const damaged = integrity.data ? integrity.data.summary.corrupted + integrity.data.summary.missing : null;
  const quotas = usage.data ? usage.data.buckets.filter((b) => b.quota).length : 0;
  const refreshing = [info, usage, governor, integrity].some((q) => q.isFetching);

  return (
    <Page>
      <PageHeader
        title="Overview"
        subtitle="How this node is doing right now. Refreshes every 10 seconds."
        actions={
          <Button
            variant="outline"
            size="md"
            onClick={() => void queryClient.invalidateQueries()}
            disabled={refreshing}
          >
            <RefreshCw aria-hidden className={cn(refreshing && 'animate-spin')} />
            Refresh
          </Button>
        }
      />

      <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 xl:grid-cols-4 sh-stagger">
        <MetricTile
          icon={Files}
          label="Objects"
          to="/buckets"
          loading={usage.isPending}
          value={objects === undefined ? '—' : formatNumber(objects)}
          hint={info.data ? `${plural(info.data.store.objectVersions, 'version')} kept, old versions included` : undefined}
        />
        <MetricTile
          icon={HardDrive}
          tone="text-info"
          label="Storage used by objects"
          loading={usage.isPending}
          value={logical === undefined ? '—' : formatBytes(logical)}
          hint={
            enc
              ? `${formatBytes(enc.storedBytes)} on disk after compression${saved !== null ? ` (${formatPercent(saved, 0)} saved)` : ''}`
              : undefined
          }
        />
        <MetricTile
          icon={Boxes}
          tone="text-chart-3"
          label="Buckets"
          to="/buckets"
          loading={info.isPending}
          value={info.data ? formatNumber(info.data.store.buckets) : '—'}
          hint={usage.data ? (quotas ? `${plural(quotas, 'bucket')} with a quota` : 'No bucket has a quota') : undefined}
        />
        <MetricTile
          icon={HeartPulse}
          tone={damaged ? 'text-destructive' : 'text-success'}
          label="Data health"
          loading={integrity.isPending}
          value={damaged === null ? '—' : damaged === 0 ? 'Healthy' : `${formatNumber(damaged)} damaged`}
          valueTone={damaged ? 'text-destructive' : undefined}
          hint={
            integrity.data ? (
              <>
                {plural(integrity.data.summary.healthy, 'blob')} verified · oldest check{' '}
                <RelativeTime iso={integrity.data.summary.oldestVerification} />
              </>
            ) : undefined
          }
        />
      </div>

      <Attention
        info={info.data}
        usage={usage.data}
        integrity={integrity.data}
        cluster={cluster.data}
        failedJobs={jobs.data?.counts.failed ?? 0}
        failedMigrations={migrations.data?.migrations.filter((m) => m.state === 'failed').length ?? 0}
        governorMode={governor.data?.mode}
        ready={info.isSuccess && usage.isSuccess && integrity.isSuccess}
      />

      <div className="grid grid-cols-1 gap-4 lg:grid-cols-3">
        <SectionPanel
          className="lg:col-span-2"
          icon={<Activity aria-hidden />}
          title="Load"
          subtitle="The governor watches CPU, memory, disk and latency, and slows background work when the node is busy."
          actions={governor.data && <ModeBadge mode={governor.data.mode} />}
        >
          <QueryView query={governor} skeleton="facts">
            {(g) => (
              <>
                <p className="text-sm">
                  {MODE_EXPLAIN[g.mode] ?? 'Unknown mode.'}{' '}
                  <span className="text-muted-foreground">
                    In this mode for {formatDuration(g.sinceSecs)} · {plural(g.transitions, 'mode change')} since start.
                  </span>
                </p>
                <div className="flex flex-col gap-1.5">
                  <div className="flex items-center justify-between text-xs">
                    <span className="font-medium">Overall pressure</span>
                    <span className="tabular-nums text-muted-foreground">{formatPercent(g.pressure, 0)}</span>
                  </div>
                  <Progress
                    label="Overall pressure"
                    value={g.pressure * 100}
                    indicatorClassName={usageTone(g.pressure * 100)}
                  />
                </div>
                <div className="grid grid-cols-2 gap-2 md:grid-cols-4">
                  <Signal label="CPU" value={g.signals.cpu} />
                  <Signal label="Memory" value={g.signals.memory} />
                  <Signal label="Disk" value={g.signals.disk} />
                  <Stat
                    label="Latency"
                    value={g.signals.latencyMs === null ? '—' : `${g.signals.latencyMs.toFixed(0)} ms`}
                  />
                </div>
                <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-muted-foreground">
                  <span>
                    Uploads in flight{' '}
                    <span className="font-medium text-foreground tabular-nums">
                      {g.transfers.uploadsInFlight} / {g.transfers.maxConcurrentUploads}
                    </span>
                  </span>
                  <span>
                    Downloads in flight{' '}
                    <span className="font-medium text-foreground tabular-nums">
                      {g.transfers.downloadsInFlight} / {g.transfers.maxConcurrentDownloads}
                    </span>
                  </span>
                  {g.background.map((b) => (
                    <span key={b.class}>
                      Background “{b.class}”{' '}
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

        <SectionPanel title="This node" subtitle="Version, where it runs and how much disk is left.">
          <QueryView query={info} skeleton="facts">
            {(i) => <NodeFacts i={i} />}
          </QueryView>
        </SectionPanel>
      </div>

      <div className="grid grid-cols-1 gap-4 lg:grid-cols-3">
        <IntegrityPanel query={integrity} />
        <CachePanel query={cache} />
        <ClusterPanel query={cluster} />
      </div>
    </Page>
  );
}

export function ModeBadge({ mode }: { mode: GovernorMode }) {
  return (
    <Badge variant={MODE_TONE[mode] ?? 'secondary'}>
      <span className="sr-only">Governor mode: </span>
      <span className="capitalize">{mode}</span>
    </Badge>
  );
}

function Signal({ label, value }: { label: string; value: number | null }) {
  return (
    <div className="flex min-w-0 flex-col gap-1.5 rounded-lg bg-muted/40 px-3 py-2">
      <div className="flex items-baseline justify-between gap-2">
        <span className="text-xs text-muted-foreground">{label}</span>
        <span className="text-sm font-semibold tabular-nums">{formatPercent(value, 0)}</span>
      </div>
      <Progress
        label={label}
        value={value === null ? null : value * 100}
        className="h-1.5"
        indicatorClassName={usageTone(value === null ? null : value * 100)}
      />
    </div>
  );
}

function NodeFacts({ i }: { i: Info }) {
  const used = i.capacity && i.capacity.totalBytes > 0 ? (1 - i.capacity.availableBytes / i.capacity.totalBytes) * 100 : null;
  return (
    <>
      <Facts
        items={[
          ['Version', `${i.product} ${i.version}`],
          ['Mode', <span key="m" className="capitalize">{i.mode}</span>],
          ['Region', i.region],
          ['Uptime', formatDuration(i.uptimeSeconds)],
          ['Metadata store', i.backends.metadata],
          ['Blob store', i.backends.blobs],
        ]}
      />
      {i.capacity && (
        <div className="flex flex-col gap-1.5 rounded-lg bg-muted/40 px-3 py-2.5">
          <div className="flex items-baseline justify-between gap-2 text-xs">
            <span className="font-medium">Disk</span>
            <span className="text-muted-foreground tabular-nums">
              {formatBytes(i.capacity.totalBytes - i.capacity.availableBytes)} used of {formatBytes(i.capacity.totalBytes)}
            </span>
          </div>
          <Progress label="Disk used" value={used} indicatorClassName={usageTone(used)} />
          <span className="text-[0.6875rem] text-muted-foreground">{formatBytes(i.capacity.availableBytes)} free</span>
        </div>
      )}
    </>
  );
}

interface Problem {
  key: string;
  tone: 'warning' | 'destructive';
  text: ReactNode;
  to?: string;
  search?: Record<string, string | undefined>;
  params?: Record<string, string>;
  linkLabel?: string;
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
  info: Info | undefined;
  usage: Usage | undefined;
  integrity: Integrity | undefined;
  cluster: Cluster | undefined;
  failedJobs: number;
  failedMigrations: number;
  governorMode: GovernorMode | undefined;
  ready: boolean;
}) {
  const problems: Problem[] = [];
  for (const b of integrity?.damaged.slice(0, 3) ?? []) {
    const ref = b.affects[0];
    problems.push({
      key: `blob:${b.blobId}`,
      tone: 'destructive',
      text: (
        <>
          A blob is <strong className="font-medium">{b.health}</strong>
          {ref ? (
            <>
              {' '}
              — it holds <Code>{`${ref.bucket}/${ref.key}`}</Code>
              {b.affects.length > 1 && ` and ${b.affects.length - 1} more`}
            </>
          ) : null}
        </>
      ),
      ...(ref
        ? {
            to: '/buckets/$bucket',
            params: { bucket: ref.bucket },
            search: { prefix: ref.key.includes('/') ? ref.key.slice(0, ref.key.lastIndexOf('/') + 1) : undefined, key: ref.key },
            linkLabel: 'Open object',
          }
        : {}),
    });
  }
  const extraDamaged = (integrity?.summary.corrupted ?? 0) + (integrity?.summary.missing ?? 0) - Math.min(3, integrity?.damaged.length ?? 0);
  if (extraDamaged > 0) {
    problems.push({ key: 'more-damaged', tone: 'destructive', text: `${plural(extraDamaged, 'more damaged blob')} (see Integrity below)` });
  }
  const down = cluster?.nodes.filter((n) => !n.live && n.state !== 'removed') ?? [];
  if (down.length > 0) {
    problems.push({
      key: 'nodes-down',
      tone: 'destructive',
      text: `${plural(down.length, 'node')} not answering: ${down.map((n) => n.id).join(', ')}`,
      to: '/cluster',
      linkLabel: 'Open cluster',
    });
  }
  if (failedJobs > 0) {
    problems.push({
      key: 'jobs',
      tone: 'warning',
      text: `${plural(failedJobs, 'background job')} failed (thumbnails, renditions, expiry…)`,
      to: '/intents',
      linkLabel: 'Review jobs',
    });
  }
  if (failedMigrations > 0) {
    problems.push({
      key: 'migrations',
      tone: 'warning',
      text: `${plural(failedMigrations, 'migration')} stopped with an error`,
      to: '/migrations',
      linkLabel: 'Open migrations',
    });
  }
  for (const b of usage?.buckets ?? []) {
    const q = b.quota;
    if (!q || !b.name) continue;
    const share = Math.max(
      q.maxBytes ? b.bytes / q.maxBytes : 0,
      q.maxObjects ? b.objects / q.maxObjects : 0,
    );
    if (share >= 0.9) {
      problems.push({
        key: `quota:${b.name}`,
        tone: share >= 1 ? 'destructive' : 'warning',
        text: (
          <>
            Bucket <Code>{b.name}</Code> is at {formatPercent(share, 0)} of its quota
          </>
        ),
        to: '/buckets/$bucket',
        params: { bucket: b.name },
        linkLabel: 'Open bucket',
      });
    }
  }
  if (info?.capacity && info.capacity.totalBytes > 0) {
    const used = 1 - info.capacity.availableBytes / info.capacity.totalBytes;
    if (used >= 0.9) {
      problems.push({
        key: 'disk',
        tone: used >= 0.97 ? 'destructive' : 'warning',
        text: `The node's disk is ${formatPercent(used, 0)} full`,
      });
    }
  }
  if (governorMode === 'critical' || governorMode === 'protection') {
    problems.push({
      key: 'governor',
      tone: governorMode === 'critical' ? 'destructive' : 'warning',
      text:
        governorMode === 'critical'
          ? 'The node is overloaded (governor in critical mode): only essential traffic is let through until pressure drops.'
          : 'The node is under high load (governor in protection mode): background work is held back.',
    });
  }
  if (!ready) return null;
  if (problems.length === 0) {
    return (
      <Alert variant="success" title="All clear">
        No damaged data, failed jobs or migrations, unreachable nodes or full quotas.
      </Alert>
    );
  }
  return (
    <SectionPanel
      icon={<TriangleAlert aria-hidden />}
      title="Needs attention"
      subtitle="Problems found on this node, newest checks first. Each links to where it can be fixed."
      flush
    >
      <ul className="divide-y divide-border">
        {problems.map((p) => (
          <li key={p.key} className="flex items-center gap-3 px-4 py-3">
            <span
              className={cn(
                'flex size-8 shrink-0 items-center justify-center rounded-lg',
                p.tone === 'destructive' ? 'bg-destructive/10 text-destructive' : 'bg-warning/15 text-warning',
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
                <span className="hidden sm:inline">{p.linkLabel}</span>
                <span className="sr-only sm:hidden">{p.linkLabel}</span>
                <ChevronRight aria-hidden />
              </Link>
            )}
          </li>
        ))}
      </ul>
    </SectionPanel>
  );
}

function IntegrityPanel({ query }: { query: UseQueryResult<Integrity> }) {
  const toast = useToast();
  const queryClient = useQueryClient();
  const [confirm, setConfirm] = useState(false);
  const reconcile = useMutation({
    mutationFn: api.reconcile,
    onSuccess: (r) => {
      toast.success(
        'Reconciliation finished',
        `${formatNumber(r.blobsScanned)} blobs scanned, ${formatNumber(r.refcountsFixed)} reference counts fixed, ${formatNumber(r.duplicatesMerged)} duplicates merged (${formatBytes(r.bytesReclaimable)} reclaimable).`,
      );
      void queryClient.invalidateQueries({ queryKey: keys.info });
      void queryClient.invalidateQueries({ queryKey: keys.integrity });
    },
    onError: (e) => toast.error(e, 'Reconcile failed'),
    onSettled: () => setConfirm(false),
  });
  return (
    <SectionPanel
      title="Integrity"
      subtitle="Stored blobs are re-read in the background and checked against their checksums."
      actions={
        <Button variant="outline" size="sm" onClick={() => setConfirm(true)} loading={reconcile.isPending}>
          <Wrench aria-hidden />
          Reconcile now
        </Button>
      }
    >
      <QueryView query={query} skeleton="facts">
        {(d) => (
          <>
            <div className="grid grid-cols-2 gap-2">
              <Stat label="Healthy" value={formatNumber(d.summary.healthy)} tone="text-success" />
              <Stat label="Not yet checked" value={formatNumber(d.summary.unverified)} />
              <Stat
                label="Corrupted"
                value={formatNumber(d.summary.corrupted)}
                tone={d.summary.corrupted ? 'text-destructive' : undefined}
              />
              <Stat
                label="Missing"
                value={formatNumber(d.summary.missing)}
                tone={d.summary.missing ? 'text-destructive' : undefined}
              />
            </div>
            <p className="text-xs text-muted-foreground">
              Oldest check: <RelativeTime iso={d.summary.oldestVerification} />
            </p>
            {d.damaged.length > 0 && (
              <ul className="flex flex-col gap-1.5 text-xs">
                {d.damaged.slice(0, 5).map((b) => (
                  <li key={b.blobId} className="flex min-w-0 flex-wrap items-center gap-1.5">
                    <Badge variant="destructive">{b.health}</Badge>
                    <Code>{b.blobId}</Code>
                    <span className="text-muted-foreground">{formatBytes(b.size)}</span>
                  </li>
                ))}
              </ul>
            )}
          </>
        )}
      </QueryView>
      {confirm && (
        <ConfirmDialog
          title="Run reconciliation now?"
          confirmLabel="Reconcile"
          busy={reconcile.isPending}
          onConfirm={() => reconcile.mutate()}
          onCancel={() => setConfirm(false)}
        >
          <p>
            Recounts how many objects use each blob and merges duplicate blobs, so that space held by nothing can be
            reclaimed. No object is changed.
          </p>
          <p>It reads the whole metadata store and may take a while on large nodes.</p>
        </ConfirmDialog>
      )}
    </SectionPanel>
  );
}

function CacheTierRow({ name, explain, tier }: { name: string; explain: string; tier: CacheTierStats }) {
  const rate = hitRate(tier.hits, tier.misses);
  return (
    <div className="flex flex-col gap-1.5">
      <div className="flex items-baseline justify-between gap-2">
        <span className="text-xs">
          <span className="font-medium">{name}</span> <span className="text-muted-foreground">{explain}</span>
        </span>
        <span className="text-sm font-semibold tabular-nums">{rate === null ? 'no reads yet' : formatPercent(rate, 0)}</span>
      </div>
      <Progress label={`${name} hit rate`} value={rate === null ? null : rate * 100} indicatorClassName="bg-info" />
      <span className="text-[0.6875rem] text-muted-foreground tabular-nums">
        {formatNumber(tier.hits)} of {formatNumber(tier.hits + tier.misses)} reads served from the cache
      </span>
    </div>
  );
}

function PanelLink({ to, label }: { to: string; label: string }) {
  return (
    <Link to={to} className={cn(buttonVariants({ variant: 'ghost', size: 'sm' }))}>
      {label}
      <ChevronRight aria-hidden />
    </Link>
  );
}

function CachePanel({ query }: { query: UseQueryResult<{ l1: CacheTierStats; l2: CacheTierStats }> }) {
  return (
    <SectionPanel
      title="Smart Cache"
      subtitle="How often reads were answered from the cache instead of slower storage."
      actions={<PanelLink to="/cache" label="Details" />}
    >
      {query.isPending ? (
        <LoadingState shape="facts" />
      ) : query.isError ? (
        isNotConfigured(query.error) ? (
          <NotConfigured feature="Smart Cache" compact detail="Reads go straight to storage. It is enabled together with placement." />
        ) : (
          <ErrorState error={query.error} onRetry={() => void query.refetch()} />
        )
      ) : (
        <>
          <CacheTierRow name="L1" explain="memory" tier={query.data.l1} />
          <CacheTierRow name="L2" explain="local disk" tier={query.data.l2} />
        </>
      )}
    </SectionPanel>
  );
}

function ClusterPanel({ query }: { query: UseQueryResult<Cluster> }) {
  return (
    <SectionPanel
      title="Cluster"
      subtitle="The nodes that share the data and how many copies of each blob are kept."
      actions={<PanelLink to="/cluster" label="Details" />}
    >
      {query.isPending ? (
        <LoadingState shape="facts" />
      ) : query.isError ? (
        isNotConfigured(query.error) ? (
          <NotConfigured
            feature="Cluster"
            compact
            detail="This node runs standalone: every blob has one copy, on this node."
          />
        ) : (
          <ErrorState error={query.error} onRetry={() => void query.refetch()} />
        )
      ) : (
        <>
          <div className="grid grid-cols-3 gap-2">
            <Stat
              label="Nodes up"
              value={`${query.data.nodes.filter((n) => n.live).length} / ${query.data.nodes.length}`}
              tone={query.data.nodes.some((n) => !n.live && n.state !== 'removed') ? 'text-destructive' : undefined}
            />
            <Stat label="Copies" value={query.data.replicas} />
            <Stat label="Write quorum" value={query.data.writeQuorum} />
          </div>
          <Hint>
            Each blob is kept on {plural(query.data.replicas, 'node')}. An upload is confirmed once{' '}
            {plural(query.data.writeQuorum, 'copy', 'copies')} {query.data.writeQuorum === 1 ? 'is' : 'are'} written
            (the write quorum); the rest follow in the background.
          </Hint>
          {!query.data.enabled && (
            <p className="text-xs text-muted-foreground">Clustering is off: this node works on its own.</p>
          )}
        </>
      )}
    </SectionPanel>
  );
}
