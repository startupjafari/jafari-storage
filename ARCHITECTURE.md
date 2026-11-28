# Jafari Storage — Architecture

This document describes the architecture as **implemented in 0.1.0**
(standalone mode) and the seams prepared for what comes next. The target
architecture for later phases is in [ROADMAP.md](ROADMAP.md).

## 1. Shape of the system

Jafari Storage is a **modular monolith**: one process, several crates with
strict responsibilities and an acyclic dependency graph. The three planes from
the product specification are separated logically today and can be split into
processes later without changing the core.

```text
                  clients (AWS SDKs, boto3, Jafari SDK)
                                 │
        ┌──── data plane :9000 ──┴───────────┐     ┌── control plane :9001 ─┐
        │ storage-s3  (S3 API, SigV4)        │     │ storage-api admin      │
        │ storage-jtp (JTP resources)        │     │ /admin/v1  /metrics    │
        └─────────────────┬──────────────────┘     │ /health/*              │
                          │                        └───────────┬────────────┘
                 ┌────────▼────────────────────────────────────▼───┐
                 │ storage-core: StorageCore services, invariants, │
                 │ resource governor, events · ports (traits)      │
                 └───────┬──────────────────────────────┬──────────┘
                         │ BlobStore                    │ MetadataStore
                ┌────────▼─────────┐          ┌─────────▼──────────┐
                │ storage-engine   │          │ storage-metadata   │
                │ local FS, fsync, │          │ SQLite (WAL),      │
                │ BLAKE3 verify    │          │ transactional      │
                └──────────────────┘          └────────────────────┘
```

### Crates

| Crate | Responsibility | Depends on |
|---|---|---|
| `storage-core` | Domain model, invariants, **ports** (`MetadataStore`, `BlobStore`), services (`StorageCore`), listing algorithm, governor, events, intents, object graph, delivery selection | media (profile types) |
| `storage-checksum` | S3 checksums (CRC32/CRC32C/CRC64NVME/SHA1/SHA256), BLAKE3/MD5/SHA-256 helpers | core |
| `storage-engine` | `FsBlobStore`: streaming staged writes, atomic placement, verified reads, recovery; the framed blob format (block compression, chunked AEAD) | core, checksum |
| `storage-kms` | Key providers for envelope encryption: local keyring (KEKs sealed by the master key), HashiCorp Vault Transit, AWS KMS, Google Cloud KMS | core, telemetry |
| `storage-cache` | Smart Cache: L1 (memory, frequency admission) and L2 (disk copies of remote blobs, single-flight, pinned LRU) | core, engine |
| `storage-telemetry` | OpenTelemetry tracing: OTLP exporter (HTTP/protobuf, gRPC), parent-based sampling, W3C trace context in and out, background-job spans | — |
| `storage-backends` | S3-compatible client for external backends (AWS S3, R2, MinIO, another Jafari node) | core, telemetry |
| `storage-cluster` | Placement: rendezvous placement across zones, the signed internal API, `TieredBlobStore`, replication and erasure coding, rebalancing, self-healing, orphan sweeps, residency, migrations, storage-class tiering, restores of archived objects | core, engine, cache, backends, auth |
| `storage-metadata` | `SqliteMetadataStore` and `PgMetadataStore`: schema, paired migrations, transactional operations, full-text index | core |
| `storage-auth` | SigV4 (header, presigned, `aws-chunked`), sealed secrets, credential cache (access keys and STS sessions), policies, RBAC evaluation, OpenID Connect (JWKS, ID tokens), STS (`AssumeRoleWithWebIdentity`) | core |
| `storage-s3` | S3 routing, operation handlers, XML, error mapping | core, auth, checksum |
| `storage-media` | Media Engine: sandboxed libvips/FFmpeg processes (prlimit, network namespace, timeouts, pixel limits), bounded image/video profiles, BlurHash/ThumbHash | — |
| `storage-jtp` | JTP resources (relations, graph, deletion plans, intents, manifests, delivery, chunks/delta, resumable uploads, prefetch, search, health passports) authenticated through the S3 gateway | core, auth, s3 |
| `storage-api` | Gateway: data/admin routers, connection loop, TLS, metrics exporter, request spans | core, auth, s3, jtp, telemetry |
| `storage-server` | Config, bootstrap, recovery, maintenance loops, `jafari-storage` binary | all |

Client SDKs live in `sdks/` (Rust, JavaScript, Python, Go, Kotlin, Swift);
they are not workspace crates and only speak S3 and JTP over HTTP (§11).

**Deviation from the target tree (spec §8):** the `MetadataStore` trait lives
in `storage-core/src/ports`, not in `storage-metadata/src/traits`. The core
orchestrates writes across both stores, so it must own both interfaces;
putting the trait in the adapter crate would create a dependency cycle.
This is the ports-and-adapters pattern, and it also forbids cycles by
construction. Crates are only created once they hold real code.

### S3 request routing

The data-plane router serves the JTP prefixes (`/jtp/…`, `/jafari/…`) and
hands everything else to the S3 gateway, which addresses buckets in two
styles:

* **Path style** (`host/bucket/key`) on every host name — the default, and
  the only style when `server.virtual_host_domains` is empty.
* **Virtual-hosted style** (`bucket.<domain>/key`) when the host (the
  `Host` header, or the HTTP/2 authority) is a subdomain of a configured
  base domain. The host is compared case-insensitively, without port or
  trailing dot; the longest matching domain wins; the base domain itself
  stays path style. The label must be a valid bucket name
  (`InvalidBucketName` otherwise — never a fallback to path style), and the
  whole path is the key. Such requests reach S3 *before* the JTP routes, so
  a key named `jtp/…` stays an object of that bucket.

SigV4 needs nothing special for either style: the canonical request uses
the path and the signed `host` header exactly as sent, so header
signatures, presigned URLs and POST policies are bound to the style (and
host) they were made for. CORS, bucket policies and audit records see the
same bucket and key in both styles.

## 2. Durable write path

A successful response means the object is durable according to the
configured mode (`strict` by default). Renaming a file and committing a
database transaction can never be one atomic operation, so the write is a
**journalled two-phase protocol**:

```text
 client ──► 1. authenticate (SigV4), authorize, admit (governor)
            2. STAGE   stream body → staging/<blob>.tmp
                       hash on the fly: BLAKE3 (+ MD5, SHA-256, CRC as needed)
                       enforce size; fsync file                         [strict]
            3. VERIFY  Content-MD5, x-amz-content-sha256, x-amz-checksum-*,
                       aws-chunked chunk/trailer signatures
            4. JOURNAL INSERT blobs(id, state='pending')          ◄── tx #1
            5. PLACE   rename(staging → blobs/ab/cd/<blob>); fsync dir   [strict]
            6. COMMIT  one transaction:                           ◄── tx #2
                         · bucket versioning + preconditions (If-Match, If-None-Match)
                         · blob pending → active (ref_count = 1)
                         · replace "null" version / clear is_latest
                         · insert version + segments
                         · outbox event ObjectCreated
 client ◄── 7. 200 OK + ETag (+ x-amz-version-id, checksum)
```

**Crash recovery** runs before the node accepts traffic. Nothing can be in
flight at that moment, so:

| Crash after step | State on disk | Recovery action |
|---|---|---|
| 2–3 | file in `staging/` | delete every staging file |
| 4 | staging file + `pending` row | delete file (both locations) and row |
| 5 | placed file + `pending` row | same — pending rows are never referenced |
| 6 | committed | nothing to do |
| GC between claim and purge | `deleting` row, file maybe deleted | finish the deletion idempotently |

A `pending` blob is never referenced by a version (activation and reference
happen in the same transaction), so rolling it back can never lose committed
data. The commit transaction re-checks that the blob is still `pending`, so a
blob rolled back by a stale-pending sweep can never be committed later.

### Physical layout

```text
<data_dir>/
├── blobs/ab/cd/<32-hex blob id>   immutable blobs, 2-level sharding
├── staging/<blob id>.tmp          in-flight writes only
├── shards/ab/cd/<blob id>.<n>     shards of erasure-coded blobs (cluster)
├── quarantine/<blob id>[.<ms>]    corrupted blobs moved aside by the scrubber
├── cache/ab/<blob id>             L2: stored copies of remote blobs (disposable)
├── metadata/jafari.db             SQLite (WAL; not used with PostgreSQL)
├── keys/master.key                0600, seals access-key secrets and local KEKs
├── keys/kek/<n>.kek               local key-encryption keys (sealed), when used
└── .lock                          exclusive lock held by the serving process
```

User input never reaches a path: names derive from validated random blob ids
(`[0-9a-f]{32}`), so path traversal and name collisions are impossible by
construction.

### Blob formats: compression and encryption

