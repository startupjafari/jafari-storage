// Response shapes of /admin/v1/*, taken from crates/storage-api/src/admin.rs
// and admin_scale.rs (and the serde types they serialize).

export interface ErrorBody {
  error: { code: string; message: string }
}

// ---- info / usage / governor / integrity ------------------------------------

export interface Info {
  product: string
  version: string
  mode: string
  region: string
  startedAt: string
  uptimeSeconds: number
  backends: { metadata: string; blobs: string }
  store: {
    buckets: number
    objectVersions: number
    blobs: number
    blobBytes: number
    pendingBlobs: number
    garbageBlobs: number
    multipartUploads: number
    outboxBacklog: number
  }
  capacity: { availableBytes: number; totalBytes: number } | null
  governor: TransferSlots
}

export interface TransferSlots {
  uploadsInFlight: number
  downloadsInFlight: number
  maxConcurrentUploads: number
  maxConcurrentDownloads: number
}

export interface Quota {
  maxBytes: number | null
  maxObjects: number | null
}

export interface UsageEntry {
  scope: 'tenant' | 'bucket'
  /** Tenant id, or the bucket id for bucket scopes. */
  id: string
  /** Bucket name (bucket scopes). */
  name?: string
  /** Owning tenant (bucket scopes). */
  tenantId?: string
  objects: number
  bytes: number
  deleteMarkers: number
  quota: Quota | null
}

export interface Usage {
  tenants: UsageEntry[]
  buckets: UsageEntry[]
}

export type GovernorMode = 'performance' | 'balanced' | 'protection' | 'critical' | 'recovery'

export interface Governor {
  mode: GovernorMode
  pressure: number
  signals: {
    cpu: number | null
    memory: number | null
    disk: number | null
    latencyMs: number | null
  }
  sinceSecs: number
  transitions: number
  uploadShare: number
  background: { class: string; slots: number; running: number }[]
  transfers: TransferSlots
}

export interface BlobReference {
  type: 'version' | 'part'
  bucket: string
  key: string
  versionId?: string
  isLatest?: boolean
  uploadId?: string
  partNumber?: number
}

export interface Integrity {
  summary: {
    unverified: number
    healthy: number
    corrupted: number
    missing: number
    oldestVerification: string | null
  }
  damaged: {
    blobId: string
    health: string
    size: number
    verifiedAt: string | null
    affects: BlobReference[]
  }[]
  next: string | null
}

// ---- buckets ------------------------------------------------------------------

export interface Bucket {
  name: string
  tenantId: string
  region: string
  versioning: string
  createdAt: string
}

export interface ResidencyRule {
  allowed: string[]
}

export interface ResidencyPutResult {
  allowed: string[]
  violations: number
  hint: string
}

export type LifecycleAction =
  | { action: 'expire-current'; key: string; version_id: string; rule: string | null }
  | { action: 'delete-noncurrent'; key: string; version_id: string; rule: string | null }
  | { action: 'remove-delete-marker'; key: string; version_id: string; rule: string | null }
  | { action: 'abort-upload'; key: string; upload_id: string; rule: string | null }

export interface LifecycleReport {
  bucket: string
  dryRun: boolean
  expired: number
  noncurrentDeleted: number
  deleteMarkersRemoved: number
  uploadsAborted: number
  skipped: number
  truncated: boolean
  actions?: LifecycleAction[]
}

export interface ObjectEntry {
  key: string
  size: number
  etag: string
  lastModified: string
  storageClass: string
}

export interface ObjectList {
  objects: ObjectEntry[]
  prefixes: string[]
  truncated: boolean
  next: string | null
}

export interface BlobLocation {
  blobId: string
  /** `node:<id>` or `backend:<id>`. */
  location: string
  state: 'ok' | 'damaged'
  verifiedAt: string | null
  createdAt: string
}

