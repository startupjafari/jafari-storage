import { useId, useState, type FormEvent } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { DatabaseZap, FileText, RefreshCcw, Search as SearchIcon, SearchX } from 'lucide-react';
import { api, keys } from '../api/endpoints';
import type { SearchMode } from '../api/types';
import { Page, PageHeader } from '../components/ui/page-header';
import { SectionPanel } from '../components/ui/section-panel';
import { Badge } from '../components/ui/badge';
import { Button } from '../components/ui/button';
import { Input, NativeSelect } from '../components/ui/input';
import { Field } from '../components/ui/field';
import { EmptyState } from '../components/ui/empty-state';
import { QueryView } from '../components/states';
import { Bytes, Facts, Hint, None, RelativeTime } from '../components/data';
import { useToast } from '../components/toast';
import { Snippet } from '../lib/snippet';
import { formatNumber } from '../lib/format';

interface Params {
  q: string;
  mode: SearchMode;
  bucket: string;
  prefix: string;
}

const MODES: { value: SearchMode; label: string }[] = [
  { value: 'hybrid', label: 'Hybrid' },
  { value: 'text', label: 'Text' },
  { value: 'semantic', label: 'Semantic' },
];

/** The folder part of a key, for linking to the object browser. */
function folderOf(key: string): string | undefined {
  const i = key.lastIndexOf('/');
  return i >= 0 ? key.slice(0, i + 1) : undefined;
}

