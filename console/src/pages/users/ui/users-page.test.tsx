import { describe, expect, it } from 'vitest'
import { render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { createMemoryHistory } from '@tanstack/react-router'
import { QueryClient } from '@tanstack/react-query'
import { App } from '../../../app/app'
import { setToken } from 'shared/api/auth'
import { apiError, json, mockApi, passwordWhoami } from '../../../test/mockApi'

function renderAt(path: string) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  })
  const history = createMemoryHistory({ initialEntries: [`/console${path}`] })
  render(<App queryClient={queryClient} history={history} />)
}

const now = new Date(Date.now() - 3600_000).toISOString()

function user(username: string, extra: Partial<Record<string, unknown>> = {}) {
  return {
    username,
    displayName: null,
    disabled: false,
    createdAt: now,
    lastLoginAt: now,
    passwordChangedAt: now,
    roles: [],
    ...extra,
  }
}

const USERS = {
  users: [
    user('aigerim', { displayName: 'Aigerim Sadykova', roles: ['admin'] }),
    user('ops-alice', { displayName: 'Alice Ivanova', roles: ['operator', 'auditor'] }),
    user('daniyar', { disabled: true }),
  ],
  next: null,
}

const ROLES = {
  roles: ['admin', 'operator'].map((name) => ({
    name,
    description: null,
    builtin: true,
    permissions: [],
    createdAt: now,
    updatedAt: now,
  })),
  next: null,
}

/** The table row of a user (the account plate in the sidebar shows `@name` too). */
const tableRow = async (name: string) => {
  const cells = await screen.findAllByText(
    (_, el) => el?.textContent?.startsWith(`@${name}`) ?? false,
  )
  return cells.map((c) => c.closest('tr')).find(Boolean) as HTMLElement
}

