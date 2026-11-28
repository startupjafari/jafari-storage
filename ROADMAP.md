# Jafari Storage — Roadmap

Section numbers (§) refer to the product specification. Status:
✅ done · 🟡 partial · ⬜ planned.

## Stage 1 — Standalone foundation (0.1.0) — current

| Area | Status | Notes |
|---|---|---|
| Workspace, toolchain pin, lints, crate boundaries (§8) | ✅ | 8 crates, acyclic; ports in core |
| Storage Core entities & invariants (§9) | ✅ | Tenant, user, access key, bucket, object, version, blob, segment, upload, part, outbox; lifecycle rule, audit event, health report, intent policy, background job, relation, variant (Stages 2–3); storage node, copy location, backend, migration, search document (Stage 5) |
| Storage Engine: streaming, atomic writes, crash recovery, orphan cleanup, disk-full guard (§10) | ✅ | Journalled two-phase write, fsync policy, verify-on-read |
| Metadata: SQLite WAL, controlled write queue, migrations, backup (§5.2, §25) | ✅ | PostgreSQL (Stage 5) |
| S3 API core set (§11) | ✅ | See [compatibility table](docs/api/s3-compatibility.md). UploadPartCopy, virtual-hosted style, lifecycle transitions and RestoreObject ✅ (archive classes read instantly by default; AWS archive semantics per class with `[restore] required_classes`) |
| SigV4 incl. presigned and streaming (§11, §28) | ✅ | |
| Secrets sealed at rest, roles, bucket scopes, separate admin plane (§28) | ✅ | Audit log ✅; OIDC sign-in for the admin plane ✅; RBAC tables (roles, permissions, bindings) ✅; STS / OIDC on the data plane ✅ (`AssumeRoleWithWebIdentity`, temporary credentials scoped to an RBAC role, revocation) |
| Resource governor — transfer admission & load shedding (§17) | ✅ | Adaptive modes and priority classes (Stage 3) |
| Transactional outbox + dispatcher (§12.5) | ✅ | |
| Garbage collection with grace period, multipart expiry (§16.5, §29) | ✅ | Reference-count reconciliation and duplicate merging (Stage 4) |
| Integrity scrubber (§21) | ✅ | Periodic, governor-throttled scrubbing, health passports, quarantine (Stage 2) |
| Metrics, health, structured logs (§5.7) | ✅ | OpenTelemetry tracing export ✅ |
| Docker, Compose, systemd, CI (§5.7) | ✅ | Helm chart and Kubernetes manifests ✅, installed and tested on a real cluster (kind: standalone and 3-node cluster mode; `scripts/kind-smoke.sh`) |
| JTP capabilities endpoint, JTP-SPEC draft (§24) | ✅ | Intents, manifests, delivery, relations (Stage 3); uploads, delta, prefetch (Stage 4); health passports, search with cursor pagination ✅ |

## Stage 2 — Production hardening for StudentHub — ✅ complete

