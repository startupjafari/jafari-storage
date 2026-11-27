import { useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { HardDrive, MemoryStick, Trash2 } from 'lucide-react';
import { api, keys } from '../api/endpoints';
import type { CacheTierStats } from '../api/types';
import { Page, PageHeader } from '../components/ui/page-header';
import { SectionPanel } from '../components/ui/section-panel';
import { Button } from '../components/ui/button';
import { Progress } from '../components/ui/progress';
import { QueryView } from '../components/states';
import { Hint, Stat } from '../components/data';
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
      toast.success('Cache purged', `L1 cleared, ${formatNumber(r.l2Removed)} L2 entries removed.`);
      void queryClient.invalidateQueries({ queryKey: keys.cache });
    },
    onError: (e) => toast.error(e, 'Purge failed'),
    onSettled: () => setConfirm(false),
  });

  return (
    <Page>
      <PageHeader
        title="Smart Cache"
        subtitle="Keeps copies of often-read data close by, so reads do not have to go to slower storage. Refreshes every 10 s."
        actions={
          cache.isSuccess && (
            <Button variant="destructive" size="md" onClick={() => setConfirm(true)} loading={purge.isPending}>
              <Trash2 aria-hidden />
              Purge cache
            </Button>
          )
        }
      />
      <Hint title="Two tiers.">
        <strong className="font-medium text-foreground">L1</strong> keeps small, hot blobs in memory: the fastest reads.{' '}
        <strong className="font-medium text-foreground">L2</strong> keeps copies of blobs that live on remote nodes or
        backends on the local disk. The <em>hit rate</em> is the share of reads answered from the cache; higher is better.
      </Hint>
      <QueryView query={cache} feature="Smart Cache" skeleton="tiles">
        {(c) => (
          <div className="grid grid-cols-1 gap-4 lg:grid-cols-2">
            <Tier
              title="L1 — memory"
              subtitle="Small hot blobs held in RAM."
              icon={<MemoryStick aria-hidden />}
              tier={c.l1}
            />
            <Tier
              title="L2 — local disk"
              subtitle="Copies of remote blobs held on this node's disk."
              icon={<HardDrive aria-hidden />}
              tier={c.l2}
            />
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
    </Page>
  );
}

function Tier({ title, subtitle, icon, tier }: { title: string; subtitle: string; icon: React.ReactNode; tier: CacheTierStats }) {
  const rate = hitRate(tier.hits, tier.misses);
  const fill = tier.capacityBytes > 0 ? (tier.bytes / tier.capacityBytes) * 100 : null;
  return (
    <SectionPanel title={title} subtitle={subtitle} icon={icon}>
      <div className="flex items-end justify-between gap-3">
        <div>
          <p className="text-xs text-muted-foreground">Hit rate</p>
          <p className="text-3xl leading-tight font-semibold tabular-nums">{rate === null ? '—' : formatPercent(rate, 0)}</p>
        </div>
        <p className="text-right text-xs text-muted-foreground">
          {rate === null ? 'No reads yet' : `${formatNumber(tier.hits)} of ${formatNumber(tier.hits + tier.misses)} reads`}
        </p>
      </div>
      <Progress label={`${title} hit rate`} value={rate === null ? null : rate * 100} indicatorClassName="bg-info" />
      <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
        <Stat label="Hits" value={formatNumber(tier.hits)} />
        <Stat label="Misses" value={formatNumber(tier.misses)} />
        <Stat label="Admitted" value={formatNumber(tier.admissions)} />
        <Stat label="Evicted" value={formatNumber(tier.evictions)} />
      </div>
      <div className="flex flex-col gap-1.5 rounded-lg bg-muted/40 px-3 py-2.5">
        <div className="flex items-baseline justify-between gap-2 text-xs">
          <span className="font-medium">Space used</span>
          <span className="text-muted-foreground tabular-nums">
            {formatBytes(tier.bytes)} of {formatBytes(tier.capacityBytes)} · {formatNumber(tier.entries)} entries
          </span>
        </div>
        <Progress label={`${title} used`} value={fill} indicatorClassName="bg-primary" />
      </div>
    </SectionPanel>
  );
}