describe('users', () => {
  it('lists console users with their roles, state and last sign-in', async () => {
    setToken('t')
    mockApi({ 'GET /admin/v1/auth/whoami': passwordWhoami(), 'GET /admin/v1/users': USERS })
    renderAt('/users')
    expect(await screen.findByRole('heading', { name: 'Users', level: 1 })).toBeInTheDocument()
    const alice = await tableRow('ops-alice')
    expect(within(alice).getByText('Alice Ivanova')).toBeInTheDocument()
    expect(within(alice).getByText('operator')).toBeInTheDocument()
    expect(within(alice).getByText('auditor')).toBeInTheDocument()
    expect(within(alice).getByText('active')).toBeInTheDocument()
    const daniyar = await tableRow('daniyar')
    expect(within(daniyar).getByText('disabled')).toBeInTheDocument()
    expect(within(daniyar).getByText('no roles')).toBeInTheDocument()
    // The signed-in user is marked and can not switch themselves off or delete themselves.
    const me = await tableRow('aigerim')
    expect(within(me).getByText(/you/)).toBeInTheDocument()
    expect(within(me).queryByRole('switch')).toBeNull()
  })

  it('offers no changes without admin:ManageUsers', async () => {
    setToken('t')
    mockApi({
      'GET /admin/v1/auth/whoami': passwordWhoami(['admin:Read']),
      'GET /admin/v1/users': USERS,
    })
    renderAt('/users')
    const alice = await tableRow('ops-alice')
    expect(screen.queryByRole('button', { name: 'Create user' })).toBeNull()
    expect(within(alice).queryByRole('switch')).toBeNull()
    expect(within(alice).queryByRole('button', { name: 'Actions for ops-alice' })).toBeNull()
  })

  it('creates a user, checking the form first and showing a taken name on its field', async () => {
    setToken('t')
    let attempts = 0
    const { calls } = mockApi({
      'GET /admin/v1/auth/whoami': passwordWhoami(),
      'GET /admin/v1/users': USERS,
      'GET /admin/v1/roles': ROLES,
      'POST /admin/v1/users': () =>
        ++attempts === 1
          ? apiError(409, 'UserExists', 'user already exists')
          : json(user('ops-bob', { roles: ['operator'] }), 201),
    })
    const u = userEvent.setup()
    renderAt('/users')
    await u.click(await screen.findByRole('button', { name: 'Create user' }))
    const dialog = await screen.findByRole('dialog', { name: 'New user' })

    await u.click(within(dialog).getByRole('button', { name: 'Create' }))
    expect(within(dialog).getByText('Enter a username')).toBeInTheDocument()
    expect(within(dialog).getByText('Enter a password')).toBeInTheDocument()

    await u.type(within(dialog).getByLabelText('Username'), 'Ops Bob')
    await u.type(within(dialog).getByLabelText('Password'), 'short')
    await u.click(within(dialog).getByRole('button', { name: 'Create' }))
    expect(within(dialog).getByText('Only a–z, 0–9, . _ -, 3 to 64 characters')).toBeInTheDocument()
    expect(
      within(dialog).getByText('Too short, too long or the same as the username'),
    ).toBeInTheDocument()

    await u.clear(within(dialog).getByLabelText('Username'))
    await u.type(within(dialog).getByLabelText('Username'), 'ops-bob')
    await u.clear(within(dialog).getByLabelText('Password'))
    await u.type(within(dialog).getByLabelText('Password'), 'a long enough secret')
    await u.type(within(dialog).getByLabelText('Repeat the password'), 'a long enough secret')
    await u.click(within(dialog).getByRole('checkbox', { name: 'operator' }))
    await u.click(within(dialog).getByRole('button', { name: 'Create' }))
    expect(await within(dialog).findByText('This username is taken')).toBeInTheDocument()

    await u.clear(within(dialog).getByLabelText('Username'))
    await u.type(within(dialog).getByLabelText('Username'), 'ops-bob')
    await u.click(within(dialog).getByRole('button', { name: 'Create' }))
    expect(await screen.findByText('User ops-bob created')).toBeInTheDocument()
    await waitFor(() => expect(screen.queryByRole('dialog', { name: 'New user' })).toBeNull())
    const post = calls.filter((c) => c.method === 'POST' && c.path === '/admin/v1/users').at(-1)
    expect(JSON.parse(post?.body ?? '{}')).toEqual({
      username: 'ops-bob',
      password: 'a long enough secret',
      roles: ['operator'],
    })
  })

  it('offers roles in the new-user window only with admin:ManageRoles', async () => {
    setToken('t')
    mockApi({
      'GET /admin/v1/auth/whoami': passwordWhoami(['admin:Read', 'admin:ManageUsers']),
      'GET /admin/v1/users': USERS,
    })
    const u = userEvent.setup()
    renderAt('/users')
    await u.click(await screen.findByRole('button', { name: 'Create user' }))
    const dialog = await screen.findByRole('dialog', { name: 'New user' })
    expect(within(dialog).queryByRole('group', { name: 'Roles' })).toBeNull()
  })

  it('switches a user off and on', async () => {
    setToken('t')
    const { calls } = mockApi({
      'GET /admin/v1/auth/whoami': passwordWhoami(),
      'GET /admin/v1/users': USERS,
      'PATCH /admin/v1/users/ops-alice': json(user('ops-alice', { disabled: true })),
    })
    const u = userEvent.setup()
    renderAt('/users')
    const alice = await tableRow('ops-alice')
    const toggle = within(alice).getByRole('switch', { name: 'Enabled: ops-alice' })
    expect(toggle).toHaveAttribute('aria-checked', 'true')
    await u.click(toggle)
    expect(await screen.findByText('ops-alice can no longer sign in')).toBeInTheDocument()
    const patch = calls.find((c) => c.method === 'PATCH')
    expect(JSON.parse(patch?.body ?? '{}')).toEqual({ disabled: true })
  })

  it('renames, resets the password and deletes from the row menu', async () => {
    setToken('t')
    const { calls } = mockApi({
      'GET /admin/v1/auth/whoami': passwordWhoami(),
      'GET /admin/v1/users': USERS,
      'PATCH /admin/v1/users/ops-alice': json(user('ops-alice', { displayName: 'Alice I.' })),
      'POST /admin/v1/users/ops-alice/password': () => new Response(null, { status: 204 }),
      'DELETE /admin/v1/users/ops-alice': () => new Response(null, { status: 204 }),
    })
    const u = userEvent.setup()
    renderAt('/users')
    const menu = async () => {
      const alice = await tableRow('ops-alice')
      await u.click(within(alice).getByRole('button', { name: 'Actions for ops-alice' }))
      return screen.findByRole('menu')
    }

    await u.click(within(await menu()).getByRole('menuitem', { name: 'Change display name' }))
    const rename = await screen.findByRole('dialog', { name: 'Display name of ops-alice' })
    const field = within(rename).getByRole('textbox')
    await u.clear(field)
    await u.type(field, 'Alice I.')
    await u.click(within(rename).getByRole('button', { name: 'Save' }))
    expect(await screen.findByText('ops-alice renamed')).toBeInTheDocument()
    expect(JSON.parse(calls.find((c) => c.method === 'PATCH')?.body ?? '{}')).toEqual({
      displayName: 'Alice I.',
    })

    await u.click(within(await menu()).getByRole('menuitem', { name: 'Reset password' }))
    const reset = await screen.findByRole('dialog', { name: 'New password for ops-alice' })
    await u.type(within(reset).getByLabelText('New password'), 'another long secret')
    await u.type(within(reset).getByLabelText('Repeat the password'), 'another long secret')
    await u.click(within(reset).getByRole('button', { name: 'Set password' }))
    expect(await screen.findByText('Password of ops-alice reset')).toBeInTheDocument()
    const post = calls.find((c) => c.path === '/admin/v1/users/ops-alice/password')
    expect(JSON.parse(post?.body ?? '{}')).toEqual({ newPassword: 'another long secret' })

    const items = within(await menu()).getAllByRole('menuitem')
    expect(items[items.length - 1]).toHaveTextContent('Delete')
    await u.click(items[items.length - 1] as HTMLElement)
    const confirm = await screen.findByRole('alertdialog')
    expect(confirm).toHaveTextContent('ops-alice will no longer be able to sign in')
    await u.click(within(confirm).getByRole('button', { name: 'Delete user' }))
    expect(await screen.findByText('ops-alice deleted')).toBeInTheDocument()
    expect(calls.some((c) => c.method === 'DELETE' && c.path === '/admin/v1/users/ops-alice')).toBe(
      true,
    )
  })

  it('explains why the last user who can manage users can not be deleted', async () => {
    setToken('t')
    mockApi({
      'GET /admin/v1/auth/whoami': passwordWhoami(),
      'GET /admin/v1/users': USERS,
      'DELETE /admin/v1/users/ops-alice': apiError(409, 'LastAdmin', 'last admin'),
    })
    const u = userEvent.setup()
    renderAt('/users')
    const alice = await tableRow('ops-alice')
    await u.click(within(alice).getByRole('button', { name: 'Actions for ops-alice' }))
    await u.click(await screen.findByRole('menuitem', { name: 'Delete' }))
    await u.click(await screen.findByRole('button', { name: 'Delete user' }))
    expect(
      await screen.findByText('This is the last user who can manage users'),
    ).toBeInTheDocument()
  })
})