A blob is stored either **raw** (the bytes as uploaded) or **framed**
(`JSB1`), recorded per blob in `blobs.format` together with the wrapped data
key. Framed blobs keep ranges cheap: content is cut into fixed plaintext
blocks (`compression.block_size_kib`, 256 KiB), each compressed and/or
sealed independently, and an index locates any block without reading the
others.

```text
header (16 B)  "JSB1" · version 1 · flags (bit0 encrypted) · block size
block i        flag u8 (bit0 zstd) · payload [· 16-byte GCM tag]
index          u32 stored length per block
footer (32 B)  plaintext size · block count · index offset · block size · "JSBF"
```

* **Compression** (zstd, `compression.level`) applies to compressible
  content types only (text, JSON, XML, CSV, logs, …; never images, video,
  archives). A block stays compressed only when it shrinks to
  `min_ratio` (0.9) or less; after an incompressible first block the writer
  stops trying. Blocks therefore mix compressed and stored payloads.
* **Encryption at rest** is envelope encryption. Every blob gets a random
  256-bit data key (DEK); each block is sealed with AES-256-GCM, nonce =
  `0⁴ ‖ block index (BE)`, AAD = `blob id ‖ block index ‖ last-block flag ‖
  block flag`, so blocks cannot be reordered, truncated, moved between blobs
  or have their compression flag flipped. The DEK is wrapped by a
  key-encryption key (KEK) from a `KeyProvider` and stored as
  `(key_id, wrapped_key)`; plaintext DEKs never touch the disk.
* **Key providers**: `local` keeps KEKs in `keys/kek/<n>.kek`, sealed by the
  master key (key id `local:<n>`); `vault` uses HashiCorp Vault Transit
  (`vault:<key>:v<N>`; the blob binding is part of the wrapped plaintext,
  since Transit has no AAD for non-derived keys); `aws` uses AWS KMS
  `Encrypt`/`Decrypt` (`aws:<key ARN>`; the blob id is the encryption
  context `{"jafari:blob": <id>}`, so it also appears in CloudTrail, and
  `Decrypt` pins the key ARN); `gcp` uses Cloud KMS `encrypt`/`decrypt`
  (`gcp:<cryptoKey name>:v<N>`; the blob id is the additional authenticated
  data, and CRC32C checksums of every request and response are verified).
  The KEK never leaves Vault or the cloud KMS.
* **Remote providers** (`vault`, `aws`, `gcp`) share one HTTP layer: a
  timeout per request, bounded retries with full-jitter exponential backoff
  on throttling, 5xx and lost connections (non-idempotent calls such as
  rotation only when the service throttled them), errors mapped to
  `Unavailable` (retryable, 503) or internal errors, response bodies held in
  zeroizing buffers, and the metrics `jafari_kms_requests_total{provider,
  operation, outcome}`, `jafari_kms_request_duration_seconds` and
  `jafari_kms_retries_total`. `/health/ready` reports the provider (a
  DescribeKey / getCryptoKey / key read with a 3-second deadline) and fails
  on it only while encryption is enabled. Unwrapped data keys are not
  cached: every read of an encrypted blob unwraps its key once.
* **Cloud credentials.** AWS: static keys from the configuration (secrets
  through the environment), `AWS_ACCESS_KEY_ID`/…, static keys of the shared
  profile, web identity (`AWS_WEB_IDENTITY_TOKEN_FILE` + `AWS_ROLE_ARN`, EKS
  IRSA) through STS, the container endpoint (ECS, EKS Pod Identity), then
  IMDSv2; temporary credentials are refreshed five minutes before expiry.
  Requests are signed with `aws-sigv4`. GCP: a service-account key (JWT
  bearer grant, RS256 by `ring`) or gcloud user credentials from the
  configuration, `GOOGLE_APPLICATION_CREDENTIALS` or the well-known file,
  else the metadata server (GCE, GKE Workload Identity); tokens are cached
  until five minutes before expiry and dropped on a 401.
* **Rotation** creates a new KEK and **re-wraps** older data keys in
  metadata only (compare-and-set per blob); data files are never rewritten.
  Cloud KMS rotation (`POST /admin/v1/encryption/rotate`, or the key's own
  rotation schedule) makes a new primary version, which changes the key id
  and triggers re-wrapping. AWS KMS rotates key material behind the same
  key ARN (`RotateKeyOnDemand` or yearly automatic rotation) and decrypts
  old data keys transparently, so its key id only changes — and data keys
  are only re-wrapped — when `key_id` or the key an alias points to changes.
  A background loop re-wraps continuously (`rewrap_interval_secs`), and
  `jafari-storage encryption rotate|rewrap|status` does it offline.
* Turning encryption off keeps old blobs readable (their key ids stay
  resolvable) and stores new blobs unencrypted; turning compression off
  likewise only affects new blobs.

Reads of a framed blob decode only the blocks a range touches, on a
blocking thread feeding a bounded channel. Verification (reads, scrubbing)
hashes the decoded plaintext, so integrity always refers to what the client
uploaded; `stored_size` tracks the bytes on disk (`jafari_stored_bytes`).

## 3. Read path

1. Resolve the version in **one read transaction** (row + ordered segments).
2. Apply delete-marker semantics, conditional headers and the range.
3. Build a lazy stream over the segments; files are opened one at a time.
4. Stream in `read_buffer_bytes` chunks. Hyper only polls when the socket can
   take more data, so memory per download stays bounded (back-pressure). A
   client disconnect drops the stream and closes the file.
5. For whole-blob reads the BLAKE3 digest and byte count are verified at the
   end of each segment. A mismatch fails the stream: the client sees an
   aborted transfer, never silently corrupted data, and the event is logged.

The governor permit travels inside the response body stream and is released
only when the last byte is sent.

## 4. Data model

```text
tenants ─┬─ users ── access_keys (sealed secret, role, bucket scope)
         └─ buckets ── objects (stable object id per key)
                         └─ object_versions (seq, version_id, is_latest,
                              │               is_delete_marker, etag, attrs…)
                              ├─ version_segments (ordinal) ──► blobs (ref_count, state, health)
                              ├─ object_variants (name) ──────► blobs   (intent renditions)
                              └─ object_media (kind, size, placeholders)
            multipart_uploads ── multipart_parts ──────────────► blobs
            object_relations (typed edges between keys)
            intent_policies (versions) · jobs (idempotent intent work)
            outbox_events (transactional outbox)
            nodes · blob_locations (copies per node/backend) · leases
            blob_erasure (K, M, cell size) · blob_shards (shard per node)
            backends · migrations · search_documents (+ full-text index)
            tier_moves (queued storage-class data moves, per version)
            object_restores (RestoreObject state, per version)
```

* **Objects reference blobs through ordered segments.** A simple PUT has one
  segment; a multipart object has one per part; an empty object has none.
  CompleteMultipartUpload is therefore metadata-only, and CopyObject is
  zero-copy: it adds references instead of bytes. UploadPartCopy of a whole
  single-blob object attaches the source blob as the part (`ref_count + 1`;
  its ETag is already the content MD5); a range, a multipart source or a
  checksum the source does not carry streams the source's plaintext through
  the normal ingest pipeline into a new part blob (compressed and encrypted
  like any upload, never buffered).
* **Reference counting** (`ref_count`) is maintained inside the same
  transactions that add or remove references. Foreign keys from
  `version_segments` and `multipart_parts` to `blobs` are a second safety net:
  a referenced blob row can never be purged.
* **Versioning** follows S3: one `null` version per key in unversioned or
  suspended buckets, generated ids (UUIDv7 hex) when enabled. A partial
  unique index enforces "at most one latest version per key".
* **Timestamps** are UTC milliseconds; **identifiers** are prefixed and
  time-ordered (`obj_…`, `bkt_…`) except blob ids, which are random so that
  shards fill evenly.

### Blob lifecycle and garbage collection

```text
stage ─► pending ──commit──► active ──ref_count=0, idle ≥ grace──► deleting ─► purged
            └──── recovery / stale sweep ─────────────────────────────┘
```

The GC **claims** candidates with a single `UPDATE … RETURNING` (active,
`ref_count = 0`, idle for at least `gc_grace_period_secs`), deletes the files,
then purges the rows. A concurrent copy can only reference `active` blobs,
so it cannot resurrect a blob being deleted. The grace period protects reads
that resolved metadata just before the last reference disappeared.

### Deduplication and the chunk registry

**Object-level.** Ingest computes BLAKE3 while staging; before journalling
it looks up an `active` blob of the same tenant with the same hash and size
(`idx_blobs_content`). On a hit the staged copy is discarded and the new
version references the existing blob (`ref_count + 1` in the commit
transaction). Dedup never crosses tenants, so it cannot reveal another
tenant's content. If GC claims the blob between lookup and commit, the
commit fails with `BlobUnavailable` and ingest falls back to placing its own
staged copy — a reference to a `deleting` blob is never made.

