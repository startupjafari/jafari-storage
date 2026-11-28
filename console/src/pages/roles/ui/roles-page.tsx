import { useId, useState, type FormEvent, type ReactNode } from 'react'
import { keepPreviousData, useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Eye, Link2, MoreHorizontal, Pencil, Plus, Trash2, UserCog } from 'lucide-react'
import { toast } from 'sonner'
import { api, keys } from 'shared/api/endpoints'
import type {
  Permission,
  PermissionInput,
  PrincipalKind,
  RbacAction,
  RbacRole,
  RoleBinding,
} from 'shared/api/types'
import { useErrorToast } from 'shared/lib'
import { cn } from 'shared/lib/utils'
import { useI18n, type Key } from 'shared/i18n'
import {
  Badge,
  Button,
  Card,
  Code,
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
  EmptyState,
  ErrorState,
  FieldError,
  Hint,
  Input,
  Label,
  Modal,
  PageHeader,
  RelativeTime,
  SegmentedTabs,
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
  useConfirm,
  useCursorPages,
} from 'shared/ui'
import { useCan } from 'entities/session'

const PAGE_SIZES = [20, 50, 100] as const
/** Roles offered in the binding window and the filter. */
const ROLE_CHOICES = 500
/** Shown per role in the list; the rest is counted. */
const SUMMARY = 4
/** Radix select items cannot have an empty value. */
const ANY = '*any*'
/** Every principal kind the console can bind, whether or not the node lists it. */
const KINDS: PrincipalKind[] = ['access-key', 'admin-user', 'oidc-user', 'oidc-group']
const NAME = /^[a-z0-9][a-z0-9._-]{0,62}$/
/** A filter select: as wide as its value (never cut), from the width StudentHub gives one. */
const FILTER = 'w-auto min-w-44 max-w-full'

type Section = 'roles' | 'bindings'

const code = (chunks: ReactNode) => <Code>{chunks}</Code>
const strong = (chunks: ReactNode) => (
  <strong className="font-medium text-foreground">{chunks}</strong>
)

/** `bucket/prefix*`, or nothing for an unscoped permission. */
function scopeOf(p: Permission | PermissionInput): string | null {
  if (!p.bucket && !p.prefix) return null
  return `${p.bucket ?? '*'}/${p.prefix ?? ''}*`
}

