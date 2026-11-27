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
import { translate, useI18n } from '../i18n';

const KINDS: { value: BackendKind; label: string }[] = [
  { value: 's3', label: 'Amazon S3' },
  { value: 'r2', label: 'Cloudflare R2' },
  { value: 'minio', label: 'MinIO' },
  { value: 'jafari', label: 'Jafari Storage' },
];

const KIND_LABEL: Record<string, string> = Object.fromEntries(KINDS.map((k) => [k.value, k.label]));

const LABEL = /^[a-z0-9-]{1,32}$/;

export function BackendsPage() {
  const { t, rich } = useI18n();
  const backends = useQuery({ queryKey: keys.backends, queryFn: api.backends });
  // Creating and checking need placement; the cluster endpoint tells.
  const cluster = useQuery({ queryKey: keys.cluster, queryFn: api.cluster });
  const placementOff = cluster.isError && isNotConfigured(cluster.error);
  const [creating, setCreating] = useState(false);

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
        {rich('backends.what', { b: (chunks) => <strong className="font-medium text-foreground">{chunks}</strong> })}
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
                      <TableHead className="hidden sm:table-cell">{t('backends.jurisdiction')}</TableHead>
                      <TableHead className="hidden md:table-cell">{t('backends.status')}</TableHead>
                      <TableHead className="hidden xl:table-cell">{t('backends.created')}</TableHead>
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
  );
}

function BackendRow({ b, placementOff }: { b: Backend; placementOff: boolean }) {
  const { t } = useI18n();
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
        ? toast.success(t('backends.reachable', { name: b.name }))
        : toast.error(r.error ?? t('backends.unreachable', { name: b.name }), t('backends.unreachable', { name: b.name })),
    onError: (error) => toast.error(error, t('backends.checkFailed', { name: b.name })),
  });
  const toggle = useMutation({
    mutationFn: () => api.setBackendEnabled(b.id, !b.enabled),
    onSuccess: (r) => {
      toast.success(r.enabled ? t('backends.enabled', { name: b.name }) : t('backends.disabled', { name: b.name }));
      invalidate();
    },
    onError: (error) => toast.error(error, t('backends.changeFailed', { name: b.name })),
  });
  const remove = useMutation({
    mutationFn: () => api.deleteBackend(b.id),
    onSuccess: () => {
      toast.success(t('backends.deleted', { name: b.name }));
      setConfirmDelete(false);
      invalidate();
    },
    onError: (error) => {
      // 409 BackendInUse: keep the dialog open and explain why.
      setDeleteError(errorMessage(error));
      toast.error(error, t('backends.deleteFailed', { name: b.name }));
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
          <Button variant="ghost" size="sm" onClick={() => check.mutate()} loading={check.isPending} disabled={placementOff}>
            <Plug aria-hidden />
            <ActionLabel>{t('backends.check')}</ActionLabel>
          </Button>
          <Button variant="ghost" size="sm" onClick={() => setUsageOpen(true)}>
            <BarChart3 aria-hidden />
            <ActionLabel>{t('backends.usage')}</ActionLabel>
          </Button>
          <Button variant="ghost" size="sm" onClick={() => toggle.mutate()} loading={toggle.isPending}>
            {b.enabled ? <PowerOff aria-hidden /> : <Power aria-hidden />}
            <ActionLabel>{b.enabled ? t('common.disable') : t('common.enable')}</ActionLabel>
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
  );
}

function BackendUsage({ id, name, onClose }: { id: string; name: string; onClose: () => void }) {
  const { t } = useI18n();
  const detail = useQuery({ queryKey: [...keys.backends, id], queryFn: () => api.backend(id) });
  return (
    <Modal title={t('backends.usageTitle', { name })} description={t('backends.usageDescription')} onClose={onClose}>
      <QueryView query={detail} skeleton="facts">
        {(b) =>
          b.usage ? (
            <Facts
              items={[
                [t('backends.blobs'), formatNumber(b.usage.blobs)],
                [t('backends.bytes'), formatBytes(b.usage.bytes)],
                [
                  t('backends.damaged'),
                  <span key="d" className={b.usage.damaged ? 'font-medium text-destructive' : undefined}>
                    {formatNumber(b.usage.damaged)}
                  </span>,
                ],
              ]}
            />
          ) : (
            <EmptyState title={t('backends.usageEmptyTitle')} description={t('backends.usageEmptyDescription')} />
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
  if (!LABEL.test(b.name)) return translate('backends.errors.name');
  if (!b.endpoint.trim()) return translate('backends.errors.endpointRequired');
  if (!/^https?:\/\//.test(b.endpoint.trim())) return translate('backends.errors.endpointScheme');
  if (!b.bucket.trim()) return translate('backends.errors.bucket');
  if (!LABEL.test(b.jurisdiction)) return translate('backends.errors.jurisdiction');
  if (!b.accessKey.trim() || !b.secretKey) return translate('backends.errors.credentials');
  return null;
}

function CreateBackendDialog({ onClose }: { onClose: () => void }) {
  const { t } = useI18n();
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
      toast.success(t('backends.added', { name: b.name }));
      void queryClient.invalidateQueries({ queryKey: keys.backends });
      onClose();
    },
    onError: (e) =>
      setError(
        e instanceof ApiError && e.code === 'BackendUnreachable'
          ? t('backends.errors.unreachable', { detail: e.message })
          : `${t('backends.errors.createFailed')}: ${errorMessage(e)}`,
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
        <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
          {field('name', t('backends.name'), { placeholder: t('backends.namePlaceholder'), hint: t('backends.nameHint') })}
          <Field id={`${id}-kind`} label={t('backends.kind')}>
            <NativeSelect id={`${id}-kind`} value={form.kind} onChange={(e) => set('kind', e.target.value as BackendKind)}>
              {KINDS.map((k) => (
                <option key={k.value} value={k.value}>
                  {k.label} ({k.value})
                </option>
              ))}
            </NativeSelect>
          </Field>
          {field('endpoint', t('backends.endpoint'), { placeholder: 'https://…' })}
          {field('region', t('backends.region'), { placeholder: 'us-east-1' })}
          {field('bucket', t('backends.bucket'))}
          {field('prefix', t('backends.prefix'), { hint: t('backends.prefixHint') })}
          {field('accessKey', t('backends.accessKey'))}
          <Field id={`${id}-secret`} label={t('backends.secretKey')} hint={t('backends.secretHint')}>
            <Input
              id={`${id}-secret`}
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
        <div className="flex flex-col gap-2">
          <ChoiceRow checked={form.pathStyle}>
            <Checkbox checked={form.pathStyle} onChange={(e) => set('pathStyle', e.target.checked)} />
            <span>
              <span className="font-medium">{t('backends.pathStyleLabel')}</span>
              <span className="block text-xs break-words text-muted-foreground">{t('backends.pathStyleHint')}</span>
            </span>
          </ChoiceRow>
          <ChoiceRow checked={form.skipCheck}>
            <Checkbox checked={form.skipCheck} onChange={(e) => set('skipCheck', e.target.checked)} />
            <span>
              <span className="font-medium">{t('backends.skipCheck')}</span>
              <span className="block text-xs text-muted-foreground">{t('backends.skipCheckHint')}</span>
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
