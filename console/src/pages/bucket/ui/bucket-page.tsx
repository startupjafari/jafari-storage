import { useId, useState, type FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link, getRouteApi, useNavigate } from '@tanstack/react-router'
import { toast } from 'sonner'
import { Boxes, CircleCheck, Eye, Gauge, HardDrive, Play, TriangleAlert } from 'lucide-react'
import { api, keys } from 'shared/api/endpoints'
import { isNotFound } from 'shared/api/client'
import type { LifecycleAction, LifecycleReport, Quota, ResidencyPutResult } from 'shared/api/types'
import {
  Alert,
  AlertDescription,
  AlertTitle,
  Badge,
  Button,
  Card,
  EmptyState,
  FieldError,
  Hint,
  Input,
  Label,
  MetricTile,
  Modal,
  PageHeader,
  QueryView,
  RelativeTime,
  SectionPanel,
  Skeleton,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
  TableText,
  buttonVariants,
  useConfirm,
} from 'shared/ui'
import { useErrorToast } from 'shared/lib'
import { QuotaEditor, QuotaUsage, usageTone } from 'features/edit-quota'
import { useCan } from 'entities/session'
import { formatBytes, formatNumber, formatPercent } from 'shared/lib/format'
import { useI18n } from 'shared/i18n'
import { ObjectBrowser } from './object-browser'

const route = getRouteApi('/buckets/$bucket')

export function BucketPage() {
  const { t, rich, e } = useI18n()
  const navigate = useNavigate()
  const { bucket } = route.useParams()
  const buckets = useQuery({ queryKey: keys.buckets, queryFn: api.buckets })
  const usage = useQuery({ queryKey: keys.usage, queryFn: api.usage })
  const found = buckets.data?.buckets.find((b) => b.name === bucket)
  const entry = usage.data?.buckets.find((b) => b.name === bucket)
  const quotaShare =
    entry?.quota && entry.quota.maxBytes
      ? entry.bytes / entry.quota.maxBytes
      : entry?.quota && entry.quota.maxObjects
        ? entry.objects / entry.quota.maxObjects
        : null

  return (
    <div className="flex w-full flex-1 flex-col gap-4">
      <PageHeader
        title={bucket}
        onBack={() => void navigate({ to: '/buckets' })}
        backLabel={t('bucket.back')}
        subtitle={
          found
            ? rich('bucket.subtitle', {
                tenant: found.tenantId,
                versioning: e('versioning', found.versioning),
                region: found.region,
                time: <RelativeTime iso={found.createdAt} />,
              })
            : t('bucket.subtitleFallback')
        }
      />
      {buckets.isSuccess && !found ? (
        <EmptyState
          icon={<Boxes className="size-6" aria-hidden />}
          title={t('bucket.notFoundTitle', { bucket })}
          description={t('bucket.notFoundDescription')}
          action={
            <Link to="/buckets" className={buttonVariants({ variant: 'outline' })}>
              {t('bucket.backToAll')}
            </Link>
          }
        />
      ) : (
        <>
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
            <MetricTile
              icon={Boxes}
              index={0}
              label={t('bucket.objects')}
              loading={usage.isPending}
              value={entry ? formatNumber(entry.objects) : '—'}
              hint={
                entry?.deleteMarkers
                  ? t('bucket.deleteMarkers', { count: entry.deleteMarkers })
                  : undefined
              }
            />
            <MetricTile
              icon={HardDrive}
              index={1}
              tone="text-info"
              label={t('bucket.sizeStored')}
              loading={usage.isPending}
              value={entry ? formatBytes(entry.bytes) : '—'}
            />
            <MetricTile
              icon={Gauge}
              index={2}
              tone={quotaShare !== null && quotaShare >= 0.9 ? 'text-destructive' : 'text-chart-3'}
              label={t('bucket.quotaUsed')}
              loading={usage.isPending}
              value={quotaShare === null ? t('bucket.noQuota') : formatPercent(quotaShare, 0)}
              progress={quotaShare === null ? undefined : Math.min(100, quotaShare * 100)}
              progressTone={quotaShare === null ? undefined : usageTone(quotaShare * 100)}
            />
          </div>
          <ObjectBrowser bucket={bucket} />
          <div className="grid grid-cols-1 items-start gap-4 lg:grid-cols-2">
            <QuotaCard bucket={bucket} />
            <ResidencyCard bucket={bucket} />
          </div>
          <LifecycleCard bucket={bucket} />
        </>
      )}
    </div>
  )
}

/** Label/value rows of the coming content. */
function RowsSkeleton() {
  return (
    <div className="flex flex-col gap-2" aria-hidden>
      {['92%', '78%', '85%'].map((w) => (
        <Skeleton key={w} className="h-4" style={{ width: w }} />
      ))}
    </div>
  )
}

