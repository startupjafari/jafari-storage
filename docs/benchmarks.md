# Benchmarks

Reference numbers for Jafari Storage 0.1.x (Stage 2). They are meant for
spotting regressions on the same machine, not as absolute claims.

**Machine:** Intel Core i7-12700H laptop, WSL2 (4 vCPU, 11 GiB RAM),
Ubuntu 24.04, ext4 on the WSL virtual disk. fsync on WSL2 goes through a
virtual disk on the Windows host, so `strict` durability numbers are much
lower and noisier here than on a Linux server with an NVMe drive. For the
load tests, k6 and the server share the same 4 vCPUs.

Reproduce:

```bash
cargo bench -p storage-checksum --bench checksums -- --warm-up-time 1 --measurement-time 4
cargo bench -p storage-auth     --bench auth      -- --warm-up-time 1 --measurement-time 4
cargo bench -p storage-engine   --bench blobs     -- --warm-up-time 1 --measurement-time 4
cargo bench -p storage-metadata --bench metadata  -- --warm-up-time 1 --measurement-time 4
DURATION=20s scripts/bench-k6.sh
```

## Micro-benchmarks (criterion, median)

### Hashing (4 MiB buffer)

| Algorithm | Throughput | Used for |
|---|---|---|
| BLAKE3 | 3.9 GiB/s | every write; verify-on-read; scrubbing |
| MD5 | 616 MiB/s | every write (S3 ETag) |
| SHA-256 | 1.8 GiB/s | signed payloads (`x-amz-content-sha256`) |
| SHA-1 | 1.6 GiB/s | `x-amz-checksum-sha1` |
| CRC32 / CRC32C / CRC64NVME | 51 / 29 / 29 GiB/s | `x-amz-checksum-*` |

MD5 is the slowest hash on the write path and caps single-stream upload
throughput at about 600 MiB/s per core. It is required for S3 ETags.

### Authentication and authorization

| Operation | Time |
|---|---|
| SigV4 header parse + verify | 4.8 µs |
| `aws-chunked` decode with chunk signatures (4 MiB in 64 KiB chunks) | 4.0 ms (990 MiB/s) |
| Bucket policy evaluation (allow + deny with IP/referer conditions) | 0.68 µs |
| Bucket policy parse | 2.1 µs |

### Blob store

| Operation | strict | relaxed |
|---|---|---|
| Write 64 KiB (stage + place) | 11.1 ms | 1.1 ms |
| Write 4 MiB | 34 ms (116 MiB/s) | 39 ms (104 MiB/s, noisy) |
| Write 32 MiB | 123 ms (261 MiB/s) | 138 ms (233 MiB/s, noisy) |

| Read 32 MiB | Throughput |
|---|---|
| plain | 1.8 GiB/s |
| with BLAKE3 verification (default) | 1.3 GiB/s |

Small strict writes are bound by fsync latency: three syncs per blob (file,
staging and shard directories). Relaxed writes of large blobs vary a lot
between runs because WSL2 flushes the page cache in bursts.

### Metadata (SQLite)

| Operation | Time |
|---|---|
| Journal + commit one object, `synchronous=FULL` | 6.4 ms |
| Journal + commit one object, `synchronous=NORMAL` | 1.6 ms |
| 64 concurrent journal inserts, one transaction each | 147 ms (436/s) |
| 64 concurrent journal inserts, group commit (batch 64) | 11.7 ms (5 459/s) |

Group commit makes concurrent upload journaling **12.5× faster** in strict
mode: one fsync acknowledges the whole batch.

### Semantic search: exact versus HNSW (`search.ann`)

```bash
cargo bench -p storage-metadata --bench ann -- ann-memory --warm-up-time 1 --measurement-time 3
cargo bench -p storage-metadata --bench ann -- ann-sqlite --warm-up-time 1 --measurement-time 5
```

384-dimension vectors from the built-in hashing embedder over synthetic
documents on 200 topics, queried with a few topic words; 40 candidates per
query (what a 20-result query asks for), default graph parameters (M 16,
`ef_construction` 200, `ef_search` 128). Measured while seven other build
jobs shared the 4 vCPUs (2026-11-28), so absolute times are inflated and
noisy; compare within a row.

| Vectors | Exact, in memory | HNSW, in memory | Exact via SQLite | HNSW via SQLite (`VectorIndexes`) |
|---|---|---|---|---|
| 10 000 | 1.48 ms | 0.48 ms | 105 ms | 2.9 ms |
| 100 000 | 41 ms | 1.14 ms | 1.86 s | 18.6 ms |

