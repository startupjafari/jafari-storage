import { useState } from 'react';
import { useMutation, useQuery, useQueryClient, type UseQueryResult } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { api, keys } from '../api/endpoints';
import { isNotConfigured } from '../api/client';
import type { CacheTierStats, GovernorMode, Integrity } from '../api/types';
import {
  Badge,
  Bytes,
  Card,
  ErrorState,
  Facts,
  Loading,
  Meter,
  PageHeader,
  QueryView,
  RelativeTime,
  Stat,
  type Tone,
} from '../components/ui';
import { ConfirmDialog } from '../components/dialog';
import { useToast } from '../components/toast';
import { formatBytes, formatDuration, formatNumber, formatPercent, hitRate } from '../lib/format';

const REFRESH = 10_000;

export const MODE_TONE: Record<GovernorMode, Tone> = {
  performance: 'good',
  balanced: 'info',
  protection: 'warn',
  critical: 'bad',
  recovery: 'warn',
};

export function OverviewPage() {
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

  return (
    <>
      <PageHeader title="Overview" description="This node at a glance. Refreshes every 10 seconds." />
      <div className="grid grid-2">
        <Card title="Node">
          <QueryView query={info}>
            {(i) => (
              <>
                <Facts
                  items={[
                    ['Product', `${i.product} ${i.version}`],
                    ['Mode', i.mode],
                    ['Region', i.region],
                    ['Uptime', formatDuration(i.uptimeSeconds)],
                    ['Started', <RelativeTime key="s" iso={i.startedAt} />],
                    ['Metadata', i.backends.metadata],
                    ['Blob store', i.backends.blobs],
                  ]}
                />
                {i.capacity && (
                  <div className="capacity">
                    <div className="row-between">
                      <span>Disk</span>
                      <span className="muted">
                        {formatBytes(i.capacity.totalBytes - i.capacity.availableBytes)} used of{' '}
                        {formatBytes(i.capacity.totalBytes)}
                      </span>
                    </div>
                    <Meter
                      label="Disk used"
                      value={
                        i.capacity.totalBytes > 0
                          ? 1 - i.capacity.availableBytes / i.capacity.totalBytes
                          : null
                      }
                    />
                  </div>
                )}
              </>
            )}
          </QueryView>
        </Card>

        <Card title="Store">
          <QueryView query={info}>
            {(i) => (
              <div className="stats">
                <Stat label="Buckets" value={formatNumber(i.store.buckets)} />
                <Stat label="Object versions" value={formatNumber(i.store.objectVersions)} />
                <Stat label="Blobs" value={formatNumber(i.store.blobs)} hint={formatBytes(i.store.blobBytes)} />
                <Stat label="Pending blobs" value={formatNumber(i.store.pendingBlobs)} />
                <Stat label="Garbage blobs" value={formatNumber(i.store.garbageBlobs)} />
                <Stat label="Multipart uploads" value={formatNumber(i.store.multipartUploads)} />
                <Stat label="Outbox backlog" value={formatNumber(i.store.outboxBacklog)} />
              </div>
            )}
          </QueryView>
        </Card>

        <Card title="Usage" actions={<Link to="/buckets">Buckets →</Link>}>
          <QueryView query={usage}>
            {(u) => {
              const objects = u.buckets.reduce((n, b) => n + b.objects, 0);
              const bytes = u.buckets.reduce((n, b) => n + b.bytes, 0);
              const quotas = u.buckets.filter((b) => b.quota).length + u.tenants.filter((t) => t.quota).length;
              return (
                <div className="stats">
                  <Stat label="Logical bytes" value={<Bytes value={bytes} />} />
                  <Stat label="Objects" value={formatNumber(objects)} />
                  <Stat label="Tenants" value={formatNumber(u.tenants.length)} />
                  <Stat label="Quotas set" value={formatNumber(quotas)} />
                </div>
              );
            }}
          </QueryView>
        </Card>

        <Card title="Governor">
          <QueryView query={governor}>
            {(g) => (
              <>
                <div className="row-between">
                  <span>
                    Mode <Badge tone={MODE_TONE[g.mode] ?? 'neutral'}>{g.mode}</Badge>
                  </span>
                  <span className="muted">
                    for {formatDuration(g.sinceSecs)} · {formatNumber(g.transitions)} transitions
                  </span>
                </div>
                <div className="signal">
                  <div className="row-between">
                    <span>Pressure</span>
                    <span>{formatPercent(g.pressure)}</span>
                  </div>
                  <Meter label="Pressure" value={g.pressure} />
                </div>
                <div className="stats stats-compact">
                  <Stat label="CPU" value={formatPercent(g.signals.cpu)} />
                  <Stat label="Memory" value={formatPercent(g.signals.memory)} />
                  <Stat label="Disk" value={formatPercent(g.signals.disk)} />
                  <Stat
                    label="Latency"
                    value={g.signals.latencyMs === null ? '—' : `${g.signals.latencyMs.toFixed(0)} ms`}
                  />
                  <Stat
                    label="Uploads"
                    value={`${g.transfers.uploadsInFlight} / ${g.transfers.maxConcurrentUploads}`}
                  />
                  <Stat
                    label="Downloads"
                    value={`${g.transfers.downloadsInFlight} / ${g.transfers.maxConcurrentDownloads}`}
                  />
                </div>
                {g.background.length > 0 && (
                  <p className="muted small">
                    Background:{' '}
                    {g.background.map((b) => `${b.class} ${b.running}/${b.slots}`).join(' · ')}
                  </p>
                )}
              </>
            )}
          </QueryView>
        </Card>

        <IntegrityCard query={integrity} />

        <Card title="Smart Cache" actions={<Link to="/cache">Cache →</Link>}>
          {cache.isPending ? (
            <Loading />
          ) : cache.isError ? (
            isNotConfigured(cache.error) ? (
              <p className="muted">Not configured on this node.</p>
            ) : (
              <ErrorState error={cache.error} onRetry={() => void cache.refetch()} />
            )
          ) : (
            <div className="stats">
              <HitRate label="L1 (memory) hit rate" tier={cache.data.l1} />
              <HitRate label="L2 (disk) hit rate" tier={cache.data.l2} />
            </div>
          )}
        </Card>

        <Card title="Cluster" actions={<Link to="/cluster">Cluster →</Link>}>
          {cluster.isPending ? (
            <Loading />
          ) : cluster.isError ? (
            isNotConfigured(cluster.error) ? (
              <p className="muted">Not configured on this node (standalone).</p>
            ) : (
              <ErrorState error={cluster.error} onRetry={() => void cluster.refetch()} />
            )
          ) : (
            <div className="stats">
              <Stat label="Clustering" value={cluster.data.enabled ? 'on' : 'off'} />
              <Stat label="Nodes" value={formatNumber(cluster.data.nodes.length)} />
              <Stat
                label="Live"
                value={formatNumber(cluster.data.nodes.filter((n) => n.live).length)}
              />
              <Stat label="Replicas" value={cluster.data.replicas} hint={`write quorum ${cluster.data.writeQuorum}`} />
            </div>
          )}
        </Card>
      </div>
    </>
  );
}

