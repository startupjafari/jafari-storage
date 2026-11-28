import { describe, expect, it } from 'vitest'
import { render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { createMemoryHistory } from '@tanstack/react-router'
import { QueryClient } from '@tanstack/react-query'
import { App } from '../../../app/app'
import { setToken } from 'shared/api/auth'
import { INFO, apiError, json, mockApi } from '../../../test/mockApi'

function renderAt(path: string) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  })
  const history = createMemoryHistory({ initialEntries: [`/console${path}`] })
  render(<App queryClient={queryClient} history={history} />)
  return history
}

const now = new Date().toISOString()

const role = (
  name: string,
  builtin: boolean,
  permissions: { action: string; bucket?: string; prefix?: string }[],
) => ({
  name,
  description: builtin ? `Built-in ${name}` : 'Uploads media',
  builtin,
  permissions: permissions.map((p) => ({
    action: p.action,
    bucket: p.bucket ?? null,
    prefix: p.prefix ?? null,
  })),
  createdAt: now,
  updatedAt: now,
})

const ROLES = [
  role('admin', true, [{ action: '*' }]),
  role('viewer', true, [{ action: 'admin:Read' }]),
  role('media-uploader', false, [{ action: 's3:PutObject', bucket: 'media', prefix: 'uploads/' }]),
]

const ACTIONS = {
  actions: [
    { name: '*', plane: 'admin', scopable: false },
    { name: 'admin:Read', plane: 'admin', scopable: false },
    { name: 's3:GetObject', plane: 'data', scopable: true },
    { name: 's3:PutObject', plane: 'data', scopable: true },
  ],
  principalKinds: ['access-key', 'oidc-user', 'oidc-group'],
}

const BINDING = {
  id: 7,
  role: 'viewer',
  principalKind: 'oidc-group',
  principalId: 'storage-viewers',
  createdAt: now,
  createdBy: 'admin-token',
}

const whoami = (permissions: string[]) => ({
  kind: 'password',
  id: 'ops-alice',
  name: 'Alice',
  groups: [],
  roles: [],
  permissions,
  expiresAt: null,
})

function routes(extra: Record<string, unknown> = {}) {
  return {
    'GET /admin/v1/info': INFO,
    'GET /admin/v1/auth/whoami': whoami(['*']),
    'GET /admin/v1/roles': { roles: ROLES, next: null },
    'GET /admin/v1/bindings': { bindings: [BINDING], next: null },
    'GET /admin/v1/rbac/actions': ACTIONS,
    ...extra,
  }
}

