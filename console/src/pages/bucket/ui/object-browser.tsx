import { useState, type MouseEvent } from 'react'
import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { Link, getRouteApi } from '@tanstack/react-router'
import { File, Folder, FolderOpen, RefreshCw } from 'lucide-react'
import { api, keys } from 'shared/api/endpoints'
import {
  Breadcrumb,
  BreadcrumbItem,
  BreadcrumbList,
  BreadcrumbPage,
  BreadcrumbSeparator,
  Button,
  Bytes,
  EmptyState,
  ErrorState,
  RelativeTime,
  SectionPanel,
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
} from 'shared/ui'
import { useI18n } from 'shared/i18n'
import { cn } from 'shared/lib/utils'
import { ObjectSheet } from './object-sheet'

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

/** A click on the row itself, not on the link or button inside it (which act on their own). */
const onRowItself = (event: MouseEvent) =>
  !(event.target as HTMLElement).closest('a,button,input,label')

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
  // The sheet keeps showing the last object while it slides out.
  const [shown, setShown] = useState(selected)
  if (selected && selected !== shown) setShown(selected)

  const select = (key: string | undefined) => void navigate({ search: (s) => ({ ...s, key }) })
  const openFolder = (p: string) => void navigate({ search: { prefix: p } })
  const crumbs = prefixCrumbs(prefix)
  const page = list.data
  const empty = page && page.objects.length === 0 && page.prefixes.length === 0

  return (
    <>
      <SectionPanel
        className="flex min-h-0 flex-1 flex-col"
        title={t('objects.title')}
        subtitle={t('objects.subtitle')}
        bodyClassName="flex min-h-0 flex-1 flex-col p-0"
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
              fill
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
                  <TableRow
                    key={`p:${p}`}
                    className="cursor-pointer hover:bg-muted/40"
                    onClick={(e) => onRowItself(e) && openFolder(p)}
                  >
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
                      'cursor-pointer hover:bg-muted/40',
                      o.key === selected && 'bg-primary/5 hover:bg-primary/10',
                    )}
                    onClick={(e) => onRowItself(e) && select(o.key)}
                  >
                    <TableCell>
                      {/* The row's keyboard handle: Enter or Space on it opens the details. */}
                      <button
                        type="button"
                        className={cn(ROW_LINK, o.key === selected && 'font-medium text-primary')}
                        onClick={() => select(o.key)}
                        aria-haspopup="dialog"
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
      <ObjectSheet
        bucket={bucket}
        objectKey={shown}
        open={!!selected}
        entry={page?.objects.find((o) => o.key === shown)}
        onClose={() => select(undefined)}
      />
    </>
  )
}
