import { useId, useState, type FormEvent } from 'react';
import { useInfiniteQuery } from '@tanstack/react-query';
import { api, keys } from '../api/endpoints';
import type { AuditEvent, AuditOutcome } from '../api/types';
import { Badge, Card, Empty, ErrorState, Loading, PageHeader, RelativeTime, TableWrap, type Tone } from '../components/ui';

/** Actions recorded by the server (storage_core::audit::actions). */
export const AUDIT_ACTIONS = [
  'access-key.',
  'access-key.create',
  'access-key.enable',
  'access-key.disable',
  'access-key.delete',
  'bucket.',
  'bucket.create',
  'bucket.delete',
  'bucket.versioning.put',
  'bucket.cors.put',
  'bucket.cors.delete',
  'bucket.policy.put',
  'bucket.policy.delete',
  'bucket.lifecycle.put',
  'bucket.lifecycle.delete',
  'bucket.residency.put',
  'bucket.residency.delete',
  'lifecycle.run',
  'integrity.damage',
  'quota.put',
  'quota.delete',
  'intent.policy.put',
  'encryption.kek.rotate',
  'cluster.node.state',
  'backend.create',
  'backend.update',
  'backend.delete',
  'migration.start',
  'migration.control',
  'cache.purge',
  'search.reindex',
  's3.auth',
  's3.access',
  'admin.auth',
];

const WINDOWS: { value: string; label: string; seconds: number | null }[] = [
  { value: 'all', label: 'Any time', seconds: null },
  { value: '1h', label: 'Last hour', seconds: 3600 },
  { value: '24h', label: 'Last 24 hours', seconds: 86400 },
  { value: '7d', label: 'Last 7 days', seconds: 7 * 86400 },
  { value: '30d', label: 'Last 30 days', seconds: 30 * 86400 },
];

const OUTCOME_TONE: Record<AuditOutcome, Tone> = { success: 'good', failure: 'bad', denied: 'warn' };
const PAGE = 100;

interface Filters {
  action: string;
  actorId: string;
  outcome: AuditOutcome | '';
  window: string;
}

const EMPTY: Filters = { action: '', actorId: '', outcome: '', window: '24h' };

function since(window: string, now: number): string | undefined {
  const w = WINDOWS.find((x) => x.value === window);
  return w?.seconds ? new Date(now - w.seconds * 1000).toISOString() : undefined;
}

