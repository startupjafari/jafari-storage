import { useState } from 'react';
import { keepPreviousData, useQuery } from '@tanstack/react-query';
import { getRouteApi } from '@tanstack/react-router';
import { ChevronLeft, ChevronRight, File, Folder, FolderOpen, RefreshCw, X } from 'lucide-react';
import { api, keys } from '../api/endpoints';
import type { ObjectDetail } from '../api/types';
import { SectionPanel } from '../components/ui/section-panel';
import { Badge, type BadgeVariant } from '../components/ui/badge';
import { Button } from '../components/ui/button';
import { EmptyState } from '../components/ui/empty-state';
import { Table, TableBody, TableCell, TableContainer, TableHead, TableHeader, TableRow } from '../components/ui/table';
import { QueryView } from '../components/states';
import { Bytes, Code, Facts, None, RelativeTime } from '../components/data';
import { formatBytes, plural } from '../lib/format';
import { cn } from '../lib/utils';

const route = getRouteApi('/buckets/$bucket');
const PAGE = 100;

/** Breadcrumb parts of a prefix: "a/b/" → [["a","a/"],["b","a/b/"]]. */
export function prefixCrumbs(prefix: string): [string, string][] {
  const parts = prefix.split('/').filter(Boolean);
  return parts.map((name, i) => [name, `${parts.slice(0, i + 1).join('/')}/`]);
}

export function ObjectBrowser({ bucket }: { bucket: string }) {
  const search = route.useSearch();
  const prefix = search.prefix ?? '';
  // Keyed on the prefix so paging restarts when navigating folders.
  return <Listing key={prefix} bucket={bucket} prefix={prefix} selected={search.key} />;
}

const LINK =
  'rounded-md text-left outline-none hover:text-primary hover:underline underline-offset-4 focus-visible:ring-2 focus-visible:ring-ring/40';