| Vectors | recall@10, ef 64 | ef 128 (default) | ef 256 | Graph build | Graph memory |
|---|---|---|---|---|---|
| 10 000 | 0.954 | 0.983 | 0.996 | 5 s | 16 MiB |
| 100 000 | 0.904 | 0.962 | 0.994 | 162 s (single thread, contended) | 162 MiB |

"Via SQLite" is the whole semantic step: exact search reads every
candidate vector from the metadata store and scores it (by default it
stops at the 20 000 most recent, so above that it is also lossy); the graph
reads and re-scores only the ~40 rows it proposes. At 100 000 vectors the
graph answers **~100× faster** with recall@10 of 0.96 (raise
`search.ann.ef_search` to 256 for 0.99 at about twice the graph time).
Graphs are built in the background at start-up and when a tenant crosses
the threshold; queries stay exact meanwhile.

## Load tests (k6, 20 s each, strict durability)

| Scenario | Load | Rate | Throughput | p50 | p95 | Errors |
|---|---|---|---|---|---|---|
| `upload` | 16 VUs, 1 MiB PUTs | 106 PUT/s | 106 MiB/s in | 138 ms | 239 ms | 0 |
| `download` | 32 VUs, 1 MiB GETs over 64 objects | 1 120 GET/s | 1.1 GiB/s out | 24 ms | 40 ms | 0 |
| `multipart` | 4 VUs, 4 × 5 MiB parts + complete | 8.6 uploads/s | 172 MiB/s in | 68 ms | 214 ms | 0 |
| `mixed` | 32 VUs, 64 KiB objects: 70% GET, 20% PUT, 5% LIST, 5% DELETE | 410 req/s | — | 2.4 ms | 267 ms | 0 |

Reads stay fast under load (BLAKE3 verification included). Write latency is
dominated by fsync on this virtual disk; the `mixed` p95 is the PUT share of
the mix. On server hardware with a power-loss-protected NVMe drive, expect
strict-mode write latencies an order of magnitude lower.

## Delta transfer: tuning the CDC profile (JTP FastCDC v1)

There is no production traffic yet, so the profile was checked on
**representative corpora generated locally** — pairs of files a client
uploads twice, the second time with delta transfer:

```bash
benchmarks/cdc/make-corpora.sh /tmp/corpora            # python3, git, ffmpeg
cargo run --release -p jafari-sdk --example cdc_profiles -- /tmp/corpora
```

| Corpus | Size | Second version |
|---|---|---|
| `text-edits` | 16 MiB Markdown-like text | 20 insertions, deletions and overwrites (1 B–2 KiB) at random offsets |
| `log-append` | 32 MiB log | 2 MiB of lines appended |
| `random-edits` | 64 MiB random | 10 insertions/deletions/overwrites |
| `sqlite-pages` | 66 MiB SQLite database (4 KiB pages) | 100 rows updated, 100 inserted, 50 deleted |
| `source-tar` | 2.4 MiB tar of this repository (`git archive 94ff684`) | tar of `fe7fad4` |
| `video-metadata` | 54 MiB H.264/AAC MP4 (FFmpeg) | title/comment changed, stream copy |
| `video-faststart` | same | same edit, `moov` moved to the front (`+faststart`) |
| `photo-exif` | 10.5 MiB 24-megapixel JPEG | 2 KB header segment inserted (as metadata editors do) |

For every profile the harness chunks both versions; v2 chunks whose BLAKE3
occurs in v1 are reused, the rest is uploaded. **Transfer** counts the
uploaded bytes plus 180 B of manifest per chunk (`chunks/query` and
`delta/commit`) and 1 KiB of HTTP/SigV4 overhead per uploaded chunk. v1 is
computed with the SDK's chunker; the other profiles use the same algorithm
with other sizes and FastCDC normalization levels (`nl`; v1 is nl 1).

### Transfer for the second version (% of a full upload; lower is better)

