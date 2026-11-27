import { useId, useState, type FormEvent } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { BarChart3, Cloud, Plug, Plus, Power, PowerOff, Trash2 } from 'lucide-react';
import { api, keys } from '../api/endpoints';
import { ApiError, errorMessage, isNotConfigured } from '../api/client';
import type { Backend, BackendKind, NewBackend } from '../api/types';
import { Page, PageHeader } from '../components/ui/page-header';
import { SectionPanel } from '../components/ui/section-panel';
import { Badge } from '../components/ui/badge';
import { Button } from '../components/ui/button';
import { Checkbox, Input, NativeSelect } from '../components/ui/input';
import { ChoiceRow, Field } from '../components/ui/field';
import { Alert } from '../components/ui/alert';
import { EmptyState } from '../components/ui/empty-state';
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
} from '../components/ui/table';
import { QueryView } from '../components/states';
import { Facts, Hint, RelativeTime } from '../components/data';
import { ConfirmDialog, Modal } from '../components/dialog';
import { useToast } from '../components/toast';
import { formatBytes, formatNumber } from '../lib/format';

const KINDS: { value: BackendKind; label: string }[] = [
  { value: 's3', label: 'Amazon S3' },
  { value: 'r2', label: 'Cloudflare R2' },
  { value: 'minio', label: 'MinIO' },
  { value: 'jafari', label: 'Jafari Storage' },
];

const KIND_LABEL: Record<string, string> = Object.fromEntries(KINDS.map((k) => [k.value, k.label]));

const LABEL = /^[a-z0-9-]{1,32}$/;

export function BackendsPage() {
  const backends = useQuery({ queryKey: keys.backends, queryFn: api.backends });
  // Creating and checking need placement; the cluster endpoint tells.
  const cluster = useQuery({ queryKey: keys.cluster, queryFn: api.cluster });
  const placementOff = cluster.isError && isNotConfigured(cluster.error);
  const [creating, setCreating] = useState(false);

  return (
    <Page>
      <PageHeader
        title="Backends"
        subtitle="External S3-compatible buckets (AWS S3, R2, MinIO, another Jafari node) that can hold copies of your data."
        actions={
          <Button size="md" onClick={() => setCreating(true)} disabled={placementOff}>
            <Plus aria-hidden />
            Add backend
          </Button>
        }
      />
      {placementOff && (
        <Alert variant="info" role="status" title="Placement is not configured on this node.">
          Backends can be listed but not added or checked until placement is enabled in the node configuration.
        </Alert>
      )}
      <Hint title="What are backends for?">
        A backend is a bucket at another provider. Use it as an off-site copy, to move cold data out of the cluster
        (tiering), or to keep data in a given jurisdiction. Data gets there through{' '}
        <strong className="font-medium text-foreground">migrations</strong>.
      </Hint>
      <SectionPanel
        icon={<Cloud aria-hidden />}
        title="Backends"
        subtitle="Check tests that the node can reach a backend with its credentials. A backend that still holds copies cannot be deleted."
        flush
      >
        <QueryView query={backends} feature="Placement (backends)" skeleton="table">
          {({ backends: list }) =>
            list.length === 0 ? (
              <EmptyState
                className="m-4"
                icon={<Cloud />}
                title="No backends yet"
                description="Add an S3-compatible bucket to copy or move data to it with a migration."
                action={
                  !placementOff && (
                    <Button variant="outline" size="md" onClick={() => setCreating(true)}>
                      <Plus aria-hidden />
                      Add the first backend
                    </Button>
                  )
                }
              />
            ) : (
              <TableContainer label="Backends">
                <Table>
                  <TableHeader>
                    <TableRow>
                      <TableHead>Name</TableHead>
                      <TableHead className="hidden lg:table-cell">Target</TableHead>
                      <TableHead className="hidden sm:table-cell">Jurisdiction</TableHead>
                      <TableHead className="hidden md:table-cell">Status</TableHead>
                      <TableHead className="hidden xl:table-cell">Created</TableHead>
                      <TableHead>
                        <span className="sr-only">Actions</span>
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
              <Badge variant={b.enabled ? 'success' : 'secondary'}>{b.enabled ? 'enabled' : 'disabled'}</Badge>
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
          {b.pathStyle ? ' · path-style' : ''}
        </div>
      </TableCell>
      <TableCell className="hidden sm:table-cell">
        <Badge variant="outline">{b.jurisdiction}</Badge>
      </TableCell>
      <TableCell className="hidden md:table-cell">
        <Badge variant={b.enabled ? 'success' : 'secondary'}>{b.enabled ? 'enabled' : 'disabled'}</Badge>
      </TableCell>
      <TableCell className="hidden text-muted-foreground xl:table-cell">
        <RelativeTime iso={b.createdAt} />
      </TableCell>
      <TableCell>
        <TableActions className="flex-wrap">
          <Button variant="ghost" size="sm" onClick={() => check.mutate()} loading={check.isPending} disabled={placementOff}>
            <Plug aria-hidden />
            <ActionLabel>Check</ActionLabel>
          </Button>
          <Button variant="ghost" size="sm" onClick={() => setUsageOpen(true)}>
            <BarChart3 aria-hidden />
            <ActionLabel>Usage</ActionLabel>
          </Button>
          <Button variant="ghost" size="sm" onClick={() => toggle.mutate()} loading={toggle.isPending}>
            {b.enabled ? <PowerOff aria-hidden /> : <Power aria-hidden />}
            <ActionLabel>{b.enabled ? 'Disable' : 'Enable'}</ActionLabel>
          </Button>
          <Button
            variant="destructive"
            size="sm"
            onClick={() => {
              setDeleteError(null);
              setConfirmDelete(true);
            }}
            disabled={remove.isPending}
          >
            <Trash2 aria-hidden />
            <ActionLabel>Delete</ActionLabel>
          </Button>
        </TableActions>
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
              <Alert variant="destructive" role="alert" title="The server refused">
                {deleteError}
              </Alert>
            )}
          </ConfirmDialog>
        )}
      </TableCell>
    </TableRow>
  );
}

