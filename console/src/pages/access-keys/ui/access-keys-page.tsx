import { useId, useMemo, useState, type FormEvent, type ReactNode } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { KeyRound, MoreHorizontal, Plus, Trash2 } from 'lucide-react'
import { toast } from 'sonner'
import { api, keys } from 'shared/api/endpoints'
import type { AccessKey, CreatedKey, Role } from 'shared/api/types'
import { useErrorToast } from 'shared/lib'
import { useI18n } from 'shared/i18n'
import {
  Alert,
  AlertDescription,
  AlertTitle,
  Badge,
  Button,
  Card,
  Checkbox,
  Code,
  CopyButton,
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
  EmptyState,
  ErrorState,
  Hint,
  Input,
  Label,
  Modal,
  PageHeader,
  RelativeTime,
  SegmentedTabs,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TablePagination,
  TableRow,
  TableSkeletonRows,
  TableText,
  ToggleSwitch,
  useConfirm,
  useTableSort,
  type BadgeProps,
} from 'shared/ui'
import { useCan } from 'entities/session'

const ROLES: Role[] = ['read-write', 'read-only', 'owner']
const PAGE_SIZES = [20, 50, 100] as const

const strong = (chunks: ReactNode) => (
  <strong className="font-medium text-foreground">{chunks}</strong>
)

const ROLE_TONE: Record<Role, BadgeProps['variant']> = {
  owner: 'default',
  'read-write': 'info',
  'read-only': 'secondary',
}

// ID · role · status · buckets · description · created · actions. On a phone: the ID (with
// the role under it), the status switch and the menu.
const COLS = ['22%', '13%', '13%', '18%', '18%', '16%', '3.5rem'] as const
const COLS_NARROW = ['calc(60% - 3.5rem)', '0', '40%', '0', '0', '0', '3.5rem'] as const
const HIDE = {
  role: 'hidden md:table-cell',
  buckets: 'hidden md:table-cell',
  description: 'hidden md:table-cell',
  created: 'hidden md:table-cell',
} as const
const SKELETON_COLS = [
  undefined,
  HIDE.role,
  undefined,
  HIDE.buckets,
  HIDE.description,
  HIDE.created,
  undefined,
]

/** Sort accessor: outside the component, it is a `useMemo` dependency of `useTableSort`. */
function sortValue(k: AccessKey, key: string): unknown {
  switch (key) {
    case 'id':
      return k.accessKeyId
    case 'role':
      return k.role
    case 'status':
      return k.status
    case 'description':
      return k.description
    case 'created':
      return k.createdAt
    default:
      return null
  }
}

export function AccessKeysPage() {
  const { t, rich } = useI18n()
  const canManage = useCan('admin:ManageAccessKeys')
  const list = useQuery({ queryKey: keys.accessKeys, queryFn: api.accessKeys })
  const [creating, setCreating] = useState(false)
  const [created, setCreated] = useState<CreatedKey | null>(null)
  const [page, setPage] = useState(1)
  const [limit, setLimit] = useState<number>(PAGE_SIZES[0])
  const all = useMemo(() => list.data?.accessKeys ?? [], [list.data])
  const { rows, sort, toggle } = useTableSort(all, sortValue)
  const shown = rows.slice((page - 1) * limit, page * limit)

  const createButton = (label: string, variant?: 'outline') =>
    canManage ? (
      <Button size="md" variant={variant} onClick={() => setCreating(true)}>
        <Plus aria-hidden />
        {label}
      </Button>
    ) : undefined

  return (
    <div className="flex min-h-0 w-full flex-1 flex-col gap-4">
      <PageHeader
        title={t('accessKeys.title')}
        subtitle={t('accessKeys.subtitle')}
        actions={createButton(t('accessKeys.create'))}
      />
      {list.isError ? (
        <ErrorState error={list.error} onRetry={() => void list.refetch()} />
      ) : !list.isPending && all.length === 0 ? (
        <EmptyState
          icon={<KeyRound className="size-6" aria-hidden />}
          title={t('accessKeys.emptyTitle')}
          description={t('accessKeys.emptyDescription')}
          action={createButton(t('accessKeys.createFirst'), 'outline')}
        />
      ) : (
        <Card className="flex min-h-0 flex-1 flex-col gap-0 py-0">
          <Table fixed scrollBody fill cols={COLS} colsNarrow={COLS_NARROW}>
            <TableHeader>
              <TableRow>
                <TableHead sortKey="id" sort={sort} onSort={toggle}>
                  {t('accessKeys.id')}
                </TableHead>
                <TableHead sortKey="role" sort={sort} onSort={toggle} className={HIDE.role}>
                  {t('accessKeys.role')}
                </TableHead>
                <TableHead sortKey="status" sort={sort} onSort={toggle}>
                  {t('accessKeys.status')}
                </TableHead>
                <TableHead className={HIDE.buckets}>{t('accessKeys.buckets')}</TableHead>
                <TableHead
                  sortKey="description"
                  sort={sort}
                  onSort={toggle}
                  className={HIDE.description}
                >
                  {t('accessKeys.description')}
                </TableHead>
                <TableHead sortKey="created" sort={sort} onSort={toggle} className={HIDE.created}>
                  {t('accessKeys.created')}
                </TableHead>
                <TableHead>
                  <span className="sr-only">{t('common.actions')}</span>
                </TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {list.isPending && <TableSkeletonRows columns={SKELETON_COLS} />}
              {shown.map((k) => (
                <KeyRow key={k.accessKeyId} k={k} canManage={canManage} />
              ))}
            </TableBody>
          </Table>
          <TablePagination
            page={page}
            total={all.length}
            limit={limit}
            onPageChange={setPage}
            limitOptions={PAGE_SIZES}
            onLimitChange={(n) => {
              setLimit(n)
              setPage(1)
            }}
          />
        </Card>
      )}
      <Hint title={t('accessKeys.rolesTitle')}>{rich('accessKeys.rolesHint', { b: strong })}</Hint>
      {creating && (
        <CreateKeyModal
          onClose={() => setCreating(false)}
          onCreated={(k) => {
            setCreating(false)
            setCreated(k)
          }}
        />
      )}
      {created && <SecretModal created={created} onClose={() => setCreated(null)} />}
    </div>
  )
}

