# Changelog

All notable changes are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- Releases also publish the multi-arch container image to Docker Hub as
  `startupjafari/jafari-storage` (same digests and tags as GHCR) and sync
  README.md to its Docker Hub page.
- `./deploy.sh`: one entry point for the local stand, demo data and server
  deployment, following the shared Jafari deploy contract (`help`, `doctor`,
  `up`/`down`/`restart`/`status`/`logs`/`reset` for the components `stand`
  and `cluster`, `build`, `test`, `switch`, `config`, `seed`/`unseed`,
  `server install|update|status|logs|down|backup` over ssh, `cli`). Ports,
  state directory and container names are configurable through `DEPLOY_*`
  variables and `deploy.env` (`deploy.env.example`); the cluster's PostgreSQL
  runs in a container the script creates.
- `seed.json`: all demo data in one file, fully fictional (invented provider
  and customers, reserved e-mail domains and documentation IP ranges, `TEST-`
  document numbers), with more realistic invoices (void, credit note) and
  edge cases (empty object, Cyrillic and space-laden keys). `./deploy.sh
  unseed` removes exactly what `seed` created, recorded in a ledger; the
  cluster has its own demo data set.
- `.nvmrc` (Node 22, as in CI).

### Changed

- Product logo (`assets/brand/logo.svg`): three stacked layers, the top one
  blue, on the dark tile shared with Jafari Terminal. The console shows it
  in the sidebar, on the sign-in and status screens and as the favicon,
  instead of the generic database icon.
- Copyright holder is Mehman Jafari everywhere: the console sign-in footer
  (`© <year> Mehman Jafari`), the README and SECURITY.md no longer name
  "Jafari Technologies".

### Removed

- `scripts/dev-stand.sh` and `scripts/dev-seed.sh`, replaced by
  `./deploy.sh` and `seed.json`.

## [0.2.0] - 2026-11-29

### Added (last roadmap items)

- STS on the data plane: `AssumeRoleWithWebIdentity` (AWS Query API,
  unsigned `POST /` or `GET /?Action=…`) trades a JWT from the configured
  OpenID Connect provider (`[sts]`) for temporary credentials (`JT…` key id,
  sealed secret, session token stored as a SHA-256 hash) acting with one
  RBAC role (`sts.subject_roles`, `sts.group_roles`, optionally RBAC
  bindings). Durations, sessions per subject, request rate and size are
  bounded; AWS XML responses and errors; session policies are refused.
  SigV4 accepts session tokens (header, presigned parameter, POST field)
  for S3 and JTP; bucket policies can name role and assumed-role ARNs and
  use `aws:PrincipalArn`. Admin `/admin/v1/sts/sessions` (list, revoke),
  permission `admin:ManageStsSessions`, audit `sts.*`. Migration `0016`;
  fuzz target `sts_request`.
- S3 RestoreObject for GLACIER and DEEP_ARCHIVE (202/200/409 and
  `InvalidObjectState` like S3, `x-amz-restore` on HEAD/GET, `RestoreStatus`
  in listings via `x-amz-optional-object-attributes`, `s3:RestoreObject`).
  Archive classes still read instantly by default and restores complete at
  once; `[restore] required_classes` opts classes into S3 archive semantics
  (reads refused until a restore job recalls the data, temporary copy
  dropped after expiry). Migration `0017`.
- Cluster: existing blobs are transcoded when a storage class's durability
  policy changes (replicas ⇄ `ec:K+M`, `ec:K+M` → `ec:K'+M'` through
  replicas); a blob shared by several classes takes the most durable
  policy. The new layout is written next to the old one, verified and
  switched in one metadata transaction before the old copies or shards are
  deleted. `cluster.transcode_*` settings (`transcode_paused` is a dry run),
  `GET /admin/v1/cluster/transcoding`, `jafari_transcode_*` metrics.
- Delta-transfer reuse metrics per commit and content-type family
  (`jafari_delta_bytes_total`, `jafari_delta_commit_chunks_total`,
  `jafari_delta_commits_total`, histograms `jafari_delta_reuse_ratio` and
  `jafari_delta_object_bytes`) with the PromQL queries and thresholds for a
  future CDC profile in `docs/benchmarks.md`.
