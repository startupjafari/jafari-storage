import { useEffect, useId, useRef, useState } from 'react'
import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { FileSearch, RotateCcw, ScrollText, Search } from 'lucide-react'
import { api, keys } from 'shared/api/endpoints'
import type { AuditEvent, AuditOutcome } from 'shared/api/types'
import { formatDateTime } from 'shared/lib/format'
import { cn } from 'shared/lib/utils'
import { useI18n } from 'shared/i18n'
import {
  Badge,
  Button,
  Card,
  Code,
  EmptyState,
  ErrorState,
  Facts,
  Hint,
  Input,
  JsonBlock,
  Modal,
  PageHeader,
  RelativeTime,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
  Table,
  TableBody,
  TableCell,
  TableCursorPagination,
  TableHead,
  TableHeader,
  TableRow,
  TableSkeletonRows,
  TableText,
  Tooltip,
  TooltipContent,
  TooltipTrigger,
  useCursorPages,
  type BadgeProps,
} from 'shared/ui'

/** Actions recorded by the server (storage_core::audit::actions). */
export const AUDIT_ACTIONS = [
  'access-key.',
  'access-key.create',
  'access-key.enable',
  'access-key.disable',
  'access-key.delete',
  'bucket.',
  'bucket.create',
  'bucket.delete',
  'bucket.versioning.put',
  'bucket.cors.put',
  'bucket.cors.delete',
  'bucket.policy.put',
  'bucket.policy.delete',
  'bucket.lifecycle.put',
  'bucket.lifecycle.delete',
  'bucket.residency.put',
  'bucket.residency.delete',
  'lifecycle.run',
  'integrity.damage',
  'quota.put',
  'quota.delete',
  'intent.policy.put',
  'encryption.kek.rotate',
  'cluster.node.state',
  'backend.create',
  'backend.update',
  'backend.delete',
  'migration.start',
  'migration.control',
  'cache.purge',
  'search.reindex',
  'rbac.role.create',
  'rbac.role.update',
  'rbac.role.delete',
  'rbac.binding.create',
  'rbac.binding.delete',
  'admin.session.create',
  'admin.user.',
  'admin.user.create',
  'admin.user.update',
  'admin.user.delete',
  'admin.user.password',
  'account.update',
  'account.password',
  'sts.session.create',
  'sts.session.revoke',
  's3.auth',
  's3.access',
  'sts.auth',
  'sts.access',
  'admin.auth',
  'admin.access',
]

const WINDOWS = [
  { value: 'all', seconds: null },
  { value: '1h', seconds: 3600 },
  { value: '24h', seconds: 86400 },
  { value: '7d', seconds: 7 * 86400 },
  { value: '30d', seconds: 30 * 86400 },
] as const

type Window = (typeof WINDOWS)[number]['value']

const OUTCOMES: AuditOutcome[] = ['success', 'failure', 'denied']
/** "Any outcome": Radix items cannot have an empty value. */
const ANY = 'any'
const OUTCOME_TONE: Record<AuditOutcome, BadgeProps['variant']> = {
  success: 'success',
  failure: 'destructive',
  denied: 'warning',
}
const PAGE_SIZES = [20, 50, 100] as const
/** A filter select: as wide as its value (never cut), from the width StudentHub gives one. */
const FILTER = 'w-auto min-w-40 max-w-full'
const DEBOUNCE_MS = 250
const DEFAULT_WINDOW: Window = '24h'

// When · action · outcome · actor · resource · details. On a phone: when, action, outcome.
const COLS = ['14%', '24%', '13%', '21%', 'calc(28% - 3.5rem)', '3.5rem'] as const
const COLS_NARROW = ['24%', 'calc(46% - 3.5rem)', '30%', '0', '0', '3.5rem'] as const
const HIDE = { actor: 'hidden md:table-cell', resource: 'hidden md:table-cell' } as const
const SKELETON_COLS = [undefined, undefined, undefined, HIDE.actor, HIDE.resource, undefined]

function since(window: Window, now: number): string | undefined {
  const w = WINDOWS.find((x) => x.value === window)
  return w?.seconds ? new Date(now - w.seconds * 1000).toISOString() : undefined
}

/** A text filter applied a moment after typing stops, so each keystroke is not a request. */
function useDebounced(value: string, onSettle: () => void): string {
  const [settled, setSettled] = useState(value)
  const settle = useRef(onSettle)
  settle.current = onSettle
  useEffect(() => {
    const next = value.trim()
    if (next === settled) return
    const timer = setTimeout(() => {
      setSettled(next)
      settle.current()
    }, DEBOUNCE_MS)
    return () => clearTimeout(timer)
  }, [value, settled])
  return settled
}

