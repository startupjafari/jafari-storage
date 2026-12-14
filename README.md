# Jafari Storage

**Beyond Object Storage.** *Store smarter. Deliver faster.*

Jafari Storage is a self-hosted, S3-compatible object storage engine written
in Rust by Jafari Technologies. The long-term goal is an intelligent file
infrastructure: storage that understands why an object exists (intents), how
objects relate (object graph) and how they should be delivered (adaptive
delivery, delta transfer), within the limits of the hardware it runs on
(resource governor). The first integration target is **StudentHub**.

> **Status: 0.1.0 (pre-release), stages 1–5 complete.** The storage engine,
> SigV4 security, the core S3 API, production hardening, the intelligence
> layer (intents, media engine, adaptive delivery, object graph), transfer
> efficiency (delta transfer, deduplication, compression, encryption at
> rest, SDKs) and scale-out (PostgreSQL, cluster, Portable Objects, Smart
> Cache, search, web console) are implemented and tested — see
> [ROADMAP.md](ROADMAP.md).
> Full Amazon S3 compatibility is not claimed; see the
> [compatibility table](docs/api/s3-compatibility.md).

## What works today

* **S3 API (path-style and virtual-hosted-style):** buckets, objects,
  ranges, conditional reads and writes, metadata, tagging, copy, batch
  delete, ListObjects V1/V2, multipart uploads (including UploadPartCopy),
  versioning with delete markers, presigned URLs.
* **Security:** AWS SigV4 (header, presigned, signed and unsigned
  `aws-chunked` streaming with trailers), verified as the payload streams.
  Secrets are sealed with AES-256-GCM. Roles and per-key bucket scopes are
  enforced, the admin plane is separate, and secrets never reach the logs.
  STS `AssumeRoleWithWebIdentity` trades OpenID Connect tokens for
  temporary credentials scoped to an RBAC role.
* **Integrity first:** streaming writes are hashed with BLAKE3, fsynced and
  atomically placed behind a journal, with crash recovery on start-up.
  Verify-on-read refuses to serve corrupted bytes, and a throttled background
  scrubber keeps a health passport per blob and quarantines damaged files.
* **Efficiency:** bodies stream with back-pressure (no whole-object
  buffering), multipart completion and CopyObject are metadata-only
  (reference-counted blobs), and indexed cursor pagination is used everywhere.
* **Intelligence (JTP):** intent policies (`x-jafari-intent`: avatar,
  social-feed, story, video, … or your own, versioned) admit writes and
  drive outbox jobs; a sandboxed Media Engine (libvips, FFmpeg) renders
  thumbnails, WebP/AVIF, video posters and H.264/VP9 renditions, plus
  BlurHash/ThumbHash placeholders. Media manifests, adaptive delivery
  (DPR, formats, Save-Data, byte budgets) with instant on-demand
  renditions, and an object graph with safe deletion plans.
* **Transfer efficiency:** delta transfer with content-defined chunks
  (only changed chunks move, up and down), resumable uploads, prefetch
  budgets that follow the node's load, and deduplication of identical
  content within a tenant.
* **Data at rest:** Zstandard compression for compressible types and
  envelope encryption (AES-256-GCM; local keyring, HashiCorp Vault
  Transit, AWS KMS or Google Cloud KMS; KEK rotation without rewriting data) — both keep range reads
  cheap.
* **Scale-out:** SQLite for a single node or PostgreSQL for a cluster;
  nodes replicate blobs across zones, rebalance, drain, and heal damaged or
  lost copies from healthy ones. A Smart Cache (memory L1, disk L2) keeps
  hot and remote data close.
* **Portable Objects:** move or copy a bucket's data to S3, Cloudflare R2,
  MinIO or another Jafari node and back, resumably and with rollback, under
  per-bucket residency rules — backends only ever see stored (encrypted)
  bytes. S3 lifecycle transitions move objects to storage classes mapped
  to such backends, and they stay readable without a restore.
* **Search:** full-text search over keys, metadata, tags and text content,
  plus semantic and hybrid search with local embeddings.
* **Web console** for operators (buckets and objects, keys, intents and
  jobs, audit, encryption, cluster, backends, migrations, search, cache).