- Helm chart installed and tested on a real cluster (kind, Kubernetes
  1.37): standalone and 3-node cluster mode on in-cluster PostgreSQL,
  restricted Pod Security Standard, NetworkPolicy, TLS on every plane, OTLP
  export, pod and node loss. `scripts/kind-smoke.sh` and the on-demand
  `Kind` workflow reproduce it.

### Fixed (last roadmap items)

- A GET for an object with no reachable copy (cluster mode) answered 200
  and then cut the body off; it now fails with 503 before any header.
- Helm: generated secrets no longer roll the pods on the first upgrade or
  make `helm template` / Argo CD renders differ every time; with
  `networkPolicy.s3.from` set, the release's own pods and the `helm test`
  pod still reach the S3 port.
- Container image: the `jafari` group is gid 10001 (was 999), matching the
  chart and manifests; `USER` is numeric. AVIF variants are produced (the
  libheif AOM encoder plugin was missing from the image).
- CI: test binaries fit on the runners (line tables only in debug builds),
  the MinIO client is built from source (the project is archived), the
  Ceph s3-tests pin is a full commit id; the s3-tests threshold is 288.
- The erasure-coding cluster test no longer fails when the writer is one
  of the nodes it stops.

### Changed (last roadmap items)

- Cluster docs: set `cluster.write_quorum` equal to `replicas` so
  acknowledged writes survive losing a node.
- The built-in `read-write` role includes `s3:RestoreObject`.

### Added (roadmap follow-ups)

- S3 UploadPartCopy: `x-amz-copy-source` with `versionId`,
  `x-amz-copy-source-range`, `x-amz-copy-source-if-*`, per-key source
  authorization. A whole single-part source is shared zero-copy; ranges
  and multipart sources stream into a new part blob with compression,
  encryption and part checksums.
- S3 virtual-hosted-style addressing (`bucket.<domain>`) for the base
  domains in `server.virtual_host_domains`, alongside path style; SigV4,
  presigned URLs, POST policies and CORS work in both styles; an invalid
  bucket name in the host answers `InvalidBucketName`.
- S3 lifecycle transitions (migration `0012`): `Transition` (Days/Date) and
  `NoncurrentVersionTransition` (NoncurrentDays, NewerNoncurrentVersions)
  with AWS validation, dry runs and XML round-trip; objects move down the
  storage-class waterfall (STANDARD_IA → … → DEEP_ARCHIVE).
- Configurable storage classes (`[storage_classes]`: `local`, `off` or a
  Portable Objects backend); `x-amz-storage-class` on PutObject,
  CopyObject, multipart and POST is accepted only for configured classes
  (`InvalidStorageClass` otherwise). A tiering worker moves the data of
  backend-mapped classes (resumable queue, back-off, residency rules,
  shared blobs kept local); it stays readable without a restore.
  `[portable] tiering_*` settings, `jafari_tier_*` metrics.
- RBAC (migration `0013`): built-in immutable roles (`admin`, `operator`,
  `viewer`, `auditor`, `owner`, `read-write`, `read-only`) and custom roles
  over a documented action vocabulary (`s3:*`, `admin:*`), with bucket and
  key-prefix scoping for data-plane actions, bound to access keys, OIDC
  users or OIDC groups (`/admin/v1/roles`, `/admin/v1/bindings`,
  `/admin/v1/rbac/actions`). Every admin route requires a permission;
  access keys keep their role and bound roles add to it; changes are
  audited.
- OpenID Connect sign-in to the admin API and console (`[admin.oidc]`):
  authorization code flow with PKCE, ID tokens validated against the
  provider's JWKS (discovery, caching, key rotation, iss/aud/exp/nbf/nonce,
  clock skew), group → role mapping, short-lived admin sessions. The static
  admin token remains as a break-glass credential and can be unset.
  Console: "Sign in with …" and a Roles & bindings screen (EN/RU/KK).
- OpenTelemetry tracing export (`[telemetry]`, off by default): OTLP over
  HTTP/protobuf or gRPC, parent-based sampling, standard `OTEL_*`
  variables, a span per S3/JTP/admin/cluster request (route template or S3
  operation and bucket; never object keys, query strings or credentials)
  and per background job run; W3C `traceparent` continued from callers and
  passed to other nodes, backends, key providers and the embedder;
  `trace_id` in log lines; spans flushed on shutdown. New crate
  `storage-telemetry`.
