import { useId, useState, type FormEvent } from 'react'
import { useInfiniteQuery } from '@tanstack/react-query'
import { Filter, RotateCcw, ScrollText } from 'lucide-react'
import { api, keys } from 'shared/api/endpoints'
import type { AuditEvent, AuditOutcome } from 'shared/api/types'
import { Page, PageHeader } from 'shared/ui/legacy/page-header'
import { SectionPanel } from 'shared/ui/legacy/section-panel'
import { Badge, type BadgeVariant } from 'shared/ui/legacy/badge'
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
import {
  Table,
  TableBody,
  TableCell,
  TableContainer,
  TableHead,
  TableHeader,
  TableRow,
} from 'shared/ui/legacy/table'
import { ErrorState, LoadingState } from 'shared/ui/legacy/query-state'
import { Code, None, RelativeTime } from 'shared/ui/legacy/legacy-data'
import { useI18n } from 'shared/i18n'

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
  's3.auth',
  's3.access',
  'admin.auth',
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
const OUTCOME_TONE: Record<AuditOutcome, BadgeVariant> = {
  success: 'success',
  failure: 'destructive',
  denied: 'warning',
}
const PAGE = 100

interface Filters {
  action: string
  actorId: string
  outcome: AuditOutcome | ''
  window: Window
}

const EMPTY: Filters = { action: '', actorId: '', outcome: '', window: '24h' }

function since(window: Window, now: number): string | undefined {
  const w = WINDOWS.find((x) => x.value === window)
  return w?.seconds ? new Date(now - w.seconds * 1000).toISOString() : undefined
}

