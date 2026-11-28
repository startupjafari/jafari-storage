import { useId, useState, type FormEvent } from 'react'
import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { FileCog, ListChecks, Plus, RotateCcw, Workflow } from 'lucide-react'
import { api, keys } from 'shared/api/endpoints'
import { ApiError, errorMessage, isNotFound } from 'shared/api/client'
import type { Job, JobState, ResolvedPolicy } from 'shared/api/types'
import { Page, PageHeader } from 'shared/ui/legacy/page-header'
import { SectionPanel } from 'shared/ui/legacy/section-panel'
import { Badge, type BadgeVariant } from 'shared/ui/legacy/badge'
import { Button } from 'shared/ui/legacy/button'
import { Input } from 'shared/ui/legacy/input'
import { Textarea } from 'shared/ui/legacy/textarea'
import { Label } from 'shared/ui/legacy/label'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from 'shared/ui/legacy/select'
import { Tabs, TabsContent, TabsList, TabsTrigger } from 'shared/ui/legacy/tabs'
import { Field } from 'shared/ui/legacy/field'
import { EmptyState } from 'shared/ui/legacy/empty-state'
import {
  Table,
  TableActions,
  TableBody,
  TableCell,
  TableContainer,
  TableHead,
  TableHeader,
  TableRow,
} from 'shared/ui/legacy/table'
import { ErrorState, LoadingState, QueryView } from 'shared/ui/legacy/query-state'
import { Hint, JsonBlock, RelativeTime } from 'shared/ui/legacy/legacy-data'
import { Modal } from 'shared/ui/legacy/legacy-dialog'
import { useToast } from 'shared/ui/legacy/legacy-toast'
import { formatNumber } from 'shared/lib/format'
import { cn } from 'shared/lib/utils'
import { useI18n } from 'shared/i18n'

const INTENT_NAME = /^[a-z0-9-]{1,64}$/

export function IntentsPage() {
  const { t, rich } = useI18n()
  const intents = useQuery({ queryKey: keys.intents, queryFn: api.intents })
  const [selected, setSelected] = useState<string | null>(null)
  const [editor, setEditor] = useState<{ name: string; initial: string; isNew: boolean } | null>(
    null,
  )
  const current = selected ?? intents.data?.intents[0]?.intent ?? null

  return (
    <Page>
      <PageHeader
        title={t('intents.title')}
        subtitle={t('intents.subtitle')}
        actions={
          <Button
            size="md"
            onClick={() =>
              setEditor({ name: '', initial: '{\n  "description": ""\n}', isNew: true })
            }
          >
            <Plus aria-hidden />
            {t('intents.newIntent')}
          </Button>
        }
      />
      <Hint title={t('intents.whatTitle')}>
        {rich('intents.what', { em: (chunks) => <em>{chunks}</em> })}
      </Hint>
      <div className="grid grid-cols-1 items-start gap-4 lg:grid-cols-[minmax(0,20rem)_minmax(0,1fr)]">
        <SectionPanel
          icon={<Workflow aria-hidden />}
          title={t('intents.list')}
          subtitle={t('intents.listSubtitle')}
          flush
        >
          <QueryView query={intents} skeleton="table">
            {({ intents: list }) =>
              list.length === 0 ? (
                <EmptyState
                  className="m-4"
                  title={t('intents.emptyTitle')}
                  description={t('intents.emptyDescription')}
                />
              ) : (
                <ul className="flex max-h-[32rem] flex-col gap-0.5 overflow-y-auto p-2">
                  {list.map((p) => (
                    <li key={p.intent}>
                      <button
                        type="button"
                        className={cn(
                          'flex w-full flex-col gap-1 rounded-lg px-3 py-2 text-left outline-none focus-visible:ring-2 focus-visible:ring-ring/40',
                          current === p.intent ? 'bg-primary/10' : 'hover:bg-muted/60',
                        )}
                        aria-pressed={current === p.intent}
                        onClick={() => setSelected(p.intent)}
                      >
                        <span className="flex items-center justify-between gap-2">
                          <span
                            className={cn(
                              'truncate font-medium',
                              current === p.intent && 'text-primary',
                            )}
                          >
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
                  ))}
                </ul>
              )
            }
          </QueryView>
        </SectionPanel>
        {current ? (
          <IntentHistoryCard
            key={current}
            name={current}
            onEdit={(cur) =>
              setEditor({
                name: current,
                initial: JSON.stringify(cur.policy, null, 2),
                isNew: false,
              })
            }
          />
        ) : (
          <SectionPanel title={t('intents.versions')} subtitle={t('intents.versionsSubtitle')}>
            {intents.isPending ? (
              <LoadingState shape="block" />
            ) : (
              <p className="text-sm text-muted-foreground">{t('intents.select')}</p>
            )}
          </SectionPanel>
        )}
      </div>
      <JobsCard />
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
    </Page>
  )
}