export function RolesPage() {
  const { t, rich } = useI18n()
  const canManage = useCan('admin:ManageRoles')
  const [section, setSection] = useState<Section>('roles')
  const [dialog, setDialog] = useState<
    { mode: 'create' } | { mode: 'edit' | 'view'; role: RbacRole } | null
  >(null)
  const [binding, setBinding] = useState(false)
  const [roleFilter, setRoleFilter] = useState(ANY)
  const [kindFilter, setKindFilter] = useState<PrincipalKind | typeof ANY>(ANY)
  const choices = useRoleChoices()
  const bindingPages = useCursorPages(PAGE_SIZES[2])

  // The header holds the sections and the one action of the open one; the bindings'
  // filters are the toolbar of their table (a header with sections, two filters and an
  // action wrapped onto a second row and cut the filters' labels).
  const actions = canManage ? (
    section === 'roles' ? (
      <Button size="md" onClick={() => setDialog({ mode: 'create' })}>
        <Plus aria-hidden />
        {t('roles.create')}
      </Button>
    ) : (
      <Button size="md" onClick={() => setBinding(true)}>
        <Plus aria-hidden />
        {t('roles.bind')}
      </Button>
    )
  ) : undefined

  const filters = (
    <>
      <Select
        value={roleFilter}
        onValueChange={(v) => {
          setRoleFilter(v)
          bindingPages.reset()
        }}
      >
        <SelectTrigger size="md" className={FILTER} aria-label={t('roles.filterRole')}>
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          <SelectItem value={ANY}>{t('roles.allRoles')}</SelectItem>
          {choices.data?.roles.map((r) => (
            <SelectItem key={r.name} value={r.name}>
              {r.name}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
      <KindFilter
        value={kindFilter}
        onChange={(v) => {
          setKindFilter(v)
          bindingPages.reset()
        }}
      />
    </>
  )

  return (
    <div className="flex min-h-0 w-full flex-1 flex-col gap-4">
      <PageHeader
        title={t('roles.title')}
        subtitle={t('roles.subtitle')}
        tabs={
          <SegmentedTabs<Section>
            items={[
              { value: 'roles', label: t('roles.roles') },
              { value: 'bindings', label: t('roles.bindings') },
            ]}
            value={section}
            onChange={setSection}
            aria-label={t('roles.sections')}
          />
        }
        actions={actions}
      />
      {section === 'roles' ? (
        <RolesTable canManage={canManage} onOpen={(mode, role) => setDialog({ mode, role })} />
      ) : (
        <BindingsTable
          canManage={canManage}
          role={roleFilter === ANY ? undefined : roleFilter}
          kind={kindFilter === ANY ? undefined : kindFilter}
          pages={bindingPages}
          toolbar={filters}
        />
      )}
      <Hint title={t('roles.hintTitle')}>{rich('roles.hint', { b: strong, code })}</Hint>
      {dialog && (
        <RoleModal
          mode={dialog.mode}
          role={dialog.mode === 'create' ? undefined : dialog.role}
          onClose={() => setDialog(null)}
        />
      )}
      {binding && <BindingModal onClose={() => setBinding(false)} />}
    </div>
  )
}

function KindFilter({
  value,
  onChange,
}: {
  value: PrincipalKind | typeof ANY
  onChange: (value: PrincipalKind | typeof ANY) => void
}) {
  const { t, e } = useI18n()
  return (
    <Select value={value} onValueChange={(v) => onChange(v as PrincipalKind | typeof ANY)}>
      <SelectTrigger size="md" className={FILTER} aria-label={t('roles.filterKind')}>
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        <SelectItem value={ANY}>{t('roles.allKinds')}</SelectItem>
        {KINDS.map((k) => (
          <SelectItem key={k} value={k}>
            {e('principalKind', k)}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  )
}

// Name · type · description · permissions · menu. On a phone: the name (type under it).
const ROLE_COLS = ['22%', '12%', '26%', 'calc(40% - 3.5rem)', '3.5rem'] as const
const ROLE_COLS_NARROW = ['calc(100% - 3.5rem)', '0', '0', '0', '3.5rem'] as const
const ROLE_HIDE = 'hidden md:table-cell'
const ROLE_SKELETON = [undefined, ROLE_HIDE, ROLE_HIDE, ROLE_HIDE, undefined]

function RolesTable({
  canManage,
  onOpen,
}: {
  canManage: boolean
  onOpen: (mode: 'edit' | 'view', role: RbacRole) => void
}) {
  const { t } = useI18n()
  const pages = useCursorPages(PAGE_SIZES[2])
  const roles = useQuery({
    queryKey: [...keys.roles, { after: pages.after, limit: pages.limit }],
    queryFn: () => api.roles({ after: pages.after, limit: pages.limit }),
    placeholderData: keepPreviousData,
  })
  const list = roles.data?.roles ?? []

  if (roles.isError) return <ErrorState error={roles.error} onRetry={() => void roles.refetch()} />
  if (!roles.isPending && list.length === 0 && pages.page === 1) {
    return (
      <EmptyState
        icon={<UserCog className="size-6" aria-hidden />}
        title={t('roles.emptyTitle')}
        description={t('roles.emptyDescription')}
      />
    )
  }
  return (
    <Card className="flex min-h-0 flex-1 flex-col gap-0 py-0">
      <Table fixed scrollBody fill cols={ROLE_COLS} colsNarrow={ROLE_COLS_NARROW}>
        <TableHeader>
          <TableRow>
            <TableHead>{t('roles.name')}</TableHead>
            <TableHead className={ROLE_HIDE}>{t('roles.kind')}</TableHead>
            <TableHead className={ROLE_HIDE}>{t('roles.description')}</TableHead>
            <TableHead className={ROLE_HIDE}>{t('roles.permissions')}</TableHead>
            <TableHead>
              <span className="sr-only">{t('common.actions')}</span>
            </TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {roles.isPending && <TableSkeletonRows columns={ROLE_SKELETON} />}
          {list.map((role) => (
            <RoleRow
              key={role.name}
              role={role}
              editable={canManage && !role.builtin}
              onOpen={(mode) => onOpen(mode, role)}
            />
          ))}
        </TableBody>
      </Table>
      <TableCursorPagination
        page={pages.page}
        rows={list.length}
        nextCursor={roles.data?.next}
        onPrev={pages.prev}
        onNext={pages.next}
        limit={pages.limit}
        limitOptions={PAGE_SIZES}
        onLimitChange={pages.setLimit}
      />
    </Card>
  )
}

function RoleRow({
  role,
  editable,
  onOpen,
}: {
  role: RbacRole
  editable: boolean
  onOpen: (mode: 'edit' | 'view') => void
}) {
  const { t } = useI18n()
  const confirm = useConfirm()
  const { show } = useErrorToast(`role-${role.name}`)
  const queryClient = useQueryClient()
  const remove = useMutation({
    mutationFn: () => api.deleteRole(role.name),
    onSuccess: () => {
      toast.success(t('roles.deleted', { name: role.name }))
      void queryClient.invalidateQueries({ queryKey: keys.roles })
    },
    onError: (error) => show(error, t('roles.deleteFailed')),
  })
  const shown = role.permissions.slice(0, SUMMARY)
  const more = role.permissions.length - shown.length
  const kind = (
    <Badge variant={role.builtin ? 'secondary' : 'info'}>
      {role.builtin ? t('roles.builtin') : t('roles.custom')}
    </Badge>
  )

  async function askDelete() {
    const ok = await confirm({
      title: t('roles.deleteTitle'),
      description: t('roles.deleteBody', { name: role.name }),
      confirmLabel: t('roles.deleteConfirm'),
      destructive: true,
    })
    if (ok) remove.mutate()
  }

  return (
    <TableRow
      onClick={() => onOpen(editable ? 'edit' : 'view')}
      className="cursor-pointer align-top hover:bg-muted/40"
    >
      <TableCell>
        <div className="flex min-w-0 flex-col items-start gap-1">
          <TableText value={role.name} className="font-mono text-xs font-medium" />
          {/* No type column on a phone: the badge reads under the name. */}
          <span className="md:hidden">{kind}</span>
        </div>
      </TableCell>
      <TableCell className={ROLE_HIDE}>{kind}</TableCell>
      <TableCell className={ROLE_HIDE}>
        <TableText value={role.description} />
      </TableCell>
      <TableCell className={ROLE_HIDE}>
        {role.permissions.length === 0 ? (
          <span className="text-muted-foreground">{t('ui.tableEmpty')}</span>
        ) : (
          <ul className="flex min-w-0 flex-col gap-1">
            {shown.map((p, i) => (
              <li key={i} className="flex min-w-0 flex-wrap items-center gap-1.5">
                <Code>{p.action}</Code>
                {scopeOf(p) && (
                  <span className="text-xs break-all text-muted-foreground">{scopeOf(p)}</span>
                )}
              </li>
            ))}
            {more > 0 && (
              <li className="text-xs text-muted-foreground">{t('roles.more', { count: more })}</li>
            )}
          </ul>
        )}
      </TableCell>
      <TableCell className="text-right">
        <DropdownMenu>
          <DropdownMenuTrigger asChild>
            <Button
              variant="ghost"
              size="sm"
              icon
              aria-label={t('roles.actionsFor', { name: role.name })}
              disabled={remove.isPending}
              onClick={(ev) => ev.stopPropagation()}
            >
              <MoreHorizontal className="size-4" aria-hidden />
            </Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end" onClick={(ev) => ev.stopPropagation()}>
            {editable ? (
              <>
                <DropdownMenuItem onClick={() => onOpen('edit')}>
                  <Pencil aria-hidden />
                  {t('roles.edit')}
                </DropdownMenuItem>
                <DropdownMenuSeparator />
                <DropdownMenuItem variant="destructive" onClick={() => void askDelete()}>
                  <Trash2 aria-hidden />
                  {t('common.delete')}
                </DropdownMenuItem>
              </>
            ) : (
              <DropdownMenuItem onClick={() => onOpen('view')}>
                <Eye aria-hidden />
                {t('common.view')}
              </DropdownMenuItem>
            )}
          </DropdownMenuContent>
        </DropdownMenu>
      </TableCell>
    </TableRow>
  )
}

interface Row {
  action: string
  bucket: string
  prefix: string
}

const emptyRow = (): Row => ({ action: '', bucket: '', prefix: '' })

function RoleModal({
  mode,
  role,
  onClose,
}: {
  mode: 'create' | 'edit' | 'view'
  role?: RbacRole
  onClose: () => void
}) {
  const { t, e } = useI18n()
  const { show } = useErrorToast('role-form')
  const queryClient = useQueryClient()
  const vocabulary = useQuery({
    queryKey: keys.rbacActions,
    queryFn: api.rbacActions,
    staleTime: Infinity,
  })
  const [name, setName] = useState('')
  const [description, setDescription] = useState(role?.description ?? '')
  const [rows, setRows] = useState<Row[]>(() =>
    role?.permissions.length
      ? role.permissions.map((p) => ({
          action: p.action,
          bucket: p.bucket ?? '',
          prefix: p.prefix ?? '',
        }))
      : [emptyRow()],
  )
  const [submitted, setSubmitted] = useState(false)
  const ids = { name: useId(), desc: useId(), perms: useId() }
  const readOnly = mode === 'view'
  const actions = vocabulary.data?.actions ?? []
  const byName = new Map(actions.map((a) => [a.name, a]))
  const scopable = (action: string) => byName.get(action)?.scopable ?? false

  const nameError: Key | null =
    mode !== 'create'
      ? null
      : !name.trim()
        ? 'roles.errorNameEmpty'
        : !NAME.test(name.trim())
          ? 'roles.errorName'
          : null
  const permsError: Key | null =
    rows.length === 0
      ? 'roles.errorNoPermissions'
      : rows.some((r) => !r.action)
        ? 'roles.errorAction'
        : null

  const permissions = (): PermissionInput[] =>
    rows.map((r) => {
      const p: PermissionInput = { action: r.action }
      if (scopable(r.action) && r.bucket.trim()) p.bucket = r.bucket.trim()
      if (scopable(r.action) && r.prefix) p.prefix = r.prefix
      return p
    })

  const save = useMutation({
    mutationFn: () => {
      const desc = description.trim() || undefined
      return mode === 'create'
        ? api.createRole({ name: name.trim(), description: desc, permissions: permissions() })
        : api.updateRole(role?.name ?? '', { description: desc, permissions: permissions() })
    },
    onSuccess: (saved) => {
      void queryClient.invalidateQueries({ queryKey: keys.roles })
      toast.success(
        mode === 'create'
          ? t('roles.createdToast', { name: saved.name })
          : t('roles.saved', { name: saved.name }),
      )
      onClose()
    },
    onError: (error) =>
      show(error, mode === 'create' ? t('roles.createFailed') : t('roles.saveFailed')),
  })

  function submit(event: FormEvent) {
    event.preventDefault()
    setSubmitted(true)
    if (nameError || permsError) return
    save.mutate()
  }

  const update = (i: number, patch: Partial<Row>) =>
    setRows((all) => all.map((r, j) => (j === i ? { ...r, ...patch } : r)))
  const title =
    mode === 'create'
      ? t('roles.createTitle')
      : mode === 'edit'
        ? t('roles.editTitle', { name: role?.name ?? '' })
        : t('roles.viewTitle', { name: role?.name ?? '' })

  return (
    <Modal title={title} onClose={onClose} size="2xl">
      {readOnly ? (
        <div className="flex flex-col gap-4">
          <p className="text-sm text-muted-foreground">
            {role?.builtin ? t('roles.viewDescription') : t('roles.viewOnlyDescription')}
          </p>
          {role?.description && <p className="text-sm">{role.description}</p>}
          <ul className="flex flex-col gap-1.5" aria-label={t('roles.permissions')}>
            {role?.permissions.map((p, i) => (
              <li key={i} className="flex flex-wrap items-center gap-2">
                <Code>{p.action}</Code>
                {byName.get(p.action) && (
                  <span className="text-xs text-muted-foreground">
                    {e('plane', byName.get(p.action)?.plane ?? '')}
                  </span>
                )}
                {scopeOf(p) && (
                  <span className="text-xs break-all text-muted-foreground">{scopeOf(p)}</span>
                )}
              </li>
            ))}
          </ul>
        </div>
      ) : (
        <form onSubmit={submit} className="flex flex-col gap-4" noValidate>
          <p className="text-sm text-muted-foreground">{t('roles.dialogDescription')}</p>
          {mode === 'create' && (
            <div className="flex flex-col gap-2">
              <Label htmlFor={ids.name}>{t('roles.name')}</Label>
              <Input
                id={ids.name}
                value={name}
                onChange={(ev) => setName(ev.target.value)}
                placeholder={t('roles.namePlaceholder')}
                maxLength={63}
                autoComplete="off"
                spellCheck={false}
                aria-invalid={submitted && nameError ? true : undefined}
              />
              <p className="text-xs text-muted-foreground">{t('roles.nameHint')}</p>
              <FieldError>{submitted && nameError ? t(nameError) : null}</FieldError>
            </div>
          )}
          <div className="flex flex-col gap-2">
            <Label htmlFor={ids.desc}>{t('roles.description')}</Label>
            <Input
              id={ids.desc}
              value={description}
              onChange={(ev) => setDescription(ev.target.value)}
              maxLength={512}
            />
            <p className="text-xs text-muted-foreground">{t('roles.descriptionHint')}</p>
          </div>
          <div role="group" aria-labelledby={ids.perms} className="flex min-w-0 flex-col gap-2">
            <Label id={ids.perms}>{t('roles.permissions')}</Label>
            <p className="text-xs text-muted-foreground">{t('roles.permissionsHint')}</p>
            {vocabulary.isError && (
              <ErrorState error={vocabulary.error} onRetry={() => void vocabulary.refetch()} />
            )}
            {rows.map((row, i) => (
              <PermissionRow
                key={i}
                index={i + 1}
                row={row}
                actions={actions}
                scopable={scopable(row.action)}
                invalid={submitted && !row.action}
                onChange={(patch) => update(i, patch)}
                onRemove={() => setRows((all) => all.filter((_, j) => j !== i))}
              />
            ))}
            <Button
              type="button"
              variant="outline"
              size="sm"
              className="self-start"
              onClick={() => setRows((all) => [...all, emptyRow()])}
            >
              <Plus aria-hidden />
              {t('roles.addPermission')}
            </Button>
            <FieldError>{submitted && permsError ? t(permsError) : null}</FieldError>
          </div>
          <div className="flex items-center justify-between gap-2">
            <Button type="button" variant="outline" onClick={onClose}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" loading={save.isPending}>
              {mode === 'create' ? t('roles.create') : t('roles.save')}
            </Button>
          </div>
        </form>
      )}
    </Modal>
  )
}

function PermissionRow({
  index,
  row,
  actions,
  scopable,
  invalid,
  onChange,
  onRemove,
}: {
  index: number
  row: Row
  actions: RbacAction[]
  scopable: boolean
  invalid: boolean
  onChange: (patch: Partial<Row>) => void
  onRemove: () => void
}) {
  const { t, e } = useI18n()
  // A stored action the vocabulary does not list (yet) stays selectable.
  const known = actions.some((a) => a.name === row.action)
  return (
    <div className="grid grid-cols-1 gap-2 rounded-xl border border-border p-3 sm:grid-cols-[minmax(0,1.3fr)_minmax(0,1fr)_minmax(0,1fr)_auto] sm:items-center">
      <Select value={row.action} onValueChange={(v) => onChange({ action: v })}>
        <SelectTrigger
          size="md"
          aria-label={t('roles.actionN', { n: index })}
          aria-invalid={invalid || undefined}
        >
          <SelectValue placeholder={t('common.choose')} />
        </SelectTrigger>
        <SelectContent>
          {!known && row.action && <SelectItem value={row.action}>{row.action}</SelectItem>}
          {actions.map((a) => (
            <SelectItem key={a.name} value={a.name}>
              <span className="flex items-center gap-2">
                <span className="font-mono text-xs">{a.name}</span>
                <span className="text-xs text-muted-foreground">{e('plane', a.plane)}</span>
              </span>
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
      <Input
        size="md"
        aria-label={t('roles.bucketN', { n: index })}
        placeholder={scopable ? t('roles.bucketPlaceholder') : t('roles.notScopable')}
        value={scopable ? row.bucket : ''}
        disabled={!scopable}
        onChange={(ev) => onChange({ bucket: ev.target.value })}
        spellCheck={false}
      />
      <Input
        size="md"
        aria-label={t('roles.prefixN', { n: index })}
        placeholder={scopable ? t('roles.prefixPlaceholder') : t('roles.notScopable')}
        value={scopable ? row.prefix : ''}
        disabled={!scopable}
        onChange={(ev) => onChange({ prefix: ev.target.value })}
        spellCheck={false}
      />
      <Button
        type="button"
        variant="ghost"
        size="md"
        icon
        aria-label={t('roles.removePermission', { n: index })}
        onClick={onRemove}
      >
        <Trash2 aria-hidden />
      </Button>
    </div>
  )
}

/** Every role (one large page) for the binding window and the filter. */
function useRoleChoices() {
  return useQuery({
    queryKey: [...keys.roles, 'choices'],
    queryFn: () => api.roles({ limit: ROLE_CHOICES }),
    staleTime: 30_000,
  })
}

// Principal · role · bound by · created · menu. On a phone: principal and role.
const BINDING_COLS = ['36%', '22%', '22%', 'calc(20% - 3.5rem)', '3.5rem'] as const
const BINDING_COLS_NARROW = ['calc(60% - 3.5rem)', '40%', '0', '0', '3.5rem'] as const
const BINDING_HIDE = 'hidden md:table-cell'
const BINDING_SKELETON = [undefined, undefined, BINDING_HIDE, BINDING_HIDE, undefined]

function BindingsTable({
  canManage,
  role,
  kind,
  pages,
  toolbar,
}: {
  canManage: boolean
  role: string | undefined
  kind: PrincipalKind | undefined
  pages: ReturnType<typeof useCursorPages>
  /** The toolbar on top of the table: it stays when a filter leaves nothing to show. */
  toolbar: ReactNode
}) {
  const { t } = useI18n()
  const after = pages.after === undefined ? undefined : Number(pages.after)
  const filters = { role, principalKind: kind, after, limit: pages.limit }
  const bindings = useQuery({
    queryKey: keys.bindings(filters),
    queryFn: () => api.bindings(filters),
    placeholderData: keepPreviousData,
  })
  const list = bindings.data?.bindings ?? []
  const next = bindings.data?.next

  const empty = !bindings.isPending && list.length === 0 && pages.page === 1
  return (
    <Card className="flex min-h-0 flex-1 flex-col gap-0 py-0">
      <div className="flex flex-wrap items-center gap-2 border-b border-border px-4 py-2">
        {toolbar}
      </div>
      {bindings.isError ? (
        <ErrorState
          className="p-4"
          error={bindings.error}
          onRetry={() => void bindings.refetch()}
        />
      ) : empty ? (
        <EmptyState
          className="m-4"
          icon={<Link2 className="size-6" aria-hidden />}
          title={
            kind
              ? t('roles.noBindingsFiltered')
              : role
                ? t('roles.noBindingsForRole', { role })
                : t('roles.noBindingsTitle')
          }
          description={t('roles.noBindingsDescription')}
        />
      ) : (
        <>
          <Table fixed scrollBody fill cols={BINDING_COLS} colsNarrow={BINDING_COLS_NARROW}>
            <TableHeader>
              <TableRow>
                <TableHead>{t('roles.principal')}</TableHead>
                <TableHead>{t('roles.role')}</TableHead>
                <TableHead className={BINDING_HIDE}>{t('roles.boundBy')}</TableHead>
                <TableHead className={BINDING_HIDE}>{t('roles.created')}</TableHead>
                <TableHead>
                  <span className="sr-only">{t('common.actions')}</span>
                </TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {bindings.isPending && <TableSkeletonRows columns={BINDING_SKELETON} />}
              {list.map((b) => (
                <BindingRow key={b.id} b={b} canManage={canManage} />
              ))}
            </TableBody>
          </Table>
          <TableCursorPagination
            page={pages.page}
            rows={list.length}
            nextCursor={next === null || next === undefined ? null : String(next)}
            onPrev={pages.prev}
            onNext={pages.next}
            limit={pages.limit}
            limitOptions={PAGE_SIZES}
            onLimitChange={pages.setLimit}
          />
        </>
      )}
    </Card>
  )
}

function BindingRow({ b, canManage }: { b: RoleBinding; canManage: boolean }) {
  const { t, e } = useI18n()
  const confirm = useConfirm()
  const { show } = useErrorToast(`binding-${b.id}`)
  const queryClient = useQueryClient()
  const remove = useMutation({
    mutationFn: () => api.deleteBinding(b.id),
    onSuccess: () => {
      toast.success(t('roles.unbound', { role: b.role, principal: b.principalId }))
      void queryClient.invalidateQueries({ queryKey: keys.bindingsAll })
    },
    onError: (error) => show(error, t('roles.unbindFailed')),
  })

  async function askRemove() {
    const ok = await confirm({
      title: t('roles.unbindTitle'),
      description: t('roles.unbindBody', { role: b.role, principal: b.principalId }),
      confirmLabel: t('roles.unbind'),
      destructive: true,
    })
    if (ok) remove.mutate()
  }

  return (
    <TableRow>
      <TableCell>
        <div className="flex min-w-0 flex-col items-start gap-1">
          <TableText value={b.principalId} className="font-mono text-xs" />
          <Badge variant={b.principalKind === 'admin-user' ? 'info' : 'secondary'}>
            {e('principalKind', b.principalKind)}
          </Badge>
        </div>
      </TableCell>
      <TableCell>
        <TableText value={b.role} className="font-mono text-xs" />
      </TableCell>
      <TableCell className={BINDING_HIDE}>
        <TableText value={b.createdBy} />
      </TableCell>
      <TableCell className={cn(BINDING_HIDE, 'text-muted-foreground')}>
        <RelativeTime iso={b.createdAt} />
      </TableCell>
      <TableCell className="text-right">
        {canManage && (
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button
                variant="ghost"
                size="sm"
                icon
                aria-label={t('roles.bindingActionsFor', {
                  role: b.role,
                  principal: b.principalId,
                })}
                disabled={remove.isPending}
              >
                <MoreHorizontal className="size-4" aria-hidden />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              <DropdownMenuItem variant="destructive" onClick={() => void askRemove()}>
                <Trash2 aria-hidden />
                {t('roles.unbind')}
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
        )}
      </TableCell>
    </TableRow>
  )
}

const KIND_HINT: Record<PrincipalKind, Key> = {
  'access-key': 'roles.principalHintKey',
  'oidc-user': 'roles.principalHintUser',
  'oidc-group': 'roles.principalHintGroup',
  'admin-user': 'roles.principalHintAdminUser',
}

function BindingModal({ onClose }: { onClose: () => void }) {
  const { t, e } = useI18n()
  const { show } = useErrorToast('binding-form')
  const queryClient = useQueryClient()
  const choices = useRoleChoices()
  const [role, setRole] = useState('')
  const [kind, setKind] = useState<PrincipalKind>('oidc-group')
  const [principal, setPrincipal] = useState('')
  const [submitted, setSubmitted] = useState(false)
  const ids = { role: useId(), kind: useId(), principal: useId(), users: useId() }
  // Console users are offered by name; the field still takes any username.
  const users = useQuery({
    queryKey: keys.users({ limit: 200 }),
    queryFn: () => api.users({ limit: 200 }),
    enabled: kind === 'admin-user',
    staleTime: 30_000,
  })
  const roleError = !role ? t('roles.errorRole') : null
  const principalError = !principal.trim() ? t('roles.errorPrincipal') : null

  const create = useMutation({
    mutationFn: () =>
      api.createBinding({ role, principalKind: kind, principalId: principal.trim() }),
    onSuccess: (b) => {
      void queryClient.invalidateQueries({ queryKey: keys.bindingsAll })
      toast.success(t('roles.bound', { role: b.role, principal: b.principalId }))
      onClose()
    },
    onError: (error) => show(error, t('roles.bindFailed')),
  })

  function submit(event: FormEvent) {
    event.preventDefault()
    setSubmitted(true)
    if (roleError || principalError) return
    create.mutate()
  }

  return (
    <Modal title={t('roles.bindTitle')} onClose={onClose}>
      <form onSubmit={submit} className="flex flex-col gap-4" noValidate>
        <p className="text-sm text-muted-foreground">{t('roles.bindDescription')}</p>
        <div className="flex flex-col gap-2">
          <Label htmlFor={ids.role}>{t('roles.role')}</Label>
          <Select value={role} onValueChange={setRole}>
            <SelectTrigger id={ids.role} aria-invalid={submitted && roleError ? true : undefined}>
              <SelectValue placeholder={t('common.choose')} />
            </SelectTrigger>
            <SelectContent>
              {choices.data?.roles.map((r) => (
                <SelectItem key={r.name} value={r.name}>
                  {r.name}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
          <FieldError>{submitted ? roleError : null}</FieldError>
        </div>
        <div className="flex flex-col gap-2">
          <Label id={ids.kind}>{t('roles.principalKind')}</Label>
          <SegmentedTabs
            items={KINDS.map((k) => ({ value: k, label: e('principalKind', k) }))}
            value={kind}
            onChange={setKind}
            aria-label={t('roles.principalKind')}
            stretch
          />
          <p className="text-xs text-muted-foreground">{t(KIND_HINT[kind])}</p>
        </div>
        <div className="flex flex-col gap-2">
          <Label htmlFor={ids.principal}>{t('roles.principalId')}</Label>
          <Input
            id={ids.principal}
            value={principal}
            onChange={(ev) => setPrincipal(ev.target.value)}
            maxLength={256}
            autoComplete="off"
            spellCheck={false}
            list={kind === 'admin-user' ? ids.users : undefined}
            aria-invalid={submitted && principalError ? true : undefined}
          />
          {kind === 'admin-user' && users.data && (
            <datalist id={ids.users}>
              {users.data.users.map((u) => (
                <option key={u.username} value={u.username}>
                  {u.displayName ?? u.username}
                </option>
              ))}
            </datalist>
          )}
          <FieldError>{submitted ? principalError : null}</FieldError>
        </div>
        <div className="flex items-center justify-between gap-2">
          <Button type="button" variant="outline" onClick={onClose}>
            {t('common.cancel')}
          </Button>
          <Button type="submit" loading={create.isPending}>
            {t('roles.bind')}
          </Button>
        </div>
      </form>
    </Modal>
  )
}
