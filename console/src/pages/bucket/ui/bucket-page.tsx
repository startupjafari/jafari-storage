import { useId, useState, type FormEvent, type ReactNode } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link, getRouteApi } from '@tanstack/react-router'
import { Boxes, CalendarClock, Eye, Gauge, Globe, HardDrive, Play, ShieldAlert } from 'lucide-react'
import { api, keys } from 'shared/api/endpoints'
import { isNotFound } from 'shared/api/client'
import type { LifecycleAction, LifecycleReport, Quota, ResidencyPutResult } from 'shared/api/types'
import { Page, PageHeader } from 'shared/ui/legacy/page-header'
import { SectionPanel } from 'shared/ui/legacy/section-panel'
import { MetricTile } from 'shared/ui/legacy/metric-tile'
import { Badge } from 'shared/ui/legacy/badge'
import { Button, buttonVariants } from 'shared/ui/legacy/button'
import { Input } from 'shared/ui/legacy/input'
import { Field } from 'shared/ui/legacy/field'
import { Alert } from 'shared/ui/legacy/alert'
import { EmptyState } from 'shared/ui/legacy/empty-state'
import { usageTone } from 'shared/ui/legacy/progress'
import {
  Table,
  TableBody,
  TableCell,
  TableContainer,
  TableHead,
  TableHeader,
  TableRow,
} from 'shared/ui/legacy/table'
import { ErrorState, LoadingState, QueryView } from 'shared/ui/legacy/query-state'
import { Code, Hint, None, RelativeTime } from 'shared/ui/legacy/legacy-data'
import { ConfirmDialog } from 'shared/ui/legacy/legacy-dialog'
import { QuotaEditor, QuotaUsage } from 'features/edit-quota/ui/quota-editor'
import { useToast } from 'shared/ui/legacy/legacy-toast'
import { formatBytes, formatNumber, formatPercent } from 'shared/lib/format'
import { ObjectBrowser } from './object-browser'
import { useI18n } from 'shared/i18n'

const code = (chunks: ReactNode) => <Code>{chunks}</Code>

const route = getRouteApi('/buckets/$bucket')

export function BucketPage() {
  const { t, rich, e } = useI18n()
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
    <Page>
      <PageHeader
        title={bucket}
        back={{ to: '/buckets', label: t('bucket.back') }}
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
          icon={<Boxes />}
          title={rich('bucket.notFoundTitle', { bucket, code })}
          description={t('bucket.notFoundDescription')}
          action={
            <Link to="/buckets" className={buttonVariants({ variant: 'outline', size: 'md' })}>
              {t('bucket.backToAll')}
            </Link>
          }
        />
      ) : (
        <>
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-3 sh-stagger">
            <MetricTile
              icon={Boxes}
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
              tone="text-info"
              label={t('bucket.sizeStored')}
              loading={usage.isPending}
              value={entry ? formatBytes(entry.bytes) : '—'}
            />
            <MetricTile
              icon={Gauge}
              tone={quotaShare !== null && quotaShare >= 0.9 ? 'text-destructive' : 'text-chart-3'}
              label={t('bucket.quotaUsed')}
              loading={usage.isPending}
              value={quotaShare === null ? t('bucket.noQuota') : formatPercent(quotaShare, 0)}
              progress={quotaShare === null ? undefined : quotaShare * 100}
              progressTone={quotaShare === null ? undefined : usageTone(quotaShare * 100)}
            />
          </div>
          <ObjectBrowser bucket={bucket} />
          <div className="grid grid-cols-1 gap-4 lg:grid-cols-2">
            <QuotaCard bucket={bucket} />
            <ResidencyCard bucket={bucket} />
          </div>
          <LifecycleCard bucket={bucket} />
        </>
      )}
    </Page>
  )
}

function QuotaCard({ bucket }: { bucket: string }) {
  const { t, rich } = useI18n()
  const usage = useQuery({ queryKey: keys.usage, queryFn: api.usage })
  const toast = useToast()
  const queryClient = useQueryClient()
  const entry = usage.data?.buckets.find((b) => b.name === bucket)
  const save = useMutation({
    mutationFn: (q: Quota) => api.putBucketQuota(bucket, q),
    onSuccess: () => {
      toast.success(t('quota.saved'))
      void queryClient.invalidateQueries({ queryKey: keys.usage })
    },
    onError: (error) => toast.error(error, t('quota.saveFailed')),
  })
  const clear = useMutation({
    mutationFn: () => api.deleteBucketQuota(bucket),
    onSuccess: () => {
      toast.success(t('quota.removed'))
      void queryClient.invalidateQueries({ queryKey: keys.usage })
    },
    onError: (error) => toast.error(error, t('quota.removeFailed')),
  })
  return (
    <SectionPanel
      icon={<Gauge aria-hidden />}
      title={t('bucket.quota.title')}
      subtitle={t('bucket.quota.subtitle')}
    >
      <QueryView query={usage} skeleton="facts">
        {() => (
          <>
            {entry?.quota && <QuotaUsage entry={entry} />}
            <QuotaEditor
              key={JSON.stringify(entry?.quota ?? null)}
              clearMessage={rich('bucket.quota.clear', { bucket, code })}
              quota={entry?.quota ?? null}
              busy={save.isPending || clear.isPending}
              onSave={(q) => save.mutate(q)}
              onClear={() => clear.mutate()}
            />
          </>
        )}
      </QueryView>
    </SectionPanel>
  )
}

