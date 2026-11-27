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
| `storage-engine` | `FsBlobStore`: streaming staged writes, atomic placement, verified reads, recovery | core, checksum |
| `storage-metadata` | `SqliteMetadataStore`: schema, migrations, transactional operations | core |
| `storage-auth` | SigV4 (header, presigned, `aws-chunked`), sealed secrets, credential cache, policies | core |
| `storage-s3` | S3 routing, operation handlers, XML, error mapping | core, auth, checksum |
| `storage-media` | Media Engine: sandboxed libvips/FFmpeg processes (prlimit, network namespace, timeouts, pixel limits), bounded image/video profiles, BlurHash/ThumbHash | — |
| `storage-jtp` | JTP resources (relations, graph, deletion plans, intents, manifests, delivery) authenticated through the S3 gateway | core, auth, s3 |
| `storage-api` | Gateway: data/admin routers, connection loop, TLS, metrics exporter | core, auth, s3, jtp |
| `storage-server` | Config, bootstrap, recovery, maintenance loops, `jafari-storage` binary | all |

**Deviation from the target tree (spec §8):** the `MetadataStore` trait lives
in `storage-core/src/ports`, not in `storage-metadata/src/traits`. The core
orchestrates writes across both stores, so it must own both interfaces;
putting the trait in the adapter crate would create a dependency cycle.
This is the ports-and-adapters pattern, and it also forbids cycles by
construction. Crates are only created once they hold real code.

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
├── quarantine/<blob id>[.<ms>]    corrupted blobs moved aside by the scrubber
├── metadata/jafari.db             SQLite (WAL)
├── keys/master.key                0600, seals access-key secrets
└── .lock                          exclusive lock held by the serving process
```

User input never reaches a path: names derive from validated random blob ids
(`[0-9a-f]{32}`), so path traversal and name collisions are impossible by
construction.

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
```

* **Objects reference blobs through ordered segments.** A simple PUT has one
  segment; a multipart object has one per part; an empty object has none.
  CompleteMultipartUpload is therefore metadata-only, and CopyObject is
  zero-copy: it adds references instead of bytes.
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
* **Secrets at rest:** SigV4 needs the plaintext secret, so secrets are
  sealed with AES-256-GCM under a 256-bit master key, with the access key id as
  associated data. The master key comes from the environment or a 0600 file.
* **Authorization:** role (`owner`, `read-write`, `read-only`) plus an
  optional bucket scope per key, combined with the bucket policy at the
  gateway: scope is a hard boundary, an explicit policy `Deny` refuses, a
  policy `Allow` or the role permits. Anonymous requests have no role and
  pass only where a policy allows `Principal: "*"`; they then act inside the
  bucket owner's tenant. Policy management follows the role alone, so a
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
  port with a bearer token.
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

### Audit log

`audit_events` records who did what, from where, with which outcome:

| Kind | Examples | Written |
|---|---|---|
| Administrative actions | `access-key.create/enable/disable/delete`, `bucket.create/delete`, `bucket.versioning.put`, `bucket.cors.put/delete` | synchronously, before the response |
| Failures and denials | `s3.auth` (bad key, bad signature, …), `s3.access` (authenticated but not allowed), `admin.auth` | counted in memory per (action, address, actor, reason) and written every 10 s as one entry with `detail.count` |

Aggregating failures keeps the table small under credential-guessing
traffic; the number of groups per interval is bounded (overflow lands in one
group). Pending counts are flushed on shutdown and before every audit read.
Actors are access keys, the admin token, the local CLI (`$SUDO_USER` /
`$USER`) or the server itself (bootstrap key). Entries never contain secrets.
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

## 9. Events

Mutations append to `outbox_events` **in the same transaction**, so an event
cannot be lost between "metadata committed" and "work scheduled". A dispatcher
delivers events at least once to subscribers. Failures are retried, and after
10 attempts an event stays as a dead letter for operators. This is the
integration point for the Intent engine, the media workers and indexing.

## 10. Observability

* `tracing` structured logs, pretty or JSON.
* Prometheus metrics on the admin port: request counts and latency per S3
  operation and status, bytes in and out, GC, integrity failures, store and
  capacity gauges, and rejected connections.
* `/health/live`, and `/health/ready` (metadata ping plus storage capacity).
* Security counters: `jafari_auth_failures_total`, `jafari_rate_limited_total`
  (`reason` = `key` / `auth-failures`), `jafari_audit_events_total`,
  `jafari_audit_write_failures_total`.
