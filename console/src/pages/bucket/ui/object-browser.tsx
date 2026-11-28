import { useState } from 'react'
import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { getRouteApi } from '@tanstack/react-router'
import { ChevronLeft, ChevronRight, File, Folder, FolderOpen, RefreshCw, X } from 'lucide-react'
import { api, keys } from 'shared/api/endpoints'
import type { ObjectDetail } from 'shared/api/types'
import { SectionPanel } from 'shared/ui/legacy/section-panel'
import { Badge, type BadgeVariant } from 'shared/ui/legacy/badge'
import { Button } from 'shared/ui/legacy/button'
import { EmptyState } from 'shared/ui/legacy/empty-state'
import {
  Table,
  TableBody,
  TableCell,
  TableContainer,
  TableHead,
  TableHeader,
  TableRow,
} from 'shared/ui/legacy/table'
import { QueryView } from 'shared/ui/legacy/query-state'
import { Bytes, Code, Facts, None, RelativeTime } from 'shared/ui/legacy/legacy-data'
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

const LINK =
  'rounded-md text-left outline-none hover:text-primary hover:underline underline-offset-4 focus-visible:ring-2 focus-visible:ring-ring/40'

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
  // Cursors of the pages before the current one ('' = first page).
  const [cursors, setCursors] = useState<string[]>([''])
  const after = cursors[cursors.length - 1] ?? ''
  const list = useQuery({
    queryKey: keys.objects(bucket, prefix, after),
    queryFn: () => api.objects(bucket, { prefix, after: after || undefined, limit: PAGE }),
    placeholderData: keepPreviousData,
  })

  const goPrefix = (p: string) =>
    void navigate({ search: { prefix: p || undefined, key: undefined } })
  const select = (key: string | undefined) => void navigate({ search: (s) => ({ ...s, key }) })

  return (
    <div
      className={cn(
        'grid grid-cols-1 items-start gap-4',
        selected && 'xl:grid-cols-[minmax(0,1fr)_26rem]',
      )}
    >
      <SectionPanel
        icon={<FolderOpen aria-hidden />}
        title={t('objects.title')}
        subtitle={t('objects.subtitle')}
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
        flush
      >
        <nav aria-label={t('objects.folder')} className="border-b border-border px-4 py-2.5">
          <ol className="flex flex-wrap items-center gap-1 text-sm">
            <li>
              <button
                type="button"
                className={cn(LINK, 'font-medium', prefix === '' && 'text-foreground')}
                onClick={() => goPrefix('')}
                aria-current={prefix === '' ? 'location' : undefined}
              >
                {bucket}
              </button>
            </li>
            {prefixCrumbs(prefix).map(([name, p]) => (
              <li key={p} className="flex items-center gap-1">
                <ChevronRight className="size-3.5 text-muted-foreground" aria-hidden />
                <button
                  type="button"
                  className={cn(
                    LINK,
                    p === prefix ? 'font-medium text-foreground' : 'text-muted-foreground',
                  )}
                  onClick={() => goPrefix(p)}
                  aria-current={p === prefix ? 'location' : undefined}
                >
                  {name}
                </button>
              </li>
            ))}
          </ol>
        </nav>
        <QueryView query={list} skeleton="table">
          {(page) =>
            page.objects.length === 0 && page.prefixes.length === 0 ? (
              <EmptyState
                className="m-4"
                icon={<FolderOpen />}
                title={prefix ? t('objects.emptyFolder') : t('objects.emptyBucket')}
                description={t('objects.emptyDescription')}
              />
            ) : (
              <>
                <TableContainer label={t('objects.title')}>
                  <Table>
                    <TableHeader>
                      <TableRow>
                        <TableHead>{t('objects.name')}</TableHead>
                        <TableHead numeric>{t('objects.size')}</TableHead>
                        <TableHead className="hidden sm:table-cell">
                          {t('objects.modified')}
                        </TableHead>
                        <TableHead className="hidden lg:table-cell">
                          {t('objects.storageClass')}
                        </TableHead>
                      </TableRow>
                    </TableHeader>
                    <TableBody>
                      {page.prefixes.map((p) => (
                        <TableRow key={`p:${p}`} className="hover:bg-muted/40">
                          <TableCell colSpan={4}>
                            <button
                              type="button"
                              className={cn(LINK, 'inline-flex items-center gap-2 font-medium')}
                              onClick={() => goPrefix(p)}
                            >
                              <Folder className="size-4 shrink-0 text-primary" aria-hidden />
                              {p.slice(prefix.length)}
                            </button>
                          </TableCell>
                        </TableRow>
                      ))}
                      {page.objects.map((o) => (
                        <TableRow
                          key={`o:${o.key}`}
                          className={cn(
                            'hover:bg-muted/40',
                            o.key === selected && 'bg-primary/5 hover:bg-primary/10',
                          )}
                        >
                          <TableCell className="max-w-0 min-w-40 sm:max-w-none">
                            <button
                              type="button"
                              className={cn(
                                LINK,
                                'inline-flex max-w-full items-center gap-2',
                                o.key === selected && 'font-medium text-primary',
                              )}
                              onClick={() => select(o.key)}
                              aria-pressed={o.key === selected}
                            >
                              <File className="size-4 shrink-0 text-muted-foreground" aria-hidden />
                              <span className="break-all">
                                {o.key.slice(prefix.length) || o.key}
                              </span>
                            </button>
                          </TableCell>
                          <TableCell numeric>
                            <Bytes value={o.size} />
                          </TableCell>
                          <TableCell className="hidden text-muted-foreground sm:table-cell">
                            <RelativeTime iso={o.lastModified} />
                          </TableCell>
                          <TableCell className="hidden text-muted-foreground lg:table-cell">
                            {o.storageClass}
                          </TableCell>
                        </TableRow>
                      ))}
                    </TableBody>
                  </Table>
                </TableContainer>
                <div className="flex items-center justify-between gap-2 border-t border-border px-4 py-2.5">
                  <Button
                    variant="outline"
                    size="sm"
                    disabled={cursors.length <= 1 || list.isFetching}
                    onClick={() => setCursors((c) => c.slice(0, -1))}
                  >
                    <ChevronLeft aria-hidden />
                    <span className="sr-only sm:not-sr-only">{t('common.previous')}</span>
                  </Button>
                  <span className="text-center text-xs text-muted-foreground">
                    {t('objects.page', { page: cursors.length })} ·{' '}
                    {t('objects.objectCount', { count: page.objects.length })}
                    {page.prefixes.length > 0 &&
                      `, ${t('objects.folderCount', { count: page.prefixes.length })}`}
                  </span>
                  <Button
                    variant="outline"
                    size="sm"
                    disabled={!page.next || list.isFetching}
                    onClick={() => page.next && setCursors((c) => [...c, page.next as string])}
                  >
                    <span className="sr-only sm:not-sr-only">{t('common.next')}</span>
                    <ChevronRight aria-hidden />
                  </Button>
                </div>
              </>
            )
          }
        </QueryView>
      </SectionPanel>
      {selected && (
        <ObjectPanel bucket={bucket} objectKey={selected} onClose={() => select(undefined)} />
      )}
    </div>
  )
}

const HEALTH_TONE: Record<string, BadgeVariant> = {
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
    <SectionPanel
      className="xl:sticky xl:top-6"
      actionsInline
      icon={<File aria-hidden />}
      title={t('objects.object')}
      subtitle={<span className="break-all text-foreground">{objectKey}</span>}
      actions={
        <Button
          variant="ghost"
          size="sm"
          icon
          aria-label={t('objects.closeDetails')}
          onClick={onClose}
        >
          <X aria-hidden />
        </Button>
      }
    >
      <QueryView query={detail} skeleton="facts">
        {(d) => <ObjectDetailView d={d} />}
      </QueryView>
    </SectionPanel>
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
