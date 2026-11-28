import { vi } from 'vitest'

export interface Call {
  method: string
  path: string
  query: URLSearchParams
  headers: Record<string, string>
  body: string | undefined
}

type Handler = (call: Call) => Response | Promise<Response>

export function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  })
}

export function apiError(status: number, code: string, message: string): Response {
  return json({ error: { code, message } }, status)
}

export const notImplemented = () =>
  apiError(501, 'NotImplemented', 'placement is not configured on this node')

/** A handler, a canned Response, or a JSON body answered with 200. */
export type Route = Handler | Response | object

/**
 * Stub `fetch` with a route table keyed by "METHOD /path". Unknown routes
 * answer 404 so a test fails loudly instead of hanging.
 */
export function mockApi(routes: Record<string, Route>) {
  const calls: Call[] = []
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = new URL(String(input), 'http://console.test')
    const call: Call = {
      method: (init?.method ?? 'GET').toUpperCase(),
      path: url.pathname,
      query: url.searchParams,
      headers: (init?.headers ?? {}) as Record<string, string>,
      body: typeof init?.body === 'string' ? init.body : undefined,
    }
    calls.push(call)
    const route = routes[`${call.method} ${call.path}`]
    if (route === undefined)
      return apiError(404, 'NoRoute', `no mock for ${call.method} ${call.path}`)
    if (typeof route === 'function') return (route as Handler)(call)
    if (route instanceof Response) return route.clone()
    return json(route)
  })
  vi.stubGlobal('fetch', fetchMock)
  return { calls, fetchMock }
}

export const INFO = {
  product: 'Jafari Storage',
  version: '0.5.0',
  mode: 'standalone',
  region: 'kz-ala-1',
  startedAt: new Date(Date.now() - 3 * 3600 * 1000).toISOString(),
  uptimeSeconds: 3 * 3600 + 120,
  backends: { metadata: 'sqlite', blobs: 'local' },
  store: {
    buckets: 2,
    objectVersions: 1200,
    blobs: 1100,
    blobBytes: 5 * 1024 ** 3,
    pendingBlobs: 0,
    garbageBlobs: 3,
    multipartUploads: 1,
    outboxBacklog: 0,
  },
  capacity: { availableBytes: 60 * 1024 ** 3, totalBytes: 100 * 1024 ** 3 },
  governor: {
    uploadsInFlight: 1,
    downloadsInFlight: 2,
    maxConcurrentUploads: 64,
    maxConcurrentDownloads: 256,
  },
}

/** Who is signed in: the admin token (every permission). */
export const ADMIN_TOKEN_WHOAMI = {
  kind: 'admin-token',
  id: null,
  name: null,
  groups: [],
  roles: [],
  permissions: ['*'],
  expiresAt: null,
}

/** A console user signed in with a password, with the given permissions. */
export function passwordWhoami(permissions: string[] = ['*'], roles: string[] = ['admin']) {
  return {
    kind: 'password',
    id: 'aigerim',
    name: 'Aigerim Sadykova',
    groups: [],
    roles,
    permissions,
    expiresAt: new Date(Date.now() + 12 * 3600_000).toISOString(),
  }
}

/** The sign-in options of a node with console users, OIDC and the admin token. */
export const AUTH_CONFIG_ALL = {
  tokenLogin: true,
  passwordLogin: true,
  oidc: { displayName: 'Company SSO', loginUrl: '/admin/v1/auth/oidc/login' },
}
