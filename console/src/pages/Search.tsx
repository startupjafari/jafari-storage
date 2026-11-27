import { useId, useState, type FormEvent } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { api, keys } from '../api/endpoints';
import type { SearchMode } from '../api/types';
import { Badge, Bytes, Card, Empty, Facts, PageHeader, QueryView, RelativeTime } from '../components/ui';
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
    <>
      <PageHeader title="Search" description="Full-text and semantic search over object content and metadata." />
      <Card
        title="Index"
        actions={
          <button
            type="button"
            className="button button-small"
            onClick={() => reindex.mutate()}
            disabled={reindex.isPending || status.data?.enabled === false}
          >
            {reindex.isPending ? 'Starting…' : 'Reindex'}
          </button>
        }
      >
        <QueryView query={status}>
          {(s) =>
            s.enabled ? (
              <Facts
                items={[
                  ['Status', <Badge key="s" tone="good">enabled</Badge>],
                  ['Embedder', s.embedder ?? <span className="muted">none (text search only)</span>],
                  ['Documents', formatNumber(s.index.documents)],
                  ['With embeddings', formatNumber(s.index.embedded)],
                  ...s.index.models.map(([model, n]): [string, string] => [`Model ${model}`, formatNumber(n)]),
                ]}
              />
            ) : (
              <p className="muted">Search is disabled on this node.</p>
            )
          }
        </QueryView>
      </Card>

      <Card>
        <form className="filters" onSubmit={submit} role="search">
          <div className="field field-grow">
            <label htmlFor={ids.q}>Query</label>
            <input
              id={ids.q}
              type="search"
              value={draft.q}
              onChange={(e) => setDraft({ ...draft, q: e.target.value })}
              placeholder="e.g. quarterly budget"
            />
          </div>
          <div className="field">
            <label htmlFor={ids.mode}>Mode</label>
            <select id={ids.mode} value={draft.mode} onChange={(e) => setDraft({ ...draft, mode: e.target.value as SearchMode })}>
              {MODES.map((m) => (
                <option key={m.value} value={m.value} disabled={m.value !== 'text' && status.isSuccess && !semanticAvailable}>
                  {m.label}
                </option>
              ))}
            </select>
          </div>
          <div className="field">
            <label htmlFor={ids.bucket}>Bucket</label>
            <select id={ids.bucket} value={draft.bucket} onChange={(e) => setDraft({ ...draft, bucket: e.target.value })}>
              <option value="">all (default tenant)</option>
              {buckets.data?.buckets.map((b) => (
                <option key={b.name} value={b.name}>
                  {b.name}
                </option>
              ))}
            </select>
          </div>
          <div className="field">
            <label htmlFor={ids.prefix}>Prefix</label>
            <input
              id={ids.prefix}
              value={draft.prefix}
              onChange={(e) => setDraft({ ...draft, prefix: e.target.value })}
              placeholder="optional"
            />
          </div>
          <div className="filters-actions">
            <button type="submit" className="button button-primary" disabled={!draft.q.trim()}>
              Search
            </button>
          </div>
        </form>
        {status.isSuccess && !semanticAvailable && (
          <p className="hint">No embedder is configured: only text search is available.</p>
        )}
      </Card>

      {submitted && (
        <Card title="Results">
          <QueryView query={results} feature="Search" notConfiguredDetail="Enable search in the node configuration.">
            {({ results: hits }) =>
              hits.length === 0 ? (
                <Empty>Nothing found for “{submitted.q}”.</Empty>
              ) : (
                <ol className="results">
                  {hits.map((h) => (
                    <li key={`${h.bucket ?? ''}/${h.key}/${h.versionId}`} className="result">
                      <div className="row-between">
                        {h.bucket ? (
                          <Link
                            to="/buckets/$bucket"
                            params={{ bucket: h.bucket }}
                            search={{ prefix: folderOf(h.key), key: h.key }}
                            className="strong break"
                          >
                            {h.bucket}/{h.key}
                          </Link>
                        ) : (
                          <span className="strong break">{h.key}</span>
                        )}
                        <span className="muted small">score {h.score.toFixed(3)}</span>
                      </div>
                      {h.snippet && (
                        <p className="result-snippet">
                          <Snippet text={h.snippet} />
                        </p>
                      )}
                      <div className="muted small">
                        {h.contentType ?? 'unknown type'} · <Bytes value={h.size} /> · modified{' '}
                        <RelativeTime iso={h.lastModified} />
                        {h.intent && <> · intent {h.intent}</>}
                      </div>
                    </li>
                  ))}
                </ol>
              )
            }
          </QueryView>
        </Card>
      )}
    </>
  );
}
