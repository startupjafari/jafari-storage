import { useState } from 'react';
import { keepPreviousData, useQuery } from '@tanstack/react-query';
import { getRouteApi } from '@tanstack/react-router';
import { api, keys } from '../api/endpoints';
import type { ObjectDetail } from '../api/types';
import { Badge, Bytes, Card, Empty, Facts, QueryView, RelativeTime, TableWrap, type Tone } from '../components/ui';
import { formatBytes, plural } from '../lib/format';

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
    <div className={`browser${selected ? ' with-detail' : ''}`}>
      <Card
        title="Objects"
        className="browser-list"
        actions={
          <button type="button" className="button button-small" onClick={() => void list.refetch()} disabled={list.isFetching}>
            {list.isFetching ? 'Refreshing…' : 'Refresh'}
          </button>
        }
      >
        <nav className="crumbs" aria-label="Folder">
          <ol>
            <li>
              <button type="button" className="link" onClick={() => goPrefix('')} aria-current={prefix === '' ? 'location' : undefined}>
                {bucket}
              </button>
            </li>
            {prefixCrumbs(prefix).map(([name, p]) => (
              <li key={p}>
                <button type="button" className="link" onClick={() => goPrefix(p)} aria-current={p === prefix ? 'location' : undefined}>
                  {name}
                </button>
              </li>
            ))}
          </ol>
        </nav>
        <QueryView query={list}>
          {(page) =>
            page.objects.length === 0 && page.prefixes.length === 0 ? (
              <Empty>{prefix ? 'This folder is empty.' : 'This bucket is empty.'}</Empty>
            ) : (
              <>
                <TableWrap label="Objects">
                  <table className="table-hover">
                    <thead>
                      <tr>
                        <th scope="col">Name</th>
                        <th scope="col" className="num">
                          Size
                        </th>
                        <th scope="col" className="hide-sm">
                          Modified
                        </th>
                        <th scope="col" className="hide-sm">
                          Class
                        </th>
                      </tr>
                    </thead>
                    <tbody>
                      {page.prefixes.map((p) => (
                        <tr key={`p:${p}`}>
                          <td colSpan={4}>
                            <button type="button" className="link folder" onClick={() => goPrefix(p)}>
                              <span aria-hidden="true">📁 </span>
                              {p.slice(prefix.length)}
                            </button>
                          </td>
                        </tr>
                      ))}
                      {page.objects.map((o) => (
                        <tr key={`o:${o.key}`} className={o.key === selected ? 'selected' : undefined}>
                          <td className="break">
                            <button
                              type="button"
                              className="link"
                              onClick={() => select(o.key)}
                              aria-pressed={o.key === selected}
                            >
                              {o.key.slice(prefix.length) || o.key}
                            </button>
                          </td>
                          <td className="num">
                            <Bytes value={o.size} />
                          </td>
                          <td className="hide-sm">
                            <RelativeTime iso={o.lastModified} />
                          </td>
                          <td className="hide-sm">{o.storageClass}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </TableWrap>
                <div className="pager">
                  <button
                    type="button"
                    className="button button-small"
                    disabled={cursors.length <= 1 || list.isFetching}
                    onClick={() => setCursors((c) => c.slice(0, -1))}
                  >
                    ← Previous
                  </button>
                  <span className="muted small">
                    Page {cursors.length} · {plural(page.objects.length, 'object')}
                    {page.prefixes.length > 0 && `, ${plural(page.prefixes.length, 'folder')}`}
                  </span>
                  <button
                    type="button"
                    className="button button-small"
                    disabled={!page.next || list.isFetching}
                    onClick={() => page.next && setCursors((c) => [...c, page.next as string])}
                  >
                    Next →
                  </button>
                </div>
              </>
            )
          }
        </QueryView>
      </Card>
      {selected && <ObjectPanel bucket={bucket} objectKey={selected} onClose={() => select(undefined)} />}
    </div>
  );
}

const HEALTH_TONE: Record<string, Tone> = {
  healthy: 'good',
  unverified: 'neutral',
  corrupted: 'bad',
  missing: 'bad',
};

function ObjectPanel({ bucket, objectKey, onClose }: { bucket: string; objectKey: string; onClose: () => void }) {
  const detail = useQuery({ queryKey: keys.object(bucket, objectKey), queryFn: () => api.object(bucket, objectKey) });
  return (
    <Card
      title="Object"
      className="browser-detail"
      actions={
        <button type="button" className="icon-button" aria-label="Close object details" onClick={onClose}>
          ×
        </button>
      }
    >
      <p className="break strong">{objectKey}</p>
      <QueryView query={detail}>{(d) => <ObjectDetailView d={d} />}</QueryView>
    </Card>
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

export function ObjectDetailView({ d }: { d: ObjectDetail }) {
  const attrs = d.attributes ?? {};
  const meta = Object.entries(attrs.user_metadata ?? {});
  return (
    <div className="object-detail">
      <Facts
        items={[
          ['Version', <code key="v">{d.versionId}</code>],
          ['Size', <Bytes key="s" value={d.size} />],
          ['ETag', <code key="e">{d.etag}</code>],
          ['Modified', <RelativeTime key="m" iso={d.lastModified} />],
          [
            'State',
            <span key="st">
              {d.isLatest ? <Badge tone="good">latest</Badge> : <Badge>noncurrent</Badge>}{' '}
              {d.deleteMarker && <Badge tone="warn">delete marker</Badge>}
            </span>,
          ],
          ...ATTRIBUTE_LABELS.filter(([k]) => typeof attrs[k] === 'string').map(
            ([k, label]): [string, string] => [label, String(attrs[k])],
          ),
        ]}
      />

      <h3>Metadata</h3>
      {meta.length === 0 ? (
        <p className="muted small">No user metadata.</p>
      ) : (
        <Facts items={meta.map(([k, v]): [string, string] => [`x-amz-meta-${k}`, v])} />
      )}

      <h3>Tags</h3>
      {d.tags.length === 0 ? (
        <p className="muted small">No tags.</p>
      ) : (
        <div className="chips">
          {d.tags.map((t) => (
            <Badge key={t.key}>
              {t.key}={t.value}
            </Badge>
          ))}
        </div>
      )}

      <h3>Segments ({d.segments.length})</h3>
      {d.segments.length === 0 ? (
        <p className="muted small">No data (empty object or delete marker).</p>
      ) : (
        <ul className="segments">
          {d.segments.map((s, i) => (
            <li key={`${s.blobId}:${i}`} className="segment">
              <div className="row-between">
                <code className="break">{s.blobId}</code>
                <span>{formatBytes(s.size)}</span>
              </div>
              <div className="chips">
                <Badge>{s.format}</Badge>
                <Badge tone={s.encrypted ? 'info' : 'neutral'}>{s.encrypted ? 'encrypted' : 'plaintext'}</Badge>
                <Badge tone={HEALTH_TONE[s.health] ?? 'neutral'}>{s.health}</Badge>
              </div>
              {s.locations.length > 0 ? (
                <ul className="list-plain small">
                  {s.locations.map((l) => (
                    <li key={l.location}>
                      <Badge tone={l.state === 'ok' ? 'good' : 'bad'}>{l.state}</Badge> <code>{l.location}</code>
                      {l.verifiedAt && (
                        <span className="muted">
                          {' '}
                          verified <RelativeTime iso={l.verifiedAt} />
                        </span>
                      )}
                    </li>
                  ))}
                </ul>
              ) : (
                <p className="muted small">Local copy only (no placement records).</p>
              )}
            </li>
          ))}
        </ul>
      )}

      <h3>Renditions ({d.variants.length})</h3>
      {d.variants.length === 0 ? (
        <p className="muted small">No renditions.</p>
      ) : (
        <TableWrap label="Renditions">
          <table>
            <thead>
              <tr>
                <th scope="col">Name</th>
                <th scope="col">Type</th>
                <th scope="col">Size</th>
                <th scope="col" className="num">
                  Bytes
                </th>
              </tr>
            </thead>
            <tbody>
              {d.variants.map((v) => (
                <tr key={v.name}>
                  <td>{v.name}</td>
                  <td>{v.contentType}</td>
                  <td>{v.width && v.height ? `${v.width}×${v.height}` : '—'}</td>
                  <td className="num">
                    <Bytes value={v.size} />
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </TableWrap>
      )}
    </div>
  );
}
