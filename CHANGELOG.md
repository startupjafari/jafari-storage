# Changelog

All notable changes are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added (Stage 5)

- PostgreSQL metadata store (`metadata.backend = "postgres"`,
  `metadata.postgres_url`): the same `MetadataStore` contract, paired
  migrations, serializable write transactions with retries, sharded hot
  counters, byte-ordered keys. The metadata invariant tests and the whole
  S3 suite run on both backends (`JAFARI_TEST_POSTGRES_URL`).
- Placement registry (migration `0010`): `nodes`, `blob_locations` (every
  copy of every blob, on nodes and backends), `leases`, `backends`,
  `migrations`. Existing blobs are adopted by their node at start-up.
- Tiered blob store on every node: Smart Cache L1 (memory, frequency
  admission) and L2 (disk copies of remote blobs, single-flight fills,
  verified before use), local disk, other nodes, backends. Config
  `[cache]`; admin `GET /admin/v1/cache`, `POST /admin/v1/cache/purge`.
- Cluster (`[cluster]`, PostgreSQL required): heartbeats, an
  HMAC-authenticated internal API (optional TLS), weighted rendezvous
  placement across zones, replication with an optional write quorum,
  rebalancing and draining, per-copy verification with self-healing,
  failover when a node dies, orphan sweeps, leases. Admin
  `GET /admin/v1/cluster`, `POST /admin/v1/cluster/nodes/{id}/state`.
- Portable Objects: external backends (another Jafari node, S3, R2,
  MinIO; secrets sealed with the master key; stored bytes only), resumable
  migrations `copy` / `move` / `recall` with pause, resume, cancel and
  rollback, residency rules per bucket (`/admin/v1/buckets/{b}/residency`,
  violations reported), backend orphan sweep. Admin `/admin/v1/backends`,
  `/admin/v1/migrations`; audited.
- Search (migration `0011`): one document per key with key words, metadata,
  tags and text content; SQLite FTS5 / PostgreSQL `tsvector`; embeddings
  from the built-in hashing embedder or a local model server
  (OpenAI-compatible `/v1/embeddings`); hybrid ranking by reciprocal rank
  fusion. JTP `GET /jtp/v1/search` (only buckets the caller may list),
  admin `/admin/v1/search[/reindex|/query]`, capability
  `semanticSearch: true`; `search()` in every SDK.
- Web console (`console/`): React, TypeScript, Vite, TanStack Router and
  Query, served under `/console/` by the admin listener
  (`admin.console_dir`).
- Admin object browsing for the console:
  `/admin/v1/buckets/{b}/objects`, `/admin/v1/buckets/{b}/object`.
- `StorageError::Unavailable` → S3 `503 ServiceUnavailable` (retryable)
  when a remote copy cannot be reached.

### Added (Stage 4)

- Framed blob format `JSB1` (migration `0008`: `blobs.format`, `key_id`,
  `wrapped_key`, `stored_size`): fixed plaintext blocks with an index and
  footer, so ranges decode only the blocks they touch. Raw blobs remain
  readable unchanged.
- Compression: Zstandard per block for compressible content types (text,
  JSON, XML, CSV, logs…), kept only where a block shrinks below
  `min_ratio`. Config `[storage.compression]`; gauge `jafari_stored_bytes`.
- Encryption at rest: per-blob data keys, AES-256-GCM per block bound to
  the blob id, block index and flags; data keys wrapped by a KEK from the
  new `storage-kms` crate — local keyring (KEKs sealed by the master key)
  or HashiCorp Vault Transit. KEK rotation re-wraps data keys in metadata
  only; background re-wrap loop. Admin `GET /admin/v1/encryption`,
  `POST /admin/v1/encryption/rotate` (audited `encryption.kek.rotate`),
  `POST /admin/v1/encryption/rewrap`; CLI
  `jafari-storage encryption status|rotate|rewrap`. Config `[encryption]`.
- Deduplication within the tenant: identical uploads (BLAKE3 + size) share
  one blob (`[storage] dedup`, on by default); safe against concurrent GC.
- Reconciliation (migration `0009`): hourly reference-count repair and
  merging of duplicate blobs; `POST /admin/v1/reconcile`.
- Delta transfer: JTP FastCDC v1, `POST /jtp/v1/chunks/query`,
  `PUT|GET /jtp/v1/chunks/{hash}` (server-verified BLAKE3),
  `POST /jtp/v1/delta/commit`, `GET /jtp/v1/delta/{bucket}/{key}` (chunk
  manifest). Capability `deltaTransfer: true` and a `chunking` block.
- Resumable uploads: `POST /jtp/v1/uploads`, `PUT …/parts/{n}` (any part
  size), `GET`, `POST …/complete`, `DELETE`. Capability
  `resumableUpload: true`.
