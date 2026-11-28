import { useId, useState, type FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import {
  ArrowLeftRight,
  Cloud,
  Copy,
  LoaderCircle,
  MoreHorizontal,
  MoveRight,
  Pause,
  Play,
  PlugZap,
  Plus,
  Undo,
  Undo2,
  X,
} from 'lucide-react'
import { toast } from 'sonner'
import { api, keys } from 'shared/api/endpoints'
import { isNotConfigured } from 'shared/api/client'
import type { Migration, MigrationAction, MigrationMode, MigrationState } from 'shared/api/types'
import { useCan } from 'entities/session'
import {
  Alert,
  AlertDescription,
  AlertTitle,
  Badge,
  Button,
  buttonVariants,
  Card,
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
  EmptyState,
  ErrorState,
  FieldError,
  Input,
  Label,
  Modal,
  NotConfigured,
  PageHeader,
  RelativeTime,
  SegmentedTabs,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TablePagination,
  TableRow,
  TableSkeletonRows,
  TableText,
  useConfirm,
  useTableSort,
  type BadgeProps,
} from 'shared/ui'
import { useErrorToast } from 'shared/lib'
import { formatBytes, formatNumber } from 'shared/lib/format'
import { useI18n } from 'shared/i18n'

export const MODES: MigrationMode[] = ['copy', 'move', 'recall']

type BadgeVariant = NonNullable<BadgeProps['variant']>

const STATE_TONE: Record<MigrationState, BadgeVariant> = {
  running: 'info',
  paused: 'warning',
  completed: 'success',
  failed: 'destructive',
  'rolling-back': 'warning',
  'rolled-back': 'secondary',
  cancelled: 'secondary',
}

/** Actions the server accepts from each state (admin_scale.rs control_migration). */
export function allowedActions(state: MigrationState): MigrationAction[] {
  const out: MigrationAction[] = []
  if (state === 'running') out.push('pause')
  if (state === 'paused' || state === 'failed') out.push('resume')
  if (state === 'running' || state === 'paused' || state === 'failed') out.push('cancel')
  if (['running', 'paused', 'completed', 'failed', 'cancelled'].includes(state))
    out.push('rollback')
  return out
}

export function isActive(state: MigrationState): boolean {
  return state === 'running' || state === 'rolling-back'
}

/** Actions that ask first (both are destructive): their dialog's title, text and button. */
const CONFIRM = {
  cancel: {
    title: 'migrations.confirmCancelTitle',
    body: 'migrations.confirmCancel',
    button: 'migrations.confirmCancelButton',
  },
  rollback: {
    title: 'migrations.confirmRollbackTitle',
    body: 'migrations.confirmRollback',
    button: 'migrations.actions.rollback',
  },
} as const

type ConfirmedAction = keyof typeof CONFIRM

function needsConfirm(action: MigrationAction): action is ConfirmedAction {
  return action in CONFIRM
}

const MODE_ICON: Record<MigrationMode, typeof Copy> = { copy: Copy, move: MoveRight, recall: Undo }
const ACTION_ICON: Record<MigrationAction, typeof Copy> = {
  pause: Pause,
  resume: Play,
  cancel: X,
  rollback: Undo2,
}

const PAGE_SIZES = [20, 50, 100] as const

// Migration · mode · backend · state · progress · updated · actions. On a phone: the
// migration (with its progress under it), the state and the actions.
const COLS = ['24%', '11%', '14%', '17%', '20%', 'calc(14% - 3.5rem)', '3.5rem'] as const
const COLS_NARROW = ['55%', '0', '0', 'calc(45% - 3.5rem)', '0', '0', '3.5rem'] as const
const HIDE = 'hidden md:table-cell'
const SKELETON_COLS = [undefined, HIDE, HIDE, undefined, HIDE, HIDE, undefined]

function migrationValue(m: Migration, key: string): unknown {
  switch (key) {
    case 'migration':
      return `${m.bucket}/${m.prefix}`
    case 'mode':
      return m.mode
    case 'backend':
      return m.backendId
    case 'state':
      return m.state
    case 'progress':
      return m.bytes
    case 'updated':
      return m.updatedAt
    default:
      return null
  }
}

export function MigrationsPage() {
  const { t, e } = useI18n()
  const canManage = useCan('admin:ManageCluster')
  const migrations = useQuery({
    queryKey: keys.migrations,
    queryFn: api.migrations,
    // Poll while anything is moving.
    refetchInterval: (q) =>
      q.state.data?.migrations.some((m) => isActive(m.state)) ? 3000 : false,
  })
  const backends = useQuery({ queryKey: keys.backends, queryFn: api.backends })
  const cluster = useQuery({ queryKey: keys.cluster, queryFn: api.cluster })
  const placementOff = cluster.isError && isNotConfigured(cluster.error)
  const [starting, setStarting] = useState(false)
  const names = new Map((backends.data?.backends ?? []).map((b) => [b.id, b.name]))
  const list = migrations.data?.migrations ?? []

  return (
    <div className="flex min-h-0 w-full flex-1 flex-col gap-4">
      <PageHeader
        title={t('migrations.title')}
        subtitle={t('migrations.subtitle')}
        actions={
          canManage && (
            <Button size="md" onClick={() => setStarting(true)} disabled={placementOff}>
              <Plus aria-hidden />
              {t('migrations.start')}
            </Button>
          )
        }
      />
      {placementOff && (
        <Alert variant="info" role="status">
          <PlugZap aria-hidden />
          <AlertTitle>{t('backends.placementOffTitle')}</AlertTitle>
          <AlertDescription>{t('migrations.placementOff')}</AlertDescription>
        </Alert>
      )}
      <div className="grid grid-cols-1 gap-2 md:grid-cols-3">
        {MODES.map((m) => {
          const Icon = MODE_ICON[m]
          return (
            <Card key={m} size="sm" className="flex-row items-start gap-3 px-3">
              <span className="flex size-9 shrink-0 items-center justify-center rounded-lg bg-primary/10 text-primary">
                <Icon className="size-5" aria-hidden />
              </span>
              <div className="flex min-w-0 flex-col gap-0.5">
                <span className="text-sm font-medium">{e('migrationMode', m)}</span>
                <span className="text-xs text-muted-foreground">{t(`migrations.modes.${m}`)}</span>
              </div>
            </Card>
          )
        })}
      </div>
      {migrations.isError ? (
        isNotConfigured(migrations.error) ? (
          <NotConfigured feature={t('migrations.feature')} />
        ) : (
          <ErrorState error={migrations.error} onRetry={() => void migrations.refetch()} />
        )
      ) : migrations.isSuccess && list.length === 0 ? (
        <EmptyState
          icon={<ArrowLeftRight className="size-6" aria-hidden />}
          title={t('migrations.emptyTitle')}
          description={t('migrations.emptyDescription')}
          action={
            <div className="flex flex-wrap items-center justify-center gap-2">
              <Link to="/backends" className={buttonVariants({ variant: 'outline' })}>
                <Cloud aria-hidden />
                {t('migrations.toBackends')}
              </Link>
              {canManage && !placementOff && (
                <Button onClick={() => setStarting(true)}>
                  <Plus aria-hidden />
                  {t('migrations.startFirst')}
                </Button>
              )}
            </div>
          }
        />
      ) : (
        <MigrationsTable list={list} loading={migrations.isPending} names={names} />
      )}
      {starting && <StartMigrationModal onClose={() => setStarting(false)} />}
    </div>
  )
}

function MigrationsTable({
  list,
  loading,
  names,
}: {
  list: Migration[]
  loading: boolean
  names: Map<string, string>
}) {
  const { t } = useI18n()
  const { rows, sort, toggle } = useTableSort(list, migrationValue)
  const [page, setPage] = useState(1)
  const [limit, setLimit] = useState<number>(PAGE_SIZES[0])
  const shown = rows.slice((page - 1) * limit, page * limit)

  return (
    <Card className="flex min-h-0 flex-1 flex-col gap-0 py-0">
      <Table
        fixed
        scrollBody
        fill
        cols={COLS}
        colsNarrow={COLS_NARROW}
        aria-label={t('migrations.all')}
      >
        <TableHeader>
          <TableRow>
            <TableHead sortKey="migration" sort={sort} onSort={toggle}>
              {t('migrations.migration')}
            </TableHead>
            <TableHead sortKey="mode" sort={sort} onSort={toggle} className={HIDE}>
              {t('migrations.mode')}
            </TableHead>
            <TableHead sortKey="backend" sort={sort} onSort={toggle} className={HIDE}>
              {t('migrations.backend')}
            </TableHead>
            <TableHead sortKey="state" sort={sort} onSort={toggle}>
              {t('migrations.state')}
            </TableHead>
            <TableHead sortKey="progress" sort={sort} onSort={toggle} className={HIDE}>
              {t('migrations.progress')}
            </TableHead>
            <TableHead sortKey="updated" sort={sort} onSort={toggle} className={HIDE}>
              {t('migrations.updated')}
            </TableHead>
            <TableHead>
              <span className="sr-only">{t('common.actions')}</span>
            </TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {loading && <TableSkeletonRows columns={SKELETON_COLS} />}
          {shown.map((m) => (
            <MigrationRow key={m.id} m={m} backendName={names.get(m.backendId)} />
          ))}
        </TableBody>
      </Table>
      <TablePagination
        page={page}
        total={list.length}
        limit={limit}
        onPageChange={setPage}
        limitOptions={PAGE_SIZES}
        onLimitChange={(n) => {
          setLimit(n)
          setPage(1)
        }}
      />
    </Card>
  )
}

function MigrationRow({ m, backendName }: { m: Migration; backendName: string | undefined }) {
  const { t, e } = useI18n()
  const confirm = useConfirm()
  const canManage = useCan('admin:ManageCluster')
  const { show } = useErrorToast(`migration-${m.id}`)
  const queryClient = useQueryClient()
  const control = useMutation({
    mutationFn: (action: MigrationAction) => api.controlMigration(m.id, action),
    onSuccess: (_r, action) => {
      toast.success(t(`migrations.requested.${action}`, { id: m.id }))
      void queryClient.invalidateQueries({ queryKey: keys.migrations })
    },
    onError: (error) => show(error, t('migrations.changeFailed', { id: m.id })),
  })

  async function run(action: MigrationAction) {
    if (!needsConfirm(action)) {
      control.mutate(action)
      return
    }
    const ok = await confirm({
      title: t(CONFIRM[action].title),
      description: t(CONFIRM[action].body),
      confirmLabel: t(CONFIRM[action].button),
      destructive: true,
    })
    if (ok) control.mutate(action)
  }

  const Icon = MODE_ICON[m.mode] ?? Copy
  const actions = allowedActions(m.state)
  const safe = actions.filter((a) => !needsConfirm(a))
  const danger = actions.filter(needsConfirm)
  const progress = t('migrations.progressFull', {
    objects: formatNumber(m.objects),
    blobs: formatNumber(m.blobs),
    bytes: formatBytes(m.bytes),
  })

  return (
    <TableRow>
      <TableCell>
        <div className="flex min-w-0 flex-col">
          <TableText
            value={m.prefix ? `${m.bucket}/${m.prefix}` : m.bucket}
            className="font-medium"
          />
          <span className="truncate text-xs text-muted-foreground">
            <span className="font-mono">{m.id}</span>
            <span className="md:hidden">
              {' '}
              · {e('migrationMode', m.mode)} ·{' '}
              {t('migrations.objectsShort', { count: formatNumber(m.objects) })} ·{' '}
              {formatBytes(m.bytes)}
            </span>
          </span>
        </div>
      </TableCell>
      <TableCell className={HIDE}>
        <span className="flex min-w-0 items-center gap-1.5">
          <Icon className="size-4 shrink-0 text-muted-foreground" aria-hidden />
          <span className="truncate">{e('migrationMode', m.mode)}</span>
        </span>
      </TableCell>
      <TableCell className={HIDE}>
        <TableText value={backendName ?? m.backendId} />
      </TableCell>
      <TableCell>
        <div className="flex min-w-0 flex-col gap-1">
          <span className="flex items-center gap-1.5">
            <Badge variant={STATE_TONE[m.state]}>{e('migrationState', m.state)}</Badge>
            {isActive(m.state) && (
              <LoaderCircle
                className="size-4 shrink-0 animate-spin text-info"
                aria-label={t('migrations.inProgress')}
              />
            )}
          </span>
          {m.error && <TableText value={m.error} className="text-xs text-destructive" />}
        </div>
      </TableCell>
      <TableCell className={HIDE}>
        <div className="flex min-w-0 flex-col">
          <TableText value={progress} className="text-xs tabular-nums" />
          {m.skipped > 0 && (
            <span className="truncate text-xs text-warning">
              {t('migrations.skipped', { count: formatNumber(m.skipped) })}
            </span>
          )}
        </div>
      </TableCell>
      <TableCell className={`${HIDE} text-muted-foreground`}>
        <RelativeTime iso={m.updatedAt} />
      </TableCell>
      <TableCell className="text-right">
        {canManage && actions.length > 0 && (
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button
                variant="ghost"
                size="sm"
                icon
                aria-label={t('migrations.rowActions', { id: m.id })}
                loading={control.isPending}
              >
                <MoreHorizontal className="size-4" aria-hidden />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              {safe.map((a) => {
                const ActionIcon = ACTION_ICON[a]
                return (
                  <DropdownMenuItem key={a} onClick={() => void run(a)}>
                    <ActionIcon aria-hidden />
                    {t(`migrations.actions.${a}`)}
                  </DropdownMenuItem>
                )
              })}
              {safe.length > 0 && danger.length > 0 && <DropdownMenuSeparator />}
              {danger.map((a) => {
                const ActionIcon = ACTION_ICON[a]
                return (
                  <DropdownMenuItem key={a} variant="destructive" onClick={() => void run(a)}>
                    <ActionIcon aria-hidden />
                    {t(`migrations.actions.${a}`)}
                  </DropdownMenuItem>
                )
              })}
            </DropdownMenuContent>
          </DropdownMenu>
        )}
      </TableCell>
    </TableRow>
  )
}

function StartMigrationModal({ onClose }: { onClose: () => void }) {
  const { t, e } = useI18n()
  const { show } = useErrorToast('migration-start')
  const queryClient = useQueryClient()
  const buckets = useQuery({ queryKey: keys.buckets, queryFn: api.buckets })
  const backends = useQuery({ queryKey: keys.backends, queryFn: api.backends })
  const [bucket, setBucket] = useState('')
  const [prefix, setPrefix] = useState('')
  const [backend, setBackend] = useState('')
  const [mode, setMode] = useState<MigrationMode>('copy')
  // Field errors appear after the first attempt to start (§10.3).
  const [submitted, setSubmitted] = useState(false)
  const id = useId()
  const fieldErrors = {
    bucket: submitted && !bucket ? t('migrations.chooseBucket') : undefined,
    backend: submitted && !backend ? t('migrations.chooseBackend') : undefined,
  }
  const enabledBackends = (backends.data?.backends ?? []).filter((b) => b.enabled)

  const start = useMutation({
    mutationFn: () => api.startMigration({ bucket, prefix, backend, mode }),
    onSuccess: (m) => {
      toast.success(t('migrations.started', { id: m.id }))
      void queryClient.invalidateQueries({ queryKey: keys.migrations })
      onClose()
    },
    onError: (error) => show(error, t('migrations.startFailed')),
  })

  function submit(event: FormEvent) {
    event.preventDefault()
    setSubmitted(true)
    if (!bucket || !backend) return
    start.mutate()
  }

  return (
    <Modal title={t('migrations.dialogTitle')} onClose={onClose} size="lg">
      <form onSubmit={submit} noValidate className="flex flex-col gap-4">
        <p className="text-sm text-muted-foreground">{t('migrations.dialogDescription')}</p>
        <div className="grid grid-cols-1 items-start gap-4 sm:grid-cols-2">
          <div className="flex flex-col gap-2">
            <Label htmlFor={`${id}-bucket`}>{t('migrations.bucket')}</Label>
            <Select value={bucket} onValueChange={setBucket}>
              <SelectTrigger
                id={`${id}-bucket`}
                aria-invalid={fieldErrors.bucket ? true : undefined}
              >
                <SelectValue placeholder={t('common.choose')} />
              </SelectTrigger>
              <SelectContent>
                {buckets.data?.buckets.map((b) => (
                  <SelectItem key={b.name} value={b.name}>
                    {b.name}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
            <FieldError>{fieldErrors.bucket}</FieldError>
          </div>
          <div className="flex flex-col gap-2">
            <Label htmlFor={`${id}-prefix`}>{t('migrations.prefix')}</Label>
            <Input
              id={`${id}-prefix`}
              value={prefix}
              onChange={(event) => setPrefix(event.target.value)}
              placeholder={t('migrations.prefixPlaceholder')}
            />
            <p className="text-xs text-muted-foreground">{t('migrations.prefixHint')}</p>
          </div>
        </div>
        <div className="flex flex-col gap-2">
          <Label htmlFor={`${id}-backend`}>{t('migrations.backend')}</Label>
          <Select value={backend} onValueChange={setBackend}>
            <SelectTrigger
              id={`${id}-backend`}
              aria-invalid={fieldErrors.backend ? true : undefined}
            >
              <SelectValue placeholder={t('common.choose')} />
            </SelectTrigger>
            <SelectContent>
              {enabledBackends.map((b) => (
                <SelectItem key={b.id} value={b.id}>
                  {b.name} ({b.kind}, {b.jurisdiction})
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
          {backends.data && enabledBackends.length === 0 && (
            <p className="text-xs text-muted-foreground">{t('migrations.noBackend')}</p>
          )}
          <FieldError>{fieldErrors.backend}</FieldError>
        </div>
        <div className="flex flex-col gap-2">
          <span className="text-sm font-medium">{t('migrations.mode')}</span>
          <SegmentedTabs
            items={MODES.map((m) => ({ value: m, label: e('migrationMode', m) }))}
            value={mode}
            onChange={setMode}
            aria-label={t('migrations.mode')}
            collapsible={false}
            stretch
          />
          <p className="text-xs text-muted-foreground">{t(`migrations.modes.${mode}`)}</p>
        </div>
        <div className="flex items-center justify-between gap-2">
          <Button type="button" variant="outline" onClick={onClose} disabled={start.isPending}>
            {t('common.cancel')}
          </Button>
          <Button type="submit" loading={start.isPending}>
            {t('migrations.startButton')}
          </Button>
        </div>
      </form>
    </Modal>
  )
}
