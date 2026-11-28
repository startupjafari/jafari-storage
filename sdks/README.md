# Jafari Storage SDKs

Client SDKs for what S3 cannot express — delta transfer, resumable uploads,
media manifests, adaptive delivery URLs and prefetch budgets (see
[JTP-SPEC](../docs/protocols/JTP-SPEC.md)). For plain object access any S3
SDK works; these SDKs include a minimal S3 client for convenience.

| SDK | Directory | Runtime |
|---|---|---|
| Rust | [rust](rust/) (`jafari-sdk`) | Tokio, `reqwest` |
| JavaScript | [js](js/) (`@jafari/storage`) | browsers, Node 18+ |
| Python | [python](python/) (`jafari-storage`) | Python 3.9+ |
| Go | [go](go/) | Go 1.22+ |
| Kotlin | [kotlin](kotlin/) | JVM 21 |
| Swift | [swift](swift/) (`JafariStorage`) | Swift 5.9+, Apple platforms and Linux |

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
