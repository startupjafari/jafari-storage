import { useId, useState, type FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { DatabaseZap, FileText, RefreshCcw, Search as SearchIcon, SearchX } from 'lucide-react'
import { api, keys } from 'shared/api/endpoints'
import type { SearchMode } from 'shared/api/types'
import { Page, PageHeader } from 'shared/ui/legacy/page-header'
import { SectionPanel } from 'shared/ui/legacy/section-panel'
import { Badge } from 'shared/ui/legacy/badge'
import { Button } from 'shared/ui/legacy/button'
import { Input } from 'shared/ui/legacy/input'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from 'shared/ui/legacy/select'
import { Field } from 'shared/ui/legacy/field'
import { EmptyState } from 'shared/ui/legacy/empty-state'
import { QueryView } from 'shared/ui/legacy/query-state'
import { Bytes, Facts, Hint, None, RelativeTime } from 'shared/ui/legacy/legacy-data'
import { useToast } from 'shared/ui/legacy/legacy-toast'
import { Snippet } from 'shared/lib/snippet'
import { formatNumber } from 'shared/lib/format'
import { useI18n } from 'shared/i18n'

interface Params {
  q: string
  mode: SearchMode
  bucket: string
  prefix: string
}

const MODES: SearchMode[] = ['hybrid', 'text', 'semantic']
/** "All buckets" in the bucket filter: Radix items cannot be empty, and no bucket name has a `*`. */
const ALL = '*'

/** The folder part of a key, for linking to the object browser. */
function folderOf(key: string): string | undefined {
  const i = key.lastIndexOf('/')
  return i >= 0 ? key.slice(0, i + 1) : undefined
}

export function SearchPage() {
  const { t, rich, e, locale } = useI18n()
  const toast = useToast()
  const queryClient = useQueryClient()
  const status = useQuery({ queryKey: keys.searchStatus, queryFn: api.searchStatus })
  const buckets = useQuery({ queryKey: keys.buckets, queryFn: api.buckets })
  const [draft, setDraft] = useState<Params>({ q: '', mode: 'hybrid', bucket: '', prefix: '' })
  const [submitted, setSubmitted] = useState<Params | null>(null)
  const ids = { q: useId(), mode: useId(), bucket: useId(), prefix: useId() }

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
  })

  const reindex = useMutation({
    mutationFn: api.reindex,
    onSuccess: () => {
      toast.success(t('search.reindexStarted'))
      void queryClient.invalidateQueries({ queryKey: keys.searchStatus })
    },
    onError: (error) => toast.error(error, t('search.reindexFailed')),
  })

  function submit(event: FormEvent) {
    event.preventDefault()
    if (!draft.q.trim()) return
    setSubmitted({ ...draft, q: draft.q.trim() })
  }

  const semanticAvailable = Boolean(status.data?.embedder)

  return (
    <Page>
      <PageHeader title={t('search.title')} subtitle={t('search.subtitle')} />
      <div className="grid grid-cols-1 items-start gap-4 xl:grid-cols-[minmax(0,1fr)_20rem]">
        <div className="flex min-w-0 flex-col gap-4">
          <form
            className="flex flex-col gap-4 rounded-xl bg-card p-4 ring-1 ring-foreground/10"
            onSubmit={submit}
            role="search"
          >
            <Field id={ids.q} label={t('search.query')}>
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
                    placeholder={t('search.placeholder')}
                  />
                </div>
                <Button type="submit" size="xl" disabled={!draft.q.trim()}>
                  {t('search.submit')}
                </Button>
              </div>
            </Field>
            <div className="grid grid-cols-1 gap-4 sm:grid-cols-3">
              <Field id={ids.mode} label={t('search.mode')}>
                <Select
                  value={draft.mode}
                  onValueChange={(v) => setDraft({ ...draft, mode: v as SearchMode })}
                >
                  <SelectTrigger id={ids.mode} size="md">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    {MODES.map((m) => (
                      <SelectItem
                        key={m}
                        value={m}
                        disabled={m !== 'text' && status.isSuccess && !semanticAvailable}
                      >
                        {e('searchMode', m)}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              </Field>
              <Field id={ids.bucket} label={t('search.bucket')}>
                <Select
                  value={draft.bucket || ALL}
                  onValueChange={(v) => setDraft({ ...draft, bucket: v === ALL ? '' : v })}
                >
                  <SelectTrigger id={ids.bucket} size="md">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    <SelectItem value={ALL}>{t('search.allBuckets')}</SelectItem>
                    {buckets.data?.buckets.map((b) => (
                      <SelectItem key={b.name} value={b.name}>
                        {b.name}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              </Field>
              <Field id={ids.prefix} label={t('search.prefix')}>
                <Input
                  id={ids.prefix}
                  size="md"
                  value={draft.prefix}
                  onChange={(e) => setDraft({ ...draft, prefix: e.target.value })}
                  placeholder={t('search.prefixPlaceholder')}
                />
              </Field>
            </div>
            <Hint title={t('search.modesTitle')}>
              {rich('search.modes', {
                b: (chunks) => <strong className="font-medium text-foreground">{chunks}</strong>,
              })}
              {status.isSuccess && !semanticAvailable && ` ${t('search.noEmbedder')}`}
            </Hint>
          </form>

          {submitted ? (
            <SectionPanel
              title={t('search.results')}
              subtitle={
                submitted.bucket
                  ? t('search.resultsForIn', {
                      query: submitted.q,
                      mode: e('searchMode', submitted.mode),
                      bucket: submitted.bucket,
                    })
                  : t('search.resultsFor', {
                      query: submitted.q,
                      mode: e('searchMode', submitted.mode),
                    })
              }
              flush
            >
              <QueryView
                query={results}
                feature={t('search.feature')}
                skeleton="table"
                notConfiguredDetail={t('search.notConfigured')}
              >
                {({ results: hits }) =>
                  hits.length === 0 ? (
                    <EmptyState
                      className="m-4"
                      icon={<SearchX />}
                      title={t('search.nothing', { query: submitted.q })}
                      description={t('search.nothingDescription')}
                    />
                  ) : (
                    <ol className="divide-y divide-border">
                      {hits.map((h) => (
                        <li
                          key={`${h.bucket ?? ''}/${h.key}/${h.versionId}`}
                          className="result flex gap-3 px-4 py-3"
                        >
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
                                {t('search.score', {
                                  value: new Intl.NumberFormat(locale, {
                                    minimumFractionDigits: 3,
                                    maximumFractionDigits: 3,
                                  }).format(h.score),
                                })}
                              </Badge>
                            </div>
                            {h.snippet && (
                              <p className="text-sm leading-relaxed text-muted-foreground">
                                <Snippet text={h.snippet} />
                              </p>
                            )}
                            <div className="text-xs text-muted-foreground">
                              {h.contentType ?? t('search.unknownType')} · <Bytes value={h.size} />{' '}
                              ·{' '}
                              {rich('search.modified', {
                                time: <RelativeTime iso={h.lastModified} />,
                              })}
                              {h.intent && <> · {t('search.intent', { name: h.intent })}</>}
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
              title={t('search.typeQuery')}
              description={t('search.typeQueryDescription')}
            />
          )}
        </div>

        <SectionPanel
          icon={<DatabaseZap aria-hidden />}
          title={t('search.index')}
          subtitle={t('search.indexSubtitle')}
          actions={
            <Button
              variant="outline"
              size="sm"
              onClick={() => reindex.mutate()}
              loading={reindex.isPending}
              disabled={status.data?.enabled === false}
            >
              <RefreshCcw aria-hidden />
              {t('search.reindex')}
            </Button>
          }
        >
          <QueryView query={status} skeleton="facts">
            {(s) =>
              s.enabled ? (
                <Facts
                  items={[
                    [
                      t('search.status'),
                      <Badge key="s" variant="success">
                        {t('search.enabled')}
                      </Badge>,
                    ],
                    [
                      t('search.embedder'),
                      s.embedder ?? <None key="e">{t('search.embedderNone')}</None>,
                    ],
                    [t('search.documents'), formatNumber(s.index.documents)],
                    [t('search.withEmbeddings'), formatNumber(s.index.embedded)],
                    ...s.index.models.map(([model, n]): [string, string] => [
                      t('search.model', { name: model }),
                      formatNumber(n),
                    ]),
                  ]}
                />
              ) : (
                <p className="text-sm text-muted-foreground">{t('search.disabled')}</p>
              )
            }
          </QueryView>
        </SectionPanel>
      </div>
    </Page>
  )
}
