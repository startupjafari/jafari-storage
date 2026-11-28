// The one place that talks HTTP: base path, bearer token, JSON bodies and
// the admin API's error envelope `{"error":{"code","message"}}`.

import { currentToken, signOut } from './auth';
import { translate } from 'shared/i18n';

export class ApiError extends Error {
  readonly status: number;
  readonly code: string;

  constructor(status: number, code: string, message: string) {
    super(message);
    this.name = 'ApiError';
    this.status = status;
    this.code = code;
  }
}

/** The endpoint exists but the feature is not configured on this node. */
export function isNotConfigured(error: unknown): boolean {
  return error instanceof ApiError && error.status === 501;
}

/** Signed in, but the identity's roles do not grant this (never signs out). */
export function isForbidden(error: unknown): boolean {
  return error instanceof ApiError && error.status === 403;
}

export function isNotFound(error: unknown): boolean {
  return error instanceof ApiError && error.status === 404;
}

/**
 * The detail of an error for people: the server's own message (the admin
 * API answers in English; it is shown as the detail under a translated
 * lead), or a translated text for failures the console itself detects.
 */
export function errorMessage(error: unknown): string {
  if (error instanceof ApiError) {
    if (error.code === 'NetworkError') return translate('errors.network');
    if (error.code === 'InvalidResponse') return translate('errors.invalidResponse');
    return error.message;
  }
  if (error instanceof Error) return error.message;
  return String(error);
}

export type QueryValue = string | number | boolean | null | undefined;

export interface RequestOptions {
  method?: 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE';
  query?: Record<string, QueryValue>;
  /** Serialized as JSON. */
  json?: unknown;
  /** Sent as is (`text/plain`), e.g. a policy document typed by the user. */
  text?: string;
  /** Use this token instead of the stored one (sign-in check). */
  token?: string;
  /** Do not sign out on 401 (sign-in check). */
  noSignOutOn401?: boolean;
  signal?: AbortSignal;
}

export function buildUrl(path: string, query?: Record<string, QueryValue>): string {
  if (!query) return path;
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(query)) {
    if (value === undefined || value === null || value === '') continue;
    params.set(key, String(value));
  }
  const qs = params.toString();
  return qs ? `${path}?${qs}` : path;
}

async function parseError(response: Response): Promise<ApiError> {
  let text = '';
  try {
    text = await response.text();
  } catch {
    // ignore
  }
  if (text) {
    try {
      const body = JSON.parse(text) as { error?: { code?: unknown; message?: unknown } };
      const err = body?.error;
      if (err && typeof err === 'object') {
        return new ApiError(
          response.status,
          typeof err.code === 'string' ? err.code : `HTTP${response.status}`,
          typeof err.message === 'string' ? err.message : response.statusText || 'request failed',
        );
      }
    } catch {
      // not JSON
    }
  }
  const fallback = text.trim().slice(0, 200) || response.statusText || `HTTP ${response.status}`;
  return new ApiError(response.status, `HTTP${response.status}`, fallback);
}

/** Relative URLs: the console is served from the same origin as the API. */
export async function request<T>(path: string, options: RequestOptions = {}): Promise<T> {
  const headers: Record<string, string> = { Accept: 'application/json' };
  const token = options.token ?? currentToken();
  if (token) headers.Authorization = `Bearer ${token}`;
  let body: string | undefined;
  if (options.json !== undefined) {
    headers['Content-Type'] = 'application/json';
    body = JSON.stringify(options.json);
  } else if (options.text !== undefined) {
    headers['Content-Type'] = 'text/plain; charset=utf-8';
    body = options.text;
  }
  let response: Response;
  try {
    response = await fetch(buildUrl(path, options.query), {
      method: options.method ?? 'GET',
      headers,
      body,
      signal: options.signal,
      credentials: 'same-origin',
    });
  } catch (e) {
    if (e instanceof DOMException && e.name === 'AbortError') throw e;
    throw new ApiError(0, 'NetworkError', 'the server could not be reached');
  }
  if (!response.ok) {
    const error = await parseError(response);
    if (response.status === 401 && !options.noSignOutOn401) signOut('expired');
    throw error;
  }
  if (response.status === 204) return undefined as T;
  const text = await response.text();
  if (!text) return undefined as T;
  try {
    return JSON.parse(text) as T;
  } catch {
    throw new ApiError(response.status, 'InvalidResponse', 'the server sent a response that is not JSON');
  }
}