export function SearchPage() {
  const toast = useToast();
  const queryClient = useQueryClient();
  const status = useQuery({ queryKey: keys.searchStatus, queryFn: api.searchStatus });
  const buckets = useQuery({ queryKey: keys.buckets, queryFn: api.buckets });
  const [draft, setDraft] = useState<Params>({ q: '', mode: 'hybrid', bucket: '', prefix: '' });
  const [submitted, setSubmitted] = useState<Params | null>(null);
  const ids = { q: useId(), mode: useId(), bucket: useId(), prefix: useId() };

  const results = useQuery({
    queryKey: keys.search(submitted),
    queryFn: () =>
      api.search({
        q: submitted!.q,
        mode: submitted!.mode,
        bucket: submitted!.bucket || undefined,
        prefix: submitted!.prefix || undefined,
        limit: 50,
      }),
    enabled: submitted !== null,
  });

  const reindex = useMutation({
    mutationFn: api.reindex,
    onSuccess: () => {
      toast.success('Reindex started in the background');
      void queryClient.invalidateQueries({ queryKey: keys.searchStatus });
    },
    onError: (e) => toast.error(e, 'Could not start the reindex'),
  });

  function submit(event: FormEvent) {
    event.preventDefault();
    if (!draft.q.trim()) return;
    setSubmitted({ ...draft, q: draft.q.trim() });
  }

  const semanticAvailable = Boolean(status.data?.embedder);

  return (
    <Page>
      <PageHeader title="Search" subtitle="Find objects by what is inside them (text documents) and by their metadata." />
      <div className="grid grid-cols-1 items-start gap-4 xl:grid-cols-[minmax(0,1fr)_20rem]">
        <div className="flex min-w-0 flex-col gap-4">
          <form
            className="flex flex-col gap-4 rounded-xl bg-card p-4 ring-1 ring-foreground/10"
            onSubmit={submit}
            role="search"
          >
            <Field id={ids.q} label="Query">
              <div className="flex flex-col gap-2 sm:flex-row">
                <div className="relative min-w-0 flex-1">
                  <SearchIcon
                    className="pointer-events-none absolute top-1/2 left-3.5 size-4 -translate-y-1/2 text-muted-foreground"
                    aria-hidden
                  />
                  <Input
                    id={ids.q}
                    type="search"
                    size="xl"
                    className="pl-10"
                    value={draft.q}
                    onChange={(e) => setDraft({ ...draft, q: e.target.value })}
                    placeholder="e.g. quarterly budget"
                  />
                </div>
                <Button type="submit" size="xl" disabled={!draft.q.trim()}>
                  Search
                </Button>
              </div>
            </Field>
            <div className="grid grid-cols-1 gap-4 sm:grid-cols-3">
              <Field id={ids.mode} label="Mode">
                <NativeSelect
                  id={ids.mode}
                  size="md"
                  value={draft.mode}
                  onChange={(e) => setDraft({ ...draft, mode: e.target.value as SearchMode })}
                >
                  {MODES.map((m) => (
                    <option key={m.value} value={m.value} disabled={m.value !== 'text' && status.isSuccess && !semanticAvailable}>
                      {m.label}
                    </option>
                  ))}
                </NativeSelect>
              </Field>
              <Field id={ids.bucket} label="Bucket">
                <NativeSelect id={ids.bucket} size="md" value={draft.bucket} onChange={(e) => setDraft({ ...draft, bucket: e.target.value })}>
                  <option value="">all (default tenant)</option>
                  {buckets.data?.buckets.map((b) => (
                    <option key={b.name} value={b.name}>
                      {b.name}
                    </option>
                  ))}
                </NativeSelect>
              </Field>
              <Field id={ids.prefix} label="Prefix">
                <Input
                  id={ids.prefix}
                  size="md"
                  value={draft.prefix}
                  onChange={(e) => setDraft({ ...draft, prefix: e.target.value })}
                  placeholder="optional, e.g. reports/"
                />
              </Field>
            </div>
            <Hint title="Modes.">
              <strong className="font-medium text-foreground">Text</strong> finds the words you type.{' '}
              <strong className="font-medium text-foreground">Semantic</strong> finds objects with a similar meaning even
              when the words differ. <strong className="font-medium text-foreground">Hybrid</strong> combines both and is
              usually best.
              {status.isSuccess && !semanticAvailable && ' No embedder is configured, so only text search is available.'}
            </Hint>
          </form>

          {submitted ? (
            <SectionPanel
              title="Results"
              subtitle={`For “${submitted.q}” · ${submitted.mode}${submitted.bucket ? ` · in ${submitted.bucket}` : ''}. Best matches first.`}
              flush
            >
              <QueryView query={results} feature="Search" skeleton="table" notConfiguredDetail="Enable search in the node configuration.">
                {({ results: hits }) =>
                  hits.length === 0 ? (
                    <EmptyState
                      className="m-4"
                      icon={<SearchX />}
                      title={`Nothing found for “${submitted.q}”`}
                      description="Try other words, another mode, or remove the bucket and prefix filters."
                    />
                  ) : (
                    <ol className="divide-y divide-border">
                      {hits.map((h) => (
                        <li key={`${h.bucket ?? ''}/${h.key}/${h.versionId}`} className="result flex gap-3 px-4 py-3">
                          <span className="mt-0.5 flex size-8 shrink-0 items-center justify-center rounded-lg bg-primary/10 text-primary">
                            <FileText className="size-4" aria-hidden />
                          </span>
                          <div className="flex min-w-0 flex-1 flex-col gap-1">
                            <div className="flex items-start justify-between gap-3">
                              {h.bucket ? (
                                <Link
                                  to="/buckets/$bucket"
                                  params={{ bucket: h.bucket }}
                                  search={{ prefix: folderOf(h.key), key: h.key }}
                                  className="min-w-0 rounded-md font-medium break-all outline-none hover:text-primary hover:underline focus-visible:ring-2 focus-visible:ring-ring/40"
                                >
                                  {h.bucket}/{h.key}
                                </Link>
                              ) : (
                                <span className="font-medium break-all">{h.key}</span>
                              )}
                              <Badge variant="secondary" className="shrink-0 tabular-nums">
                                score {h.score.toFixed(3)}
                              </Badge>
                            </div>
                            {h.snippet && (
                              <p className="text-sm leading-relaxed text-muted-foreground">
                                <Snippet text={h.snippet} />
                              </p>
                            )}
                            <div className="text-xs text-muted-foreground">
                              {h.contentType ?? 'unknown type'} · <Bytes value={h.size} /> · modified{' '}
                              <RelativeTime iso={h.lastModified} />
                              {h.intent && <> · intent {h.intent}</>}
                            </div>
                          </div>
                        </li>
                      ))}
                    </ol>
                  )
                }
              </QueryView>
            </SectionPanel>
          ) : (
            <EmptyState
              icon={<SearchIcon />}
              title="Type a query to search"
              description="Results link straight to the object in its bucket."
            />
          )}
        </div>

        <SectionPanel
          icon={<DatabaseZap aria-hidden />}
          title="Index"
          subtitle="What has been indexed so far. Reindex after changing the embedder or if results look stale."
          actions={
            <Button
              variant="outline"
              size="sm"
              onClick={() => reindex.mutate()}
              loading={reindex.isPending}
              disabled={status.data?.enabled === false}
            >
              <RefreshCcw aria-hidden />
              Reindex
            </Button>
          }
        >
          <QueryView query={status} skeleton="facts">
            {(s) =>
              s.enabled ? (
                <Facts
                  items={[
                    ['Status', <Badge key="s" variant="success">enabled</Badge>],
                    ['Embedder', s.embedder ?? <None key="e">none (text search only)</None>],
                    ['Documents', formatNumber(s.index.documents)],
                    ['With embeddings', formatNumber(s.index.embedded)],
                    ...s.index.models.map(([model, n]): [string, string] => [`Model ${model}`, formatNumber(n)]),
                  ]}
                />
              ) : (
                <p className="text-sm text-muted-foreground">Search is disabled on this node.</p>
              )
            }
          </QueryView>
        </SectionPanel>
      </div>
    </Page>
  );
}
