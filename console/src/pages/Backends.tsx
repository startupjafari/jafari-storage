import { useId, useState, type FormEvent } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { api, keys } from '../api/endpoints';
import { ApiError, errorMessage, isNotConfigured } from '../api/client';
import type { Backend, BackendKind, NewBackend } from '../api/types';
import { Badge, Card, Empty, PageHeader, QueryView, RelativeTime, TableWrap } from '../components/ui';
import { ConfirmDialog, Modal } from '../components/dialog';
import { useToast } from '../components/toast';
import { formatBytes, formatNumber } from '../lib/format';

const KINDS: { value: BackendKind; label: string }[] = [
  { value: 's3', label: 'Amazon S3' },
  { value: 'r2', label: 'Cloudflare R2' },
  { value: 'minio', label: 'MinIO' },
  { value: 'jafari', label: 'Jafari Storage' },
];

const LABEL = /^[a-z0-9-]{1,32}$/;

export function BackendsPage() {
  const backends = useQuery({ queryKey: keys.backends, queryFn: api.backends });
  // Creating and checking need placement; the cluster endpoint tells.
  const cluster = useQuery({ queryKey: keys.cluster, queryFn: api.cluster });
  const placementOff = cluster.isError && isNotConfigured(cluster.error);
  const [creating, setCreating] = useState(false);

  return (
    <>
      <PageHeader
        title="Backends"
        description="External S3-compatible buckets that can hold copies (tiering, migrations)."
        actions={
          <button type="button" className="button button-primary" onClick={() => setCreating(true)} disabled={placementOff}>
            Add backend
          </button>
        }
      />
      {placementOff && (
        <div className="callout callout-info" role="status">
          <strong>Placement is not configured on this node.</strong> Backends can be listed but not added or checked
          until placement is enabled.
        </div>
      )}
      <Card>
        <QueryView query={backends} feature="Placement (backends)">
          {({ backends: list }) =>
            list.length === 0 ? (
              <Empty>No backends yet.</Empty>
            ) : (
              <TableWrap label="Backends">
                <table>
                  <thead>
                    <tr>
                      <th scope="col">Name</th>
                      <th scope="col">Kind</th>
                      <th scope="col">Target</th>
                      <th scope="col">Jurisdiction</th>
                      <th scope="col">Status</th>
                      <th scope="col">Created</th>
                      <th scope="col">
                        <span className="sr-only">Actions</span>
                      </th>
                    </tr>
                  </thead>
                  <tbody>
                    {list.map((b) => (
                      <BackendRow key={b.id} b={b} placementOff={placementOff} />
                    ))}
                  </tbody>
                </table>
              </TableWrap>
            )
          }
        </QueryView>
      </Card>
      {creating && <CreateBackendDialog onClose={() => setCreating(false)} />}
    </>
  );
}

