import { useId, useMemo, useState, type FormEvent } from 'react'
import { keepPreviousData, useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { toast } from 'sonner'
import { KeyRound, MoreHorizontal, Pencil, Plus, Trash2, Users } from 'lucide-react'
import { useCan, useWhoami } from 'entities/session'
import { ApiError } from 'shared/api/client'
import { api, keys } from 'shared/api/endpoints'
import type { AdminUser } from 'shared/api/types'
import { useI18n } from 'shared/i18n'
import { useErrorToast } from 'shared/lib'
import {
  Badge,
  Button,
  Card,
  Checkbox,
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
  PromptDialog,
  RelativeTime,
  Table,
  TableBody,
  TableCell,
  TableCursorPagination,
  TableHead,
  TableHeader,
  TableRow,
  TableSkeletonRows,
  TableText,
  ToggleSwitch,
  useConfirm,
  useCursorPages,
  useTableSort,
} from 'shared/ui'

// /users: the console users who sign in with a username and password (StudentHub's table
// pattern, §10.7). Reading needs admin:Read; creating, editing, disabling, resetting a
// password and deleting need admin:ManageUsers. Roles are given on Roles & bindings
// (principal "console user"); creating a user with roles also needs admin:ManageRoles.

const PAGE_SIZES = [20, 50, 100] as const
/** The node's username rule; the server lowercases what it receives. */
const USERNAME = /^[a-z0-9._-]{3,64}$/
const PASSWORD_MIN = 12
const PASSWORD_MAX = 256

// User · roles · status · last login · created · actions. On a phone: user, status, menu.
const COLS = ['26%', '22%', '18%', '16%', 'calc(18% - 3.5rem)', '3.5rem'] as const
const COLS_NARROW = ['calc(60% - 3.5rem)', '0', '40%', '0', '0', '3.5rem'] as const
const HIDE = {
  roles: 'hidden md:table-cell',
  login: 'hidden md:table-cell',
  created: 'hidden md:table-cell',
} as const
const SKELETON_COLS = [undefined, HIDE.roles, undefined, HIDE.login, HIDE.created, undefined]

function sortValue(u: AdminUser, key: string): unknown {
  switch (key) {
    case 'user':
      return u.displayName || u.username
    case 'status':
      return u.disabled ? 1 : 0
    case 'login':
      return u.lastLoginAt
    case 'created':
      return u.createdAt
    default:
      return null
  }
}

/** Password rule shared by the create and reset forms; `null` when it passes. */
function passwordProblem(password: string, username: string): 'empty' | 'policy' | null {
  if (!password) return 'empty'
  if (password.length < PASSWORD_MIN || password.length > PASSWORD_MAX) return 'policy'
  if (username && password.toLowerCase() === username.toLowerCase()) return 'policy'
  return null
}

export function UsersPage() {
  const { t } = useI18n()
  const canManage = useCan('admin:ManageUsers')
  const pages = useCursorPages(PAGE_SIZES[0])
  const params = { after: pages.after, limit: pages.limit }
  const list = useQuery({
    queryKey: keys.users(params),
    queryFn: () => api.users(params),
    placeholderData: keepPreviousData,
  })
  const users = useMemo(() => list.data?.users ?? [], [list.data])
  const { rows, sort, toggle } = useTableSort(users, sortValue)
  const [creating, setCreating] = useState(false)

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
        title={t('users.title')}
        subtitle={t('users.subtitle')}
        actions={createButton(t('users.create'))}
      />
      {list.isError ? (
        <ErrorState
          error={list.error}
          title={t('users.loadFailed')}
          onRetry={() => void list.refetch()}
        />
      ) : !list.isPending && users.length === 0 && pages.page === 1 ? (
        <EmptyState
          icon={<Users className="size-6" aria-hidden />}
          title={t('users.emptyTitle')}
          description={canManage ? t('users.emptyDescription') : t('users.emptyReadOnly')}
          action={createButton(t('users.createFirst'), 'outline')}
        />
      ) : (
        <Card className="flex min-h-0 flex-1 flex-col gap-0 py-0">
          <Table fixed scrollBody fill cols={COLS} colsNarrow={COLS_NARROW}>
            <TableHeader>
              <TableRow>
                <TableHead sortKey="user" sort={sort} onSort={toggle}>
                  {t('users.user')}
                </TableHead>
                <TableHead className={HIDE.roles}>{t('users.roles')}</TableHead>
                <TableHead sortKey="status" sort={sort} onSort={toggle}>
                  {t('users.status')}
                </TableHead>
                <TableHead sortKey="login" sort={sort} onSort={toggle} className={HIDE.login}>
                  {t('users.lastLogin')}
                </TableHead>
                <TableHead sortKey="created" sort={sort} onSort={toggle} className={HIDE.created}>
                  {t('users.created')}
                </TableHead>
                <TableHead>
                  <span className="sr-only">{t('common.actions')}</span>
                </TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {list.isPending && <TableSkeletonRows columns={SKELETON_COLS} />}
              {rows.map((u) => (
                <UserRow key={u.username} user={u} canManage={canManage} />
              ))}
            </TableBody>
          </Table>
          <TableCursorPagination
            page={pages.page}
            rows={users.length}
            nextCursor={list.data?.next}
            onPrev={pages.prev}
            onNext={pages.next}
            limit={pages.limit}
            limitOptions={PAGE_SIZES}
            onLimitChange={pages.setLimit}
          />
        </Card>
      )}
      <Hint title={t('users.rolesHintTitle')}>
        {t('users.rolesHint')}{' '}
        <Link to="/roles" className="font-medium text-primary underline-offset-4 hover:underline">
          {t('users.rolesLink')}
        </Link>
      </Hint>
      {creating && <CreateUserModal onClose={() => setCreating(false)} />}
    </div>
  )
}