function KeyRow({ k, canManage }: { k: AccessKey; canManage: boolean }) {
  const { t, e } = useI18n()
  const confirm = useConfirm()
  const { show } = useErrorToast(`access-key-${k.accessKeyId}`)
  const queryClient = useQueryClient()
  const active = k.status === 'active'
  const toggle = useMutation({
    mutationFn: () => api.setAccessKeyStatus(k.accessKeyId, active ? 'disabled' : 'active'),
    onSuccess: () => {
      toast.success(
        active
          ? t('accessKeys.disabled', { id: k.accessKeyId })
          : t('accessKeys.enabled', { id: k.accessKeyId }),
      )
      void queryClient.invalidateQueries({ queryKey: keys.accessKeys })
    },
    onError: (error) => show(error, t('accessKeys.changeFailed')),
  })
  const remove = useMutation({
    mutationFn: () => api.deleteAccessKey(k.accessKeyId),
    onSuccess: () => {
      toast.success(t('accessKeys.deleted', { id: k.accessKeyId }))
      void queryClient.invalidateQueries({ queryKey: keys.accessKeys })
    },
    onError: (error) => show(error, t('accessKeys.deleteFailed')),
  })

  async function askDelete() {
    const ok = await confirm({
      title: t('accessKeys.deleteTitle'),
      description: t('accessKeys.deleteBody', { id: k.accessKeyId }),
      confirmLabel: t('accessKeys.deleteConfirm'),
      destructive: true,
    })
    if (ok) remove.mutate()
  }

  return (
    <TableRow className={!active ? 'text-muted-foreground' : undefined}>
      <TableCell>
        <div className="flex min-w-0 flex-col">
          <TableText value={k.accessKeyId} className="font-mono text-xs" />
          {/* No role column on a phone: the role reads under the ID. */}
          <span className="truncate text-xs text-muted-foreground md:hidden">
            {e('role', k.role)}
          </span>
        </div>
      </TableCell>
      <TableCell className={HIDE.role}>
        <Badge variant={ROLE_TONE[k.role] ?? 'secondary'}>{e('role', k.role)}</Badge>
      </TableCell>
      <TableCell>
        <div className="flex items-center gap-2">
          {canManage && (
            <ToggleSwitch
              checked={active}
              onChange={() => toggle.mutate()}
              disabled={toggle.isPending}
              label={t('common.enabledFor', { name: k.accessKeyId })}
            />
          )}
          <Badge variant={active ? 'success' : 'secondary'}>{e('keyStatus', k.status)}</Badge>
        </div>
      </TableCell>
      <TableCell className={HIDE.buckets}>
        <TableText
          value={
            k.bucketScope?.length
              ? k.bucketScope.join(t('common.listSeparator'))
              : t('accessKeys.allBuckets')
          }
          className={k.bucketScope?.length ? undefined : 'text-muted-foreground'}
        />
      </TableCell>
      <TableCell className={HIDE.description}>
        <TableText value={k.description} />
      </TableCell>
      <TableCell className={`${HIDE.created} text-muted-foreground`}>
        <RelativeTime iso={k.createdAt} />
      </TableCell>
      <TableCell className="text-right">
        {canManage && (
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button
                variant="ghost"
                size="sm"
                icon
                aria-label={t('accessKeys.actionsFor', { id: k.accessKeyId })}
                disabled={remove.isPending}
              >
                <MoreHorizontal className="size-4" aria-hidden />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              <DropdownMenuItem variant="destructive" onClick={() => void askDelete()}>
                <Trash2 aria-hidden />
                {t('common.delete')}
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
        )}
      </TableCell>
    </TableRow>
  )
}