function BackendUsage({ id, name, onClose }: { id: string; name: string; onClose: () => void }) {
  const detail = useQuery({ queryKey: [...keys.backends, id], queryFn: () => api.backend(id) });
  return (
    <Modal title={`Usage of ${name}`} description="Copies of blobs this backend holds for the cluster." onClose={onClose}>
      <QueryView query={detail} skeleton="facts">
        {(b) =>
          b.usage ? (
            <Facts
              items={[
                ['Blobs', formatNumber(b.usage.blobs)],
                ['Bytes', formatBytes(b.usage.bytes)],
                [
                  'Damaged',
                  <span key="d" className={b.usage.damaged ? 'font-medium text-destructive' : undefined}>
                    {formatNumber(b.usage.damaged)}
                  </span>,
                ],
              ]}
            />
          ) : (
            <EmptyState title="No copies on this backend" description="Start a copy or move migration to put data here." />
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
  const formId = useId();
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

  const field = (
    key: 'name' | 'endpoint' | 'region' | 'bucket' | 'prefix' | 'accessKey' | 'jurisdiction',
    label: string,
    extra?: { placeholder?: string; hint?: string },
  ) => (
    <Field id={`${id}-${key}`} label={label} hint={extra?.hint}>
      <Input
        id={`${id}-${key}`}
        value={form[key]}
        onChange={(e) => set(key, e.target.value)}
        placeholder={extra?.placeholder}
        autoComplete="off"
        spellCheck={false}
      />
    </Field>
  );

  return (
    <Modal
      title="Add backend"
      description="The node checks that it can reach the bucket with these credentials before saving."
      onClose={onClose}
      wide
      footer={
        <>
          <Button variant="outline" onClick={onClose} disabled={create.isPending}>
            Cancel
          </Button>
          <Button type="submit" form={formId} loading={create.isPending}>
            Add backend
          </Button>
        </>
      }
    >
      <form id={formId} onSubmit={submit} noValidate className="flex flex-col gap-5">
        <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
          {field('name', 'Name', { placeholder: 'e.g. r2-eu', hint: 'a-z, 0-9 and -' })}
          <Field id={`${id}-kind`} label="Kind">
            <NativeSelect id={`${id}-kind`} value={form.kind} onChange={(e) => set('kind', e.target.value as BackendKind)}>
              {KINDS.map((k) => (
                <option key={k.value} value={k.value}>
                  {k.label} ({k.value})
                </option>
              ))}
            </NativeSelect>
          </Field>
          {field('endpoint', 'Endpoint', { placeholder: 'https://…' })}
          {field('region', 'Region', { placeholder: 'us-east-1' })}
          {field('bucket', 'Bucket')}
          {field('prefix', 'Prefix', { hint: 'Optional key prefix inside the bucket' })}
          {field('accessKey', 'Access key')}
          <Field id={`${id}-secret`} label="Secret key" hint="Stored sealed with the node's master key; never shown again.">
            <Input
              id={`${id}-secret`}
              type="password"
              value={form.secretKey}
              onChange={(e) => set('secretKey', e.target.value)}
              autoComplete="new-password"
            />
          </Field>
          {field('jurisdiction', 'Jurisdiction', { placeholder: 'e.g. eu', hint: 'Where the backend keeps data, for residency rules' })}
        </div>
        <div className="flex flex-col gap-2">
          <ChoiceRow checked={form.pathStyle}>
            <Checkbox checked={form.pathStyle} onChange={(e) => set('pathStyle', e.target.checked)} />
            <span>
              <span className="font-medium">Path-style addressing</span>
              <span className="block text-xs text-muted-foreground">endpoint/bucket/key instead of bucket.endpoint/key (MinIO and most self-hosted servers need it)</span>
            </span>
          </ChoiceRow>
          <ChoiceRow checked={form.skipCheck}>
            <Checkbox checked={form.skipCheck} onChange={(e) => set('skipCheck', e.target.checked)} />
            <span>
              <span className="font-medium">Skip connectivity check</span>
              <span className="block text-xs text-muted-foreground">Save even if the backend is not reachable yet</span>
            </span>
          </ChoiceRow>
        </div>
        {error && (
          <Alert variant="destructive" role="alert">
            {error}
          </Alert>
        )}
      </form>
    </Modal>
  );
}