- ✅ Native TLS 1.2/1.3 via rustls, certificate hot reload (a TLS-terminating proxy remains an option).
- ✅ Audit log (`audit_events`) for key and bucket administration, and aggregated authentication failures and denials (§28).
- ✅ CORS configuration (`?cors`), preflight and response headers; presigned POST (HTML form uploads with POST policies).
- ✅ Bucket policies with explicit deny (IAM subset, public read, per-key grants, IP/referer conditions).
- ✅ Lifecycle rules (expiration, noncurrent version cleanup, expired delete markers, abandoned uploads, transitions to storage classes mapped to Portable Objects backends) with dry run (§29). Legal Hold precedence follows once Object Lock exists.
- ✅ Periodic integrity scrubber throttled by the governor; `quarantine/` handling; blob health passports (§21).
- ✅ Group commit in the SQLite writer (batching `pending` journal inserts).
- ✅ Incremental store counters (objects, bytes per bucket/tenant) instead of periodic aggregate queries; per-tenant quotas (and per-bucket quotas).
- ✅ Rate limiting per access key; failed-auth throttling per client address.
- ✅ `cargo-fuzz` targets: SigV4 parser, `aws-chunked` decoder, XML bodies, range and header parsing (plus bucket and POST policies); CI smoke runs.
- ✅ Criterion and k6 benchmarks (upload, download, multipart, mixed workload); see [docs/benchmarks.md](docs/benchmarks.md).
- ✅ S3 compatibility runs with the Ceph `s3-tests` suite, plus AWS CLI, rclone and MinIO client smoke tests (see [compatibility](docs/api/s3-compatibility.md#test-suites)).

## Stage 3 — Intelligence layer v1 — ✅ complete

- ✅ **Jafari Intent** (§12): intent registry, versioned policies compiled to actions, outbox-driven workers, idempotent jobs.
- ✅ **Media Engine** (§23): sandboxed workers (libvips, FFmpeg) with CPU, memory, time and pixel limits; thumbnails, WebP/AVIF, BlurHash/ThumbHash.
- ✅ **Instant Media** (§18) and **Adaptive Delivery** (§13): variant registry, delivery scoring, bounded transformation profiles, JTP `/delivery` and `/manifests`.
- ✅ **Object Graph** (§16): `object_relations` table, bounded traversal, cycle checks, safe-deletion planning with dry run.
- ✅ **Resource Governor v2** (§17): EMA-smoothed signals, Performance/Balanced/Protection/Critical/Recovery modes with hysteresis, priority classes 0–4, cgroup awareness.

## Stage 4 — Transfer efficiency — ✅ complete

- ✅ **Delta Transfer** (§14): JTP FastCDC v1 (256 KiB / 1 MiB / 4 MiB, shared conformance vectors), chunk manifests, tenant-scoped chunk registry, JTP `/chunks` and `/delta`.
- ✅ **Deduplication** (§26): object-level and chunk-level within the tenant, reference-counted blobs, hourly reconciliation (ref-count repair, duplicate merging).
- ✅ **Compression** (§27): Zstandard for compressible types in a framed block layout that keeps range reads cheap.
- ✅ **Encryption at rest** (§28): envelope encryption (per-blob DEK, KEK), AES-256-GCM per block with range support, local keyring and HashiCorp Vault Transit, KEK rotation with metadata-only re-wrapping.
- ✅ Resumable uploads (JTP `/uploads`), cache negotiation (manifest ETags, immutable versioned variants and chunks) and prefetch budgets (§15, §24).
- ✅ SDKs (§8): Rust, JavaScript (with prefetch scheduler), Python, Go, Swift, Kotlin — CDC parity, SigV4 and end-to-end tests. Publishing to registries 🟡 — ready (metadata, dry runs, tag-driven release workflow); the first publish needs the owner's registry credentials.
- Follow-ups: AWS KMS / GCP KMS providers ✅; tuning the CDC profile with benchmarks ✅ (representative corpora: v1 confirmed, a smaller negotiated profile documented in [docs/benchmarks.md](docs/benchmarks.md); re-check with production statistics 🟡 — measurement in place (per-commit reuse metrics; queries and thresholds in docs/benchmarks.md), the decision waits for production traffic).

## Stage 5 — Scale-out — ✅ complete

- ✅ PostgreSQL metadata store with the same `MetadataStore` contract (§5.2): paired migrations, serializable writes with retries, sharded counters; the invariant tests and the whole S3 suite run on both backends.
- ✅ **Portable Objects** (§19): backend registry (another Jafari node, S3, R2, MinIO), placement registry (every copy of every blob), resumable migrations (copy, move, recall) with pause, rollback and residency rules.
- ✅ **Cluster** (§30): storage nodes with heartbeats, signed internal API, rendezvous placement across zones, replication workers and write quorum, rebalancing and draining, self-healing of damaged or lost copies (§21.4), orphan sweeps, leases.
- ✅ Smart Cache L1/L2 (§22); Search (§20) with FTS5 / PostgreSQL full-text, local embeddings (built-in hashing embedder or a local model server) and hybrid ranking.
- ✅ Console (§5.6): React, TypeScript, Vite, TanStack Router and Query, served by the admin listener.
- Follow-ups: approximate nearest-neighbour index for very large vector sets ✅ (in-memory HNSW per tenant, rebuilt at start-up); erasure coding ✅ (Reed–Solomon `ec:K+M` per storage class, zone-aware shards, repair and self-healing; transcoding existing blobs ✅ — resumable, verified before the switch, the most durable policy wins for shared blobs); Helm/Kubernetes ✅; AWS KMS / GCP KMS ✅.

## Principles that gate every stage

- A feature is advertised (S3 table, JTP capabilities) only once it is
  implemented **and** covered by tests.
- No home-grown cryptography, transport or compression.
- Integrity before speed: a feature that can lose or corrupt data does not ship.