- Prefetch budgets from the governor mode (`GET /jtp/v1/prefetch`,
  `x-jafari-prefetch` on delivery and manifest responses); manifest
  `ETag`/`304`; `immutable` caching for delivery addressed by `versionId`.
- SDKs in `sdks/`: Rust (`jafari-sdk`), JavaScript (`@jafari/storage`, with
  `PrefetchScheduler`), Python, Go, Kotlin and Swift — delta upload and
  download, resumable uploads, manifests, presigned delivery URLs, prefetch
  budgets; shared CDC vectors (`sdks/cdc-vectors.json`) and an end-to-end
  harness (`sdks/e2e-server.sh`).

### Added (Stage 3)

- Resource Governor v2: cgroup-aware CPU/memory, disk and latency signals
  smoothed with an EMA; modes performance / balanced / protection /
  critical / recovery with hysteresis; priority classes 0–4. Background
  work (scrubbing, lifecycle, media jobs) takes per-class slots that shrink
  with pressure; critical mode sheds uploads beyond 25 % of capacity.
  `[governor.adaptive]`, `GET /admin/v1/governor`, metrics.
- Object graph (migration `0006`): typed relations (`derived_from`,
  `thumbnail_of`, `variant_of`, `part_of`, `attachment_of`, `references`,
  `related_to`) over JTP `/jtp/v1/relations`, bounded traversal
  (`/jtp/v1/graph`), dependency-cycle checks, and safe deletion planning
  with dry run (`/jtp/v1/delete-plan`). Hourly pruning of edges whose
  source is gone. Capability `objectGraph: true`.
- Jafari Intent (migration `0007`): versioned policies per tenant
  (`intent_policies`; built-in defaults for the 14 reserved intents) with
  accept rules (content types, size cap) enforced on PutObject, multipart
  and copy; outbox-driven idempotent jobs (`media`, `image:<n>`, `poster`,
  `video:<n>`, `expire`) with leases, back-off and permanent failures.
  JTP `/jtp/v1/intents[/{name}]`; admin `GET/PUT /admin/v1/intents[/{name}]`
  (audited `intent.policy.put`), `GET /admin/v1/jobs`,
  `POST /admin/v1/jobs/{id}/retry`. Config `[jobs]`.
- Media Engine (`storage-media`): libvips and FFmpeg run as sandboxed
  processes (prlimit memory/CPU/file-size limits, empty network namespace,
  timeouts, pixel and duration limits, untrusted loaders blocked); image
  renditions (WebP, AVIF, JPEG, PNG; cover/inside, never upscaled), video
  posters and H.264/AAC or VP9/Opus renditions, BlurHash and ThumbHash.
  Renditions are ref-counted blobs released with their version. Config
  `[media]`; the container image ships the tools.
- Media manifests (`/jtp/v1/manifests`) and adaptive delivery
  (`/jtp/v1/delivery`): scoring by target pixels × DPR, accepted formats,
  byte budgets (`maxBytes`, `Save-Data`, `Downlink`/`ECT`), `explain=true`,
  ETag/Range/`If-None-Match`; Instant Media renders an owed rendition inline
  (`jobs.instant_timeout_ms`). Capabilities `intentPolicies`,
  `mediaManifest`, `adaptiveDelivery` are now `true`.
- Scrubber damage reports include renditions.
- JTP authentication: every JTP resource authenticates and authorizes like
  S3 (SigV4 or policy-allowed anonymous access); JSON errors with
  `requestId` and `retryable`, `x-request-id` on responses. New crate
  `storage-jtp`.

### Added

- Bucket CORS: `GetBucketCors`, `PutBucketCors`, `DeleteBucketCors` (owner role
  to change, `s3:GetBucketCORS` / `s3:PutBucketCORS`), unauthenticated
  `OPTIONS` preflight, and `Access-Control-*` headers on actual and error
  responses. Configurations live in the new `bucket_configs` table
  (migration `0002`) and are removed with their bucket.
- Browser form uploads (`PostObject`, presigned POST): SigV4 policy
  signatures, `eq` / `starts-with` / `content-length-range` conditions,
  field coverage, `${filename}`, `success_action_status` and
  `success_action_redirect`. The file streams into the core with the size
  range enforced on the way.
- `storage_auth::post_policy` and `sigv4::{parse,verify}_post_signature`,
  `sigv4::sign_post_policy`.
- Security audit log (`audit_events`, migration `0003`): access-key
  lifecycle (admin API, CLI, bootstrap), bucket create/delete, versioning
  and CORS changes, written before the response; S3 authentication
  failures, denials and bad admin tokens, aggregated every 10 s with a count.
  Read it with `GET /admin/v1/audit` (filters: `action`, `actorId`,
  `outcome`, `since`, pagination) or `jafari-storage audit`. Retention:
  `maintenance.audit_retention_days` (90).
