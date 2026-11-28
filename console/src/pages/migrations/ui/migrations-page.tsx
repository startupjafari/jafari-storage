import { useId, useState, type FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import {
  ArrowLeftRight,
  Copy,
  LoaderCircle,
  MoveRight,
  Pause,
  Play,
  Plus,
  Undo2,
  Undo,
  X,
} from 'lucide-react'
import { api, keys } from 'shared/api/endpoints'
import { errorMessage, isNotConfigured } from 'shared/api/client'
import type { Migration, MigrationAction, MigrationMode, MigrationState } from 'shared/api/types'
import { Page, PageHeader } from 'shared/ui/legacy/page-header'
import { SectionPanel } from 'shared/ui/legacy/section-panel'
import { Badge, type BadgeVariant } from 'shared/ui/legacy/badge'
import { Button } from 'shared/ui/legacy/button'
import { Input } from 'shared/ui/legacy/input'
import { Field } from 'shared/ui/legacy/field'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from 'shared/ui/legacy/select'
import { SegmentedTabs } from 'shared/ui/legacy/segmented-tabs'
import { Alert } from 'shared/ui/legacy/alert'
import { EmptyState } from 'shared/ui/legacy/empty-state'
import {
  ActionLabel,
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
import { RelativeTime } from 'shared/ui/legacy/legacy-data'
import { ConfirmDialog, Modal } from 'shared/ui/legacy/legacy-dialog'
import { useToast } from 'shared/ui/legacy/legacy-toast'
import { formatBytes, formatNumber } from 'shared/lib/format'
import { useI18n } from 'shared/i18n'

export const MODES: MigrationMode[] = ['copy', 'move', 'recall']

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

export function MigrationsPage() {
  const { t, rich, e } = useI18n()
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

  return (
    <Page>
      <PageHeader
        title={t('migrations.title')}
        subtitle={t('migrations.subtitle')}
        actions={
          <Button size="md" onClick={() => setStarting(true)} disabled={placementOff}>
            <Plus aria-hidden />
            {t('migrations.start')}
          </Button>
        }
      />
      {placementOff && (
        <Alert variant="info" role="status" title={t('backends.placementOffTitle')}>
          {t('migrations.placementOff')}
        </Alert>
      )}
      <div className="grid grid-cols-1 gap-3 md:grid-cols-3">
        {MODES.map((m) => {
          const Icon = MODE_ICON[m]
          return (
            <div
              key={m}
              className="flex items-start gap-3 rounded-xl bg-card px-4 py-3 ring-1 ring-foreground/10"
            >
              <span className="flex size-8 shrink-0 items-center justify-center rounded-lg bg-primary/10 text-primary">
                <Icon className="size-4" aria-hidden />
              </span>
              <div className="min-w-0">
                <p className="text-sm font-semibold">{e('migrationMode', m)}</p>
                <p className="text-xs leading-relaxed text-muted-foreground">
                  {t(`migrations.modes.${m}`)}
                </p>
              </div>
            </div>
          )
        })}
      </div>
      <SectionPanel
        icon={<ArrowLeftRight aria-hidden />}
        title={t('migrations.all')}
        subtitle={t('migrations.allSubtitle')}
        flush
      >
        <QueryView query={migrations} feature={t('migrations.feature')} skeleton="table">
          {({ migrations: list }) =>
            list.length === 0 ? (
              <EmptyState
                className="m-4"
                icon={<ArrowLeftRight />}
                title={t('migrations.emptyTitle')}
                description={rich('migrations.emptyDescription', {
                  link: (chunks) => (
                    <Link to="/backends" className="font-medium text-primary hover:underline">
                      {chunks}
                    </Link>
                  ),
                })}
                action={
                  !placementOff && (
                    <Button variant="outline" size="md" onClick={() => setStarting(true)}>
                      <Plus aria-hidden />
                      {t('migrations.startFirst')}
                    </Button>
                  )
                }
              />
            ) : (
              <TableContainer label={t('migrations.title')}>
                <Table>
                  <TableHeader>
                    <TableRow>
                      <TableHead>{t('migrations.migration')}</TableHead>
                      <TableHead className="hidden sm:table-cell">{t('migrations.mode')}</TableHead>
                      <TableHead className="hidden md:table-cell">
                        {t('migrations.backend')}
                      </TableHead>
                      <TableHead>{t('migrations.state')}</TableHead>
                      <TableHead className="hidden lg:table-cell">
                        {t('migrations.progress')}
                      </TableHead>
                      <TableHead className="hidden xl:table-cell">
                        {t('migrations.updated')}
                      </TableHead>
                      <TableHead>
                        <span className="sr-only">{t('common.actions')}</span>
                      </TableHead>
                    </TableRow>
                  </TableHeader>
                  <TableBody>
                    {list.map((m) => (
                      <MigrationRow key={m.id} m={m} backendName={names.get(m.backendId)} />
                    ))}
                  </TableBody>
                </Table>
              </TableContainer>
            )
          }
        </QueryView>
      </SectionPanel>
      {starting && <StartDialog onClose={() => setStarting(false)} />}
    </Page>
  )
}

function MigrationRow({ m, backendName }: { m: Migration; backendName: string | undefined }) {
  const { t, e } = useI18n()
  const toast = useToast()
  const queryClient = useQueryClient()
  const [confirm, setConfirm] = useState<ConfirmedAction | null>(null)
  const control = useMutation({
    mutationFn: (action: MigrationAction) => api.controlMigration(m.id, action),
    onSuccess: (_r, action) => {
      toast.success(t(`migrations.requested.${action}`, { id: m.id }))
      void queryClient.invalidateQueries({ queryKey: keys.migrations })
    },
    onError: (error) => toast.error(error, t('migrations.changeFailed', { id: m.id })),
    onSettled: () => setConfirm(null),
  })
  const run = (action: MigrationAction) =>
    needsConfirm(action) ? setConfirm(action) : control.mutate(action)
  const Icon = MODE_ICON[m.mode] ?? Copy

  return (
    <TableRow>
      <TableCell>
        <span className="font-medium">{m.bucket}</span>
        {m.prefix && <span className="text-muted-foreground">/{m.prefix}</span>}
        <div className="text-xs text-muted-foreground">
          <span className="font-mono">{m.id}</span>
          <span className="lg:hidden">
            {' '}
            · {t('migrations.objectsShort', { count: formatNumber(m.objects) })} ·{' '}
            {formatBytes(m.bytes)}
          </span>
        </div>
      </TableCell>
      <TableCell className="hidden sm:table-cell">
        <span className="inline-flex items-center gap-1.5">
          <Icon className="size-3.5 text-muted-foreground" aria-hidden />
          {e('migrationMode', m.mode)}
        </span>
      </TableCell>
      <TableCell className="hidden md:table-cell">
        {backendName ?? <span className="font-mono text-xs">{m.backendId}</span>}
      </TableCell>
      <TableCell>
        <span className="inline-flex items-center gap-1.5">
          <Badge variant={STATE_TONE[m.state]}>{e('migrationState', m.state)}</Badge>
          {isActive(m.state) && (
            <LoaderCircle
              className="size-3.5 animate-spin text-info"
              aria-label={t('migrations.inProgress')}
            />
          )}
        </span>
        {m.error && (
          <div className="mt-1 max-w-72 text-xs break-words text-destructive">{m.error}</div>
        )}
      </TableCell>
      <TableCell className="hidden text-xs lg:table-cell">
        <span className="tabular-nums">
          {t('migrations.progressFull', {
            objects: formatNumber(m.objects),
            blobs: formatNumber(m.blobs),
            bytes: formatBytes(m.bytes),
          })}
        </span>
        {m.skipped > 0 && (
          <span className="text-warning">
            {' '}
            · {t('migrations.skipped', { count: formatNumber(m.skipped) })}
          </span>
        )}
      </TableCell>
      <TableCell className="hidden text-muted-foreground xl:table-cell">
        <RelativeTime iso={m.updatedAt} />
      </TableCell>
      <TableCell>
        <TableActions className="flex-wrap">
          {allowedActions(m.state).map((a) => {
            const ActionIcon = ACTION_ICON[a]
            return (
              <Button
                key={a}
                variant={needsConfirm(a) ? 'destructive' : 'outline'}
                size="sm"
                onClick={() => run(a)}
                disabled={control.isPending}
              >
                <ActionIcon aria-hidden />
                <ActionLabel>{t(`migrations.actions.${a}`)}</ActionLabel>
              </Button>
            )
          })}
        </TableActions>
        {confirm && (
          <ConfirmDialog
            title={t(CONFIRM[confirm].title)}
            confirmLabel={t(CONFIRM[confirm].button)}
            danger
            busy={control.isPending}
            onCancel={() => setConfirm(null)}
            onConfirm={() => control.mutate(confirm)}
          >
            {t(CONFIRM[confirm].body)}
          </ConfirmDialog>
        )}
      </TableCell>
    </TableRow>
  )
}

function StartDialog({ onClose }: { onClose: () => void }) {
  const { t, e } = useI18n()
  const toast = useToast()
  const queryClient = useQueryClient()
  const buckets = useQuery({ queryKey: keys.buckets, queryFn: api.buckets })
  const backends = useQuery({ queryKey: keys.backends, queryFn: api.backends })
  const [bucket, setBucket] = useState('')
  const [prefix, setPrefix] = useState('')
  const [backend, setBackend] = useState('')
  const [mode, setMode] = useState<MigrationMode>('copy')
  const [error, setError] = useState<string | null>(null)
  // Field errors appear after the first attempt to start (StudentHub §10.3).
  const [submitted, setSubmitted] = useState(false)
  const id = useId()
  const formId = useId()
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
    onError: (error) => setError(`${t('migrations.startFailed')}: ${errorMessage(error)}`),
  })

  function submit(event: FormEvent) {
    event.preventDefault()
    setSubmitted(true)
    setError(null)
    if (!bucket || !backend) return
    start.mutate()
  }

  return (
    <Modal
      title={t('migrations.dialogTitle')}
      description={t('migrations.dialogDescription')}
      onClose={onClose}
      footer={
        <>
          <Button variant="outline" onClick={onClose} disabled={start.isPending}>
            {t('common.cancel')}
          </Button>
          <Button type="submit" form={formId} loading={start.isPending}>
            {t('migrations.startButton')}
          </Button>
        </>
      }
    >
      <form id={formId} onSubmit={submit} noValidate className="flex flex-col gap-4">
        <div className="grid grid-cols-1 items-start gap-4 sm:grid-cols-2">
          <Field id={`${id}-bucket`} label={t('migrations.bucket')} error={fieldErrors.bucket}>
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
          </Field>
          <Field
            id={`${id}-prefix`}
            label={t('migrations.prefix')}
            hint={t('migrations.prefixHint')}
          >
            <Input
              id={`${id}-prefix`}
              value={prefix}
              onChange={(event) => setPrefix(event.target.value)}
              placeholder={t('migrations.prefixPlaceholder')}
            />
          </Field>
        </div>
        <Field
          id={`${id}-backend`}
          label={t('migrations.backend')}
          hint={
            backends.data && enabledBackends.length === 0 ? t('migrations.noBackend') : undefined
          }
          error={fieldErrors.backend}
        >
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
        </Field>
        <Field label={t('migrations.mode')} hint={t(`migrations.modes.${mode}`)}>
          <SegmentedTabs
            items={MODES.map((m) => ({ value: m, label: e('migrationMode', m) }))}
            value={mode}
            onChange={setMode}
            aria-label={t('migrations.mode')}
            stretch
          />
        </Field>
        {error && (
          <Alert variant="destructive" role="alert">
            {error}
          </Alert>
        )}
      </form>
    </Modal>
  )
}
