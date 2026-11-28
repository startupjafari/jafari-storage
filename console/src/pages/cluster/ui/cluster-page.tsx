import { useId, useState, type FormEvent, type ReactNode } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import {
  CirclePlay,
  Copy as CopyIcon,
  LogOut,
  MapPin,
  MoreHorizontal,
  Network,
  Server,
  ShieldCheck,
  Trash2,
} from 'lucide-react'
import { toast } from 'sonner'
import { api, keys } from 'shared/api/endpoints'
import type { ClusterNode, LocationUsage, NodeState } from 'shared/api/types'
import { useCan } from 'entities/session'
import {
  Badge,
  Bytes,
  Button,
  Code,
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
  EmptyState,
  Facts,
  Hint,
  Input,
  Label,
  MetricTile,
  Modal,
  PageHeader,
  Progress,
  QueryView,
  RelativeTime,
  SectionPanel,
  Skeleton,
  Table,
  TableBody,
  TableCell,
  TableEmpty,
  TableHead,
  TableHeader,
  TableRow,
  TableText,
  useConfirm,
  useTableSort,
  type BadgeProps,
} from 'shared/ui'
import { useErrorToast } from 'shared/lib'
import { formatBytes, formatNumber } from 'shared/lib/format'
import { useI18n, type Key } from 'shared/i18n'

type BadgeVariant = NonNullable<BadgeProps['variant']>

const STATE_TONE: Record<NodeState, BadgeVariant> = {
  active: 'success',
  draining: 'warning',
  removed: 'secondary',
}

