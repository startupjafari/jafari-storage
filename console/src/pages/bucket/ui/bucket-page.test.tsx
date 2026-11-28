import { describe, expect, it } from 'vitest'
import { render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { createMemoryHistory } from '@tanstack/react-router'
import { QueryClient } from '@tanstack/react-query'
import { App } from '../../../app/app'
import { setToken } from 'shared/api/auth'
import { INFO, apiError, json, mockApi, type Route } from '../../../test/mockApi'
import { prefixCrumbs } from './object-browser'
import { allowedActions } from 'pages/migrations'
import { validateBackend } from 'pages/backends'

const now = new Date().toISOString()

function renderBucket(search = '') {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const history = createMemoryHistory({ initialEntries: [`/console/buckets/photos${search}`] })
  render(<App queryClient={queryClient} history={history} />)
  return history
}

const object = (key: string, size = 100) => ({
  key,
  size,
  etag: 'e',
  lastModified: now,
  storageClass: 'STANDARD',
})

function bucketRoutes(extra: Record<string, Route> = {}) {
  return mockApi({
    'GET /admin/v1/info': INFO,
    'GET /admin/v1/auth/whoami': {
      kind: 'admin-token',
      id: null,
      name: null,
      groups: [],
      roles: [],
      permissions: ['*'],
      expiresAt: null,
    },
    'GET /admin/v1/buckets': {
      buckets: [
        { name: 'photos', tenantId: 'tn', region: 'kz', versioning: 'enabled', createdAt: now },
      ],
    },
    'GET /admin/v1/usage': {
      tenants: [],
      buckets: [
        {
          scope: 'bucket',
          id: 'b1',
          name: 'photos',
          tenantId: 'tn',
          objects: 3,
          bytes: 300,
          deleteMarkers: 0,
          quota: null,
        },
      ],
    },
    'GET /admin/v1/buckets/photos/residency': apiError(
      404,
      'NoSuchResidencyRule',
      'the bucket has no residency rule',
    ),
    'GET /admin/v1/buckets/photos/objects': (c: { query: URLSearchParams }) => {
      const prefix = c.query.get('prefix') ?? ''
      const after = c.query.get('after')
      if (prefix === '') {
        return after
          ? json({ objects: [object('z.txt')], prefixes: [], truncated: false, next: null })
          : json({
              objects: [object('a.txt')],
              prefixes: ['2026/'],
              truncated: true,
              next: 'a.txt',
            })
      }
      return json({
        objects: [object('2026/cat.jpg', 2048)],
        prefixes: [],
        truncated: false,
        next: null,
      })
    },
    'GET /admin/v1/buckets/photos/object': {
      bucket: 'photos',
      key: '2026/cat.jpg',
      versionId: 'v-123',
      isLatest: true,
      deleteMarker: false,
      size: 2048,
      etag: 'abc',
      lastModified: now,
      attributes: {
        content_type: 'image/jpeg',
        user_metadata: { camera: 'x100' },
        intent: 'avatar',
      },
      tags: [{ key: 'team', value: 'ml' }],
      segments: [
        {
          blobId: 'blob-1',
          size: 2048,
          format: 'framed',
          encrypted: true,
          health: 'healthy',
          locations: [
            { blobId: 'blob-1', location: 'node:n1', state: 'ok', verifiedAt: now, createdAt: now },
          ],
        },
      ],
      variants: [{ name: 'thumb', contentType: 'image/webp', width: 128, height: 128, size: 512 }],
    },
    ...extra,
  })
}

describe('bucket page', () => {
  it('browses folders, pages with `next`, and shows object details', async () => {
    setToken('t')
    const { calls } = bucketRoutes()
    const user = userEvent.setup()
    renderBucket()

    expect(await screen.findByRole('button', { name: 'a.txt' })).toBeInTheDocument()
    expect(screen.getByText('No residency rule: copies may live anywhere.')).toBeInTheDocument()
    const list = calls.find((c) => c.path.endsWith('/objects'))
    expect(list?.query.get('delimiter')).toBe('/')

    await user.click(screen.getByRole('button', { name: 'Next page' }))
    expect(await screen.findByRole('button', { name: 'z.txt' })).toBeInTheDocument()
    expect(calls.some((c) => c.path.endsWith('/objects') && c.query.get('after') === 'a.txt')).toBe(
      true,
    )
    await user.click(screen.getByRole('button', { name: 'Previous page' }))
    await user.click(await screen.findByRole('link', { name: /2026\// }))

    await user.click(await screen.findByRole('button', { name: 'cat.jpg' }))
    const panel = await screen.findByRole('region', { name: 'Object' })
    expect(await within(panel).findByText('v-123')).toBeInTheDocument()
    expect(within(panel).getByText('image/jpeg')).toBeInTheDocument()
    expect(within(panel).getByText('x-amz-meta-camera')).toBeInTheDocument()
    expect(within(panel).getByText('team=ml')).toBeInTheDocument()
    expect(within(panel).getByText('framed')).toBeInTheDocument()
    expect(within(panel).getByText('encrypted')).toBeInTheDocument()
    expect(within(panel).getByText('node:n1')).toBeInTheDocument()
    expect(within(panel).getByText('thumb')).toBeInTheDocument()
    const detail = calls.find((c) => c.path.endsWith('/object'))
    expect(detail?.query.get('key')).toBe('2026/cat.jpg')
  })

  it('saves a residency rule and shows the violations hint', async () => {
    setToken('t')
    let saved: string | undefined
    bucketRoutes({
      'PUT /admin/v1/buckets/photos/residency': (c: { body?: string }) => {
        saved = c.body
        return json({
          allowed: ['kz'],
          violations: 4,
          hint: 'copies outside the allowed jurisdictions remain: recall backend copies with a migration',
        })
      },
    })
    const user = userEvent.setup()
    renderBucket()
    await user.click(await screen.findByRole('button', { name: 'Add rule' }))
    await user.type(screen.getByLabelText('Allowed jurisdictions'), 'KZ!')
    await user.click(screen.getByRole('button', { name: 'Save rule' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('not a valid jurisdiction')
    await user.clear(screen.getByLabelText('Allowed jurisdictions'))
    await user.type(screen.getByLabelText('Allowed jurisdictions'), 'kz')
    await user.click(screen.getByRole('button', { name: 'Save rule' }))
    expect(await screen.findByText('4 blobs have copies outside kz.')).toBeInTheDocument()
    expect(screen.getByText(/recall backend copies with a migration/)).toBeInTheDocument()
    expect(JSON.parse(saved ?? '{}')).toEqual({ allowed: ['kz'] })
  })

  it('previews lifecycle as a dry run', async () => {
    setToken('t')
    const { calls } = bucketRoutes({
      'POST /admin/v1/buckets/photos/lifecycle/run': {
        bucket: 'photos',
        dryRun: true,
        expired: 1,
        noncurrentDeleted: 0,
        deleteMarkersRemoved: 0,
        uploadsAborted: 0,
        skipped: 0,
        truncated: false,
        actions: [{ action: 'expire-current', key: 'old.log', version_id: 'v9', rule: 'logs' }],
      },
    })
    const user = userEvent.setup()
    renderBucket()
    await user.click(await screen.findByRole('button', { name: 'Preview (dry run)' }))
    expect(await screen.findByText('old.log')).toBeInTheDocument()
    expect(screen.getByText('Expire current version')).toBeInTheDocument()
    await waitFor(() =>
      expect(calls.find((c) => c.method === 'POST')?.query.get('dryRun')).toBe('true'),
    )
  })
})

describe('helpers', () => {
  it('builds breadcrumbs from a prefix', () => {
    expect(prefixCrumbs('')).toEqual([])
    expect(prefixCrumbs('a/b/')).toEqual([
      ['a', 'a/'],
      ['b', 'a/b/'],
    ])
  })

  it('offers only the migration actions the server accepts', () => {
    expect(allowedActions('running')).toEqual(['pause', 'cancel', 'rollback'])
    expect(allowedActions('paused')).toEqual(['resume', 'cancel', 'rollback'])
    expect(allowedActions('failed')).toEqual(['resume', 'cancel', 'rollback'])
    expect(allowedActions('completed')).toEqual(['rollback'])
    expect(allowedActions('cancelled')).toEqual(['rollback'])
    expect(allowedActions('rolling-back')).toEqual([])
    expect(allowedActions('rolled-back')).toEqual([])
  })

  it('validates a new backend like the server does', () => {
    const ok = {
      name: 'r2-eu',
      kind: 'r2' as const,
      endpoint: 'https://x.r2.cloudflarestorage.com',
      region: 'auto',
      bucket: 'b',
      prefix: '',
      pathStyle: true,
      accessKey: 'AK',
      secretKey: 'SK',
      jurisdiction: 'eu',
      skipCheck: false,
    }
    expect(validateBackend(ok)).toBeNull()
    expect(validateBackend({ ...ok, name: 'R2 EU' })).toMatch(/1-32 characters/)
    expect(validateBackend({ ...ok, endpoint: 'ftp://x' })).toMatch(/http/)
    expect(validateBackend({ ...ok, jurisdiction: '' })).toMatch(/Jurisdiction/)
    expect(validateBackend({ ...ok, secretKey: '' })).toMatch(/secret/)
  })
})
