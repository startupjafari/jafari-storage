import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { Link, getRouteApi } from '@tanstack/react-router'
import { File, Folder, FolderOpen, RefreshCw, X } from 'lucide-react'
import { api, keys } from 'shared/api/endpoints'
import type { ObjectDetail } from 'shared/api/types'
import {
  Badge,
  Breadcrumb,
  BreadcrumbItem,
  BreadcrumbList,
  BreadcrumbPage,
  BreadcrumbSeparator,
  Button,
  Bytes,
  Code,
  EmptyState,
  ErrorState,
  Facts,
  None,
  QueryView,
  RelativeTime,
  SectionPanel,
  Skeleton,
  Table,
  TableBody,
  TableCell,
  TableCursorPagination,
  TableHead,
  TableHeader,
  TableRow,
  TableSkeletonRows,
  TableText,
  useCursorPages,
  type BadgeProps,
} from 'shared/ui'
import { formatBytes } from 'shared/lib/format'
import { useI18n } from 'shared/i18n'
import { cn } from 'shared/lib/utils'

const route = getRouteApi('/buckets/$bucket')
const PAGE = 100

/** Breadcrumb parts of a prefix: "a/b/" → [["a","a/"],["b","a/b/"]]. */
export function prefixCrumbs(prefix: string): [string, string][] {
  const parts = prefix.split('/').filter(Boolean)
  return parts.map((name, i) => [name, `${parts.slice(0, i + 1).join('/')}/`])
}

export function ObjectBrowser({ bucket }: { bucket: string }) {
  const search = route.useSearch()
  const prefix = search.prefix ?? ''
  // Keyed on the prefix so paging restarts when navigating folders.
  return <Listing key={prefix} bucket={bucket} prefix={prefix} selected={search.key} />
}

// Name · size · modified · storage class. On phones: name and size.
const COLS = ['52%', '14%', '20%', '14%'] as const
const COLS_NARROW = ['68%', '32%', '0', '0'] as const
const HIDE = 'hidden md:table-cell'
const SKELETON = [undefined, undefined, HIDE, HIDE]

// BreadcrumbLink's look on a route-typed Link (the shared one is typed for any route).
const CRUMB = '-my-1.5 py-1.5 transition-colors hover:text-foreground'

const ROW_LINK =
  'flex w-full min-w-0 items-center gap-2 rounded-md text-left outline-none hover:text-primary focus-visible:ring-2 focus-visible:ring-ring/40'