function BackendRow({ b, placementOff }: { b: Backend; placementOff: boolean }) {
  const toast = useToast();
  const queryClient = useQueryClient();
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [deleteError, setDeleteError] = useState<string | null>(null);
  const [usageOpen, setUsageOpen] = useState(false);
  const invalidate = () => void queryClient.invalidateQueries({ queryKey: keys.backends });

  const check = useMutation({
    mutationFn: () => api.checkBackend(b.id),
    onSuccess: (r) =>
      r.reachable
        ? toast.success(`${b.name} is reachable`)
        : toast.error(r.error ?? 'unreachable', `${b.name} is not reachable`),
    onError: (e) => toast.error(e, `Could not check ${b.name}`),
  });
  const toggle = useMutation({
    mutationFn: () => api.setBackendEnabled(b.id, !b.enabled),
    onSuccess: (r) => {
      toast.success(`${b.name} ${r.enabled ? 'enabled' : 'disabled'}`);
      invalidate();
    },
    onError: (e) => toast.error(e, `Could not change ${b.name}`),
  });
  const remove = useMutation({
    mutationFn: () => api.deleteBackend(b.id),
    onSuccess: () => {
      toast.success(`${b.name} deleted`);
      setConfirmDelete(false);
      invalidate();
    },
    onError: (e) => {
      // 409 BackendInUse: keep the dialog open and explain why.
      setDeleteError(errorMessage(e));
      toast.error(e, `Could not delete ${b.name}`);
    },
  });

  return (
    <tr>
      <td>
        <span className="strong">{b.name}</span>
        <div className="muted small">
          <code>{b.id}</code>
        </div>
      </td>
      <td>{b.kind}</td>
      <td className="break">
        {b.endpoint}
        <div className="muted small">
          {b.bucket}
          {b.prefix ? `/${b.prefix}` : ''} · {b.region}
          {b.pathStyle ? ' · path-style' : ''}
        </div>
      </td>
      <td>{b.jurisdiction}</td>
      <td>
        <Badge tone={b.enabled ? 'good' : 'neutral'}>{b.enabled ? 'enabled' : 'disabled'}</Badge>
      </td>
      <td>
        <RelativeTime iso={b.createdAt} />
      </td>
      <td className="actions">
        <button
          type="button"
          className="button button-small"
          onClick={() => check.mutate()}
          disabled={check.isPending || placementOff}
        >
          {check.isPending ? 'Checking…' : 'Check'}
        </button>
        <button type="button" className="button button-small" onClick={() => setUsageOpen(true)}>
          Usage
        </button>
        <button type="button" className="button button-small" onClick={() => toggle.mutate()} disabled={toggle.isPending}>
          {b.enabled ? 'Disable' : 'Enable'}
        </button>
        <button
          type="button"
          className="button button-small button-danger-outline"
          onClick={() => {
            setDeleteError(null);
            setConfirmDelete(true);
          }}
          disabled={remove.isPending}
        >
          Delete
        </button>
        {usageOpen && <BackendUsage id={b.id} name={b.name} onClose={() => setUsageOpen(false)} />}
        {confirmDelete && (
          <ConfirmDialog
            title={`Delete backend ${b.name}?`}
            confirmLabel="Delete backend"
            danger
            busy={remove.isPending}
            onCancel={() => setConfirmDelete(false)}
            onConfirm={() => remove.mutate()}
          >
            <p>
              The backend is forgotten by this cluster. Data in the remote bucket is not touched. A backend that still
              holds copies or has an unfinished migration cannot be deleted.
            </p>
            {deleteError && (
              <div className="callout callout-bad" role="alert">
                {deleteError}
              </div>
            )}
          </ConfirmDialog>
        )}
      </td>
    </tr>
  );
}

function BackendUsage({ id, name, onClose }: { id: string; name: string; onClose: () => void }) {
  const detail = useQuery({ queryKey: [...keys.backends, id], queryFn: () => api.backend(id) });
  return (
    <Modal title={`Usage of ${name}`} onClose={onClose}>
      <QueryView query={detail}>
        {(b) =>
          b.usage ? (
            <p>
              {formatNumber(b.usage.blobs)} blobs · {formatBytes(b.usage.bytes)}
              {b.usage.damaged > 0 && <span className="text-bad"> · {formatNumber(b.usage.damaged)} damaged</span>}
            </p>
          ) : (
            <p className="muted">No copies on this backend.</p>
          )
        }
      </QueryView>
    </Modal>
  );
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
};

