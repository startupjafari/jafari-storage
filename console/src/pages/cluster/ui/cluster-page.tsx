import { useState, type ReactNode } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Copy as CopyIcon, MapPin, Network, Server, ShieldCheck } from 'lucide-react'
import { api, keys } from 'shared/api/endpoints'
import type { ClusterNode, NodeState } from 'shared/api/types'
import { Page, PageHeader } from 'shared/ui/legacy/page-header'
import { SectionPanel } from 'shared/ui/legacy/section-panel'
import { MetricTile } from 'shared/ui/legacy/metric-tile'
import { Badge, type BadgeVariant } from 'shared/ui/legacy/badge'
import { Button } from 'shared/ui/legacy/button'
import { EmptyState } from 'shared/ui/legacy/empty-state'
import { Progress, usageTone } from 'shared/ui/legacy/progress'
import {
  Table,
  TableActions,
  TableBody,
  TableCell,
  TableContainer,
  TableHead,
  TableHeader,
  TableRow,
} from 'shared/ui/legacy/table'
import { QueryView } from 'shared/ui/legacy/query-state'
import { Bytes, Code, Facts, Hint, None, RelativeTime } from 'shared/ui/legacy/legacy-data'
import { ConfirmDialog } from 'shared/ui/legacy/legacy-dialog'
import { useToast } from 'shared/ui/legacy/legacy-toast'
import { formatBytes, formatNumber } from 'shared/lib/format'
import { useI18n, type Key } from 'shared/i18n'

const STATE_TONE: Record<NodeState, BadgeVariant> = {
  active: 'success',
  draining: 'warning',
  removed: 'secondary',
}

interface Transition {
  to: NodeState
  label: Key
  title:
    | 'cluster.transitions.confirmDrain'
    | 'cluster.transitions.confirmRemove'
    | 'cluster.transitions.confirmActivate'
  explain: Key
  danger: boolean
}

const DRAIN = {
  to: 'draining',
  label: 'cluster.transitions.drain',
  title: 'cluster.transitions.confirmDrain',
} as const
const REMOVE = {
  to: 'removed',
  label: 'cluster.transitions.remove',
  title: 'cluster.transitions.confirmRemove',
} as const
const ACTIVATE = {
  to: 'active',
  label: 'cluster.transitions.activate',
  title: 'cluster.transitions.confirmActivate',
} as const

const TRANSITIONS: Record<NodeState, Transition[]> = {
  active: [
    { ...DRAIN, explain: 'cluster.transitions.drainExplain', danger: false },
    { ...REMOVE, explain: 'cluster.transitions.removeFromActive', danger: true },
  ],
  draining: [
    { ...ACTIVATE, explain: 'cluster.transitions.activateFromDraining', danger: false },
    { ...REMOVE, explain: 'cluster.transitions.removeFromDraining', danger: true },
  ],
  removed: [{ ...ACTIVATE, explain: 'cluster.transitions.activateFromRemoved', danger: false }],
}

const strong = (chunks: ReactNode) => (
  <strong className="font-medium text-foreground">{chunks}</strong>
)

