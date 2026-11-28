import { describe, expect, it } from 'vitest'
import { render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { createMemoryHistory } from '@tanstack/react-router'
import { QueryClient } from '@tanstack/react-query'
import { App } from './app'
import { setToken } from 'shared/api/auth'
import { applyTheme } from 'shared/lib/theme'
import {
  ADMIN_TOKEN_WHOAMI,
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
  return render(<App queryClient={queryClient} history={history} />)
}

const now = new Date().toISOString()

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

describe('shell', () => {
  const cache = { 'GET /admin/v1/info': INFO, 'GET /admin/v1/cache': notImplemented() }

  it('shows the signed-in account at the bottom of the sidebar with its menu', async () => {
    setToken('t')
    mockApi({ ...cache, 'GET /admin/v1/auth/whoami': passwordWhoami() })
    const user = userEvent.setup()
    renderAt('/cache')
    const plate = await screen.findByRole('button', { name: 'Account menu: Aigerim Sadykova' })
    expect(within(plate).getByText('AS')).toBeInTheDocument()
    expect(within(plate).getByText('@aigerim')).toBeInTheDocument()
    await user.click(plate)
    const menu = await screen.findByRole('menu')
    expect(within(menu).getByRole('menuitem', { name: 'Account settings' })).toHaveAttribute(
      'href',
      '/console/account',
    )
    expect(within(menu).getByRole('menuitem', { name: /Language/ })).toBeInTheDocument()
    expect(within(menu).getByRole('menuitem', { name: /Theme/ })).toBeInTheDocument()
    // Sign out is last, behind its own separator.
    const items = within(menu).getAllByRole('menuitem')
    expect(items[items.length - 1]).toHaveTextContent('Sign out')
    await user.click(within(menu).getByRole('menuitem', { name: 'Account settings' }))
    expect(await screen.findByRole('heading', { name: 'Account', level: 1 })).toBeInTheDocument()
  })

  it('switches between light, dark and system themes in the account settings', async () => {
    applyTheme('system')
    setToken('t')
    mockApi({
      'GET /admin/v1/auth/whoami': passwordWhoami(),
      'GET /admin/v1/account': ACCOUNT,
    })
    const user = userEvent.setup()
    renderAt('/account')
    await user.click(await screen.findByRole('button', { name: 'Preferences' }))
    const pick = async (name: string) => {
      await user.click(await screen.findByRole('combobox', { name: 'Theme' }))
      await user.click(await screen.findByRole('option', { name }))
    }
    await pick('Dark')
    expect(document.documentElement).toHaveClass('dark')
    expect(window.localStorage.getItem('jafari.console.theme')).toBe('dark')
    expect(screen.getByRole('combobox', { name: 'Theme' })).toHaveTextContent('Dark')
    await pick('Light')
    expect(document.documentElement).not.toHaveClass('dark')
    expect(document.documentElement).toHaveClass('light')
    await pick('System')
    expect(window.localStorage.getItem('jafari.console.theme')).toBeNull()
  })

  it('groups the sidebar into sections and folds a section with pages', async () => {
    setToken('t')
    mockApi({ ...cache, 'GET /admin/v1/auth/whoami': ADMIN_TOKEN_WHOAMI })
    const user = userEvent.setup()
    renderAt('/cache')
    const sidebar = await screen.findByRole('navigation', { name: 'Main' })
    for (const heading of ['Data', 'Access & security', 'Infrastructure']) {
      expect(within(sidebar).getByText(heading)).toBeInTheDocument()
    }
    // The open page's section is unfolded and its page is current.
    const placement = within(sidebar).getByRole('button', { name: 'Placement' })
    expect(placement).toHaveAttribute('aria-expanded', 'true')
    expect(within(sidebar).getByRole('link', { name: 'Smart Cache' })).toHaveAttribute(
      'aria-current',
      'page',
    )
    await user.click(placement)
    expect(placement).toHaveAttribute('aria-expanded', 'false')
    expect(within(sidebar).queryByRole('link', { name: 'Smart Cache' })).toBeNull()
    await user.click(placement)
    expect(within(sidebar).getByRole('link', { name: 'Backends' })).toBeInTheDocument()
  })

  it('opens "More" on phones and closes it after navigating', async () => {
    setToken('t')
    mockApi({
      ...cache,
      'GET /admin/v1/auth/whoami': ADMIN_TOKEN_WHOAMI,
      'GET /admin/v1/encryption': {
        enabled: true,
        provider: 'local',
        currentKeyId: 'local:1',
        keys: [],
        logicalBytes: 0,
        storedBytes: 0,
      },
    })
    const user = userEvent.setup()
    renderAt('/cache')
    const more = await screen.findByRole('button', { name: 'More' })
    expect(more).toHaveAttribute('aria-expanded', 'false')
    await user.click(more)
    expect(more).toHaveAttribute('aria-expanded', 'true')
    expect(more).toHaveAccessibleName('Close')
    const island = document.getElementById('bottom-nav-more') as HTMLElement
    expect(within(island).getByRole('link', { name: 'Account settings' })).toBeInTheDocument()
    expect(within(island).getByRole('button', { name: 'Sign out' })).toBeInTheDocument()
    await user.click(within(island).getByRole('link', { name: 'Encryption' }))
    expect(await screen.findByRole('heading', { name: 'Encryption', level: 1 })).toBeInTheDocument()
    await waitFor(() => expect(document.getElementById('bottom-nav-more')).toBeNull())
  })

  it('closes "More" with Escape', async () => {
    setToken('t')
    mockApi({ ...cache, 'GET /admin/v1/auth/whoami': ADMIN_TOKEN_WHOAMI })
    const user = userEvent.setup()
    renderAt('/cache')
    await user.click(await screen.findByRole('button', { name: 'More' }))
    expect(document.getElementById('bottom-nav-more')).not.toBeNull()
    await user.keyboard('{Escape}')
    await waitFor(() => expect(document.getElementById('bottom-nav-more')).toBeNull())
  })

  it('gives a user without roles only the account, not a broken overview', async () => {
    setToken('t')
    mockApi({
      'GET /admin/v1/auth/whoami': passwordWhoami([], []),
      'GET /admin/v1/account': ACCOUNT,
    })
    renderAt('/')
    expect(await screen.findByRole('heading', { name: 'Account', level: 1 })).toBeInTheDocument()
    const sidebar = screen.getByRole('navigation', { name: 'Main' })
    expect(within(sidebar).queryAllByRole('link')).toHaveLength(0)
  })

  it('shows a 403 screen for a page the roles do not allow', async () => {
    setToken('t')
    mockApi({ 'GET /admin/v1/auth/whoami': passwordWhoami(['admin:Read']) })
    renderAt('/audit')
    expect(
      await screen.findByRole('heading', { name: 'Insufficient permissions' }),
    ).toBeInTheDocument()
    const sidebar = screen.getByRole('navigation', { name: 'Main' })
    expect(within(sidebar).queryByRole('link', { name: 'Audit log' })).toBeNull()
    expect(within(sidebar).getByRole('link', { name: 'Buckets' })).toBeInTheDocument()
  })
})

describe('states', () => {
  it('shows "not configured" as a friendly panel, not an error', async () => {
    setToken('t')
    mockApi({ 'GET /admin/v1/info': INFO, 'GET /admin/v1/cache': notImplemented() })
    renderAt('/cache')
    expect(
      await screen.findByText('Smart Cache is not configured on this node.'),
    ).toBeInTheDocument()
    expect(screen.queryByRole('alert')).toBeNull()
    expect(screen.queryByRole('button', { name: 'Purge cache' })).toBeNull()
  })

  it('shows the server message on errors and retries on request', async () => {
    setToken('t')
    let fail = true
    const { calls } = mockApi({
      'GET /admin/v1/info': INFO,
      'GET /admin/v1/access-keys': () =>
        fail
          ? apiError(500, 'InternalError', 'metadata store is locked')
          : json({ accessKeys: [] }),
    })
    const user = userEvent.setup()
    renderAt('/access-keys')
    const alert = await screen.findByRole('alert')
    expect(alert).toHaveTextContent('metadata store is locked')
    expect(alert).toHaveTextContent('InternalError')
    fail = false
    await user.click(within(alert).getByRole('button', { name: 'Try again' }))
    expect(await screen.findByText('No access keys yet')).toBeInTheDocument()
    expect(calls.filter((c) => c.path === '/admin/v1/access-keys').length).toBe(2)
  })

  it('explains an empty bucket list and what to do next', async () => {
    setToken('t')
    mockApi({
      'GET /admin/v1/info': INFO,
      'GET /admin/v1/buckets': { buckets: [] },
      'GET /admin/v1/usage': { tenants: [], buckets: [] },
    })
    renderAt('/buckets')
    expect(await screen.findByText('No buckets yet')).toBeInTheDocument()
    expect(screen.getByText(/aws s3 mb/)).toBeInTheDocument()
  })
})

describe('overview dashboard', () => {
  const base = {
    'GET /admin/v1/info': INFO,
    'GET /admin/v1/governor': {
      mode: 'performance',
      pressure: 0.1,
      signals: { cpu: 0.1, memory: 0.1, disk: 0.1, latencyMs: 5 },
      sinceSecs: 60,
      transitions: 0,
      uploadShare: 1,
      background: [],
      transfers: {
        uploadsInFlight: 0,
        downloadsInFlight: 0,
        maxConcurrentUploads: 64,
        maxConcurrentDownloads: 64,
      },
    },
    'GET /admin/v1/cache': notImplemented(),
    'GET /admin/v1/cluster': notImplemented(),
    'GET /admin/v1/migrations': notImplemented(),
    'GET /admin/v1/encryption': {
      enabled: true,
      provider: 'local',
      currentKeyId: 'local:1',
      keys: [],
      logicalBytes: 4096,
      storedBytes: 1024,
    },
  }

  it('says "all clear" when nothing needs attention', async () => {
    setToken('t')
    mockApi({
      ...base,
      'GET /admin/v1/usage': { tenants: [], buckets: [] },
      'GET /admin/v1/integrity': {
        summary: { unverified: 0, healthy: 5, corrupted: 0, missing: 0, oldestVerification: now },
        damaged: [],
        next: null,
      },
      'GET /admin/v1/jobs': { counts: { done: 3 }, jobs: [], next: null },
    })
    renderAt('/')
    expect(await screen.findByText('All clear')).toBeInTheDocument()
    expect((await screen.findByText('Data health')).previousElementSibling).toHaveTextContent(
      'Healthy',
    )
    expect(
      await screen.findByText(/1 KiB on disk after compression \(75% saved\)/),
    ).toBeInTheDocument()
  })

  it('lists problems with links to where they are fixed', async () => {
    setToken('t')
    mockApi({
      ...base,
      'GET /admin/v1/usage': {
        tenants: [],
        buckets: [
          {
            scope: 'bucket',
            id: 'b1',
            name: 'photos',
            tenantId: 'tn',
            objects: 95,
            bytes: 10,
            deleteMarkers: 0,
            quota: { maxBytes: null, maxObjects: 100 },
          },
        ],
      },
      'GET /admin/v1/integrity': {
        summary: { unverified: 0, healthy: 5, corrupted: 1, missing: 0, oldestVerification: now },
        damaged: [
          {
            blobId: 'blob-9',
            health: 'corrupted',
            size: 10,
            verifiedAt: now,
            affects: [{ type: 'version', bucket: 'photos', key: '2026/cat.jpg' }],
          },
        ],
        next: null,
      },
      'GET /admin/v1/jobs': { counts: { failed: 2 }, jobs: [], next: null },
    })
    renderAt('/')
    const panel = (await screen.findByText('Needs attention')).closest(
      '[data-slot="card"]',
    ) as HTMLElement
    expect(await within(panel).findByText(/2 background jobs failed/)).toBeInTheDocument()
    expect(within(panel).getByRole('link', { name: /Review jobs/ })).toHaveAttribute(
      'href',
      '/console/intents',
    )
    expect(within(panel).getByText('photos/2026/cat.jpg')).toBeInTheDocument()
    expect(
      within(panel)
        .getByRole('link', { name: /Open object/ })
        .getAttribute('href'),
    ).toContain('/console/buckets/photos')
    expect(within(panel).getByText(/is at 95% of its quota/)).toBeInTheDocument()
    expect(screen.getByText('1 damaged')).toBeInTheDocument()
  })
})