/** Client-side checks mirroring the server's; returns the first problem. */
export function validateBackend(b: NewBackend): string | null {
  if (!LABEL.test(b.name)) return 'Name: 1-32 of a-z, 0-9 and -.';
  if (!b.endpoint.trim()) return 'Endpoint is required (e.g. https://s3.eu-central-1.amazonaws.com).';
  if (!/^https?:\/\//.test(b.endpoint.trim())) return 'Endpoint must start with http:// or https://.';
  if (!b.bucket.trim()) return 'Bucket is required.';
  if (!LABEL.test(b.jurisdiction)) return 'Jurisdiction: 1-32 of a-z, 0-9 and - (e.g. eu, kz).';
  if (!b.accessKey.trim() || !b.secretKey) return 'Access key and secret key are required.';
  return null;
}

function CreateBackendDialog({ onClose }: { onClose: () => void }) {
  const toast = useToast();
  const queryClient = useQueryClient();
  const [form, setForm] = useState<NewBackend>(EMPTY);
  const [error, setError] = useState<string | null>(null);
  const id = useId();
  const set = <K extends keyof NewBackend>(key: K, value: NewBackend[K]) => setForm((f) => ({ ...f, [key]: value }));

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
      toast.success(`Backend ${b.name} added`);
      void queryClient.invalidateQueries({ queryKey: keys.backends });
      onClose();
    },
    onError: (e) =>
      setError(
        e instanceof ApiError && e.code === 'BackendUnreachable'
          ? `The backend could not be reached: ${e.message}. Fix the settings, or tick “Skip connectivity check”.`
          : errorMessage(e),
      ),
  });

  function submit(event: FormEvent) {
    event.preventDefault();
    const problem = validateBackend(form);
    setError(problem);
    if (!problem) create.mutate();
  }

  const field = (key: 'name' | 'endpoint' | 'region' | 'bucket' | 'prefix' | 'accessKey' | 'jurisdiction', label: string, extra?: { placeholder?: string; hint?: string }) => (
    <div className="field">
      <label htmlFor={`${id}-${key}`}>{label}</label>
      <input
        id={`${id}-${key}`}
        value={form[key]}
        onChange={(e) => set(key, e.target.value)}
        placeholder={extra?.placeholder}
        autoComplete="off"
      />
      {extra?.hint && <span className="hint">{extra.hint}</span>}
    </div>
  );

  return (
    <Modal title="Add backend" onClose={onClose} wide>
      <form onSubmit={submit} noValidate>
        <div className="form-grid">
          {field('name', 'Name', { placeholder: 'e.g. r2-eu', hint: 'a-z, 0-9 and -' })}
          <div className="field">
            <label htmlFor={`${id}-kind`}>Kind</label>
            <select id={`${id}-kind`} value={form.kind} onChange={(e) => set('kind', e.target.value as BackendKind)}>
              {KINDS.map((k) => (
                <option key={k.value} value={k.value}>
                  {k.label} ({k.value})
                </option>
              ))}
            </select>
          </div>
          {field('endpoint', 'Endpoint', { placeholder: 'https://…' })}
          {field('region', 'Region', { placeholder: 'us-east-1' })}
          {field('bucket', 'Bucket')}
          {field('prefix', 'Prefix', { hint: 'Optional key prefix inside the bucket' })}
          {field('accessKey', 'Access key')}
          <div className="field">
            <label htmlFor={`${id}-secret`}>Secret key</label>
            <input
              id={`${id}-secret`}
              type="password"
              value={form.secretKey}
              onChange={(e) => set('secretKey', e.target.value)}
              autoComplete="new-password"
            />
            <span className="hint">Stored sealed with the node&apos;s master key; never shown again.</span>
          </div>
          {field('jurisdiction', 'Jurisdiction', { placeholder: 'e.g. eu', hint: 'Where the backend keeps data (residency)' })}
        </div>
        <label className="check">
          <input type="checkbox" checked={form.pathStyle} onChange={(e) => set('pathStyle', e.target.checked)} />
          Path-style addressing
        </label>
        <label className="check">
          <input type="checkbox" checked={form.skipCheck} onChange={(e) => set('skipCheck', e.target.checked)} />
          Skip connectivity check (the backend is not reachable yet)
        </label>
        {error && (
          <p className="form-error" role="alert">
            {error}
          </p>
        )}
        <div className="button-row">
          <button type="submit" className="button button-primary" disabled={create.isPending}>
            {create.isPending ? (form.skipCheck ? 'Adding…' : 'Checking and adding…') : 'Add backend'}
          </button>
          <button type="button" className="button" onClick={onClose} disabled={create.isPending}>
            Cancel
          </button>
        </div>
      </form>
    </Modal>
  );
}
