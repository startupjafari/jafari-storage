# Jafari Storage SDKs

Client SDKs for what S3 cannot express — delta transfer, resumable uploads,
media manifests, adaptive delivery URLs, prefetch budgets, search and
object health passports (see
[JTP-SPEC](../docs/protocols/JTP-SPEC.md)). For plain object access any S3
SDK works; these SDKs include a minimal S3 client for convenience.

| SDK | Directory | Runtime |
|---|---|---|
| Rust | [rust](rust/) (crates.io `jafari-sdk`) | Tokio, `reqwest` |
| JavaScript | [js](js/) (npm `@startupjafari/storage`) | browsers, Node 18+ |
| Python | [python](python/) (PyPI `jafari-storage`) | Python 3.9+ |
| Go | [go](go/) (`github.com/startupjafari/jafari-storage/sdks/go`) | Go 1.22+ |
| Kotlin | [kotlin](kotlin/) (Maven `io.github.startupjafari:jafari-storage`) | JVM 21 |
| Swift | [swift](swift/) (SwiftPM product `JafariStorage`) | Swift 5.9+, Apple platforms and Linux |

The packages are ready for their registries but not published yet: the
first release of each needs the owner's registry credentials (see
[Releasing](#releasing)).

All SDKs share:

* **JTP FastCDC v1** chunking. Boundaries are identical in every language,
  checked against [cdc-vectors.json](cdc-vectors.json) (regenerate with
  `cargo test -p jafari-sdk -- --ignored write_vectors`), so content
  uploaded from one SDK deduplicates against another.
* **SigV4** request and presigned-URL signing, checked against the AWS
  reference example.
* **End-to-end tests** against a live node, skipped unless
  `JAFARI_ENDPOINT`, `JAFARI_ACCESS_KEY` and `JAFARI_SECRET_KEY` are set:

```bash
eval "$(sdks/e2e-server.sh start)"   # builds and starts a throwaway node on :9400
(cd sdks/js && npm test)
(cd sdks/python && python -m unittest discover -s tests)
(cd sdks/go && go test ./...)
(cd sdks/kotlin && gradle test)
(cd sdks/swift && swift test)
cargo test -p jafari-sdk
sdks/e2e-server.sh stop
```

## Operations at a glance

| Operation | What it does |
|---|---|
| `uploadDelta` | chunk locally, ask which chunks the server lacks, upload only those (in parallel), commit; retries if a chunk expired before the commit |
| `downloadDelta` | fetch the chunk manifest, reuse chunks from a local older copy, fetch the rest (BLAKE3-verified) |
| `resumable` / `resume` | resumable upload sessions; `upload(data)` sends only the parts the server has not received |
| `manifest` | media manifest (renditions, placeholders, status) |
| `deliveryUrl` | presigned adaptive-delivery URL (width, DPR, formats, variant, versionId) for `<img src>` |
| `prefetchBudget` | bytes per minute and concurrency the node welcomes now |
| `search` / `searchPage` / `searchAll` | full-text (`text`, alias `keyword`), semantic or hybrid search over the buckets the caller may list; `searchPage` returns the `next` cursor (pass it as `after`), `searchAll` follows it (up to 200 results) |
| `objectHealth` | health passport of an object: status (`healthy`, `unverified`, `degraded`, `damaged`), last verification, checksum verdict, copies by kind, zone and jurisdiction |

## Releasing

Each SDK is versioned on its own and released by pushing a tag; the
[SDK release workflow](../.github/workflows/sdk-release.yml) checks that the
tag matches the manifest version, runs the unit tests, packs (with
`LICENSE` and `NOTICE`), and publishes. Pull requests that touch `sdks/`
and manual runs execute everything except the publishing step.

| SDK | Bump the version in | Tag | Registry | Credentials (repository secrets) |
|---|---|---|---|---|
| Rust | `sdks/rust/Cargo.toml` | `sdk-rust-vX.Y.Z` | crates.io | `CARGO_REGISTRY_TOKEN` (crates.io API token, scope `publish-update`, crate `jafari-sdk`) |
| JavaScript | `sdks/js/package.json` | `sdk-js-vX.Y.Z` | npm | none with npm trusted publishing (package settings → trusted publisher: this repository, workflow `sdk-release.yml`); otherwise `NPM_TOKEN` (granular token with publish rights). Published with provenance. |
| Python | `sdks/python/pyproject.toml` | `sdk-python-vX.Y.Z` | PyPI | none: PyPI trusted publishing (pending publisher for project `jafari-storage`: owner `startupjafari`, repository `jafari-storage`, workflow `sdk-release.yml`) |
| Kotlin | `VERSION_NAME` in `sdks/kotlin/gradle.properties` | `sdk-kotlin-vX.Y.Z` | Maven Central (Central Portal) | `MAVEN_CENTRAL_USERNAME`, `MAVEN_CENTRAL_PASSWORD` (Central Portal user token), `SIGNING_KEY` (ASCII-armoured GPG private key), `SIGNING_KEY_PASSWORD`; the namespace `io.github.startupjafari` must be verified on central.sonatype.com and the public key published to a key server |
| Go | nothing (the tag is the version) | `sdks/go/vX.Y.Z` | Go module proxy | none — the workflow tests the tagged module and asks proxy.golang.org to index it |
| Swift | nothing (the tag is the version) | the repository release tag `vX.Y.Z` | Swift Package Manager | none — SwiftPM reads the root `Package.swift` at plain semver tags, so Swift releases follow the repository's releases; the workflow builds it |

Steps for one release (JavaScript as the example):

```bash
# 1. bump the version (sdks/js/package.json), note it in CHANGELOG.md, merge to main
# 2. once CI is green on that commit (it runs the end-to-end suites):
git tag -a sdk-js-v0.2.0 -m "JavaScript SDK 0.2.0"
git push origin sdk-js-v0.2.0
```

Local dry runs, as the workflow runs them:

```bash
cargo publish -p jafari-sdk --dry-run --allow-dirty
(cd sdks/js && npm pack --dry-run && npm publish --dry-run)
(cd sdks/python && python -m build && twine check --strict dist/*)
(cd sdks/kotlin && gradle publishToMavenLocal)    # unsigned without SIGNING_KEY
(cd sdks/go && go vet ./... && go test ./...)
swift build                                        # root manifest, as SwiftPM consumers see it
```

Before the first release: reserve the names (`jafari-sdk` on crates.io,
the `@startupjafari` scope on npm (the organization exists), `jafari-storage` on
PyPI, the Maven namespace), create the secrets or trusted publishers above,
and optionally protect the tags with a rule so only maintainers can push
`sdk-*` tags.
