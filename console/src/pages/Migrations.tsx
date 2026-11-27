import { useId, useState, type FormEvent } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { ArrowLeftRight, Copy, LoaderCircle, MoveRight, Pause, Play, Plus, Undo2, Undo, X } from 'lucide-react';
import { api, keys } from '../api/endpoints';
import { errorMessage, isNotConfigured } from '../api/client';
import type { Migration, MigrationAction, MigrationMode, MigrationState } from '../api/types';
import { Page, PageHeader } from '../components/ui/page-header';
import { SectionPanel } from '../components/ui/section-panel';
import { Badge, type BadgeVariant } from '../components/ui/badge';
import { Button } from '../components/ui/button';
import { Input, NativeSelect, Radio } from '../components/ui/input';
import { ChoiceRow, Field, Fieldset } from '../components/ui/field';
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
import { RelativeTime } from '../components/data';
import { ConfirmDialog, Modal } from '../components/dialog';
import { useToast } from '../components/toast';
import { formatBytes, formatNumber } from '../lib/format';

export const MODES: { value: MigrationMode; label: string; explain: string }[] = [
  {
    value: 'copy',
    label: 'Copy',
    explain: 'Copy the data to the backend. The copies on this cluster’s nodes stay (an extra off-site copy).',
  },
  {
    value: 'move',
    label: 'Move',
    explain: 'Copy the data to the backend, then remove the copies on this cluster’s nodes (tiering out).',
  },
  {
    value: 'recall',
    label: 'Recall',
    explain: 'Bring copies back from the backend to the nodes, then drop the backend copies.',
  },
];

const STATE_TONE: Record<MigrationState, BadgeVariant> = {
  running: 'info',
  paused: 'warning',
  completed: 'success',
  failed: 'destructive',
  'rolling-back': 'warning',
  'rolled-back': 'secondary',
  cancelled: 'secondary',
};

/** Actions the server accepts from each state (admin_scale.rs control_migration). */
export function allowedActions(state: MigrationState): MigrationAction[] {
  const out: MigrationAction[] = [];
  if (state === 'running') out.push('pause');
  if (state === 'paused' || state === 'failed') out.push('resume');
  if (state === 'running' || state === 'paused' || state === 'failed') out.push('cancel');
  if (['running', 'paused', 'completed', 'failed', 'cancelled'].includes(state)) out.push('rollback');
  return out;
}

export function isActive(state: MigrationState): boolean {
  return state === 'running' || state === 'rolling-back';
}

const ACTION_INFO: Record<MigrationAction, { label: string; confirm?: string; danger?: boolean }> = {
  pause: { label: 'Pause' },
  resume: { label: 'Resume' },
  cancel: {
    label: 'Cancel',
    confirm: 'The migration stops where it is. Copies already made stay where they are.',
    danger: true,
  },
  rollback: {
    label: 'Roll back',
    confirm:
      'The selection is walked again and the placement undone: after a copy or move every blob gets a node copy back and its backend copy is dropped; after a recall the blobs go back to the backend.',
    danger: true,
  },
};

const MODE_ICON: Record<MigrationMode, typeof Copy> = { copy: Copy, move: MoveRight, recall: Undo };
const ACTION_ICON: Record<MigrationAction, typeof Copy> = { pause: Pause, resume: Play, cancel: X, rollback: Undo2 };

