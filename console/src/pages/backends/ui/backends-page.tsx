import { useId, useState, type FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { BarChart3, Cloud, MoreHorizontal, PlugZap, Plus, Trash2 } from 'lucide-react'
import { toast } from 'sonner'
import { api, keys } from 'shared/api/endpoints'
import { ApiError, isNotConfigured } from 'shared/api/client'
import type { Backend, BackendKind, NewBackend } from 'shared/api/types'
import { useCan } from 'entities/session'
import {
  Alert,
  AlertDescription,
  AlertTitle,
  Badge,
  Button,
  Card,
  Checkbox,
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
  EmptyState,
  ErrorState,
  Facts,
  FieldError,
  Hint,
  Input,
  Label,
  Modal,
  NotConfigured,
  PageHeader,
  QueryView,
  RelativeTime,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
  Skeleton,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TablePagination,
  TableRow,
  TableSkeletonRows,
  TableText,
  ToggleSwitch,
  useConfirm,
  useTableSort,
} from 'shared/ui'
import { useErrorToast } from 'shared/lib'
import { formatBytes, formatNumber } from 'shared/lib/format'
import { translate, useI18n } from 'shared/i18n'

const KINDS: { value: BackendKind; label: string }[] = [
  { value: 's3', label: 'Amazon S3' },
  { value: 'r2', label: 'Cloudflare R2' },
  { value: 'minio', label: 'MinIO' },
  { value: 'jafari', label: 'Jafari Storage' },
]

const KIND_LABEL: Record<string, string> = Object.fromEntries(KINDS.map((k) => [k.value, k.label]))

const LABEL = /^[a-z0-9-]{1,32}$/

const PAGE_SIZES = [20, 50, 100] as const

// Name · target · jurisdiction · status · created · actions. On a phone: name, status and
// actions; the target and jurisdiction move into the line under the name.
const COLS = ['24%', '30%', '11%', '17%', 'calc(18% - 3.5rem)', '3.5rem'] as const
const COLS_NARROW = ['58%', '0', '0', 'calc(42% - 3.5rem)', '0', '3.5rem'] as const
const HIDE = 'hidden md:table-cell'
const SKELETON_COLS = [undefined, HIDE, HIDE, undefined, HIDE, undefined]

function backendValue(b: Backend, key: string): unknown {
  switch (key) {
    case 'name':
      return b.name
    case 'target':
      return b.endpoint
    case 'jurisdiction':
      return b.jurisdiction
    case 'status':
      return b.enabled ? 0 : 1
    case 'created':
      return b.createdAt
    default:
      return null
  }
}

export function BackendsPage() {
  const { t, rich } = useI18n()
  const canManage = useCan('admin:ManageCluster')
  const backends = useQuery({ queryKey: keys.backends, queryFn: api.backends })
  // Creating and checking need placement; the cluster endpoint tells.
  const cluster = useQuery({ queryKey: keys.cluster, queryFn: api.cluster })
  const placementOff = cluster.isError && isNotConfigured(cluster.error)
  const [creating, setCreating] = useState(false)
  const list = backends.data?.backends ?? []

  return (
    <div className="flex min-h-0 w-full flex-1 flex-col gap-4">
      <PageHeader
        title={t('backends.title')}
        subtitle={t('backends.subtitle')}
        actions={
          canManage && (
            <Button size="md" onClick={() => setCreating(true)} disabled={placementOff}>
              <Plus aria-hidden />
              {t('backends.add')}
            </Button>
          )
        }
      />
      {placementOff && (
        <Alert variant="info" role="status">
          <PlugZap aria-hidden />
          <AlertTitle>{t('backends.placementOffTitle')}</AlertTitle>
          <AlertDescription>{t('backends.placementOff')}</AlertDescription>
        </Alert>
      )}
      <Hint title={t('backends.whatTitle')}>
        {rich('backends.what', {
          b: (chunks) => <strong className="font-medium text-foreground">{chunks}</strong>,
        })}
      </Hint>
      {backends.isError ? (
        isNotConfigured(backends.error) ? (
          <NotConfigured feature={t('backends.feature')} />
        ) : (
          <ErrorState error={backends.error} onRetry={() => void backends.refetch()} />
        )
      ) : backends.isSuccess && list.length === 0 ? (
        <EmptyState
          icon={<Cloud className="size-6" aria-hidden />}
          title={t('backends.emptyTitle')}
          description={t('backends.emptyDescription')}
          action={
            canManage &&
            !placementOff && (
              <Button variant="outline" onClick={() => setCreating(true)}>
                <Plus aria-hidden />
                {t('backends.addFirst')}
              </Button>
            )
          }
        />
      ) : (
        <BackendsTable list={list} loading={backends.isPending} placementOff={placementOff} />
      )}
      {creating && <CreateBackendModal onClose={() => setCreating(false)} />}
    </div>
  )
}

function BackendsTable({
  list,
  loading,
  placementOff,
}: {
  list: Backend[]
  loading: boolean
  placementOff: boolean
}) {
  const { t } = useI18n()
  const { rows, sort, toggle } = useTableSort(list, backendValue)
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
        aria-label={t('backends.list')}
      >
        <TableHeader>
          <TableRow>
            <TableHead sortKey="name" sort={sort} onSort={toggle}>
              {t('backends.name')}
            </TableHead>
            <TableHead sortKey="target" sort={sort} onSort={toggle} className={HIDE}>
              {t('backends.target')}
            </TableHead>
            <TableHead sortKey="jurisdiction" sort={sort} onSort={toggle} className={HIDE}>
              {t('backends.jurisdiction')}
            </TableHead>
            <TableHead sortKey="status" sort={sort} onSort={toggle}>
              {t('backends.status')}
            </TableHead>
            <TableHead sortKey="created" sort={sort} onSort={toggle} className={HIDE}>
              {t('backends.created')}
            </TableHead>
            <TableHead>
              <span className="sr-only">{t('common.actions')}</span>
            </TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {loading && <TableSkeletonRows columns={SKELETON_COLS} />}
          {shown.map((b) => (
            <BackendRow key={b.id} b={b} placementOff={placementOff} />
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

function BackendRow({ b, placementOff }: { b: Backend; placementOff: boolean }) {
  const { t } = useI18n()
  const confirm = useConfirm()
  const canManage = useCan('admin:ManageCluster')
  const { show, showText } = useErrorToast(`backend-${b.id}`)
  const queryClient = useQueryClient()
  const [usageOpen, setUsageOpen] = useState(false)
  const invalidate = () => void queryClient.invalidateQueries({ queryKey: keys.backends })

  const check = useMutation({
    mutationFn: () => api.checkBackend(b.id),
    onSuccess: (r) =>
      r.reachable
        ? toast.success(t('backends.reachable', { name: b.name }))
        : showText(t('backends.unreachable', { name: b.name }), r.error ?? undefined),
    onError: (error) => show(error, t('backends.checkFailed', { name: b.name })),
  })
  const toggle = useMutation({
    mutationFn: () => api.setBackendEnabled(b.id, !b.enabled),
    onSuccess: (r) => {
      toast.success(
        r.enabled
          ? t('backends.enabled', { name: b.name })
          : t('backends.disabled', { name: b.name }),
      )
      invalidate()
    },
    onError: (error) => show(error, t('backends.changeFailed', { name: b.name })),
  })
  // A 409 BackendInUse says why the backend stays; its message is the toast's detail.
  const remove = useMutation({
    mutationFn: () => api.deleteBackend(b.id),
    onSuccess: () => {
      toast.success(t('backends.deleted', { name: b.name }))
      invalidate()
    },
    onError: (error) => show(error, t('backends.deleteFailed', { name: b.name })),
  })

  async function askDelete() {
    const ok = await confirm({
      title: t('backends.deleteTitle', { name: b.name }),
      description: t('backends.deleteBody'),
      confirmLabel: t('backends.deleteConfirm'),
      destructive: true,
    })
    if (ok) remove.mutate()
  }

  const status = (
    <Badge variant={b.enabled ? 'success' : 'secondary'}>
      {b.enabled ? t('backends.enabledBadge') : t('backends.disabledBadge')}
    </Badge>
  )

  return (
    <TableRow>
      <TableCell>
        <div className="flex min-w-0 items-center gap-3">
          <span className="hidden size-9 shrink-0 items-center justify-center rounded-lg bg-primary/10 text-primary sm:flex">
            <Cloud className="size-5" aria-hidden />
          </span>
          <div className="flex min-w-0 flex-col">
            <TableText value={b.name} className="font-medium" />
            <span className="truncate text-xs text-muted-foreground">
              {KIND_LABEL[b.kind] ?? b.kind} · <span className="font-mono">{b.id}</span>
              <span className="md:hidden"> · {b.jurisdiction}</span>
            </span>
          </div>
        </div>
      </TableCell>
      <TableCell className={HIDE}>
        <div className="flex min-w-0 flex-col">
          <TableText value={b.endpoint} />
          <span className="truncate text-xs text-muted-foreground">
            {b.bucket}
            {b.prefix ? `/${b.prefix}` : ''} · {b.region}
            {b.pathStyle ? ` · ${t('backends.pathStyle')}` : ''}
          </span>
        </div>
      </TableCell>
      <TableCell className={HIDE}>
        <Badge variant="outline" className="max-w-full truncate">
          {b.jurisdiction}
        </Badge>
      </TableCell>
      <TableCell>
        {canManage ? (
          // On/off applies at once: a switch, its state also as a word next to it.
          <span className="flex items-center gap-2">
            <ToggleSwitch
              checked={b.enabled}
              onChange={() => toggle.mutate()}
              disabled={toggle.isPending}
              label={t('common.enabledFor', { name: b.name })}
            />
            {status}
          </span>
        ) : (
          status
        )}
      </TableCell>
      <TableCell className={`${HIDE} text-muted-foreground`}>
        <RelativeTime iso={b.createdAt} />
      </TableCell>
      <TableCell className="text-right">
        <DropdownMenu>
          <DropdownMenuTrigger asChild>
            <Button
              variant="ghost"
              size="sm"
              icon
              aria-label={t('backends.rowActions', { name: b.name })}
              loading={check.isPending || remove.isPending}
            >
              <MoreHorizontal className="size-4" aria-hidden />
            </Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end">
            <DropdownMenuItem onClick={() => setUsageOpen(true)}>
              <BarChart3 aria-hidden />
              {t('backends.usage')}
            </DropdownMenuItem>
            {canManage && !placementOff && (
              <DropdownMenuItem onClick={() => check.mutate()}>
                <PlugZap aria-hidden />
                {t('backends.check')}
              </DropdownMenuItem>
            )}
            {canManage && (
              <>
                <DropdownMenuSeparator />
                <DropdownMenuItem variant="destructive" onClick={() => void askDelete()}>
                  <Trash2 aria-hidden />
                  {t('common.delete')}
                </DropdownMenuItem>
              </>
            )}
          </DropdownMenuContent>
        </DropdownMenu>
        {usageOpen && <BackendUsage id={b.id} name={b.name} onClose={() => setUsageOpen(false)} />}
      </TableCell>
    </TableRow>
  )
}

function BackendUsage({ id, name, onClose }: { id: string; name: string; onClose: () => void }) {
  const { t } = useI18n()
  const detail = useQuery({ queryKey: [...keys.backends, id], queryFn: () => api.backend(id) })
  return (
    <Modal title={t('backends.usageTitle', { name })} onClose={onClose} size="md">
      <div className="flex flex-col gap-4 text-left">
        <p className="text-sm text-muted-foreground">{t('backends.usageDescription')}</p>
        <QueryView
          query={detail}
          skeleton={
            <div className="flex flex-col gap-2">
              {['blobs', 'bytes', 'damaged'].map((k) => (
                <Skeleton key={k} className="h-5 w-full" />
              ))}
            </div>
          }
        >
          {(b) =>
            b.usage ? (
              <Facts
                className="text-sm"
                items={[
                  [t('backends.blobs'), formatNumber(b.usage.blobs)],
                  [t('backends.bytes'), formatBytes(b.usage.bytes)],
                  [
                    t('backends.damaged'),
                    <span
                      key="d"
                      className={b.usage.damaged ? 'font-medium text-destructive' : undefined}
                    >
                      {formatNumber(b.usage.damaged)}
                    </span>,
                  ],
                ]}
              />
            ) : (
              <EmptyState
                icon={<BarChart3 className="size-6" aria-hidden />}
                title={t('backends.usageEmptyTitle')}
                description={t('backends.usageEmptyDescription')}
              />
            )
          }
        </QueryView>
      </div>
    </Modal>
  )
}

const EMPTY: NewBackend = {
  name: '',
  kind: 's3',
  endpoint: '',
  region: 'us-east-1',
  bucket: '',
  prefix: '',
  pathStyle: true,
  accessKey: '',
  secretKey: '',
  jurisdiction: '',
  skipCheck: false,
}

type BackendField = 'name' | 'endpoint' | 'bucket' | 'jurisdiction' | 'accessKey' | 'secretKey'

/** Client-side checks mirroring the server's: the first problem and the field it belongs to. */
export function backendProblem(b: NewBackend): { field: BackendField; message: string } | null {
  if (!LABEL.test(b.name)) return { field: 'name', message: translate('backends.errors.name') }
  if (!b.endpoint.trim())
    return { field: 'endpoint', message: translate('backends.errors.endpointRequired') }
  if (!/^https?:\/\//.test(b.endpoint.trim()))
    return { field: 'endpoint', message: translate('backends.errors.endpointScheme') }
  if (!b.bucket.trim()) return { field: 'bucket', message: translate('backends.errors.bucket') }
  if (!LABEL.test(b.jurisdiction))
    return { field: 'jurisdiction', message: translate('backends.errors.jurisdiction') }
  if (!b.accessKey.trim())
    return { field: 'accessKey', message: translate('backends.errors.credentials') }
  if (!b.secretKey) return { field: 'secretKey', message: translate('backends.errors.credentials') }
  return null
}

/** The first problem's message, or null. */
export function validateBackend(b: NewBackend): string | null {
  return backendProblem(b)?.message ?? null
}

type TextField = 'name' | 'endpoint' | 'region' | 'bucket' | 'prefix' | 'accessKey' | 'jurisdiction'

function CreateBackendModal({ onClose }: { onClose: () => void }) {
  const { t } = useI18n()
  const { show, showText } = useErrorToast('backend-create')
  const queryClient = useQueryClient()
  const [form, setForm] = useState<NewBackend>(EMPTY)
  // Field errors show after the first attempt to add and follow the input (§10.3).
  const [submitted, setSubmitted] = useState(false)
  const id = useId()
  const set = <K extends keyof NewBackend>(key: K, value: NewBackend[K]) =>
    setForm((f) => ({ ...f, [key]: value }))
  const problem = submitted ? backendProblem(form) : null
  const fieldError = (key: string) => (problem?.field === key ? problem.message : undefined)

  const create = useMutation({
    mutationFn: () =>
      api.createBackend({
        ...form,
        endpoint: form.endpoint.trim(),
        bucket: form.bucket.trim(),
        prefix: form.prefix.trim(),
        region: form.region.trim() || 'us-east-1',
        accessKey: form.accessKey.trim(),
      }),
    onSuccess: (b) => {
      toast.success(t('backends.added', { name: b.name }))
      void queryClient.invalidateQueries({ queryKey: keys.backends })
      onClose()
    },
    onError: (e) =>
      e instanceof ApiError && e.code === 'BackendUnreachable'
        ? showText(t('backends.errors.unreachable', { detail: e.message }))
        : show(e, t('backends.errors.createFailed')),
  })

  function submit(event: FormEvent) {
    event.preventDefault()
    setSubmitted(true)
    if (!backendProblem(form)) create.mutate()
  }

  const field = (
    key: TextField,
    label: string,
    extra?: { placeholder?: string; hint?: string; type?: string; autoComplete?: string },
  ) => (
    <div className="flex flex-col gap-2">
      <Label htmlFor={`${id}-${key}`}>{label}</Label>
      <Input
        id={`${id}-${key}`}
        aria-invalid={fieldError(key) ? true : undefined}
        value={form[key]}
        onChange={(e) => set(key, e.target.value)}
        placeholder={extra?.placeholder}
        autoComplete="off"
        spellCheck={false}
      />
      {extra?.hint && <p className="text-xs text-muted-foreground">{extra.hint}</p>}
      <FieldError>{fieldError(key)}</FieldError>
    </div>
  )

  return (
    <Modal title={t('backends.createTitle')} onClose={onClose}>
      <form onSubmit={submit} noValidate className="flex flex-col gap-4">
        <p className="text-sm text-muted-foreground">{t('backends.createDescription')}</p>
        <div className="grid grid-cols-1 items-start gap-4 sm:grid-cols-2">
          {field('name', t('backends.name'), {
            placeholder: t('backends.namePlaceholder'),
            hint: t('backends.nameHint'),
          })}
          <div className="flex flex-col gap-2">
            <Label htmlFor={`${id}-kind`}>{t('backends.kind')}</Label>
            <Select value={form.kind} onValueChange={(v) => set('kind', v as BackendKind)}>
              <SelectTrigger id={`${id}-kind`}>
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {KINDS.map((k) => (
                  <SelectItem key={k.value} value={k.value}>
                    {k.label} ({k.value})
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
          {field('endpoint', t('backends.endpoint'), { placeholder: 'https://…' })}
          {field('region', t('backends.region'), { placeholder: 'us-east-1' })}
          {field('bucket', t('backends.bucket'))}
          {field('prefix', t('backends.prefix'), { hint: t('backends.prefixHint') })}
          {field('accessKey', t('backends.accessKey'))}
          <div className="flex flex-col gap-2">
            <Label htmlFor={`${id}-secret`}>{t('backends.secretKey')}</Label>
            <Input
              id={`${id}-secret`}
              aria-invalid={fieldError('secretKey') ? true : undefined}
              type="password"
              value={form.secretKey}
              onChange={(e) => set('secretKey', e.target.value)}
              autoComplete="new-password"
            />
            <p className="text-xs text-muted-foreground">{t('backends.secretHint')}</p>
            <FieldError>{fieldError('secretKey')}</FieldError>
          </div>
          {field('jurisdiction', t('backends.jurisdiction'), {
            placeholder: t('backends.jurisdictionPlaceholder'),
            hint: t('backends.jurisdictionHint'),
          })}
        </div>
        <div className="flex flex-col gap-4">
          <CheckboxRow
            id={`${id}-path-style`}
            checked={form.pathStyle}
            onChange={(v) => set('pathStyle', v)}
            label={t('backends.pathStyleLabel')}
            hint={t('backends.pathStyleHint')}
          />
          <CheckboxRow
            id={`${id}-skip-check`}
            checked={form.skipCheck}
            onChange={(v) => set('skipCheck', v)}
            label={t('backends.skipCheck')}
            hint={t('backends.skipCheckHint')}
          />
        </div>
        <div className="flex items-center justify-between gap-2">
          <Button type="button" variant="outline" onClick={onClose} disabled={create.isPending}>
            {t('common.cancel')}
          </Button>
          <Button type="submit" loading={create.isPending}>
            {t('backends.add')}
          </Button>
        </div>
      </form>
    </Modal>
  )
}

/** A flag with its explanation: StudentHub's `<label><Checkbox/>text</label>`, the hint under it. */
function CheckboxRow({
  id,
  checked,
  onChange,
  label,
  hint,
}: {
  id: string
  checked: boolean
  onChange: (value: boolean) => void
  label: string
  hint: string
}) {
  return (
    <div className="flex flex-col gap-1">
      <label className="flex items-center gap-2 text-sm">
        <Checkbox
          checked={checked}
          onCheckedChange={(v) => onChange(v === true)}
          aria-describedby={`${id}-hint`}
        />
        {label}
      </label>
      <p id={`${id}-hint`} className="pl-6 text-xs break-words text-muted-foreground">
        {hint}
      </p>
    </div>
  )
}
