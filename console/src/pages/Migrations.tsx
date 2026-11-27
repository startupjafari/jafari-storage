import { useId, useState, type FormEvent } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { api, keys } from '../api/endpoints';
import { errorMessage, isNotConfigured } from '../api/client';
import type { Migration, MigrationAction, MigrationMode, MigrationState } from '../api/types';
import { Badge, Card, Empty, PageHeader, QueryView, RelativeTime, TableWrap, type Tone } from '../components/ui';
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

const STATE_TONE: Record<MigrationState, Tone> = {
  running: 'info',
  paused: 'warn',
  completed: 'good',
  failed: 'bad',
  'rolling-back': 'warn',
  'rolled-back': 'neutral',
  cancelled: 'neutral',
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
    <>
      <PageHeader
        title="Migrations"
        description="Move bucket data between this cluster and external backends."
        actions={
          <button type="button" className="button button-primary" onClick={() => setStarting(true)} disabled={placementOff}>
            Start migration
          </button>
        }
      />
      {placementOff && (
        <div className="callout callout-info" role="status">
          <strong>Placement is not configured on this node.</strong> Migrations cannot be started.
        </div>
      )}
      <Card>
        <QueryView query={migrations} feature="Placement (migrations)">
          {({ migrations: list }) =>
            list.length === 0 ? (
              <Empty>No migrations yet.</Empty>
            ) : (
              <TableWrap label="Migrations">
                <table>
                  <thead>
                    <tr>
                      <th scope="col">Migration</th>
                      <th scope="col">Mode</th>
                      <th scope="col">Backend</th>
                      <th scope="col">State</th>
                      <th scope="col">Progress</th>
                      <th scope="col">Updated</th>
                      <th scope="col">
                        <span className="sr-only">Actions</span>
                      </th>
                    </tr>
                  </thead>
                  <tbody>
                    {list.map((m) => (
                      <MigrationRow key={m.id} m={m} backendName={names.get(m.backendId)} />
                    ))}
                  </tbody>
                </table>
              </TableWrap>
            )
          }
        </QueryView>
      </Card>
      {starting && <StartDialog onClose={() => setStarting(false)} />}
    </>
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

  return (
    <tr>
      <td>
        <span className="strong">{m.bucket}</span>
        {m.prefix && <span className="muted">/{m.prefix}</span>}
        <div className="muted small">
          <code>{m.id}</code>
        </div>
      </td>
      <td>{m.mode}</td>
      <td>{backendName ?? <code>{m.backendId}</code>}</td>
      <td>
        <Badge tone={STATE_TONE[m.state]}>{m.state}</Badge>
        {isActive(m.state) && <span className="spinner spinner-inline" aria-hidden="true" />}
        {m.error && <div className="small text-bad break">{m.error}</div>}
      </td>
      <td className="small">
        {formatNumber(m.objects)} objects · {formatNumber(m.blobs)} blobs · {formatBytes(m.bytes)}
        {m.skipped > 0 && <span className="text-warn"> · {formatNumber(m.skipped)} skipped</span>}
      </td>
      <td>
        <RelativeTime iso={m.updatedAt} />
      </td>
      <td className="actions">
        {allowedActions(m.state).map((a) => (
          <button
            key={a}
            type="button"
            className={`button button-small${ACTION_INFO[a].danger ? ' button-danger-outline' : ''}`}
            onClick={() => run(a)}
            disabled={control.isPending}
          >
            {ACTION_INFO[a].label}
          </button>
        ))}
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
      </td>
    </tr>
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
    <Modal title="Start migration" onClose={onClose}>
      <form onSubmit={submit} noValidate>
        <div className="field">
          <label htmlFor={`${id}-bucket`}>Bucket</label>
          <select id={`${id}-bucket`} value={bucket} onChange={(e) => setBucket(e.target.value)}>
            <option value="">Choose…</option>
            {buckets.data?.buckets.map((b) => (
              <option key={b.name} value={b.name}>
                {b.name}
              </option>
            ))}
          </select>
        </div>
        <div className="field">
          <label htmlFor={`${id}-prefix`}>Prefix</label>
          <input
            id={`${id}-prefix`}
            value={prefix}
            onChange={(e) => setPrefix(e.target.value)}
            placeholder="optional, e.g. archive/2024/"
          />
        </div>
        <div className="field">
          <label htmlFor={`${id}-backend`}>Backend</label>
          <select id={`${id}-backend`} value={backend} onChange={(e) => setBackend(e.target.value)}>
            <option value="">Choose…</option>
            {enabledBackends.map((b) => (
              <option key={b.id} value={b.id}>
                {b.name} ({b.kind}, {b.jurisdiction})
              </option>
            ))}
          </select>
          {backends.data && enabledBackends.length === 0 && (
            <span className="hint">No enabled backend: add one on the Backends page first.</span>
          )}
        </div>
        <fieldset className="field">
          <legend>Mode</legend>
          {MODES.map((m) => (
            <label key={m.value} className="radio">
              <input type="radio" name="mode" value={m.value} checked={mode === m.value} onChange={() => setMode(m.value)} />
              <span>
                <strong>{m.label}</strong> <span className="muted">— {m.explain}</span>
              </span>
            </label>
          ))}
        </fieldset>
        {error && (
          <p className="form-error" role="alert">
            {error}
          </p>
        )}
        <div className="button-row">
          <button type="submit" className="button button-primary" disabled={start.isPending}>
            {start.isPending ? 'Starting…' : 'Start'}
          </button>
          <button type="button" className="button" onClick={onClose} disabled={start.isPending}>
            Cancel
          </button>
        </div>
      </form>
    </Modal>
  );
}
