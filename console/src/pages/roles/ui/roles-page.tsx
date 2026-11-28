import { useId, useState, type FormEvent, type ReactNode } from 'react'
import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Eye, Link2, Pencil, Plus, Trash2, UserCog } from 'lucide-react'
import { api, keys } from 'shared/api/endpoints'
import type {
  Permission,
  PermissionInput,
  PrincipalKind,
  RbacAction,
  RbacRole,
  RoleBinding,
} from 'shared/api/types'
import { Page, PageHeader } from 'shared/ui/legacy/page-header'
import { SectionPanel } from 'shared/ui/legacy/section-panel'
import { Badge } from 'shared/ui/legacy/badge'
import { Button } from 'shared/ui/legacy/button'
import { Input } from 'shared/ui/legacy/input'
import { Field } from 'shared/ui/legacy/field'
import { Label } from 'shared/ui/legacy/label'
import { FieldError } from 'shared/ui/legacy/field-error'
import { SegmentedTabs } from 'shared/ui/legacy/segmented-tabs'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from 'shared/ui/legacy/select'
import { EmptyState } from 'shared/ui/legacy/empty-state'
import {
  ActionLabel,
  Table,
  TableActions,
  TableBody,
  TableCell,
  TableContainer,
  TableHead,
  TableHeader,
  TableRow,
} from 'shared/ui/legacy/table'
import { ErrorState, LoadingState } from 'shared/ui/legacy/query-state'
import { Code, Hint, None, RelativeTime } from 'shared/ui/legacy/legacy-data'
import { ConfirmDialog, Modal } from 'shared/ui/legacy/legacy-dialog'
import { useToast } from 'shared/ui/legacy/legacy-toast'
import { useI18n, type Key } from 'shared/i18n'

const PAGE = 100
/** Roles offered in the binding dialog and the filter. */
const ROLE_CHOICES = 500
/** Shown per role in the list; the rest is counted. */
const SUMMARY = 4
/** Radix select items cannot have an empty value. */
const ANY = '*any*'
const KINDS: PrincipalKind[] = ['access-key', 'oidc-user', 'oidc-group']
const NAME = /^[a-z0-9][a-z0-9._-]{0,62}$/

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
  const [dialog, setDialog] = useState<
    { mode: 'create' } | { mode: 'edit' | 'view'; role: RbacRole } | null
  >(null)
  const [binding, setBinding] = useState(false)
  const roles = useInfiniteQuery({
    queryKey: keys.roles,
    queryFn: ({ pageParam }) => api.roles({ after: pageParam ?? undefined, limit: PAGE }),
    initialPageParam: null as string | null,
    getNextPageParam: (last) => last.next ?? undefined,
  })
  const list = roles.data?.pages.flatMap((p) => p.roles) ?? []

  return (
    <Page>
      <PageHeader title={t('roles.title')} subtitle={t('roles.subtitle')} />
      <SectionPanel
        icon={<UserCog aria-hidden />}
        title={t('roles.roles')}
        subtitle={t('roles.rolesSubtitle')}
        actions={
          <Button size="sm" onClick={() => setDialog({ mode: 'create' })}>
            <Plus aria-hidden />
            {t('roles.create')}
          </Button>
        }
        flush
      >
        {roles.isPending ? (
          <div className="p-4">
            <LoadingState shape="table" />
          </div>
        ) : roles.isError ? (
          <ErrorState className="m-4" error={roles.error} onRetry={() => void roles.refetch()} />
        ) : list.length === 0 ? (
          <EmptyState
            className="m-4"
            icon={<UserCog />}
            title={t('roles.emptyTitle')}
            description={t('roles.emptyDescription')}
          />
        ) : (
          <>
            <TableContainer label={t('roles.roles')}>
              <Table>
                <TableHeader>
                  <TableRow>
                    <TableHead>{t('roles.name')}</TableHead>
                    <TableHead className="hidden sm:table-cell">{t('roles.kind')}</TableHead>
                    <TableHead className="hidden lg:table-cell">{t('roles.description')}</TableHead>
                    <TableHead className="hidden md:table-cell">{t('roles.permissions')}</TableHead>
                    <TableHead>
                      <span className="sr-only">{t('common.actions')}</span>
                    </TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {list.map((role) => (
                    <RoleRow
                      key={role.name}
                      role={role}
                      onOpen={(mode) => setDialog({ mode, role })}
                    />
                  ))}
                </TableBody>
              </Table>
            </TableContainer>
            {roles.hasNextPage && (
              <div className="flex justify-end border-t border-border px-4 py-2.5">
                <Button
                  variant="outline"
                  size="sm"
                  onClick={() => void roles.fetchNextPage()}
                  loading={roles.isFetchingNextPage}
                >
                  {t('common.loadMore')}
                </Button>
              </div>
            )}
          </>
        )}
      </SectionPanel>
      <BindingsPanel onBind={() => setBinding(true)} />
      <Hint title={t('roles.hintTitle')}>{rich('roles.hint', { b: strong, code })}</Hint>
      {dialog && (
        <RoleDialog
          mode={dialog.mode}
          role={dialog.mode === 'create' ? undefined : dialog.role}
          onClose={() => setDialog(null)}
        />
      )}
      {binding && <BindingDialog onClose={() => setBinding(false)} />}
    </Page>
  )
}