export interface ObjectDetail {
  bucket: string
  key: string
  versionId: string
  isLatest: boolean
  deleteMarker: boolean
  size: number
  etag: string
  lastModified: string
  attributes: {
    content_type?: string
    content_encoding?: string
    content_disposition?: string
    content_language?: string
    cache_control?: string
    expires?: string
    user_metadata?: Record<string, string>
    storage_class?: string
    intent?: string
  } & Record<string, unknown>
  tags: { key: string; value: string }[]
  segments: {
    blobId: string
    size: number
    format: 'raw' | 'framed' | string
    encrypted: boolean
    health: 'unverified' | 'healthy' | 'corrupted' | 'missing' | string
    locations: BlobLocation[]
  }[]
  variants: {
    name: string
    contentType: string
    width: number | null
    height: number | null
    size: number
  }[]
}

// ---- access keys --------------------------------------------------------------

export type Role = 'owner' | 'read-write' | 'read-only'

export interface AccessKey {
  accessKeyId: string
  tenantId: string
  userId: string
  role: Role
  status: 'active' | 'disabled'
  bucketScope: string[] | null
  description: string | null
  createdAt: string
}

export interface CreatedKey {
  accessKeyId: string
  secretAccessKey: string
  role: Role
  note: string
}

// ---- sign-in and identity ---------------------------------------------------------

/** How this node lets people sign in (unauthenticated). */
export interface AuthConfig {
  tokenLogin: boolean
  /** Username and password accounts (admin users); older nodes do not send it. */
  passwordLogin?: boolean
  oidc: { displayName: string; loginUrl: string } | null
}

export type IdentityKind = 'admin-token' | 'oidc' | 'password'

/**
 * The signed-in identity: the node's admin token, a person signed in through OIDC, or an
 * admin user signed in with a username and password.
 */
export interface WhoAmI {
  kind: IdentityKind
  id: string | null
  name: string | null
  groups: string[]
  roles: string[]
  permissions: string[]
  expiresAt: string | null
}

export interface Session {
  token: string
  expiresAt: string
  identity: WhoAmI
}

// ---- roles and bindings (RBAC) ------------------------------------------------------

export interface RbacAction {
  name: string
  plane: 'admin' | 'data'
  /** Bucket and prefix may be set (data-plane actions). */
  scopable: boolean
}

export type PrincipalKind = 'access-key' | 'oidc-user' | 'oidc-group' | 'admin-user'

/** The signed-in account (`GET /admin/v1/account`). */
export interface Account {
  kind: IdentityKind
  username: string | null
  displayName: string | null
  createdAt: string | null
  lastLoginAt: string | null
  passwordChangedAt: string | null
  canChangePassword: boolean
  canEditProfile: boolean
}

/** A console user who signs in with a username and password. */
export interface AdminUser {
  username: string
  displayName: string | null
  disabled: boolean
  createdAt: string
  lastLoginAt: string | null
  passwordChangedAt: string | null
  roles: string[]
}

export interface UsersPage {
  users: AdminUser[]
  next: string | null
}

export interface RbacVocabulary {
  actions: RbacAction[]
  principalKinds: PrincipalKind[]
}

export interface Permission {
  action: string
  bucket: string | null
  prefix: string | null
}

export interface RbacRole {
  name: string
  description: string | null
  builtin: boolean
  permissions: Permission[]
  createdAt: string
  updatedAt: string
}

export interface RolesPage {
  roles: RbacRole[]
  next: string | null
}

export interface PermissionInput {
  action: string
  bucket?: string
  prefix?: string
}

export interface RoleBinding {
  id: number
  role: string
  principalKind: PrincipalKind
  principalId: string
  createdAt: string
  createdBy: string | null
}

export interface BindingsPage {
  bindings: RoleBinding[]
  next: number | null
}

// ---- audit --------------------------------------------------------------------

export type AuditOutcome = 'success' | 'failure' | 'denied'

export interface AuditEvent {
  id: number
  occurredAt: string
  actor: { kind: string; id: string | null; sourceIp: string | null }
  tenantId: string | null
  action: string
  resource: string | null
  outcome: AuditOutcome
  detail: unknown
  requestId: string | null
}

export interface AuditPage {
  events: AuditEvent[]
  nextBefore: number | null
}

// ---- intents and jobs ------------------------------------------------------------

export interface ResolvedPolicy {
  intent: string
  version: number
  builtin: boolean
  policy: Record<string, unknown>
  createdAt?: string
}

