import { useId, useState, type FormEvent } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Link, getRouteApi } from '@tanstack/react-router';
import { api, keys } from '../api/endpoints';
import { isNotFound } from '../api/client';
import type { LifecycleAction, LifecycleReport, Quota, ResidencyPutResult } from '../api/types';
import {
  Badge,
  Card,
  Empty,
  ErrorState,
  Loading,
  PageHeader,
  QueryView,
  RelativeTime,
  TableWrap,
} from '../components/ui';
import { ConfirmDialog } from '../components/dialog';
import { QuotaEditor, QuotaUsage } from '../components/QuotaEditor';
import { useToast } from '../components/toast';
import { formatNumber } from '../lib/format';
import { ObjectBrowser } from './ObjectBrowser';

const route = getRouteApi('/buckets/$bucket');

export function BucketPage() {
  const { bucket } = route.useParams();
  const buckets = useQuery({ queryKey: keys.buckets, queryFn: api.buckets });
  const found = buckets.data?.buckets.find((b) => b.name === bucket);

  return (
    <>
      <PageHeader
        title={bucket}
        description={
          <>
            <Link to="/buckets">← All buckets</Link>
            {found && (
              <>
                {' '}
                · tenant <code>{found.tenantId}</code> · versioning {found.versioning} · region {found.region} ·
                created <RelativeTime iso={found.createdAt} />
              </>
            )}
          </>
        }
      />
      {buckets.isSuccess && !found ? (
        <Empty>
          There is no bucket named <code>{bucket}</code>.
        </Empty>
      ) : (
        <>
          <ObjectBrowser bucket={bucket} />
          <div className="grid grid-2">
            <QuotaCard bucket={bucket} />
            <ResidencyCard bucket={bucket} />
          </div>
          <LifecycleCard bucket={bucket} />
        </>
      )}
    </>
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
    <Card title="Quota">
      <QueryView query={usage}>
        {() => (
          <>
            <QuotaUsage entry={entry} />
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
    </Card>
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
    <Card
      title="Residency"
      actions={
        residency.data !== undefined &&
        !editing && (
          <button
            type="button"
            className="button button-small"
            onClick={() => {
              setInput(residency.data?.allowed.join(', ') ?? '');
              setEditing(true);
            }}
          >
            {residency.data ? 'Edit rule' : 'Add rule'}
          </button>
        )
      }
    >
      <p className="muted small">Jurisdictions where copies of this bucket&apos;s data may live (nodes and backends).</p>
      <QueryView query={residency}>
        {(rule) =>
          editing ? (
            <form onSubmit={submit} noValidate>
              <div className="field">
                <label htmlFor={inputId}>Allowed jurisdictions</label>
                <input
                  id={inputId}
                  value={input}
                  onChange={(e) => setInput(e.target.value)}
                  placeholder="e.g. kz, eu"
                  aria-describedby={error ? errorId : undefined}
                  autoFocus
                />
                <span className="hint">Comma- or space-separated labels, e.g. kz, eu.</span>
              </div>
              {error && (
                <p id={errorId} className="form-error" role="alert">
                  {error}
                </p>
              )}
              <div className="button-row">
                <button type="submit" className="button button-primary" disabled={put.isPending}>
                  {put.isPending ? 'Saving…' : 'Save rule'}
                </button>
                <button type="button" className="button" onClick={() => setEditing(false)} disabled={put.isPending}>
                  Cancel
                </button>
              </div>
            </form>
          ) : rule ? (
            <>
              <div className="chips">
                {rule.allowed.map((j) => (
                  <Badge key={j} tone="info">
                    {j}
                  </Badge>
                ))}
              </div>
              <div className="button-row">
                <button
                  type="button"
                  className="button button-small button-danger-outline"
                  onClick={() => setConfirmDelete(true)}
                  disabled={remove.isPending}
                >
                  Remove rule
                </button>
              </div>
            </>
          ) : (
            <p>No residency rule: copies may live anywhere.</p>
          )
        }
      </QueryView>
      {result && (
        <div className={`callout ${result.violations > 0 ? 'callout-warn' : 'callout-good'}`} role="status">
          <strong>
            {result.violations > 0
              ? `${formatNumber(result.violations)} blobs have copies outside ${result.allowed.join(', ')}.`
              : 'No copies outside the allowed jurisdictions.'}
          </strong>
          {result.hint && <p>{result.hint}</p>}
        </div>
      )}
      {confirmDelete && (
        <ConfirmDialog
          title="Remove the residency rule?"
          confirmLabel="Remove rule"
          danger
          busy={remove.isPending}
          onCancel={() => setConfirmDelete(false)}
          onConfirm={() => remove.mutate()}
        >
          New copies of <code>{bucket}</code> may then be placed in any jurisdiction.
        </ConfirmDialog>
      )}
    </Card>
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
    <Card
      title="Lifecycle"
      actions={
        <div className="button-row">
          <button type="button" className="button button-small" onClick={() => run.mutate(true)} disabled={run.isPending}>
            {run.isPending && run.variables ? 'Previewing…' : 'Preview (dry run)'}
          </button>
          <button
            type="button"
            className="button button-small button-danger-outline"
            onClick={() => setConfirmApply(true)}
            disabled={run.isPending}
          >
            Apply now
          </button>
        </div>
      }
    >
      <p className="muted small">
        Evaluates the bucket&apos;s lifecycle rules now. A dry run only lists what would change.
      </p>
      {run.isPending && <Loading label="Running…" />}
      {run.isError && !report && <ErrorState error={run.error} />}
      {report && (
        <>
          <p>
            <Badge tone={report.dryRun ? 'info' : 'good'}>{report.dryRun ? 'dry run' : 'applied'}</Badge>{' '}
            {formatNumber(report.expired)} expired · {formatNumber(report.noncurrentDeleted)} noncurrent deleted ·{' '}
            {formatNumber(report.deleteMarkersRemoved)} delete markers removed · {formatNumber(report.uploadsAborted)}{' '}
            uploads aborted · {formatNumber(report.skipped)} skipped
            {report.truncated && ' · stopped at the action limit (run again to continue)'}
          </p>
          {report.actions && report.actions.length > 0 ? (
            <TableWrap label="Planned lifecycle actions">
              <table>
                <thead>
                  <tr>
                    <th scope="col">Action</th>
                    <th scope="col">Key</th>
                    <th scope="col">Version / upload</th>
                    <th scope="col">Rule</th>
                  </tr>
                </thead>
                <tbody>
                  {report.actions.map((a, i) => (
                    <tr key={i}>
                      <td>{actionLabel(a)}</td>
                      <td className="break">{a.key}</td>
                      <td>
                        <code>{'upload_id' in a ? a.upload_id : a.version_id}</code>
                      </td>
                      <td>{a.rule ?? <span className="muted">—</span>}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </TableWrap>
          ) : (
            report.dryRun && <p className="muted">Nothing to do.</p>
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
          Objects and versions matched by the rules of <code>{bucket}</code> are deleted now. Preview with a dry run
          first if unsure.
        </ConfirmDialog>
      )}
    </Card>
  );
}