function CreateKeyModal({
  onClose,
  onCreated,
}: {
  onClose: () => void
  onCreated: (k: CreatedKey) => void
}) {
  const { t } = useI18n()
  const { show } = useErrorToast('access-key-create')
  const queryClient = useQueryClient()
  const buckets = useQuery({ queryKey: keys.buckets, queryFn: api.buckets })
  const [role, setRole] = useState<Role>('read-write')
  const [description, setDescription] = useState('')
  const [scope, setScope] = useState<string[]>([])
  const descId = useId()
  const scopeId = useId()
  const create = useMutation({
    mutationFn: () =>
      api.createAccessKey({
        role,
        description: description.trim() || undefined,
        bucketScope: scope.length ? scope : undefined,
      }),
    onSuccess: (k) => {
      void queryClient.invalidateQueries({ queryKey: keys.accessKeys })
      toast.success(t('accessKeys.createdToast', { id: k.accessKeyId }))
      onCreated(k)
    },
    onError: (error) => show(error, t('accessKeys.createFailed')),
  })

  function submit(event: FormEvent) {
    event.preventDefault()
    create.mutate()
  }

  return (
    <Modal title={t('accessKeys.createTitle')} onClose={onClose}>
      <form onSubmit={submit} className="flex flex-col gap-4">
        <p className="text-sm text-muted-foreground">{t('accessKeys.createDescription')}</p>
        <div className="flex flex-col gap-2">
          <Label>{t('accessKeys.role')}</Label>
          <SegmentedTabs
            items={ROLES.map((r) => ({ value: r, label: t(`accessKeys.roles.${r}.label`) }))}
            value={role}
            onChange={setRole}
            aria-label={t('accessKeys.role')}
            collapsible={false}
            stretch
          />
          <p className="text-xs text-muted-foreground first-letter:uppercase">
            {t(`accessKeys.roles.${role}.hint`)}
          </p>
        </div>
        <div role="group" aria-labelledby={scopeId} className="flex min-w-0 flex-col gap-2">
          <Label id={scopeId}>{t('accessKeys.scope')}</Label>
          <p className="text-xs text-muted-foreground">{t('accessKeys.scopeHint')}</p>
          {buckets.isPending && (
            <span className="text-xs text-muted-foreground">{t('accessKeys.loadingBuckets')}</span>
          )}
          {buckets.data && buckets.data.buckets.length === 0 && (
            <span className="text-xs text-muted-foreground">{t('accessKeys.noBuckets')}</span>
          )}
          {buckets.data && buckets.data.buckets.length > 0 && (
            <div className="flex flex-wrap gap-x-6 gap-y-3 pt-1">
              {buckets.data.buckets.map((b) => (
                <label key={b.name} className="flex items-center gap-2 text-sm">
                  <Checkbox
                    checked={scope.includes(b.name)}
                    onCheckedChange={(v) =>
                      setScope((s) => (v === true ? [...s, b.name] : s.filter((x) => x !== b.name)))
                    }
                    aria-label={b.name}
                  />
                  {b.name}
                </label>
              ))}
            </div>
          )}
        </div>
        <div className="flex flex-col gap-2">
          <Label htmlFor={descId}>{t('accessKeys.description')}</Label>
          <Input
            id={descId}
            value={description}
            onChange={(e) => setDescription(e.target.value)}
            placeholder={t('accessKeys.descriptionPlaceholder')}
            maxLength={256}
          />
          <p className="text-xs text-muted-foreground">{t('accessKeys.descriptionHint')}</p>
        </div>
        <div className="flex items-center justify-between gap-2">
          <Button type="button" variant="outline" onClick={onClose}>
            {t('common.cancel')}
          </Button>
          <Button type="submit" loading={create.isPending}>
            {t('accessKeys.create')}
          </Button>
        </div>
      </form>
    </Modal>
  )
}

function SecretModal({ created, onClose }: { created: CreatedKey; onClose: () => void }) {
  const { t, e } = useI18n()
  return (
    <Modal title={t('accessKeys.secretTitle')} onClose={onClose}>
      <div className="flex flex-col gap-4">
        <p className="text-sm text-muted-foreground">
          {t('accessKeys.secretRole', { role: e('role', created.role) })}
        </p>
        <Alert variant="warning">
          <AlertTitle>{t('accessKeys.secretWarnTitle')}</AlertTitle>
          <AlertDescription>{t('accessKeys.secretWarnBody')}</AlertDescription>
        </Alert>
        <SecretField
          label={t('accessKeys.id')}
          value={created.accessKeyId}
          copyLabel={t('common.copy')}
        />
        <SecretField
          label={t('accessKeys.secretLabel')}
          value={created.secretAccessKey}
          copyLabel={t('accessKeys.copySecret')}
        />
        <div className="flex items-center justify-end gap-2">
          <Button onClick={onClose}>{t('accessKeys.secretStored')}</Button>
        </div>
      </div>
    </Modal>
  )
}

function SecretField({
  label,
  value,
  copyLabel,
}: {
  label: string
  value: string
  copyLabel: string
}) {
  return (
    <div className="flex flex-col gap-1.5">
      <span className="text-xs font-medium text-muted-foreground">{label}</span>
      <div className="flex items-center gap-2 rounded-xl border border-border bg-muted/40 py-1.5 pr-1.5 pl-3">
        <Code className="min-w-0 flex-1 bg-transparent px-0 text-sm">{value}</Code>
        <CopyButton text={value} label={copyLabel} />
      </div>
    </div>
  )
}
