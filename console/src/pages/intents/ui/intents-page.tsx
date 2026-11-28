import { useId, useState, type FormEvent } from 'react'
import { keepPreviousData, useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { ListChecks, Plus, RotateCcw, Workflow } from 'lucide-react'
import { toast } from 'sonner'
import { api, keys } from 'shared/api/endpoints'
import { ApiError, errorMessage, isNotFound } from 'shared/api/client'
import type { Job, JobState, ResolvedPolicy } from 'shared/api/types'
import { formatNumber } from 'shared/lib/format'
import { useErrorToast } from 'shared/lib'
import { cn } from 'shared/lib/utils'
import { useI18n } from 'shared/i18n'
import {
  Badge,
  Button,
  Card,
  EmptyState,
  ErrorState,
  FieldError,
  Hint,
  Input,
  JsonBlock,
  Label,
  Modal,
  PageHeader,
  QueryView,
  RelativeTime,
  SectionPanel,
  SegmentedTabs,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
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
  Tabs,
  TabsContent,
  TabsList,
  TabsTrigger,
  Textarea,
  Tooltip,
  TooltipContent,
  TooltipTrigger,
  useCursorPages,
  type BadgeProps,
} from 'shared/ui'
import { useCan } from 'entities/session'

const INTENT_NAME = /^[a-z0-9-]{1,64}$/

type Section = 'intents' | 'jobs'

const JOB_STATES: JobState[] = ['pending', 'running', 'done', 'failed', 'skipped']
const JOB_TONE: Record<JobState, BadgeProps['variant']> = {
  pending: 'secondary',
  running: 'info',
  done: 'success',
  failed: 'destructive',
  skipped: 'warning',
}
/** "All states": Radix items cannot have an empty value. */
const ALL = 'all'
const PAGE_SIZES = [20, 50, 100] as const

export function IntentsPage() {
  const { t, e } = useI18n()
  const canManage = useCan('admin:ManageIntents')
  const [section, setSection] = useState<Section>('intents')
  const [editor, setEditor] = useState<{ name: string; initial: string; isNew: boolean } | null>(
    null,
  )
  const [selected, setSelected] = useState<string | null>(null)
  const [state, setState] = useState<JobState | ''>('')
  const jobPages = useCursorPages(PAGE_SIZES[1])

  const actions =
    section === 'intents' ? (
      canManage && (
        <Button
          size="md"
          onClick={() => setEditor({ name: '', initial: '{\n  "description": ""\n}', isNew: true })}
        >
          <Plus aria-hidden />
          {t('intents.newIntent')}
        </Button>
      )
    ) : (
      <Select
        value={state || ALL}
        onValueChange={(v) => {
          setState(v === ALL ? '' : (v as JobState))
          jobPages.reset()
        }}
      >
        <SelectTrigger size="md" className="w-44" aria-label={t('intents.jobs.state')}>
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          <SelectItem value={ALL}>{t('intents.jobs.all')}</SelectItem>
          {JOB_STATES.map((s) => (
            <SelectItem key={s} value={s}>
              {e('jobState', s)}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
    )

  return (
    // `min-h-0` holds the height chain for the panels that scroll inside: the jobs table
    // everywhere, the intents panels from `lg`. On a phone the intents run down the page, and
    // a root held to the screen let them overflow it past `main`'s bottom padding (under the
    // bottom navigation).
    <div
      className={cn(
        'flex w-full flex-1 flex-col gap-4',
        section === 'jobs' ? 'min-h-0' : 'lg:min-h-0',
      )}
    >
      <PageHeader
        title={t('intents.title')}
        subtitle={t('intents.subtitle')}
        tabs={
          <SegmentedTabs<Section>
            items={[
              { value: 'intents', label: t('intents.list') },
              { value: 'jobs', label: t('intents.jobs.title') },
            ]}
            value={section}
            onChange={setSection}
            aria-label={t('intents.sections')}
          />
        }
        actions={actions || undefined}
      />
      {section === 'intents' ? (
        <IntentsSection
          selected={selected}
          onSelect={setSelected}
          canManage={canManage}
          onEdit={(name, current) =>
            setEditor({ name, initial: JSON.stringify(current.policy, null, 2), isNew: false })
          }
        />
      ) : (
        <JobsSection state={state} pages={jobPages} canRetry={canManage} />
      )}
      {editor && (
        <PolicyEditor
          {...editor}
          onClose={() => setEditor(null)}
          onSaved={(name) => {
            setEditor(null)
            setSelected(name)
          }}
        />
      )}
    </div>
  )
}

function IntentsSection({
  selected,
  onSelect,
  canManage,
  onEdit,
}: {
  selected: string | null
  onSelect: (name: string) => void
  canManage: boolean
  onEdit: (name: string, current: ResolvedPolicy) => void
}) {
  const { t, rich } = useI18n()
  const intents = useQuery({ queryKey: keys.intents, queryFn: api.intents })
  const current = selected ?? intents.data?.intents[0]?.intent ?? null

  return (
    <>
      <Hint title={t('intents.whatTitle')}>
        {rich('intents.what', { em: (chunks) => <em>{chunks}</em> })}
      </Hint>
      {/* From `lg` both panels take the free height of the page: the list scrolls in its
          panel, the policy document in the other. */}
      <div className="grid grid-cols-1 items-start gap-4 lg:min-h-80 lg:flex-1 lg:grid-cols-[minmax(0,20rem)_minmax(0,1fr)] lg:grid-rows-[minmax(0,1fr)] lg:items-stretch">
        <SectionPanel
          className="lg:min-h-0"
          title={t('intents.list')}
          subtitle={t('intents.listSubtitle')}
          bodyClassName="p-2 lg:flex lg:min-h-0 lg:flex-1 lg:flex-col"
        >
          <QueryView
            query={intents}
            skeleton={
              <div className="flex flex-col gap-1">
                {['i1', 'i2', 'i3', 'i4'].map((k) => (
                  <Skeleton key={k} className="h-12 rounded-lg" />
                ))}
              </div>
            }
          >
            {({ intents: list }) =>
              list.length === 0 ? (
                <EmptyState
                  icon={<Workflow className="size-6" aria-hidden />}
                  title={t('intents.emptyTitle')}
                  description={canManage ? t('intents.emptyDescription') : undefined}
                />
              ) : (
                <ul className="flex max-h-[32rem] flex-col gap-0.5 overflow-y-auto lg:max-h-none lg:min-h-0 lg:flex-1">
                  {list.map((p) => {
                    const active = current === p.intent
                    return (
                      <li key={p.intent}>
                        <button
                          type="button"
                          className={cn(
                            'flex w-full flex-col gap-1 rounded-lg px-3 py-2 text-left outline-none focus-visible:ring-2 focus-visible:ring-ring/40',
                            active ? 'bg-primary/10' : 'hover:bg-muted/40',
                          )}
                          aria-pressed={active}
                          onClick={() => onSelect(p.intent)}
                        >
                          <span className="flex min-w-0 items-center justify-between gap-2">
                            <span className={cn('truncate font-medium', active && 'text-primary')}>
                              {p.intent}
                            </span>
                            {p.builtin ? (
                              <Badge variant="secondary">{t('intents.builtin')}</Badge>
                            ) : (
                              <Badge variant="info">v{p.version}</Badge>
                            )}
                          </span>
                          {typeof p.policy.description === 'string' && p.policy.description && (
                            <span className="line-clamp-2 text-xs text-muted-foreground">
                              {p.policy.description}
                            </span>
                          )}
                        </button>
                      </li>
                    )
                  })}
                </ul>
              )
            }
          </QueryView>
        </SectionPanel>
        {current ? (
          <IntentHistoryPanel
            key={current}
            name={current}
            canManage={canManage}
            onEdit={(cur) => onEdit(current, cur)}
          />
        ) : (
          <SectionPanel title={t('intents.versions')} subtitle={t('intents.versionsSubtitle')}>
            {intents.isPending ? (
              <Skeleton className="h-48 w-full rounded-xl" />
            ) : (
              <p className="text-sm text-muted-foreground">{t('intents.select')}</p>
            )}
          </SectionPanel>
        )}
      </div>
    </>
  )
}

function IntentHistoryPanel({
  name,
  canManage,
  onEdit,
}: {
  name: string
  canManage: boolean
  onEdit: (current: ResolvedPolicy) => void
}) {
  const { t, rich } = useI18n()
  const history = useQuery({ queryKey: keys.intent(name), queryFn: () => api.intentHistory(name) })
  const [version, setVersion] = useState<number | null>(null)
  return (
    <SectionPanel
      className="lg:min-h-0"
      bodyClassName="lg:flex lg:min-h-0 lg:flex-1 lg:flex-col"
      title={t('intents.policyTitle', { name })}
      subtitle={t('intents.policySubtitle')}
      actions={
        canManage &&
        history.data && (
          <Button variant="outline" size="sm" onClick={() => onEdit(history.data.current)}>
            <Plus aria-hidden />
            {t('intents.newVersion')}
          </Button>
        )
      }
    >
      {history.isPending ? (
        <div className="flex flex-col gap-3">
          <Skeleton className="h-9 w-48 rounded-xl" />
          <Skeleton className="h-48 w-full rounded-xl" />
        </div>
      ) : history.isError ? (
        isNotFound(history.error) ? (
          <EmptyState
            icon={<Workflow className="size-6" aria-hidden />}
            title={t('intents.noPolicyTitle')}
            description={canManage ? t('intents.noPolicyDescription') : undefined}
          />
        ) : (
          <ErrorState error={history.error} onRetry={() => void history.refetch()} />
        )
      ) : (
        (() => {
          const shown =
            history.data.versions.find((v) => v.version === version) ?? history.data.current
          return (
            <Tabs
              value={String(shown.version)}
              onValueChange={(v) => setVersion(Number(v))}
              className="lg:flex lg:min-h-0 lg:flex-1 lg:flex-col"
            >
              <TabsList aria-label={t('intents.versionsLabel')} className="lg:self-start">
                {history.data.versions.map((v) => (
                  <TabsTrigger key={v.version} value={String(v.version)}>
                    {v.builtin ? t('intents.builtin') : `v${v.version}`}
                    {v.version === history.data.current.version && ` ${t('intents.current')}`}
                  </TabsTrigger>
                ))}
              </TabsList>
              {history.data.versions.map((v) => (
                <TabsContent
                  key={v.version}
                  value={String(v.version)}
                  className="flex flex-col gap-3 lg:min-h-0 lg:flex-1"
                >
                  <p className="text-xs text-muted-foreground">
                    {v.builtin
                      ? t('intents.builtinPolicy')
                      : rich('intents.storedAt', { time: <RelativeTime iso={v.createdAt} /> })}
                  </p>
                  <JsonBlock value={v.policy} className="lg:max-h-none lg:min-h-0 lg:flex-1" />
                </TabsContent>
              ))}
            </Tabs>
          )
        })()
      )}
    </SectionPanel>
  )
}

function PolicyEditor({
  name: initialName,
  initial,
  isNew,
  onClose,
  onSaved,
}: {
  name: string
  initial: string
  isNew: boolean
  onClose: () => void
  onSaved: (name: string) => void
}) {
  const { t } = useI18n()
  const { show } = useErrorToast('intent-policy')
  const queryClient = useQueryClient()
  const [name, setName] = useState(initialName)
  const [text, setText] = useState(initial)
  // The name's problem and the policy's (client checks or the server's verdict on the
  // document) belong to their own fields (StudentHub §10.3); anything else is a toast.
  const [nameError, setNameError] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  const nameId = useId()
  const textId = useId()
  const put = useMutation({
    mutationFn: () => api.putIntent(name, text),
    onSuccess: (r) => {
      toast.success(t('intents.editor.stored', { name: r.intent, version: String(r.version) }))
      void queryClient.invalidateQueries({ queryKey: keys.intents })
      onSaved(r.intent)
    },
    onError: (e) => {
      if (e instanceof ApiError && e.code === 'InvalidPolicy') {
        setError(t('intents.editor.rejected', { detail: e.message }))
      } else {
        show(e, t('intents.editor.storeFailed'))
      }
    },
  })

  function submit(event: FormEvent) {
    event.preventDefault()
    if (!INTENT_NAME.test(name)) {
      setNameError(t('intents.editor.errorName'))
      setError(null)
      return
    }
    setNameError(null)
    try {
      const parsed: unknown = JSON.parse(text)
      if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) {
        setError(t('intents.editor.errorObject'))
        return
      }
    } catch (e) {
      setError(t('intents.editor.errorJson', { detail: errorMessage(e) }))
      return
    }
    setError(null)
    put.mutate()
  }

  return (
    <Modal
      title={
        isNew
          ? t('intents.editor.titleNew')
          : t('intents.editor.titleVersion', { name: initialName })
      }
      onClose={onClose}
      size="2xl"
    >
      <form onSubmit={submit} noValidate className="flex flex-col gap-4">
        <p className="text-sm text-muted-foreground">{t('intents.editor.description')}</p>
        {isNew && (
          <div className="flex flex-col gap-2">
            <Label htmlFor={nameId}>{t('intents.editor.name')}</Label>
            <Input
              id={nameId}
              value={name}
              aria-invalid={nameError ? true : undefined}
              onChange={(e) => {
                setName(e.target.value.trim())
                if (nameError) setNameError(null)
              }}
              placeholder={t('intents.editor.namePlaceholder')}
            />
            <p className="text-xs text-muted-foreground">{t('intents.editor.nameHint')}</p>
            <FieldError>{nameError}</FieldError>
          </div>
        )}
        <div className="flex flex-col gap-2">
          <Label htmlFor={textId}>{t('intents.editor.policy')}</Label>
          <Textarea
            id={textId}
            size="lg"
            className="min-h-72 font-mono text-xs leading-relaxed md:text-xs"
            value={text}
            onChange={(e) => {
              setText(e.target.value)
              if (error) setError(null)
            }}
            rows={18}
            spellCheck={false}
            aria-invalid={error ? true : undefined}
          />
          <p className="text-xs text-muted-foreground">{t('intents.editor.policyHint')}</p>
          <FieldError>{error}</FieldError>
        </div>
        <div className="flex items-center justify-between gap-2">
          <Button type="button" variant="outline" onClick={onClose}>
            {t('common.cancel')}
          </Button>
          <Button type="submit" loading={put.isPending}>
            {t('intents.editor.store')}
          </Button>
        </div>
      </form>
    </Modal>
  )
}

// ID · object · intent · action · state · attempts · updated · retry. On a phone: the
// object (action under it), the state and retry.
const JOB_COLS = ['7%', '24%', '14%', '12%', '17%', '8%', 'calc(18% - 3.5rem)', '3.5rem'] as const
const JOB_COLS_NARROW = ['0', 'calc(58% - 3.5rem)', '0', '0', '42%', '0', '0', '3.5rem'] as const
const JOB_HIDE = 'hidden md:table-cell'
const JOB_SKELETON = [
  JOB_HIDE,
  undefined,
  JOB_HIDE,
  JOB_HIDE,
  undefined,
  JOB_HIDE,
  JOB_HIDE,
  undefined,
]

function JobsSection({
  state,
  pages,
  canRetry,
}: {
  state: JobState | ''
  pages: ReturnType<typeof useCursorPages>
  canRetry: boolean
}) {
  const { t, e } = useI18n()
  const params = {
    state: state || undefined,
    after: pages.after === undefined ? undefined : Number(pages.after),
    limit: pages.limit,
  }
  const jobs = useQuery({
    queryKey: keys.jobs(params),
    queryFn: () => api.jobs(params),
    placeholderData: keepPreviousData,
  })
  const list = jobs.data?.jobs ?? []
  const counts = jobs.data?.counts
  // `next` is the last id of the page; a short page is the last one.
  const next =
    jobs.data && jobs.data.jobs.length === pages.limit && jobs.data.next !== null
      ? String(jobs.data.next)
      : null

  return (
    <>
      {counts && (
        <div className="flex flex-wrap gap-1.5" aria-label={t('intents.jobs.counts')}>
          {JOB_STATES.map((s) => (
            <Badge key={s} variant={JOB_TONE[s]}>
              {t('intents.jobs.count', {
                state: e('jobState', s),
                count: formatNumber(counts[s] ?? 0),
              })}
            </Badge>
          ))}
        </div>
      )}
      {jobs.isError ? (
        <ErrorState error={jobs.error} onRetry={() => void jobs.refetch()} />
      ) : !jobs.isPending && list.length === 0 && pages.page === 1 ? (
        <EmptyState
          icon={<ListChecks className="size-6" aria-hidden />}
          title={
            state
              ? t('intents.jobs.emptyFiltered', { state: e('jobState', state) })
              : t('intents.jobs.emptyAll')
          }
          description={
            state
              ? t('intents.jobs.emptyFilteredDescription')
              : t('intents.jobs.emptyAllDescription')
          }
        />
      ) : (
        <Card className="flex min-h-0 flex-1 flex-col gap-0 py-0">
          <Table fixed scrollBody fill cols={JOB_COLS} colsNarrow={JOB_COLS_NARROW}>
            <TableHeader>
              <TableRow>
                <TableHead numeric className={JOB_HIDE}>
                  {t('intents.jobs.id')}
                </TableHead>
                <TableHead>{t('intents.jobs.object')}</TableHead>
                <TableHead className={JOB_HIDE}>{t('intents.jobs.intent')}</TableHead>
                <TableHead className={JOB_HIDE}>{t('intents.jobs.action')}</TableHead>
                <TableHead>{t('intents.jobs.state')}</TableHead>
                <TableHead numeric className={JOB_HIDE}>
                  {t('intents.jobs.attempts')}
                </TableHead>
                <TableHead className={JOB_HIDE}>{t('intents.jobs.updated')}</TableHead>
                <TableHead>
                  <span className="sr-only">{t('common.actions')}</span>
                </TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {jobs.isPending && <TableSkeletonRows columns={JOB_SKELETON} />}
              {list.map((j) => (
                <JobRow key={j.id} job={j} canRetry={canRetry} />
              ))}
            </TableBody>
          </Table>
          <TableCursorPagination
            page={pages.page}
            rows={list.length}
            nextCursor={next}
            onPrev={pages.prev}
            onNext={pages.next}
            limit={pages.limit}
            limitOptions={PAGE_SIZES}
            onLimitChange={pages.setLimit}
          />
        </Card>
      )}
    </>
  )
}

function JobRow({ job, canRetry }: { job: Job; canRetry: boolean }) {
  const { t, e } = useI18n()
  const { show } = useErrorToast(`job-${job.id}`)
  const queryClient = useQueryClient()
  const retry = useMutation({
    mutationFn: () => api.retryJob(job.id),
    onSuccess: () => {
      toast.success(t('intents.jobs.queued', { id: String(job.id) }))
      void queryClient.invalidateQueries({ queryKey: keys.jobsAll })
    },
    onError: (error) => show(error, t('intents.jobs.retryFailed', { id: String(job.id) })),
  })
  const retryable = canRetry && (job.state === 'failed' || job.state === 'skipped')
  return (
    <TableRow>
      <TableCell className={cn(JOB_HIDE, 'text-right text-muted-foreground tabular-nums')}>
        {job.id}
      </TableCell>
      <TableCell>
        <div className="flex min-w-0 flex-col">
          <TableText value={job.key} />
          <span className="truncate text-xs text-muted-foreground md:hidden">{job.action}</span>
        </div>
      </TableCell>
      <TableCell className={JOB_HIDE}>
        <div className="flex min-w-0 flex-col">
          <TableText value={job.intent} />
          <span className="text-xs text-muted-foreground">v{job.policyVersion}</span>
        </div>
      </TableCell>
      <TableCell className={JOB_HIDE}>
        <TableText value={job.action} />
      </TableCell>
      <TableCell>
        <div className="flex min-w-0 flex-col items-start gap-1">
          <Badge variant={JOB_TONE[job.state]}>{e('jobState', job.state)}</Badge>
          {job.lastError && (
            <TableText value={job.lastError} className="text-xs text-destructive" />
          )}
        </div>
      </TableCell>
      <TableCell className={cn(JOB_HIDE, 'text-right tabular-nums')}>{job.attempts}</TableCell>
      <TableCell className={cn(JOB_HIDE, 'text-muted-foreground')}>
        <RelativeTime iso={job.updatedAt} />
      </TableCell>
      <TableCell className="text-right">
        {retryable && (
          <Tooltip>
            <TooltipTrigger asChild>
              <Button
                variant="ghost"
                size="sm"
                icon
                aria-label={t('intents.jobs.retryJob', { id: String(job.id) })}
                onClick={() => retry.mutate()}
                loading={retry.isPending}
              >
                <RotateCcw className="size-4" aria-hidden />
              </Button>
            </TooltipTrigger>
            <TooltipContent>{t('common.retry')}</TooltipContent>
          </Tooltip>
        )}
      </TableCell>
    </TableRow>
  )
}