function RoleRow({ role, onOpen }: { role: RbacRole; onOpen: (mode: 'edit' | 'view') => void }) {
  const { t, rich } = useI18n()
  const toast = useToast()
  const queryClient = useQueryClient()
  const [confirmDelete, setConfirmDelete] = useState(false)
  const remove = useMutation({
    mutationFn: () => api.deleteRole(role.name),
    onSuccess: () => {
      toast.success(t('roles.deleted', { name: role.name }))
      void queryClient.invalidateQueries({ queryKey: keys.roles })
    },
    onError: (error) => toast.error(error, t('roles.deleteFailed')),
    onSettled: () => setConfirmDelete(false),
  })
  const shown = role.permissions.slice(0, SUMMARY)
  const more = role.permissions.length - shown.length
  return (
    <TableRow className="align-top">
      <TableCell>
        <Code>{role.name}</Code>
      </TableCell>
      <TableCell className="hidden sm:table-cell">
        <Badge variant={role.builtin ? 'secondary' : 'info'}>
          {role.builtin ? t('roles.builtin') : t('roles.custom')}
        </Badge>
      </TableCell>
      <TableCell className="hidden max-w-72 break-words lg:table-cell">
        {role.description ?? <None />}
      </TableCell>
      <TableCell className="hidden md:table-cell">
        {role.permissions.length === 0 ? (
          <None />
        ) : (
          <ul className="flex flex-col gap-1">
            {shown.map((p, i) => (
              <li key={i} className="flex flex-wrap items-center gap-1.5">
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
      <TableCell>
        <TableActions>
          {role.builtin ? (
            <Button
              variant="outline"
              size="sm"
              onClick={() => onOpen('view')}
              aria-label={t('roles.viewRole', { name: role.name })}
            >
              <Eye aria-hidden />
              <ActionLabel>{t('common.view')}</ActionLabel>
            </Button>
          ) : (
            <>
              <Button
                variant="outline"
                size="sm"
                onClick={() => onOpen('edit')}
                aria-label={t('roles.editRole', { name: role.name })}
              >
                <Pencil aria-hidden />
                <ActionLabel>{t('roles.edit')}</ActionLabel>
              </Button>
              <Button
                variant="destructive"
                size="sm"
                onClick={() => setConfirmDelete(true)}
                disabled={remove.isPending}
                aria-label={t('roles.deleteRole', { name: role.name })}
              >
                <Trash2 aria-hidden />
                <ActionLabel>{t('common.delete')}</ActionLabel>
              </Button>
            </>
          )}
        </TableActions>
        {confirmDelete && (
          <ConfirmDialog
            title={t('roles.deleteTitle')}
            confirmLabel={t('roles.deleteConfirm')}
            danger
            busy={remove.isPending}
            onCancel={() => setConfirmDelete(false)}
            onConfirm={() => remove.mutate()}
          >
            {rich('roles.deleteBody', { name: role.name, code })}
          </ConfirmDialog>
        )}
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

function RoleDialog({
  mode,
  role,
  onClose,
}: {
  mode: 'create' | 'edit' | 'view'
  role?: RbacRole
  onClose: () => void
}) {
  const { t, e } = useI18n()
  const toast = useToast()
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
  const [tried, setTried] = useState(false)
  const ids = {
    form: useId(),
    name: useId(),
    desc: useId(),
    perms: useId(),
    nameError: useId(),
    permsError: useId(),
  }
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
      toast.error(error, mode === 'create' ? t('roles.createFailed') : t('roles.saveFailed')),
  })

  function submit(event: FormEvent) {
    event.preventDefault()
    setTried(true)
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
    <Modal
      title={title}
      description={readOnly ? t('roles.viewDescription') : t('roles.dialogDescription')}
      onClose={onClose}
      wide
      footer={
        readOnly ? (
          <>
            <span />
            <Button onClick={onClose}>{t('common.close')}</Button>
          </>
        ) : (
          <>
            <Button variant="outline" onClick={onClose} disabled={save.isPending}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" form={ids.form} loading={save.isPending}>
              {mode === 'create' ? t('roles.create') : t('roles.save')}
            </Button>
          </>
        )
      }
    >
      {readOnly ? (
        <div className="flex flex-col gap-4">
          {role?.description && <p className="text-sm text-muted-foreground">{role.description}</p>}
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
        <form id={ids.form} onSubmit={submit} className="flex flex-col gap-5" noValidate>
          {mode === 'create' && (
            <Field
              id={ids.name}
              label={t('roles.name')}
              hint={t('roles.nameHint')}
              error={tried && nameError ? t(nameError) : null}
              errorId={ids.nameError}
            >
              <Input
                id={ids.name}
                value={name}
                onChange={(ev) => setName(ev.target.value)}
                placeholder={t('roles.namePlaceholder')}
                maxLength={63}
                autoComplete="off"
                spellCheck={false}
                aria-invalid={tried && nameError ? true : undefined}
                aria-describedby={tried && nameError ? ids.nameError : undefined}
              />
            </Field>
          )}
          <Field id={ids.desc} label={t('roles.description')} hint={t('roles.descriptionHint')}>
            <Input
              id={ids.desc}
              value={description}
              onChange={(ev) => setDescription(ev.target.value)}
              maxLength={512}
            />
          </Field>
          <div
            role="group"
            aria-labelledby={`${ids.perms}-label`}
            className="flex min-w-0 flex-col gap-3"
          >
            <div className="flex items-center justify-between gap-2">
              <Label id={`${ids.perms}-label`}>{t('roles.permissions')}</Label>
              <FieldError id={ids.permsError}>
                {tried && permsError ? t(permsError) : null}
              </FieldError>
            </div>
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
                invalid={tried && !row.action}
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

/** Every role (one large page) for the binding dialog and the filter. */
function useRoleChoices() {
  return useQuery({
    queryKey: [...keys.roles, 'choices'],
    queryFn: () => api.roles({ limit: ROLE_CHOICES }),
    staleTime: 30_000,
  })
}

function BindingsPanel({ onBind }: { onBind: () => void }) {
  const { t } = useI18n()
  const [role, setRole] = useState(ANY)
  const choices = useRoleChoices()
  const filterId = useId()
  const filter = role === ANY ? undefined : role
  const bindings = useInfiniteQuery({
    queryKey: keys.bindings({ role: filter }),
    queryFn: ({ pageParam }) =>
      api.bindings({ role: filter, after: pageParam ?? undefined, limit: PAGE }),
    initialPageParam: null as number | null,
    getNextPageParam: (last) => last.next ?? undefined,
  })
  const list = bindings.data?.pages.flatMap((p) => p.bindings) ?? []

  return (
    <SectionPanel
      icon={<Link2 aria-hidden />}
      title={t('roles.bindings')}
      subtitle={t('roles.bindingsSubtitle')}
      actions={
        <>
          <Label htmlFor={filterId} className="sr-only">
            {t('roles.filterRole')}
          </Label>
          <Select value={role} onValueChange={setRole}>
            <SelectTrigger
              id={filterId}
              size="sm"
              className="w-44"
              aria-label={t('roles.filterRole')}
            >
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
          <Button size="sm" onClick={onBind}>
            <Plus aria-hidden />
            {t('roles.bind')}
          </Button>
        </>
      }
      flush
    >
      {bindings.isPending ? (
        <div className="p-4">
          <LoadingState shape="table" />
        </div>
      ) : bindings.isError ? (
        <ErrorState
          className="m-4"
          error={bindings.error}
          onRetry={() => void bindings.refetch()}
        />
      ) : list.length === 0 ? (
        <EmptyState
          className="m-4"
          icon={<Link2 />}
          title={
            filter ? t('roles.noBindingsForRole', { role: filter }) : t('roles.noBindingsTitle')
          }
          description={t('roles.noBindingsDescription')}
        />
      ) : (
        <>
          <TableContainer label={t('roles.bindings')}>
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead>{t('roles.principal')}</TableHead>
                  <TableHead>{t('roles.role')}</TableHead>
                  <TableHead className="hidden md:table-cell">{t('roles.boundBy')}</TableHead>
                  <TableHead className="hidden sm:table-cell">{t('roles.created')}</TableHead>
                  <TableHead>
                    <span className="sr-only">{t('common.actions')}</span>
                  </TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {list.map((b) => (
                  <BindingRow key={b.id} b={b} />
                ))}
              </TableBody>
            </Table>
          </TableContainer>
          {bindings.hasNextPage && (
            <div className="flex justify-end border-t border-border px-4 py-2.5">
              <Button
                variant="outline"
                size="sm"
                onClick={() => void bindings.fetchNextPage()}
                loading={bindings.isFetchingNextPage}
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

function BindingRow({ b }: { b: RoleBinding }) {
  const { t, rich, e } = useI18n()
  const toast = useToast()
  const queryClient = useQueryClient()
  const [confirmDelete, setConfirmDelete] = useState(false)
  const remove = useMutation({
    mutationFn: () => api.deleteBinding(b.id),
    onSuccess: () => {
      toast.success(t('roles.unbound', { role: b.role, principal: b.principalId }))
      void queryClient.invalidateQueries({ queryKey: keys.bindingsAll })
    },
    onError: (error) => toast.error(error, t('roles.unbindFailed')),
    onSettled: () => setConfirmDelete(false),
  })
  return (
    <TableRow>
      <TableCell>
        <span className="flex flex-wrap items-center gap-1.5">
          <Badge variant="secondary">{e('principalKind', b.principalKind)}</Badge>
          <Code>{b.principalId}</Code>
        </span>
      </TableCell>
      <TableCell>
        <Code>{b.role}</Code>
      </TableCell>
      <TableCell className="hidden md:table-cell">{b.createdBy ?? <None />}</TableCell>
      <TableCell className="hidden text-muted-foreground sm:table-cell">
        <RelativeTime iso={b.createdAt} />
      </TableCell>
      <TableCell>
        <TableActions>
          <Button
            variant="destructive"
            size="sm"
            onClick={() => setConfirmDelete(true)}
            disabled={remove.isPending}
            aria-label={t('roles.unbindLabel', { role: b.role, principal: b.principalId })}
          >
            <Trash2 aria-hidden />
            <ActionLabel>{t('roles.unbind')}</ActionLabel>
          </Button>
        </TableActions>
        {confirmDelete && (
          <ConfirmDialog
            title={t('roles.unbindTitle')}
            confirmLabel={t('roles.unbind')}
            danger
            busy={remove.isPending}
            onCancel={() => setConfirmDelete(false)}
            onConfirm={() => remove.mutate()}
          >
            {rich('roles.unbindBody', { role: b.role, principal: b.principalId, code })}
          </ConfirmDialog>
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

function BindingDialog({ onClose }: { onClose: () => void }) {
  const { t, e } = useI18n()
  const toast = useToast()
  const queryClient = useQueryClient()
  const choices = useRoleChoices()
  const [role, setRole] = useState('')
  const [kind, setKind] = useState<PrincipalKind>('oidc-group')
  const [principal, setPrincipal] = useState('')
  const [tried, setTried] = useState(false)
  const ids = {
    form: useId(),
    role: useId(),
    principal: useId(),
    roleError: useId(),
    principalError: useId(),
  }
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
    onError: (error) => toast.error(error, t('roles.bindFailed')),
  })

  function submit(event: FormEvent) {
    event.preventDefault()
    setTried(true)
    if (roleError || principalError) return
    create.mutate()
  }

  return (
    <Modal
      title={t('roles.bindTitle')}
      description={t('roles.bindDescription')}
      onClose={onClose}
      footer={
        <>
          <Button variant="outline" onClick={onClose} disabled={create.isPending}>
            {t('common.cancel')}
          </Button>
          <Button type="submit" form={ids.form} loading={create.isPending}>
            {t('roles.bind')}
          </Button>
        </>
      }
    >
      <form id={ids.form} onSubmit={submit} className="flex flex-col gap-5" noValidate>
        <Field
          id={ids.role}
          label={t('roles.role')}
          error={tried ? roleError : null}
          errorId={ids.roleError}
        >
          <Select value={role} onValueChange={setRole}>
            <SelectTrigger id={ids.role} aria-invalid={tried && roleError ? true : undefined}>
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
        </Field>
        <Field label={t('roles.principalKind')} hint={t(KIND_HINT[kind])}>
          <SegmentedTabs
            items={KINDS.map((k) => ({ value: k, label: e('principalKind', k) }))}
            value={kind}
            onChange={setKind}
            aria-label={t('roles.principalKind')}
            stretch
          />
        </Field>
        <Field
          id={ids.principal}
          label={t('roles.principalId')}
          error={tried ? principalError : null}
          errorId={ids.principalError}
        >
          <Input
            id={ids.principal}
            value={principal}
            onChange={(ev) => setPrincipal(ev.target.value)}
            maxLength={256}
            autoComplete="off"
            spellCheck={false}
            aria-invalid={tried && principalError ? true : undefined}
            aria-describedby={tried && principalError ? ids.principalError : undefined}
          />
        </Field>
      </form>
    </Modal>
  )
}
