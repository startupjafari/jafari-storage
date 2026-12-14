# Development

## Toolchain

* Rust **1.100.0** (pinned in `rust-toolchain.toml`; rustup installs it
  automatically), edition 2024.
* A C compiler (bundled SQLite and BLAKE3 SIMD are built from source).
* Linux, macOS, or Windows via WSL2.

## Everyday commands

```bash
cargo build                                 # default member: storage-server
cargo run -- --config config/development.toml init
cargo run -- --config config/development.toml serve

cargo test --workspace                      # all tests
cargo test -p storage-metadata              # one crate
cargo test -p s3-compatibility-tests --test s3_api versioning   # one e2e test
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all
./scripts/check.sh build                    # compact compiler diagnostics
```

The end-to-end tests start in-process servers on ephemeral ports with
temporary data directories, so they need no external services and run in
parallel. The first build of `aws-sdk-s3` takes a couple of minutes.

The Vault tests run only against a real Vault with Transit enabled:

```bash
docker run -d --name jafari-vault -p 18200:8200 -e VAULT_DEV_ROOT_TOKEN_ID=dev-root-token hashicorp/vault
docker exec -e VAULT_ADDR=http://127.0.0.1:8200 -e VAULT_TOKEN=dev-root-token jafari-vault vault secrets enable transit
JAFARI_TEST_VAULT_ADDR=http://127.0.0.1:18200 JAFARI_TEST_VAULT_TOKEN=dev-root-token cargo test --workspace
```

The AWS KMS and Google Cloud KMS providers are tested against in-process
emulations of their APIs (and of STS, the container endpoint, IMDSv2, the
OAuth token endpoint and the metadata server), so `cargo test -p
storage-kms` needs nothing else. The AWS provider is also tested against
LocalStack (provider unit test and the end-to-end test in `at_rest.rs`) when
`JAFARI_TEST_AWS_KMS_ENDPOINT` is set:

```bash
docker run -d --name jafari-localstack -p 14566:4566 -e SERVICES=kms localstack/localstack:4.9
JAFARI_TEST_AWS_KMS_ENDPOINT=http://127.0.0.1:14566 cargo test -p storage-kms against_localstack
JAFARI_TEST_AWS_KMS_ENDPOINT=http://127.0.0.1:14566 cargo test -p s3-compatibility-tests --test at_rest aws_kms
```

### PostgreSQL and clusters

The metadata invariant tests, the whole S3 suite and the multi-node cluster
tests also run against PostgreSQL when `JAFARI_TEST_POSTGRES_URL` points at
a server where the user may create databases (each test node gets a fresh
database):

```bash
docker run -d --name jafari-pg -e POSTGRES_PASSWORD=jafari -p 15432:5432 postgres:17
JAFARI_TEST_POSTGRES_URL=postgres://postgres:jafari@127.0.0.1:15432/postgres cargo test --workspace
```

`crates/storage-cluster/tests/cluster.rs` exercises replication,
self-healing, failover and draining with three in-process nodes and needs
no PostgreSQL. `crates/storage-cluster/tests/erasure.rs` does the same for
erasure coding (`ec:4+2` over eight nodes in four zones: degraded and
range reads, corrupt shards, repair, draining, write quorum) on SQLite,
and again on PostgreSQL when `JAFARI_TEST_POSTGRES_URL` is set.
`crates/storage-cluster/tests/transcode.rs` changes durability policies
under existing blobs (replicas ⇄ `ec:4+2`, `ec:4+2` → `ec:6+3`, shared
blobs, small blobs), with a shard target failing, a crash before the
switch (`TranscodeOptions::stop_before_switch`), a restart and a node
loss in between, on both backends the same way.

### Console

```bash
cd console && npm ci
JAFARI_ADMIN_URL=http://127.0.0.1:9001 npm run dev   # proxies /admin to a running node
npm run lint && npm test && npm run build           # dist/ is what the server serves
npm run format                                       # prettier, StudentHub's settings
```

To sign in with a username and password locally, let the node create the
first admin account (bound to the built-in `admin` role) on start-up; it
is created only while no admin account exists:

```bash
JAFARI_BOOTSTRAP__ADMIN_USERNAME=admin JAFARI_BOOTSTRAP__ADMIN_PASSWORD='dev password 123' \
  cargo run -- --config config/development.toml serve
# or, any time (password from stdin or a prompt):
echo 'another password 1' | cargo run -- --config config/development.toml admin-user create ops --role viewer
cargo run -- --config config/development.toml admin-user list
```

