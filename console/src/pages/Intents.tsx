import { useId, useState, type FormEvent } from 'react';
import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { FileCog, ListChecks, Plus, RotateCcw, Workflow } from 'lucide-react';
import { api, keys } from '../api/endpoints';
import { ApiError, errorMessage, isNotFound } from '../api/client';
import type { Job, JobState, ResolvedPolicy } from '../api/types';
import { Page, PageHeader } from '../components/ui/page-header';
import { SectionPanel } from '../components/ui/section-panel';
import { Badge, type BadgeVariant } from '../components/ui/badge';
import { Button } from '../components/ui/button';
import { Input, NativeSelect, Textarea } from '../components/ui/input';
import { Field } from '../components/ui/field';
import { EmptyState } from '../components/ui/empty-state';
import {
  Table,
  TableActions,
  TableBody,
  TableCell,
  TableContainer,
  TableHead,
  TableHeader,
  TableRow,
} from '../components/ui/table';
import { ErrorState, LoadingState, QueryView } from '../components/states';
import { Hint, JsonBlock, RelativeTime } from '../components/data';
import { Modal } from '../components/dialog';
import { useToast } from '../components/toast';
import { formatNumber } from '../lib/format';
import { cn } from '../lib/utils';

const INTENT_NAME = /^[a-z0-9-]{1,64}$/;

