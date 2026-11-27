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

## Where things live

| Change | Crate |
|---|---|
| New domain rule or invariant | `storage-core` (with a unit test) |
| New persistent field or table | `storage-metadata/migrations/sqlite/NNNN_*.sql` + `MetadataStore` method |
| Physical I/O behaviour | `storage-engine` |
| New S3 operation | `storage-s3/src/request.rs` (routing) + `handlers/*` + core service |
| Admin/health/metrics endpoint | `storage-api` |
| Config key | `storage-server/src/config.rs` + `config/default.toml` |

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

## Manual testing with Python

```python
import boto3
from botocore.config import Config
s3 = boto3.client("s3", endpoint_url="http://127.0.0.1:9000", region_name="us-east-1",
                  aws_access_key_id="…", aws_secret_access_key="…",
                  config=Config(signature_version="s3v4", s3={"addressing_style": "path"}))
s3.create_bucket(Bucket="dev")
```

Useful while debugging: `RUST_LOG=debug,sqlx=warn` (SigV4 mismatches log
the canonical request at debug level), `curl -s localhost:9001/metrics`, and
`curl -s -H "Authorization: Bearer $JAFARI_ADMIN__TOKEN" localhost:9001/admin/v1/info`.
