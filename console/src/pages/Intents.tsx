import { useId, useState, type FormEvent } from 'react';
import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { api, keys } from '../api/endpoints';
import { ApiError, errorMessage, isNotFound } from '../api/client';
import type { Job, JobState, ResolvedPolicy } from '../api/types';
import {
  Badge,
  Card,
  Empty,
  ErrorState,
  JsonBlock,
  Loading,
  PageHeader,
  QueryView,
  RelativeTime,
  TableWrap,
  type Tone,
} from '../components/ui';
import { Modal } from '../components/dialog';
import { useToast } from '../components/toast';
import { formatNumber } from '../lib/format';

const INTENT_NAME = /^[a-z0-9-]{1,64}$/;

export function IntentsPage() {
  const intents = useQuery({ queryKey: keys.intents, queryFn: api.intents });
  const [selected, setSelected] = useState<string | null>(null);
  const [editor, setEditor] = useState<{ name: string; initial: string; isNew: boolean } | null>(null);

  return (
    <>
      <PageHeader
        title="Intents & jobs"
        description="Intent policies (built-in and stored versions) and the jobs they schedule."
        actions={
          <button
            type="button"
            className="button button-primary"
            onClick={() => setEditor({ name: '', initial: '{\n  "description": ""\n}', isNew: true })}
          >
            New intent
          </button>
        }
      />
      <div className="grid grid-2">
        <Card title="Intents">
          <QueryView query={intents}>
            {({ intents: list }) =>
              list.length === 0 ? (
                <Empty>No intents.</Empty>
              ) : (
                <ul className="pick-list">
                  {list.map((p) => (
                    <li key={p.intent}>
                      <button
                        type="button"
                        className={`pick${selected === p.intent ? ' active' : ''}`}
                        aria-pressed={selected === p.intent}
                        onClick={() => setSelected(p.intent)}
                      >
                        <span className="strong">{p.intent}</span>
                        <span className="pick-meta">
                          {p.builtin ? <Badge>built-in</Badge> : <Badge tone="info">v{p.version}</Badge>}
                          {typeof p.policy.description === 'string' && p.policy.description && (
                            <span className="muted small">{p.policy.description}</span>
                          )}
                        </span>
                      </button>
                    </li>
                  ))}
                </ul>
              )
            }
          </QueryView>
        </Card>
        {selected ? (
          <IntentHistoryCard
            key={selected}
            name={selected}
            onEdit={(current) =>
              setEditor({ name: selected, initial: JSON.stringify(current.policy, null, 2), isNew: false })
            }
          />
        ) : (
          <Card title="Policy versions">
            <p className="muted">Select an intent to see its policy versions.</p>
          </Card>
        )}
      </div>
      <JobsCard />
      {editor && (
        <PolicyEditor
          {...editor}
          onClose={() => setEditor(null)}
          onSaved={(name) => {
            setEditor(null);
            setSelected(name);
          }}
        />
      )}
    </>
  );
}

function IntentHistoryCard({ name, onEdit }: { name: string; onEdit: (current: ResolvedPolicy) => void }) {
  const history = useQuery({ queryKey: keys.intent(name), queryFn: () => api.intentHistory(name) });
  const [version, setVersion] = useState<number | null>(null);
  return (
    <Card
      title={`Policy versions: ${name}`}
      actions={
        history.data && (
          <button type="button" className="button button-small button-primary" onClick={() => onEdit(history.data.current)}>
            New version
          </button>
        )
      }
    >
      {history.isPending ? (
        <Loading />
      ) : history.isError ? (
        isNotFound(history.error) ? (
          <Empty>No policy is stored for this intent.</Empty>
        ) : (
          <ErrorState error={history.error} onRetry={() => void history.refetch()} />
        )
      ) : (
        (() => {
          const shown =
            history.data.versions.find((v) => v.version === version) ?? history.data.current;
          return (
            <>
              <div className="chips" role="group" aria-label="Versions">
                {history.data.versions.map((v) => (
                  <button
                    key={v.version}
                    type="button"
                    className={`chip-button${v.version === shown.version ? ' active' : ''}`}
                    aria-pressed={v.version === shown.version}
                    onClick={() => setVersion(v.version)}
                  >
                    {v.builtin ? 'built-in' : `v${v.version}`}
                    {v.version === history.data.current.version && ' (current)'}
                  </button>
                ))}
              </div>
              <p className="muted small">
                {shown.builtin ? 'Built-in default policy.' : <>Stored <RelativeTime iso={shown.createdAt} />.</>}
              </p>
              <JsonBlock value={shown.policy} />
            </>
          );
        })()
      )}
    </Card>
  );
}

