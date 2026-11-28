// The one place that talks HTTP: base path, bearer token, JSON bodies and
// the admin API's error envelope `{"error":{"code","message"}}`.

import { currentToken, signOut } from './auth'
import { translate } from 'shared/i18n'

export class ApiError extends Error {
  readonly status: number
  readonly code: string
  /** Seconds to wait before trying again (429: `retryAfterSecs` or `Retry-After`). */
  readonly retryAfter: number | undefined

  constructor(status: number, code: string, message: string, retryAfter?: number) {
    super(message)
    this.name = 'ApiError'
    this.status = status
    this.code = code
    this.retryAfter = retryAfter
  }
}

/** The endpoint exists but the feature is not configured on this node. */
export function isNotConfigured(error: unknown): boolean {
  return error instanceof ApiError && error.status === 501
}

/** Signed in, but the identity's roles do not grant this (never signs out). */
export function isForbidden(error: unknown): boolean {
  return error instanceof ApiError && error.status === 403
}

export function isNotFound(error: unknown): boolean {
  return error instanceof ApiError && error.status === 404
}

/**
 * The detail of an error for people: the server's own message (the admin
 * API answers in English; it is shown as the detail under a translated
 * lead), or a translated text for failures the console itself detects.
 */
export function errorMessage(error: unknown): string {
  if (error instanceof ApiError) {
    if (error.code === 'NetworkError') return translate('errors.network')
    if (error.code === 'InvalidResponse') return translate('errors.invalidResponse')
    return error.message
  }
  if (error instanceof Error) return error.message
  return String(error)
}

export type QueryValue = string | number | boolean | null | undefined

export interface RequestOptions {
  method?: 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE'
  query?: Record<string, QueryValue>
  /** Serialized as JSON. */
  json?: unknown
  /** Sent as is (`text/plain`), e.g. a policy document typed by the user. */
  text?: string
  /** Use this token instead of the stored one (sign-in check). */
  token?: string
  /** Do not sign out on 401 (sign-in check). */
  noSignOutOn401?: boolean
  signal?: AbortSignal
}

export function buildUrl(path: string, query?: Record<string, QueryValue>): string {
  if (!query) return path
  const params = new URLSearchParams()
  for (const [key, value] of Object.entries(query)) {
    if (value === undefined || value === null || value === '') continue
    params.set(key, String(value))
  }
  const qs = params.toString()
  return qs ? `${path}?${qs}` : path
}

function retryAfterOf(
  response: Response,
  body: Record<string, unknown> | null,
): number | undefined {
  const fromBody = body?.retryAfterSecs
  if (typeof fromBody === 'number' && Number.isFinite(fromBody)) return Math.max(0, fromBody)
  const header = response.headers.get('Retry-After')
  if (!header) return undefined
  const secs = Number(header)
  if (Number.isFinite(secs)) return Math.max(0, secs)
  const at = Date.parse(header)
  return Number.isNaN(at) ? undefined : Math.max(0, Math.ceil((at - Date.now()) / 1000))
}

/**
 * The admin API's error envelope, in either of its shapes: `{"error":{"code","message"}}`
 * (most endpoints) or `{"error":"Code","message":…,"retryAfterSecs"?}` (sign-in and
 * accounts). Anything else becomes `HTTP<status>` with the start of the body.
 */
async function parseError(response: Response): Promise<ApiError> {
  let text = ''
  try {
    text = await response.text()
  } catch {
    // ignore
  }
  let body: Record<string, unknown> | null = null
  if (text) {
    try {
      const parsed: unknown = JSON.parse(text)
      if (parsed && typeof parsed === 'object') body = parsed as Record<string, unknown>
    } catch {
      // not JSON
    }
  }
  const retryAfter = retryAfterOf(response, body)
  const fallbackMessage = response.statusText || 'request failed'
  const err = body?.error
  if (err && typeof err === 'object') {
    const e = err as { code?: unknown; message?: unknown; retryAfterSecs?: unknown }
    return new ApiError(
      response.status,
      typeof e.code === 'string' ? e.code : `HTTP${response.status}`,
      typeof e.message === 'string' ? e.message : fallbackMessage,
      retryAfter ?? retryAfterOf(response, e as Record<string, unknown>),
    )
  }
  if (typeof err === 'string') {
    const message = body?.message
    return new ApiError(
      response.status,
      err,
      typeof message === 'string' ? message : fallbackMessage,
      retryAfter,
    )
  }
  const fallback = text.trim().slice(0, 200) || response.statusText || `HTTP ${response.status}`
  return new ApiError(response.status, `HTTP${response.status}`, fallback, retryAfter)
}

/** Relative URLs: the console is served from the same origin as the API. */
export async function request<T>(path: string, options: RequestOptions = {}): Promise<T> {
  const headers: Record<string, string> = { Accept: 'application/json' }
  const token = options.token ?? currentToken()
  if (token) headers.Authorization = `Bearer ${token}`
  let body: string | undefined
  if (options.json !== undefined) {
    headers['Content-Type'] = 'application/json'
    body = JSON.stringify(options.json)
  } else if (options.text !== undefined) {
    headers['Content-Type'] = 'text/plain; charset=utf-8'
    body = options.text
  }
  let response: Response
  try {
    response = await fetch(buildUrl(path, options.query), {
      method: options.method ?? 'GET',
      headers,
      body,
      signal: options.signal,
      credentials: 'same-origin',
    })
  } catch (e) {
    if (e instanceof DOMException && e.name === 'AbortError') throw e
    throw new ApiError(0, 'NetworkError', 'the server could not be reached')
  }
  if (!response.ok) {
    const error = await parseError(response)
    if (response.status === 401 && !options.noSignOutOn401) signOut('expired')
    throw error
  }
  if (response.status === 204) return undefined as T
  const text = await response.text()
  if (!text) return undefined as T
  try {
    return JSON.parse(text) as T
  } catch {
    throw new ApiError(
      response.status,
      'InvalidResponse',
      'the server sent a response that is not JSON',
    )
  }
}