**Chunk-level (delta transfer).** The same tenant-scoped blob table is the
chunk registry: JTP chunks are blobs addressed by BLAKE3. An uploaded chunk
is activated with `ref_count = 0` (it survives the GC grace period, long
enough to commit), and `delta/commit` builds a version whose segments are
existing blobs, in order. Chunks shared by versions or objects are stored
once.

**Reconciliation** (hourly, and `POST /admin/v1/reconcile`) is the safety
net for both: it recomputes `ref_count` from `version_segments`,
`multipart_parts` and `object_variants` and fixes drift with
compare-and-set, then merges duplicate active blobs of a tenant (same hash
and size, e.g. from concurrent uploads) by repointing references to one
survivor; the others reach `ref_count = 0` and are collected normally.

## 5. Listing

Backends implement only ordered range scans (`scan_objects`, `scan_versions`).
Common-prefix grouping lives in the core: when a key rolls up into a prefix,
the scan jumps to the prefix's *successor* (the smallest string greater than
every string with that prefix, computed per code point, which equals UTF-8
byte order). Collapsing a "directory" of a million keys therefore costs one
extra indexed query. Continuation tokens are opaque encodings of the
next scan position. All scans use composite or partial indexes, never
`OFFSET`.

## 6. Metadata store (SQLite, standalone)

* WAL journal; `synchronous=FULL` in strict mode.
* **One writer connection** serializes all mutations. This is the "controlled
  write queue": no `SQLITE_BUSY` storms, and transactions are short.
* **Group commit** for the write journal: `pending` blob inserts (step 4 of
  the write path) go through one task that takes everything queued while the
  previous transaction was syncing, up to `metadata.journal_batch` (64), and
  commits it as one transaction — one WAL fsync acknowledges many uploads.
  There is no added latency (a lone insert commits at once), every caller is
  answered only after its row is durable, and if a batch fails its rows are
  retried one by one so that a bad row fails alone.
* A separate reader pool serves concurrent reads.
* Every domain mutation is one transaction behind a domain-level trait
  method (`commit_version`, `attach_part`, `delete_object`, …), so a
  PostgreSQL implementation can enforce the same invariants.
* Online backup: `jafari-storage backup <file>` (`VACUUM INTO`).

### Usage counters and quotas

`bucket_usage`, `tenant_usage` (objects, bytes, delete markers; every
version counts) and `store_counters` (blobs, blob bytes) are maintained by
**triggers** on `object_versions`, `buckets` and `blobs`, so they change in
the same transaction as the rows they count and cannot drift; migration
`0005` backfills them. Reading usage is O(1), and the metrics gauges no
longer scan whole tables.

`quotas` holds optional `max_bytes` / `max_objects` per tenant or bucket
(by id, so a re-created bucket starts without one). `commit_version` reads
the applicable quotas at the start of its transaction and again after its
changes; a dimension that ends above its limit **and grew** rolls the
transaction back with `QuotaExceeded`. So a smaller overwrite still works
when a lowered quota is already exceeded, and deletes always work. Before
streaming, the core refuses writes that certainly cannot fit (known
`Content-Length`; for unversioned buckets only if the object alone is too
large, since the size of a replaced version is unknown there).

## 7. Security model

* **Authentication:** AWS SigV4 only (header, presigned, and all three
  `aws-chunked` streaming variants). Signatures are compared in constant time;
  the clock-skew window and presign expiry are enforced; SigV2 is refused.
  Credentials are long-term access keys or temporary credentials from the
  STS endpoint (below), which also need their session token.
* **Secrets at rest:** SigV4 needs the plaintext secret, so secrets are
  sealed with AES-256-GCM under a 256-bit master key, with the access key id as
  associated data. The master key comes from the environment or a 0600 file.
* **Authorization:** role (`owner`, `read-write`, `read-only`) plus an
  optional bucket scope per key, plus the roles bound to the key (RBAC,
  below), combined with the bucket policy at the gateway: scope is a hard
  boundary, an explicit policy `Deny` refuses, a policy `Allow`, the role or
  a bound role permits. Anonymous requests have no role and
  pass only where a policy allows `Principal: "*"`; they then act inside the
  bucket owner's tenant. Policy management follows the roles alone, so a
  policy cannot lock owners out. Parsed policies are cached for 5 s and
  invalidated on local changes. Tenant ownership is re-checked by the core
  on every bucket resolution (defence in depth).
* **Input hardening:** XML bodies are size-capped, and DTD/entity
  declarations are rejected (no XXE). Header and metadata limits apply, and
  header-read timeouts plus connection limits protect against slow-loris.
  Headers the server cannot honour (SSE, object lock) are rejected instead of
  ignored.
* **Logging:** access logs record the path only. Query strings, which can carry
  presigned signatures, are never logged, and neither are secrets.
* **Separation:** admin and metrics listen on a separate, loopback-by-default
  port. `/admin/v1` needs a bearer token: the static admin token
  (break-glass, every permission), or an OpenID Connect or admin account
  session whose roles grant the route's permission.
* **Browser access:** CORS rules per bucket answer preflight requests before
  authentication and decorate responses; they never grant access. Form
  uploads authenticate with a SigV4-signed POST policy whose conditions are
  checked before the file streams in.
* **Transport:** native TLS 1.2/1.3 via rustls with the `ring` provider
  (ECDHE + AEAD suites only), ALPN `h2`/`http/1.1`, optional TLS 1.3 floor.
  The handshake runs in the connection task under the header-read
  deadline. A resolver serves the current certificate; files are checked for
  changes every `reload_interval_secs` and swapped atomically, and a failed
  reload keeps the old certificate. Requests on a TLS listener carry a
  `SecureTransport` marker, which feeds `aws:SecureTransport`.
* **Client address:** the TCP peer, or the last `X-Forwarded-For` entry when
  `server.trust_forwarded_for` says a reverse proxy sets it.
* **Rate limits:** a token bucket per access key (after authentication, so
  anonymous traffic cannot drain a key) and a per-address block after
  repeated credential failures (`InvalidAccessKeyId`,
  `SignatureDoesNotMatch`, bad admin tokens). Loopback is never blocked.
  Both answer `503 SlowDown` with `Retry-After` (the admin API answers 429).

### RBAC and OpenID Connect

Migration 0013 adds `rbac_roles`, `rbac_permissions` (ordered per role:
action pattern, optional bucket pattern and key prefix) and
`rbac_bindings` (role → `access-key` / `oidc-user` / `oidc-group`
principal; migration 0018 adds `admin-user`). The `RbacStore` port (a supertrait of `MetadataStore`) lists
roles and bindings with cursors and resolves the permissions of a set of
principals in one indexed query; a bound role cannot be deleted, and
deleting an access key removes its bindings in the same transaction.
Built-in roles are seeded by the migration and immutable; the data-plane
ones (`owner`, `read-write`, `read-only`) are the roles access keys carry in
`access_keys.role`, which stays the key's primary role (no data
migration). A unit test checks that their seeded permissions grant exactly
what the access-key roles grant.

### STS (temporary credentials)

`[sts]` turns on `AssumeRoleWithWebIdentity` on the data-plane listener.
The data router sends `POST /` (and `GET /?Action=…`) to
`storage-api/src/sts.rs` instead of S3 (path-style S3 has no operation
there; `GET /` without `Action` stays `ListBuckets`). The handler applies
the per-address block and an STS rate limit, reads at most
`sts.max_request_bytes`, and calls `storage-auth::sts`:

```text
form ── parse_request (Action, Version, RoleArn, RoleSessionName,
        WebIdentityToken, DurationSeconds; Policy/PolicyArns/ProviderId refused)
     ── parse_role_arn → RBAC role name
     ── OidcProvider::validate_web_identity (same JWKS/discovery code as
        the admin sign-in, built with `OidcProvider::validator`)
     ── assumable roles: sts.subject_roles[user] ∪ sts.group_roles[groups]
        (∪ roles bound to oidc-user/oidc-group with sts.use_bindings)
     ── CredentialStore::issue_session → StsStore::insert_sts_session
        (per-subject active limit checked in the same transaction)
     ── AssumeRoleWithWebIdentityResponse XML
```

Migration 0016 adds `sts_sessions` (the `StsStore` port, a supertrait of
`MetadataStore`): access key id (`JT` + 18 characters; long-term keys are
`JS…`), the sealed secret, the SHA-256 of the session token, tenant, user,
role, issuer, subject, user claim, a JSON snapshot of the groups, session
name, created/expiry/revocation times; listed by id with cursors, indexed
by subject + expiry, by expiry (maintenance deletes expired rows in batches
of 1000 every 5 minutes) and by role. Revocation sets `revoked_at`.