function PolicyEditor({
  name: initialName,
  initial,
  isNew,
  onClose,
  onSaved,
}: {
  name: string;
  initial: string;
  isNew: boolean;
  onClose: () => void;
  onSaved: (name: string) => void;
}) {
  const toast = useToast();
  const queryClient = useQueryClient();
  const [name, setName] = useState(initialName);
  const [text, setText] = useState(initial);
  const [error, setError] = useState<string | null>(null);
  const nameId = useId();
  const textId = useId();
  const errorId = useId();
  const put = useMutation({
    mutationFn: () => api.putIntent(name, text),
    onSuccess: (r) => {
      toast.success(`Intent ${r.intent}: version ${r.version} stored`);
      void queryClient.invalidateQueries({ queryKey: keys.intents });
      onSaved(r.intent);
    },
    // The server validates the policy; show its message next to the editor.
    onError: (e) => setError(e instanceof ApiError && e.code === 'InvalidPolicy' ? e.message : errorMessage(e)),
  });

  function submit(event: FormEvent) {
    event.preventDefault();
    if (!INTENT_NAME.test(name)) {
      setError('Intent name: 1-64 of a-z, 0-9 and -.');
      return;
    }
    try {
      const parsed: unknown = JSON.parse(text);
      if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) {
        setError('The policy must be a JSON object.');
        return;
      }
    } catch (e) {
      setError(`Not valid JSON: ${errorMessage(e)}`);
      return;
    }
    setError(null);
    put.mutate();
  }

  return (
    <Modal title={isNew ? 'New intent policy' : `New version of ${initialName}`} onClose={onClose} wide>
      <form onSubmit={submit} noValidate>
        {isNew && (
          <div className="field">
            <label htmlFor={nameId}>Intent name</label>
            <input id={nameId} value={name} onChange={(e) => setName(e.target.value.trim())} placeholder="e.g. invoices" />
          </div>
        )}
        <div className="field">
          <label htmlFor={textId}>Policy (JSON)</label>
          <textarea
            id={textId}
            className="code-editor"
            value={text}
            onChange={(e) => {
              setText(e.target.value);
              if (error) setError(null);
            }}
            rows={18}
            spellCheck={false}
            aria-invalid={error ? true : undefined}
            aria-describedby={error ? errorId : undefined}
          />
          <span className="hint">
            Keys: description, accept, image, video, expireAfterDays, cacheControl, noDerivatives. The server validates
            the document; a stored version never changes.
          </span>
        </div>
        {error && (
          <p id={errorId} className="form-error" role="alert">
            {error}
          </p>
        )}
        <div className="button-row">
          <button type="submit" className="button button-primary" disabled={put.isPending}>
            {put.isPending ? 'Saving…' : 'Store version'}
          </button>
          <button type="button" className="button" onClick={onClose} disabled={put.isPending}>
            Cancel
          </button>
        </div>
      </form>
    </Modal>
  );
}

const JOB_STATES: JobState[] = ['pending', 'running', 'done', 'failed', 'skipped'];
const JOB_TONE: Record<JobState, Tone> = {
  pending: 'neutral',
  running: 'info',
  done: 'good',
  failed: 'bad',
  skipped: 'warn',
};
const JOB_PAGE = 50;