- Rate limiting: `limits.per_key_requests_per_second` / `per_key_burst`
  (token bucket per access key, off by default) and a per-address block after
  `limits.auth_failure_threshold` failed authentications (20 per 60 s →
  300 s). Both answer `503 SlowDown` with `Retry-After`.
- `server.trust_forwarded_for`: take the client address from the last
  `X-Forwarded-For` entry behind a reverse proxy.
- Bucket policies: `Get/Put/DeleteBucketPolicy` (stored in `bucket_configs`,
  audited as `bucket.policy.put/delete`). IAM subset with `Allow`/`Deny`,
  `Principal` `*` or access key ids, wildcard actions and resources,
  `NotAction`/`NotResource`, string, IP and `aws:SecureTransport`
  conditions; unsupported elements are rejected with `MalformedPolicy`.
  Explicit deny beats roles; policies can grant extra rights to keys but
  never widen a bucket scope or hand out policy management. Multi-object
  delete and CopyObject sources are authorized per key.
- Anonymous (unsigned) requests are served where a bucket policy allows
  `Principal: "*"` (public buckets), inside the bucket owner's tenant.
- Bucket lifecycle: `Get/PutBucketLifecycleConfiguration`,
  `DeleteBucketLifecycle` (audited) with prefix / tag / size filters,
  `Expiration` (`Days`, `Date`, `ExpiredObjectDeleteMarker`),
  `NoncurrentVersionExpiration` (`NewerNoncurrentVersions`) and
  `AbortIncompleteMultipartUpload`; transitions answer `NotImplemented`.
  A background pass runs every `maintenance.lifecycle_interval_secs` (3600)
  with at most `lifecycle_max_actions_per_pass` (10000) changes per bucket,
  each guarded by an atomic precondition; passes are audited
  (`lifecycle.run`). Dry runs: `jafari-storage lifecycle <bucket> [--at]`
  and `POST /admin/v1/buckets/{bucket}/lifecycle/run`.
- Metadata: `DeleteObjectRequest.precondition` (`LatestSeq`, `NotLatest`),
  evaluated in the deleting transaction.
- Integrity scrubber: a background pass re-verifies every active blob at
  least every `maintenance.scrub_interval_hours` (168), never-verified and
  least recently verified first, within `scrub_bytes_per_sec` (64 MiB/s) and
  pausing while client transfers use `scrub_yield_load` (0.5) of the
  governor. Health passports (`blobs.health`, `blobs.verified_at`, migration
  `0004`): `unverified` / `healthy` / `corrupted` / `missing`. Corrupted files
  move to `quarantine/`; damaged blobs are never streamed or copied (500),
  are audited once as `integrity.damage` with the affected objects, and
  recover automatically when good bytes are restored.
  `GET /admin/v1/integrity` lists them; metrics `jafari_scrub_bytes_total`,
  `jafari_scrub_blobs_total{health}`, `jafari_blobs_by_health{health}`.

- Usage counters (migration `0005`): objects, bytes and delete markers per
  bucket and tenant, plus blob counters, maintained by triggers in the
  writing transaction. `GET /admin/v1/usage`, `jafari-storage usage`,
  gauges `jafari_bucket_objects{bucket}` / `jafari_bucket_bytes{bucket}`.
- Quotas per bucket and per tenant (`maxBytes`, `maxObjects`):
  `PUT/DELETE /admin/v1/buckets/{bucket}/quota` and
  `/admin/v1/tenants/{tenant}/quota`, `jafari-storage quota set|clear`
  (sizes like `10GiB`), audited as `quota.put` / `quota.delete`. Writes over
  quota fail with `403 QuotaExceeded`, early when `Content-Length` shows they
  cannot fit, otherwise atomically at commit (copy, multipart completion).

- Native TLS (rustls, `ring` provider) for the data and admin listeners:
  `[server.tls]` / `[admin.tls]` (`cert_file`, `key_file`, `min_version`
  `1.2`/`1.3`, `reload_interval_secs`). HTTP/2 via ALPN; certificates reload
  after renewal without a restart, a broken renewal keeps the previous one;
  an invalid setup fails the start. `aws:SecureTransport` is true on TLS
  listeners. Metrics `jafari_tls_handshake_failures_total`,
  `jafari_tls_reloads_total{result}`.

- Fuzzing (`fuzz/`, cargo-fuzz): `sigv4_parse`, `aws_chunked`,
  `xml_bodies`, `request_headers`, `bucket_policy`, `post_policy`, with seed
  corpora and a CI smoke job; `storage-s3` feature `fuzzing` exposes the
  parser entry points.
- Benchmarks: criterion suites for checksums, authentication, the blob store
  and the metadata write path; k6 scenarios (`benchmarks/k6`: upload,
  download, multipart, mixed) with `scripts/bench-k6.sh`; reference results
  in `docs/benchmarks.md`.