function QuotaCard({ bucket }: { bucket: string }) {
  const { t } = useI18n()
  const usage = useQuery({ queryKey: keys.usage, queryFn: api.usage })
  const canManage = useCan('admin:ManageQuotas')
  const { show } = useErrorToast('bucket-quota')
  const queryClient = useQueryClient()
  const entry = usage.data?.buckets.find((b) => b.name === bucket)
  const save = useMutation({
    mutationFn: (q: Quota) => api.putBucketQuota(bucket, q),
    onSuccess: () => {
      toast.success(t('quota.saved'))
      void queryClient.invalidateQueries({ queryKey: keys.usage })
    },
    onError: (error) => show(error, t('quota.saveFailed')),
  })
  const clear = useMutation({
    mutationFn: () => api.deleteBucketQuota(bucket),
    onSuccess: () => {
      toast.success(t('quota.removed'))
      void queryClient.invalidateQueries({ queryKey: keys.usage })
    },
    onError: (error) => show(error, t('quota.removeFailed')),
  })
  return (
    <SectionPanel
      title={t('bucket.quota.title')}
      subtitle={t('bucket.quota.subtitle')}
      bodyClassName="flex flex-col gap-4"
    >
      <QueryView query={usage} skeleton={<RowsSkeleton />}>
        {() => (
          <>
            {entry?.quota ? (
              <QuotaUsage entry={entry} />
            ) : (
              !canManage && <p className="text-sm text-muted-foreground">{t('quota.none')}</p>
            )}
            {canManage && (
              <QuotaEditor
                key={JSON.stringify(entry?.quota ?? null)}
                clearMessage={t('bucket.quota.clear', { bucket })}
                quota={entry?.quota ?? null}
                busy={save.isPending || clear.isPending}
                onSave={(q) => save.mutate(q)}
                onClear={() => clear.mutate()}
              />
            )}
          </>
        )}
      </QueryView>
    </SectionPanel>
  )
}

const LABEL = /^[a-z0-9-]{1,32}$/

function ResidencyCard({ bucket }: { bucket: string }) {
  const { t, rich } = useI18n()
  const { show } = useErrorToast('bucket-residency')
  const confirm = useConfirm()
  const canManage = useCan('admin:ManageCluster')
  const queryClient = useQueryClient()
  const residency = useQuery({
    queryKey: keys.residency(bucket),
    // No rule is a normal state, not an error.
    queryFn: async () => {
      try {
        return await api.residency(bucket)
      } catch (e) {
        if (isNotFound(e)) return null
        throw e
      }
    },
  })
  const [editing, setEditing] = useState(false)
  const [result, setResult] = useState<ResidencyPutResult | null>(null)

  const remove = useMutation({
    mutationFn: () => api.deleteResidency(bucket),
    onSuccess: () => {
      setResult(null)
      toast.success(t('bucket.residency.removed'))
      void queryClient.invalidateQueries({ queryKey: keys.residency(bucket) })
    },
    onError: (error) => show(error, t('bucket.residency.removeFailed')),
  })

  async function askRemove() {
    const ok = await confirm({
      title: t('bucket.residency.confirmTitle'),
      description: t('bucket.residency.confirmBody', { bucket }),
      confirmLabel: t('bucket.residency.removeRule'),
      destructive: true,
    })
    if (ok) remove.mutate()
  }

  return (
    <SectionPanel
      title={t('bucket.residency.title')}
      subtitle={t('bucket.residency.subtitle')}
      bodyClassName="flex flex-col gap-3"
      actions={
        canManage &&
        residency.data !== undefined && (
          <Button variant="outline" size="sm" onClick={() => setEditing(true)}>
            {residency.data ? t('bucket.residency.editRule') : t('bucket.residency.addRule')}
          </Button>
        )
      }
    >
      <QueryView query={residency} skeleton={<RowsSkeleton />}>
        {(rule) =>
          rule ? (
            <div className="flex flex-wrap items-center justify-between gap-3">
              <div className="flex flex-wrap items-center gap-1.5">
                <span className="text-sm text-muted-foreground">
                  {t('bucket.residency.onlyIn')}
                </span>
                {rule.allowed.map((j) => (
                  <Badge key={j} variant="info">
                    {j}
                  </Badge>
                ))}
              </div>
              {canManage && (
                <Button
                  variant="ghost"
                  size="sm"
                  className="text-destructive hover:bg-destructive/10 hover:text-destructive"
                  onClick={() => void askRemove()}
                  loading={remove.isPending}
                >
                  {t('bucket.residency.removeRule')}
                </Button>
              )}
            </div>
          ) : (
            <p className="text-sm">{t('bucket.residency.none')}</p>
          )
        }
      </QueryView>
      {result && (
        <Alert variant={result.violations > 0 ? 'warning' : 'success'} role="status">
          {result.violations > 0 ? <TriangleAlert aria-hidden /> : <CircleCheck aria-hidden />}
          <AlertTitle>
            {result.violations > 0
              ? t('bucket.residency.violations', {
                  count: result.violations,
                  allowed: result.allowed.join(t('common.listSeparator')),
                })
              : t('bucket.residency.noViolations')}
          </AlertTitle>
          {result.hint && <AlertDescription>{result.hint}</AlertDescription>}
        </Alert>
      )}
      <Hint>
        {rich('bucket.residency.explain', {
          link: (chunks) => (
            <Link to="/migrations" className="font-medium text-primary hover:underline">
              {chunks}
            </Link>
          ),
        })}
      </Hint>
      {editing && (
        <ResidencyModal
          bucket={bucket}
          initial={residency.data?.allowed.join(', ') ?? ''}
          title={residency.data ? t('bucket.residency.editRule') : t('bucket.residency.addRule')}
          onClose={() => setEditing(false)}
          onSaved={(r) => {
            setResult(r)
            setEditing(false)
          }}
        />
      )}
    </SectionPanel>
  )
}

