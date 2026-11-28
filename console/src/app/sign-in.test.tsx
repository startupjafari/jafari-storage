import { describe, expect, it, vi } from 'vitest'
import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { createMemoryHistory } from '@tanstack/react-router'
import { QueryClient } from '@tanstack/react-query'
import { App } from './app'
import { setToken } from 'shared/api/auth'
import {
  ADMIN_TOKEN_WHOAMI,
  AUTH_CONFIG_ALL,
  INFO,
  apiError,
  json,
  mockApi,
  notImplemented,
  passwordWhoami,
} from '../test/mockApi'

function renderAt(path: string) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  })
  const history = createMemoryHistory({ initialEntries: [`/console${path}`] })
  render(<App queryClient={queryClient} history={history} />)
  return history
}

const OIDC_ONLY_TOKEN = {
  tokenLogin: true,
  passwordLogin: false,
  oidc: { displayName: 'Company SSO', loginUrl: '/admin/v1/auth/oidc/login' },
}

const OIDC_WHOAMI = {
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

describe('password sign-in', () => {
  it('signs in with a username and password and shows the console user', async () => {
    const who = passwordWhoami()
    const { calls } = mockApi({
      ...OVERVIEW,
      'GET /admin/v1/auth/config': AUTH_CONFIG_ALL,
      'POST /admin/v1/auth/login': json({
        token: 'session-token',
        expiresAt: who.expiresAt,
        identity: who,
      }),
      'GET /admin/v1/auth/whoami': who,
    })
    const user = userEvent.setup()
    renderAt('/')
    await user.type(await screen.findByLabelText('Username'), 'Aigerim ')
    await user.type(screen.getByLabelText('Password'), 'correct horse battery')
    await user.click(screen.getByRole('button', { name: 'Sign in' }))

    expect(await screen.findByRole('heading', { name: 'Overview', level: 1 })).toBeInTheDocument()
    const login = calls.find((c) => c.path === '/admin/v1/auth/login')
    expect(JSON.parse(login?.body ?? '{}')).toEqual({
      username: 'Aigerim',
      password: 'correct horse battery',
    })
    expect(window.sessionStorage.getItem('jafari.admin.token')).toBe('session-token')
    expect(
      await screen.findByRole('button', { name: 'Account menu: Aigerim Sadykova' }),
    ).toBeInTheDocument()
  })

  it('asks for both fields before sending anything', async () => {
    const { calls } = mockApi({ 'GET /admin/v1/auth/config': AUTH_CONFIG_ALL })
    const user = userEvent.setup()
    renderAt('/')
    await user.click(await screen.findByRole('button', { name: 'Sign in' }))
    expect(screen.getByText('Enter your username')).toBeInTheDocument()
    expect(screen.getByText('Enter your password')).toBeInTheDocument()
    expect(screen.getByLabelText('Username')).toHaveAttribute('aria-invalid', 'true')
    expect(calls.some((c) => c.path === '/admin/v1/auth/login')).toBe(false)
  })

  it('says only "wrong username or password" on 401 and stays on the form', async () => {
    mockApi({
      'GET /admin/v1/auth/config': AUTH_CONFIG_ALL,
      'POST /admin/v1/auth/login': apiError(401, 'InvalidCredentials', 'invalid credentials'),
    })
    const user = userEvent.setup()
    renderAt('/')
    await user.type(await screen.findByLabelText('Username'), 'aigerim')
    await user.type(screen.getByLabelText('Password'), 'nope')
    await user.click(screen.getByRole('button', { name: 'Sign in' }))
    expect(await screen.findByText('Wrong username or password')).toBeInTheDocument()
    expect(screen.queryByText('invalid credentials')).toBeNull()
    expect(screen.getByLabelText('Username')).toHaveValue('aigerim')
    expect(window.sessionStorage.getItem('jafari.admin.token')).toBeNull()
  })

  it('tells how long to wait after too many attempts (429)', async () => {
    mockApi({
      'GET /admin/v1/auth/config': AUTH_CONFIG_ALL,
      'POST /admin/v1/auth/login': () =>
        new Response(
          JSON.stringify({
            error: { code: 'TooManyAttempts', message: 'slow down', retryAfterSecs: 90 },
          }),
          { status: 429, headers: { 'Content-Type': 'application/json', 'Retry-After': '90' } },
        ),
    })
    const user = userEvent.setup()
    renderAt('/')
    await user.type(await screen.findByLabelText('Username'), 'aigerim')
    await user.type(screen.getByLabelText('Password'), 'secret-secret')
    await user.click(screen.getByRole('button', { name: 'Sign in' }))
    expect(await screen.findByText('Too many sign-in attempts')).toBeInTheDocument()
    expect(screen.getByText('Try again in 2 minutes.')).toBeInTheDocument()
  })

  it('says the server could not be reached on a network failure', async () => {
    mockApi({
      'GET /admin/v1/auth/config': AUTH_CONFIG_ALL,
      'POST /admin/v1/auth/login': () => {
        throw new TypeError('Failed to fetch')
      },
    })
    const user = userEvent.setup()
    renderAt('/')
    await user.type(await screen.findByLabelText('Username'), 'aigerim')
    await user.type(screen.getByLabelText('Password'), 'secret-secret')
    await user.click(screen.getByRole('button', { name: 'Sign in' }))
    expect(await screen.findByText('The server could not be reached.')).toBeInTheDocument()
  })

  it('shows and hides the password', async () => {
    mockApi({ 'GET /admin/v1/auth/config': AUTH_CONFIG_ALL })
    const user = userEvent.setup()
    renderAt('/')
    const password = await screen.findByLabelText('Password')
    expect(password).toHaveAttribute('type', 'password')
    await user.click(screen.getByRole('button', { name: 'Show password' }))
    expect(password).toHaveAttribute('type', 'text')
    await user.click(screen.getByRole('button', { name: 'Hide password' }))
    expect(password).toHaveAttribute('type', 'password')
  })

  it('goes to the identity provider with the OIDC button', async () => {
    mockApi({ 'GET /admin/v1/auth/config': AUTH_CONFIG_ALL })
    const assign = vi.fn()
    vi.stubGlobal('location', { ...window.location, assign })
    const user = userEvent.setup()
    renderAt('/')
    await user.click(await screen.findByRole('button', { name: 'Sign in with Company SSO' }))
    expect(assign).toHaveBeenCalledWith('/admin/v1/auth/oidc/login')
    vi.unstubAllGlobals()
  })

  it('keeps the admin token as the break-glass way in', async () => {
    const { calls } = mockApi({
      ...OVERVIEW,
      'GET /admin/v1/auth/config': AUTH_CONFIG_ALL,
      'GET /admin/v1/auth/whoami': ADMIN_TOKEN_WHOAMI,
    })
    const user = userEvent.setup()
    renderAt('/')
    await user.click(await screen.findByRole('button', { name: 'Sign in with admin token' }))
    expect(screen.queryByLabelText('Username')).toBeNull()
    await user.type(screen.getByLabelText('Admin token'), 'break-glass')
    await user.click(screen.getByRole('button', { name: 'Sign in' }))
    expect(await screen.findByRole('heading', { name: 'Overview', level: 1 })).toBeInTheDocument()
    const check = calls.find((c) => c.path === '/admin/v1/info')
    expect(check?.headers.Authorization).toBe('Bearer break-glass')
  })

  it('returns from the token form to the password form', async () => {
    mockApi({ 'GET /admin/v1/auth/config': AUTH_CONFIG_ALL })
    const user = userEvent.setup()
    renderAt('/')
    await user.click(await screen.findByRole('button', { name: 'Sign in with admin token' }))
    await user.click(screen.getByRole('button', { name: 'Back to username and password' }))
    expect(screen.getByLabelText('Username')).toBeInTheDocument()
  })
})

describe('OIDC and token-only nodes', () => {
  it('offers the identity provider next to the token when the node has no console users', async () => {
    mockApi({ 'GET /admin/v1/auth/config': OIDC_ONLY_TOKEN })
    renderAt('/')
    expect(await screen.findByRole('button', { name: 'Sign in with Company SSO' })).toBeEnabled()
    expect(screen.getByLabelText('Admin token')).toBeInTheDocument()
    expect(screen.queryByLabelText('Username')).toBeNull()
  })

  it('shows only the token form on a node that does not describe its sign-in', async () => {
    mockApi({})
    renderAt('/')
    expect(await screen.findByLabelText('Admin token')).toBeInTheDocument()
    await waitFor(() => expect(screen.queryByRole('button', { name: /Sign in with/ })).toBeNull())
  })

  it('hides the token form when the node only allows OIDC', async () => {
    mockApi({ 'GET /admin/v1/auth/config': { ...OIDC_ONLY_TOKEN, tokenLogin: false } })
    renderAt('/')
    expect(
      await screen.findByRole('button', { name: 'Sign in with Company SSO' }),
    ).toBeInTheDocument()
    expect(screen.queryByLabelText('Admin token')).toBeNull()
  })

  it('exchanges the one-time code, keeps the session token and removes the code from the address', async () => {
    const { calls } = mockApi({
      ...OVERVIEW,
      'GET /admin/v1/auth/config': OIDC_ONLY_TOKEN,
      'POST /admin/v1/auth/session': json({
        token: 'session-token',
        expiresAt: OIDC_WHOAMI.expiresAt,
        identity: OIDC_WHOAMI,
      }),
      'GET /admin/v1/auth/whoami': OIDC_WHOAMI,
    })
    const history = renderAt('/?login=one-time-code&tab=x')
    expect(await screen.findByRole('heading', { name: 'Overview' })).toBeInTheDocument()
    expect(window.sessionStorage.getItem('jafari.admin.token')).toBe('session-token')
    const post = calls.find((c) => c.method === 'POST' && c.path === '/admin/v1/auth/session')
    expect(JSON.parse(post?.body ?? '{}')).toEqual({ code: 'one-time-code' })
    expect(calls.filter((c) => c.path === '/admin/v1/auth/session')).toHaveLength(1)
    expect(history.location.search).toBe('?tab=x')

    // The person is shown at the bottom of the sidebar; signing out ends the server session.
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Account menu: Aigerim' }))
    await user.click(await screen.findByRole('menuitem', { name: 'Sign out' }))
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
      'GET /admin/v1/auth/config': OIDC_ONLY_TOKEN,
      'POST /admin/v1/auth/session': apiError(
        400,
        'InvalidLoginCode',
        'unknown or expired login code',
      ),
    })
    renderAt('/?login=stale')
    expect(await screen.findByText(/already used/)).toBeInTheDocument()
    expect(window.sessionStorage.getItem('jafari.admin.token')).toBeNull()
  })

  it('shows why the identity provider sign-in failed and clears the parameter', async () => {
    mockApi({ 'GET /admin/v1/auth/config': OIDC_ONLY_TOKEN })
    const history = renderAt('/?loginError=denied')
    expect(await screen.findByText(/your account has no role on this node/)).toBeInTheDocument()
    expect(history.location.search).toBe('')
  })

  it('keeps the admin token working and shows it as the identity', async () => {
    setToken('t')
    mockApi({ ...OVERVIEW, 'GET /admin/v1/auth/whoami': ADMIN_TOKEN_WHOAMI })
    renderAt('/')
    expect(await screen.findByRole('heading', { name: 'Overview' })).toBeInTheDocument()
    expect(
      await screen.findByRole('button', { name: 'Account menu: Admin token' }),
    ).toBeInTheDocument()
  })
})