function Listing({ bucket, prefix, selected }: { bucket: string; prefix: string; selected: string | undefined }) {
  const navigate = route.useNavigate();
  // Cursors of the pages before the current one ('' = first page).
  const [cursors, setCursors] = useState<string[]>(['']);
  const after = cursors[cursors.length - 1] ?? '';
  const list = useQuery({
    queryKey: keys.objects(bucket, prefix, after),
    queryFn: () => api.objects(bucket, { prefix, after: after || undefined, limit: PAGE }),
    placeholderData: keepPreviousData,
  });

  const goPrefix = (p: string) => void navigate({ search: { prefix: p || undefined, key: undefined } });
  const select = (key: string | undefined) => void navigate({ search: (s) => ({ ...s, key }) });

  return (
    <div className={cn('grid grid-cols-1 items-start gap-4', selected && 'xl:grid-cols-[minmax(0,1fr)_26rem]')}>
      <SectionPanel
        icon={<FolderOpen aria-hidden />}
        title="Objects"
        subtitle="Folders are key prefixes ending in “/”. Select an object to see its metadata and where its data is kept."
        actions={
          <Button variant="outline" size="sm" onClick={() => void list.refetch()} disabled={list.isFetching}>
            <RefreshCw aria-hidden className={cn(list.isFetching && 'animate-spin')} />
            Refresh
          </Button>
        }
        flush
      >
        <nav aria-label="Folder" className="border-b border-border px-4 py-2.5">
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
                  className={cn(LINK, p === prefix ? 'font-medium text-foreground' : 'text-muted-foreground')}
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
                title={prefix ? 'This folder is empty' : 'This bucket is empty'}
                description="Upload objects with any S3 client; they appear here."
              />
            ) : (
              <>
                <TableContainer label="Objects">
                  <Table>
                    <TableHeader>
                      <TableRow>
                        <TableHead>Name</TableHead>
                        <TableHead numeric>Size</TableHead>
                        <TableHead className="hidden sm:table-cell">Modified</TableHead>
                        <TableHead className="hidden lg:table-cell">Class</TableHead>
                      </TableRow>
                    </TableHeader>
                    <TableBody>
                      {page.prefixes.map((p) => (
                        <TableRow key={`p:${p}`} className="hover:bg-muted/40">
                          <TableCell colSpan={4}>
                            <button type="button" className={cn(LINK, 'inline-flex items-center gap-2 font-medium')} onClick={() => goPrefix(p)}>
                              <Folder className="size-4 shrink-0 text-primary" aria-hidden />
                              {p.slice(prefix.length)}
                            </button>
                          </TableCell>
                        </TableRow>
                      ))}
                      {page.objects.map((o) => (
                        <TableRow
                          key={`o:${o.key}`}
                          className={cn('hover:bg-muted/40', o.key === selected && 'bg-primary/5 hover:bg-primary/10')}
                        >
                          <TableCell className="max-w-0 min-w-40 sm:max-w-none">
                            <button
                              type="button"
                              className={cn(LINK, 'inline-flex max-w-full items-center gap-2', o.key === selected && 'font-medium text-primary')}
                              onClick={() => select(o.key)}
                              aria-pressed={o.key === selected}
                            >
                              <File className="size-4 shrink-0 text-muted-foreground" aria-hidden />
                              <span className="break-all">{o.key.slice(prefix.length) || o.key}</span>
                            </button>
                          </TableCell>
                          <TableCell numeric>
                            <Bytes value={o.size} />
                          </TableCell>
                          <TableCell className="hidden text-muted-foreground sm:table-cell">
                            <RelativeTime iso={o.lastModified} />
                          </TableCell>
                          <TableCell className="hidden text-muted-foreground lg:table-cell">{o.storageClass}</TableCell>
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
                    Previous
                  </Button>
                  <span className="text-center text-xs text-muted-foreground">
                    Page {cursors.length} · {plural(page.objects.length, 'object')}
                    {page.prefixes.length > 0 && `, ${plural(page.prefixes.length, 'folder')}`}
                  </span>
                  <Button
                    variant="outline"
                    size="sm"
                    disabled={!page.next || list.isFetching}
                    onClick={() => page.next && setCursors((c) => [...c, page.next as string])}
                  >
                    Next
                    <ChevronRight aria-hidden />
                  </Button>
                </div>
              </>
            )
          }
        </QueryView>
      </SectionPanel>
      {selected && <ObjectPanel bucket={bucket} objectKey={selected} onClose={() => select(undefined)} />}
    </div>
  );
}

const HEALTH_TONE: Record<string, BadgeVariant> = {
  healthy: 'success',
  unverified: 'secondary',
  corrupted: 'destructive',
  missing: 'destructive',
};

function ObjectPanel({ bucket, objectKey, onClose }: { bucket: string; objectKey: string; onClose: () => void }) {
  const detail = useQuery({ queryKey: keys.object(bucket, objectKey), queryFn: () => api.object(bucket, objectKey) });
  return (
    <SectionPanel
      className="xl:sticky xl:top-6"
      actionsInline
      icon={<File aria-hidden />}
      title="Object"
      subtitle={<span className="break-all text-foreground">{objectKey}</span>}
      actions={
        <Button variant="ghost" size="sm" icon aria-label="Close object details" onClick={onClose}>
          <X aria-hidden />
        </Button>
      }
    >
      <QueryView query={detail} skeleton="facts">
        {(d) => <ObjectDetailView d={d} />}
      </QueryView>
    </SectionPanel>
  );
}

const ATTRIBUTE_LABELS: [string, string][] = [
  ['content_type', 'Content type'],
  ['content_encoding', 'Content encoding'],
  ['content_disposition', 'Content disposition'],
  ['content_language', 'Content language'],
  ['cache_control', 'Cache control'],
  ['expires', 'Expires'],
  ['storage_class', 'Storage class'],
  ['intent', 'Intent'],
];

function SubHeading({ children, hint }: { children: React.ReactNode; hint?: string }) {
  return (
    <div className="mt-2 flex flex-col gap-0.5 border-t border-border pt-3">
      <h3 className="text-xs font-semibold tracking-wide text-muted-foreground uppercase">{children}</h3>
      {hint && <p className="text-xs text-muted-foreground">{hint}</p>}
    </div>
  );
}

export function ObjectDetailView({ d }: { d: ObjectDetail }) {
  const attrs = d.attributes ?? {};
  const meta = Object.entries(attrs.user_metadata ?? {});
  return (
    <div className="flex flex-col gap-2">
      <Facts
        items={[
          ['Version', <Code key="v">{d.versionId}</Code>],
          ['Size', <Bytes key="s" value={d.size} />],
          ['ETag', <Code key="e">{d.etag}</Code>],
          ['Modified', <RelativeTime key="m" iso={d.lastModified} />],
          [
            'State',
            <span key="st" className="inline-flex flex-wrap justify-end gap-1">
              {d.isLatest ? <Badge variant="success">latest</Badge> : <Badge variant="secondary">noncurrent</Badge>}
              {d.deleteMarker && <Badge variant="warning">delete marker</Badge>}
            </span>,
          ],
          ...ATTRIBUTE_LABELS.filter(([k]) => typeof attrs[k] === 'string').map(
            ([k, label]): [string, string] => [label, String(attrs[k])],
          ),
        ]}
      />

      <SubHeading>Metadata</SubHeading>
      {meta.length === 0 ? (
        <p className="text-xs text-muted-foreground">No user metadata.</p>
      ) : (
        <Facts items={meta.map(([k, v]): [string, string] => [`x-amz-meta-${k}`, v])} />
      )}

      <SubHeading>Tags</SubHeading>
      {d.tags.length === 0 ? (
        <p className="text-xs text-muted-foreground">No tags.</p>
      ) : (
        <div className="flex flex-wrap gap-1.5">
          {d.tags.map((t) => (
            <Badge key={t.key} variant="outline">
              {t.key}={t.value}
            </Badge>
          ))}
        </div>
      )}

      <SubHeading hint="The stored pieces of this object's data and every place a copy of each piece is kept.">
        Segments ({d.segments.length})
      </SubHeading>
      {d.segments.length === 0 ? (
        <p className="text-xs text-muted-foreground">No data (empty object or delete marker).</p>
      ) : (
        <ul className="flex flex-col gap-2">
          {d.segments.map((s, i) => (
            <li key={`${s.blobId}:${i}`} className="flex flex-col gap-2 rounded-lg bg-muted/40 p-3">
              <div className="flex items-start justify-between gap-2">
                <Code className="text-[0.75rem]">{s.blobId}</Code>
                <span className="shrink-0 text-xs text-muted-foreground tabular-nums">{formatBytes(s.size)}</span>
              </div>
              <div className="flex flex-wrap gap-1.5">
                <Badge variant="secondary">{s.format}</Badge>
                <Badge variant={s.encrypted ? 'info' : 'secondary'}>{s.encrypted ? 'encrypted' : 'plaintext'}</Badge>
                <Badge variant={HEALTH_TONE[s.health] ?? 'secondary'}>{s.health}</Badge>
              </div>
              {s.locations.length > 0 ? (
                <ul className="flex flex-col gap-1 text-xs">
                  {s.locations.map((l) => (
                    <li key={l.location} className="flex flex-wrap items-center gap-1.5">
                      <Badge variant={l.state === 'ok' ? 'success' : 'destructive'}>{l.state}</Badge>
                      <Code>{l.location}</Code>
                      {l.verifiedAt && (
                        <span className="text-muted-foreground">
                          verified <RelativeTime iso={l.verifiedAt} />
                        </span>
                      )}
                    </li>
                  ))}
                </ul>
              ) : (
                <p className="text-xs text-muted-foreground">Local copy only (no placement records).</p>
              )}
            </li>
          ))}
        </ul>
      )}

      <SubHeading hint="Derived versions made by the object's intent, such as thumbnails.">
        Renditions ({d.variants.length})
      </SubHeading>
      {d.variants.length === 0 ? (
        <p className="text-xs text-muted-foreground">No renditions.</p>
      ) : (
        <ul className="flex flex-col divide-y divide-border text-sm">
          {d.variants.map((v) => (
            <li key={v.name} className="flex items-center justify-between gap-3 py-1.5">
              <span className="font-medium">{v.name}</span>
              <span className="text-right text-xs text-muted-foreground">
                {v.contentType} · {v.width && v.height ? `${v.width}×${v.height}` : <None>no size</None>} ·{' '}
                <Bytes value={v.size} />
              </span>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