function ResidencyModal({
  bucket,
  initial,
  title,
  onClose,
  onSaved,
}: {
  bucket: string
  initial: string
  title: string
  onClose: () => void
  onSaved: (result: ResidencyPutResult) => void
}) {
  const { t } = useI18n()
  const { show } = useErrorToast('bucket-residency-form')
  const queryClient = useQueryClient()
  const [input, setInput] = useState(initial)
  const [submitted, setSubmitted] = useState(false)
  const inputId = useId()

  const labels = Array.from(
    new Set(
      input
        .split(/[\s,]+/)
        .map((s) => s.trim())
        .filter(Boolean),
    ),
  )
  const bad = labels.find((l) => !LABEL.test(l))
  const error =
    labels.length === 0 || labels.length > 32
      ? t('bucket.residency.errorCount')
      : bad
        ? t('bucket.residency.errorLabel', { label: bad })
        : null
  const shownError = submitted ? error : null

  const put = useMutation({
    mutationFn: (allowed: string[]) => api.putResidency(bucket, { allowed }),
    onSuccess: (r) => {
      toast.success(
        r.violations > 0
          ? t('bucket.residency.savedViolations', { count: r.violations })
          : t('bucket.residency.saved'),
      )
      void queryClient.invalidateQueries({ queryKey: keys.residency(bucket) })
      onSaved(r)
    },
    onError: (e) => show(e, t('bucket.residency.saveFailed')),
  })

  function submit(event: FormEvent) {
    event.preventDefault()
    setSubmitted(true)
    if (error) return
    put.mutate(labels)
  }

  return (
    <Modal title={title} onClose={onClose} size="lg">
      <form onSubmit={submit} noValidate className="flex flex-col gap-4">
        <div className="flex flex-col gap-2">
          <Label htmlFor={inputId}>{t('bucket.residency.allowed')}</Label>
          <Input
            id={inputId}
            value={input}
            onChange={(e) => setInput(e.target.value)}
            placeholder={t('bucket.residency.placeholder')}
            aria-invalid={shownError ? true : undefined}
            autoFocus
          />
          <p className="text-xs text-muted-foreground">{t('bucket.residency.allowedHint')}</p>
          <FieldError>{shownError}</FieldError>
        </div>
        <div className="flex items-center justify-between gap-2">
          <Button type="button" variant="outline" onClick={onClose}>
            {t('common.cancel')}
          </Button>
          <Button type="submit" loading={put.isPending}>
            {t('bucket.residency.saveRule')}
          </Button>
        </div>
      </form>
    </Modal>
  )
}

// Action · key · version or upload · rule. On phones: action and key.
const LIFECYCLE_COLS = ['22%', '38%', '24%', '16%'] as const
const LIFECYCLE_COLS_NARROW = ['40%', '60%', '0', '0'] as const
const HIDE = 'hidden md:table-cell'

