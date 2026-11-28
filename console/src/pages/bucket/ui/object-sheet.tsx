import { useRef, useState, type ReactNode } from 'react'
import { useQuery } from '@tanstack/react-query'
import { File, X } from 'lucide-react'
import { api, keys } from 'shared/api/endpoints'
import type { ObjectDetail, ObjectEntry } from 'shared/api/types'
import {
  Badge,
  Button,
  Bytes,
  Code,
  CopyButton,
  ErrorState,
  Facts,
  None,
  RelativeTime,
  Sheet,
  SheetClose,
  SheetContent,
  SheetDescription,
  SheetTitle,
  Skeleton,
  Tabs,
  TabsContent,
  TabsList,
  TabsTrigger,
  type BadgeProps,
} from 'shared/ui'
import { formatBytes } from 'shared/lib/format'
import { useMediaQuery } from 'shared/lib/use-media-query'
import { useI18n } from 'shared/i18n'
import { cn } from 'shared/lib/utils'

// The object's details: a Sheet over the browser (StudentHub's drawer: from the right from
// `lg`, a bottom sheet below it), so the table keeps the page's full width and height. The
// header says which object it is; the details are split into tabs instead of one tall column.

type DetailTab = 'overview' | 'metadata' | 'storage' | 'renditions'

const WIDE = '(min-width: 64rem)'

export function ObjectSheet({
  bucket,
  objectKey,
  open,
  entry,
  onClose,
}: {
  bucket: string
  /** The object shown; kept while the sheet slides out after `open` turns false. */
  objectKey: string | undefined
  open: boolean
  /** The object's row in the listing, when it is on the current page. */
  entry: ObjectEntry | undefined
  onClose: () => void
}) {
  const wide = useMediaQuery(WIDE)
  const content = useRef<HTMLDivElement>(null)
  return (
    <Sheet open={open} onOpenChange={(next) => !next && onClose()}>
      <SheetContent
        side={wide ? 'right' : 'bottom'}
        hideClose
        // Focus lands on the sheet itself, not on its first button (a ring on "Copy key"
        // would read as the suggested action); Tab moves on from there.
        ref={content}
        onOpenAutoFocus={(event) => {
          event.preventDefault()
          content.current?.focus()
        }}
        className={cn(
          'gap-0 overflow-hidden p-0 outline-none',
          wide ? 'max-w-xl' : 'h-[88dvh] pt-2 pb-[env(safe-area-inset-bottom)]',
        )}
      >
        {objectKey && (
          <ObjectSheetBody key={objectKey} bucket={bucket} objectKey={objectKey} entry={entry} />
        )}
      </SheetContent>
    </Sheet>
  )
}

function ObjectSheetBody({
  bucket,
  objectKey,
  entry,
}: {
  bucket: string
  objectKey: string
  entry: ObjectEntry | undefined
}) {
  const { t } = useI18n()
  const [tab, setTab] = useState<DetailTab>('overview')
  const detail = useQuery({
    queryKey: keys.object(bucket, objectKey),
    queryFn: () => api.object(bucket, objectKey),
  })
  const d = detail.data
  const name = objectKey.split('/').filter(Boolean).pop() ?? objectKey
  const size = d?.size ?? entry?.size
  const modified = d?.lastModified ?? entry?.lastModified
  const storageClass = d?.attributes?.storage_class ?? entry?.storageClass

  return (
    <>
      <div className="flex flex-col gap-3 border-b border-border px-5 pt-4 pb-3">
        <div className="flex items-start gap-3">
          <span className="flex size-10 shrink-0 items-center justify-center rounded-lg bg-primary/10 text-primary">
            <File className="size-5" aria-hidden />
          </span>
          <div className="flex min-w-0 flex-1 flex-col gap-0.5">
            <SheetTitle className="truncate text-base leading-tight" title={name}>
              {name}
            </SheetTitle>
            <SheetDescription className="font-mono text-xs break-all">{objectKey}</SheetDescription>
          </div>
          <SheetClose asChild>
            <Button
              variant="ghost"
              size="sm"
              icon
              className="-mr-1.5 shrink-0"
              aria-label={t('objects.closeDetails')}
            >
              <X className="size-4" aria-hidden />
            </Button>
          </SheetClose>
        </div>
        <div className="flex flex-wrap items-center gap-x-2.5 gap-y-2 text-xs text-muted-foreground">
          {size !== undefined && <Bytes value={size} />}
          {storageClass && <Badge variant="secondary">{storageClass}</Badge>}
          {modified && <RelativeTime iso={modified} />}
          <span className="ml-auto">
            <CopyButton text={objectKey} label={t('objects.copyKey')} />
          </span>
        </div>
      </div>
      {detail.isPending ? (
        <div className="px-5 py-4">
          <DetailSkeleton />
        </div>
      ) : detail.isError ? (
        <ErrorState
          className="p-5"
          error={detail.error}
          title={t('objects.detailFailed')}
          onRetry={() => void detail.refetch()}
        />
      ) : (
        <Tabs
          value={tab}
          onValueChange={(v) => setTab(v as DetailTab)}
          className="flex min-h-0 flex-1 flex-col"
        >
          <div className="px-5 pt-3">
            <TabsList aria-label={t('objects.detailSections')} className="w-full sm:w-full">
              <TabsTrigger value="overview">{t('objects.tabs.overview')}</TabsTrigger>
              <TabsTrigger value="metadata">
                {t('objects.tabs.metadata')}
                <Count value={metaCount(detail.data)} />
              </TabsTrigger>
              <TabsTrigger value="storage">
                {t('objects.tabs.storage')}
                <Count value={detail.data.segments.length} />
              </TabsTrigger>
              <TabsTrigger value="renditions">
                {t('objects.tabs.renditions')}
                <Count value={detail.data.variants.length} />
              </TabsTrigger>
            </TabsList>
          </div>
          <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-5 pb-5">
            <TabsContent value="overview">
              <OverviewTab d={detail.data} />
            </TabsContent>
            <TabsContent value="metadata">
              <MetadataTab d={detail.data} />
            </TabsContent>
            <TabsContent value="storage">
              <StorageTab d={detail.data} />
            </TabsContent>
            <TabsContent value="renditions">
              <RenditionsTab d={detail.data} />
            </TabsContent>
          </div>
        </Tabs>
      )}
    </>
  )
}