function UserRow({ user, canManage }: { user: AdminUser; canManage: boolean }) {
  const { t, e } = useI18n()
  const confirm = useConfirm()
  const me = useWhoami()
  const queryClient = useQueryClient()
  const { show } = useErrorToast(`user-${user.username}`)
  const [renaming, setRenaming] = useState(false)
  const [resetting, setResetting] = useState(false)
  // The server refuses to disable or delete the signed-in user; the console does not offer it.
  const self = me.data?.kind === 'password' && me.data.id === user.username
  const name = user.displayName || user.username
  const refresh = () => void queryClient.invalidateQueries({ queryKey: keys.usersAll })

  const setDisabled = useMutation({
    mutationFn: (disabled: boolean) => api.updateUser(user.username, { disabled }),
    onSuccess: (next) => {
      toast.success(
        next.disabled
          ? t('users.disabledToast', { name: user.username })
          : t('users.enabledToast', { name: user.username }),
      )
      refresh()
    },
    onError: (error) => show(error, t('users.changeFailed')),
  })
  const rename = useMutation({
    mutationFn: (displayName: string) => api.updateUser(user.username, { displayName }),
    onSuccess: () => {
      toast.success(t('users.renamedToast', { name: user.username }))
      setRenaming(false)
      refresh()
    },
    onError: (error) => show(error, t('users.changeFailed')),
  })
  const remove = useMutation({
    mutationFn: () => api.deleteUser(user.username),
    onSuccess: () => {
      toast.success(t('users.deletedToast', { name: user.username }))
      refresh()
    },
    onError: (error) =>
      show(
        error,
        error instanceof ApiError && error.code === 'LastAdmin'
          ? t('users.lastAdmin')
          : t('users.deleteFailed'),
      ),
  })

  async function askDelete() {
    const ok = await confirm({
      title: t('users.deleteTitle'),
      description: t('users.deleteBody', { name: user.username }),
      confirmLabel: t('users.deleteConfirm'),
      destructive: true,
    })
    if (ok) remove.mutate()
  }

  return (
    <TableRow className={user.disabled ? 'text-muted-foreground' : undefined}>
      <TableCell>
        <div className="flex min-w-0 flex-col">
          <TableText value={name} className="font-medium" />
          <span className="truncate font-mono text-xs text-muted-foreground">
            @{user.username}
            {self && <span className="font-sans"> · {t('users.you')}</span>}
          </span>
        </div>
      </TableCell>
      <TableCell className={HIDE.roles}>
        {user.roles.length ? (
          <div className="flex min-w-0 flex-wrap gap-1">
            {user.roles.map((r) => (
              <Badge key={r} variant="outline" className="max-w-full truncate">
                {r}
              </Badge>
            ))}
          </div>
        ) : (
          <span className="text-muted-foreground">{t('users.noRoles')}</span>
        )}
      </TableCell>
      <TableCell>
        <div className="flex items-center gap-2">
          {canManage && !self && (
            <ToggleSwitch
              checked={!user.disabled}
              onChange={(on) => setDisabled.mutate(!on)}
              disabled={setDisabled.isPending}
              label={t('common.enabledFor', { name: user.username })}
            />
          )}
          <Badge variant={user.disabled ? 'secondary' : 'success'}>
            {e('userStatus', user.disabled ? 'disabled' : 'active')}
          </Badge>
        </div>
      </TableCell>
      <TableCell className={`${HIDE.login} text-muted-foreground`}>
        <RelativeTime iso={user.lastLoginAt} />
      </TableCell>
      <TableCell className={`${HIDE.created} text-muted-foreground`}>
        <RelativeTime iso={user.createdAt} />
      </TableCell>
      <TableCell className="text-right">
        {canManage && (
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button
                variant="ghost"
                size="sm"
                icon
                aria-label={t('users.actionsFor', { name: user.username })}
                disabled={remove.isPending}
              >
                <MoreHorizontal className="size-4" aria-hidden />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              <DropdownMenuItem onClick={() => setRenaming(true)}>
                <Pencil aria-hidden />
                {t('users.rename')}
              </DropdownMenuItem>
              <DropdownMenuItem onClick={() => setResetting(true)}>
                <KeyRound aria-hidden />
                {t('users.resetPassword')}
              </DropdownMenuItem>
              {!self && (
                <>
                  <DropdownMenuSeparator />
                  <DropdownMenuItem variant="destructive" onClick={() => void askDelete()}>
                    <Trash2 aria-hidden />
                    {t('common.delete')}
                  </DropdownMenuItem>
                </>
              )}
            </DropdownMenuContent>
          </DropdownMenu>
        )}
        <PromptDialog
          open={renaming}
          title={t('users.renameTitle', { name: user.username })}
          placeholder={user.username}
          defaultValue={user.displayName ?? ''}
          required
          submitLabel={t('users.save')}
          cancelLabel={t('common.cancel')}
          onSubmit={(value) => rename.mutate(value)}
          onClose={() => setRenaming(false)}
        />
        {resetting && <ResetPasswordModal user={user} onClose={() => setResetting(false)} />}
      </TableCell>
    </TableRow>
  )
}