export interface IntentHistory {
  current: ResolvedPolicy
  versions: ResolvedPolicy[]
}

export type JobState = 'pending' | 'running' | 'done' | 'failed' | 'skipped'

export interface Job {
  id: number
  intent: string
  policyVersion: number
  action: string
  key: string
  versionId: string
  state: JobState
  attempts: number
  notBefore: string
  lastError: string | null
  updatedAt: string
}

export interface JobsPage {
  counts: Partial<Record<JobState, number>>
  jobs: Job[]
  next: number | null
}

// ---- encryption -----------------------------------------------------------------

export interface Encryption {
  enabled: boolean
  provider: string | null
  currentKeyId: string | null
  keys: { keyId: string | null; blobs: number; storedBytes: number; current: boolean }[]
  logicalBytes: number
  storedBytes: number
}

export interface RewrapReport {
  currentKeyId: string
  rewrapped: number
  failed: number
  remaining: boolean
}

export interface ReconcileReport {
  blobsScanned: number
  refcountsFixed: number
  duplicatesMerged: number
  bytesReclaimable: number
}

// ---- cluster ----------------------------------------------------------------------

export type NodeState = 'active' | 'draining' | 'removed'

export interface ClusterNode {
  id: string
  url: string
  zone: string
  jurisdiction: string
  weight: number
  state: NodeState
  capacityTotal: number | null
  capacityAvailable: number | null
  version: string
  startedAt: string
  heartbeatAt: string
  live: boolean
}

export interface LocationUsage {
  location: string
  blobs: number
  bytes: number
  damaged: number
}

export interface Cluster {
  enabled: boolean
  node: { id: string; zone: string; jurisdiction: string; url: string }
  replicas: number
  writeQuorum: number
  nodeTimeoutSecs: number
  nodes: ClusterNode[]
  locations: LocationUsage[]
}

// ---- backends ---------------------------------------------------------------------

export type BackendKind = 's3' | 'r2' | 'minio' | 'jafari'

export interface Backend {
  id: string
  name: string
  kind: BackendKind | string
  endpoint: string
  region: string
  bucket: string
  prefix: string
  pathStyle: boolean
  accessKey: string
  jurisdiction: string
  enabled: boolean
  createdAt: string
  usage?: LocationUsage | null
}

export interface NewBackend {
  name: string
  kind: BackendKind
  endpoint: string
  region: string
  bucket: string
  prefix: string
  pathStyle: boolean
  accessKey: string
  secretKey: string
  jurisdiction: string
  skipCheck: boolean
}

export interface BackendCheck {
  id: string
  reachable: boolean
  error?: string
}

// ---- migrations -------------------------------------------------------------------

export type MigrationMode = 'copy' | 'move' | 'recall'
export type MigrationState =
  'running' | 'paused' | 'completed' | 'failed' | 'rolling-back' | 'rolled-back' | 'cancelled'

export interface Migration {
  id: string
  tenantId: string
  bucketId: string
  bucket: string
  prefix: string
  backendId: string
  mode: MigrationMode
  state: MigrationState
  cursor: number
  objects: number
  blobs: number
  bytes: number
  skipped: number
  error: string | null
  createdBy: string | null
  createdAt: string
  updatedAt: string
}

export type MigrationAction = 'pause' | 'resume' | 'cancel' | 'rollback'

// ---- cache / search -----------------------------------------------------------------

export interface CacheTierStats {
  hits: number
  misses: number
  admissions: number
  evictions: number
  entries: number
  bytes: number
  capacityBytes: number
}

export interface CacheStats {
  l1: CacheTierStats
  l2: CacheTierStats
}

export interface SearchStatus {
  enabled: boolean
  embedder: string | null
  index: { documents: number; embedded: number; models: [string, number][] }
}

export type SearchMode = 'text' | 'semantic' | 'hybrid'

export interface SearchHit {
  bucket: string | null
  key: string
  versionId: string
  contentType: string | null
  intent: string | null
  size: number
  lastModified: string
  score: number
  /** Matches are marked with `[` and `]`. */
  snippet: string | null
}

export interface ReindexReport {
  buckets: number
  indexed: number
  unchanged: number
  errors: number
}