/** Fill colour of a disk bar: a status token by how full the disk is. */
function usageTone(pct: number | null): string {
  if (pct === null) return 'bg-muted-foreground/40'
  if (pct >= 90) return 'bg-destructive'
  if (pct >= 75) return 'bg-warning'
  return 'bg-primary'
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

const TRANSITION_ICON: Record<NodeState, typeof Server> = {
  draining: LogOut,
  active: CirclePlay,
  removed: Trash2,
}

const strong = (chunks: ReactNode) => (
  <strong className="font-medium text-foreground">{chunks}</strong>
)

// Node · zone · jurisdiction · weight · state · capacity · heartbeat · actions. On a phone:
// node, state and actions (the rest is in the line under the node id).
const NODE_COLS = ['20%', '9%', '10%', '8%', '17%', '18%', 'calc(18% - 3.5rem)', '3.5rem'] as const
const NODE_COLS_NARROW = ['55%', '0', '0', '0', 'calc(45% - 3.5rem)', '0', '0', '3.5rem'] as const
const HIDE = 'hidden md:table-cell'

// Location · blobs · bytes · damaged.
const LOCATION_COLS = ['40%', '20%', '20%', '20%'] as const

function nodeValue(n: ClusterNode, key: string): unknown {
  switch (key) {
    case 'id':
      return n.id
    case 'zone':
      return n.zone
    case 'jurisdiction':
      return n.jurisdiction
    case 'weight':
      return n.weight
    case 'state':
      return n.state
    case 'capacity':
      return n.capacityAvailable
    case 'heartbeat':
      return n.heartbeatAt
    default:
      return null
  }
}

function locationValue(l: LocationUsage, key: string): unknown {
  switch (key) {
    case 'location':
      return l.location
    case 'blobs':
      return l.blobs
    case 'bytes':
      return l.bytes
    case 'damaged':
      return l.damaged
    default:
      return null
  }
}

function ClusterSkeleton() {
  return (
    <>
      <div className="grid grid-cols-1 gap-4 sm:grid-cols-2 xl:grid-cols-4">
        {['up', 'copies', 'quorum', 'mode'].map((k) => (
          <Skeleton key={k} className="h-24 rounded-xl" />
        ))}
      </div>
      <Skeleton fill className="min-h-64 rounded-xl" />
    </>
  )
}

export function ClusterPage() {
  const { t, rich } = useI18n()
  const cluster = useQuery({
    queryKey: keys.cluster,
    queryFn: api.cluster,
    refetchInterval: 10_000,
  })
  return (
    <div className="flex w-full flex-1 flex-col gap-4">
      <PageHeader title={t('cluster.title')} subtitle={t('cluster.subtitle')} />
      <QueryView
        query={cluster}
        feature={t('cluster.feature')}
        skeleton={<ClusterSkeleton />}
        notConfiguredDetail={t('cluster.notConfigured')}
      >
        {(c) => {
          const up = c.nodes.filter((n) => n.live).length
          const down = c.nodes.filter((n) => !n.live && n.state !== 'removed').length
          return (
            <>
              <div className="grid grid-cols-1 gap-4 sm:grid-cols-2 xl:grid-cols-4">
                <MetricTile
                  index={0}
                  icon={Server}
                  tone={down ? 'text-destructive' : 'text-success'}
                  label={t('cluster.nodesUp')}
                  value={`${up} / ${c.nodes.length}`}
                  hint={down ? t('cluster.notAnswering', { count: down }) : t('cluster.allAnswer')}
                />
                <MetricTile
                  index={1}
                  icon={CopyIcon}
                  label={t('cluster.copiesEach')}
                  value={c.replicas}
                  hint={t('cluster.replicas')}
                />
                <MetricTile
                  index={2}
                  icon={ShieldCheck}
                  tone="text-info"
                  label={t('cluster.writeQuorum')}
                  value={c.writeQuorum}
                  hint={t('cluster.quorumHint')}
                />
                <MetricTile
                  index={3}
                  icon={Network}
                  tone="text-success"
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
                title={t('cluster.nodes', { count: c.nodes.length })}
                subtitle={t('cluster.nodesSubtitle')}
                bodyClassName={c.nodes.length === 0 ? 'flex flex-col p-4' : 'p-0'}
              >
                {c.nodes.length === 0 ? (
                  <EmptyState
                    icon={<Server className="size-6" aria-hidden />}
                    title={t('cluster.noNodesTitle')}
                    description={t('cluster.noNodesDescription')}
                  />
                ) : (
                  <NodesTable nodes={c.nodes} selfId={c.node.id} />
                )}
              </SectionPanel>
              {/* The last row takes the free height of the page from `lg`. */}
              <div className="grid grid-cols-1 items-start gap-4 lg:flex-1 lg:grid-cols-3 lg:items-stretch">
                <SectionPanel
                  title={t('cluster.thisNode')}
                  subtitle={t('cluster.thisNodeSubtitle')}
                >
                  <Facts
                    className="text-sm"
                    items={[
                      [t('cluster.nodeId'), <Code key="id">{c.node.id}</Code>],
                      [t('cluster.zone'), c.node.zone],
                      [t('cluster.jurisdiction'), c.node.jurisdiction],
                      [t('cluster.internalUrl'), c.node.url || <TableEmpty key="u" />],
                      [t('cluster.nodeTimeout'), t('units.secondsLong', { n: c.nodeTimeoutSecs })],
                    ]}
                  />
                </SectionPanel>
                <SectionPanel
                  className="lg:col-span-2"
                  title={t('cluster.locations')}
                  subtitle={t('cluster.locationsSubtitle')}
                  bodyClassName={c.locations.length === 0 ? 'flex flex-1 flex-col p-4' : 'p-0'}
                >
                  {c.locations.length === 0 ? (
                    <EmptyState
                      icon={<MapPin className="size-6" aria-hidden />}
                      title={t('cluster.noLocationsTitle')}
                      description={t('cluster.noLocationsDescription')}
                    />
                  ) : (
                    <LocationsTable locations={c.locations} />
                  )}
                </SectionPanel>
              </div>
            </>
          )
        }}
      </QueryView>
    </div>
  )
}

function NodesTable({ nodes, selfId }: { nodes: ClusterNode[]; selfId: string }) {
  const { t } = useI18n()
  const { rows, sort, toggle } = useTableSort(nodes, nodeValue)
  return (
    <Table
      fixed
      cols={NODE_COLS}
      colsNarrow={NODE_COLS_NARROW}
      aria-label={t('cluster.nodes', { count: nodes.length })}
    >
      <TableHeader>
        <TableRow>
          <TableHead sortKey="id" sort={sort} onSort={toggle}>
            {t('cluster.node')}
          </TableHead>
          <TableHead sortKey="zone" sort={sort} onSort={toggle} className={HIDE}>
            {t('cluster.zone')}
          </TableHead>
          <TableHead sortKey="jurisdiction" sort={sort} onSort={toggle} className={HIDE}>
            {t('cluster.jurisdiction')}
          </TableHead>
          <TableHead sortKey="weight" sort={sort} onSort={toggle} numeric className={HIDE}>
            {t('cluster.weight')}
          </TableHead>
          <TableHead sortKey="state" sort={sort} onSort={toggle}>
            {t('cluster.state')}
          </TableHead>
          <TableHead sortKey="capacity" sort={sort} onSort={toggle} className={HIDE}>
            {t('cluster.capacity')}
          </TableHead>
          <TableHead sortKey="heartbeat" sort={sort} onSort={toggle} className={HIDE}>
            {t('cluster.heartbeat')}
          </TableHead>
          <TableHead>
            <span className="sr-only">{t('common.actions')}</span>
          </TableHead>
        </TableRow>
      </TableHeader>
      <TableBody>
        {rows.map((n) => (
          <NodeRow key={n.id} node={n} self={n.id === selfId} />
        ))}
      </TableBody>
    </Table>
  )
}

function LocationsTable({ locations }: { locations: LocationUsage[] }) {
  const { t } = useI18n()
  const { rows, sort, toggle } = useTableSort(locations, locationValue)
  return (
    <Table fixed cols={LOCATION_COLS} aria-label={t('cluster.locations')}>
      <TableHeader>
        <TableRow>
          <TableHead sortKey="location" sort={sort} onSort={toggle}>
            {t('cluster.location')}
          </TableHead>
          <TableHead sortKey="blobs" sort={sort} onSort={toggle} numeric>
            {t('cluster.blobs')}
          </TableHead>
          <TableHead sortKey="bytes" sort={sort} onSort={toggle} numeric>
            {t('cluster.bytes')}
          </TableHead>
          <TableHead sortKey="damaged" sort={sort} onSort={toggle} numeric>
            {t('cluster.damaged')}
          </TableHead>
        </TableRow>
      </TableHeader>
      <TableBody>
        {rows.map((l) => (
          <TableRow key={l.location}>
            <TableCell>
              <TableText value={l.location} className="font-mono text-xs" />
            </TableCell>
            <TableCell className="text-right tabular-nums">{formatNumber(l.blobs)}</TableCell>
            <TableCell className="text-right">
              <Bytes value={l.bytes} />
            </TableCell>
            <TableCell
              className={
                l.damaged
                  ? 'text-right font-medium text-destructive tabular-nums'
                  : 'text-right text-muted-foreground tabular-nums'
              }
            >
              {formatNumber(l.damaged)}
            </TableCell>
          </TableRow>
        ))}
      </TableBody>
    </Table>
  )
}

function NodeRow({ node, self }: { node: ClusterNode; self: boolean }) {
  const { t, e } = useI18n()
  const confirm = useConfirm()
  const canManage = useCan('admin:ManageCluster')
  const { show } = useErrorToast(`cluster-node-${node.id}`)
  const queryClient = useQueryClient()
  // Removing a node is the one transition that asks for its id to be typed.
  const [removing, setRemoving] = useState<Transition | null>(null)
  const change = useMutation({
    mutationFn: (to: NodeState) => api.setNodeState(node.id, to),
    onSuccess: (r) => {
      toast.success(t('cluster.changed', { id: r.id, state: e('nodeState', r.state) }))
      void queryClient.invalidateQueries({ queryKey: keys.cluster })
      setRemoving(null)
    },
    onError: (error) => show(error, t('cluster.changeFailed', { id: node.id })),
  })
  const used =
    node.capacityTotal && node.capacityAvailable !== null
      ? (1 - node.capacityAvailable / node.capacityTotal) * 100
      : null

  async function run(tr: Transition) {
    if (tr.to === 'removed') {
      setRemoving(tr)
      return
    }
    const ok = await confirm({
      title: t(tr.title, { id: node.id }),
      description: t(tr.explain),
      confirmLabel: t(tr.label),
      destructive: tr.danger,
    })
    if (ok) change.mutate(tr.to)
  }

  const transitions = TRANSITIONS[node.state]
  const safe = transitions.filter((tr) => !tr.danger)
  const danger = transitions.filter((tr) => tr.danger)

  return (
    <TableRow>
      <TableCell>
        <div className="flex min-w-0 flex-col">
          <span className="flex min-w-0 items-center gap-1.5">
            <TableText value={node.id} className="font-mono text-xs font-medium" />
            {self && (
              <Badge variant="info" className="shrink-0">
                {t('cluster.thisNodeBadge')}
              </Badge>
            )}
          </span>
          <span className="truncate text-xs text-muted-foreground">
            {node.url ? `${node.url} · ` : ''}v{node.version}
            <span className="md:hidden">
              {' '}
              · {node.zone} · {node.jurisdiction}
            </span>
          </span>
        </div>
      </TableCell>
      <TableCell className={HIDE}>
        <TableText value={node.zone} />
      </TableCell>
      <TableCell className={HIDE}>
        <TableText value={node.jurisdiction} />
      </TableCell>
      <TableCell className={`${HIDE} text-right tabular-nums`}>{node.weight}</TableCell>
      <TableCell>
        <span className="flex flex-wrap gap-1">
          <Badge variant={STATE_TONE[node.state]}>{e('nodeState', node.state)}</Badge>
          <Badge variant={node.live ? 'success' : 'destructive'}>
            {node.live ? t('cluster.live') : t('cluster.down')}
          </Badge>
        </span>
      </TableCell>
      <TableCell className={HIDE}>
        {node.capacityTotal ? (
          <div className="flex min-w-0 flex-col gap-1">
            <span className="truncate text-xs text-muted-foreground tabular-nums">
              {t('cluster.freeOf', {
                free: formatBytes(node.capacityAvailable),
                total: formatBytes(node.capacityTotal),
              })}
            </span>
            <Progress
              aria-label={t('cluster.diskUsedOn', { node: node.id })}
              value={used ?? 0}
              className="h-1.5"
              indicatorClassName={usageTone(used)}
            />
          </div>
        ) : (
          <TableEmpty />
        )}
      </TableCell>
      <TableCell className={`${HIDE} text-muted-foreground`}>
        <RelativeTime iso={node.heartbeatAt} />
      </TableCell>
      <TableCell className="text-right">
        {canManage && (
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button
                variant="ghost"
                size="sm"
                icon
                aria-label={t('cluster.nodeActions', { id: node.id })}
                disabled={change.isPending}
              >
                <MoreHorizontal className="size-4" aria-hidden />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              {safe.map((tr) => {
                const Icon = TRANSITION_ICON[tr.to]
                return (
                  <DropdownMenuItem key={tr.to} onClick={() => void run(tr)}>
                    <Icon aria-hidden />
                    {t(tr.label)}
                  </DropdownMenuItem>
                )
              })}
              {danger.length > 0 && safe.length > 0 && <DropdownMenuSeparator />}
              {danger.map((tr) => {
                const Icon = TRANSITION_ICON[tr.to]
                return (
                  <DropdownMenuItem key={tr.to} variant="destructive" onClick={() => void run(tr)}>
                    <Icon aria-hidden />
                    {t(tr.label)}
                  </DropdownMenuItem>
                )
              })}
            </DropdownMenuContent>
          </DropdownMenu>
        )}
        {removing && (
          <RemoveNodeModal
            node={node}
            transition={removing}
            busy={change.isPending}
            onClose={() => setRemoving(null)}
            onConfirm={() => change.mutate('removed')}
          />
        )}
      </TableCell>
    </TableRow>
  )
}

/** Removing a node: irreversible for its copies, so its id is typed to confirm (§10.5). */
function RemoveNodeModal({
  node,
  transition,
  busy,
  onClose,
  onConfirm,
}: {
  node: ClusterNode
  transition: Transition
  busy: boolean
  onClose: () => void
  onConfirm: () => void
}) {
  const { t, rich } = useI18n()
  const id = useId()
  const [typed, setTyped] = useState('')
  const [submitted, setSubmitted] = useState(false)
  const mismatch = typed.trim() !== node.id

  function submit(event: FormEvent) {
    event.preventDefault()
    setSubmitted(true)
    if (!mismatch) onConfirm()
  }

  return (
    <Modal onClose={onClose} title={t(transition.title, { id: node.id })} size="md">
      <form onSubmit={submit} noValidate className="flex flex-col gap-4">
        <p className="text-sm text-muted-foreground">{t(transition.explain)}</p>
        <div className="flex flex-col gap-2">
          <Label htmlFor={`${id}-confirm`} className="block leading-snug">
            {rich('common.typeToConfirm', {
              text: node.id,
              code: (chunks) => <Code>{chunks}</Code>,
            })}
          </Label>
          <Input
            id={`${id}-confirm`}
            value={typed}
            onChange={(event) => setTyped(event.target.value)}
            aria-invalid={submitted && mismatch ? true : undefined}
            autoComplete="off"
            spellCheck={false}
            autoFocus
          />
        </div>
        <div className="flex items-center justify-between gap-2">
          <Button type="button" variant="outline" onClick={onClose} disabled={busy}>
            {t('common.cancel')}
          </Button>
          <Button type="submit" variant="destructive" loading={busy} disabled={mismatch}>
            {t(transition.label)}
          </Button>
        </div>
      </form>
    </Modal>
  )
}