function LifecycleCard({ bucket }: { bucket: string }) {
  const { t } = useI18n()
  const actionLabel = (a: LifecycleAction) => t(`bucket.lifecycle.actions.${a.action}`)
  const { show } = useErrorToast('bucket-lifecycle')
  const confirm = useConfirm()
  const canRun = useCan('admin:RunMaintenance')
  const queryClient = useQueryClient()
  const [report, setReport] = useState<LifecycleReport | null>(null)
  const run = useMutation({
    mutationFn: (dryRun: boolean) => api.runLifecycle(bucket, dryRun),
    onSuccess: (r) => {
      setReport(r)
      if (!r.dryRun) {
        toast.success(t('bucket.lifecycle.appliedToast'))
        void queryClient.invalidateQueries({ queryKey: keys.usage })
        void queryClient.invalidateQueries({ queryKey: keys.objectsOf(bucket) })
      }
    },
    onError: (error) => show(error, t('bucket.lifecycle.failed')),
  })

  async function apply() {
    const ok = await confirm({
      title: t('bucket.lifecycle.confirmTitle'),
      description: `${t('bucket.lifecycle.confirmBody', { bucket })} ${t('bucket.lifecycle.confirmNote')}`,
      confirmLabel: t('bucket.lifecycle.confirm'),
      destructive: true,
    })
    if (ok) run.mutate(false)
  }

  return (
    <SectionPanel
      title={t('bucket.lifecycle.title')}
      subtitle={t('bucket.lifecycle.subtitle')}
      bodyClassName="flex flex-col gap-3"
      actions={
        canRun && (
          <>
            <Button
              variant="outline"
              size="sm"
              onClick={() => run.mutate(true)}
              loading={run.isPending && run.variables === true}
            >
              <Eye aria-hidden />
              {t('bucket.lifecycle.preview')}
            </Button>
            <Button
              variant="destructive"
              size="sm"
              onClick={() => void apply()}
              loading={run.isPending && run.variables === false}
              disabled={run.isPending}
            >
              <Play aria-hidden />
              {t('bucket.lifecycle.applyNow')}
            </Button>
          </>
        )
      }
    >
      {run.isPending && !report && <RowsSkeleton />}
      {!report && !run.isPending && (
        <p className="text-sm text-muted-foreground">{t('bucket.lifecycle.intro')}</p>
      )}
      {report && (
        <>
          <div className="flex flex-wrap items-center gap-x-3 gap-y-1.5 text-sm">
            <Badge variant={report.dryRun ? 'info' : 'success'}>
              {report.dryRun ? t('bucket.lifecycle.dryRun') : t('bucket.lifecycle.applied')}
            </Badge>
            <span className="tabular-nums">
              {t('bucket.lifecycle.expired', { count: report.expired })}
            </span>
            <span className="tabular-nums">
              {t('bucket.lifecycle.noncurrentDeleted', { count: report.noncurrentDeleted })}
            </span>
            <span className="tabular-nums">
              {t('bucket.lifecycle.deleteMarkersRemoved', { count: report.deleteMarkersRemoved })}
            </span>
            <span className="tabular-nums">
              {t('bucket.lifecycle.uploadsAborted', { count: report.uploadsAborted })}
            </span>
            <span className="text-muted-foreground tabular-nums">
              {t('bucket.lifecycle.skipped', { count: report.skipped })}
            </span>
          </div>
          {report.truncated && (
            <Alert variant="warning">
              <TriangleAlert aria-hidden />
              <AlertTitle>{t('bucket.lifecycle.truncatedTitle')}</AlertTitle>
              <AlertDescription>{t('bucket.lifecycle.truncatedBody')}</AlertDescription>
            </Alert>
          )}
          {report.actions && report.actions.length > 0 ? (
            <Card className="gap-0 overflow-hidden py-0">
              <Table
                fixed
                scrollBody
                cols={LIFECYCLE_COLS}
                colsNarrow={LIFECYCLE_COLS_NARROW}
                aria-label={t('bucket.lifecycle.tableLabel')}
              >
                <TableHeader>
                  <TableRow>
                    <TableHead>{t('bucket.lifecycle.action')}</TableHead>
                    <TableHead>{t('bucket.lifecycle.key')}</TableHead>
                    <TableHead className={HIDE}>{t('bucket.lifecycle.versionOrUpload')}</TableHead>
                    <TableHead className={HIDE}>{t('bucket.lifecycle.rule')}</TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {report.actions.map((a) => {
                    const id = 'upload_id' in a ? a.upload_id : a.version_id
                    return (
                      <TableRow key={`${a.action}:${a.key}:${id}`}>
                        <TableCell>
                          <TableText value={actionLabel(a)} />
                        </TableCell>
                        <TableCell>
                          <TableText value={a.key} />
                        </TableCell>
                        <TableCell className={HIDE}>
                          <TableText value={id} className="font-mono text-xs" />
                        </TableCell>
                        <TableCell className={HIDE}>
                          <TableText value={a.rule ?? null} />
                        </TableCell>
                      </TableRow>
                    )
                  })}
                </TableBody>
              </Table>
            </Card>
          ) : (
            report.dryRun && (
              <Alert variant="success" role="status">
                <CircleCheck aria-hidden />
                <AlertTitle>{t('bucket.lifecycle.nothingTitle')}</AlertTitle>
                <AlertDescription>{t('bucket.lifecycle.nothingBody')}</AlertDescription>
              </Alert>
            )
          )}
        </>
      )}
    </SectionPanel>
  )
}