const LABEL = /^[a-z0-9-]{1,32}$/

function ResidencyCard({ bucket }: { bucket: string }) {
  const { t, rich } = useI18n()
  const toast = useToast()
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
  const [input, setInput] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [result, setResult] = useState<ResidencyPutResult | null>(null)
  const [confirmDelete, setConfirmDelete] = useState(false)
  const inputId = useId()
  const errorId = useId()

  const put = useMutation({
    mutationFn: (allowed: string[]) => api.putResidency(bucket, { allowed }),
    onSuccess: (r) => {
      setResult(r)
      setEditing(false)
      toast.success(
        r.violations > 0
          ? t('bucket.residency.savedViolations', { count: r.violations })
          : t('bucket.residency.saved'),
      )
      void queryClient.invalidateQueries({ queryKey: keys.residency(bucket) })
    },
    onError: (error) => toast.error(error, t('bucket.residency.saveFailed')),
  })
  const remove = useMutation({
    mutationFn: () => api.deleteResidency(bucket),
    onSuccess: () => {
      setResult(null)
      toast.success(t('bucket.residency.removed'))
      void queryClient.invalidateQueries({ queryKey: keys.residency(bucket) })
    },
    onError: (error) => toast.error(error, t('bucket.residency.removeFailed')),
    onSettled: () => setConfirmDelete(false),
  })

  function submit(event: FormEvent) {
    event.preventDefault()
    const allowed = Array.from(
      new Set(
        input
          .split(/[\s,]+/)
          .map((s) => s.trim())
          .filter(Boolean),
      ),
    )
    if (allowed.length === 0 || allowed.length > 32) {
      setError(t('bucket.residency.errorCount'))
      return
    }
    const bad = allowed.find((l) => !LABEL.test(l))
    if (bad) {
      setError(t('bucket.residency.errorLabel', { label: bad }))
      return
    }
    setError(null)
    put.mutate(allowed)
  }

  return (
    <SectionPanel
      icon={<Globe aria-hidden />}
      title={t('bucket.residency.title')}
      subtitle={t('bucket.residency.subtitle')}
      actions={
        residency.data !== undefined &&
        !editing && (
          <Button
            variant="outline"
            size="sm"
            onClick={() => {
              setInput(residency.data?.allowed.join(', ') ?? '')
              setEditing(true)
            }}
          >
            {residency.data ? t('bucket.residency.editRule') : t('bucket.residency.addRule')}
          </Button>
        )
      }
    >
      <QueryView query={residency} skeleton="rows">
        {(rule) =>
          editing ? (
            <form onSubmit={submit} noValidate className="flex flex-col gap-4">
              <Field
                id={inputId}
                label={t('bucket.residency.allowed')}
                hint={t('bucket.residency.allowedHint')}
                error={error}
                errorId={errorId}
              >
                <Input
                  id={inputId}
                  value={input}
                  onChange={(e) => setInput(e.target.value)}
                  placeholder={t('bucket.residency.placeholder')}
                  aria-invalid={error ? true : undefined}
                  aria-describedby={error ? errorId : undefined}
                  autoFocus
                />
              </Field>
              <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-between">
                <Button
                  variant="outline"
                  onClick={() => setEditing(false)}
                  disabled={put.isPending}
                >
                  {t('common.cancel')}
                </Button>
                <Button type="submit" loading={put.isPending}>
                  {t('bucket.residency.saveRule')}
                </Button>
              </div>
            </form>
          ) : rule ? (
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
              <Button
                variant="destructive"
                size="sm"
                onClick={() => setConfirmDelete(true)}
                disabled={remove.isPending}
              >
                {t('bucket.residency.removeRule')}
              </Button>
            </div>
          ) : (
            <p className="text-sm">{t('bucket.residency.none')}</p>
          )
        }
      </QueryView>
      {result && (
        <Alert
          variant={result.violations > 0 ? 'warning' : 'success'}
          role="status"
          title={
            result.violations > 0
              ? t('bucket.residency.violations', {
                  count: result.violations,
                  allowed: result.allowed.join(t('common.listSeparator')),
                })
              : t('bucket.residency.noViolations')
          }
        >
          {result.hint || undefined}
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
      {confirmDelete && (
        <ConfirmDialog
          title={t('bucket.residency.confirmTitle')}
          confirmLabel={t('bucket.residency.removeRule')}
          danger
          busy={remove.isPending}
          onCancel={() => setConfirmDelete(false)}
          onConfirm={() => remove.mutate()}
        >
          {rich('bucket.residency.confirmBody', { bucket, code })}
        </ConfirmDialog>
      )}
    </SectionPanel>
  )
}

function LifecycleCard({ bucket }: { bucket: string }) {
  const { t, rich } = useI18n()
  const actionLabel = (a: LifecycleAction) => t(`bucket.lifecycle.actions.${a.action}`)
  const toast = useToast()
  const queryClient = useQueryClient()
  const [report, setReport] = useState<LifecycleReport | null>(null)
  const [confirmApply, setConfirmApply] = useState(false)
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
    onError: (error) => toast.error(error, t('bucket.lifecycle.failed')),
    onSettled: () => setConfirmApply(false),
  })
  return (
    <SectionPanel
      icon={<CalendarClock aria-hidden />}
      title={t('bucket.lifecycle.title')}
      subtitle={t('bucket.lifecycle.subtitle')}
      actions={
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
            onClick={() => setConfirmApply(true)}
            disabled={run.isPending}
          >
            <Play aria-hidden />
            {t('bucket.lifecycle.applyNow')}
          </Button>
        </>
      }
    >
      {run.isPending && !report && (
        <LoadingState shape="rows" label={t('bucket.lifecycle.running')} />
      )}
      {run.isError && !report && <ErrorState error={run.error} />}
      {!report && !run.isPending && !run.isError && (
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
            <span className="tabular-nums text-muted-foreground">
              {t('bucket.lifecycle.skipped', { count: report.skipped })}
            </span>
          </div>
          {report.truncated && (
            <Alert variant="warning" title={t('bucket.lifecycle.truncatedTitle')}>
              {t('bucket.lifecycle.truncatedBody')}
            </Alert>
          )}
          {report.actions && report.actions.length > 0 ? (
            <div className="-mx-4 border-t border-border">
              <TableContainer label={t('bucket.lifecycle.tableLabel')}>
                <Table>
                  <TableHeader>
                    <TableRow>
                      <TableHead>{t('bucket.lifecycle.action')}</TableHead>
                      <TableHead>{t('bucket.lifecycle.key')}</TableHead>
                      <TableHead className="hidden md:table-cell">
                        {t('bucket.lifecycle.versionOrUpload')}
                      </TableHead>
                      <TableHead className="hidden sm:table-cell">
                        {t('bucket.lifecycle.rule')}
                      </TableHead>
                    </TableRow>
                  </TableHeader>
                  <TableBody>
                    {report.actions.map((a, i) => (
                      <TableRow key={i}>
                        <TableCell className="min-w-40">{actionLabel(a)}</TableCell>
                        <TableCell className="break-all">{a.key}</TableCell>
                        <TableCell className="hidden md:table-cell">
                          <Code>{'upload_id' in a ? a.upload_id : a.version_id}</Code>
                        </TableCell>
                        <TableCell className="hidden sm:table-cell">{a.rule ?? <None />}</TableCell>
                      </TableRow>
                    ))}
                  </TableBody>
                </Table>
              </TableContainer>
            </div>
          ) : (
            report.dryRun && (
              <Alert variant="success" title={t('bucket.lifecycle.nothingTitle')}>
                {t('bucket.lifecycle.nothingBody')}
              </Alert>
            )
          )}
        </>
      )}
      {confirmApply && (
        <ConfirmDialog
          title={t('bucket.lifecycle.confirmTitle')}
          confirmLabel={t('bucket.lifecycle.confirm')}
          danger
          busy={run.isPending}
          onCancel={() => setConfirmApply(false)}
          onConfirm={() => run.mutate(false)}
        >
          <p>{rich('bucket.lifecycle.confirmBody', { bucket, code })}</p>
          <p className="flex items-center gap-1.5">
            <ShieldAlert className="size-4 shrink-0 text-warning" aria-hidden />
            {t('bucket.lifecycle.confirmNote')}
          </p>
        </ConfirmDialog>
      )}
    </SectionPanel>
  )
}