* **SDKs:** Rust, JavaScript, Python, Go, Kotlin and Swift in [sdks/](sdks/).
* **Adaptive governor:** cgroup-aware load sampling, operating modes with
  hysteresis and priority classes keep background work out of the way of
  clients.
* **Operations:** Prometheus metrics, OpenTelemetry tracing (OTLP, W3C
  trace context across nodes), health probes, an admin API, GC with a
  grace period, expiry of abandoned uploads, online metadata backup, graceful
  shutdown, a data-directory lock, Docker and systemd units, a Helm chart.

## Quick start

Requirements: Linux, macOS or WSL2 with Rust 1.100+ (pinned in
`rust-toolchain.toml`).

```bash
cargo build --release -p storage-server

# create the data directory, master key and a first owner key (printed once)
./target/release/jafari-storage --config config/development.toml init

# run
./target/release/jafari-storage --config config/development.toml serve
```

Data plane: `http://127.0.0.1:9000` (S3 and JTP). Control plane:
`http://127.0.0.1:9001` (`/health/ready`, `/metrics`, `/admin/v1/*`).

To try every feature with data already in place, start the local demo stand
instead: `./deploy.sh up` (a primary node, an archive node as tiering backend,
SSO and STS through a mock OIDC provider, and a few hundred objects of
fictional demo data from [seed.json](seed.json)); `./deploy.sh help` lists
every command, [DEVELOPMENT.md](DEVELOPMENT.md#running-locally-deploysh)
explains them.

### Use it from S3 clients

AWS CLI:

```bash
export AWS_ACCESS_KEY_ID=… AWS_SECRET_ACCESS_KEY=… AWS_DEFAULT_REGION=us-east-1
aws --endpoint-url http://127.0.0.1:9000 s3 mb s3://studenthub
aws --endpoint-url http://127.0.0.1:9000 s3 cp ./photo.jpg s3://studenthub/posts/123/photo.jpg
```

boto3 (`signature_version="s3v4"` is needed for presigned URLs, because SigV2
is intentionally unsupported):

```python
import boto3
from botocore.config import Config

s3 = boto3.client(
    "s3",
    endpoint_url="http://127.0.0.1:9000",
    region_name="us-east-1",
    config=Config(signature_version="s3v4", s3={"addressing_style": "path"}),
)
```

AWS SDK for Rust / JavaScript: set the endpoint, the region and
`forcePathStyle: true`. Virtual-hosted style (`bucket.s3.example.com`)
works too once `server.virtual_host_domains = ["s3.example.com"]` is set
and `*.s3.example.com` resolves to the node; then the SDK defaults (and
boto3's `addressing_style: "virtual"`) need no path-style flag.

Jafari extension: send `x-jafari-intent: social-feed` (or another intent name)
on uploads. The intent's policy admits the write and schedules its media
renditions; see [JTP-SPEC §4](docs/protocols/JTP-SPEC.md).

### Use the Jafari SDKs

The SDKs add what S3 cannot express — delta transfer, resumable uploads,
manifests, adaptive delivery URLs, prefetch budgets:

```js
import { JafariClient } from "@startupjafari/storage";
const jafari = new JafariClient({ endpoint, accessKey, secretKey });
await jafari.uploadDelta("docs", "report.pdf", bytes);   // only changed chunks
const url = jafari.deliveryUrl("media", "cover.jpg", { width: 640, dpr: 2 });
```

See each SDK's README in [sdks/](sdks/).

### Docker

The image is published for linux/amd64 and linux/arm64 as
`ghcr.io/startupjafari/jafari-storage` (tags `X.Y.Z` and `latest`) and
mirrored to Docker Hub as
[`startupjafari/jafari-storage`](https://hub.docker.com/r/startupjafari/jafari-storage)
(same digests and tags):

```bash
docker run -d --name jafari-storage -p 9000:9000 -p 127.0.0.1:9001:9001 \
  -v jafari-data:/var/lib/jafari/data \
  -e JAFARI_ADMIN__LISTEN=0.0.0.0:9001 \
  -e JAFARI_BOOTSTRAP__ADMIN_USERNAME=admin \
  -e JAFARI_BOOTSTRAP__ADMIN_PASSWORD='choose-a-long-password' \
  -e JAFARI_BOOTSTRAP__ROOT_ACCESS_KEY=JSROOTKEY0000000001 \
  -e JAFARI_BOOTSTRAP__ROOT_SECRET_KEY='choose-a-40-character-secret-key-0000000' \
  ghcr.io/startupjafari/jafari-storage:latest
# S3 on http://localhost:9000, the console on http://127.0.0.1:9001/console/
```

Or with Compose, on a server over ssh (copies the compose file and your
`.env`, pulls the image, starts; `update`, `status`, `logs`, `backup`, `down`
work the same way):

```bash
cp .env.example .env    # set real secrets
./deploy.sh server install --host deploy@storage.example
```

### Kubernetes

The Helm chart in [deployments/helm/jafari-storage](deployments/helm/jafari-storage/README.md)
runs one standalone node by default, or a cluster of nodes sharing an
external PostgreSQL (`cluster.enabled=true`), with optional TLS
(cert-manager Secrets), Ingress, OpenTelemetry tracing, ServiceMonitor,
NetworkPolicy and `helm test`:

```bash
helm install storage oci://ghcr.io/startupjafari/charts/jafari-storage \
  --namespace storage --create-namespace
helm test storage -n storage
```

(or `helm install storage deployments/helm/jafari-storage …` from a checkout).

A minimal kustomize base for a single node is in
[deployments/kubernetes](deployments/kubernetes/README.md).

## CLI

```text
jafari-storage serve                      run the server (default)
jafari-storage init                       initialise and print the first owner key
jafari-storage keys create --role owner|read-write|read-only [--bucket b]...
jafari-storage keys list | disable <id> | enable <id> | delete <id>
jafari-storage verify [--read-only] [--max-age-hours n] [--damaged]
                                          re-read blobs, check BLAKE3, quarantine damage
jafari-storage gc                         one garbage-collection pass (server stopped)
jafari-storage backup <file>              consistent metadata backup (safe while running)
jafari-storage lifecycle <bucket> [--at time] [--json]
                                          preview what lifecycle rules would change
jafari-storage usage [--json]             objects and bytes per tenant and bucket, with quotas
jafari-storage quota set (--bucket b | --tenant t) [--max-bytes 10GiB] [--max-objects n]
jafari-storage quota clear (--bucket b | --tenant t)
jafari-storage audit [--action a] [--actor id] [--outcome o] [--hours n] [--json]
                                          security audit log, newest first
jafari-storage encryption status|rotate|rewrap
                                          KEK usage, rotate the KEK, re-wrap old data keys
jafari-storage config                     print effective configuration (secrets redacted)
```

## Configuration

Defaults are overridden by a TOML file (`--config` or `JAFARI_CONFIG`), which
is overridden by `JAFARI_*` environment variables, using `__` between section
and key. Every key is documented in [config/default.toml](config/default.toml).

```bash
JAFARI_SERVER__LISTEN=0.0.0.0:9000
JAFARI_ADMIN__TOKEN=…                      # enables /admin/v1 (break-glass once accounts or OIDC are set up)
JAFARI_BOOTSTRAP__ADMIN_USERNAME=admin     # first admin account (username + password sign-in), bound to `admin`
JAFARI_BOOTSTRAP__ADMIN_PASSWORD=…         # 12-256 characters; or: jafari-storage admin-user create
JAFARI_ADMIN__OIDC__ENABLED=true           # sign-in through OpenID Connect, roles from bindings ([admin.oidc])
JAFARI_STS__ENABLED=true                   # AssumeRoleWithWebIdentity on the data plane ([sts])
JAFARI_BOOTSTRAP__ROOT_ACCESS_KEY=…        # optional bootstrap owner key
JAFARI_BOOTSTRAP__ROOT_SECRET_KEY=…
JAFARI_SECURITY__MASTER_KEY=…              # base64, 32 bytes (else a key file is generated)
```

**TLS.** Serve HTTPS directly by pointing the node at a certificate; renewed
files are picked up automatically:

```bash
JAFARI_SERVER__TLS__ENABLED=true
JAFARI_SERVER__TLS__CERT_FILE=/etc/letsencrypt/live/s3.example.com/fullchain.pem
JAFARI_SERVER__TLS__KEY_FILE=/etc/letsencrypt/live/s3.example.com/privkey.pem
```

**Encryption at rest** (off by default; new blobs only):

```bash
JAFARI_ENCRYPTION__ENABLED=true
JAFARI_ENCRYPTION__PROVIDER=local          # or vault, aws, gcp (see [encryption.*])
JAFARI_ENCRYPTION__AWS__KEY_ID=alias/jafari-storage   # provider = aws: role credentials
JAFARI_ENCRYPTION__GCP__KEY=projects/p/locations/l/keyRings/r/cryptoKeys/k   # provider = gcp
```

**PostgreSQL and clusters.** One node can keep its metadata in SQLite
(default) or PostgreSQL; several nodes form a cluster by sharing a
PostgreSQL database:

```bash
JAFARI_METADATA__BACKEND=postgres
JAFARI_METADATA__POSTGRES_URL=postgres://jafari:…@db:5432/jafari
JAFARI_CLUSTER__ENABLED=true
JAFARI_CLUSTER__NODE_ID=node-a            # unique, never changed
JAFARI_CLUSTER__ZONE=rack-1
JAFARI_CLUSTER__ADVERTISE_URL=http://10.0.0.5:9100
JAFARI_CLUSTER__SECRET=…                   # same on every node, 32+ chars
JAFARI_SECURITY__MASTER_KEY=…              # same on every node (seals shared secrets)
```

**Web console.** Build it (`cd console && npm ci && npm run build`) and set
`JAFARI_ADMIN__CONSOLE_DIR=console/dist`; it is served at
`http://<admin listener>/console/`.

**Back up the master key.** It seals access-key secrets and, with the local
key provider, the KEKs: encrypted objects are unreadable without it. With
Vault, back up the Transit key instead; with AWS or Google Cloud KMS, never
delete (or schedule deletion of) the key or its older versions.

## Repository layout

```text
crates/
  storage-core       domain model, invariants, ports, services, listing, governor
  storage-checksum   S3 checksums and hashing helpers
  storage-engine     local file-system blob store (staging, fsync, atomic rename, verify)
  storage-metadata   SQLite metadata store (WAL, single writer, migrations)
  storage-auth       SigV4, aws-chunked decoding, sealed secrets, policies
  storage-s3         S3 API handlers and XML
  storage-api        gateway: data/admin routers, connection handling, metrics
  storage-jtp        JTP resources (intents, manifests, delivery, graph, delta, uploads)
  storage-media      sandboxed Media Engine (libvips, FFmpeg)
  storage-kms        key providers for encryption at rest (local keyring, Vault Transit, AWS KMS, GCP KMS)
  storage-cache      Smart Cache (L1 memory, L2 disk)
  storage-backends   S3-compatible client for external backends
  storage-cluster    placement, cluster, replication, self-healing, migrations
  storage-telemetry  OpenTelemetry tracing (OTLP export, trace context propagation)
services/
  storage-server     configuration, recovery, maintenance, `jafari-storage` binary
tests/s3-compatibility  end-to-end tests with the official AWS SDK for Rust
sdks/    rust  js  python  go  kotlin  swift, shared CDC vectors, e2e harness
console/ web console (React, TypeScript, Vite, TanStack)
config/  deployments/  docs/
```

## Testing

```bash
cargo test --workspace        # unit + integration (starts in-process servers)
cargo clippy --workspace --all-targets
```

The suite includes the official AWS SigV4 test vectors, metadata invariant
tests (reference counts, versioning, GC safety), engine crash and corruption
tests, and an end-to-end S3 suite through `aws-sdk-s3`. That suite covers
streaming checksums, presigned URLs, multipart, versioning, recovery after
simulated crashes, concurrent writers, GC and on-disk corruption detection.

## Documentation

* [ARCHITECTURE.md](ARCHITECTURE.md) — design, write protocol, recovery, data model
* [docs/api/s3-compatibility.md](docs/api/s3-compatibility.md) — S3 compatibility table
* [docs/protocols/JTP-SPEC.md](docs/protocols/JTP-SPEC.md) — Jafari Transfer Protocol (draft)
* [ROADMAP.md](ROADMAP.md) · [SECURITY.md](SECURITY.md) · [DEVELOPMENT.md](DEVELOPMENT.md) · [CONTRIBUTING.md](CONTRIBUTING.md) · [CHANGELOG.md](CHANGELOG.md)

## License

Apache License 2.0 © 2026 Mehman Jafari. See [LICENSE](LICENSE) and
[NOTICE](NOTICE).
