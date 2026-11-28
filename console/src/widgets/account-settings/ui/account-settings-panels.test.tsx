import { describe, expect, it } from 'vitest'
import { render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { createMemoryHistory } from '@tanstack/react-router'
import { QueryClient } from '@tanstack/react-query'
import { App } from '../../../app/app'
import { setToken } from 'shared/api/auth'
import { ADMIN_TOKEN_WHOAMI, apiError, json, mockApi, passwordWhoami } from '../../../test/mockApi'

function renderAt(path: string) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  })
  const history = createMemoryHistory({ initialEntries: [`/console${path}`] })
  render(<App queryClient={queryClient} history={history} />)
}

const now = new Date(Date.now() - 3600_000).toISOString()

const ACCOUNT = {
  kind: 'password',
  username: 'aigerim',
  displayName: 'Aigerim Sadykova',
  createdAt: now,
  lastLoginAt: now,
  passwordChangedAt: now,
  canChangePassword: true,
  canEditProfile: true,
}

const TOKEN_ACCOUNT = {
  kind: 'admin-token',
  username: null,
  displayName: null,
  createdAt: null,
  lastLoginAt: null,
  passwordChangedAt: null,
  canChangePassword: false,
  canEditProfile: false,
}

describe('account settings', () => {
  it('saves the display name of a console user', async () => {
    setToken('t')
    const { calls } = mockApi({
      'GET /admin/v1/auth/whoami': passwordWhoami(),
      'GET /admin/v1/account': ACCOUNT,
      'PATCH /admin/v1/account': json({ ...ACCOUNT, displayName: 'Aigerim S.' }),
    })
    const user = userEvent.setup()
    renderAt('/account')
    const field = await screen.findByLabelText('Display name')
    expect(field).toHaveValue('Aigerim Sadykova')
    expect(screen.getByRole('button', { name: 'Save changes' })).toBeDisabled()
    expect(screen.getByText('aigerim')).toBeInTheDocument()

    await user.clear(field)
    await user.click(screen.getByRole('button', { name: 'Save changes' }))
    expect(screen.getByText('Enter a name')).toBeInTheDocument()
    expect(calls.some((c) => c.method === 'PATCH')).toBe(false)

    await user.type(field, 'Aigerim S.')
    await user.click(screen.getByRole('button', { name: 'Save changes' }))
    expect(await screen.findByText('Profile saved')).toBeInTheDocument()
    const patch = calls.find((c) => c.method === 'PATCH')
    expect(JSON.parse(patch?.body ?? '{}')).toEqual({ displayName: 'Aigerim S.' })
  })

  it('changes the password, with the rules, the repeat and a wrong current password on its field', async () => {
    setToken('t')
    let attempts = 0
    const { calls } = mockApi({
      'GET /admin/v1/auth/whoami': passwordWhoami(),
      'GET /admin/v1/account': ACCOUNT,
      'POST /admin/v1/account/password': () =>
        ++attempts === 1
          ? apiError(403, 'InvalidCredentials', 'current password is wrong')
          : new Response(null, { status: 204 }),
    })
    const user = userEvent.setup()
    renderAt('/account')
    await user.click(await screen.findByRole('button', { name: 'Security' }))
    const current = await screen.findByLabelText('Current password')
    const next = screen.getByLabelText('New password')
    const repeat = screen.getByLabelText('Repeat the new password')

    await user.type(next, 'aigerim')
    await user.click(screen.getByRole('button', { name: 'Change password' }))
    expect(screen.getByText('Enter your current password')).toBeInTheDocument()
    expect(screen.getByText('The password does not meet the rules below')).toBeInTheDocument()
    expect(calls.some((c) => c.method === 'POST')).toBe(false)

    await user.type(current, 'old password value')
    await user.clear(next)
    await user.type(next, 'a much longer new secret')
    await user.type(repeat, 'a different one')
    await user.click(screen.getByRole('button', { name: 'Change password' }))
    expect(screen.getByText('The passwords do not match')).toBeInTheDocument()

    await user.clear(repeat)
    await user.type(repeat, 'a much longer new secret')
    await user.click(screen.getByRole('button', { name: 'Change password' }))
    expect(await screen.findByText('The current password is wrong')).toBeInTheDocument()
    expect(current).toHaveAttribute('aria-invalid', 'true')

    await user.clear(current)
    await user.type(current, 'the right old one')
    await user.click(screen.getByRole('button', { name: 'Change password' }))
    expect(await screen.findByText('Password changed')).toBeInTheDocument()
    const post = calls.filter((c) => c.path === '/admin/v1/account/password').at(-1)
    expect(JSON.parse(post?.body ?? '{}')).toEqual({
      currentPassword: 'the right old one',
      newPassword: 'a much longer new secret',
    })
    expect(current).toHaveValue('')
  })

  it('tells the admin token why there is no profile or password to change', async () => {
    setToken('t')
    mockApi({
      'GET /admin/v1/auth/whoami': ADMIN_TOKEN_WHOAMI,
      'GET /admin/v1/account': TOKEN_ACCOUNT,
    })
    const user = userEvent.setup()
    renderAt('/account')
    expect(await screen.findByText(/signed in with the node’s admin token/)).toBeInTheDocument()
    expect(screen.queryByLabelText('Display name')).toBeNull()
    await user.click(screen.getByRole('button', { name: 'Security' }))
    expect(await screen.findByText(/JAFARI_ADMIN__TOKEN/)).toBeInTheDocument()
    expect(screen.queryByLabelText('Current password')).toBeNull()
  })

  it('shows the session under Security and signs out', async () => {
    setToken('t')
    const who = passwordWhoami(['admin:Read'], ['operator'])
    const { calls } = mockApi({
      'GET /admin/v1/auth/whoami': who,
      'GET /admin/v1/account': ACCOUNT,
    })
    const user = userEvent.setup()
    renderAt('/account')
    // The summary on top: the name and the roles.
    const summary = (await screen.findByText('Aigerim Sadykova', { selector: 'p' })).closest(
      '[data-slot="card"]',
    ) as HTMLElement
    expect(within(summary).getByText('operator')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Security' }))
    const card = (await screen.findByText('Change the password you sign in with.')).closest(
      '[data-slot="card"]',
    ) as HTMLElement
    expect(within(card).getByText('Session ends')).toBeInTheDocument()
    await user.click(within(card).getByRole('button', { name: 'Sign out' }))
    expect(await screen.findByLabelText('Admin token')).toBeInTheDocument()
    expect(calls.some((c) => c.path === '/admin/v1/auth/logout')).toBe(true)
  })

  it('lists what the account may do on the node', async () => {
    setToken('t')
    mockApi({
      'GET /admin/v1/auth/whoami': passwordWhoami(
        ['admin:Read', 'admin:ManageAccessKeys'],
        ['operator'],
      ),
      'GET /admin/v1/account': ACCOUNT,
    })
    const user = userEvent.setup()
    renderAt('/account')
    await user.click(await screen.findByRole('button', { name: 'Access' }))
    const row = (title: string) =>
      (screen.getByText(title, { selector: 'p' }).closest('li') as HTMLElement) ?? null
    expect(await screen.findByText('Access to this node')).toBeInTheDocument()
    expect(within(row('View the node')).getByText('Allowed')).toBeInTheDocument()
    expect(within(row('Console users')).getByText('No access')).toBeInTheDocument()
    // Data is reached with access keys, and this account may manage them.
    const data = screen
      .getByText('Access to data (S3)')
      .closest('[data-slot="card"]') as HTMLElement
    expect(within(data).getByRole('link', { name: /Access keys/ })).toHaveAttribute(
      'href',
      '/console/access-keys',
    )
    // No audit permission: no "My actions" section.
    expect(screen.queryByRole('button', { name: 'My actions' })).not.toBeInTheDocument()
  })

  it('shows the latest actions of the account from the audit log', async () => {
    setToken('t')
    const { calls } = mockApi({
      'GET /admin/v1/auth/whoami': passwordWhoami(['admin:Read', 'admin:ReadAudit'], ['auditor']),
      'GET /admin/v1/account': ACCOUNT,
      'GET /admin/v1/audit': {
        events: [
          {
            id: 7,
            occurredAt: new Date().toISOString(),
            actor: { kind: 'admin-user', id: 'aigerim', sourceIp: null },
            tenantId: null,
            action: 'bucket.create',
            resource: 'invoices',
            outcome: 'success',
            detail: null,
            requestId: null,
          },
        ],
        nextBefore: null,
      },
    })
    const user = userEvent.setup()
    renderAt('/account')
    await user.click(await screen.findByRole('button', { name: 'My actions' }))
    expect(await screen.findByText('bucket.create')).toBeInTheDocument()
    expect(screen.getByText('invoices')).toBeInTheDocument()
    const audit = calls.find((c) => c.path === '/admin/v1/audit')
    expect(audit?.query.get('actorId')).toBe('aigerim')
  })
})
