// Typed wrappers over the admin API, one function per endpoint.

import { request } from './client'
import type {
  AccessKey,
  Account,
  AdminUser,
  UsersPage,
  AuditOutcome,
  AuditPage,
  AuthConfig,
  BindingsPage,
  Backend,
  BackendCheck,
  Bucket,
  CacheStats,
  Cluster,
  CreatedKey,
  Encryption,
  Governor,
  Info,
  Integrity,
  IntentHistory,
  JobState,
  JobsPage,
  LifecycleReport,
  Migration,
  PermissionInput,
  PrincipalKind,
  RbacRole,
  RbacVocabulary,
  RoleBinding,
  RolesPage,
  Session,
  WhoAmI,
  MigrationAction,
  MigrationMode,
  NewBackend,
  NodeState,
  ObjectDetail,
  ObjectList,
  Quota,
  ReconcileReport,
  ReindexReport,
  ResidencyPutResult,
  ResidencyRule,
  ResolvedPolicy,
  RewrapReport,
  Role,
  SearchHit,
  SearchMode,
  SearchStatus,
  Usage,
  UsageEntry,
} from './types'

const V1 = '/admin/v1'
const seg = encodeURIComponent

export const api = {
  // ---- sign-in and identity
  /** How this node lets people sign in; needs no token. */
  authConfig: () => request<AuthConfig>(`${V1}/auth/config`, { noSignOutOn401: true }),
  /** Exchange the one-time code of an OIDC sign-in for a session token. */
  createSession: (code: string) =>
    request<Session>(`${V1}/auth/session`, {
      method: 'POST',
      json: { code },
      noSignOutOn401: true,
    }),
  /** Username and password sign-in; a 401 means wrong credentials, never "signed out". */
  login: (username: string, password: string) =>
    request<Session>(`${V1}/auth/login`, {
      method: 'POST',
      json: { username, password },
      noSignOutOn401: true,
    }),
  whoami: () => request<WhoAmI>(`${V1}/auth/whoami`),
  /** Ends an OIDC session on the server; with the admin token it changes nothing. */
  logout: () => request<void>(`${V1}/auth/logout`, { method: 'POST', noSignOutOn401: true }),

  // ---- the signed-in account
  account: () => request<Account>(`${V1}/account`),
  updateAccount: (body: { displayName: string }) =>
    request<Account>(`${V1}/account`, { method: 'PATCH', json: body }),
  changePassword: (body: { currentPassword: string; newPassword: string }) =>
    request<void>(`${V1}/account/password`, { method: 'POST', json: body }),

  // ---- admin users
  users: (params: { after?: string; limit?: number } = {}) =>
    request<UsersPage>(`${V1}/users`, { query: { ...params } }),
  createUser: (body: {
    username: string
    displayName?: string
    password: string
    roles: string[]
  }) => request<AdminUser>(`${V1}/users`, { method: 'POST', json: body }),
  updateUser: (username: string, body: { displayName?: string; disabled?: boolean }) =>
    request<AdminUser>(`${V1}/users/${seg(username)}`, { method: 'PATCH', json: body }),
  resetUserPassword: (username: string, newPassword: string) =>
    request<void>(`${V1}/users/${seg(username)}/password`, {
      method: 'POST',
      json: { newPassword },
    }),
  deleteUser: (username: string) =>
    request<void>(`${V1}/users/${seg(username)}`, { method: 'DELETE' }),

  // ---- overview
  info: (token?: string) =>
    request<Info>(`${V1}/info`, token ? { token, noSignOutOn401: true } : {}),
  usage: () => request<Usage>(`${V1}/usage`),
  governor: () => request<Governor>(`${V1}/governor`),
  integrity: (after?: string, limit?: number) =>
    request<Integrity>(`${V1}/integrity`, { query: { after, limit } }),
  reconcile: () => request<ReconcileReport>(`${V1}/reconcile`, { method: 'POST' }),

  // ---- buckets
  buckets: () => request<{ buckets: Bucket[] }>(`${V1}/buckets`),
  putBucketQuota: (bucket: string, quota: Quota) =>
    request<UsageEntry>(`${V1}/buckets/${seg(bucket)}/quota`, { method: 'PUT', json: quota }),
  deleteBucketQuota: (bucket: string) =>
    request<void>(`${V1}/buckets/${seg(bucket)}/quota`, { method: 'DELETE' }),
  putTenantQuota: (tenant: string, quota: Quota) =>
    request<UsageEntry>(`${V1}/tenants/${seg(tenant)}/quota`, { method: 'PUT', json: quota }),
  deleteTenantQuota: (tenant: string) =>
    request<void>(`${V1}/tenants/${seg(tenant)}/quota`, { method: 'DELETE' }),
  runLifecycle: (bucket: string, dryRun: boolean, maxActions?: number) =>
    request<LifecycleReport>(`${V1}/buckets/${seg(bucket)}/lifecycle/run`, {
      method: 'POST',
      query: { dryRun, maxActions },
    }),
  residency: (bucket: string) => request<ResidencyRule>(`${V1}/buckets/${seg(bucket)}/residency`),
  putResidency: (bucket: string, rule: ResidencyRule) =>
    request<ResidencyPutResult>(`${V1}/buckets/${seg(bucket)}/residency`, {
      method: 'PUT',
      json: rule,
    }),
  deleteResidency: (bucket: string) =>
    request<void>(`${V1}/buckets/${seg(bucket)}/residency`, { method: 'DELETE' }),
  objects: (bucket: string, params: { prefix: string; after?: string; limit?: number }) =>
    request<ObjectList>(`${V1}/buckets/${seg(bucket)}/objects`, {
      query: { prefix: params.prefix, delimiter: '/', after: params.after, limit: params.limit },
    }),
  object: (bucket: string, key: string, versionId?: string) =>
    request<ObjectDetail>(`${V1}/buckets/${seg(bucket)}/object`, { query: { key, versionId } }),

  // ---- access keys
  accessKeys: () => request<{ accessKeys: AccessKey[] }>(`${V1}/access-keys`),
  createAccessKey: (body: { role: Role; description?: string; bucketScope?: string[] }) =>
    request<CreatedKey>(`${V1}/access-keys`, { method: 'POST', json: body }),
  setAccessKeyStatus: (id: string, status: 'active' | 'disabled') =>
    request<void>(`${V1}/access-keys/${seg(id)}`, { method: 'PATCH', json: { status } }),
  deleteAccessKey: (id: string) =>
    request<void>(`${V1}/access-keys/${seg(id)}`, { method: 'DELETE' }),

  // ---- roles and bindings
  rbacActions: () => request<RbacVocabulary>(`${V1}/rbac/actions`),
  roles: (params: { after?: string; limit?: number } = {}) =>
    request<RolesPage>(`${V1}/roles`, { query: { ...params } }),
  role: (name: string) => request<RbacRole>(`${V1}/roles/${seg(name)}`),
  createRole: (body: { name: string; description?: string; permissions: PermissionInput[] }) =>
    request<RbacRole>(`${V1}/roles`, { method: 'POST', json: body }),
  updateRole: (name: string, body: { description?: string; permissions: PermissionInput[] }) =>
    request<RbacRole>(`${V1}/roles/${seg(name)}`, { method: 'PUT', json: body }),
  deleteRole: (name: string) => request<void>(`${V1}/roles/${seg(name)}`, { method: 'DELETE' }),
  bindings: (params: {
    role?: string
    principalKind?: PrincipalKind
    principalId?: string
    after?: number
    limit?: number
  }) => request<BindingsPage>(`${V1}/bindings`, { query: { ...params } }),
  createBinding: (body: { role: string; principalKind: PrincipalKind; principalId: string }) =>
    request<RoleBinding>(`${V1}/bindings`, { method: 'POST', json: body }),
  deleteBinding: (id: number) => request<void>(`${V1}/bindings/${id}`, { method: 'DELETE' }),

  // ---- audit
  audit: (params: {
    since?: string
    action?: string
    actorId?: string
    outcome?: AuditOutcome
    limit?: number
    before?: number
  }) => request<AuditPage>(`${V1}/audit`, { query: { ...params } }),

  // ---- intents and jobs
  intents: () => request<{ intents: ResolvedPolicy[] }>(`${V1}/intents`),
  intentHistory: (name: string) => request<IntentHistory>(`${V1}/intents/${seg(name)}`),
  putIntent: (name: string, document: string) =>
    request<ResolvedPolicy>(`${V1}/intents/${seg(name)}`, { method: 'PUT', text: document }),
  jobs: (params: { state?: JobState; after?: number; limit?: number }) =>
    request<JobsPage>(`${V1}/jobs`, { query: { ...params } }),
  retryJob: (id: number) => request<void>(`${V1}/jobs/${id}/retry`, { method: 'POST' }),

  // ---- encryption
  encryption: () => request<Encryption>(`${V1}/encryption`),
  rotateKek: () => request<RewrapReport>(`${V1}/encryption/rotate`, { method: 'POST' }),
  rewrap: (limit?: number) =>
    request<RewrapReport>(`${V1}/encryption/rewrap`, { method: 'POST', query: { limit } }),

  // ---- cluster
  cluster: () => request<Cluster>(`${V1}/cluster`),
  setNodeState: (id: string, state: NodeState) =>
    request<{ id: string; state: NodeState }>(`${V1}/cluster/nodes/${seg(id)}/state`, {
      method: 'POST',
      json: { state },
    }),

  // ---- backends
  backends: () => request<{ backends: Backend[] }>(`${V1}/backends`),
  backend: (id: string) => request<Backend>(`${V1}/backends/${seg(id)}`),
  createBackend: (body: NewBackend) =>
    request<Backend>(`${V1}/backends`, { method: 'POST', json: body }),
  setBackendEnabled: (id: string, enabled: boolean) =>
    request<{ id: string; enabled: boolean }>(`${V1}/backends/${seg(id)}`, {
      method: 'PATCH',
      json: { enabled },
    }),
  deleteBackend: (id: string) => request<void>(`${V1}/backends/${seg(id)}`, { method: 'DELETE' }),
  checkBackend: (id: string) =>
    request<BackendCheck>(`${V1}/backends/${seg(id)}/check`, { method: 'POST' }),

  // ---- migrations
  migrations: () => request<{ migrations: Migration[] }>(`${V1}/migrations`),
  startMigration: (body: {
    bucket: string
    prefix: string
    backend: string
    mode: MigrationMode
  }) => request<Migration>(`${V1}/migrations`, { method: 'POST', json: body }),
  controlMigration: (id: string, action: MigrationAction) =>
    request<Migration | undefined>(`${V1}/migrations/${seg(id)}/${action}`, { method: 'POST' }),

  // ---- cache
  cache: () => request<CacheStats>(`${V1}/cache`),
  purgeCache: () => request<{ l2Removed: number }>(`${V1}/cache/purge`, { method: 'POST' }),

  // ---- search
  searchStatus: () => request<SearchStatus>(`${V1}/search`),
  reindex: () =>
    request<{ started: boolean } | ReindexReport>(`${V1}/search/reindex`, { method: 'POST' }),
  search: (params: {
    q: string
    mode?: SearchMode
    bucket?: string
    prefix?: string
    limit?: number
  }) => request<{ results: SearchHit[] }>(`${V1}/search/query`, { query: { ...params } }),
}

