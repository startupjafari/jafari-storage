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

  it('shows the session: who, roles, until when, and signs out', async () => {
    setToken('t')
    const who = passwordWhoami(['admin:Read'], ['operator'])
    const { calls } = mockApi({
      'GET /admin/v1/auth/whoami': who,
      'GET /admin/v1/account': ACCOUNT,
    })
    const user = userEvent.setup()
    renderAt('/account')
    await user.click(await screen.findByRole('button', { name: 'Session' }))
    const card = (await screen.findByText('Session ends')).closest(
      '[data-slot="card"]',
    ) as HTMLElement
    expect(within(card).getByText('operator')).toBeInTheDocument()
    expect(within(card).getByText('Aigerim Sadykova')).toBeInTheDocument()
    await user.click(within(card).getByRole('button', { name: 'Sign out' }))
    expect(await screen.findByLabelText('Admin token')).toBeInTheDocument()
    expect(calls.some((c) => c.path === '/admin/v1/auth/logout')).toBe(true)
  })
})
