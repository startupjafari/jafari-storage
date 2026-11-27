import { useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Copy as CopyIcon, MapPin, Network, Server, ShieldCheck } from 'lucide-react';
import { api, keys } from '../api/endpoints';
import type { ClusterNode, NodeState } from '../api/types';
import { Page, PageHeader } from '../components/ui/page-header';
import { SectionPanel } from '../components/ui/section-panel';
import { MetricTile } from '../components/ui/metric-tile';
import { Badge, type BadgeVariant } from '../components/ui/badge';
import { Button } from '../components/ui/button';
import { EmptyState } from '../components/ui/empty-state';
import { Progress, usageTone } from '../components/ui/progress';
import {
  Table,
  TableActions,
  TableBody,
  TableCell,
  TableContainer,
  TableHead,
  TableHeader,
  TableRow,
} from '../components/ui/table';
import { QueryView } from '../components/states';
import { Bytes, Code, Facts, Hint, None, RelativeTime } from '../components/data';
import { ConfirmDialog } from '../components/dialog';
import { useToast } from '../components/toast';
import { formatBytes, formatNumber, plural } from '../lib/format';

const STATE_TONE: Record<NodeState, BadgeVariant> = { active: 'success', draining: 'warning', removed: 'secondary' };

const TRANSITIONS: Record<NodeState, { to: NodeState; label: string; explain: string; danger: boolean }[]> = {
  active: [
    {
      to: 'draining',
      label: 'Drain',
      explain: 'The node keeps serving reads but receives no new copies; its data moves to other nodes.',
      danger: false,
    },
    {
      to: 'removed',
      label: 'Remove',
      explain: 'The node leaves the cluster. Drain it first so that no copies are lost.',
      danger: true,
    },
  ],
  draining: [
    { to: 'active', label: 'Activate', explain: 'The node receives new copies again.', danger: false },
    {
      to: 'removed',
      label: 'Remove',
      explain: 'The node leaves the cluster. Make sure draining has moved its copies away first.',
      danger: true,
    },
  ],
  removed: [
    { to: 'active', label: 'Activate', explain: 'The node rejoins the cluster and receives new copies.', danger: false },
  ],
};

export function ClusterPage() {
  const cluster = useQuery({ queryKey: keys.cluster, queryFn: api.cluster, refetchInterval: 10_000 });
  return (
    <Page>
      <PageHeader
        title="Cluster"
        subtitle="The nodes that keep copies of the data, whether they are up, and where copies live. Refreshes every 10 s."
      />
      <QueryView
        query={cluster}
        feature="Placement (cluster)"
        skeleton="tiles"
        notConfiguredDetail="This node runs standalone: it keeps one copy of every blob on its own disk. Enable placement in the node configuration to run several nodes together."
      >
        {(c) => {
          const up = c.nodes.filter((n) => n.live).length;
          const down = c.nodes.filter((n) => !n.live && n.state !== 'removed').length;
          return (
            <>
              <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 xl:grid-cols-4 sh-stagger">
                <MetricTile
                  icon={Server}
                  tone={down ? 'text-destructive' : 'text-success'}
                  label="Nodes up"
                  value={`${up} / ${c.nodes.length}`}
                  hint={down ? `${plural(down, 'node')} not answering` : 'All registered nodes answer'}
                />
                <MetricTile icon={CopyIcon} label="Copies of each blob" value={c.replicas} hint="Replicas" />
                <MetricTile icon={ShieldCheck} tone="text-info" label="Write quorum" value={c.writeQuorum} hint="Copies written before an upload is confirmed" />
                <MetricTile
                  icon={Network}
                  tone="text-chart-3"
                  label="Clustering"
                  value={c.enabled ? 'On' : 'Off'}
                  hint={c.enabled ? `Nodes time out after ${c.nodeTimeoutSecs} s` : 'This node works on its own'}
                />
              </div>
              <Hint title="Copies and quorum.">
                Each blob is stored on {plural(c.replicas, 'node')}. An upload is confirmed as soon as{' '}
                {plural(c.writeQuorum, 'copy', 'copies')} {c.writeQuorum === 1 ? 'is' : 'are'} written; the remaining
                copies are made in the background. <strong className="font-medium text-foreground">Drain</strong> a node
                before taking it away: it keeps serving reads while its copies move elsewhere.
              </Hint>
              <SectionPanel
                icon={<Server aria-hidden />}
                title={`Nodes (${c.nodes.length})`}
                subtitle="A node is “down” when it has not sent a heartbeat within the node timeout."
                flush
              >
                {c.nodes.length === 0 ? (
                  <EmptyState className="m-4" icon={<Server />} title="No nodes registered" description="Nodes register themselves when they start with placement enabled." />
                ) : (
                  <TableContainer label="Nodes">
                    <Table>
                      <TableHeader>
                        <TableRow>
                          <TableHead>Node</TableHead>
                          <TableHead className="hidden md:table-cell">Zone</TableHead>
                          <TableHead className="hidden md:table-cell">Jurisdiction</TableHead>
                          <TableHead numeric className="hidden xl:table-cell">
                            Weight
                          </TableHead>
                          <TableHead>State</TableHead>
                          <TableHead className="hidden lg:table-cell">Capacity</TableHead>
                          <TableHead className="hidden sm:table-cell">Heartbeat</TableHead>
                          <TableHead>
                            <span className="sr-only">Actions</span>
                          </TableHead>
                        </TableRow>
                      </TableHeader>
                      <TableBody>
                        {c.nodes.map((n) => (
                          <NodeRow key={n.id} node={n} self={n.id === c.node.id} />
                        ))}
                      </TableBody>
                    </Table>
                  </TableContainer>
                )}
              </SectionPanel>
              <div className="grid grid-cols-1 gap-4 lg:grid-cols-3">
                <SectionPanel title="This node" subtitle="The node serving this console.">
                  <Facts
                    items={[
                      ['Node ID', <Code key="id">{c.node.id}</Code>],
                      ['Zone', c.node.zone],
                      ['Jurisdiction', c.node.jurisdiction],
                      ['Internal URL', c.node.url || <None key="u">not set</None>],
                      ['Node timeout', `${c.nodeTimeoutSecs} s`],
                    ]}
                  />
                </SectionPanel>
                <SectionPanel
                  className="lg:col-span-2"
                  icon={<MapPin aria-hidden />}
                  title="Copies per location"
                  subtitle="Where copies of blobs are kept: on nodes (node:…) or on external backends (backend:…)."
                  flush
                >
                  {c.locations.length === 0 ? (
                    <EmptyState className="m-4" title="No placement records yet" description="They appear as soon as data is stored." />
                  ) : (
                    <TableContainer label="Copies per location">
                      <Table>
                        <TableHeader>
                          <TableRow>
                            <TableHead>Location</TableHead>
                            <TableHead numeric>Blobs</TableHead>
                            <TableHead numeric>Bytes</TableHead>
                            <TableHead numeric>Damaged</TableHead>
                          </TableRow>
                        </TableHeader>
                        <TableBody>
                          {c.locations.map((l) => (
                            <TableRow key={l.location}>
                              <TableCell>
                                <Code>{l.location}</Code>
                              </TableCell>
                              <TableCell numeric>{formatNumber(l.blobs)}</TableCell>
                              <TableCell numeric>
                                <Bytes value={l.bytes} />
                              </TableCell>
                              <TableCell numeric className={l.damaged ? 'font-medium text-destructive' : 'text-muted-foreground'}>
                                {formatNumber(l.damaged)}
                              </TableCell>
                            </TableRow>
                          ))}
                        </TableBody>
                      </Table>
                    </TableContainer>
                  )}
                </SectionPanel>
              </div>
            </>
          );
        }}
      </QueryView>
    </Page>
  );
}