function PasswordFields({
  username,
  password,
  confirm,
  onPassword,
  onConfirm,
  submitted,
  serverError,
  labels,
}: {
  username: string
  password: string
  confirm: string
  onPassword: (v: string) => void
  onConfirm: (v: string) => void
  submitted: boolean
  serverError?: string | null
  labels: { password: string; confirm: string }
}) {
  const { t } = useI18n()
  const ids = { password: useId(), confirm: useId(), hint: useId() }
  const problem = passwordProblem(password, username)
  const passwordError =
    problem === 'empty'
      ? t('users.passwordRequired')
      : problem === 'policy'
        ? t('users.passwordPolicy')
        : (serverError ?? null)
  const confirmError = confirm === password ? null : t('users.passwordMismatch')
  return (
    <>
      <div className="flex flex-col gap-2">
        <Label htmlFor={ids.password}>{labels.password}</Label>
        <Input
          id={ids.password}
          type="password"
          autoComplete="new-password"
          value={password}
          onChange={(e) => onPassword(e.target.value)}
          aria-invalid={(submitted || !!serverError) && !!passwordError}
          aria-describedby={ids.hint}
        />
        <p id={ids.hint} className="text-xs text-muted-foreground">
          {t('users.passwordHint', { min: PASSWORD_MIN, max: PASSWORD_MAX })}
        </p>
        <FieldError>{(submitted || serverError) && passwordError}</FieldError>
      </div>
      <div className="flex flex-col gap-2">
        <Label htmlFor={ids.confirm}>{labels.confirm}</Label>
        <Input
          id={ids.confirm}
          type="password"
          autoComplete="new-password"
          value={confirm}
          onChange={(e) => onConfirm(e.target.value)}
          aria-invalid={submitted && !!confirmError}
        />
        <FieldError>{submitted && confirmError}</FieldError>
      </div>
    </>
  )
}