The credential cache resolves `JT…` ids from `sts_sessions` (falling back
to access keys, so a bootstrap key with that shape keeps working). Their
`Principal` has no access-key role and no bucket scope; its grants are the
current permissions of the assumed role, and `Principal::session` carries
the role ARN and the assumed-role ARN that bucket policies can name.
`Credentials::check_session` verifies the token (constant time) and the
expiry for every SigV4 path — header, presigned, POST policy — and so for
JTP. Admin routes: `GET /admin/v1/sts/sessions` (`admin:Read`), `DELETE
/admin/v1/sts/sessions/{id}` and `POST /admin/v1/sts/sessions/revoke`
(`admin:ManageStsSessions`).

`storage-auth::rbac` owns the vocabulary (every `S3Action` and the
`AdminAction` groups) and evaluation. On the data plane the credential
cache resolves a key's bindings together with its secret, and
`Principal::allows` combines role and bindings; prefix scopes match object
keys and the `prefix` of listings. On the admin plane a middleware maps the
matched route to an `AdminAction` (GET → `admin:Read`, the audit log →
`admin:ReadAudit`, mutations by area; unmapped mutations need `admin:*`)
and checks the caller: the static token passes, an OIDC session is
evaluated against the bindings of its user and groups plus the configured
`group_roles`, an admin account session against the bindings of
`admin-user:<username>`, resolved per request so changes apply
immediately.

OIDC sign-in (`storage-auth::oidc`, `storage-api/src/admin_auth.rs`): the
admin listener runs the authorization code flow with PKCE as the client,
validates the ID token against the provider's JWKS (discovery, cache,
refetch on unknown `kid`), and hands the console a single-use code that it
exchanges for an in-memory session token (SHA-256 hashed, bounded maps,
`session_ttl_secs`). The whole flow and its checks are described in
[SECURITY.md](SECURITY.md).

### Admin accounts

Migration 0018 adds `admin_users`: username (lowercase
`[a-z0-9._-]{3,64}`, unique, so case-insensitive), display name, the
argon2id PHC string of the password, created/updated/password-changed/
last-sign-in times and a disabled flag. The `AdminUserStore` port (a
supertrait of `MetadataStore`) creates an account together with its
initial bindings, lists accounts with their roles by username cursor, and
deletes an account with its bindings unless it is the last enabled one
bound to `admin` (checked in the same transaction, SERIALIZABLE on
PostgreSQL).

```text
POST /admin/v1/auth/login {"username","password"}
  ── per-address block, per-username lockout (storage-auth::passwords)
  ── get_admin_user → passwords::verify on the blocking pool
     (unknown user: a dummy hash, same cost)
  ── session jas_… in admin_auth::Sessions (Password variant:
     username, expiry, password_changed_at)
every request: Sessions → get_admin_user (exists, enabled, same
  password_changed_at, else the session ends) → permissions_for(admin-user)
```