| Corpus | fixed 1 MiB | 64K/256K/1M | 128K/512K/2M | **v1 256K/1M/4M** | 256K/1M/4M nl 0 | 256K/1M/4M nl 2 | 512K/2M/8M |
|---|---:|---:|---:|---:|---:|---:|---:|
| `text-edits` | 100.1 | 37.5 | 63.2 | **79.9** | 84.8 | 85.6 | 93.9 |
| `log-append` | 5.9 | 6.2 | 6.4 | **6.4** | 6.4 | 8.1 | 10.5 |
| `random-edits` | 97.0 | 4.8 | 10.0 | **18.6** | 16.1 | 17.9 | 24.1 |
| `sqlite-pages` | 100.1 | 81.1 | 95.4 | **99.6** | 99.6 | 100.1 | 100.0 |
| `source-tar` | 100.1 | 100.4 | 100.2 | **100.1** | 100.1 | 100.1 | 100.1 |
| `video-metadata` | 0.8 | 0.5 | 1.0 | **1.0** | 1.0 | 1.7 | 1.0 |
| `video-faststart` | 100.1 | 1.0 | 1.5 | **1.5** | 1.5 | 2.2 | 5.9 |
| `photo-exif` | 100.1 | 0.8 | 3.9 | **8.1** | 3.9 | 8.2 | 8.1 |

### All corpora together (360 MiB of second versions)

| Profile | Chunks | Mean chunk | Reused | Transfer | Chunking (boundaries only) |
|---|---:|---:|---:|---:|---:|
| fixed 1 MiB | 307 | 1010 KiB | 29.1 % | 71.0 % | — |
| 64K/256K/1M | 984 | 315 KiB | 77.3 % | 22.8 % | 1.7 GiB/s |
| 128K/512K/2M | 496 | 625 KiB | 71.4 % | 28.7 % | 1.7 GiB/s |
| **v1 256K/1M/4M** | **248** | **1250 KiB** | **67.6 %** | **32.4 %** | **1.3 GiB/s** |
| 256K/1M/4M nl 0 | 276 | 1123 KiB | 68.0 % | 32.0 % | 1.5 GiB/s |
| 256K/1M/4M nl 2 | 267 | 1161 KiB | 66.9 % | 33.1 % | 1.8 GiB/s |
| 128K/1M/4M nl 2 | 274 | 1131 KiB | 66.9 % | 33.1 % | 1.7 GiB/s |
| 512K/2M/8M | 141 | 2199 KiB | 64.3 % | 35.7 % | 1.8 GiB/s |

Chunking speeds were measured single-threaded on the 64 MiB file while
other builds shared the CPU; they vary by ±30 % between runs and all are
far above network speeds (BLAKE3 hashing of the chunks runs at ~3 GiB/s).

### Findings

* **Content-defined chunking is what matters.** Fixed blocks lose
  everything after the first insertion (`video-faststart`, `photo-exif`,
  `random-edits`); every CDC profile keeps 92–99 % of those files.
* **Media and append-only files are insensitive to the profile**: metadata
  edits, `moov` relocation, header segments and appended logs reuse 92–99 %
  with v1 — the remaining cost is one or two chunks around the edit.
* **Scattered small edits favour smaller chunks.** Each edit costs about
  one mean chunk, so 64K/256K/1M sends 2–4× less for edited text and
  random data, and is the only profile that reuses anything of a SQLite
  file with a few hundred page updates (19 %; v1 0.5 %). Database files
  with scattered page writes are a poor fit for 1 MiB-scale CDC at any of
  these sizes.
* **Regenerated archives do not deduplicate** with any profile: `git
  archive` stamps every 512-byte tar header with the commit time, so every
  chunk of a changed tree differs (compressed archives behave the same).
* **Normalization level 1 is the right choice**: level 0 is within noise
  (more chunk-size variance), level 2 is slightly worse everywhere; a
  smaller minimum (128K with nl 2) changes nothing because the strict mask
  rarely cuts before 256 KiB anyway.
* **Costs of smaller chunks**: 4× the chunks for 64K/256K/1M — 4× the
  `chunks/query`/`delta/commit` entries, PUT requests, blob and segment
  rows per version — and, with the 10 000-chunk limit per commit, a
  largest delta-transferable object of ~3 GiB instead of ~12 GiB.

### Decision

**JTP FastCDC v1 (256 KiB / 1 MiB / 4 MiB, normalization level 1) stays
as is.** It is confirmed for the workloads delta transfer mostly serves —
media with metadata changes, re-muxed video, appended logs, large binaries
with local edits (82–99 % reused) — and its normalization level is the
best of those tried. Changing v1 would break chunk compatibility with the
six SDKs and the conformance vectors, and no profile wins everywhere.

The one substantial gain is for frequently edited documents and databases:
a profile of **64 KiB / 256 KiB / 1 MiB (nl 1)** would cut their transfer
by 2–4×, at 4× the chunk count. That is a candidate for a future
*negotiated* profile (`chunking.profiles: ["jtp-fastcdc-v1",
"jtp-fastcdc-v2-small"]` in capabilities, chosen per upload by content
type or size), not a replacement. It was not implemented now: the gain is
concentrated in workloads not yet measured in production, every SDK and
the vectors would need a second profile, chunks of the two profiles never
deduplicate against each other, and the 10 000-chunk limit would have to
grow for large objects. Revisit with production upload statistics
(content types, sizes, edit patterns): the server exports them, see
below.

