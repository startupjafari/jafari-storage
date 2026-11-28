import { useId, useState, type FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { BarChart3, Cloud, Plug, Plus, Trash2 } from 'lucide-react'
import { api, keys } from 'shared/api/endpoints'
import { ApiError, errorMessage, isNotConfigured } from 'shared/api/client'
import type { Backend, BackendKind, NewBackend } from 'shared/api/types'
import { Page, PageHeader } from 'shared/ui/legacy/page-header'
import { SectionPanel } from 'shared/ui/legacy/section-panel'
import { Badge } from 'shared/ui/legacy/badge'
import { Button } from 'shared/ui/legacy/button'
import { Input } from 'shared/ui/legacy/input'
import { Field } from 'shared/ui/legacy/field'
import { Checkbox } from 'shared/ui/legacy/checkbox'
import { Label } from 'shared/ui/legacy/label'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from 'shared/ui/legacy/select'
import { ToggleSwitch } from 'shared/ui/legacy/toggle-switch'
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
import { Facts, Hint, RelativeTime } from 'shared/ui/legacy/legacy-data'
import { ConfirmDialog, Modal } from 'shared/ui/legacy/legacy-dialog'
import { useToast } from 'shared/ui/legacy/legacy-toast'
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

export function BackendsPage() {
  const { t, rich } = useI18n()
  const backends = useQuery({ queryKey: keys.backends, queryFn: api.backends })
  // Creating and checking need placement; the cluster endpoint tells.
  const cluster = useQuery({ queryKey: keys.cluster, queryFn: api.cluster })
  const placementOff = cluster.isError && isNotConfigured(cluster.error)
  const [creating, setCreating] = useState(false)

  return (
    <Page>
      <PageHeader
        title={t('backends.title')}
        subtitle={t('backends.subtitle')}
        actions={
          <Button size="md" onClick={() => setCreating(true)} disabled={placementOff}>
            <Plus aria-hidden />
            {t('backends.add')}
          </Button>
        }
      />
      {placementOff && (
        <Alert variant="info" role="status" title={t('backends.placementOffTitle')}>
          {t('backends.placementOff')}
        </Alert>
      )}
      <Hint title={t('backends.whatTitle')}>
        {rich('backends.what', {
          b: (chunks) => <strong className="font-medium text-foreground">{chunks}</strong>,
        })}
      </Hint>
      <SectionPanel
        icon={<Cloud aria-hidden />}
        title={t('backends.list')}
        subtitle={t('backends.listSubtitle')}
        flush
      >
        <QueryView query={backends} feature={t('backends.feature')} skeleton="table">
          {({ backends: list }) =>
            list.length === 0 ? (
              <EmptyState
                className="m-4"
                icon={<Cloud />}
                title={t('backends.emptyTitle')}
                description={t('backends.emptyDescription')}
                action={
                  !placementOff && (
                    <Button variant="outline" size="md" onClick={() => setCreating(true)}>
                      <Plus aria-hidden />
                      {t('backends.addFirst')}
                    </Button>
                  )
                }
              />
            ) : (
              <TableContainer label={t('backends.list')}>
                <Table>
                  <TableHeader>
                    <TableRow>
                      <TableHead>{t('backends.name')}</TableHead>
                      <TableHead className="hidden lg:table-cell">{t('backends.target')}</TableHead>
                      <TableHead className="hidden sm:table-cell">
                        {t('backends.jurisdiction')}
                      </TableHead>
                      <TableHead className="hidden md:table-cell">{t('backends.status')}</TableHead>
                      <TableHead className="hidden xl:table-cell">
                        {t('backends.created')}
                      </TableHead>
                      <TableHead>
                        <span className="sr-only">{t('common.actions')}</span>
                      </TableHead>
                    </TableRow>
                  </TableHeader>
                  <TableBody>
                    {list.map((b) => (
                      <BackendRow key={b.id} b={b} placementOff={placementOff} />
                    ))}
                  </TableBody>
                </Table>
              </TableContainer>
            )
          }
        </QueryView>
      </SectionPanel>
      {creating && <CreateBackendDialog onClose={() => setCreating(false)} />}
    </Page>
  )
}

function BackendRow({ b, placementOff }: { b: Backend; placementOff: boolean }) {
  const { t } = useI18n()
  const toast = useToast()
  const queryClient = useQueryClient()
  const [confirmDelete, setConfirmDelete] = useState(false)
  const [deleteError, setDeleteError] = useState<string | null>(null)
  const [usageOpen, setUsageOpen] = useState(false)
  const invalidate = () => void queryClient.invalidateQueries({ queryKey: keys.backends })

  const check = useMutation({
    mutationFn: () => api.checkBackend(b.id),
    onSuccess: (r) =>
      r.reachable
        ? toast.success(t('backends.reachable', { name: b.name }))
        : toast.error(
            r.error ?? t('backends.unreachable', { name: b.name }),
            t('backends.unreachable', { name: b.name }),
          ),
    onError: (error) => toast.error(error, t('backends.checkFailed', { name: b.name })),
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
    onError: (error) => toast.error(error, t('backends.changeFailed', { name: b.name })),
  })
  const remove = useMutation({
    mutationFn: () => api.deleteBackend(b.id),
    onSuccess: () => {
      toast.success(t('backends.deleted', { name: b.name }))
      setConfirmDelete(false)
      invalidate()
    },
    onError: (error) => {
      // 409 BackendInUse: keep the dialog open and explain why.
      setDeleteError(errorMessage(error))
      toast.error(error, t('backends.deleteFailed', { name: b.name }))
    },
  })

  return (
    <TableRow>
      <TableCell>
        <div className="flex items-center gap-2.5">
          <span className="hidden size-8 shrink-0 items-center justify-center rounded-lg bg-primary/10 text-primary sm:flex">
            <Cloud className="size-4" aria-hidden />
          </span>
          <div className="min-w-0">
            <span className="font-medium">{b.name}</span>
            <div className="text-xs text-muted-foreground">
              {KIND_LABEL[b.kind] ?? b.kind} · <span className="font-mono">{b.id}</span>
            </div>
            <div className="mt-1 flex gap-1 md:hidden">
              <Badge variant={b.enabled ? 'success' : 'secondary'}>
                {b.enabled ? t('backends.enabledBadge') : t('backends.disabledBadge')}
              </Badge>
              <Badge variant="outline" className="sm:hidden">
                {b.jurisdiction}
              </Badge>
            </div>
          </div>
        </div>
      </TableCell>
      <TableCell className="hidden max-w-72 lg:table-cell">
        <span className="break-all">{b.endpoint}</span>
        <div className="text-xs text-muted-foreground">
          {b.bucket}
          {b.prefix ? `/${b.prefix}` : ''} · {b.region}
          {b.pathStyle ? ` · ${t('backends.pathStyle')}` : ''}
        </div>
      </TableCell>
      <TableCell className="hidden sm:table-cell">
        <Badge variant="outline">{b.jurisdiction}</Badge>
      </TableCell>
      <TableCell className="hidden md:table-cell">
        <Badge variant={b.enabled ? 'success' : 'secondary'}>
          {b.enabled ? t('backends.enabledBadge') : t('backends.disabledBadge')}
        </Badge>
      </TableCell>
      <TableCell className="hidden text-muted-foreground xl:table-cell">
        <RelativeTime iso={b.createdAt} />
      </TableCell>
      <TableCell>
        <TableActions className="flex-wrap">
          <Button
            variant="ghost"
            size="sm"
            onClick={() => check.mutate()}
            loading={check.isPending}
            disabled={placementOff}
          >
            <Plug aria-hidden />
            <ActionLabel>{t('backends.check')}</ActionLabel>
          </Button>
          <Button variant="ghost" size="sm" onClick={() => setUsageOpen(true)}>
            <BarChart3 aria-hidden />
            <ActionLabel>{t('backends.usage')}</ActionLabel>
          </Button>
          {/* The switch keeps clear of the buttons beside it. */}
          <span className="inline-flex px-2">
            <ToggleSwitch
              checked={b.enabled}
              onChange={() => toggle.mutate()}
              disabled={toggle.isPending}
              label={t('common.enabledFor', { name: b.name })}
            />
          </span>
          <Button
            variant="destructive"
            size="sm"
            onClick={() => {
              setDeleteError(null)
              setConfirmDelete(true)
            }}
            disabled={remove.isPending}
          >
            <Trash2 aria-hidden />
            <ActionLabel>{t('common.delete')}</ActionLabel>
          </Button>
        </TableActions>
        {usageOpen && <BackendUsage id={b.id} name={b.name} onClose={() => setUsageOpen(false)} />}
        {confirmDelete && (
          <ConfirmDialog
            title={t('backends.deleteTitle', { name: b.name })}
            confirmLabel={t('backends.deleteConfirm')}
            danger
            busy={remove.isPending}
            onCancel={() => setConfirmDelete(false)}
            onConfirm={() => remove.mutate()}
          >
            <p>{t('backends.deleteBody')}</p>
            {deleteError && (
              <Alert variant="destructive" role="alert" title={t('errors.serverRefused')}>
                {deleteError}
              </Alert>
            )}
          </ConfirmDialog>
        )}
      </TableCell>
    </TableRow>
  )
}

function BackendUsage({ id, name, onClose }: { id: string; name: string; onClose: () => void }) {
  const { t } = useI18n()
  const detail = useQuery({ queryKey: [...keys.backends, id], queryFn: () => api.backend(id) })
  return (
    <Modal
      title={t('backends.usageTitle', { name })}
      description={t('backends.usageDescription')}
      onClose={onClose}
    >
      <QueryView query={detail} skeleton="facts">
        {(b) =>
          b.usage ? (
            <Facts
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
              title={t('backends.usageEmptyTitle')}
              description={t('backends.usageEmptyDescription')}
            />
          )
        }
      </QueryView>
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

function CreateBackendDialog({ onClose }: { onClose: () => void }) {
  const { t } = useI18n()
  const toast = useToast()
  const queryClient = useQueryClient()
  const [form, setForm] = useState<NewBackend>(EMPTY)
  const [error, setError] = useState<string | null>(null)
  // Field errors show after the first attempt to add and follow the input (StudentHub §10.3).
  const [submitted, setSubmitted] = useState(false)
  const id = useId()
  const formId = useId()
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
      setError(
        e instanceof ApiError && e.code === 'BackendUnreachable'
          ? t('backends.errors.unreachable', { detail: e.message })
          : `${t('backends.errors.createFailed')}: ${errorMessage(e)}`,
      ),
  })

  function submit(event: FormEvent) {
    event.preventDefault()
    setSubmitted(true)
    setError(null)
    if (!backendProblem(form)) create.mutate()
  }

  const field = (
    key: 'name' | 'endpoint' | 'region' | 'bucket' | 'prefix' | 'accessKey' | 'jurisdiction',
    label: string,
    extra?: { placeholder?: string; hint?: string },
  ) => (
    <Field
      id={`${id}-${key}`}
      label={label}
      hint={extra?.hint}
      error={fieldError(key)}
      errorId={`${id}-${key}-error`}
    >
      <Input
        id={`${id}-${key}`}
        aria-invalid={fieldError(key) ? true : undefined}
        aria-describedby={fieldError(key) ? `${id}-${key}-error` : undefined}
        value={form[key]}
        onChange={(e) => set(key, e.target.value)}
        placeholder={extra?.placeholder}
        autoComplete="off"
        spellCheck={false}
      />
    </Field>
  )

  return (
    <Modal
      title={t('backends.createTitle')}
      description={t('backends.createDescription')}
      onClose={onClose}
      wide
      footer={
        <>
          <Button variant="outline" onClick={onClose} disabled={create.isPending}>
            {t('common.cancel')}
          </Button>
          <Button type="submit" form={formId} loading={create.isPending}>
            {t('backends.add')}
          </Button>
        </>
      }
    >
      <form id={formId} onSubmit={submit} noValidate className="flex flex-col gap-5">
        <div className="grid grid-cols-1 items-start gap-4 sm:grid-cols-2">
          {field('name', t('backends.name'), {
            placeholder: t('backends.namePlaceholder'),
            hint: t('backends.nameHint'),
          })}
          <Field id={`${id}-kind`} label={t('backends.kind')}>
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
          </Field>
          {field('endpoint', t('backends.endpoint'), { placeholder: 'https://…' })}
          {field('region', t('backends.region'), { placeholder: 'us-east-1' })}
          {field('bucket', t('backends.bucket'))}
          {field('prefix', t('backends.prefix'), { hint: t('backends.prefixHint') })}
          {field('accessKey', t('backends.accessKey'))}
          <Field
            id={`${id}-secret`}
            label={t('backends.secretKey')}
            hint={t('backends.secretHint')}
            error={fieldError('secretKey')}
            errorId={`${id}-secret-error`}
          >
            <Input
              id={`${id}-secret`}
              aria-invalid={fieldError('secretKey') ? true : undefined}
              aria-describedby={fieldError('secretKey') ? `${id}-secret-error` : undefined}
              type="password"
              value={form.secretKey}
              onChange={(e) => set('secretKey', e.target.value)}
              autoComplete="new-password"
            />
          </Field>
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
        {error && (
          <Alert variant="destructive" role="alert">
            {error}
          </Alert>
        )}
      </form>
    </Modal>
  )
}

/** A flag with its explanation: StudentHub's `<Label><Checkbox/>text</Label>`, the hint under the text. */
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
    <div className="flex flex-col gap-1.5">
      <Label className="gap-2.5 leading-snug">
        <Checkbox
          checked={checked}
          onCheckedChange={(v) => onChange(v === true)}
          aria-describedby={`${id}-hint`}
        />
        {label}
      </Label>
      <p id={`${id}-hint`} className="pl-7.5 text-xs break-words text-muted-foreground">
        {hint}
      </p>
    </div>
  )
}