export function MigrationsPage() {
  const migrations = useQuery({
    queryKey: keys.migrations,
    queryFn: api.migrations,
    // Poll while anything is moving.
    refetchInterval: (q) => (q.state.data?.migrations.some((m) => isActive(m.state)) ? 3000 : false),
  });
  const backends = useQuery({ queryKey: keys.backends, queryFn: api.backends });
  const cluster = useQuery({ queryKey: keys.cluster, queryFn: api.cluster });
  const placementOff = cluster.isError && isNotConfigured(cluster.error);
  const [starting, setStarting] = useState(false);
  const names = new Map((backends.data?.backends ?? []).map((b) => [b.id, b.name]));

  return (
    <Page>
      <PageHeader
        title="Migrations"
        subtitle="Copy, move or bring back a bucket's data between this cluster and a backend."
        actions={
          <Button size="md" onClick={() => setStarting(true)} disabled={placementOff}>
            <Plus aria-hidden />
            Start migration
          </Button>
        }
      />
      {placementOff && (
        <Alert variant="info" role="status" title="Placement is not configured on this node.">
          Migrations cannot be started until placement is enabled in the node configuration.
        </Alert>
      )}
      <div className="grid grid-cols-1 gap-3 md:grid-cols-3">
        {MODES.map((m) => {
          const Icon = MODE_ICON[m.value];
          return (
            <div key={m.value} className="flex items-start gap-3 rounded-xl bg-card px-4 py-3 ring-1 ring-foreground/10">
              <span className="flex size-8 shrink-0 items-center justify-center rounded-lg bg-primary/10 text-primary">
                <Icon className="size-4" aria-hidden />
              </span>
              <div className="min-w-0">
                <p className="text-sm font-semibold">{m.label}</p>
                <p className="text-xs leading-relaxed text-muted-foreground">{m.explain}</p>
              </div>
            </div>
          );
        })}
      </div>
      <SectionPanel
        icon={<ArrowLeftRight aria-hidden />}
        title="All migrations"
        subtitle="Running migrations refresh every 3 seconds. A migration can be paused, resumed, cancelled or rolled back."
        flush
      >
        <QueryView query={migrations} feature="Placement (migrations)" skeleton="table">
          {({ migrations: list }) =>
            list.length === 0 ? (
              <EmptyState
                className="m-4"
                icon={<ArrowLeftRight />}
                title="No migrations yet"
                description={
                  <>
                    Start one to copy or move a bucket (or a folder of it) to a{' '}
                    <Link to="/backends" className="font-medium text-primary hover:underline">
                      backend
                    </Link>
                    .
                  </>
                }
                action={
                  !placementOff && (
                    <Button variant="outline" size="md" onClick={() => setStarting(true)}>
                      <Plus aria-hidden />
                      Start the first migration
                    </Button>
                  )
                }
              />
            ) : (
              <TableContainer label="Migrations">
                <Table>
                  <TableHeader>
                    <TableRow>
                      <TableHead>Migration</TableHead>
                      <TableHead className="hidden sm:table-cell">Mode</TableHead>
                      <TableHead className="hidden md:table-cell">Backend</TableHead>
                      <TableHead>State</TableHead>
                      <TableHead className="hidden lg:table-cell">Progress</TableHead>
                      <TableHead className="hidden xl:table-cell">Updated</TableHead>
                      <TableHead>
                        <span className="sr-only">Actions</span>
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
  );
}

function MigrationRow({ m, backendName }: { m: Migration; backendName: string | undefined }) {
  const toast = useToast();
  const queryClient = useQueryClient();
  const [confirm, setConfirm] = useState<MigrationAction | null>(null);
  const control = useMutation({
    mutationFn: (action: MigrationAction) => api.controlMigration(m.id, action),
    onSuccess: (_r, action) => {
      toast.success(`Migration ${m.id}: ${ACTION_INFO[action].label.toLowerCase()} requested`);
      void queryClient.invalidateQueries({ queryKey: keys.migrations });
    },
    onError: (e) => toast.error(e, `Could not change migration ${m.id}`),
    onSettled: () => setConfirm(null),
  });
  const run = (action: MigrationAction) => (ACTION_INFO[action].confirm ? setConfirm(action) : control.mutate(action));
  const Icon = MODE_ICON[m.mode] ?? Copy;

  return (
    <TableRow>
      <TableCell>
        <span className="font-medium">{m.bucket}</span>
        {m.prefix && <span className="text-muted-foreground">/{m.prefix}</span>}
        <div className="text-xs text-muted-foreground">
          <span className="font-mono">{m.id}</span>
          <span className="lg:hidden">
            {' '}
            · {formatNumber(m.objects)} objects · {formatBytes(m.bytes)}
          </span>
        </div>
      </TableCell>
      <TableCell className="hidden sm:table-cell">
        <span className="inline-flex items-center gap-1.5 capitalize">
          <Icon className="size-3.5 text-muted-foreground" aria-hidden />
          {m.mode}
        </span>
      </TableCell>
      <TableCell className="hidden md:table-cell">{backendName ?? <span className="font-mono text-xs">{m.backendId}</span>}</TableCell>
      <TableCell>
        <span className="inline-flex items-center gap-1.5">
          <Badge variant={STATE_TONE[m.state]}>{m.state}</Badge>
          {isActive(m.state) && <LoaderCircle className="size-3.5 animate-spin text-info" aria-label="in progress" />}
        </span>
        {m.error && <div className="mt-1 max-w-72 text-xs break-words text-destructive">{m.error}</div>}
      </TableCell>
      <TableCell className="hidden text-xs lg:table-cell">
        <span className="tabular-nums">
          {formatNumber(m.objects)} objects · {formatNumber(m.blobs)} blobs · {formatBytes(m.bytes)}
        </span>
        {m.skipped > 0 && <span className="text-warning"> · {formatNumber(m.skipped)} skipped</span>}
      </TableCell>
      <TableCell className="hidden text-muted-foreground xl:table-cell">
        <RelativeTime iso={m.updatedAt} />
      </TableCell>
      <TableCell>
        <TableActions className="flex-wrap">
          {allowedActions(m.state).map((a) => {
            const ActionIcon = ACTION_ICON[a];
            return (
              <Button
                key={a}
                variant={ACTION_INFO[a].danger ? 'destructive' : 'outline'}
                size="sm"
                onClick={() => run(a)}
                disabled={control.isPending}
              >
                <ActionIcon aria-hidden />
                <ActionLabel>{ACTION_INFO[a].label}</ActionLabel>
              </Button>
            );
          })}
        </TableActions>
        {confirm && (
          <ConfirmDialog
            title={`${ACTION_INFO[confirm].label} migration?`}
            confirmLabel={ACTION_INFO[confirm].label}
            danger={ACTION_INFO[confirm].danger}
            busy={control.isPending}
            onCancel={() => setConfirm(null)}
            onConfirm={() => control.mutate(confirm)}
          >
            {ACTION_INFO[confirm].confirm}
          </ConfirmDialog>
        )}
      </TableCell>
    </TableRow>
  );
}

function StartDialog({ onClose }: { onClose: () => void }) {
  const toast = useToast();
  const queryClient = useQueryClient();
  const buckets = useQuery({ queryKey: keys.buckets, queryFn: api.buckets });
  const backends = useQuery({ queryKey: keys.backends, queryFn: api.backends });
  const [bucket, setBucket] = useState('');
  const [prefix, setPrefix] = useState('');
  const [backend, setBackend] = useState('');
  const [mode, setMode] = useState<MigrationMode>('copy');
  const [error, setError] = useState<string | null>(null);
  const id = useId();
  const formId = useId();
  const enabledBackends = (backends.data?.backends ?? []).filter((b) => b.enabled);

  const start = useMutation({
    mutationFn: () => api.startMigration({ bucket, prefix, backend, mode }),
    onSuccess: (m) => {
      toast.success(`Migration ${m.id} started`);
      void queryClient.invalidateQueries({ queryKey: keys.migrations });
      onClose();
    },
    onError: (e) => setError(errorMessage(e)),
  });

  function submit(event: FormEvent) {
    event.preventDefault();
    if (!bucket || !backend) {
      setError('Choose a bucket and a backend.');
      return;
    }
    setError(null);
    start.mutate();
  }

  return (
    <Modal
      title="Start migration"
      description="It runs in the background; you can pause, cancel or roll it back later."
      onClose={onClose}
      footer={
        <>
          <Button variant="outline" onClick={onClose} disabled={start.isPending}>
            Cancel
          </Button>
          <Button type="submit" form={formId} loading={start.isPending}>
            Start
          </Button>
        </>
      }
    >
      <form id={formId} onSubmit={submit} noValidate className="flex flex-col gap-4">
        <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
          <Field id={`${id}-bucket`} label="Bucket">
            <NativeSelect id={`${id}-bucket`} value={bucket} onChange={(e) => setBucket(e.target.value)}>
              <option value="">Choose…</option>
              {buckets.data?.buckets.map((b) => (
                <option key={b.name} value={b.name}>
                  {b.name}
                </option>
              ))}
            </NativeSelect>
          </Field>
          <Field id={`${id}-prefix`} label="Prefix" hint="Optional: only keys starting with it.">
            <Input id={`${id}-prefix`} value={prefix} onChange={(e) => setPrefix(e.target.value)} placeholder="e.g. archive/2024/" />
          </Field>
        </div>
        <Field
          id={`${id}-backend`}
          label="Backend"
          hint={backends.data && enabledBackends.length === 0 ? 'No enabled backend: add one on the Backends page first.' : undefined}
        >
          <NativeSelect id={`${id}-backend`} value={backend} onChange={(e) => setBackend(e.target.value)}>
            <option value="">Choose…</option>
            {enabledBackends.map((b) => (
              <option key={b.id} value={b.id}>
                {b.name} ({b.kind}, {b.jurisdiction})
              </option>
            ))}
          </NativeSelect>
        </Field>
        <Fieldset legend="Mode">
          {MODES.map((m) => (
            <ChoiceRow key={m.value} checked={mode === m.value}>
              <Radio name="mode" value={m.value} checked={mode === m.value} onChange={() => setMode(m.value)} />
              <span>
                <span className="font-medium">{m.label}</span>
                <span className="block text-xs text-muted-foreground">{m.explain}</span>
              </span>
            </ChoiceRow>
          ))}
        </Fieldset>
        {error && (
          <Alert variant="destructive" role="alert">
            {error}
          </Alert>
        )}
      </form>
    </Modal>
  );
}