export function AuditPage() {
  const [draft, setDraft] = useState<Filters>(EMPTY);
  // Applied filters plus the moment the window was anchored.
  const [applied, setApplied] = useState({ ...EMPTY, at: Date.now() });
  const ids = { action: useId(), actor: useId(), outcome: useId(), window: useId(), list: useId() };

  const audit = useInfiniteQuery({
    queryKey: keys.audit(applied),
    queryFn: ({ pageParam }) =>
      api.audit({
        action: applied.action.trim() || undefined,
        actorId: applied.actorId.trim() || undefined,
        outcome: applied.outcome || undefined,
        since: since(applied.window, applied.at),
        limit: PAGE,
        before: pageParam ?? undefined,
      }),
    initialPageParam: null as number | null,
    getNextPageParam: (last) => last.nextBefore ?? undefined,
  });
  const events = audit.data?.pages.flatMap((p) => p.events) ?? [];

  function submit(event: FormEvent) {
    event.preventDefault();
    setApplied({ ...draft, at: Date.now() });
  }

  return (
    <>
      <PageHeader title="Audit log" description="Administrative actions and authentication failures, newest first." />
      <Card>
        <form className="filters" onSubmit={submit}>
          <div className="field">
            <label htmlFor={ids.action}>Action</label>
            <input
              id={ids.action}
              list={ids.list}
              value={draft.action}
              onChange={(e) => setDraft({ ...draft, action: e.target.value })}
              placeholder="e.g. access-key. or quota.put"
            />
            <datalist id={ids.list}>
              {AUDIT_ACTIONS.map((a) => (
                <option key={a} value={a} />
              ))}
            </datalist>
          </div>
          <div className="field">
            <label htmlFor={ids.actor}>Actor ID</label>
            <input
              id={ids.actor}
              value={draft.actorId}
              onChange={(e) => setDraft({ ...draft, actorId: e.target.value })}
              placeholder="access key or user id"
            />
          </div>
          <div className="field">
            <label htmlFor={ids.outcome}>Outcome</label>
            <select
              id={ids.outcome}
              value={draft.outcome}
              onChange={(e) => setDraft({ ...draft, outcome: e.target.value as AuditOutcome | '' })}
            >
              <option value="">any</option>
              <option value="success">success</option>
              <option value="failure">failure</option>
              <option value="denied">denied</option>
            </select>
          </div>
          <div className="field">
            <label htmlFor={ids.window}>Time</label>
            <select id={ids.window} value={draft.window} onChange={(e) => setDraft({ ...draft, window: e.target.value })}>
              {WINDOWS.map((w) => (
                <option key={w.value} value={w.value}>
                  {w.label}
                </option>
              ))}
            </select>
          </div>
          <div className="filters-actions">
            <button type="submit" className="button button-primary">
              Apply
            </button>
            <button
              type="button"
              className="button"
              onClick={() => {
                setDraft(EMPTY);
                setApplied({ ...EMPTY, at: Date.now() });
              }}
            >
              Reset
            </button>
          </div>
        </form>
        <p className="hint">An action ending in “.” matches the whole area (e.g. <code>access-key.</code>).</p>
      </Card>
      <Card>
        {audit.isPending ? (
          <Loading />
        ) : audit.isError ? (
          <ErrorState error={audit.error} onRetry={() => void audit.refetch()} />
        ) : events.length === 0 ? (
          <Empty>No events match these filters.</Empty>
        ) : (
          <>
            <TableWrap label="Audit events">
              <table>
                <thead>
                  <tr>
                    <th scope="col">When</th>
                    <th scope="col">Action</th>
                    <th scope="col">Outcome</th>
                    <th scope="col">Actor</th>
                    <th scope="col">Resource</th>
                    <th scope="col">Detail</th>
                  </tr>
                </thead>
                <tbody>
                  {events.map((e) => (
                    <AuditRow key={e.id} e={e} />
                  ))}
                </tbody>
              </table>
            </TableWrap>
            <div className="pager">
              <span className="muted small">{events.length} events</span>
              {audit.hasNextPage && (
                <button
                  type="button"
                  className="button button-small"
                  onClick={() => void audit.fetchNextPage()}
                  disabled={audit.isFetchingNextPage}
                >
                  {audit.isFetchingNextPage ? 'Loading…' : 'Load older'}
                </button>
              )}
            </div>
          </>
        )}
      </Card>
    </>
  );
}

function AuditRow({ e }: { e: AuditEvent }) {
  const hasDetail = e.detail !== null && e.detail !== undefined;
  return (
    <tr>
      <td>
        <RelativeTime iso={e.occurredAt} />
      </td>
      <td>
        <code>{e.action}</code>
      </td>
      <td>
        <Badge tone={OUTCOME_TONE[e.outcome] ?? 'neutral'}>{e.outcome}</Badge>
      </td>
      <td>
        {e.actor.kind}
        {e.actor.id && (
          <>
            {' '}
            <code>{e.actor.id}</code>
          </>
        )}
        {e.actor.sourceIp && <div className="muted small">{e.actor.sourceIp}</div>}
      </td>
      <td className="break">
        {e.resource ?? <span className="muted">—</span>}
        {e.tenantId && <div className="muted small">tenant {e.tenantId}</div>}
      </td>
      <td>
        {hasDetail ? (
          <details>
            <summary>View</summary>
            <pre className="json json-small">{JSON.stringify(e.detail, null, 2)}</pre>
          </details>
        ) : (
          <span className="muted">—</span>
        )}
      </td>
    </tr>
  );
}
