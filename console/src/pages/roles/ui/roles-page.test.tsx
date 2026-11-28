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

function routes(extra: Record<string, unknown> = {}) {
  return {
    'GET /admin/v1/info': INFO,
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
    renderAt('/roles')
    const table = await screen.findByRole('region', { name: 'Roles' })
    const admin = within(table).getByText('admin').closest('tr') as HTMLElement
    expect(within(admin).getByText('built-in')).toBeInTheDocument()
    expect(within(admin).getByRole('button', { name: 'View role admin' })).toBeInTheDocument()
    expect(within(admin).queryByRole('button', { name: /Edit|Delete/ })).toBeNull()

    const custom = within(table).getByText('media-uploader').closest('tr') as HTMLElement
    expect(within(custom).getByText('custom')).toBeInTheDocument()
    expect(within(custom).getByText('media/uploads/*')).toBeInTheDocument()
    expect(
      within(custom).getByRole('button', { name: 'Edit role media-uploader' }),
    ).toBeInTheDocument()
    expect(
      within(custom).getByRole('button', { name: 'Delete role media-uploader' }),
    ).toBeInTheDocument()

    const bindings = await screen.findByRole('region', { name: 'Bindings' })
    expect(within(bindings).getByText('storage-viewers')).toBeInTheDocument()
    expect(within(bindings).getByText('OIDC group')).toBeInTheDocument()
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
    await screen.findByRole('region', { name: 'Roles' })
    await u.click(screen.getByRole('button', { name: 'Create role' }))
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
    await screen.findByRole('region', { name: 'Bindings' })
    await u.click(screen.getByRole('button', { name: 'Bind role' }))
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