function Listing({
  bucket,
  prefix,
  selected,
}: {
  bucket: string
  prefix: string
  selected: string | undefined
}) {
  const { t } = useI18n()
  const navigate = route.useNavigate()
  const pages = useCursorPages(PAGE)
  const list = useQuery({
    queryKey: keys.objects(bucket, prefix, pages.after ?? ''),
    queryFn: () => api.objects(bucket, { prefix, after: pages.after, limit: PAGE }),
    placeholderData: keepPreviousData,
  })

  const select = (key: string | undefined) => void navigate({ search: (s) => ({ ...s, key }) })
  const crumbs = prefixCrumbs(prefix)
  const page = list.data
  const empty = page && page.objects.length === 0 && page.prefixes.length === 0

  return (
    <div
      className={cn(
        'grid grid-cols-1 items-start gap-4',
        selected && 'xl:grid-cols-[minmax(0,1fr)_26rem]',
      )}
    >
      <SectionPanel
        title={t('objects.title')}
        subtitle={t('objects.subtitle')}
        bodyClassName="flex flex-col p-0"
        actions={
          <Button
            variant="outline"
            size="sm"
            onClick={() => void list.refetch()}
            disabled={list.isFetching}
          >
            <RefreshCw aria-hidden className={cn(list.isFetching && 'animate-spin')} />
            {t('common.refresh')}
          </Button>
        }
      >
        <Breadcrumb aria-label={t('objects.folder')} className="border-b border-border px-4 py-2.5">
          <BreadcrumbList>
            <BreadcrumbItem>
              {prefix === '' ? (
                <BreadcrumbPage>{bucket}</BreadcrumbPage>
              ) : (
                <Link to="/buckets/$bucket" params={{ bucket }} search={{}} className={CRUMB}>
                  {bucket}
                </Link>
              )}
            </BreadcrumbItem>
            {crumbs.map(([name, p]) => (
              <BreadcrumbItem key={p}>
                <BreadcrumbSeparator />
                {p === prefix ? (
                  <BreadcrumbPage>{name}</BreadcrumbPage>
                ) : (
                  <Link
                    to="/buckets/$bucket"
                    params={{ bucket }}
                    search={{ prefix: p }}
                    className={CRUMB}
                  >
                    {name}
                  </Link>
                )}
              </BreadcrumbItem>
            ))}
          </BreadcrumbList>
        </Breadcrumb>
        {list.isError ? (
          <ErrorState
            className="m-4"
            error={list.error}
            title={t('objects.loadFailed')}
            onRetry={() => void list.refetch()}
          />
        ) : empty ? (
          <EmptyState
            className="m-4"
            icon={<FolderOpen className="size-6" aria-hidden />}
            title={prefix ? t('objects.emptyFolder') : t('objects.emptyBucket')}
            description={t('objects.emptyDescription')}
          />
        ) : (
          <>
            <Table
              fixed
              scrollBody
              cols={COLS}
              colsNarrow={COLS_NARROW}
              aria-label={t('objects.title')}
            >
              <TableHeader>
                <TableRow>
                  <TableHead>{t('objects.name')}</TableHead>
                  <TableHead numeric>{t('objects.size')}</TableHead>
                  <TableHead className={HIDE}>{t('objects.modified')}</TableHead>
                  <TableHead className={HIDE}>{t('objects.storageClass')}</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {list.isPending && <TableSkeletonRows columns={SKELETON} />}
                {page?.prefixes.map((p) => (
                  <TableRow key={`p:${p}`} className="hover:bg-muted/40">
                    <TableCell>
                      <Link
                        to="/buckets/$bucket"
                        params={{ bucket }}
                        search={{ prefix: p }}
                        className={cn(ROW_LINK, 'font-medium')}
                      >
                        <Folder className="size-4 shrink-0 text-primary" aria-hidden />
                        <TableText value={p.slice(prefix.length)} />
                      </Link>
                    </TableCell>
                    <TableCell />
                    <TableCell className={HIDE} />
                    <TableCell className={HIDE} />
                  </TableRow>
                ))}
                {page?.objects.map((o) => (
                  <TableRow
                    key={`o:${o.key}`}
                    className={cn(
                      'hover:bg-muted/40',
                      o.key === selected && 'bg-primary/5 hover:bg-primary/10',
                    )}
                  >
                    <TableCell>
                      <button
                        type="button"
                        className={cn(ROW_LINK, o.key === selected && 'font-medium text-primary')}
                        onClick={() => select(o.key)}
                        aria-pressed={o.key === selected}
                      >
                        <File className="size-4 shrink-0 text-muted-foreground" aria-hidden />
                        <TableText value={o.key.slice(prefix.length) || o.key} />
                      </button>
                    </TableCell>
                    <TableCell className="text-right tabular-nums">
                      <Bytes value={o.size} />
                    </TableCell>
                    <TableCell className={cn(HIDE, 'text-muted-foreground')}>
                      <RelativeTime iso={o.lastModified} />
                    </TableCell>
                    <TableCell className={cn(HIDE, 'text-muted-foreground')}>
                      <TableText value={o.storageClass} />
                    </TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
            <TableCursorPagination
              page={pages.page}
              rows={(page?.objects.length ?? 0) + (page?.prefixes.length ?? 0)}
              nextCursor={list.isFetching ? null : page?.next}
              onPrev={pages.prev}
              onNext={pages.next}
            />
          </>
        )}
      </SectionPanel>
      {selected && (
        <ObjectPanel bucket={bucket} objectKey={selected} onClose={() => select(undefined)} />
      )}
    </div>
  )
}

const HEALTH_TONE: Record<string, NonNullable<BadgeProps['variant']>> = {
  healthy: 'success',
  unverified: 'secondary',
  corrupted: 'destructive',
  missing: 'destructive',
}

function ObjectPanel({
  bucket,
  objectKey,
  onClose,
}: {
  bucket: string
  objectKey: string
  onClose: () => void
}) {
  const { t } = useI18n()
  const detail = useQuery({
    queryKey: keys.object(bucket, objectKey),
    queryFn: () => api.object(bucket, objectKey),
  })
  return (
    <section aria-label={t('objects.object')} className="xl:sticky xl:top-6">
      <SectionPanel
        title={t('objects.object')}
        subtitle={<span className="break-all text-foreground">{objectKey}</span>}
        bodyClassName="flex flex-col gap-2"
        actions={
          <Button
            variant="ghost"
            size="sm"
            icon
            aria-label={t('objects.closeDetails')}
            onClick={onClose}
          >
            <X className="size-4" aria-hidden />
          </Button>
        }
      >
        <QueryView query={detail} skeleton={<DetailSkeleton />}>
          {(d) => <ObjectDetailView d={d} />}
        </QueryView>
      </SectionPanel>
    </section>
  )
}

const ATTRIBUTES = [
  'content_type',
  'content_encoding',
  'content_disposition',
  'content_language',
  'cache_control',
  'expires',
  'storage_class',
  'intent',
] as const

function SubHeading({ children, hint }: { children: React.ReactNode; hint?: string }) {
  return (
    <div className="mt-2 flex flex-col gap-0.5 border-t border-border pt-3">
      <h3 className="text-xs font-semibold tracking-wide text-muted-foreground uppercase">
        {children}
      </h3>
      {hint && <p className="text-xs text-muted-foreground">{hint}</p>}
    </div>
  )
}

export function ObjectDetailView({ d }: { d: ObjectDetail }) {
  const { t, rich, e } = useI18n()
  const attrs = d.attributes ?? {}
  const meta = Object.entries(attrs.user_metadata ?? {})
  return (
    <div className="flex flex-col gap-2">
      <Facts
        items={[
          [t('objects.version'), <Code key="v">{d.versionId}</Code>],
          [t('objects.size'), <Bytes key="s" value={d.size} />],
          [t('objects.etag'), <Code key="e">{d.etag}</Code>],
          [t('objects.modified'), <RelativeTime key="m" iso={d.lastModified} />],
          [
            t('objects.state'),
            <span key="st" className="inline-flex flex-wrap justify-end gap-1">
              {d.isLatest ? (
                <Badge variant="success">{t('objects.latest')}</Badge>
              ) : (
                <Badge variant="secondary">{t('objects.noncurrent')}</Badge>
              )}
              {d.deleteMarker && <Badge variant="warning">{t('objects.deleteMarker')}</Badge>}
            </span>,
          ],
          ...ATTRIBUTES.filter((k) => typeof attrs[k] === 'string').map((k): [string, string] => [
            t(`objects.attributes.${k}`),
            String(attrs[k]),
          ]),
        ]}
      />

      <SubHeading>{t('objects.metadata')}</SubHeading>
      {meta.length === 0 ? (
        <p className="text-xs text-muted-foreground">{t('objects.noMetadata')}</p>
      ) : (
        <Facts items={meta.map(([k, v]): [string, string] => [`x-amz-meta-${k}`, v])} />
      )}

      <SubHeading>{t('objects.tags')}</SubHeading>
      {d.tags.length === 0 ? (
        <p className="text-xs text-muted-foreground">{t('objects.noTags')}</p>
      ) : (
        <div className="flex flex-wrap gap-1.5">
          {d.tags.map((t) => (
            <Badge key={t.key} variant="outline">
              {t.key}={t.value}
            </Badge>
          ))}
        </div>
      )}

      <SubHeading hint={t('objects.segmentsHint')}>
        {t('objects.segments', { count: d.segments.length })}
      </SubHeading>
      {d.segments.length === 0 ? (
        <p className="text-xs text-muted-foreground">{t('objects.noData')}</p>
      ) : (
        <ul className="flex flex-col gap-2">
          {d.segments.map((s, i) => (
            <li key={`${s.blobId}:${i}`} className="flex flex-col gap-2 rounded-lg bg-muted/40 p-3">
              <div className="flex items-start justify-between gap-2">
                <Code className="text-[0.75rem]">{s.blobId}</Code>
                <span className="shrink-0 text-xs text-muted-foreground tabular-nums">
                  {formatBytes(s.size)}
                </span>
              </div>
              <div className="flex flex-wrap gap-1.5">
                <Badge variant="secondary">{s.format}</Badge>
                <Badge variant={s.encrypted ? 'info' : 'secondary'}>
                  {s.encrypted ? t('objects.encrypted') : t('objects.plaintext')}
                </Badge>
                <Badge variant={HEALTH_TONE[s.health] ?? 'secondary'}>
                  {e('health', s.health)}
                </Badge>
              </div>
              {s.locations.length > 0 ? (
                <ul className="flex flex-col gap-1 text-xs">
                  {s.locations.map((l) => (
                    <li key={l.location} className="flex flex-wrap items-center gap-1.5">
                      <Badge variant={l.state === 'ok' ? 'success' : 'destructive'}>
                        {e('locationState', l.state)}
                      </Badge>
                      <Code>{l.location}</Code>
                      {l.verifiedAt && (
                        <span className="text-muted-foreground">
                          {rich('objects.verified', { time: <RelativeTime iso={l.verifiedAt} /> })}
                        </span>
                      )}
                    </li>
                  ))}
                </ul>
              ) : (
                <p className="text-xs text-muted-foreground">{t('objects.localOnly')}</p>
              )}
            </li>
          ))}
        </ul>
      )}

      <SubHeading hint={t('objects.renditionsHint')}>
        {t('objects.renditions', { count: d.variants.length })}
      </SubHeading>
      {d.variants.length === 0 ? (
        <p className="text-xs text-muted-foreground">{t('objects.noRenditions')}</p>
      ) : (
        <ul className="flex flex-col divide-y divide-border text-sm">
          {d.variants.map((v) => (
            <li key={v.name} className="flex items-center justify-between gap-3 py-1.5">
              <span className="font-medium">{v.name}</span>
              <span className="text-right text-xs text-muted-foreground">
                {v.contentType} ·{' '}
                {v.width && v.height ? (
                  `${v.width}×${v.height}`
                ) : (
                  <None>{t('objects.noSize')}</None>
                )}{' '}
                · <Bytes value={v.size} />
              </span>
            </li>
          ))}
        </ul>
      )}
    </div>
  )
}

/** The skeleton of the object details: label/value rows. */
function DetailSkeleton() {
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