/** User metadata entries and tags: the count on the "Metadata & tags" tab. */
const metaCount = (d: ObjectDetail): number =>
  Object.keys(d.attributes?.user_metadata ?? {}).length + d.tags.length

/** A count after a tab's label; none for zero. */
function Count({ value }: { value: number }) {
  if (!value) return null
  return (
    <span className="rounded-full bg-foreground/10 px-1.5 text-[0.6875rem] font-semibold text-muted-foreground tabular-nums">
      {value}
    </span>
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

const HEALTH_TONE: Record<string, NonNullable<BadgeProps['variant']>> = {
  healthy: 'success',
  unverified: 'secondary',
  corrupted: 'destructive',
  missing: 'destructive',
}

/** A titled group inside a tab. */
function Group({ title, hint, children }: { title: string; hint?: string; children: ReactNode }) {
  return (
    <section className="flex flex-col gap-2">
      <div className="flex flex-col gap-0.5">
        <h3 className="text-xs font-semibold tracking-wide text-muted-foreground uppercase">
          {title}
        </h3>
        {hint && <p className="text-xs text-muted-foreground">{hint}</p>}
      </div>
      {children}
    </section>
  )
}

function OverviewTab({ d }: { d: ObjectDetail }) {
  const { t } = useI18n()
  const attrs = d.attributes ?? {}
  return (
    <Facts
      className="text-sm"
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
  )
}

function MetadataTab({ d }: { d: ObjectDetail }) {
  const { t } = useI18n()
  const meta = Object.entries(d.attributes?.user_metadata ?? {})
  return (
    <div className="flex flex-col gap-5">
      <Group title={t('objects.metadata')}>
        {meta.length === 0 ? (
          <p className="text-sm text-muted-foreground">{t('objects.noMetadata')}</p>
        ) : (
          <Facts
            className="text-sm"
            items={meta.map(([k, v]): [string, string] => [`x-amz-meta-${k}`, v])}
          />
        )}
      </Group>
      <Group title={t('objects.tags')}>
        {d.tags.length === 0 ? (
          <p className="text-sm text-muted-foreground">{t('objects.noTags')}</p>
        ) : (
          <div className="flex flex-wrap gap-1.5">
            {d.tags.map((tag) => (
              <Badge key={tag.key} variant="outline">
                {tag.key}={tag.value}
              </Badge>
            ))}
          </div>
        )}
      </Group>
    </div>
  )
}

function StorageTab({ d }: { d: ObjectDetail }) {
  const { t, rich, e } = useI18n()
  return (
    <Group
      title={t('objects.segments', { count: d.segments.length })}
      hint={t('objects.segmentsHint')}
    >
      {d.segments.length === 0 ? (
        <p className="text-sm text-muted-foreground">{t('objects.noData')}</p>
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
    </Group>
  )
}

function RenditionsTab({ d }: { d: ObjectDetail }) {
  const { t } = useI18n()
  return (
    <Group
      title={t('objects.renditions', { count: d.variants.length })}
      hint={t('objects.renditionsHint')}
    >
      {d.variants.length === 0 ? (
        <p className="text-sm text-muted-foreground">{t('objects.noRenditions')}</p>
      ) : (
        <ul className="flex flex-col divide-y divide-border text-sm">
          {d.variants.map((v) => (
            <li key={v.name} className="flex items-center justify-between gap-3 py-2">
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
    </Group>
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