- Helm chart (`deployments/helm/jafari-storage`) and plain Kubernetes
  manifests (`deployments/kubernetes`): StatefulSet with persistent data,
  separate S3/admin/cluster Services, Secrets or existing secrets, optional
  Ingress, ServiceMonitor, NetworkPolicy, PodDisruptionBudget, restricted
  securityContext, TLS mounts, OTLP wiring, `helm test`; CI lints, renders
  and validates it.
- JTP object health passports: `GET /jtp/v1/health/{bucket}/{key}` (status,
  readability, quarantine, last verification, checksum verdict, copies by
  kind, zone and jurisdiction only), authorized like `GetObject`;
  `objectHealth` is advertised.
- JTP search pagination: an opaque `after`/`next` cursor over a
  deterministic ranking (up to 200 results, at most 100 per page);
  `keyword` is an alias of `text`; capabilities report `search.maxLimit`
  and `search.maxResults`. SDKs (Rust, JavaScript, Python, Go, Kotlin,
  Swift): `objectHealth`, `searchPage`, `searchAll`.
- SDK packages ready for crates.io, npm, PyPI, Maven Central
  (`io.github.startupjafari:jafari-storage`), the Go module proxy and
  SwiftPM (root `Package.swift`); the `SDK release` workflow publishes one
  SDK per tag (`sdk-<lang>-vX.Y.Z`, `sdks/go/vX.Y.Z`).
- AWS KMS key provider (`[encryption] provider = "aws"`): data keys wrapped
  under a key id, ARN or alias, bound to their blob by the encryption
  context; credentials from the standard AWS chain (environment, profile,
  web identity/IRSA, ECS/EKS Pod Identity, IMDSv2); custom endpoints.
- Google Cloud KMS key provider (`provider = "gcp"`): the blob id as AAD,
  CRC32C integrity checks; service-account key, gcloud user credentials or
  the metadata server / Workload Identity; rotation creates a new primary
  version and re-wraps older data keys.
- Remote key providers (Vault, AWS, GCP) retry throttling and server errors
  with bounded jittered backoff, export `jafari_kms_requests_total`,
  `jafari_kms_request_duration_seconds` and `jafari_kms_retries_total`, and
  report their health in `/health/ready`.
- Erasure coding for the cluster (migration `0014`): durability policies
  per storage class (`cluster.durability`, `[cluster.storage_classes]`,
  e.g. `STANDARD_IA = "ec:4+2"`). Reed–Solomon shards on distinct nodes
  spread over zones, per-cell BLAKE3 tags (corruption is detected, never
  decoded), streaming stripe writes with a K+extra write quorum, reads that
  decode only on missing or corrupt cells, ranges that touch only their
  stripes; repair after node loss, shard moves on draining, self-healing,
  orphan sweeps and GC understand shards. Small blobs stay replicated.
- Approximate nearest-neighbour (HNSW) index for semantic search above
  `search.ann.threshold` vectors per tenant (exact search below it); graphs
  in memory, rebuilt at start-up, kept current incrementally and bounded
  by `search.ann.max_bytes`. Results are re-checked against the store, so
  tenant and bucket isolation hold and deleted documents never return.
  Recall@10 ≈ 0.96 at 100k vectors. Migration `0015`
  (`search_documents.vector_seq`).
- CDC profile benchmark harness (`benchmarks/cdc`, `cdc_profiles` example):
  JTP FastCDC v1 (256 KiB / 1 MiB / 4 MiB) is confirmed on representative
  corpora; a smaller negotiated profile is documented as a future option
  in `docs/benchmarks.md`.

### Fixed (roadmap follow-ups)

- Releasing an upload or a version dropped one blob reference per distinct
  blob instead of one per part or segment, leaking references until the
  hourly reconciliation when a blob was used twice.

### Changed (roadmap follow-ups)

- CopyObject without `x-amz-storage-class` stores the copy as `STANDARD`,
  as S3 does (it used to keep the source's class). `OUTPOSTS` and
  `EXPRESS_ONEZONE` are no longer accepted.
- `/health/ready` reports `checks.kms` and is not ready while encryption is
  enabled and the key provider is unreachable.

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
- SDKs in `sdks/`: Rust (`jafari-sdk`), JavaScript (`@startupjafari/storage`, with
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

[Unreleased]: https://github.com/startupjafari/jafari-storage/compare/v0.2.0...HEAD
[0.2.0]: https://github.com/startupjafari/jafari-storage/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/startupjafari/jafari-storage/releases/tag/v0.1.0