export function IntentsPage() {
  const intents = useQuery({ queryKey: keys.intents, queryFn: api.intents });
  const [selected, setSelected] = useState<string | null>(null);
  const [editor, setEditor] = useState<{ name: string; initial: string; isNew: boolean } | null>(null);
  const current = selected ?? intents.data?.intents[0]?.intent ?? null;

  return (
    <Page>
      <PageHeader
        title="Intents & jobs"
        subtitle="What kind of data an object is, and the background work that follows from it."
        actions={
          <Button size="md" onClick={() => setEditor({ name: '', initial: '{\n  "description": ""\n}', isNew: true })}>
            <Plus aria-hidden />
            New intent
          </Button>
        }
      />
      <Hint title="What is an intent?">
        An upload can name an intent such as <em>avatar</em> or <em>invoice</em>. The intent&apos;s policy says which
        content types and sizes are accepted, which renditions (thumbnails, previews) to make and when the object
        expires. The node does that work as background jobs, listed below.
      </Hint>
      <div className="grid grid-cols-1 items-start gap-4 lg:grid-cols-[minmax(0,20rem)_minmax(0,1fr)]">
        <SectionPanel
          icon={<Workflow aria-hidden />}
          title="Intents"
          subtitle="Built-in ones ship with the node; stored ones are your versions."
          flush
        >
          <QueryView query={intents} skeleton="table">
            {({ intents: list }) =>
              list.length === 0 ? (
                <EmptyState className="m-4" title="No intents" description="Create one with “New intent”." />
              ) : (
                <ul className="flex max-h-[32rem] flex-col gap-0.5 overflow-y-auto p-2">
                  {list.map((p) => (
                    <li key={p.intent}>
                      <button
                        type="button"
                        className={cn(
                          'flex w-full flex-col gap-1 rounded-lg px-3 py-2 text-left outline-none focus-visible:ring-2 focus-visible:ring-ring/40',
                          current === p.intent ? 'bg-primary/10' : 'hover:bg-muted/60',
                        )}
                        aria-pressed={current === p.intent}
                        onClick={() => setSelected(p.intent)}
                      >
                        <span className="flex items-center justify-between gap-2">
                          <span className={cn('truncate font-medium', current === p.intent && 'text-primary')}>
                            {p.intent}
                          </span>
                          {p.builtin ? (
                            <Badge variant="secondary">built-in</Badge>
                          ) : (
                            <Badge variant="info">v{p.version}</Badge>
                          )}
                        </span>
                        {typeof p.policy.description === 'string' && p.policy.description && (
                          <span className="line-clamp-2 text-xs text-muted-foreground">{p.policy.description}</span>
                        )}
                      </button>
                    </li>
                  ))}
                </ul>
              )
            }
          </QueryView>
        </SectionPanel>
        {current ? (
          <IntentHistoryCard
            key={current}
            name={current}
            onEdit={(cur) => setEditor({ name: current, initial: JSON.stringify(cur.policy, null, 2), isNew: false })}
          />
        ) : (
          <SectionPanel title="Policy versions" subtitle="Every stored version is kept; the newest one is in force.">
            {intents.isPending ? <LoadingState shape="block" /> : <p className="text-sm text-muted-foreground">Select an intent to see its policy.</p>}
          </SectionPanel>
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
    </Page>
  );
}

function IntentHistoryCard({ name, onEdit }: { name: string; onEdit: (current: ResolvedPolicy) => void }) {
  const history = useQuery({ queryKey: keys.intent(name), queryFn: () => api.intentHistory(name) });
  const [version, setVersion] = useState<number | null>(null);
  return (
    <SectionPanel
      icon={<FileCog aria-hidden />}
      title={`Policy: ${name}`}
      subtitle="Every stored version is kept and never changes; the newest one is in force."
      actions={
        history.data && (
          <Button variant="outline" size="sm" onClick={() => onEdit(history.data.current)}>
            <Plus aria-hidden />
            New version
          </Button>
        )
      }
    >
      {history.isPending ? (
        <LoadingState shape="block" />
      ) : history.isError ? (
        isNotFound(history.error) ? (
          <EmptyState title="No policy is stored for this intent" description="Store a first version with “New version”." />
        ) : (
          <ErrorState error={history.error} onRetry={() => void history.refetch()} />
        )
      ) : (
        (() => {
          const shown = history.data.versions.find((v) => v.version === version) ?? history.data.current;
          return (
            <>
              <div className="flex flex-wrap items-center gap-1 rounded-xl border border-border bg-muted/50 p-1" role="group" aria-label="Versions">
                {history.data.versions.map((v) => (
                  <button
                    key={v.version}
                    type="button"
                    className={cn(
                      'rounded-lg px-3 py-1.5 text-xs font-medium outline-none focus-visible:ring-4 focus-visible:ring-ring/20',
                      v.version === shown.version
                        ? 'bg-background text-foreground shadow-sm'
                        : 'text-muted-foreground hover:text-foreground',
                    )}
                    aria-pressed={v.version === shown.version}
                    onClick={() => setVersion(v.version)}
                  >
                    {v.builtin ? 'built-in' : `v${v.version}`}
                    {v.version === history.data.current.version && ' (current)'}
                  </button>
                ))}
              </div>
              <p className="text-xs text-muted-foreground">
                {shown.builtin ? 'The built-in default policy.' : <>Stored <RelativeTime iso={shown.createdAt} />.</>}
              </p>
              <JsonBlock value={shown.policy} />
            </>
          );
        })()
      )}
    </SectionPanel>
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
  const formId = useId();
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
    <Modal
      title={isNew ? 'New intent policy' : `New version of ${initialName}`}
      description="Stored versions never change: saving adds a new version that takes effect for new uploads."
      onClose={onClose}
      wide
      footer={
        <>
          <Button variant="outline" onClick={onClose} disabled={put.isPending}>
            Cancel
          </Button>
          <Button type="submit" form={formId} loading={put.isPending}>
            Store version
          </Button>
        </>
      }
    >
      <form id={formId} onSubmit={submit} noValidate className="flex flex-col gap-4">
        {isNew && (
          <Field id={nameId} label="Intent name" hint="a-z, 0-9 and -, e.g. invoices">
            <Input id={nameId} value={name} onChange={(e) => setName(e.target.value.trim())} placeholder="e.g. invoices" />
          </Field>
        )}
        <Field
          id={textId}
          label="Policy (JSON)"
          hint="Keys: description, accept, image, video, expireAfterDays, cacheControl, noDerivatives. The server checks the document before storing it."
          error={error}
          errorId={errorId}
        >
          <Textarea
            id={textId}
            className="min-h-72 font-mono text-xs leading-relaxed md:text-xs"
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
        </Field>
      </form>
    </Modal>
  );
}

const JOB_STATES: JobState[] = ['pending', 'running', 'done', 'failed', 'skipped'];
const JOB_TONE: Record<JobState, BadgeVariant> = {
  pending: 'secondary',
  running: 'info',
  done: 'success',
  failed: 'destructive',
  skipped: 'warning',
};
const JOB_PAGE = 50;

function JobsCard() {
  const [state, setState] = useState<JobState | ''>('');
  const stateId = useId();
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
    <SectionPanel
      icon={<ListChecks aria-hidden />}
      title="Jobs"
      subtitle="Background work scheduled by intents: renditions, previews, expiry. Failed and skipped jobs can be retried."
      actions={
        <div className="flex items-center gap-2">
          <label htmlFor={stateId} className="text-xs text-muted-foreground">
            State
          </label>
          <NativeSelect id={stateId} size="sm" className="w-32" value={state} onChange={(e) => setState(e.target.value as JobState | '')}>
            <option value="">all</option>
            {JOB_STATES.map((s) => (
              <option key={s} value={s}>
                {s}
              </option>
            ))}
          </NativeSelect>
        </div>
      }
      flush
    >
      {counts && (
        <div className="flex flex-wrap gap-1.5 border-b border-border px-4 py-2.5">
          {JOB_STATES.map((s) => (
            <Badge key={s} variant={JOB_TONE[s]}>
              {s}: {formatNumber(counts[s] ?? 0)}
            </Badge>
          ))}
        </div>
      )}
      {jobs.isPending ? (
        <LoadingState shape="table" />
      ) : jobs.isError ? (
        <ErrorState className="m-4" error={jobs.error} onRetry={() => void jobs.refetch()} />
      ) : all.length === 0 ? (
        <EmptyState
          className="m-4"
          icon={<ListChecks />}
          title={state ? `No ${state} jobs` : 'No jobs yet'}
          description={
            state
              ? 'Pick another state, or “all”.'
              : 'Jobs appear when objects with an intent that needs work (renditions, expiry) are uploaded.'
          }
        />
      ) : (
        <>
          <TableContainer label="Jobs">
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead className="hidden sm:table-cell">ID</TableHead>
                  <TableHead>Object</TableHead>
                  <TableHead className="hidden md:table-cell">Intent</TableHead>
                  <TableHead className="hidden lg:table-cell">Action</TableHead>
                  <TableHead>State</TableHead>
                  <TableHead numeric className="hidden lg:table-cell">
                    Attempts
                  </TableHead>
                  <TableHead className="hidden md:table-cell">Updated</TableHead>
                  <TableHead>
                    <span className="sr-only">Actions</span>
                  </TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {all.map((j) => (
                  <JobRow key={j.id} job={j} />
                ))}
              </TableBody>
            </Table>
          </TableContainer>
          {jobs.hasNextPage && (
            <div className="flex justify-center border-t border-border px-4 py-2.5">
              <Button variant="outline" size="sm" onClick={() => void jobs.fetchNextPage()} loading={jobs.isFetchingNextPage}>
                Load more
              </Button>
            </div>
          )}
        </>
      )}
    </SectionPanel>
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
    <TableRow>
      <TableCell className="hidden text-muted-foreground tabular-nums sm:table-cell">{job.id}</TableCell>
      <TableCell className="break-all">
        {job.key}
        <span className="block text-xs text-muted-foreground lg:hidden">{job.action}</span>
      </TableCell>
      <TableCell className="hidden whitespace-nowrap md:table-cell">
        {job.intent} <span className="text-xs text-muted-foreground">v{job.policyVersion}</span>
      </TableCell>
      <TableCell className="hidden lg:table-cell">{job.action}</TableCell>
      <TableCell>
        <Badge variant={JOB_TONE[job.state]}>{job.state}</Badge>
        {job.lastError && (
          <div className="mt-1 max-w-72 text-xs break-words text-destructive" title={job.lastError}>
            {job.lastError}
          </div>
        )}
      </TableCell>
      <TableCell numeric className="hidden lg:table-cell">
        {job.attempts}
      </TableCell>
      <TableCell className="hidden text-muted-foreground md:table-cell">
        <RelativeTime iso={job.updatedAt} />
      </TableCell>
      <TableCell>
        <TableActions>
          {retryable && (
            <Button variant="outline" size="sm" onClick={() => retry.mutate()} loading={retry.isPending}>
              <RotateCcw aria-hidden />
              Retry
            </Button>
          )}
        </TableActions>
      </TableCell>
    </TableRow>
  );
}