function HitRate({ label, tier }: { label: string; tier: CacheTierStats }) {
  const rate = hitRate(tier.hits, tier.misses);
  return (
    <Stat
      label={label}
      value={rate === null ? '—' : formatPercent(rate)}
      hint={`${formatNumber(tier.hits)} hits · ${formatBytes(tier.bytes)} of ${formatBytes(tier.capacityBytes)}`}
    />
  );
}

function IntegrityCard({ query }: { query: UseQueryResult<Integrity> }) {
  const toast = useToast();
  const queryClient = useQueryClient();
  const [confirm, setConfirm] = useState(false);
  const reconcile = useMutation({
    mutationFn: api.reconcile,
    onSuccess: (r) => {
      toast.success(
        `Reconciled: ${formatNumber(r.blobsScanned)} blobs scanned, ${formatNumber(r.refcountsFixed)} reference counts fixed, ${formatNumber(r.duplicatesMerged)} duplicates merged (${formatBytes(r.bytesReclaimable)} reclaimable).`,
      );
      void queryClient.invalidateQueries({ queryKey: keys.info });
      void queryClient.invalidateQueries({ queryKey: keys.integrity });
    },
    onError: (e) => toast.error(e, 'Reconcile failed'),
    onSettled: () => setConfirm(false),
  });
  return (
    <Card
      title="Integrity"
      actions={
        <button
          type="button"
          className="button button-small"
          onClick={() => setConfirm(true)}
          disabled={reconcile.isPending}
        >
          {reconcile.isPending ? 'Reconciling…' : 'Reconcile now'}
        </button>
      }
    >
      <QueryView query={query}>
        {(d) => (
          <>
            <div className="stats stats-compact">
              <Stat label="Healthy" value={formatNumber(d.summary.healthy)} />
              <Stat label="Unverified" value={formatNumber(d.summary.unverified)} />
              <Stat label="Corrupted" value={<span className={d.summary.corrupted ? 'text-bad' : ''}>{formatNumber(d.summary.corrupted)}</span>} />
              <Stat label="Missing" value={<span className={d.summary.missing ? 'text-bad' : ''}>{formatNumber(d.summary.missing)}</span>} />
            </div>
            <p className="muted small">
              Oldest verification: <RelativeTime iso={d.summary.oldestVerification} />
            </p>
            {d.damaged.length > 0 && (
              <ul className="list-plain small">
                {d.damaged.slice(0, 5).map((b) => (
                  <li key={b.blobId}>
                    <Badge tone="bad">{b.health}</Badge> <code>{b.blobId}</code> · {formatBytes(b.size)}
                    {b.affects.length > 0 && (
                      <span className="muted">
                        {' '}
                        — {b.affects
                          .slice(0, 2)
                          .map((a) => `${a.bucket}/${a.key}`)
                          .join(', ')}
                        {b.affects.length > 2 ? ` +${b.affects.length - 2}` : ''}
                      </span>
                    )}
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
          Recounts every blob&apos;s references and merges duplicate blobs. It reads the whole metadata store and
          may take a while on large nodes.
        </ConfirmDialog>
      )}
    </Card>
  );
}
