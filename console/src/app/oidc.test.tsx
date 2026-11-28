import { describe, expect, it } from 'vitest'
import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { createMemoryHistory } from '@tanstack/react-router'
import { QueryClient } from '@tanstack/react-query'
import { App } from './app'
import { setToken } from 'shared/api/auth'
import { INFO, apiError, json, mockApi, notImplemented } from '../test/mockApi'

function renderAt(path: string) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  })
  const history = createMemoryHistory({ initialEntries: [`/console${path}`] })
  render(<App queryClient={queryClient} history={history} />)
  return history
}

const OIDC = {
  tokenLogin: true,
  oidc: { displayName: 'Company SSO', loginUrl: '/admin/v1/auth/oidc/login' },
}

const WHOAMI = {
  kind: 'oidc',
  id: 'user-42',
  name: 'Aigerim',
  groups: ['storage-admins'],
  roles: ['admin'],
  permissions: ['*'],
  expiresAt: new Date(Date.now() + 3600_000).toISOString(),
}

/** What the overview needs once signed in. */
const OVERVIEW = {
  'GET /admin/v1/info': INFO,
  'GET /admin/v1/usage': { tenants: [], buckets: [] },
  'GET /admin/v1/governor': {
    mode: 'balanced',
    pressure: 0.1,
    signals: { cpu: 0.1, memory: 0.1, disk: 0.1, latencyMs: 1 },
    sinceSecs: 1,
    transitions: 0,
    uploadShare: 0.5,
    background: [],
    transfers: {
      uploadsInFlight: 0,
      downloadsInFlight: 0,
      maxConcurrentUploads: 64,
      maxConcurrentDownloads: 256,
    },
  },
  'GET /admin/v1/integrity': {
    summary: { unverified: 0, healthy: 1, corrupted: 0, missing: 0, oldestVerification: null },
    damaged: [],
    next: null,
  },
  'GET /admin/v1/cache': notImplemented(),
  'GET /admin/v1/cluster': notImplemented(),
}

describe('OIDC sign-in', () => {
  it('offers the identity provider next to the token when the node has one', async () => {
    mockApi({ 'GET /admin/v1/auth/config': OIDC })
    renderAt('/')
    expect(await screen.findByRole('button', { name: 'Sign in with Company SSO' })).toBeEnabled()
    expect(screen.getByLabelText('Admin token')).toBeInTheDocument()
  })

  it('shows only the token form without OIDC, and only the provider without token sign-in', async () => {
    mockApi({ 'GET /admin/v1/auth/config': { tokenLogin: true, oidc: null } })
    renderAt('/')
    expect(await screen.findByLabelText('Admin token')).toBeInTheDocument()
    await waitFor(() => expect(screen.queryByRole('button', { name: /Sign in with/ })).toBeNull())
  })

  it('hides the token form when the node only allows OIDC', async () => {
    mockApi({ 'GET /admin/v1/auth/config': { ...OIDC, tokenLogin: false } })
    renderAt('/')
    expect(
      await screen.findByRole('button', { name: 'Sign in with Company SSO' }),
    ).toBeInTheDocument()
    expect(screen.queryByLabelText('Admin token')).toBeNull()
  })

  it('exchanges the one-time code, keeps the session token and removes the code from the address', async () => {
    const { calls } = mockApi({
      ...OVERVIEW,
      'GET /admin/v1/auth/config': OIDC,
      'POST /admin/v1/auth/session': json({
        token: 'session-token',
        expiresAt: WHOAMI.expiresAt,
        identity: WHOAMI,
      }),
      'GET /admin/v1/auth/whoami': WHOAMI,
    })
    const history = renderAt('/?login=one-time-code&tab=x')
    expect(await screen.findByRole('heading', { name: 'Overview' })).toBeInTheDocument()
    expect(window.sessionStorage.getItem('jafari.admin.token')).toBe('session-token')
    const post = calls.find((c) => c.method === 'POST' && c.path === '/admin/v1/auth/session')
    expect(JSON.parse(post?.body ?? '{}')).toEqual({ code: 'one-time-code' })
    expect(calls.filter((c) => c.path === '/admin/v1/auth/session')).toHaveLength(1)
    expect(history.location.search).toBe('?tab=x')
    // The person is shown in the sidebar; signing out ends the server session.
    expect((await screen.findAllByText('Aigerim')).length).toBeGreaterThan(0)
    await userEvent.setup().click(screen.getByRole('button', { name: 'Sign out' }))
    expect(
      await screen.findByRole('button', { name: 'Sign in with Company SSO' }),
    ).toBeInTheDocument()
    const logout = calls.find((c) => c.path === '/admin/v1/auth/logout')
    expect(logout?.method).toBe('POST')
    expect(logout?.headers.Authorization).toBe('Bearer session-token')
    expect(window.sessionStorage.getItem('jafari.admin.token')).toBeNull()
  })

  it('explains a used or expired code', async () => {
    mockApi({
      'GET /admin/v1/auth/config': OIDC,
      'POST /admin/v1/auth/session': apiError(
        400,
        'InvalidLoginCode',
        'unknown or expired login code',
      ),
    })
    renderAt('/?login=stale')
    expect(await screen.findByRole('alert')).toHaveTextContent('already used')
    expect(window.sessionStorage.getItem('jafari.admin.token')).toBeNull()
  })

  it('shows why the identity provider sign-in failed and clears the parameter', async () => {
    mockApi({ 'GET /admin/v1/auth/config': OIDC })
    const history = renderAt('/?loginError=denied')
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'your account has no role on this node',
    )
    expect(history.location.search).toBe('')
  })

  it('keeps the admin token working and shows it as the identity', async () => {
    setToken('t')
    mockApi({
      ...OVERVIEW,
      'GET /admin/v1/auth/whoami': {
        kind: 'admin-token',
        id: null,
        name: null,
        groups: [],
        roles: [],
        permissions: ['*'],
        expiresAt: null,
      },
    })
    renderAt('/')
    expect(await screen.findByRole('heading', { name: 'Overview' })).toBeInTheDocument()
    expect((await screen.findAllByText('Admin token')).length).toBeGreaterThan(0)
  })
})
