import { useId, useState, type FormEvent } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Link, getRouteApi } from '@tanstack/react-router';
import { Boxes, CalendarClock, Eye, Gauge, Globe, HardDrive, Play, ShieldAlert } from 'lucide-react';
import { api, keys } from '../api/endpoints';
import { isNotFound } from '../api/client';
import type { LifecycleAction, LifecycleReport, Quota, ResidencyPutResult } from '../api/types';
import { Page, PageHeader } from '../components/ui/page-header';
import { SectionPanel } from '../components/ui/section-panel';
import { MetricTile } from '../components/ui/metric-tile';
import { Badge } from '../components/ui/badge';
import { Button, buttonVariants } from '../components/ui/button';
import { Input } from '../components/ui/input';
import { Field } from '../components/ui/field';
import { Alert } from '../components/ui/alert';
import { EmptyState } from '../components/ui/empty-state';
import { usageTone } from '../components/ui/progress';
import { Table, TableBody, TableCell, TableContainer, TableHead, TableHeader, TableRow } from '../components/ui/table';
import { ErrorState, LoadingState, QueryView } from '../components/states';
import { Code, Hint, None, RelativeTime } from '../components/data';
import { ConfirmDialog } from '../components/dialog';
import { QuotaEditor, QuotaUsage } from '../components/QuotaEditor';
import { useToast } from '../components/toast';
import { formatBytes, formatNumber, formatPercent } from '../lib/format';
import { ObjectBrowser } from './ObjectBrowser';

const route = getRouteApi('/buckets/$bucket');