export function ClusterPage() {
  const { t, rich } = useI18n()
  const cluster = useQuery({
    queryKey: keys.cluster,
    queryFn: api.cluster,
    refetchInterval: 10_000,
  })
  return (
    <Page>
      <PageHeader title={t('cluster.title')} subtitle={t('cluster.subtitle')} />
      <QueryView
        query={cluster}
        feature={t('cluster.feature')}
        skeleton="tiles"
        notConfiguredDetail={t('cluster.notConfigured')}
      >
        {(c) => {
          const up = c.nodes.filter((n) => n.live).length
          const down = c.nodes.filter((n) => !n.live && n.state !== 'removed').length
          return (
            <>
              <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 xl:grid-cols-4 sh-stagger">
                <MetricTile
                  icon={Server}
                  tone={down ? 'text-destructive' : 'text-success'}
                  label={t('cluster.nodesUp')}
                  value={`${up} / ${c.nodes.length}`}
                  hint={down ? t('cluster.notAnswering', { count: down }) : t('cluster.allAnswer')}
                />
                <MetricTile
                  icon={CopyIcon}
                  label={t('cluster.copiesEach')}
                  value={c.replicas}
                  hint={t('cluster.replicas')}
                />
                <MetricTile
                  icon={ShieldCheck}
                  tone="text-info"
                  label={t('cluster.writeQuorum')}
                  value={c.writeQuorum}
                  hint={t('cluster.quorumHint')}
                />
                <MetricTile
                  icon={Network}
                  tone="text-chart-3"
                  label={t('cluster.clustering')}
                  value={c.enabled ? t('common.on') : t('common.off')}
                  hint={
                    c.enabled
                      ? t('cluster.timeoutHint', { secs: c.nodeTimeoutSecs })
                      : t('cluster.standaloneHint')
                  }
                />
              </div>
              <Hint title={t('cluster.hintTitle')}>
                {t('cluster.hintReplicas', { count: c.replicas })}{' '}
                {t('cluster.hintQuorum', { count: c.writeQuorum })}{' '}
                {rich('cluster.hintDrain', { b: strong })}
              </Hint>
              <SectionPanel
                icon={<Server aria-hidden />}
                title={t('cluster.nodes', { count: c.nodes.length })}
                subtitle={t('cluster.nodesSubtitle')}
                flush
              >
                {c.nodes.length === 0 ? (
                  <EmptyState
                    className="m-4"
                    icon={<Server />}
                    title={t('cluster.noNodesTitle')}
                    description={t('cluster.noNodesDescription')}
                  />
                ) : (
                  <TableContainer label={t('cluster.nodes', { count: c.nodes.length })}>
                    <Table>
                      <TableHeader>
                        <TableRow>
                          <TableHead>{t('cluster.node')}</TableHead>
                          <TableHead className="hidden md:table-cell">
                            {t('cluster.zone')}
                          </TableHead>
                          <TableHead className="hidden md:table-cell">
                            {t('cluster.jurisdiction')}
                          </TableHead>
                          <TableHead numeric className="hidden xl:table-cell">
                            {t('cluster.weight')}
                          </TableHead>
                          <TableHead>{t('cluster.state')}</TableHead>
                          <TableHead className="hidden lg:table-cell">
                            {t('cluster.capacity')}
                          </TableHead>
                          <TableHead className="hidden sm:table-cell">
                            {t('cluster.heartbeat')}
                          </TableHead>
                          <TableHead>
                            <span className="sr-only">{t('common.actions')}</span>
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
                <SectionPanel
                  title={t('cluster.thisNode')}
                  subtitle={t('cluster.thisNodeSubtitle')}
                >
                  <Facts
                    items={[
                      [t('cluster.nodeId'), <Code key="id">{c.node.id}</Code>],
                      [t('cluster.zone'), c.node.zone],
                      [t('cluster.jurisdiction'), c.node.jurisdiction],
                      [
                        t('cluster.internalUrl'),
                        c.node.url || <None key="u">{t('cluster.notSet')}</None>,
                      ],
                      [t('cluster.nodeTimeout'), t('units.secondsLong', { n: c.nodeTimeoutSecs })],
                    ]}
                  />
                </SectionPanel>
                <SectionPanel
                  className="lg:col-span-2"
                  icon={<MapPin aria-hidden />}
                  title={t('cluster.locations')}
                  subtitle={t('cluster.locationsSubtitle')}
                  flush
                >
                  {c.locations.length === 0 ? (
                    <EmptyState
                      className="m-4"
                      title={t('cluster.noLocationsTitle')}
                      description={t('cluster.noLocationsDescription')}
                    />
                  ) : (
                    <TableContainer label={t('cluster.locations')}>
                      <Table>
                        <TableHeader>
                          <TableRow>
                            <TableHead>{t('cluster.location')}</TableHead>
                            <TableHead numeric>{t('cluster.blobs')}</TableHead>
                            <TableHead numeric>{t('cluster.bytes')}</TableHead>
                            <TableHead numeric>{t('cluster.damaged')}</TableHead>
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
                              <TableCell
                                numeric
                                className={
                                  l.damaged
                                    ? 'font-medium text-destructive'
                                    : 'text-muted-foreground'
                                }
                              >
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
          )
        }}
      </QueryView>
    </Page>
  )
}

function NodeRow({ node, self }: { node: ClusterNode; self: boolean }) {
  const { t, e } = useI18n()
  const toast = useToast()
  const queryClient = useQueryClient()
  const [pending, setPending] = useState<Transition | null>(null)
  const change = useMutation({
    mutationFn: (to: NodeState) => api.setNodeState(node.id, to),
    onSuccess: (r) => {
      toast.success(t('cluster.changed', { id: r.id, state: e('nodeState', r.state) }))
      void queryClient.invalidateQueries({ queryKey: keys.cluster })
    },
    onError: (error) => toast.error(error, t('cluster.changeFailed', { id: node.id })),
    onSettled: () => setPending(null),
  })
  const used =
    node.capacityTotal && node.capacityAvailable !== null
      ? (1 - node.capacityAvailable / node.capacityTotal) * 100
      : null
  return (
    <TableRow>
      <TableCell>
        <span className="inline-flex flex-wrap items-center gap-1.5">
          <Code>{node.id}</Code>
          {self && <Badge variant="info">{t('cluster.thisNodeBadge')}</Badge>}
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
          <Badge variant={STATE_TONE[node.state]}>{e('nodeState', node.state)}</Badge>
          <Badge variant={node.live ? 'success' : 'destructive'}>
            {node.live ? t('cluster.live') : t('cluster.down')}
          </Badge>
        </span>
      </TableCell>
      <TableCell className="hidden min-w-44 lg:table-cell">
        {node.capacityTotal ? (
          <div className="flex flex-col gap-1">
            <span className="text-xs text-muted-foreground tabular-nums">
              {t('cluster.freeOf', {
                free: formatBytes(node.capacityAvailable),
                total: formatBytes(node.capacityTotal),
              })}
            </span>
            <Progress
              label={t('cluster.diskUsedOn', { node: node.id })}
              value={used}
              className="h-1.5"
              indicatorClassName={usageTone(used)}
            />
          </div>
        ) : (
          <None>{t('common.unknown')}</None>
        )}
      </TableCell>
      <TableCell className="hidden text-muted-foreground sm:table-cell">
        <RelativeTime iso={node.heartbeatAt} />
      </TableCell>
      <TableCell>
        <TableActions>
          {TRANSITIONS[node.state].map((tr) => (
            <Button
              key={tr.to}
              variant={tr.danger ? 'destructive' : 'outline'}
              size="sm"
              disabled={change.isPending}
              onClick={() => setPending(tr)}
            >
              {t(tr.label)}
            </Button>
          ))}
        </TableActions>
        {pending && (
          <ConfirmDialog
            title={t(pending.title, { id: node.id })}
            confirmLabel={t(pending.label)}
            danger={pending.danger}
            busy={change.isPending}
            typeToConfirm={pending.to === 'removed' ? node.id : undefined}
            onCancel={() => setPending(null)}
            onConfirm={() => change.mutate(pending.to)}
          >
            {t(pending.explain)}
          </ConfirmDialog>
        )}
      </TableCell>
    </TableRow>
  )
}
