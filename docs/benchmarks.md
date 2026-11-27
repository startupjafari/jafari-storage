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
