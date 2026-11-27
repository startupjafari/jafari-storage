import { useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { api, keys } from '../api/endpoints';
import type { CacheTierStats } from '../api/types';
import { Card, Meter, PageHeader, QueryView, Stat } from '../components/ui';
import { ConfirmDialog } from '../components/dialog';
import { useToast } from '../components/toast';
import { formatBytes, formatNumber, formatPercent, hitRate } from '../lib/format';

export function CachePage() {
  const toast = useToast();
  const queryClient = useQueryClient();
  const cache = useQuery({ queryKey: keys.cache, queryFn: api.cache, refetchInterval: 10_000 });
  const [confirm, setConfirm] = useState(false);
  const purge = useMutation({
    mutationFn: api.purgeCache,
    onSuccess: (r) => {
      toast.success(`Cache purged: L1 cleared, ${formatNumber(r.l2Removed)} L2 entries removed`);
      void queryClient.invalidateQueries({ queryKey: keys.cache });
    },
    onError: (e) => toast.error(e, 'Purge failed'),
    onSettled: () => setConfirm(false),
  });

  return (
    <>
      <PageHeader
        title="Smart Cache"
        description="L1 keeps small hot blobs in memory; L2 keeps copies of remote blobs on local disk."
        actions={
          cache.isSuccess && (
            <button
              type="button"
              className="button button-danger-outline"
              onClick={() => setConfirm(true)}
              disabled={purge.isPending}
            >
              {purge.isPending ? 'Purging…' : 'Purge cache'}
            </button>
          )
        }
      />
      <QueryView query={cache} feature="Smart Cache">
        {(c) => (
          <div className="grid grid-2">
            <Tier title="L1 — memory" tier={c.l1} />
            <Tier title="L2 — disk" tier={c.l2} />
          </div>
        )}
      </QueryView>
      {confirm && (
        <ConfirmDialog
          title="Purge the cache?"
          confirmLabel="Purge"
          danger
          busy={purge.isPending}
          onCancel={() => setConfirm(false)}
          onConfirm={() => purge.mutate()}
        >
          Both tiers are emptied. Nothing is lost (the cache only holds copies), but reads of remote blobs are slower
          until the cache warms up again.
        </ConfirmDialog>
      )}
    </>
  );
}

function Tier({ title, tier }: { title: string; tier: CacheTierStats }) {
  const rate = hitRate(tier.hits, tier.misses);
  const fill = tier.capacityBytes > 0 ? tier.bytes / tier.capacityBytes : null;
  return (
    <Card title={title}>
      <div className="stats">
        <Stat label="Hit rate" value={rate === null ? '—' : formatPercent(rate)} />
        <Stat label="Hits" value={formatNumber(tier.hits)} />
        <Stat label="Misses" value={formatNumber(tier.misses)} />
        <Stat label="Entries" value={formatNumber(tier.entries)} />
        <Stat label="Admissions" value={formatNumber(tier.admissions)} />
        <Stat label="Evictions" value={formatNumber(tier.evictions)} />
      </div>
      <div className="signal">
        <div className="row-between">
          <span>Used</span>
          <span className="muted">
            {formatBytes(tier.bytes)} of {formatBytes(tier.capacityBytes)}
          </span>
        </div>
        <Meter label={`${title} used`} value={fill} tone="info" />
      </div>
    </Card>
  );
}