/** Query keys, grouped so a mutation can invalidate a whole area. */
export const keys = {
  whoami: ['whoami'] as const,
  authConfig: ['auth-config'] as const,
  account: ['account'] as const,
  users: (params: unknown) => ['users', params] as const,
  usersAll: ['users'] as const,
  rbacActions: ['rbac-actions'] as const,
  roles: ['roles'] as const,
  bindings: (filters: unknown) => ['bindings', filters] as const,
  bindingsAll: ['bindings'] as const,
  info: ['info'] as const,
  usage: ['usage'] as const,
  governor: ['governor'] as const,
  integrity: ['integrity'] as const,
  buckets: ['buckets'] as const,
  residency: (bucket: string) => ['residency', bucket] as const,
  objects: (bucket: string, prefix: string, after: string) =>
    ['objects', bucket, prefix, after] as const,
  objectsOf: (bucket: string) => ['objects', bucket] as const,
  object: (bucket: string, key: string) => ['object', bucket, key] as const,
  accessKeys: ['access-keys'] as const,
  audit: (filters: unknown) => ['audit', filters] as const,
  intents: ['intents'] as const,
  intent: (name: string) => ['intents', name] as const,
  jobs: (filters: unknown) => ['jobs', filters] as const,
  jobsAll: ['jobs'] as const,
  encryption: ['encryption'] as const,
  cluster: ['cluster'] as const,
  backends: ['backends'] as const,
  migrations: ['migrations'] as const,
  cache: ['cache'] as const,
  searchStatus: ['search-status'] as const,
  search: (params: unknown) => ['search', params] as const,
}