function JobsCard() {
  const [state, setState] = useState<JobState | ''>('');
  const filters = { state: state || undefined };
  const jobs = useInfiniteQuery({
    queryKey: keys.jobs(filters),
    queryFn: ({ pageParam }) => api.jobs({ ...filters, after: pageParam || undefined, limit: JOB_PAGE }),
    initialPageParam: 0,
    // `next` is the last id of the page; a short page is the last one.
    getNextPageParam: (last) => (last.jobs.length === JOB_PAGE && last.next !== null ? last.next : undefined),
  });
  const counts = jobs.data?.pages[0]?.counts;
  const all = jobs.data?.pages.flatMap((p) => p.jobs) ?? [];

  return (
    <Card
      title="Jobs"
      actions={
        <label className="inline-field">
          <span>State</span>
          <select value={state} onChange={(e) => setState(e.target.value as JobState | '')}>
            <option value="">all</option>
            {JOB_STATES.map((s) => (
              <option key={s} value={s}>
                {s}
              </option>
            ))}
          </select>
        </label>
      }
    >
      {counts && (
        <div className="chips">
          {JOB_STATES.map((s) => (
            <Badge key={s} tone={JOB_TONE[s]}>
              {s}: {formatNumber(counts[s] ?? 0)}
            </Badge>
          ))}
        </div>
      )}
      {jobs.isPending ? (
        <Loading />
      ) : jobs.isError ? (
        <ErrorState error={jobs.error} onRetry={() => void jobs.refetch()} />
      ) : all.length === 0 ? (
        <Empty>No jobs{state ? ` in state ${state}` : ''}.</Empty>
      ) : (
        <>
          <TableWrap label="Jobs">
            <table>
              <thead>
                <tr>
                  <th scope="col">ID</th>
                  <th scope="col">Intent</th>
                  <th scope="col">Action</th>
                  <th scope="col">Object</th>
                  <th scope="col">State</th>
                  <th scope="col" className="num">
                    Attempts
                  </th>
                  <th scope="col">Updated</th>
                  <th scope="col">
                    <span className="sr-only">Actions</span>
                  </th>
                </tr>
              </thead>
              <tbody>
                {all.map((j) => (
                  <JobRow key={j.id} job={j} />
                ))}
              </tbody>
            </table>
          </TableWrap>
          {jobs.hasNextPage && (
            <div className="pager">
              <button
                type="button"
                className="button button-small"
                onClick={() => void jobs.fetchNextPage()}
                disabled={jobs.isFetchingNextPage}
              >
                {jobs.isFetchingNextPage ? 'Loading…' : 'Load more'}
              </button>
            </div>
          )}
        </>
      )}
    </Card>
  );
}

function JobRow({ job }: { job: Job }) {
  const toast = useToast();
  const queryClient = useQueryClient();
  const retry = useMutation({
    mutationFn: () => api.retryJob(job.id),
    onSuccess: () => {
      toast.success(`Job ${job.id} queued again`);
      void queryClient.invalidateQueries({ queryKey: keys.jobsAll });
    },
    onError: (e) => toast.error(e, `Could not retry job ${job.id}`),
  });
  const retryable = job.state === 'failed' || job.state === 'skipped';
  return (
    <tr>
      <td>{job.id}</td>
      <td>
        {job.intent} <span className="muted small">v{job.policyVersion}</span>
      </td>
      <td>{job.action}</td>
      <td className="break">{job.key}</td>
      <td>
        <Badge tone={JOB_TONE[job.state]}>{job.state}</Badge>
        {job.lastError && (
          <div className="small text-bad break" title={job.lastError}>
            {job.lastError}
          </div>
        )}
      </td>
      <td className="num">{job.attempts}</td>
      <td>
        <RelativeTime iso={job.updatedAt} />
      </td>
      <td className="actions">
        {retryable && (
          <button type="button" className="button button-small" onClick={() => retry.mutate()} disabled={retry.isPending}>
            {retry.isPending ? 'Retrying…' : 'Retry'}
          </button>
        )}
      </td>
    </tr>
  );
}