### Re-checking the profile with production statistics

The server measures what delta transfer actually achieves, per commit
(`POST /jtp/v1/delta/commit`), so the decision above can be re-checked on
real traffic without logging object contents or names. Labels are
bounded: `family` is a coarse class of the commit's `Content-Type`
(`text`, `document`, `image`, `video`, `audio`, `archive`, `database`,
`other`), `update` is `true` when the key already had a current version
(a re-upload, where reuse is expected) and `false` for new keys.

| Metric | Meaning |
|---|---|
| `jafari_delta_commits_total{family,update}` | delta commits |
| `jafari_delta_bytes_total{kind,family,update}` | bytes of committed objects; `kind="reused"`: chunks the tenant already had (referenced before the commit, or repeated within the object), `kind="uploaded"`: chunks uploaded for this commit |
| `jafari_delta_commit_chunks_total{kind,family,update}` | the same in chunks (mean chunk size = bytes / chunks) |
| `jafari_delta_reuse_ratio{family,update}` | histogram of each commit's reused share of its bytes (buckets 0, 0.05, 0.1, 0.25, 0.5, 0.75, 0.9, 0.95, 0.99, 1) |
| `jafari_delta_object_bytes{family}` | histogram of committed object sizes (64 KiB … 64 GiB, ×4 steps) |

"Uploaded" counts chunks that nothing referenced at commit time; a chunk
left over from an abandoned upload within the GC grace period counts as
uploaded too, so the transfer share is slightly overstated, never
understated. The HTTP and manifest overhead of the harness is not
included.

Queries (over 30 days; use the same window everywhere):

```promql
# Transfer of re-uploads per family (the harness's "Transfer" column, % of a full upload)
sum by (family) (increase(jafari_delta_bytes_total{kind="uploaded",update="true"}[30d]))
  / sum by (family) (increase(jafari_delta_bytes_total{update="true"}[30d]))

# Where the uploaded bytes of re-uploads go (share per family)
sum by (family) (increase(jafari_delta_bytes_total{kind="uploaded",update="true"}[30d]))
  / ignoring(family) group_left
  sum(increase(jafari_delta_bytes_total{kind="uploaded",update="true"}[30d]))

# Median and 10th percentile reuse of re-uploads per family
histogram_quantile(0.5, sum by (family, le) (increase(jafari_delta_reuse_ratio_bucket{update="true"}[30d])))
histogram_quantile(0.1, sum by (family, le) (increase(jafari_delta_reuse_ratio_bucket{update="true"}[30d])))

# Object sizes per family (p95), against the 10 000-chunk limit of a smaller profile
histogram_quantile(0.95, sum by (family, le) (increase(jafari_delta_object_bytes_bucket[30d])))

# Mean chunk size actually seen (v1 aims at ~1 MiB)
sum(increase(jafari_delta_bytes_total[30d])) / sum(increase(jafari_delta_commit_chunks_total[30d]))
```

What would justify the negotiated `jtp-fastcdc-v2-small` profile
(64 KiB / 256 KiB / 1 MiB) — all of these, sustained over a month of
traffic with at least a few thousand re-uploads:

1. **The families it helps carry the cost.** `text`, `document` and
   `database` together account for **≥ 25 %** of the uploaded bytes of
   re-uploads (second query). Below that, a 2–4× gain on them saves less
   than ~15 % of delta upload traffic, which does not pay for a second
   profile in six SDKs and the conformance vectors.
2. **v1 falls short on them.** Their transfer share for re-uploads stays
   **above ~30 %** (first query) and their median reuse ratio **below
   0.7**: small scattered edits, the pattern where the corpora showed
   v1 transferring 80–100 % and the small profile 38–81 % (`text-edits`,
   `sqlite-pages`). A median reuse
   above 0.9 means the edits are appends or local, and v1 is already
   right.
3. **Their objects fit the smaller chunks.** Their p95 object size is
   **below ~2.5 GiB**, so a 256 KiB average stays within 10 000 chunks per
   commit (otherwise the limit has to grow first).

If `image`, `video`, `audio` or `archive` dominate, or re-uploads already
reuse ≥ 90 % in the families above, v1 stays. Before switching, replay a
sample of the affected content types through
`benchmarks/cdc/` (`cdc_profiles`) to confirm the gain on real files.