export function AuditPage() {
  const { t, rich, e } = useI18n()
  const pages = useCursorPages(PAGE_SIZES[1])
  const [action, setAction] = useState('')
  const [actorId, setActorId] = useState('')
  const [outcome, setOutcome] = useState<AuditOutcome | ''>('')
  const [timeWindow, setTimeWindow] = useState<Window>(DEFAULT_WINDOW)
  // The moment the time window is anchored: changing a filter moves it to now.
  const [at, setAt] = useState(() => Date.now())
  const [open, setOpen] = useState<AuditEvent | null>(null)
  const listId = useId()
  const restart = pages.reset
  const actionQ = useDebounced(action, restart)
  const actorQ = useDebounced(actorId, restart)
  const filtered = Boolean(actionQ || actorQ || outcome || timeWindow !== DEFAULT_WINDOW)

  const params = {
    action: actionQ || undefined,
    actorId: actorQ || undefined,
    outcome: outcome || undefined,
    since: since(timeWindow, at),
    limit: pages.limit,
    before: pages.after === undefined ? undefined : Number(pages.after),
  }
  const audit = useQuery({
    queryKey: keys.audit(params),
    queryFn: () => api.audit(params),
    placeholderData: keepPreviousData,
  })
  const events = audit.data?.events ?? []
  const nextBefore = audit.data?.nextBefore

  function reset() {
    setAction('')
    setActorId('')
    setOutcome('')
    setTimeWindow(DEFAULT_WINDOW)
    setAt(Date.now())
    restart()
  }

  return (
    <div className="flex min-h-0 w-full flex-1 flex-col gap-4">
      <PageHeader title={t('audit.title')} subtitle={t('audit.subtitle')} />
      {/* The filters are the toolbar of the table, not the header's actions: four of them
          wrapped the header onto a second row and cut their own labels. The toolbar stays
          when the filters leave nothing to show, so they can be changed back. */}
      <Card className="flex min-h-0 flex-1 flex-col gap-0 py-0">
        <div className="flex flex-wrap items-center gap-2 border-b border-border px-4 py-2">
          <div className="relative w-full sm:w-64">
            <Search
              className="pointer-events-none absolute top-1/2 left-3 size-4 -translate-y-1/2 text-muted-foreground"
              aria-hidden
            />
            <Input
              size="md"
              list={listId}
              value={action}
              onChange={(ev) => setAction(ev.target.value)}
              placeholder={t('audit.actionPlaceholder')}
              aria-label={t('audit.action')}
              className="pl-9"
            />
            <datalist id={listId}>
              {AUDIT_ACTIONS.map((a) => (
                <option key={a} value={a} />
              ))}
            </datalist>
          </div>
          <Input
            size="md"
            value={actorId}
            onChange={(ev) => setActorId(ev.target.value)}
            placeholder={t('audit.actorPlaceholder')}
            aria-label={t('audit.actorId')}
            className="w-full sm:w-56"
          />
          <Select
            value={outcome || ANY}
            onValueChange={(v) => {
              setOutcome(v === ANY ? '' : (v as AuditOutcome))
              setAt(Date.now())
              restart()
            }}
          >
            <SelectTrigger size="md" className={FILTER} aria-label={t('audit.outcome')}>
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value={ANY}>{t('audit.anyOutcome')}</SelectItem>
              {OUTCOMES.map((o) => (
                <SelectItem key={o} value={o}>
                  {e('outcome', o)}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
          <Select
            value={timeWindow}
            onValueChange={(v) => {
              setTimeWindow(v as Window)
              setAt(Date.now())
              restart()
            }}
          >
            <SelectTrigger size="md" className={FILTER} aria-label={t('audit.time')}>
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {WINDOWS.map((w) => (
                <SelectItem key={w.value} value={w.value}>
                  {t(`audit.windows.${w.value}`)}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
          {filtered && (
            <Button variant="ghost" size="md" onClick={reset}>
              <RotateCcw aria-hidden />
              {t('common.reset')}
            </Button>
          )}
        </div>
        {audit.isError ? (
          <ErrorState className="p-4" error={audit.error} onRetry={() => void audit.refetch()} />
        ) : !audit.isPending && events.length === 0 && pages.page === 1 ? (
          <EmptyState
            className="m-4"
            icon={<ScrollText className="size-6" aria-hidden />}
            title={t('audit.emptyTitle')}
            description={filtered ? t('audit.emptyFiltered') : t('audit.emptyAll')}
            action={
              filtered ? (
                <Button variant="outline" onClick={reset}>
                  <RotateCcw aria-hidden />
                  {t('audit.resetFilters')}
                </Button>
              ) : undefined
            }
          />
        ) : (
          <>
            <Table fixed scrollBody fill cols={COLS} colsNarrow={COLS_NARROW}>
              <TableHeader>
                <TableRow>
                  <TableHead>{t('audit.when')}</TableHead>
                  <TableHead>{t('audit.action')}</TableHead>
                  <TableHead>{t('audit.outcome')}</TableHead>
                  <TableHead className={HIDE.actor}>{t('audit.actor')}</TableHead>
                  <TableHead className={HIDE.resource}>{t('audit.resource')}</TableHead>
                  <TableHead>
                    <span className="sr-only">{t('audit.detail')}</span>
                  </TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {audit.isPending && <TableSkeletonRows columns={SKELETON_COLS} />}
                {events.map((ev) => (
                  <AuditRow key={ev.id} event={ev} onOpen={() => setOpen(ev)} />
                ))}
              </TableBody>
            </Table>
            <TableCursorPagination
              page={pages.page}
              rows={events.length}
              nextCursor={
                nextBefore === null || nextBefore === undefined ? null : String(nextBefore)
              }
              onPrev={pages.prev}
              onNext={pages.next}
              limit={pages.limit}
              limitOptions={PAGE_SIZES}
              onLimitChange={pages.setLimit}
            />
          </>
        )}
      </Card>
      <Hint>{rich('audit.filtersSubtitle', { code: (chunks) => <Code>{chunks}</Code> })}</Hint>
      {open && <EventModal event={open} onClose={() => setOpen(null)} />}
    </div>
  )
}

function AuditRow({ event, onOpen }: { event: AuditEvent; onOpen: () => void }) {
  const { t, e } = useI18n()
  const actor = [e('actorKind', event.actor.kind), event.actor.id].filter(Boolean).join(' ')
  return (
    <TableRow onClick={onOpen} className="cursor-pointer hover:bg-muted/40">
      <TableCell className="text-muted-foreground">
        <RelativeTime iso={event.occurredAt} className="max-md:whitespace-normal" />
      </TableCell>
      <TableCell>
        <TableText value={event.action} className="font-mono text-xs" />
      </TableCell>
      <TableCell>
        <Badge variant={OUTCOME_TONE[event.outcome] ?? 'secondary'}>
          {e('outcome', event.outcome)}
        </Badge>
      </TableCell>
      <TableCell className={HIDE.actor}>
        <div className="flex min-w-0 flex-col">
          <TableText value={actor} />
          {event.actor.sourceIp && (
            <span className="truncate text-xs text-muted-foreground">{event.actor.sourceIp}</span>
          )}
        </div>
      </TableCell>
      <TableCell className={HIDE.resource}>
        <div className="flex min-w-0 flex-col">
          <TableText value={event.resource} />
          {event.tenantId && (
            <span className="truncate text-xs text-muted-foreground">
              {t('audit.tenant', { id: event.tenantId })}
            </span>
          )}
        </div>
      </TableCell>
      <TableCell className="text-right">
        <Tooltip>
          <TooltipTrigger asChild>
            <Button
              variant="ghost"
              size="sm"
              icon
              aria-label={t('audit.detailsOf', { action: event.action })}
              onClick={(ev) => {
                ev.stopPropagation()
                onOpen()
              }}
            >
              <FileSearch className="size-4" aria-hidden />
            </Button>
          </TooltipTrigger>
          <TooltipContent>{t('audit.details')}</TooltipContent>
        </Tooltip>
      </TableCell>
    </TableRow>
  )
}

function EventModal({ event, onClose }: { event: AuditEvent; onClose: () => void }) {
  const { t, e, locale } = useI18n()
  const hasDetail = event.detail !== null && event.detail !== undefined
  const none = <span className="text-muted-foreground">{t('ui.tableEmpty')}</span>
  return (
    <Modal title={t('audit.details')} onClose={onClose}>
      <div className="flex flex-col gap-4">
        <Facts
          className="text-sm"
          items={[
            [
              t('audit.when'),
              <time key="when" dateTime={event.occurredAt}>
                {formatDateTime(event.occurredAt, locale)}
              </time>,
            ],
            [t('audit.action'), <Code key="action">{event.action}</Code>],
            [
              t('audit.outcome'),
              <Badge key="outcome" variant={OUTCOME_TONE[event.outcome] ?? 'secondary'}>
                {e('outcome', event.outcome)}
              </Badge>,
            ],
            [
              t('audit.actor'),
              <span key="actor">
                {e('actorKind', event.actor.kind)}
                {event.actor.id && (
                  <>
                    {' '}
                    <Code>{event.actor.id}</Code>
                  </>
                )}
              </span>,
            ],
            [t('audit.sourceIp'), event.actor.sourceIp ?? none],
            [t('audit.resource'), event.resource ?? none],
            [t('audit.tenantLabel'), event.tenantId ?? none],
          ]}
        />
        <div className="flex flex-col gap-2">
          <p className="text-sm font-medium">{t('audit.detail')}</p>
          {hasDetail ? (
            <JsonBlock value={event.detail} />
          ) : (
            <p className={cn('text-sm text-muted-foreground')}>{t('audit.noDetail')}</p>
          )}
        </div>
      </div>
    </Modal>
  )
}
