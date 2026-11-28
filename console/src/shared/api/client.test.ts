import { describe, expect, it, vi } from 'vitest'
import { ApiError, buildUrl, isNotConfigured, request } from './client'
import { currentToken, setToken, signOutReason, subscribe } from './auth'
import { apiError, json, mockApi } from '../../test/mockApi'

describe('buildUrl', () => {
  it('skips empty values and encodes the rest', () => {
    expect(
      buildUrl('/x', { a: 'b c', empty: '', none: undefined, nil: null, n: 0, f: false }),
    ).toBe('/x?a=b+c&n=0&f=false')
    expect(buildUrl('/x', {})).toBe('/x')
    expect(buildUrl('/x')).toBe('/x')
  })
})

describe('request', () => {
  it('sends the stored token as a bearer header and parses JSON', async () => {
    setToken('secret-token')
    const { calls } = mockApi({ 'GET /admin/v1/info': { version: '1' } })
    await expect(request('/admin/v1/info')).resolves.toEqual({ version: '1' })
    expect(calls[0]?.headers.Authorization).toBe('Bearer secret-token')
  })

  it('serializes JSON bodies and sends text bodies as is', async () => {
    const { calls } = mockApi({
      'PUT /a': (c) => json({ got: c.body }),
      'PUT /b': (c) => json({ got: c.body }),
    })
    await request('/a', { method: 'PUT', json: { maxBytes: 5, maxObjects: null } })
    await request('/b', { method: 'PUT', text: '{ "raw": true }' })
    expect(calls[0]?.body).toBe('{"maxBytes":5,"maxObjects":null}')
    expect(calls[0]?.headers['Content-Type']).toBe('application/json')
    expect(calls[1]?.body).toBe('{ "raw": true }')
    expect(calls[1]?.headers['Content-Type']).toMatch(/^text\/plain/)
  })

  it('returns undefined for 204 No Content', async () => {
    mockApi({ 'DELETE /k': new Response(null, { status: 204 }) })
    await expect(request('/k', { method: 'DELETE' })).resolves.toBeUndefined()
  })

  it('turns the error envelope into an ApiError with status, code and message', async () => {
    mockApi({ 'DELETE /b': apiError(409, 'BackendInUse', 'the backend still holds copies') })
    const error = await request('/b', { method: 'DELETE' }).catch((e: unknown) => e)
    expect(error).toBeInstanceOf(ApiError)
    expect(error).toMatchObject({
      status: 409,
      code: 'BackendInUse',
      message: 'the backend still holds copies',
    })
  })

  it('recognizes 501 as "not configured"', async () => {
    mockApi({
      'GET /admin/v1/cluster': apiError(
        501,
        'NotImplemented',
        'placement is not configured on this node',
      ),
    })
    const error = await request('/admin/v1/cluster').catch((e: unknown) => e)
    expect(isNotConfigured(error)).toBe(true)
    expect(isNotConfigured(new ApiError(500, 'InternalError', 'x'))).toBe(false)
    expect(isNotConfigured(new Error('x'))).toBe(false)
  })

  it('signs out on 401 and remembers why', async () => {
    setToken('stale')
    const listener = vi.fn()
    const unsubscribe = subscribe(listener)
    mockApi({
      'GET /admin/v1/usage': apiError(401, 'Unauthorized', 'invalid or missing bearer token'),
    })
    const error = await request('/admin/v1/usage').catch((e: unknown) => e)
    unsubscribe()
    expect(error).toMatchObject({ status: 401, code: 'Unauthorized' })
    expect(currentToken()).toBeNull()
    expect(signOutReason()).toBe('expired')
    expect(listener).toHaveBeenCalled()
  })

  it('keeps the session on 401 when asked (sign-in check)', async () => {
    setToken('good')
    mockApi({ 'GET /admin/v1/info': apiError(401, 'Unauthorized', 'nope') })
    await expect(
      request('/admin/v1/info', { token: 'bad', noSignOutOn401: true }),
    ).rejects.toMatchObject({
      status: 401,
    })
    expect(currentToken()).toBe('good')
  })

  it('falls back to the status line for non-JSON errors', async () => {
    mockApi({
      'GET /x': new Response('upstream exploded', { status: 502, statusText: 'Bad Gateway' }),
    })
    await expect(request('/x')).rejects.toMatchObject({
      status: 502,
      code: 'HTTP502',
      message: 'upstream exploded',
    })
    mockApi({ 'GET /y': new Response('', { status: 503, statusText: 'Service Unavailable' }) })
    await expect(request('/y')).rejects.toMatchObject({
      status: 503,
      message: 'Service Unavailable',
    })
  })

  it('reports network failures as ApiError status 0', async () => {
    vi.stubGlobal('fetch', vi.fn().mockRejectedValue(new TypeError('Failed to fetch')))
    await expect(request('/x')).rejects.toMatchObject({ status: 0, code: 'NetworkError' })
  })

  it('rejects a 200 that is not JSON', async () => {
    mockApi({ 'GET /x': new Response('<html>', { status: 200 }) })
    await expect(request('/x')).rejects.toMatchObject({ code: 'InvalidResponse' })
  })
})