`storage-api/src/admin_users.rs` holds sign-in, `/admin/v1/account` (the
signed-in identity's profile and password) and `/admin/v1/users`
(`admin:ManageUsers`); `storage-server/src/accounts.rs` holds the bootstrap
account and the `admin-user` CLI commands.

### Audit log

`audit_events` records who did what, from where, with which outcome:

| Kind | Examples | Written |
|---|---|---|
| Administrative actions | `access-key.create/enable/disable/delete`, `bucket.create/delete`, `bucket.versioning.put`, `bucket.cors.put/delete`, `rbac.role.create/update/delete`, `rbac.binding.create/delete`, `admin.session.create` (OIDC or password sign-in), `admin.user.create/update/delete/password`, `account.update`, `account.password`, `sts.session.create` (temporary credentials issued), `sts.session.revoke` | synchronously, before the response |
| Failures and denials | `s3.auth` (bad key, bad signature, bad or expired session token, …), `s3.access` (authenticated but not allowed), `admin.auth` (bad token, failed OIDC callback, wrong password), `admin.access` (OIDC or account session without the permission), `sts.auth` (refused web identity token), `sts.access` (role not assumable) | counted in memory per (action, address, actor, reason) and written every 10 s as one entry with `detail.count` |

Aggregating failures keeps the table small under credential-guessing
traffic; the number of groups per interval is bounded (overflow lands in one
group). Pending counts are flushed on shutdown and before every audit read.
Actors are access keys, the admin token, people signed in through OIDC
(`oidc-user`, by user claim) or with an admin account (`admin-user`, by
username), the local CLI (`$SUDO_USER` / `$USER`) or the
server itself (bootstrap key). Entries never contain secrets.
Read them with `GET /admin/v1/audit` or `jafari-storage audit`; entries older
than `maintenance.audit_retention_days` (90) are pruned hourly.

## 8. Resource governor

**Transfer admission.** Separate semaphores bound concurrent uploads and
downloads. Admission waits at most `admission_timeout_ms`, then the request
is shed with `503 SlowDown` instead of queueing without limit. Connection
counts are capped per listener.

**Adaptive modes (v2).** A sampler reads CPU and memory every
`sample_interval_ms` — against cgroup v2 limits (`cpu.max`, `cpu.stat`,
`memory.max`) when the node runs in a container, otherwise against the
machine — plus disk usage and the mean request latency (time to response
head). Each signal is smoothed with an EMA; *pressure* is the worst of them
(CPU and memory as utilisation, disk from 85 % to 98 % used, latency
against `latency_target_ms`). Modes change with hysteresis and a minimum
dwell time, so noise cannot make them flap:

| Mode | Enter | Leave | Derived slots | Maintenance slots | Uploads |
|---|---|---|---|---|---|
| performance | pressure < 0.30 | ≥ 0.40 | `derived_slots` | `maintenance_slots` | 100 % |
| balanced | default | | `derived_slots` | half | 100 % |
| protection | ≥ 0.75 | < 0.65 | 1 | 0 (paused) | 75 % |
| critical | ≥ 0.90 (immediately) | < 0.80 → recovery | 0 | 0 | 25 % |
| recovery | after critical | held `recovery_hold_secs`, then < 0.65 | 0 | 0 | 75 % |

**Priority classes.** 0 system (health, admin), 1 interactive reads,
2 writes, 3 derived work (intent jobs, media variants), 4 maintenance
(scrubbing, lifecycle). Classes 0–2 are never paused by mode; uploads only
lose capacity share in the heavier modes. Background work takes a slot from
its class before each unit of work and waits (woken on every mode change)
when none is free. `GET /admin/v1/governor` shows the mode, pressure,
smoothed signals and slots; metrics `jafari_governor_mode`,
`jafari_governor_pressure`, `jafari_governor_transitions_total{from,to}`,
`jafari_governor_shed_total`.

### Lifecycle

A maintenance loop applies each bucket's lifecycle rules. A pass scans the
bucket's versions key by key (`scan_versions`, pages of 1000), plans the
actions for one key with a pure function, and executes them with atomic
preconditions in the metadata transaction (`LatestSeq` for current
versions and delete markers, `NotLatest` for noncurrent versions). Changes
that raced with a client write are skipped and re-evaluated next pass. The
same planner backs dry runs (CLI and admin API), optionally at a future
`at` time. The scan is O(versions) per pass, which is fine for standalone
deployments; an index of due dates is planned with the PostgreSQL store.

**Transitions** change a version's storage class with a compare-and-set
(`transition_version`: the version must still be in the class the plan saw)
and never move data themselves. Storage classes are configured
(`[storage_classes]`, `storage_core::storage_class`): `STANDARD` is local,
other classes are local labels, refused, or mapped to an external backend.
For a backend class the same transaction queues a **tier move**
(`tier_moves`, one row per version, cascading with it); writes and copies
straight into such a class queue one in their commit. The tiering worker
(`storage-cluster::tiering`, under a lease and a governor maintenance slot,
bounded per pass) copies the version's blobs to the backend, drops node
copies of blobs used only by versions of classes on that backend
(`blob_tier_refs`; shared blobs, renditions and parts keep them), respects
residency rules per blob, and deletes the row; failures retry with
exponential back-off. Reads of tiered blobs go through the
`TieredBlobStore` like migrated data.

**Restores** (`storage_core::restore`, S3 `RestoreObject`) apply to the
archive classes `GLACIER` and `DEEP_ARCHIVE`. By default they read
instantly like every class, and a restore request is recorded as completed
at once (so `x-amz-restore` and `RestoreStatus` look as in S3). Classes
listed in `[restore] required_classes` behave like S3's archive tiers: the
data of a version (GET, CopyObject/UploadPartCopy source, JTP chunk and
original delivery) is refused with `InvalidObjectState` unless a restore is
valid; HEAD and listings keep working. State lives in `object_restores`
(one row per version, cascading with it): a request atomically starts a
restore (`ongoing`), extends a completed one, or finds one running (409).
The restore worker (`storage-cluster::restore`, under a lease, bounded per
pass, not throttled by the maintenance slot because a client waits) takes
running restores in tier order (Expedited, Standard, Bulk — the tier only
orders the queue), recalls every blob without a node copy from the class's
backend with the Portable Objects recall path (`heal_local`: fetched
through L2, verified, imported, recorded), and marks the restore done with
an expiry of `Days` after completion rounded up to midnight UTC; failures
retry with back-off. Locally kept data only flips state. Expiry is checked
on every read, so a version is unreadable from its expiry on; the next
pass deletes the row (compare-and-delete, so a concurrent extension wins)
and drops the temporary node copies with the tiering rule. While a row
exists, `blob_tier_refs` reports the blob as `restored`, so tier moves keep
its node copies; GC never sees it (the blob is referenced).

### Integrity scrubbing

Every blob carries a **health passport**: `health` (`unverified`,
`healthy`, `corrupted`, `missing`) and `verified_at`, kept apart from the GC
state and clock. New blobs start `healthy` (they are hashed on the way in);
`unverified` marks blobs from before health tracking.

A maintenance loop wakes every 5 minutes and verifies the active blobs whose
last verification is older than `scrub_interval_hours`, never-verified first
(index `idx_blobs_scrub`). It is background work: reads are paced to
`scrub_bytes_per_sec`, and before each blob the scrubber waits while the
transfer governor's load (busier of uploads and downloads) is at or above
`scrub_yield_load`, so it never competes with clients for the disk. It stops
between blobs on shutdown.

| Found | Verdict | Action |
|---|---|---|
| size and BLAKE3 match | `healthy` | a previously damaged blob recovers |
| wrong size or digest | `corrupted` | file moved to `quarantine/` (never overwritten) |
| no file | `missing` (stays `corrupted` if quarantined) | — |

Damaged segments are refused before a response starts (GET answers 500
instead of streaming bad bytes; ranges that avoid the damaged part of a
multipart object still work), and CopyObject refuses damaged sources so that
damage cannot spread by reference. Each transition to a damaged state is
audited once (`integrity.damage`, with the affected versions and parts).
Operators repair by restoring the file (the next pass marks it healthy) or
by deleting or overwriting the affected objects; GC then removes the blob.

Clients read the result per object through JTP `/health/{bucket}/{key}`
(JTP §13, authorized like `GetObject`): `HealthPassport::build` combines
the version's segment verdicts with `version_health`, which aggregates in
the metadata store (three indexed queries in one read snapshot, whatever
the number of segments) the oldest verification, the fewest good copies of
any segment and the copies per location. Locations are reported by kind,
zone and jurisdiction only, never by node id, URL, backend or path.

### Object graph

`object_relations` stores directed, typed edges between keys of one tenant
(owned by the source; unique per source, type and target). Dependency
relations (`derived_from`, `thumbnail_of`, `variant_of`, `part_of`,
`attachment_of`) must stay acyclic: before inserting `A → B` the core walks
dependency edges from `B` (bounded at 10 000 nodes; an unverifiable graph
is treated as cyclic) and refuses if it reaches `A`. Traversals are
breadth-first with depth and node bounds and report truncation. A deletion
plan collects the root's dependents transitively over incoming dependency
edges and orders them leaves first; incoming `references` from objects
outside the plan block it. Executing re-plans, requires `s3:DeleteObject`
on every member, deletes the latest versions (delete markers in versioned
buckets) and drops the members' edges. Plain S3 deletes never cascade.

### Intents, jobs and the Media Engine

```text
 PUT (x-jafari-intent) ─► accept rules (type, size) ─► commit ─► ObjectCreated (outbox)
                                                                     │
                     IntentScheduler (outbox subscriber, idempotent) ▼
     jobs: media ──► probe + placeholders ──► schedules image:<n>, poster, video:<n>
           expire (not_before = write + expireAfterDays)
                                                                     │
     JobRunner (derived priority class) ── lease ── MediaEngine (sandboxed process)
                                                                     │
                      rendition file ─► ingest (journal, fsync) ─► commit_variant
```

* **Policies** are versioned per tenant (`intent_policies`); the built-in
  defaults of the reserved intents are version 0 in code. Jobs record the
  policy version they were compiled from, so changing a policy affects new
  writes only.
* **Jobs** are unique per (version, action, policy version): at-least-once
  outbox delivery cannot schedule work twice. Workers lease jobs
  (`lease_until`); an expired lease makes a job claimable again after a
  crash. Transient failures retry with exponential back-off (30 s × 2ⁿ,
  ≤ 1 h) up to `jobs.max_attempts`; rejected inputs fail at once. The worker
  takes a *derived* slot of the adaptive governor for every job, so media
  work slows down and stops under pressure.
* **Sandbox.** Each tool invocation is its own process:
  `prlimit --as --cpu --fsize --nofile --core=0 -- unshare -rn -- vips …`,
  an empty environment, a private working directory under
  `<data_dir>/work/`, no stdin, a wall-clock timeout (`kill_on_drop`),
  libvips untrusted loaders blocked, FFmpeg limited to the `file`
  protocol. Inputs are probed before decoding and refused above
  `media.max_pixels` / `max_video_secs`. Without `prlimit` the engine does
  not run (unless `allow_unsandboxed` for development).
* **Renditions** are ordinary blobs referenced by `object_variants`
  (ref-counted, scrubbed, verified on read). Removing a version releases
  its renditions and media facts in the same transaction, so GC reclaims
  them like any blob. A rendition replaced by a re-run releases the old
  blob. Renditions do not count towards usage or quotas.

### Delivery

Manifests combine the version, `object_media`, `object_variants` and the
jobs of the version (status, and renditions still owed with estimated
dimensions). Selection is a pure function (`delivery::select`) scoring the
original and each rendition — fit to the target pixels (upscaling costs
more than oversizing), accepted formats (AVIF > WebP > baseline), byte
budget from `maxBytes`, `Save-Data` or downlink × latency — so it is unit
tested without I/O. If the winner is owed but not rendered, delivery claims
that exact job (`claim_job`) and runs it inline through the server's
`Renderer` (held weakly by the core), bounded by
`jobs.instant_timeout_ms`; otherwise it serves the best existing rendition.
Delivered bytes hold a download permit of the transfer governor for the
whole stream.

### Delta transfer, resumable uploads and prefetch

Delta transfer (JTP §9) is a thin layer over the chunk registry above:
`chunks/query` looks blobs up by (tenant, hash, size); `PUT chunks/{hash}`
runs the normal ingest path (staging, fsync, journal) with dedup on and
refuses content whose BLAKE3 differs from the name; `delta/commit` commits a
version of `Existing` segments in one transaction, so an object made of
chunks is indistinguishable from a multipart object for S3 reads, copies,
scrubbing and GC. Downloads read the version's segments as a chunk manifest
and serve single chunks only through a version the caller can read.

Resumable uploads (JTP §10) are multipart uploads addressed by id with the
5 MiB part minimum lifted (`allow_small_parts`); the session's status is the
list of received parts, so any client can resume.

Prefetch budgets (JTP §11) are a pure function of the adaptive governor's
mode, returned by `GET /jtp/v1/prefetch` and attached as
`x-jafari-prefetch` to delivery and manifest responses; clients back off as
the node approaches protection.

## 9. Events

Mutations append to `outbox_events` **in the same transaction**, so an event
cannot be lost between "metadata committed" and "work scheduled". A dispatcher
delivers events at least once to subscribers. Failures are retried, and after
10 attempts an event stays as a dead letter for operators. This is the
integration point for the Intent engine, the media workers and indexing.

## 10. Observability

* `tracing` structured logs, pretty or JSON.
* Optional OpenTelemetry tracing (`[telemetry]`, off by default; see below).
* Prometheus metrics on the admin port: request counts and latency per S3
  operation and status, bytes in and out, GC, integrity failures, store and
  capacity gauges, and rejected connections.
* `/health/live`, and `/health/ready` (metadata ping, storage capacity and,
  with a key provider, its health — gating readiness while encryption is on).
* Security counters: `jafari_auth_failures_total`, `jafari_rate_limited_total`
  (`reason` = `key` / `auth-failures`), `jafari_audit_events_total`,
  `jafari_audit_write_failures_total`.
* Data at rest and transfer: `jafari_stored_bytes` (on disk, after
  compression), `jafari_keys_rewrapped_total`, `jafari_kms_requests_total`
  (`provider` = vault/aws/gcp, `operation`, `outcome`),
  `jafari_kms_request_duration_seconds`, `jafari_kms_retries_total`, `jafari_delta_chunks_total` (`outcome` = stored/existing).
* Delta-transfer reuse, per commit, for re-tuning the CDC profile
  (`family` = text/document/image/video/audio/archive/database/other,
  derived from the Content-Type; see `docs/benchmarks.md`):
  `jafari_delta_commits_total` (`family`, `update` = true when the key had
  a current version), `jafari_delta_bytes_total` and
  `jafari_delta_commit_chunks_total` (`kind` = reused/uploaded, `family`,
  `update`),
  the histograms `jafari_delta_reuse_ratio` (`family`, `update`; reused
  share of the object's bytes) and `jafari_delta_object_bytes` (`family`).
* Stage 5: `jafari_cache_requests_total` (`tier` = l1/l2, `outcome`),
  `jafari_remote_reads_total` / `jafari_remote_fetches_total` (`source` =
  node/backend), `jafari_replication_copies_total`,
  `jafari_replication_trims_total`, `jafari_replication_bytes_total`,
  `jafari_under_replicated_blobs`, `jafari_heals_total`,
  `jafari_cluster_nodes` (`state` = live/registered),
  `jafari_cluster_verified_total`, `jafari_cluster_auth_failures_total`,
  `jafari_migration_bytes_total`, `jafari_search_indexed_total`,
  `jafari_search_queries_total` (`mode`),
  `jafari_search_vector_queries_total` (`path` = ann/exact), `jafari_search_ann_bytes`.
* Storage-class tiers: `jafari_lifecycle_transitions_total`,
  `jafari_tier_moves_total` (`outcome` = moved/retried),
  `jafari_tier_bytes_total`, `jafari_tier_residency_skips_total`,
  `jafari_tier_backlog`; restores `jafari_restores_requested_total`
  (`tier`), `jafari_restores_total` (`outcome` = restored/retried/expired),
  `jafari_restore_bytes_total`, `jafari_restore_backlog`.
* Transcoding (durability policy changes):
  `jafari_transcode_blobs_total` (`from`, `to` of the step),
  `jafari_transcode_bytes_total`, `jafari_transcode_errors_total`,
  `jafari_transcode_pending_blobs` / `jafari_transcode_pending_bytes`
  (`from`, `to`; set after every complete sweep),
  `jafari_transcode_blocked_blobs`.

### Tracing (OpenTelemetry)

With `telemetry.enabled`, `storage-telemetry` exports spans over OTLP
(HTTP/protobuf or gRPC, rustls) through a bounded batch processor: spans
beyond `max_queue_size` are dropped, never queued without limit, and an
unreachable collector delays neither start-up nor requests. Unset keys fall
back to the standard `OTEL_*` variables (`OTEL_EXPORTER_OTLP_ENDPOINT`,
`…_PROTOCOL`, `…_HEADERS`, `…_TIMEOUT`, `OTEL_SERVICE_NAME`,
`OTEL_RESOURCE_ATTRIBUTES`, `OTEL_TRACES_SAMPLER[_ARG]`, `OTEL_BSP_*`);
`OTEL_SDK_DISABLED=true` turns export off. Buffered spans are flushed on
shutdown.

* **Requests.** Every listener (data, admin, cluster) opens one `server`
  span per request, named `METHOD /route/{template}`; S3 requests are named
  after their operation (`S3 PutObject`). Attributes are a fixed set:
  `http.request.method`, `http.route`, `http.response.status_code`,
  `jafari.listener`, `jafari.request_id`, `s3.operation`, `aws.s3.bucket`.
  Object keys are never recorded (they can hold personal data), nor raw
  paths, query strings (presigned signatures), headers or credentials.
  Health checks and `/metrics` are not traced. A span ends with the
  response head; streamed bodies continue after it.
* **Propagation.** An incoming W3C `traceparent` continues the caller's
  trace (admin and cluster listeners always; S3/JTP clients unless
  `trust_client_context = false`, which also stops clients from forcing
  sampling). Calls to other nodes (internal API), external backends, Vault
  and the embedding server carry `traceparent`; cluster and Vault calls
  have `client` spans of their own, so a replicated write or remote read
  shows up as one trace across nodes.
* **Sampling.** Parent-based: a request follows its caller's decision,
  new traces are sampled with `sample_ratio`.
* **Background jobs.** Every run of a maintenance loop (GC, lifecycle,
  scrubbing, replication, verification, sweeps, migrations, re-wrapping)
  and every intent job is a span with `jafari.job` and its outcome;
  frequent polling loops (jobs, outbox, audit flush, governor, heartbeat,
  gauges) are not, the work they find is.
* **Only spans.** Log events are not exported (they may name keys);
  instead request and job spans carry a `trace_id` field, which JSON logs
  include under `span`, so log lines and traces can be joined. Only spans
  of Jafari's own crates are exported, so the exporter's own HTTP/gRPC
  client can never trace itself. The log filter (`logging.level`) does not
  affect export.

## 11. Scale-out (Stage 5)

### Metadata: SQLite or PostgreSQL

Both implement the same `MetadataStore` contract (including the placement
registry and the search index) and run the same invariant tests and the
whole S3 suite. Migrations are paired (`migrations/sqlite/NNNN_*.sql`,
`migrations/postgres/NNNN_*.sql`). SQLite serialises writers through one
connection; PostgreSQL runs every write in a `SERIALIZABLE` transaction
retried on serialization failures and deadlocks, so invariants hold with
many nodes writing at once. Hot counters (usage, store statistics) are
sharded rows summed on read, so concurrent writers rarely conflict.
Multi-statement reads that need one snapshot use `REPEATABLE READ READ
ONLY`. Leases are decided with the database clock, so clock skew between
nodes can never give one lease to two holders. Object keys use byte order
(`COLLATE "C"`) like S3 listings; listing parameters containing NUL are
refused on both backends. Full-text search folds Latin diacritics with
`unaccent` when the extension is available. A cluster needs PostgreSQL and
the same master key on every node; a single node can use either backend
(`jafari-storage backup` covers SQLite; use `pg_dump` for PostgreSQL).

### Placement registry and the tiered blob store

Every copy of a blob is a row in `blob_locations` (`node:<id>` or
`backend:<id>`, state `ok`/`damaged`, last verification). Blobs written
before Stage 5 are adopted by the node that holds them at start-up.
Every node serves blobs through `TieredBlobStore`:

```text
open(blob) ─► L1 (memory) ─► local disk ─► other nodes ─► backends
                 hit             │            │ small: stored copy → L2 → decode here
                                 │            │ large: plaintext range streamed by the holder
                                 │            backends: stored copy → L2 (verified) → decode
                                 └─ place(): local + location row (+ synchronous copies
                                    on other nodes until cluster.write_quorum)
```

* **Smart Cache.** L1 keeps small whole blobs (≤ `cache.l1_max_item_bytes`)
  in memory, admitted on the second request within a window (a doorkeeper
  keeps one-hit wonders out), LRU within `cache.l1_bytes`. L2 keeps stored
  copies of remote blobs on local disk within `cache.l2_bytes`; concurrent
  misses share one fetch, entries being read are pinned, and a freshly
  fetched copy is verified end to end before its first use. Blobs are
  immutable, so neither tier ever needs invalidation.
* Remote copies travel in **stored form** (still compressed and
  encrypted), so neither another node's disk nor a third-party backend
  sees plaintext of encrypted blobs, and every copy is verified against the
  blob's BLAKE3 when it arrives.

### Cluster

Nodes share the PostgreSQL metadata store and keep blobs on their own
disks. Each node registers itself (`nodes`: url, zone, jurisdiction,
weight, capacity) and heartbeats every `cluster.heartbeat_secs`; a node
silent for `cluster.node_timeout_secs` is down. Nodes talk through an
internal API on a separate listener (`cluster.listen`), every request
signed with HMAC-SHA256 of method, path, time and node id under the
cluster secret (5-minute window):

| Internal endpoint | Purpose |
|---|---|
| `GET /internal/v1/blobs/{id}/stored` | stored bytes of the local copy (replication, L2) |
| `GET /internal/v1/blobs/{id}?offset&length&verify` | plaintext of the local copy |
| `PUT /internal/v1/blobs/{id}` | receive a copy: staged, verified, placed, recorded |
| `DELETE /internal/v1/blobs/{id}` | drop the local copy (record first, then file) |
| `GET /internal/v1/shards/{id}/{n}?from&count` | records (cell + tag) of a local shard, checked first; whole shard without a range |
| `PUT /internal/v1/shards/{id}/{n}` | receive a shard: staged, every cell verified, placed, recorded |
| `DELETE /internal/v1/shards/{id}/{n}` | drop a local shard (record first, then file) |

* **Placement.** The nodes that should hold a blob are the top
  `cluster.replicas` of a weighted rendezvous hash over the eligible nodes
  (live, `active`, allowed by residency), taking the best node of each
  zone first. Every node computes the same answer; adding or removing a
  node only moves the copies it gains or loses.
* **Replication and rebalancing.** For each blob, the live healthy holder
  ranked first coordinates: it copies the blob to desired nodes that lack
  it and, once all desired nodes hold it, drops copies on nodes that are
  not desired (draining, over-replicated, not allowed). Passes are paged
  and byte-bounded and take a maintenance slot of the governor.
* **Self-healing.** In a cluster each node verifies its own copies (least
  recently verified first). A damaged or missing copy is quarantined,
  marked `damaged`, and replaced from another healthy copy; only when no
  healthy copy exists anywhere does the blob itself become damaged. A
  local read that finds its copy damaged heals it the same way. A node
  that dies loses nothing: its copies stop counting, and the coordinators
  of the affected blobs copy them to other nodes.
* **Draining** a node (admin API) removes it from placement; its data
  moves away with the next passes, then it can be removed.
* **Orphans.** Files no record accounts for (failed deletes, a node that
  was down while its copies were trimmed) are removed by each node's sweep
  after a grace period; copies of live blobs that need them are adopted
  instead. Backend objects without a record are removed after they were
  seen in two consecutive sweeps.
* **Singletons.** Work only one node may do (migrations, tier moves, restores, backend sweeps)
  takes a lease (`leases`). GC, jobs and outbox delivery were already
  safe with several workers (atomic claims, idempotent handlers); GC
  deletes every copy of a collected blob. Start-up recovery only rolls
  back pending blobs this node placed.
* `cluster.write_quorum` > 1 makes `place()` hand copies to other nodes
  (same jurisdiction first) before the write is acknowledged; with 1 the
  local copy is durable on acknowledgement and replicas follow within a
  pass.

### Erasure coding

Full replicas are the default. A storage class can instead be
**erasure-coded** with Reed–Solomon (`ec:K+M`, codec `reed-solomon-simd`):

```toml
[cluster]
durability = "replicas"          # classes not listed below
erasure_min_bytes = 1048576      # smaller blobs stay replicated
erasure_cell_kib = 256
erasure_write_extra = 1          # write quorum = K + 1 shards

[cluster.storage_classes]
STANDARD_IA = "ec:4+2"           # chosen per object with x-amz-storage-class
```

The policy is chosen per **S3 storage class**, because the class travels
with every write (PutObject, UploadPart; `WriteOptions.storage_class`) at
no extra lookup, and it is how S3 clients already pick cost against
durability. The layout is a property of the blob, chosen when it is first
written: a deduplicated reference or a CopyObject to another class shares
the existing blob as it is. When the configuration changes, or a blob
gains or loses users in other classes, the **transcoder** (below) brings
existing blobs to the layout now in force, in the background.

**Layout.** Erasure coding works on the **stored bytes** — after
compression and encryption — so compression, encryption and dedup are
unchanged and no node ever holds plaintext of an encrypted blob. The
stored bytes are cut into stripes of `K` cells of `erasure_cell_kib`
(the last stripe zero-padded); each stripe gets `M` parity cells. Shard
`i` holds cell `i` of every stripe, each cell followed by a 32-byte
BLAKE3 tag (derive-key mode) over blob id, shard index, stripe and cell:

```text
stored bytes   │ stripe 0: c0 c1 c2 c3 │ stripe 1: c0 c1 c2 c3 │ …
shard i file   │ cell(i,0) tag │ cell(i,1) tag │ …     shards/ab/cd/<id>.<i>
               shards 0..K = data (read without decoding), K..K+M = parity
```

`blob_erasure` (migration 0014) records `K`, `M`, the cell size and the
stored size; `blob_shards` records where each shard lives (node, state,
last verification), like `blob_locations` does for copies. A coded blob
has no `blob_locations` rows on nodes (a backend copy made by a
migration is fine).

**Failure tolerance.** Any `K` of the `K + M` shards rebuild the blob, so
it survives the loss of any `M` shard holders, at a storage cost of
`(K + M) / K` (4+2: 1.5×, 8+3: 1.375×) against `R`× for `R` replicas
surviving `R − 1` losses. Shards always go to **distinct nodes**; zones
take turns (ordered by their best node's rendezvous rank), so they hold
`⌈(K+M)/Z⌉` or `⌊(K+M)/Z⌋` shards each over `Z` zones. Losing a whole
zone is survivable when no zone holds more than `M` shards, i.e. when
`⌈(K+M)/Z⌉ ≤ M` — 4+2 needs 3 zones, 8+3 needs 4. With fewer than `K + M`
eligible nodes a write stores what it can (at least the quorum) and the
blob counts as degraded until nodes join.

**Write.** `place()` reads the staged file one stripe at a time, encodes
it and streams each shard's records to its node concurrently (one
bounded channel per shard; memory ≈ a few stripes whatever the blob
size). Each receiver writes to staging, verifies every tag and the size,
renames into place and records the shard. The write is acknowledged once
`K + erasure_write_extra` shards are stored (capped at `K + M`); fewer
fail the write with 503 and the stored shards are deleted. The staged
file is never placed, so no full copy remains.

**Read.** `open()` hands the engine a `Read + Seek` view of the stored
bytes (`EcSource`), so framed blobs decode and decrypt block by block
exactly as from a file. A stripe is fetched when the read reaches it:
the `K` data cells first (no decoding when they are healthy), parity
cells only for cells that are missing, unreachable or fail their tag —
a corrupt cell is never decoded. Range reads fetch only the stripes they
cover; whole reads are verified against the blob's BLAKE3 as usual. A
holder that finds a bad cell on its disk answers 422, quarantines the
shard and marks it damaged; the reader takes another shard.

**Repair and rebalancing** (`erasure_pass`, in the replication loop and
under its byte budget). For each coded blob the live shard holder ranked
first coordinates. A shard without a healthy holder on an eligible node
(lost with a dead node, damaged, or on a draining or disallowed node)
gets a new node that holds no shard of the blob yet, in the least loaded
zone (avoiding nodes that just damaged a shard): a healthy shard is
copied as it is, a lost one is rebuilt from any `K` others and streamed
to its node. Once every shard has its holder, the other records are
dropped (draining, dead, damaged, doubles). Fewer than `K` healthy
shards cannot be repaired and are reported as unavailable.

**Self-healing** (`verify_shards_pass`, in the verify loop). Each node
re-reads its own shards (least recently verified first); a damaged or
missing shard is quarantined, marked damaged and rebuilt in place from
the others. Only when fewer than `K` healthy shards remain does the blob
itself become damaged.

**Orphans and GC.** Deleting a blob deletes every shard (records go with
the blob). The local orphan sweep removes shard files of blobs that are
gone or not coded, and files of shards held elsewhere; an unrecorded
shard nobody else holds is adopted if it verifies.

**Trade-offs.** Coding saves space and tolerates more failures per byte
than replicas, but a read touches `K` nodes instead of one, a degraded
read decodes, and a repair reads `K` shards to rebuild one. Small blobs
stay replicated (`erasure_min_bytes`): below a few stripes the padding
and per-shard overhead outweigh the savings. Not done yet: Portable
Objects `move` keeps the shards of coded blobs (they are copied to the
backend; recall leaves readable shards in place).

#### Transcoding existing blobs

`transcode_pass` (its own loop every `cluster.transcode_interval_secs`,
a maintenance slot of the governor, `transcode_batch` blobs per page,
at most `transcode_bytes_per_pass` written) sweeps every active blob and
compares its recorded layout with the one its users ask for:

* **Which policy.** Dedup means one blob, one layout, so a blob gets the
  **most durable** policy among the storage classes of the versions and
  multipart uploads using it (renditions count as written without a
  class). Policies are ordered by node losses survived (`R − 1` for `R`
  replicas, `M` for `ec:K+M`), then by redundancy (`R` against
  `(K+M)/K`), then replicas before erasure coding (cheaper reads) — a
  total order, so the choice is the same on every node. With 2 replicas a
  blob shared by `STANDARD` and `STANDARD_IA = "ec:4+2"` is coded; with 3
  replicas it stays replicated. Blobs below `erasure_min_bytes` (stored
  size) stay replicated, as at write time. Blobs nothing uses (waiting for
  GC) and blobs kept only on backends are left alone; a different
  `erasure_cell_kib` alone is not a reason to transcode.
* **Who.** The live node ranked first among the holders of a healthy full
  copy (it reads its own disk), else among the healthy shard holders —
  the coordinators of replication and repair — plus a per-blob lease
  (`transcode:<blob>`, released after the step) against nodes whose views
  briefly disagree.
* **Steps.** Every step writes the new layout **next to** the old one,
  checks it, and only then switches with one conditional metadata
  transaction; the old files are deleted after the commit, through the
  records the transaction removed.

  | From → to | Step |
  |---|---|
  | replicas → `ec:K+M` | stream the coordinator's copy through the encoder to `K + M` distinct nodes over zones (each receiver verifies every cell tag and records its shard); read the blob back from the shards against its BLAKE3; `switch_to_shards` drops the copy records only if every shard index has a healthy record; delete the copies |
  | `ec:K+M` → replicas | rebuild the stored bytes from any `K` shards (cell tags checked) and give the `cluster.replicas` desired nodes a copy, each verified end to end by its receiver; `switch_to_copies` drops the layout and shard records only if that many healthy copies are recorded; delete the shards |
  | `ec:K+M` → `ec:K'+M'` | `ec:K+M` → replicas, then replicas → `ec:K'+M'` in a later step (shard files are named by index, so two coded layouts of a blob cannot coexist; the intermediate state is the more durable one) |

  Conservative by design: a step starts only with `K + M` (or
  `replicas`) eligible nodes — otherwise it counts as blocked — and
  switches only with the new layout complete, not just at write quorum.
* **Crash safety.** Between the halves of a step a blob has both layouts
  recorded (`from` = `replicas+ec:K+M` in the status). That state is a
  normal one: reads prefer the full copies, so they never see a
  half-written shard set; the orphan sweeps keep everything recorded;
  erasure repair and shard self-healing leave incomplete shards of such a
  blob to the transcoder (and never mark it damaged while copies exist);
  start-up recovery only removes staging files. The next pass looks at
  what is recorded and finishes the step towards the current target —
  or goes back if the policy changed again. Shards that landed before a
  failure are kept and reused; a shard target that died is replaced. A
  crash after the switch leaves old files without records, which the
  orphan sweep deletes (a full file of a coded blob, a shard of a blob
  that is not coded). No step deletes anything the
  new layout has not first proved it can replace.
* **Races.** The two switches are mutually exclusive conditions on the
  same rows (copies need every shard healthy to go; shards need enough
  healthy copies to go), each returns exactly the records it removed, and
  only those files are deleted — so two coordinators, a concurrent repair
  or replication, or garbage collection cannot make both layouts vanish.
  A read that started on the old layout and outlives the switch fails and
  is retried by the client (as with any trimmed copy); it never returns
  wrong bytes.
* **Operations.** `transcode_paused = true` turns the passes into a dry
  run that only counts. `GET /admin/v1/cluster/transcoding` shows the
  policies in force and, per node, the pending blobs and bytes by
  `from → to` layout of the last complete sweep and of the one in
  progress, blocked steps and the work done; the same counts are
  Prometheus gauges (see Observability).

### Portable Objects

External backends (`backends`: S3, R2, MinIO, another Jafari node) hold
blobs in stored form under `<prefix>blobs/<ab>/<id>`; secrets are sealed
with the master key. A **migration** walks a bucket (or prefix) version by
version, saving its cursor after every batch, so it resumes after a restart
and can be paused:

| Mode | Effect | Rollback |
|---|---|---|
| `copy` | a backend copy of every blob; node copies stay | backend copies dropped |
| `move` | copy, then node copies dropped (blobs shared with other buckets keep them) | node copies restored from the backend, backend copies dropped |
| `recall` | node copies restored, backend copies dropped | copies sent back to the backend |

**Residency rules** (`{"allowed": ["kz", "eu"]}` per bucket) restrict the
jurisdictions of nodes and backends that may hold the bucket's data. A
blob shared by buckets (deduplication) may only live where all of them
allow. Migrations to a disallowed backend are refused (and checked per
blob), replication only places copies on allowed nodes and trims the
others, and setting a rule reports the copies that violate it.

Lifecycle **transitions** use the same machinery per object version
instead of per bucket: storage classes mapped to a backend get their data
moved there by the tiering worker (see Lifecycle above).

### Search

`search_documents` holds one document per key (its latest version): key
words, metadata, tags and extracted text, with an FTS5 index (SQLite) or a
weighted `tsvector` (PostgreSQL), plus an optional embedding. The outbox
subscriber `SearchIndexer` re-reads what is latest for every object event,
so delivery order and repetition do not matter. Semantic queries compare
the query embedding with the tenant's vectors; hybrid queries fuse both
rankings by reciprocal rank. Authorization filters the buckets before the
query.
Rankings are deterministic (ties broken by bucket and key; hybrid queries
always fuse lists of the full depth), so JTP pages through them with an
opaque cursor — position plus a fingerprint of the query — down to
`SEARCH_MAX_RESULTS` (200).

**Exact and approximate vector search.** Below `search.ann.threshold`
vectors (default 10 000) in the queried buckets, every candidate is scored
exactly (brute force over the most recent `max_vector_candidates`). Above
it, `storage_core::ann::VectorIndexes` answers from an HNSW graph
(`ann/hnsw.rs`; M = 16, 2M links on layer 0, `ef_construction` 200,
`ef_search` 128, neighbour-selection heuristic, cosine on normalised
vectors):

* **One graph per (tenant, model)**, built in the background once the
  tenant holds `threshold` vectors (queries stay exact meanwhile). The graph
  filters by bucket during traversal (bucket ids are interned per node);
  every proposed id is re-read by `(tenant, model, id)`, checked against the
  whole filter (buckets, prefix, content type, intent) and re-scored from
  the stored vector. A stale graph can therefore cost recall but never
  return another tenant's document, a deleted one or one outside the
  caller's buckets. Filters the graph cannot apply widen the candidate set
  (×4 up to 2 000) and fall back to exact search when matches stay short.
* **Incremental.** Every upsert of a search document takes a new
  store-wide `vector_seq` (migration 0015: a one-row clock in SQLite, a
  sequence behind a transaction-scoped advisory lock in PostgreSQL, so
  sequences become visible in order). Before answering, a graph applies the
  changes after the last sequence it has seen — a changed vector
  tombstones the old node. Deleted documents are tombstoned when a query
  finds them gone, and a count check (every minute) notices the rest.
* **Rebuilds** run in the background when tombstones exceed a quarter of
  the live nodes, when the store holds more than 10 % fewer vectors than
  the graph, and every `rebuild_interval_secs` (6 h); the old graph serves
  until the new one is installed. A graph whose tenant shrinks below half
  the threshold is dropped.
* **Memory.** Graphs are not persisted: they are rebuilt from the stored
  vectors at start-up (`warm`; exact search until ready). All graphs
  together, including one being rebuilt, stay within `search.ann.max_bytes`
  (about 1.7 KiB per 384-dimension vector); a tenant that does not fit is
  searched exactly. `/admin/v1/search` reports each graph's state, size and
  tombstones.

Why a small in-house HNSW rather than a crate: `hnsw_rs` brings ~100
`unsafe` blocks, exported C symbols, `mmap-rs`, `rayon` and `env_logger`;
`instant-distance` cannot insert incrementally; rust-cv `hnsw` is
unmaintained (2021), uses integer distances and lacks the selection
heuristic. Ours is ~400 lines of safe Rust with tombstones and filtered
search, tested for recall@10 ≥ 0.95 against exact search.

### Console

A React + TypeScript single-page app (`console/`, Vite, TanStack Router and
Query) over the admin API, served by the admin listener under `/console/`
from `admin.console_dir` (strict paths, SPA fallback, CSP). It only holds
the admin token or a session token in session storage; the sign-in
screen offers what `/admin/v1/auth/config` reports (token, username and
password, the OIDC provider's button), and the Roles screen manages custom
roles and bindings.

## 12. SDKs

`sdks/` holds one SDK per language; each is self-contained (no generated
code) and speaks S3 for plain object access and JTP for the rest.

| SDK | Package | Notes |
|---|---|---|
| Rust | `jafari-sdk` (`sdks/rust`) | async, `reqwest`; writes `sdks/cdc-vectors.json` |
| JavaScript | `@startupjafari/storage` (`sdks/js`) | browsers and Node 18+, `PrefetchScheduler` |
| Python | `jafari-storage` (`sdks/python`) | Python 3.9+, sync, standard-library HTTP, `blake3` |
| Go | `github.com/startupjafari/jafari-storage/sdks/go` | standard library, `lukechampine.com/blake3` |
| Kotlin | `io.github.startupjafari:jafari-storage` (`sdks/kotlin`) | JVM 21, `java.net.http`, Bouncy Castle BLAKE3 |
| Swift | `JafariStorage` (`sdks/swift`, root `Package.swift` for SwiftPM) | Swift 5.9+, macOS/iOS/Linux, pure-Swift BLAKE3 |

Every SDK implements JTP FastCDC v1 and is tested against the shared vectors
(identical chunk boundaries everywhere, so content uploaded from one
language deduplicates against another), SigV4 against the AWS reference
example, and an end-to-end suite against a live node (`sdks/e2e-server.sh`).