- Compatibility runs: `scripts/s3-tests.sh` (Ceph s3-tests in a container,
  JUnit report, `MIN_PASSED` regression guard) and
  `scripts/smoke-clients.sh` (AWS CLI, rclone, MinIO client: multipart,
  sync/mirror with checksum comparison, presign, tagging); workflow
  `compat.yml` on main, weekly and on demand.
- Multipart composite checksums: CompleteMultipartUpload computes the S3
  composite (`<digest of part digests>-N`) for CRC32, CRC32C, SHA-1 and
  SHA-256 uploads, checks a claimed `x-amz-checksum-*` against it
  (`BadDigest`), stores it and returns it (`ChecksumType: COMPOSITE`).
- Conditional writes accept `If-None-Match: <etag>` (412 when the current
  object matches) in addition to `*`.

### Fixed

- CompleteMultipartUpload no longer checks `x-amz-checksum-*` (which
  describes the object) against the XML request body.
- Anonymous requests to a missing bucket answer `404 NoSuchBucket`, not 403.
- `ListObjectsV2` accepts an empty `continuation-token`; `ListObjects` (v1)
  returns the request `Prefix` without URL encoding, as clients expect.
- `Content-Encoding` keeps the `, ` separator when `aws-chunked` is removed.
- Lifecycle: rules given with the legacy `<Prefix>` element are returned in
  that form, and rules without an `ID` get a generated one, as in S3.
- A bucket policy whose `Action` has a multi-byte character at byte 3 caused
  a panic instead of `MalformedPolicy` (found by fuzzing).

### Changed

- Store statistics (`jafari_object_versions`, `jafari_blobs`,
  `jafari_blob_bytes`) read the counters instead of aggregate queries.
- Group commit in the SQLite writer: concurrent write-journal (`pending`
  blob) inserts share one transaction and one fsync, up to
  `metadata.journal_batch` (64) per commit, without added latency. Metric
  `jafari_metadata_journal_batch_size`.
- `jafari-storage verify` records verdicts and quarantines corrupted files
  (`--read-only` for the old report-only behaviour, `--max-age-hours`,
  `--damaged` to list damaged blobs and the objects they affect). New blobs
  start `healthy`, since they are hashed on the way in.
- quick-xml is built with `overlapped-lists`, so request documents may
  interleave repeated elements (as S3 accepts).
- New dependency: `multer` 3.1 (streaming `multipart/form-data` parser).

- License confirmed by the owner: Apache-2.0. Added `NOTICE`; the container image
  ships `LICENSE` and `NOTICE` in `/usr/share/doc/jafari-storage/`.

## [0.1.0] - 2026-11-27

Stage 1: standalone foundation.

### Added

- Workspace with `storage-core`, `storage-checksum`, `storage-engine`,
  `storage-metadata`, `storage-auth`, `storage-s3`, `storage-api` and
  `storage-server` (binary `jafari-storage`).
- Storage engine: streaming staged writes with BLAKE3 (+ MD5/SHA-256/CRC)
  hashing, fsync policy (`strict`/`relaxed`), atomic placement, sharded layout,
  verify-on-read, free-space guard, staging recovery.
- SQLite metadata store: WAL, single serialized writer, reader pool,
  migrations, versioning semantics, reference-counted blobs, multipart parts,
  transactional outbox, online backup (`VACUUM INTO`).
- Journalled two-phase write protocol and start-up crash recovery.
- S3 API (path-style): bucket CRUD, location, versioning; Put/Get/Head/Delete/
  Copy object; DeleteObjects; ListObjects V1/V2; ListObjectVersions;
  tagging; multipart upload; ranges; conditional reads and writes; checksums.
- AWS SigV4: header, presigned, and `aws-chunked` signed/unsigned streaming
  with trailers.
- Access keys sealed with AES-256-GCM; roles and bucket scopes; credential cache.
- Resource governor (transfer admission, load shedding), connection limits,
  header-read timeouts, graceful shutdown.
- Admin API, health probes, Prometheus metrics, JTP capability endpoint.
- Background GC with grace period, stale-pending sweep, multipart expiry,
  outbox delivery with dead letters.
- CLI: `serve`, `init`, `keys`, `verify`, `gc`, `backup`, `config`.
- `x-jafari-intent` header recorded with objects and events.
- Docker image, Compose stack, hardened systemd unit, CI workflow.
- Tests: AWS SigV4 vectors, metadata invariants, engine crash and corruption
  cases, end-to-end S3 suite via the official AWS SDK for Rust.

[Unreleased]: https://github.com/startupjafari/jafari-storage/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/startupjafari/jafari-storage/releases/tag/v0.1.0