export function AuditPage() {
  const { t, rich, e } = useI18n()
  const [draft, setDraft] = useState<Filters>(EMPTY)
  // Applied filters plus the moment the window was anchored.
  const [applied, setApplied] = useState({ ...EMPTY, at: Date.now() })
  const ids = { action: useId(), actor: useId(), outcome: useId(), window: useId(), list: useId() }

  const audit = useInfiniteQuery({
    queryKey: keys.audit(applied),
    queryFn: ({ pageParam }) =>
      api.audit({
        action: applied.action.trim() || undefined,
        actorId: applied.actorId.trim() || undefined,
        outcome: applied.outcome || undefined,
        since: since(applied.window, applied.at),
        limit: PAGE,
        before: pageParam ?? undefined,
      }),
    initialPageParam: null as number | null,
    getNextPageParam: (last) => last.nextBefore ?? undefined,
  })
  const events = audit.data?.pages.flatMap((p) => p.events) ?? []
  const filtered =
    applied.action || applied.actorId || applied.outcome || applied.window !== EMPTY.window

  function submit(event: FormEvent) {
    event.preventDefault()
    setApplied({ ...draft, at: Date.now() })
  }

  function reset() {
    setDraft(EMPTY)
    setApplied({ ...EMPTY, at: Date.now() })
  }

  return (
    <Page>
      <PageHeader title={t('audit.title')} subtitle={t('audit.subtitle')} />
      <SectionPanel
        icon={<Filter aria-hidden />}
        title={t('audit.filters')}
        subtitle={rich('audit.filtersSubtitle', { code: (chunks) => <Code>{chunks}</Code> })}
      >
        <form
          className="grid grid-cols-1 items-end gap-4 sm:grid-cols-2 lg:grid-cols-[minmax(0,1.4fr)_minmax(0,1fr)_minmax(0,0.8fr)_minmax(0,0.9fr)_auto]"
          onSubmit={submit}
        >
          <Field id={ids.action} label={t('audit.action')}>
            <Input
              id={ids.action}
              size="md"
              list={ids.list}
              value={draft.action}
              onChange={(e) => setDraft({ ...draft, action: e.target.value })}
              placeholder={t('audit.actionPlaceholder')}
            />
            <datalist id={ids.list}>
              {AUDIT_ACTIONS.map((a) => (
                <option key={a} value={a} />
              ))}
            </datalist>
          </Field>
          <Field id={ids.actor} label={t('audit.actorId')}>
            <Input
              id={ids.actor}
              size="md"
              value={draft.actorId}
              onChange={(e) => setDraft({ ...draft, actorId: e.target.value })}
              placeholder={t('audit.actorPlaceholder')}
            />
          </Field>
          <Field id={ids.outcome} label={t('audit.outcome')}>
            <Select
              value={draft.outcome || ANY}
              onValueChange={(v) =>
                setDraft({ ...draft, outcome: v === ANY ? '' : (v as AuditOutcome) })
              }
            >
              <SelectTrigger id={ids.outcome} size="md">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value={ANY}>{t('audit.any')}</SelectItem>
                {OUTCOMES.map((o) => (
                  <SelectItem key={o} value={o}>
                    {e('outcome', o)}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </Field>
          <Field id={ids.window} label={t('audit.time')}>
            <Select
              value={draft.window}
              onValueChange={(v) => setDraft({ ...draft, window: v as Window })}
            >
              <SelectTrigger id={ids.window} size="md">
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
          </Field>
          <div className="flex gap-2 sm:col-span-2 lg:col-span-1">
            <Button type="button" variant="ghost" size="md" onClick={reset}>
              {t('common.reset')}
            </Button>
            <Button type="submit" size="md" className="flex-1 lg:flex-none">
              {t('common.apply')}
            </Button>
          </div>
        </form>
      </SectionPanel>
      <SectionPanel
        icon={<ScrollText aria-hidden />}
        title={t('audit.events')}
        subtitle={t('audit.eventsSubtitle')}
        flush
      >
        {audit.isPending ? (
          <LoadingState shape="table" />
        ) : audit.isError ? (
          <ErrorState className="m-4" error={audit.error} onRetry={() => void audit.refetch()} />
        ) : events.length === 0 ? (
          <EmptyState
            className="m-4"
            icon={<ScrollText />}
            title={t('audit.emptyTitle')}
            description={filtered ? t('audit.emptyFiltered') : t('audit.emptyAll')}
            action={
              filtered ? (
                <Button variant="outline" size="sm" onClick={reset}>
                  <RotateCcw aria-hidden />
                  {t('audit.resetFilters')}
                </Button>
              ) : undefined
            }
          />
        ) : (
          <>
            <TableContainer label={t('audit.tableLabel')}>
              <Table>
                <TableHeader>
                  <TableRow>
                    <TableHead>{t('audit.when')}</TableHead>
                    <TableHead>{t('audit.action')}</TableHead>
                    <TableHead>{t('audit.outcome')}</TableHead>
                    <TableHead className="hidden md:table-cell">{t('audit.actor')}</TableHead>
                    <TableHead className="hidden lg:table-cell">{t('audit.resource')}</TableHead>
                    <TableHead className="hidden sm:table-cell">{t('audit.detail')}</TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {events.map((e) => (
                    <AuditRow key={e.id} e={e} />
                  ))}
                </TableBody>
              </Table>
            </TableContainer>
            <div className="flex items-center justify-between gap-2 border-t border-border px-4 py-2.5">
              <span className="text-xs text-muted-foreground">
                {t('audit.shown', { count: events.length })}
              </span>
              {audit.hasNextPage && (
                <Button
                  variant="outline"
                  size="sm"
                  onClick={() => void audit.fetchNextPage()}
                  loading={audit.isFetchingNextPage}
                >
                  {t('audit.loadOlder')}
                </Button>
              )}
            </div>
          </>
        )}
      </SectionPanel>
    </Page>
  )
}

function AuditRow({ e }: { e: AuditEvent }) {
  const { t, e: label } = useI18n()
  const hasDetail = e.detail !== null && e.detail !== undefined
  return (
    <TableRow className="align-top">
      <TableCell className="whitespace-nowrap text-muted-foreground">
        <RelativeTime iso={e.occurredAt} />
      </TableCell>
      <TableCell>
        <Code>{e.action}</Code>
      </TableCell>
      <TableCell>
        <Badge variant={OUTCOME_TONE[e.outcome] ?? 'secondary'}>
          {label('outcome', e.outcome)}
        </Badge>
      </TableCell>
      <TableCell className="hidden md:table-cell">
        {label('actorKind', e.actor.kind)}
        {e.actor.id && (
          <>
            {' '}
            <Code>{e.actor.id}</Code>
          </>
        )}
        {e.actor.sourceIp && (
          <div className="text-xs text-muted-foreground">{e.actor.sourceIp}</div>
        )}
      </TableCell>
      <TableCell className="hidden max-w-64 break-all lg:table-cell">
        {e.resource ?? <None />}
        {e.tenantId && (
          <div className="text-xs text-muted-foreground">
            {t('audit.tenant', { id: e.tenantId })}
          </div>
        )}
      </TableCell>
      <TableCell className="hidden sm:table-cell">
        {hasDetail ? (
          <details className="group">
            <summary className="w-fit cursor-pointer rounded-md text-xs font-medium text-primary outline-none hover:underline focus-visible:ring-2 focus-visible:ring-ring/40">
              {t('common.view')}
            </summary>
            <pre className="mt-1.5 max-w-96 overflow-auto rounded-lg bg-muted/60 p-2 font-mono text-[0.6875rem] leading-relaxed">
              {JSON.stringify(e.detail, null, 2)}
            </pre>
          </details>
        ) : (
          <None />
        )}
      </TableCell>
    </TableRow>
  )
}