describe('roles and bindings', () => {
  it('lists roles; built-in roles can only be viewed, custom ones edited and deleted', async () => {
    setToken('t')
    mockApi(routes())
    const u = userEvent.setup()
    renderAt('/roles')
    const admin = (await screen.findByText('admin')).closest('tr') as HTMLElement
    expect(within(admin).getAllByText('built-in').length).toBeGreaterThan(0)
    await u.click(within(admin).getByRole('button', { name: 'Actions for role admin' }))
    expect(await screen.findByRole('menuitem', { name: 'View' })).toBeInTheDocument()
    expect(screen.queryByRole('menuitem', { name: /Edit|Delete/ })).toBeNull()
    await u.keyboard('{Escape}')

    const custom = screen.getByText('media-uploader').closest('tr') as HTMLElement
    expect(within(custom).getAllByText('custom').length).toBeGreaterThan(0)
    expect(within(custom).getByText('media/uploads/*')).toBeInTheDocument()
    await u.click(within(custom).getByRole('button', { name: 'Actions for role media-uploader' }))
    expect(await screen.findByRole('menuitem', { name: 'Edit' })).toBeInTheDocument()
    expect(screen.getByRole('menuitem', { name: 'Delete' })).toBeInTheDocument()
    await u.keyboard('{Escape}')

    const sections = screen.getByRole('group', { name: 'Sections' })
    await u.click(within(sections).getByRole('button', { name: 'Bindings' }))
    const viewers = (await screen.findByText('storage-viewers')).closest('tr') as HTMLElement
    expect(within(viewers).getByText('OIDC group')).toBeInTheDocument()
    expect(within(viewers).getByText('viewer')).toBeInTheDocument()
  })

  it('offers no changes without admin:ManageRoles', async () => {
    setToken('t')
    mockApi(routes({ 'GET /admin/v1/auth/whoami': whoami(['admin:Read']) }))
    const u = userEvent.setup()
    renderAt('/roles')
    const custom = (await screen.findByText('media-uploader')).closest('tr') as HTMLElement
    expect(screen.queryByRole('button', { name: 'Create role' })).toBeNull()
    await u.click(within(custom).getByRole('button', { name: 'Actions for role media-uploader' }))
    expect(await screen.findByRole('menuitem', { name: 'View' })).toBeInTheDocument()
    expect(screen.queryByRole('menuitem', { name: /Edit|Delete/ })).toBeNull()
    await u.keyboard('{Escape}')
    await u.click(screen.getByRole('button', { name: 'Bindings' }))
    const viewers = (await screen.findByText('storage-viewers')).closest('tr') as HTMLElement
    expect(within(viewers).queryByRole('button', { name: /Actions for the binding/ })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Bind role' })).toBeNull()
  })

  it('creates a custom role with a scoped permission', async () => {
    setToken('t')
    const { calls } = mockApi(
      routes({
        'POST /admin/v1/roles': (c: { body?: string }) =>
          json({ ...role('uploader', false, []), ...JSON.parse(c.body ?? '{}') }, 201),
      }),
    )
    const u = userEvent.setup()
    renderAt('/roles')
    await screen.findByText('media-uploader')
    await u.click(await screen.findByRole('button', { name: 'Create role' }))
    const dialog = await screen.findByRole('dialog', { name: 'Create role' })

    // Nothing is sent before the form is complete.
    await u.click(within(dialog).getByRole('button', { name: 'Create role' }))
    expect(await within(dialog).findByText('Enter a name.')).toBeInTheDocument()

    await u.type(within(dialog).getByLabelText('Name'), 'uploader')
    await u.type(within(dialog).getByLabelText('Description'), 'Puts photos')
    const bucket = within(dialog).getByRole('textbox', { name: 'Bucket 1' })
    expect(bucket).toBeDisabled()
    await u.click(within(dialog).getByRole('combobox', { name: 'Action 1' }))
    await u.click(await screen.findByRole('option', { name: /s3:PutObject/ }))
    expect(bucket).toBeEnabled()
    await u.type(bucket, 'photos')
    await u.type(within(dialog).getByRole('textbox', { name: 'Prefix 1' }), 'in/')

    await u.click(within(dialog).getByRole('button', { name: 'Add permission' }))
    await u.click(within(dialog).getByRole('combobox', { name: 'Action 2' }))
    await u.click(await screen.findByRole('option', { name: /admin:Read/ }))
    expect(within(dialog).getByRole('textbox', { name: 'Bucket 2' })).toBeDisabled()

    await u.click(within(dialog).getByRole('button', { name: 'Create role' }))
    await waitFor(() => expect(calls.some((c) => c.method === 'POST')).toBe(true))
    const post = calls.find((c) => c.method === 'POST')
    expect(JSON.parse(post?.body ?? '{}')).toEqual({
      name: 'uploader',
      description: 'Puts photos',
      permissions: [
        { action: 's3:PutObject', bucket: 'photos', prefix: 'in/' },
        { action: 'admin:Read' },
      ],
    })
    expect(await screen.findByText('Role uploader created')).toBeInTheDocument()
  })

  it('binds a role to an OIDC user', async () => {
    setToken('t')
    const { calls } = mockApi(
      routes({
        'POST /admin/v1/bindings': (c: { body?: string }) =>
          json({ ...BINDING, id: 8, ...JSON.parse(c.body ?? '{}') }, 201),
      }),
    )
    const u = userEvent.setup()
    renderAt('/roles')
    await screen.findByText('media-uploader')
    await u.click(screen.getByRole('button', { name: 'Bindings' }))
    await u.click(await screen.findByRole('button', { name: 'Bind role' }))
    const dialog = await screen.findByRole('dialog', { name: 'Bind role' })
    await u.click(within(dialog).getByRole('combobox', { name: 'Role' }))
    await u.click(await screen.findByRole('option', { name: 'media-uploader' }))
    const kind = within(dialog).getByRole('group', { name: 'Principal type' })
    await u.click(within(kind).getByRole('button', { name: 'OIDC user' }))
    await u.type(within(dialog).getByLabelText('Principal'), 'user-42')
    await u.click(within(dialog).getByRole('button', { name: 'Bind role' }))
    await waitFor(() => expect(calls.some((c) => c.method === 'POST')).toBe(true))
    const post = calls.find((c) => c.method === 'POST')
    expect(JSON.parse(post?.body ?? '{}')).toEqual({
      role: 'media-uploader',
      principalKind: 'oidc-user',
      principalId: 'user-42',
    })
    expect(await screen.findByText('Role media-uploader bound to user-42')).toBeInTheDocument()
  })

  it('binds a role to a console user and filters bindings by principal type', async () => {
    setToken('t')
    const { calls } = mockApi(
      routes({
        'GET /admin/v1/users': {
          users: [
            {
              username: 'ops-alice',
              displayName: 'Alice',
              disabled: false,
              createdAt: now,
              lastLoginAt: null,
              passwordChangedAt: null,
              roles: [],
            },
          ],
          next: null,
        },
        'POST /admin/v1/bindings': (c: { body?: string }) =>
          json({ ...BINDING, id: 9, ...JSON.parse(c.body ?? '{}') }, 201),
      }),
    )
    const u = userEvent.setup()
    renderAt('/roles')
    await screen.findByText('media-uploader')
    await u.click(screen.getByRole('button', { name: 'Bindings' }))
    await u.click(await screen.findByRole('combobox', { name: 'Filter by principal type' }))
    await u.click(await screen.findByRole('option', { name: 'console user' }))
    await waitFor(() =>
      expect(calls.some((c) => c.query.get('principalKind') === 'admin-user')).toBe(true),
    )

    await u.click(screen.getByRole('button', { name: 'Bind role' }))
    const dialog = await screen.findByRole('dialog', { name: 'Bind role' })
    await u.click(within(dialog).getByRole('combobox', { name: 'Role' }))
    await u.click(await screen.findByRole('option', { name: 'viewer' }))
    const kind = within(dialog).getByRole('group', { name: 'Principal type' })
    await u.click(within(kind).getByRole('button', { name: 'console user' }))
    expect(within(dialog).getByText(/username of a console user/)).toBeInTheDocument()
    await u.type(within(dialog).getByLabelText('Principal'), 'ops-alice')
    await u.click(within(dialog).getByRole('button', { name: 'Bind role' }))
    await waitFor(() => expect(calls.some((c) => c.method === 'POST')).toBe(true))
    expect(JSON.parse(calls.find((c) => c.method === 'POST')?.body ?? '{}')).toEqual({
      role: 'viewer',
      principalKind: 'admin-user',
      principalId: 'ops-alice',
    })
  })

  it('keeps the binding filters on the table when they leave nothing to show', async () => {
    setToken('t')
    mockApi(
      routes({
        'GET /admin/v1/bindings': (c: { query: URLSearchParams }) =>
          json({ bindings: c.query.get('principalKind') ? [] : [BINDING], next: null }),
      }),
    )
    const u = userEvent.setup()
    renderAt('/roles')
    await screen.findByText('media-uploader')
    await u.click(screen.getByRole('button', { name: 'Bindings' }))
    expect(await screen.findByText('storage-viewers')).toBeInTheDocument()
    await u.click(screen.getByRole('combobox', { name: 'Filter by principal type' }))
    await u.click(await screen.findByRole('option', { name: 'access key' }))
    expect(await screen.findByText('No bindings of this principal type')).toBeInTheDocument()
    // The filter is still there to be changed back.
    await u.click(screen.getByRole('combobox', { name: 'Filter by principal type' }))
    await u.click(await screen.findByRole('option', { name: 'All principal types' }))
    expect(await screen.findByText('storage-viewers')).toBeInTheDocument()
  })

  it('shows a missing permission (403) as an error and stays signed in', async () => {
    setToken('t')
    mockApi(
      routes({
        'GET /admin/v1/roles': apiError(403, 'AccessDenied', 'admin:Read is not granted'),
        'GET /admin/v1/bindings': apiError(403, 'AccessDenied', 'admin:Read is not granted'),
      }),
    )
    renderAt('/roles')
    const errors = await screen.findAllByText('You do not have permission to see this')
    expect(errors.length).toBeGreaterThan(0)
    expect(screen.getAllByText(/admin:Read is not granted/).length).toBeGreaterThan(0)
    expect(window.sessionStorage.getItem('jafari.admin.token')).toBe('t')
    expect(screen.queryByLabelText('Admin token')).toBeNull()
  })
})