function IntentHistoryCard({
  name,
  onEdit,
}: {
  name: string
  onEdit: (current: ResolvedPolicy) => void
}) {
  const { t, rich } = useI18n()
  const history = useQuery({ queryKey: keys.intent(name), queryFn: () => api.intentHistory(name) })
  const [version, setVersion] = useState<number | null>(null)
  return (
    <SectionPanel
      icon={<FileCog aria-hidden />}
      title={t('intents.policyTitle', { name })}
      subtitle={t('intents.policySubtitle')}
      actions={
        history.data && (
          <Button variant="outline" size="sm" onClick={() => onEdit(history.data.current)}>
            <Plus aria-hidden />
            {t('intents.newVersion')}
          </Button>
        )
      }
    >
      {history.isPending ? (
        <LoadingState shape="block" />
      ) : history.isError ? (
        isNotFound(history.error) ? (
          <EmptyState
            title={t('intents.noPolicyTitle')}
            description={t('intents.noPolicyDescription')}
          />
        ) : (
          <ErrorState error={history.error} onRetry={() => void history.refetch()} />
        )
      ) : (
        (() => {
          const shown =
            history.data.versions.find((v) => v.version === version) ?? history.data.current
          return (
            <Tabs value={String(shown.version)} onValueChange={(v) => setVersion(Number(v))}>
              <TabsList aria-label={t('intents.versionsLabel')}>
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
                  className="flex flex-col gap-3"
                >
                  <p className="text-xs text-muted-foreground">
                    {v.builtin
                      ? t('intents.builtinPolicy')
                      : rich('intents.storedAt', { time: <RelativeTime iso={v.createdAt} /> })}
                  </p>
                  <JsonBlock value={v.policy} />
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
  const toast = useToast()
  const queryClient = useQueryClient()
  const [name, setName] = useState(initialName)
  const [text, setText] = useState(initial)
  // The name's problem and the policy's (client checks or the server's verdict) belong to
  // their own fields (StudentHub §10.3).
  const [nameError, setNameError] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  const nameId = useId()
  const textId = useId()
  const errorId = useId()
  const formId = useId()
  const put = useMutation({
    mutationFn: () => api.putIntent(name, text),
    onSuccess: (r) => {
      toast.success(t('intents.editor.stored', { name: r.intent, version: String(r.version) }))
      void queryClient.invalidateQueries({ queryKey: keys.intents })
      onSaved(r.intent)
    },
    // The server validates the policy; show its message next to the editor.
    onError: (e) =>
      setError(
        e instanceof ApiError && e.code === 'InvalidPolicy'
          ? t('intents.editor.rejected', { detail: e.message })
          : `${t('errors.generic')}: ${errorMessage(e)}`,
      ),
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
      description={t('intents.editor.description')}
      onClose={onClose}
      wide
      footer={
        <>
          <Button variant="outline" onClick={onClose} disabled={put.isPending}>
            {t('common.cancel')}
          </Button>
          <Button type="submit" form={formId} loading={put.isPending}>
            {t('intents.editor.store')}
          </Button>
        </>
      }
    >
      <form id={formId} onSubmit={submit} noValidate className="flex flex-col gap-4">
        {isNew && (
          <Field
            id={nameId}
            label={t('intents.editor.name')}
            hint={t('intents.editor.nameHint')}
            error={nameError}
            errorId={`${nameId}-error`}
          >
            <Input
              id={nameId}
              value={name}
              aria-invalid={nameError ? true : undefined}
              aria-describedby={nameError ? `${nameId}-error` : undefined}
              onChange={(e) => {
                setName(e.target.value.trim())
                if (nameError) setNameError(null)
              }}
              placeholder={t('intents.editor.namePlaceholder')}
            />
          </Field>
        )}
        <Field
          id={textId}
          label={t('intents.editor.policy')}
          hint={t('intents.editor.policyHint')}
          error={error}
          errorId={errorId}
        >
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
            aria-describedby={error ? errorId : undefined}
          />
        </Field>
      </form>
    </Modal>
  )
}

const JOB_STATES: JobState[] = ['pending', 'running', 'done', 'failed', 'skipped']
const JOB_TONE: Record<JobState, BadgeVariant> = {
  pending: 'secondary',
  running: 'info',
  done: 'success',
  failed: 'destructive',
  skipped: 'warning',
}
const JOB_PAGE = 50

function JobsCard() {
  const { t, e } = useI18n()
  const [state, setState] = useState<JobState | ''>('')
  // "All states": Radix items cannot have an empty value.
  const ALL = 'all'
  const stateId = useId()
  const filters = { state: state || undefined }
  const jobs = useInfiniteQuery({
    queryKey: keys.jobs(filters),
    queryFn: ({ pageParam }) =>
      api.jobs({ ...filters, after: pageParam || undefined, limit: JOB_PAGE }),
    initialPageParam: 0,
    // `next` is the last id of the page; a short page is the last one.
    getNextPageParam: (last) =>
      last.jobs.length === JOB_PAGE && last.next !== null ? last.next : undefined,
  })
  const counts = jobs.data?.pages[0]?.counts
  const all = jobs.data?.pages.flatMap((p) => p.jobs) ?? []

  return (
    <SectionPanel
      icon={<ListChecks aria-hidden />}
      title={t('intents.jobs.title')}
      subtitle={t('intents.jobs.subtitle')}
      actions={
        <div className="flex items-center gap-2">
          <Label htmlFor={stateId} className="text-xs font-normal text-muted-foreground">
            {t('intents.jobs.state')}
          </Label>
          <Select
            value={state || ALL}
            onValueChange={(v) => setState(v === ALL ? '' : (v as JobState))}
          >
            <SelectTrigger id={stateId} size="sm" className="w-36">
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
        </div>
      }
      flush
    >
      {counts && (
        <div className="flex flex-wrap gap-1.5 border-b border-border px-4 py-2.5">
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
      {jobs.isPending ? (
        <LoadingState shape="table" />
      ) : jobs.isError ? (
        <ErrorState className="m-4" error={jobs.error} onRetry={() => void jobs.refetch()} />
      ) : all.length === 0 ? (
        <EmptyState
          className="m-4"
          icon={<ListChecks />}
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
        <>
          <TableContainer label={t('intents.jobs.title')}>
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead className="hidden sm:table-cell">{t('intents.jobs.id')}</TableHead>
                  <TableHead>{t('intents.jobs.object')}</TableHead>
                  <TableHead className="hidden md:table-cell">{t('intents.jobs.intent')}</TableHead>
                  <TableHead className="hidden lg:table-cell">{t('intents.jobs.action')}</TableHead>
                  <TableHead>{t('intents.jobs.state')}</TableHead>
                  <TableHead numeric className="hidden lg:table-cell">
                    {t('intents.jobs.attempts')}
                  </TableHead>
                  <TableHead className="hidden md:table-cell">
                    {t('intents.jobs.updated')}
                  </TableHead>
                  <TableHead>
                    <span className="sr-only">{t('common.actions')}</span>
                  </TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {all.map((j) => (
                  <JobRow key={j.id} job={j} />
                ))}
              </TableBody>
            </Table>
          </TableContainer>
          {jobs.hasNextPage && (
            <div className="flex justify-center border-t border-border px-4 py-2.5">
              <Button
                variant="outline"
                size="sm"
                onClick={() => void jobs.fetchNextPage()}
                loading={jobs.isFetchingNextPage}
              >
                {t('common.loadMore')}
              </Button>
            </div>
          )}
        </>
      )}
    </SectionPanel>
  )
}

function JobRow({ job }: { job: Job }) {
  const { t, e } = useI18n()
  const toast = useToast()
  const queryClient = useQueryClient()
  const retry = useMutation({
    mutationFn: () => api.retryJob(job.id),
    onSuccess: () => {
      toast.success(t('intents.jobs.queued', { id: String(job.id) }))
      void queryClient.invalidateQueries({ queryKey: keys.jobsAll })
    },
    onError: (error) => toast.error(error, t('intents.jobs.retryFailed', { id: String(job.id) })),
  })
  const retryable = job.state === 'failed' || job.state === 'skipped'
  return (
    <TableRow>
      <TableCell className="hidden text-muted-foreground tabular-nums sm:table-cell">
        {job.id}
      </TableCell>
      <TableCell className="break-all">
        {job.key}
        <span className="block text-xs text-muted-foreground lg:hidden">{job.action}</span>
      </TableCell>
      <TableCell className="hidden whitespace-nowrap md:table-cell">
        {job.intent} <span className="text-xs text-muted-foreground">v{job.policyVersion}</span>
      </TableCell>
      <TableCell className="hidden lg:table-cell">{job.action}</TableCell>
      <TableCell>
        <Badge variant={JOB_TONE[job.state]}>{e('jobState', job.state)}</Badge>
        {job.lastError && (
          <div className="mt-1 max-w-72 text-xs break-words text-destructive" title={job.lastError}>
            {job.lastError}
          </div>
        )}
      </TableCell>
      <TableCell numeric className="hidden lg:table-cell">
        {job.attempts}
      </TableCell>
      <TableCell className="hidden text-muted-foreground md:table-cell">
        <RelativeTime iso={job.updatedAt} />
      </TableCell>
      <TableCell>
        <TableActions>
          {retryable && (
            <Button
              variant="outline"
              size="sm"
              onClick={() => retry.mutate()}
              loading={retry.isPending}
            >
              <RotateCcw aria-hidden />
              {t('common.retry')}
            </Button>
          )}
        </TableActions>
      </TableCell>
    </TableRow>
  )
}
