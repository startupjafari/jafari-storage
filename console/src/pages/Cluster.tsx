import { useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { api, keys } from '../api/endpoints';
import type { ClusterNode, NodeState } from '../api/types';
import {
  Badge,
  Bytes,
  Card,
  Empty,
  Facts,
  Meter,
  PageHeader,
  QueryView,
  RelativeTime,
  TableWrap,
  type Tone,
} from '../components/ui';
import { ConfirmDialog } from '../components/dialog';
import { useToast } from '../components/toast';
import { formatBytes, formatNumber } from '../lib/format';

const STATE_TONE: Record<NodeState, Tone> = { active: 'good', draining: 'warn', removed: 'neutral' };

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
    <>
      <PageHeader title="Cluster" description="Nodes, their state and where copies live. Refreshes every 10 seconds." />
      <QueryView query={cluster} feature="Placement (cluster)">
        {(c) => (
          <>
            <Card title="This node">
              <Facts
                items={[
                  ['Clustering', c.enabled ? <Badge tone="good">enabled</Badge> : <Badge>standalone</Badge>],
                  ['Node ID', <code key="id">{c.node.id}</code>],
                  ['Zone', c.node.zone],
                  ['Jurisdiction', c.node.jurisdiction],
                  ['Internal URL', c.node.url],
                  ['Replicas', c.replicas],
                  ['Write quorum', c.writeQuorum],
                  ['Node timeout', `${c.nodeTimeoutSecs} s`],
                ]}
              />
            </Card>
            <Card title={`Nodes (${c.nodes.length})`}>
              {c.nodes.length === 0 ? (
                <Empty>No nodes registered.</Empty>
              ) : (
                <TableWrap label="Nodes">
                  <table>
                    <thead>
                      <tr>
                        <th scope="col">Node</th>
                        <th scope="col">Zone</th>
                        <th scope="col">Jurisdiction</th>
                        <th scope="col" className="num">
                          Weight
                        </th>
                        <th scope="col">State</th>
                        <th scope="col">Capacity</th>
                        <th scope="col">Heartbeat</th>
                        <th scope="col">
                          <span className="sr-only">Actions</span>
                        </th>
                      </tr>
                    </thead>
                    <tbody>
                      {c.nodes.map((n) => (
                        <NodeRow key={n.id} node={n} self={n.id === c.node.id} />
                      ))}
                    </tbody>
                  </table>
                </TableWrap>
              )}
            </Card>
            <Card title="Copies per location">
              {c.locations.length === 0 ? (
                <Empty>No placement records yet.</Empty>
              ) : (
                <TableWrap label="Copies per location">
                  <table>
                    <thead>
                      <tr>
                        <th scope="col">Location</th>
                        <th scope="col" className="num">
                          Blobs
                        </th>
                        <th scope="col" className="num">
                          Bytes
                        </th>
                        <th scope="col" className="num">
                          Damaged
                        </th>
                      </tr>
                    </thead>
                    <tbody>
                      {c.locations.map((l) => (
                        <tr key={l.location}>
                          <td>
                            <code>{l.location}</code>
                          </td>
                          <td className="num">{formatNumber(l.blobs)}</td>
                          <td className="num">
                            <Bytes value={l.bytes} />
                          </td>
                          <td className={`num${l.damaged ? ' text-bad' : ''}`}>{formatNumber(l.damaged)}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </TableWrap>
              )}
            </Card>
          </>
        )}
      </QueryView>
    </>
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
    node.capacityTotal && node.capacityAvailable !== null
      ? 1 - node.capacityAvailable / node.capacityTotal
      : null;
  return (
    <tr>
      <td>
        <code>{node.id}</code> {self && <Badge tone="info">this node</Badge>}
        <div className="muted small">
          {node.url} · v{node.version}
        </div>
      </td>
      <td>{node.zone}</td>
      <td>{node.jurisdiction}</td>
      <td className="num">{node.weight}</td>
      <td>
        <Badge tone={STATE_TONE[node.state]}>{node.state}</Badge>{' '}
        <Badge tone={node.live ? 'good' : 'bad'}>{node.live ? 'live' : 'down'}</Badge>
      </td>
      <td className="capacity-cell">
        {node.capacityTotal ? (
          <>
            <span className="small">
              {formatBytes(node.capacityAvailable)} free of {formatBytes(node.capacityTotal)}
            </span>
            <Meter label={`Disk used on ${node.id}`} value={used} />
          </>
        ) : (
          <span className="muted">—</span>
        )}
      </td>
      <td>
        <RelativeTime iso={node.heartbeatAt} />
      </td>
      <td className="actions">
        {TRANSITIONS[node.state].map((t) => (
          <button
            key={t.to}
            type="button"
            className={`button button-small${t.danger ? ' button-danger-outline' : ''}`}
            disabled={change.isPending}
            onClick={() => setPending(t)}
          >
            {t.label}
          </button>
        ))}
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
      </td>
    </tr>
  );
}