function CreateUserModal({ onClose }: { onClose: () => void }) {
  const { t } = useI18n()
  const queryClient = useQueryClient()
  // Creating with roles binds them, which the server allows only with admin:ManageRoles.
  const canBindRoles = useCan('admin:ManageRoles')
  const roles = useQuery({
    queryKey: [...keys.roles, 'all'],
    queryFn: () => api.roles({ limit: 200 }),
    enabled: canBindRoles,
  })
  const { show } = useErrorToast('user-create')
  const ids = { username: useId(), name: useId(), roles: useId() }
  const [username, setUsername] = useState('')
  const [displayName, setDisplayName] = useState('')
  const [password, setPassword] = useState('')
  const [confirm, setConfirm] = useState('')
  const [chosen, setChosen] = useState<string[]>([])
  const [submitted, setSubmitted] = useState(false)
  const [server, setServer] = useState<{ username?: string; password?: string }>({})

  const name = username.trim().toLowerCase()
  const usernameError = !name
    ? t('users.usernameRequired')
    : !USERNAME.test(name)
      ? t('users.usernameRule')
      : (server.username ?? null)
  const invalid =
    !!usernameError ||
    passwordProblem(password, name) !== null ||
    !!server.password ||
    confirm !== password

  const create = useMutation({
    mutationFn: () =>
      api.createUser({
        username: name,
        displayName: displayName.trim() || undefined,
        password,
        roles: chosen,
      }),
    onSuccess: (user) => {
      toast.success(t('users.createdToast', { name: user.username }))
      void queryClient.invalidateQueries({ queryKey: keys.usersAll })
      onClose()
    },
    onError: (e) => {
      if (e instanceof ApiError && e.code === 'UserExists') {
        setServer({ username: t('users.usernameTaken') })
      } else if (e instanceof ApiError && e.code === 'InvalidUsername') {
        setServer({ username: t('users.usernameRule') })
      } else if (e instanceof ApiError && e.code === 'WeakPassword') {
        setServer({ password: e.message || t('users.passwordPolicy') })
      } else {
        show(e, t('users.createFailed'))
      }
    },
  })

  function submit(event: FormEvent) {
    event.preventDefault()
    setSubmitted(true)
    if (invalid) return
    create.mutate()
  }

  return (
    <Modal title={t('users.createTitle')} onClose={onClose}>
      <form onSubmit={submit} noValidate className="flex flex-col gap-4">
        <p className="text-sm text-muted-foreground">{t('users.createDescription')}</p>
        <div className="flex flex-col gap-2">
          <Label htmlFor={ids.username}>{t('users.username')}</Label>
          <Input
            id={ids.username}
            value={username}
            autoComplete="off"
            autoCapitalize="none"
            spellCheck={false}
            autoFocus
            maxLength={64}
            onChange={(e) => {
              setUsername(e.target.value)
              setServer((s) => ({ ...s, username: undefined }))
            }}
            aria-invalid={(submitted || !!server.username) && !!usernameError}
          />
          <p className="text-xs text-muted-foreground">{t('users.usernameHint')}</p>
          <FieldError>{(submitted || server.username) && usernameError}</FieldError>
        </div>
        <div className="flex flex-col gap-2">
          <Label htmlFor={ids.name}>{t('users.displayName')}</Label>
          <Input
            id={ids.name}
            value={displayName}
            maxLength={128}
            placeholder={name || undefined}
            onChange={(e) => setDisplayName(e.target.value)}
          />
          <p className="text-xs text-muted-foreground">{t('users.displayNameHint')}</p>
        </div>
        <PasswordFields
          username={name}
          password={password}
          confirm={confirm}
          onPassword={(v) => {
            setPassword(v)
            setServer((s) => ({ ...s, password: undefined }))
          }}
          onConfirm={setConfirm}
          submitted={submitted}
          serverError={server.password}
          labels={{ password: t('users.password'), confirm: t('users.confirmPassword') }}
        />
        {canBindRoles && (
          <div role="group" aria-labelledby={ids.roles} className="flex min-w-0 flex-col gap-2">
            <Label id={ids.roles}>{t('users.roles')}</Label>
            <p className="text-xs text-muted-foreground">{t('users.rolesPick')}</p>
            {roles.isPending && (
              <span className="text-xs text-muted-foreground">{t('ui.loading')}</span>
            )}
            {roles.data && (
              <div className="flex flex-wrap gap-x-6 gap-y-3 pt-1">
                {roles.data.roles.map((r) => (
                  <label key={r.name} className="flex items-center gap-2 text-sm">
                    <Checkbox
                      checked={chosen.includes(r.name)}
                      onCheckedChange={(v) =>
                        setChosen((s) =>
                          v === true ? [...s, r.name] : s.filter((x) => x !== r.name),
                        )
                      }
                      aria-label={r.name}
                    />
                    {r.name}
                  </label>
                ))}
              </div>
            )}
          </div>
        )}
        <div className="flex items-center justify-between gap-2">
          <Button type="button" variant="outline" onClick={onClose}>
            {t('common.cancel')}
          </Button>
          <Button type="submit" loading={create.isPending}>
            {t('users.createSubmit')}
          </Button>
        </div>
      </form>
    </Modal>
  )
}