Argon2id is slow when unoptimized, so `argon2` and `blake2` are built with
`opt-level = 3` in the dev profile.

The console is built from StudentHub's design system and components; read
[console/README.md](console/README.md) ("Design system" and "Layout")
before adding a screen.

### SDKs

`sdks/e2e-server.sh start` builds the server, starts a throwaway node on
port 9400 and prints the `JAFARI_*` variables the SDK end-to-end tests
need; `stop` removes it. Each SDK's unit tests (CDC vectors, SigV4) run
without it. See [sdks/README.md](sdks/README.md) for the per-language
commands; when changing the chunker, regenerate `sdks/cdc-vectors.json`
with `cargo test -p jafari-sdk -- --ignored write_vectors` and run every
SDK's tests.

### Helm chart and Kubernetes manifests

`deployments/helm/jafari-storage` is the Helm chart,
`deployments/kubernetes` a plain kustomize base for one node. With
[helm](https://helm.sh) (3.x or 4.x) and
[kubeconform](https://github.com/yannh/kubeconform) on `PATH` (plus
`kubectl` or `kustomize` for the plain manifests):

```bash
scripts/helm-check.sh                       # what CI runs (job "helm")
helm lint --strict deployments/helm/jafari-storage -f deployments/helm/jafari-storage/ci/cluster-values.yaml
helm template storage deployments/helm/jafari-storage -f deployments/helm/jafari-storage/ci/tracing-values.yaml \
  -s templates/configmap.yaml               # inspect the rendered config.toml
```

`scripts/helm-check.sh` lints and renders the defaults and every
`deployments/helm/jafari-storage/ci/*-values.yaml`, validates the output
with `kubeconform -strict` (the ServiceMonitor against the CRDs catalog),
checks that invalid combinations (replicaCount > 1 without clustering,
clustering without PostgreSQL, ...) fail with their message, and validates
`kubectl kustomize deployments/kubernetes`. The chart renders `config.toml`
from `values.config`, whose keys mirror `config/default.toml`: when you add,
rename or remove a config key, check the chart's `values.yaml`,
`values.schema.json` and the managed/secret key lists in
`templates/_helpers.tpl` (the server rejects unknown keys).

`scripts/kind-smoke.sh` installs the chart into a real cluster: it builds
the image from `deployments/docker/Dockerfile`, creates a
[kind](https://kind.sigs.k8s.io) cluster (control plane + two workers),
and runs a standalone release (restricted Pod Security Standard, `helm
test`, AWS CLI smoke with multipart and presigned URLs through a
port-forward, `/health/ready`, `/metrics`, an upgrade that must keep the
generated secrets and the master key, uninstall + reinstall on the kept
Secret and PVC) and a three-pod cluster release on an in-cluster
PostgreSQL (NetworkPolicy with restricted egress, cross-pod reads, a
deleted pod rejoining, reads and writes with one kind node paused). It
needs docker, kind, kubectl, helm, curl and openssl, takes about 5 minutes
plus the image build, and deletes the cluster at the end:

```bash
scripts/kind-smoke.sh                                         # build + test
SKIP_BUILD=1 IMAGE=jafari-storage:dev KEEP=1 scripts/kind-smoke.sh  # reuse an image, keep the cluster
```

The `Kind` workflow runs it on demand (`workflow_dispatch`).

## Running locally: deploy.sh

`./deploy.sh` at the repository root is the single entry point for the local
stand, the demo data and the server deployment (`./deploy.sh help`). It
follows the contract shared by the Jafari projects: the same commands,
`DEPLOY_*` settings, output and exit codes (0 success, 1 failure or something
not running, 2 wrong call or not applicable).

```bash
./deploy.sh doctor             # tools, versions, free ports
./deploy.sh up                 # build, start the stand, seed it on the first start
./deploy.sh status             # what runs, URLs, every credential (exit 1 if something is down)
./deploy.sh logs               # follow primary, archive and OIDC logs (logs primary|c1|seed ...)
./deploy.sh down               # stop everything this script started; data stays
./deploy.sh reset --yes        # down + delete all local data
```

| Command | What it does |
|---|---|
| `help`, `doctor`, `config` | commands and components; tools and ports; effective settings (secrets hidden) |
| `up [stand\|cluster]` | build (unless `DEPLOY_SKIP_BUILD=1`) and start; default `stand` |
| `down [component]` | stop what the script started (pid files, labelled containers); default everything |
| `restart [component]` | down + up; default `stand` |
| `status` | lines `name state address`, credentials; exit 1 if something is not running |
| `logs [name] [--no-follow]` | `stand` (default), `cluster`, `primary`, `archive`, `oidc`, `c1`..`c3`, `seed` |
| `reset [component] [--yes]` | down + delete local data (asks without `--yes`) |
| `build`, `test` | release binary + console; what CI runs (fmt, clippy, tests, console, `scripts/helm-check.sh` when helm and kubeconform are installed) |
| `switch <ref>` / `switch -` | refuses with local changes; down, `git switch`, build, start again what ran; `-` goes back (refs in `.deploy/state`) |
| `seed [component] [--force]` | load the demo data of `seed.json` (safe to repeat; `--force` repeats one-off steps) |
| `unseed [component] [--yes]` | remove exactly what `seed` created |
| `server <action> [--host H]` | the Compose deployment on a server over ssh (below) |
| `cli <node> <args>` | a CLI command with a node's settings, e.g. `cli primary verify`, `cli primary config`, `cli c1 usage` |

Settings: the defaults are at the top of `deploy.sh`; `deploy.env`
(git-ignored, template `deploy.env.example`) overrides them, `DEPLOY_*`
environment variables override both. All local state lives in
`DEPLOY_STATE_DIR` (default `.deploy/`): `pids/`, `logs/`, `data/` (node
data), `seed/`, `state`. Docker containers and volumes are named
`jafari-storage-<DEPLOY_NAME>-…` and labelled, so a second stand with another
`DEPLOY_NAME`, state directory and ports runs next to the first:

```bash
DEPLOY_NAME=b DEPLOY_STATE_DIR=/tmp/stand-b DEPLOY_PORT_S3=9600 DEPLOY_PORT_CONSOLE=9601 \
  DEPLOY_PORT_ARCHIVE_S3=9700 DEPLOY_PORT_ARCHIVE_CONSOLE=9701 DEPLOY_PORT_OIDC=8190 ./deploy.sh up
```

### Components

Everything listens on 127.0.0.1 with fixed, public development credentials.

| Component | What | Ports (settings) |
|---|---|---|
| `stand` (default) | **primary**: encryption (local KEKs), `GLACIER` and `DEEP_ARCHIVE` on the archive node, `DEEP_ARCHIVE` restore-required, SSO and STS, short maintenance intervals | S3/JTP `9000`, console `http://127.0.0.1:9001/console/` (`DEPLOY_PORT_S3`, `DEPLOY_PORT_CONSOLE`) |
| | **archive**: a second node, registered by the seed as Portable Objects backend `archive` (jurisdiction `eu-archive`) | `9300`, `9301` (`DEPLOY_PORT_ARCHIVE_*`) |
| | **oidc**: mock OpenID Connect provider (`ghcr.io/navikt/mock-oauth2-server` in Docker); `DEPLOY_OIDC=0` skips it | `http://127.0.0.1:8090/jafari` (`DEPLOY_PORT_OIDC`) |
| `cluster` | three nodes on PostgreSQL (container `jafari-storage-<name>-pg`, created by the script): zones a/b/c, replicas 2, write quorum 2, `STANDARD_IA` as `ec:2+1` | S3 `9400/9410/9420`, consoles `9401/9411/9421`, internal `9402/9412/9422` (`DEPLOY_PORT_CLUSTER`); PostgreSQL `15433` (`DEPLOY_PORT_PG`) |

Port 9400 is also the SDK end-to-end server's (`sdks/e2e-server.sh`); run
one at a time or move the cluster with `DEPLOY_PORT_CLUSTER`.

Console sign-in: `admin` / `jafari-admin-2026` or the admin token
`dev-admin-token-change-me`. "Mock SSO (dev)" accepts any username; the login
form's claims field picks the groups, e.g. `{"groups":["jafari-auditors"]}`
(without claims: `jafari-admins` → admin).

STS with a token from the mock (client credentials carry `aud` `jafari-sts`
and group `jafari-ci`, which may assume `read-only` and `media-editor`):

```bash
TOKEN=$(curl -s http://127.0.0.1:8090/jafari/token -d grant_type=client_credentials \
  -d client_id=ci -d client_secret=ci | jq -r .access_token)
curl "http://127.0.0.1:9000/?Action=AssumeRoleWithWebIdentity&Version=2011-06-15&RoleArn=media-editor&RoleSessionName=me&WebIdentityToken=$TOKEN"
```

### Demo data: seed.json

All demo data is described in one file, [seed.json](seed.json), and nothing
else: `content` lists the files to generate (documents, invoices, reports,
logs, SQL dumps, archives, images and a video through ffmpeg, a deliberately
corrupt avatar) and `steps` what to create through the public APIs (S3 and
JTP, the admin API). Binary content is generated from parameters on every
fresh seed and never committed. The data belongs to an invented provider,
Vellmora Cloud Ltd., and its invented customers: names are made up, e-mail
uses `*.example`/`*.test`, phones come from fictional ranges, IP addresses
from the documentation networks, tax and contract numbers are `TEST-…`.

`./deploy.sh up` seeds the stand on its first start (`DEPLOY_SEED=0` skips
it); `./deploy.sh seed` does it at any time and is safe to repeat: settings
are re-applied, one-off steps (uploads, the KEK rotation, the migration) run
once. It needs docker (`amazon/aws-cli`), curl, jq, python3, ffmpeg and node.
The stand gets seven buckets (versioning on/suspended/off, CORS, bucket
policies with Allow and Deny, lifecycle rules, quotas, a residency rule),
about 320 objects over two years of dates (invoices with paid, unpaid,
overdue and void states and a credit note, contracts, meeting notes and
reports in English and Russian for search, images and a video with intents,
versions and a delete marker, an empty object, Cyrillic and space-laden keys,
a 64 MiB multipart object, UploadPartCopy, an unfinished upload, a resumable
session left open, `STANDARD_IA`, `GLACIER` and `DEEP_ARCHIVE` objects with
one restore), access keys of every role (one scoped, one disabled), console
users, custom roles and bindings, intent policies, object relations, delta
and resumable uploads, a KEK rotation, a copy migration to the archive node
and one refused by residency, lifecycle, reindex, reconciliation and scrub
runs, cache traffic, denied requests and an STS session. `./deploy.sh seed
cluster` puts fleet telemetry, erasure-coded scan archives and photos on the
cluster and reads them through every node.

Everything seed creates is recorded in `.deploy/seed/<component>/` (the
ledger of buckets, keys, users, roles, bindings, the backend, STS sessions,
the tenant quota, and the list of every object it wrote).
`./deploy.sh unseed [component]` removes exactly that: the seeded objects
with all their versions, then the bucket, keys, users, roles, bindings, the
backend registration, the STS sessions; the tenant quota and intent policies
go back to what was in force before. Data created by hand stays: a seeded
bucket that also holds objects someone put there by hand loses only the
seeded objects and settings and is kept. What the server keeps by design:
the audit log, job and migration history, the KEK rotation and intent policy
versions. `reset` still deletes everything. The seeded credentials are in
`./deploy.sh status` and `.deploy/seed/<component>/credentials.txt`.

### Server

`./deploy.sh server` drives the Compose deployment
(`deployments/compose/docker-compose.yml`, image
`ghcr.io/startupjafari/jafari-storage:<version>`, data in the volume
`jafari-data`) on a host over ssh. The host comes from `--host` or
`DEPLOY_HOST`; no server command runs without one. The server needs docker
with the compose plugin, the ssh user in the docker group.

```bash
cp .env.example .env                                 # real secrets; copied once as ~/jafari-storage/.env
./deploy.sh server install --host deploy@storage.example
./deploy.sh server status  --host deploy@storage.example
./deploy.sh server update 0.2.0 --host deploy@storage.example   # backup first, then pull and recreate
./deploy.sh server backup  --host deploy@storage.example        # jafari-storage backup, copied to .deploy/backups/
./deploy.sh server logs | down ...                              # down keeps the volume
./deploy.sh server install --host deploy@storage.example --dry-run   # print the remote commands only
```

`update` takes a metadata backup (`jafari-storage backup`, consistent while
running) before it pulls; the previous compose file stays next to the new one.

## Where things live

| Change | Crate |
|---|---|
| New domain rule or invariant | `storage-core` (with a unit test) |
| New persistent field or table | `storage-metadata/migrations/sqlite/NNNN_*.sql` + `MetadataStore` method |
| Physical I/O behaviour | `storage-engine` |
| New S3 operation | `storage-s3/src/request.rs` (routing) + `handlers/*` + core service |
| Admin/health/metrics endpoint | `storage-api` |
| Config key | `storage-server/src/config.rs` + `config/default.toml` |
| Blob format, compression, encryption | `storage-engine/src/framed.rs` (format), `storage-kms` (key providers) |
| JTP resource | `storage-jtp` (handler) + `storage-api` (route) + JTP-SPEC + SDKs |
| Metadata table or query | both `storage-metadata/migrations/{sqlite,postgres}/NNNN_*.sql` and both implementations, tested on both |
| Placement, cluster, backends | `storage-cluster` (+ `storage-backends`, `storage-cache`) |
| Admin endpoint used by the console | `storage-api/src/admin*.rs` + `console/src` |
| Permission of a new admin route or S3 action (RBAC) | `required()` in `storage-api/src/admin_auth.rs`, the vocabulary in `storage-auth/src/rbac.rs` (and the built-in roles in a new migration if they should grant it) |
| Tracing: exporter, propagation, span attributes | `storage-telemetry` (+ `storage-api/src/trace.rs` for request spans) |

Migrations are append-only: never edit a migration that has been released.

## Conventions

* No `unsafe` (`unsafe_code = "forbid"` workspace-wide).
* Errors are domain errors (`StorageError`). Protocol crates map them to wire
  codes, and internal details never leak to clients.
* Every mutation in the metadata store is one transaction behind a
  domain-level method.
* No unbounded queries: every listing is cursor-paginated and indexed.
* Bodies are streams. Never collect an object body into memory (only
  size-capped XML/JSON control documents are).
* Do not implement cryptographic primitives. Use RustCrypto, rustls and BLAKE3.
* Never log secrets, tokens, query strings or object contents.

## Releasing

1. Bump `version` in `[workspace.package]` (`Cargo.toml`), the `VERSION` default
   in `deployments/docker/Dockerfile` and the image tag in
   `deployments/compose/docker-compose.yml`, `appVersion` (and `version`) in
   `deployments/helm/jafari-storage/Chart.yaml` and the image tags in
   `deployments/kubernetes/`; move the `[Unreleased]` notes in
   `CHANGELOG.md` under the new version with the date.
2. Run what CI runs: `cargo fmt --all --check`,
   `cargo clippy --workspace --all-targets --locked -- -D warnings`,
   `cargo test --workspace --locked`.
3. Commit `chore(release): x.y.z`, tag `vx.y.z` (annotated), push both.
4. Artifacts: `cargo build --release --locked -p storage-server` and pack
   `jafari-storage` with `README.md`, `LICENSE`, `NOTICE`, `CHANGELOG.md`, `config/` and
   `deployments/systemd/` into `jafari-storage-x.y.z-x86_64-unknown-linux-gnu.tar.gz`
   (plus `SHA256SUMS`); attach them to the GitHub release.
5. Image: `docker build -f deployments/docker/Dockerfile --build-arg VERSION=x.y.z
   -t ghcr.io/startupjafari/jafari-storage:x.y.z -t ghcr.io/startupjafari/jafari-storage:latest .`,
   then `docker push` both tags (needs `docker login ghcr.io` with a token that has
   `write:packages`).

### SDK releases

The SDKs are released separately from the server, one tag per SDK
(`sdk-rust-vX.Y.Z`, `sdk-js-vX.Y.Z`, `sdk-python-vX.Y.Z`,
`sdk-kotlin-vX.Y.Z`, `sdks/go/vX.Y.Z`); `.github/workflows/sdk-release.yml`
verifies, tests, packs and publishes. The Swift SDK follows the server's
`vX.Y.Z` tags (SwiftPM reads the root `Package.swift`). The registry
credentials the owner must create — `CARGO_REGISTRY_TOKEN`, npm and PyPI
trusted publishers (or `NPM_TOKEN`), `MAVEN_CENTRAL_USERNAME`,
`MAVEN_CENTRAL_PASSWORD`, `SIGNING_KEY`, `SIGNING_KEY_PASSWORD` — and the
local dry runs are listed in [sdks/README.md](sdks/README.md#releasing).

## Fuzzing

Fuzz targets live in `fuzz/` (their own workspace, built with nightly and
libFuzzer via [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz)). They
feed untrusted bytes through the same parsers a request takes:

| Target | Covers |
|---|---|
| `sigv4_parse` | `Authorization` header and presigned query parsing, canonical request + verification |
| `aws_chunked` | `aws-chunked` decoding (unsigned, signed, trailers) with arbitrary read splits |
| `xml_bodies` | every XML request document, plus CORS/lifecycle conversion and validation |
| `request_headers` | routing (`Target::from_request`: path and virtual-hosted style via `Host`, `Operation::identify`), ranges, copy-source ranges, conditional and metadata headers |
| `bucket_policy` | bucket policy parsing and evaluation |
| `post_policy` | browser POST policy decoding, conditions and signature fields |
| `sts_request` | STS `AssumeRoleWithWebIdentity` form decoding, parameter validation and `RoleArn` parsing |

```bash
rustup toolchain install nightly --profile minimal
cargo install cargo-fuzz --locked
cd fuzz
cargo +nightly fuzz run xml_bodies -- -max_total_time=300
cargo +nightly fuzz run aws_chunked -- -max_total_time=300 -jobs=4
```

Seed inputs are committed as `fuzz/corpus/<target>/seed-*`; discovered
inputs and crash `artifacts/` stay local. Reproduce a crash with
`cargo +nightly fuzz run <target> artifacts/<target>/crash-…` and add the
input as a regular unit test once fixed. The parsers' internal entry points
are exposed only with `storage-s3`'s `fuzzing` feature. CI runs every target
briefly on each push.

## Benchmarks

Micro-benchmarks use [criterion](https://github.com/bheisler/criterion.rs):

```bash
cargo bench -p storage-checksum --bench checksums   # BLAKE3, MD5, SHA-256, CRC throughput
cargo bench -p storage-auth --bench auth            # SigV4 verify, aws-chunked decode, policy evaluation
cargo bench -p storage-engine --bench blobs         # blob write (strict/relaxed) and verified read
cargo bench -p storage-metadata --bench metadata    # put path, group commit vs one fsync per upload
cargo bench -p storage-metadata --bench ann         # semantic search: exact vs HNSW at 10k/100k vectors
```

The CDC profile harness compares chunking profiles on generated corpora
(dedup of a second version, chunk counts, chunking speed):

```bash
benchmarks/cdc/make-corpora.sh /tmp/corpora
cargo run --release -p jafari-sdk --example cdc_profiles -- /tmp/corpora
```

Load tests use [k6](https://k6.io) against a fresh release build (k6 runs
from the `grafana/k6` image when it is not installed):

```bash
scripts/bench-k6.sh                          # upload, download, multipart, mixed
DURATION=60s VUS=64 SIZE_KB=256 scripts/bench-k6.sh upload
```

Reference results and the machine they come from are in
[docs/benchmarks.md](docs/benchmarks.md). Compare numbers only on the same
machine; WSL2 and laptop disks distort fsync-bound results.

## Manual testing with Python

```python
import boto3
from botocore.config import Config
s3 = boto3.client("s3", endpoint_url="http://127.0.0.1:9000", region_name="us-east-1",
                  aws_access_key_id="…", aws_secret_access_key="…",
                  config=Config(signature_version="s3v4", s3={"addressing_style": "path"}))
s3.create_bucket(Bucket="dev")
```

Tracing: a throwaway Jaeger accepts OTLP on both transports and shows the
spans (UI on http://127.0.0.1:16686):

```bash
docker run -d --rm --name jafari-jaeger -p 4317:4317 -p 4318:4318 -p 16686:16686 jaegertracing/all-in-one:1.62.0
JAFARI_TELEMETRY__ENABLED=true JAFARI_TELEMETRY__ENDPOINT=http://127.0.0.1:4318 \
  cargo run -- --config config/development.toml serve     # or PROTOCOL=grpc with :4317
```

Span assertions in tests use `opentelemetry_sdk`'s `InMemorySpanExporter`
with `storage_telemetry::Telemetry::from_provider` (see
`crates/storage-api/src/trace.rs`).

Useful while debugging: `RUST_LOG=debug,sqlx=warn` (SigV4 mismatches log
the canonical request at debug level), `curl -s localhost:9001/metrics`, and
`curl -s -H "Authorization: Bearer $JAFARI_ADMIN__TOKEN" localhost:9001/admin/v1/info`.