export function BucketPage() {
  const { bucket } = route.useParams();
  const buckets = useQuery({ queryKey: keys.buckets, queryFn: api.buckets });
  const usage = useQuery({ queryKey: keys.usage, queryFn: api.usage });
  const found = buckets.data?.buckets.find((b) => b.name === bucket);
  const entry = usage.data?.buckets.find((b) => b.name === bucket);
  const quotaShare =
    entry?.quota && entry.quota.maxBytes
      ? entry.bytes / entry.quota.maxBytes
      : entry?.quota && entry.quota.maxObjects
        ? entry.objects / entry.quota.maxObjects
        : null;

  return (
    <Page>
      <PageHeader
        title={bucket}
        back={{ to: '/buckets', label: 'All buckets' }}
        subtitle={
          found ? (
            <>
              Tenant {found.tenantId} · versioning {found.versioning} · region {found.region} · created{' '}
              <RelativeTime iso={found.createdAt} />
            </>
          ) : (
            'Objects, quota, residency and lifecycle of this bucket.'
          )
        }
      />
      {buckets.isSuccess && !found ? (
        <EmptyState
          icon={<Boxes />}
          title={
            <>
              There is no bucket named <Code>{bucket}</Code>
            </>
          }
          description="It may have been deleted, or the address was mistyped."
          action={
            <Link to="/buckets" className={buttonVariants({ variant: 'outline', size: 'md' })}>
              Back to all buckets
            </Link>
          }
        />
      ) : (
        <>
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-3 sh-stagger">
            <MetricTile
              icon={Boxes}
              label="Objects"
              loading={usage.isPending}
              value={entry ? formatNumber(entry.objects) : '—'}
              hint={entry?.deleteMarkers ? `${formatNumber(entry.deleteMarkers)} delete markers` : undefined}
            />
            <MetricTile
              icon={HardDrive}
              tone="text-info"
              label="Size stored by clients"
              loading={usage.isPending}
              value={entry ? formatBytes(entry.bytes) : '—'}
            />
            <MetricTile
              icon={Gauge}
              tone={quotaShare !== null && quotaShare >= 0.9 ? 'text-destructive' : 'text-chart-3'}
              label="Quota used"
              loading={usage.isPending}
              value={quotaShare === null ? 'No quota' : formatPercent(quotaShare, 0)}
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
  );
}

function QuotaCard({ bucket }: { bucket: string }) {
  const usage = useQuery({ queryKey: keys.usage, queryFn: api.usage });
  const toast = useToast();
  const queryClient = useQueryClient();
  const entry = usage.data?.buckets.find((b) => b.name === bucket);
  const save = useMutation({
    mutationFn: (q: Quota) => api.putBucketQuota(bucket, q),
    onSuccess: () => {
      toast.success('Quota saved');
      void queryClient.invalidateQueries({ queryKey: keys.usage });
    },
    onError: (e) => toast.error(e, 'Could not save the quota'),
  });
  const clear = useMutation({
    mutationFn: () => api.deleteBucketQuota(bucket),
    onSuccess: () => {
      toast.success('Quota removed');
      void queryClient.invalidateQueries({ queryKey: keys.usage });
    },
    onError: (e) => toast.error(e, 'Could not remove the quota'),
  });
  return (
    <SectionPanel
      icon={<Gauge aria-hidden />}
      title="Quota"
      subtitle="A cap on this bucket's size or object count. Uploads that would pass it are refused."
    >
      <QueryView query={usage} skeleton="facts">
        {() => (
          <>
            {entry?.quota && <QuotaUsage entry={entry} />}
            <QuotaEditor
              key={JSON.stringify(entry?.quota ?? null)}
              subject={`Bucket ${bucket}`}
              quota={entry?.quota ?? null}
              busy={save.isPending || clear.isPending}
              onSave={(q) => save.mutate(q)}
              onClear={() => clear.mutate()}
            />
          </>
        )}
      </QueryView>
    </SectionPanel>
  );
}

const LABEL = /^[a-z0-9-]{1,32}$/;

function ResidencyCard({ bucket }: { bucket: string }) {
  const toast = useToast();
  const queryClient = useQueryClient();
  const residency = useQuery({
    queryKey: keys.residency(bucket),
    // No rule is a normal state, not an error.
    queryFn: async () => {
      try {
        return await api.residency(bucket);
      } catch (e) {
        if (isNotFound(e)) return null;
        throw e;
      }
    },
  });
  const [editing, setEditing] = useState(false);
  const [input, setInput] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [result, setResult] = useState<ResidencyPutResult | null>(null);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const inputId = useId();
  const errorId = useId();

  const put = useMutation({
    mutationFn: (allowed: string[]) => api.putResidency(bucket, { allowed }),
    onSuccess: (r) => {
      setResult(r);
      setEditing(false);
      toast.success(
        r.violations > 0
          ? `Residency rule saved; ${formatNumber(r.violations)} blobs still have copies outside it`
          : 'Residency rule saved',
      );
      void queryClient.invalidateQueries({ queryKey: keys.residency(bucket) });
    },
    onError: (e) => toast.error(e, 'Could not save the residency rule'),
  });
  const remove = useMutation({
    mutationFn: () => api.deleteResidency(bucket),
    onSuccess: () => {
      setResult(null);
      toast.success('Residency rule removed');
      void queryClient.invalidateQueries({ queryKey: keys.residency(bucket) });
    },
    onError: (e) => toast.error(e, 'Could not remove the residency rule'),
    onSettled: () => setConfirmDelete(false),
  });

  function submit(event: FormEvent) {
    event.preventDefault();
    const allowed = Array.from(
      new Set(
        input
          .split(/[\s,]+/)
          .map((s) => s.trim())
          .filter(Boolean),
      ),
    );
    if (allowed.length === 0 || allowed.length > 32) {
      setError('List 1 to 32 jurisdictions.');
      return;
    }
    const bad = allowed.find((l) => !LABEL.test(l));
    if (bad) {
      setError(`“${bad}” is not a valid jurisdiction label (1-32 of a-z, 0-9 and -).`);
      return;
    }
    setError(null);
    put.mutate(allowed);
  }

  return (
    <SectionPanel
      icon={<Globe aria-hidden />}
      title="Residency"
      subtitle="The jurisdictions (countries or regions) where copies of this bucket's data may be kept."
      actions={
        residency.data !== undefined &&
        !editing && (
          <Button
            variant="outline"
            size="sm"
            onClick={() => {
              setInput(residency.data?.allowed.join(', ') ?? '');
              setEditing(true);
            }}
          >
            {residency.data ? 'Edit rule' : 'Add rule'}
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
                label="Allowed jurisdictions"
                hint="Comma- or space-separated labels, e.g. kz, eu. They must match the jurisdiction of your nodes and backends."
                error={error}
                errorId={errorId}
              >
                <Input
                  id={inputId}
                  value={input}
                  onChange={(e) => setInput(e.target.value)}
                  placeholder="e.g. kz, eu"
                  aria-invalid={error ? true : undefined}
                  aria-describedby={error ? errorId : undefined}
                  autoFocus
                />
              </Field>
              <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-between">
                <Button variant="outline" onClick={() => setEditing(false)} disabled={put.isPending}>
                  Cancel
                </Button>
                <Button type="submit" loading={put.isPending}>
                  Save rule
                </Button>
              </div>
            </form>
          ) : rule ? (
            <div className="flex flex-wrap items-center justify-between gap-3">
              <div className="flex flex-wrap items-center gap-1.5">
                <span className="text-sm text-muted-foreground">Copies may live only in</span>
                {rule.allowed.map((j) => (
                  <Badge key={j} variant="info">
                    {j}
                  </Badge>
                ))}
              </div>
              <Button variant="destructive" size="sm" onClick={() => setConfirmDelete(true)} disabled={remove.isPending}>
                Remove rule
              </Button>
            </div>
          ) : (
            <p className="text-sm">No residency rule: copies may live anywhere.</p>
          )
        }
      </QueryView>
      {result && (
        <Alert
          variant={result.violations > 0 ? 'warning' : 'success'}
          role="status"
          title={
            result.violations > 0
              ? `${formatNumber(result.violations)} blobs have copies outside ${result.allowed.join(', ')}.`
              : 'No copies outside the allowed jurisdictions.'
          }
        >
          {result.hint || undefined}
        </Alert>
      )}
      <Hint>
        Each node and backend declares its jurisdiction. New copies follow the rule; copies that already exist elsewhere
        are not moved by saving it — bring them back with a <Link to="/migrations" className="font-medium text-primary hover:underline">recall migration</Link>.
      </Hint>
      {confirmDelete && (
        <ConfirmDialog
          title="Remove the residency rule?"
          confirmLabel="Remove rule"
          danger
          busy={remove.isPending}
          onCancel={() => setConfirmDelete(false)}
          onConfirm={() => remove.mutate()}
        >
          New copies of <Code>{bucket}</Code> may then be placed in any jurisdiction.
        </ConfirmDialog>
      )}
    </SectionPanel>
  );
}

function actionLabel(a: LifecycleAction): string {
  switch (a.action) {
    case 'expire-current':
      return 'Expire current version';
    case 'delete-noncurrent':
      return 'Delete noncurrent version';
    case 'remove-delete-marker':
      return 'Remove delete marker';
    case 'abort-upload':
      return 'Abort multipart upload';
  }
}

function LifecycleCard({ bucket }: { bucket: string }) {
  const toast = useToast();
  const queryClient = useQueryClient();
  const [report, setReport] = useState<LifecycleReport | null>(null);
  const [confirmApply, setConfirmApply] = useState(false);
  const run = useMutation({
    mutationFn: (dryRun: boolean) => api.runLifecycle(bucket, dryRun),
    onSuccess: (r) => {
      setReport(r);
      if (!r.dryRun) {
        toast.success('Lifecycle rules applied');
        void queryClient.invalidateQueries({ queryKey: keys.usage });
        void queryClient.invalidateQueries({ queryKey: keys.objectsOf(bucket) });
      }
    },
    onError: (e) => toast.error(e, 'Lifecycle run failed'),
    onSettled: () => setConfirmApply(false),
  });
  return (
    <SectionPanel
      icon={<CalendarClock aria-hidden />}
      title="Lifecycle"
      subtitle="Rules that expire old objects and versions. They run on their own; here you can preview or run them now."
      actions={
        <>
          <Button variant="outline" size="sm" onClick={() => run.mutate(true)} loading={run.isPending && run.variables === true}>
            <Eye aria-hidden />
            Preview (dry run)
          </Button>
          <Button variant="destructive" size="sm" onClick={() => setConfirmApply(true)} disabled={run.isPending}>
            <Play aria-hidden />
            Apply now
          </Button>
        </>
      }
    >
      {run.isPending && !report && <LoadingState shape="rows" label="Running…" />}
      {run.isError && !report && <ErrorState error={run.error} />}
      {!report && !run.isPending && !run.isError && (
        <p className="text-sm text-muted-foreground">
          Start with a preview: it lists what the rules would delete, without deleting anything. Rules themselves are set
          with an S3 client (PutBucketLifecycleConfiguration).
        </p>
      )}
      {report && (
        <>
          <div className="flex flex-wrap items-center gap-x-3 gap-y-1.5 text-sm">
            <Badge variant={report.dryRun ? 'info' : 'success'}>{report.dryRun ? 'dry run' : 'applied'}</Badge>
            <span className="tabular-nums">{formatNumber(report.expired)} expired</span>
            <span className="tabular-nums">{formatNumber(report.noncurrentDeleted)} noncurrent deleted</span>
            <span className="tabular-nums">{formatNumber(report.deleteMarkersRemoved)} delete markers removed</span>
            <span className="tabular-nums">{formatNumber(report.uploadsAborted)} uploads aborted</span>
            <span className="tabular-nums text-muted-foreground">{formatNumber(report.skipped)} skipped</span>
          </div>
          {report.truncated && (
            <Alert variant="warning" title="Stopped at the action limit">
              Run it again to continue.
            </Alert>
          )}
          {report.actions && report.actions.length > 0 ? (
            <div className="-mx-4 border-t border-border">
              <TableContainer label="Planned lifecycle actions">
                <Table>
                  <TableHeader>
                    <TableRow>
                      <TableHead>Action</TableHead>
                      <TableHead>Key</TableHead>
                      <TableHead className="hidden md:table-cell">Version / upload</TableHead>
                      <TableHead className="hidden sm:table-cell">Rule</TableHead>
                    </TableRow>
                  </TableHeader>
                  <TableBody>
                    {report.actions.map((a, i) => (
                      <TableRow key={i}>
                        <TableCell className="whitespace-nowrap">{actionLabel(a)}</TableCell>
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
              <Alert variant="success" title="Nothing to do">
                No object or version matches the rules right now.
              </Alert>
            )
          )}
        </>
      )}
      {confirmApply && (
        <ConfirmDialog
          title="Apply lifecycle rules now?"
          confirmLabel="Apply"
          danger
          busy={run.isPending}
          onCancel={() => setConfirmApply(false)}
          onConfirm={() => run.mutate(false)}
        >
          <p>
            Objects and versions matched by the rules of <Code>{bucket}</Code> are deleted now. This cannot be undone.
          </p>
          <p className="flex items-center gap-1.5">
            <ShieldAlert className="size-4 shrink-0 text-warning" aria-hidden />
            Preview with a dry run first if unsure.
          </p>
        </ConfirmDialog>
      )}
    </SectionPanel>
  );
}