function ResetPasswordModal({ user, onClose }: { user: AdminUser; onClose: () => void }) {
  const { t } = useI18n()
  const { show } = useErrorToast(`user-reset-${user.username}`)
  const [password, setPassword] = useState('')
  const [confirm, setConfirm] = useState('')
  const [submitted, setSubmitted] = useState(false)
  const [serverError, setServerError] = useState<string | null>(null)
  const reset = useMutation({
    mutationFn: () => api.resetUserPassword(user.username, password),
    onSuccess: () => {
      toast.success(t('users.passwordResetToast', { name: user.username }))
      onClose()
    },
    onError: (e) => {
      if (e instanceof ApiError && e.code === 'WeakPassword') {
        setServerError(e.message || t('users.passwordPolicy'))
      } else show(e, t('users.resetFailed'))
    },
  })

  function submit(event: FormEvent) {
    event.preventDefault()
    setSubmitted(true)
    if (passwordProblem(password, user.username) || confirm !== password || serverError) return
    reset.mutate()
  }

  return (
    <Modal size="md" title={t('users.resetTitle', { name: user.username })} onClose={onClose}>
      <form onSubmit={submit} noValidate className="flex flex-col gap-4">
        <p className="text-sm text-muted-foreground">{t('users.resetDescription')}</p>
        <PasswordFields
          username={user.username}
          password={password}
          confirm={confirm}
          onPassword={(v) => {
            setPassword(v)
            setServerError(null)
          }}
          onConfirm={setConfirm}
          submitted={submitted}
          serverError={serverError}
          labels={{ password: t('users.newPassword'), confirm: t('users.confirmPassword') }}
        />
        <div className="flex items-center justify-between gap-2">
          <Button type="button" variant="outline" onClick={onClose}>
            {t('common.cancel')}
          </Button>
          <Button type="submit" loading={reset.isPending}>
            {t('users.resetSubmit')}
          </Button>
        </div>
      </form>
    </Modal>
  )
}