function NodeRow({ node, self }: { node: ClusterNode; self: boolean }) {
  const toast = useToast();
  const queryClient = useQueryClient();
  const [pending, setPending] = useState<(typeof TRANSITIONS)[NodeState][number] | null>(null);
  const change = useMutation({
    mutationFn: (to: NodeState) => api.setNodeState(node.id, to),
    onSuccess: (r) => {
      toast.success(`Node ${r.id} is now ${r.state}`);
      void queryClient.invalidateQueries({ queryKey: keys.cluster });
    },
    onError: (e) => toast.error(e, `Could not change node ${node.id}`),
    onSettled: () => setPending(null),
  });
  const used =
    node.capacityTotal && node.capacityAvailable !== null ? (1 - node.capacityAvailable / node.capacityTotal) * 100 : null;
  return (
    <TableRow>
      <TableCell>
        <span className="inline-flex flex-wrap items-center gap-1.5">
          <Code>{node.id}</Code>
          {self && <Badge variant="info">this node</Badge>}
        </span>
        <div className="mt-0.5 text-xs text-muted-foreground">
          {node.url ? `${node.url} · ` : ''}v{node.version}
        </div>
      </TableCell>
      <TableCell className="hidden md:table-cell">{node.zone}</TableCell>
      <TableCell className="hidden md:table-cell">{node.jurisdiction}</TableCell>
      <TableCell numeric className="hidden xl:table-cell">
        {node.weight}
      </TableCell>
      <TableCell>
        <span className="inline-flex flex-wrap gap-1">
          <Badge variant={STATE_TONE[node.state]}>{node.state}</Badge>
          <Badge variant={node.live ? 'success' : 'destructive'}>{node.live ? 'live' : 'down'}</Badge>
        </span>
      </TableCell>
      <TableCell className="hidden min-w-44 lg:table-cell">
        {node.capacityTotal ? (
          <div className="flex flex-col gap-1">
            <span className="text-xs text-muted-foreground tabular-nums">
              {formatBytes(node.capacityAvailable)} free of {formatBytes(node.capacityTotal)}
            </span>
            <Progress label={`Disk used on ${node.id}`} value={used} className="h-1.5" indicatorClassName={usageTone(used)} />
          </div>
        ) : (
          <None>unknown</None>
        )}
      </TableCell>
      <TableCell className="hidden text-muted-foreground sm:table-cell">
        <RelativeTime iso={node.heartbeatAt} />
      </TableCell>
      <TableCell>
        <TableActions>
          {TRANSITIONS[node.state].map((t) => (
            <Button
              key={t.to}
              variant={t.danger ? 'destructive' : 'outline'}
              size="sm"
              disabled={change.isPending}
              onClick={() => setPending(t)}
            >
              {t.label}
            </Button>
          ))}
        </TableActions>
        {pending && (
          <ConfirmDialog
            title={`${pending.label} node ${node.id}?`}
            confirmLabel={pending.label}
            danger={pending.danger}
            busy={change.isPending}
            typeToConfirm={pending.to === 'removed' ? node.id : undefined}
            onCancel={() => setPending(null)}
            onConfirm={() => change.mutate(pending.to)}
          >
            {pending.explain}
          </ConfirmDialog>
        )}
      </TableCell>
    </TableRow>
  );
}
