import { useId, useState, type FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { FileText, RefreshCcw, Search as SearchIcon, SearchX } from 'lucide-react'
import { toast } from 'sonner'
import { api, keys } from 'shared/api/endpoints'
import type { SearchMode } from 'shared/api/types'
import {
  Badge,
  Button,
  Bytes,
  Card,
  CardContent,
  EmptyState,
  Facts,
  Hint,
  Input,
  Label,
  None,
  PageHeader,
  QueryView,
  RelativeTime,
  SectionPanel,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
  Skeleton,
  Tooltip,
  TooltipContent,
  TooltipTrigger,
} from 'shared/ui'
import { useErrorToast } from 'shared/lib'
import { useCan } from 'entities/session'
import { Snippet } from 'shared/lib/snippet'
import { formatNumber } from 'shared/lib/format'
import { useI18n } from 'shared/i18n'
import { cn } from 'shared/lib/utils'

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
  const { show } = useErrorToast('search-reindex')
  const canReindex = useCan('admin:ManageCluster')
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
    onError: (error) => show(error, t('search.reindexFailed')),
  })

  function submit(event: FormEvent) {
    event.preventDefault()
    if (!draft.q.trim()) return
    setSubmitted({ ...draft, q: draft.q.trim() })
  }

  const semanticAvailable = Boolean(status.data?.embedder)

  return (
    <div className="flex w-full flex-1 flex-col gap-4">
      <PageHeader title={t('search.title')} subtitle={t('search.subtitle')} />
      {/* From `lg`: the results on the left, at the full free height with the list scrolling
          inside; the form and the index in a column on the right. The results take no part in
          the row's height (`h-0`) and stretch to it (`min-h-full`), so the row is the free
          height of the page or the right column, whichever is taller. On a phone one column in
          the order of use: the form (`contents` lets its card leave the right column), the
          results, the index. */}
      <div className="flex flex-col gap-4 lg:grid lg:flex-1 lg:grid-cols-[minmax(0,1fr)_22rem] xl:grid-cols-[minmax(0,1fr)_24rem]">
        <SectionPanel
          className="lg:h-0 lg:min-h-full"
          title={t('search.results')}
          subtitle={
            !submitted
              ? t('search.resultsIdle')
              : submitted.bucket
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
          bodyClassName="flex min-h-0 flex-1 flex-col p-0 lg:overflow-y-auto"
        >
          {submitted ? (
            <QueryView
              query={results}
              feature={t('search.feature')}
              skeleton={<ResultsSkeleton />}
              notConfiguredDetail={t('search.notConfigured')}
              errorTitle={t('search.failed')}
            >
              {({ results: hits }) =>
                hits.length === 0 ? (
                  <EmptyState
                    className="m-4"
                    icon={<SearchX className="size-6" aria-hidden />}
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
                            {h.contentType ?? t('search.unknownType')} · <Bytes value={h.size} /> ·{' '}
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
          ) : (
            <EmptyState
              className="m-4"
              icon={<SearchIcon className="size-6" aria-hidden />}
              title={t('search.typeQuery')}
              description={t('search.typeQueryDescription')}
            />
          )}
        </SectionPanel>

        <div className="contents lg:flex lg:min-w-0 lg:flex-col lg:gap-4">
          <Card className="max-lg:order-first">
            <CardContent>
              <form className="flex flex-col gap-4" onSubmit={submit} role="search">
                <div className="flex flex-col gap-2">
                  <Label htmlFor={ids.q}>{t('search.query')}</Label>
                  {/* The button goes under the field on a phone and in the narrow column,
                      where beside it the field would cut its own placeholder. */}
                  <div className="flex flex-col gap-2 sm:flex-row lg:flex-col">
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
                </div>
                {/* Three in a row on a tablet, stacked in the narrow column. */}
                <div className="grid grid-cols-1 gap-4 sm:grid-cols-3 lg:grid-cols-1">
                  <div className="flex flex-col gap-2">
                    <Label htmlFor={ids.mode}>{t('search.mode')}</Label>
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
                  </div>
                  <div className="flex flex-col gap-2">
                    <Label htmlFor={ids.bucket}>{t('search.bucket')}</Label>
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
                  </div>
                  <div className="flex flex-col gap-2">
                    <Label htmlFor={ids.prefix}>{t('search.prefix')}</Label>
                    <Input
                      id={ids.prefix}
                      size="md"
                      value={draft.prefix}
                      onChange={(e) => setDraft({ ...draft, prefix: e.target.value })}
                      placeholder={t('search.prefixPlaceholder')}
                    />
                  </div>
                </div>
                <Hint title={t('search.modesTitle')}>
                  {rich('search.modes', {
                    b: (chunks) => (
                      <strong className="font-medium text-foreground">{chunks}</strong>
                    ),
                  })}
                  {status.isSuccess && !semanticAvailable && ` ${t('search.noEmbedder')}`}
                </Hint>
              </form>
            </CardContent>
          </Card>

          {/* The header keeps its width for the explanation: in the narrow column a labelled
              button left the text a word per line, so reindex is an icon with a tooltip. */}
          <SectionPanel
            className="lg:grow"
            title={t('search.index')}
            subtitle={t('search.indexSubtitle')}
            actions={
              canReindex && (
                <Tooltip>
                  <TooltipTrigger asChild>
                    <Button
                      variant="outline"
                      size="sm"
                      icon
                      className="shrink-0"
                      aria-label={t('search.reindex')}
                      onClick={() => reindex.mutate()}
                      loading={reindex.isPending}
                      disabled={status.data?.enabled === false}
                    >
                      <RefreshCcw aria-hidden />
                    </Button>
                  </TooltipTrigger>
                  <TooltipContent>{t('search.reindex')}</TooltipContent>
                </Tooltip>
              )
            }
          >
            <QueryView query={status} skeleton={<FactsSkeleton />}>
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
      </div>
    </div>
  )
}

/** Rows of the coming results: icon, name and a line of text. */
function ResultsSkeleton() {
  return (
    <ol className="divide-y divide-border" aria-hidden>
      {['62%', '48%', '70%'].map((w) => (
        <li key={w} className="flex gap-3 px-4 py-3">
          <Skeleton className="size-8 shrink-0 rounded-lg" />
          <div className="flex min-w-0 flex-1 flex-col gap-2">
            <Skeleton className="h-4" style={{ width: w }} />
            <Skeleton className="h-3 w-4/5" />
          </div>
        </li>
      ))}
    </ol>
  )
}

/** Label/value rows of the index status. */
function FactsSkeleton() {
  return (
    <div className="flex flex-col gap-2" aria-hidden>
      {['w-24', 'w-32', 'w-20', 'w-28'].map((w) => (
        <div key={w} className="flex items-center justify-between gap-4 py-1.5">
          <Skeleton className="h-3.5 w-20" />
          <Skeleton className={cn('h-3.5', w)} />
        </div>
      ))}
    </div>
  )
}
