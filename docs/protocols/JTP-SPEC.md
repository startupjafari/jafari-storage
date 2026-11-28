# Jafari Transfer Protocol (JTP) — specification

**Status:** draft, protocol version `1.0`. Implemented: capabilities,
health, intents, media manifests, adaptive delivery, the object graph,
delta transfer, resumable uploads, prefetch budgets, search and object
health passports (§3–§13). The resources in §14 are normative intent for
upcoming releases and may change before this document is marked *stable*.

## 1. Purpose and scope

JTP covers what the S3 API cannot express: resumable and delta uploads,
intent-driven storage policies, adaptive delivery, media manifests, object
relations and health. It **complements** S3 and never replaces it: every object
stored through JTP stays readable, byte for byte, through S3 `GetObject`.

JTP does not define its own transport or cryptography:

* transport is HTTPS (HTTP/1.1 and HTTP/2); HTTP/3 is an optional extension,
  advertised through capabilities only after it has been measured to help;
* authentication reuses AWS SigV4 with service name `jtp` (planned) so that
  existing access keys work unchanged;
* integrity uses BLAKE3 (content addressing) and SHA-256 where required.

## 2. Conventions

* Base path: `/jtp/v1`. The major version is part of the path; minor versions
  are negotiated through `protocolVersion`.
* Control messages are JSON (`application/json`, UTF-8, camelCase fields).
* Object bytes are raw binary streams (`application/octet-stream`).
* Partial reads use standard HTTP `Range`.
* Standard HTTP status codes; errors use the body below.
* Every response will carry `x-request-id`, and mutating requests will
  accept `Idempotency-Key` (both planned).

### 2.1 Error body

```json
{
  "error": {
    "code": "NotFound",
    "message": "unknown JTP endpoint; see /jtp/v1/capabilities",
    "requestId": "8D759CE1ED75453F",
    "retryable": false
  }
}
```

Error codes are stable identifiers; messages are for humans and may change.
Version 0.1.0 returns `code` and `message` only; `requestId` and `retryable`
are added together with the first mutating JTP resource.

## 3. Capability negotiation — implemented

`GET /jtp/v1/capabilities` (no authentication required)

```json
{
  "protocol": "jtp",
  "protocolVersion": "1.0",
  "server": { "product": "Jafari Storage", "version": "0.1.0", "mode": "standalone", "region": "us-east-1" },
  "features": {
    "s3": true,
    "resumableUpload": true,
    "deltaTransfer": true,
    "adaptiveDelivery": true,
    "intentPolicies": true,
    "intentMetadata": true,
    "objectGraph": true,
    "mediaManifest": true,
    "semanticSearch": true,
    "objectHealth": true,
    "http3": false
  },
  "chunking": { "algorithm": "jtp-fastcdc-v1", "hash": "blake3", "minSize": 262144, "avgSize": 1048576, "maxSize": 4194304 },
  "prefetch": true,
  "search": { "modes": ["text", "semantic", "hybrid"], "embedder": "hashing-384", "maxLimit": 100, "maxResults": 200 },
  "cache": { "etag": true, "immutableVariants": true, "immutableChunks": true },
  "limits": { "maxObjectSize": 5497558138880, "maxPartSize": 5368709120, "minPartSize": 5242880, "maxParts": 10000 }
}
```

Rules:

1. A feature is reported `true` only when it is implemented **and** covered by
   the conformance tests.
2. Clients must ignore unknown fields and treat a missing feature as `false`.
3. When a feature is unavailable, SDKs fall back to the closest S3 operation
   (e.g. resumable upload → S3 multipart upload).

`GET /jtp/v1/health` — liveness of the data plane (`{"status":"ok"}`).

## 4. Intents — implemented (`intentPolicies: true`)

A write may carry `x-jafari-intent: <name>` on the S3 API (PutObject,
CreateMultipartUpload, CopyObject with replaced metadata). The name must
match `[a-z0-9-]{1,64}`; it is persisted with the version, returned on reads
and included in the `ObjectCreated` outbox event.

The **policy in force** for an intent is the tenant's latest stored version,
or the built-in default (version `0`) for the reserved names: `avatar`,
`social-feed`, `story`, `video`, `audio`, `voice-message`, `document`,
`confidential`, `backup`, `archive`, `chat-attachment`,
`application-assets`, `software-release`, `raw`. An unknown name without a
stored policy is metadata only.

```json
{
  "description": "Product photos",
  "accept": { "contentTypes": ["image/*"], "maxBytes": 20971520 },
  "image": {
    "variants": [
      { "name": "card", "width": 300, "height": 200, "fit": "cover", "format": "webp", "quality": 80 },
      { "name": "w1080", "width": 1080, "fit": "inside", "format": "avif" }
    ],
    "placeholders": true
  },
  "video": { "poster": true, "variants": [{ "name": "720p", "height": 720, "format": "mp4" }] },
  "expireAfterDays": 30,
  "cacheControl": "public, max-age=31536000, immutable",
  "noDerivatives": false
}
```

* **At write time** the `accept` rules admit or refuse the write
  (`400 InvalidRequest` for a content type, `400 EntityTooLarge` for size;
  a streamed body is cut at `maxBytes`).
* **After commit** the policy compiles into idempotent jobs: `media`
  (probe, placeholders, then the renditions for the media kind),
  `image:<name>`, `poster`, `video:<name>`, `expire`. Image variants apply to
  stills and to video posters. Images are never upscaled; videos are bound
  by height and never upscaled.
* Bounds: ≤ 16 variants, dimensions ≤ 8192, video height 144–2160, formats
  `webp`, `avif`, `jpeg`, `png` / `mp4` (H.264 + AAC), `webm` (VP9 + Opus).
  `poster` and `original` are reserved names.
* `expireAfterDays` deletes the object that many days after the write if
  that version is still the latest.
* `noDerivatives` (e.g. `confidential`) forbids any rendition or
  placeholder.

| Endpoint | Purpose |
|---|---|
| `GET /jtp/v1/intents` | registry of the caller's tenant: every intent with the policy in force |
| `GET /jtp/v1/intents/{name}` | `current` and all `versions` (newest first, built-in last) |

Policies are written by operators (`PUT /admin/v1/intents/{name}`, audited
as `intent.policy.put`). Intent can never widen access: authorization is
evaluated before any intent policy.

## 5. Media manifests — implemented (`mediaManifest: true`)

`GET /jtp/v1/manifests/{bucket}/{key}?versionId=` (`s3:GetObject`, or
`s3:GetObjectVersion` with `versionId`):

```json
{
  "bucket": "users", "key": "u/42.jpg", "versionId": "null", "etag": "…", "size": 482113,
  "contentType": "image/jpeg", "intent": "avatar", "policyVersion": 0,
  "status": "ready",
  "media": { "kind": "image", "width": 1200, "height": 900,
             "placeholder": { "blurhash": "LKO2?U%2Tw=w]~RBVZRi};RPxuwH", "thumbhash": "1QcSHQRnh493V4dIh4eXh1h4kJUI" } },
  "variants": [
    { "name": "s128", "contentType": "image/webp", "format": "webp", "width": 128, "height": 128,
      "size": 4210, "etag": "…", "ready": true, "url": "/jtp/v1/delivery/users/u/42.jpg?versionId=null&variant=s128" }
  ],
  "originalUrl": "/jtp/v1/delivery/users/u/42.jpg?versionId=null&variant=original",
  "srcset": "/jtp/v1/delivery/…&variant=s64 64w, …",
  "cacheControl": "public, max-age=31536000, immutable"
}
```

`status`: `none` (no media policy), `processing` (jobs queued or running),
`ready`, `partial` (some job failed for good; what is listed exists).
Variants the policy still owes are listed with `ready: false` and estimated
dimensions once the media kind is known.

## 6. Adaptive delivery — implemented (`adaptiveDelivery: true`)

`GET /jtp/v1/delivery/{bucket}/{key}` (`s3:GetObject`) streams the best
rendition for the client — the original or one of the **policy-defined**
variants (bounded profiles; arbitrary transformations are never accepted).

| Input | Source |
|---|---|
| target width / height (CSS px) | `w`, `h`, or `Sec-CH-Width` / `Width` |
| device pixel ratio | `dpr`, or `Sec-CH-DPR` / `DPR` (1–4) |
| formats | `Accept`, plus `formats=avif,webp,webm` |
| byte budget | `maxBytes`; `Save-Data: on` (150 KiB); `Downlink` or `ECT` × `latencyMs` |
| kind | `kind=image` (stills, or a video's poster renditions) / `video` |
| explicit choice | `variant=<name>` or `variant=original` |

Scoring prefers the smallest rendition at least as large as the target
(downscaling a little beats upscaling), AVIF over WebP over JPEG/PNG when
accepted, and stays within the byte budget; the original is always a valid
fallback. `explain=true` returns the scored candidates as JSON instead of
the bytes. Responses carry `ETag` (of the rendition), `Cache-Control` from
the policy, `Vary: Accept, Save-Data, DPR, …`, `x-jafari-variant` and
`x-jafari-version-id`; `If-None-Match` and single `Range` requests work.

**Instant Media.** When the best choice is owed by the policy but not
rendered yet — including before the object was even probed — delivery runs
that job inline, bounded by `jobs.instant_timeout_ms` (5 s) and only while
the adaptive governor has room for derived work; otherwise it serves the
best rendition that exists. The other renditions stay queued.

Delivery URLs work with presigned SigV4 queries (for `<img src>`), or
unsigned where a bucket policy allows public reads.

## 7. Authentication of resources

Every resource below authenticates exactly like S3: a SigV4 `Authorization`
header or presigned query (credential scope service `s3`), or no signature
at all — then the request is anonymous and only passes where a bucket policy
allows `Principal: "*"`. Authorization uses the S3 action named for each
endpoint, with the caller's role, bucket scope and the bucket policy, so JTP
can never grant more than S3. Failed authentications count towards the same
per-address block. Responses carry `x-request-id`; errors use §2.1 with
`requestId` and `retryable`.

## 8. Object graph — implemented (`objectGraph: true`)

Typed, directed edges `source --relation--> target` between objects of one
tenant, addressed by bucket and key.

| Relation | Meaning | Acyclic | Deleting the target |
|---|---|---|---|
| `derived_from`, `thumbnail_of`, `variant_of`, `part_of`, `attachment_of` | the source depends on the target | yes | deletes the source too |
| `references` | the source points at the target | no | blocks the plan (unless `force`) |
| `related_to` | informational | no | removes the edge |

| Endpoint | Action | Purpose |
|---|---|---|
| `GET /jtp/v1/relations/{bucket}/{key}?direction=out\|in&relation=&after=&limit=` | `s3:GetObject` | one hop, paginated (`next`) |
| `PUT /jtp/v1/relations/{bucket}/{key}` `{"relation","target":{"bucket","key"},"metadata"?}` | `s3:PutObject` on source, `s3:GetObject` on target | add an edge (idempotent) |
| `DELETE /jtp/v1/relations/{bucket}/{key}?relation=&targetBucket=&targetKey=` | `s3:PutObject` | remove an edge |
| `GET /jtp/v1/graph/{bucket}/{key}?direction=both&relations=a,b&depth=3&maxNodes=200` | `s3:GetObject` | bounded traversal: `nodes` (with `depth`, `exists`), `edges`, `truncated`, `redacted` |
| `GET /jtp/v1/delete-plan/{bucket}/{key}` | `s3:GetObject` | dry run: `delete` (dependents first), `edgesRemoved`, `blockedBy`, `truncated` |
| `POST /jtp/v1/delete-plan/{bucket}/{key}?force=` | `s3:DeleteObject` on every object | re-plan and execute; `409 DeletePlanBlocked` when blocked or truncated |

Bounds: depth ≤ 8, nodes ≤ 1000, 1000 outgoing edges per object, metadata
≤ 4 KiB (JSON object). Both objects must exist when an edge is added; adding
a dependency edge that would close a cycle answers `400`. Traversals omit
objects the caller may not read (`redacted: true`). Edges whose source
object no longer exists are pruned hourly; edges to a deleted target stay
(the node shows `exists: false`), so orphans can be found.

## 9. Delta transfer — implemented (`deltaTransfer: true`)

Clients split content into **content-defined chunks** (§9.1) and address
each chunk by its BLAKE3 hash. An edit only changes the chunks around it, so
re-uploading or re-downloading a changed file moves only the changed
chunks. The tenant's stored blobs are the chunk registry: chunks shared by
many objects or versions are stored once and reference-counted.

| Endpoint | Action | Purpose |
|---|---|---|
| `POST /jtp/v1/chunks/query` `{"bucket","key","chunks":[{"hash","size"}]}` | `s3:PutObject` | → `{"missing":[i…],"missingBytes","total"}` — indices the tenant lacks |
| `PUT /jtp/v1/chunks/{hash}?bucket=&key=` (raw bytes) | `s3:PutObject` | store one chunk → `{"hash","outcome":"stored"\|"existing"}` |
| `POST /jtp/v1/delta/commit` `{"bucket","key","chunks":[…],"contentType"?,"cacheControl"?,"contentDisposition"?,"metadata"?,"intent"?,"tags"?}` | `s3:PutObject` | create a version from chunks, in order → `{"key","versionId"?,"etag","size","chunks"}` |
| `GET /jtp/v1/delta/{bucket}/{key}?versionId=` | `s3:GetObject` (`…Version`) | chunk manifest `{"bucket","key","versionId","etag","size","chunks":[{"hash","size","offset"}]}` |
| `GET /jtp/v1/chunks/{hash}?bucket=&key=&versionId=` | `s3:GetObject` (`…Version`) | one chunk **of that object version**, `Cache-Control: private, immutable` |

Rules:

1. Hashes are 64 lowercase hex characters; chunks are 1 byte to 16 MiB; at
   most 10 000 chunks per query or commit.
2. The server hashes every uploaded byte and refuses a chunk whose content
   does not match `{hash}` (`400 BadDigest`). Declared sizes are checked.
3. A freshly uploaded chunk survives garbage collection for the GC grace
   period without references — long enough to commit. A commit referring to
   a chunk the tenant lacks (or that expired) answers `400 InvalidPart`;
   clients query, upload and commit again.
4. The version's ETag is `md5(raw BLAKE3 of each chunk, concatenated)-N`;
   the object stays readable through S3 `GetObject` byte for byte.
5. Chunk existence is only revealed inside the caller's tenant, and chunks
   are only served through an object version the caller may read.
6. Versions in a storage class that requires a restore (S3 RestoreObject,
   `[restore] required_classes`) serve their manifest but no chunks until
   they are restored: `403 InvalidObjectState`, as S3 `GetObject` answers.

### 9.1 JTP FastCDC v1

Every SDK must produce identical boundaries (so chunks deduplicate across
clients); `sdks/cdc-vectors.json` holds conformance vectors.

* **SplitMix64**: `s += 0x9E3779B97F4A7C15; z = s; z = (z ^ z>>30) ·
  0xBF58476D1CE4E5B9; z = (z ^ z>>27) · 0x94D049BB133111EB; return z ^ z>>31`
  (64-bit wrapping).
* **Gear table**: 256 successive SplitMix64 outputs from seed
  `0x4A61666172694344` ("JafariCD").
* For each chunk starting at offset `o` with `n` bytes remaining: if
  `n ≤ min` the chunk is the rest. Otherwise `bits = log2(avg)`,
  `mask_s` = the top `bits + 1` bits set, `mask_l` = the top `bits − 1`
  bits set; `h = 0`; for `i` from `min` while `i < min(n, max)`:
  `h = (h << 1) + GEAR[data[o+i]]` (wrapping); cut after byte `i` when
  `h & mask == 0`, with `mask_s` while `i < avg` and `mask_l` after. With no
  cut the chunk is `min(n, max)` bytes.
* Profile: `min 256 KiB, avg 1 MiB, max 4 MiB` (advertised under
  `chunking`); `avg` is a power of two and `min < avg < max`.
  The profile and normalization level (one bit either side of `bits`)
  were checked against smaller, larger and differently normalized
  profiles on representative corpora; see `docs/benchmarks.md` (delta
  transfer) for the results and when a second, negotiated profile would
  pay off. Servers export the reuse each commit achieves (Prometheus,
  per coarse content-type family) so the profile can be re-checked on
  production traffic; the metrics and decision thresholds are in the same
  document.
* Vector data: the little-endian bytes of successive SplitMix64 outputs
  from the case seed, truncated to the case length.

## 10. Resumable uploads — implemented (`resumableUpload: true`)

A session over a multipart upload that any client can resume by id; parts
may be any size (no 5 MiB minimum), the recommended size is returned.

| Endpoint | Action | Purpose |
|---|---|---|
| `POST /jtp/v1/uploads` `{"bucket","key", …write attributes as §9}` | `s3:PutObject` | → `{"uploadId","bucket","key","partSize":8388608,"maxParts","initiated"}` |
| `PUT /jtp/v1/uploads/{id}/parts/{n}` (raw bytes) | `s3:PutObject` | → `{"partNumber","etag"}`; re-sending a part replaces it |
| `GET /jtp/v1/uploads/{id}` | `s3:PutObject` | → `{"uploadId","bucket","key","received","parts":[{"partNumber","size","etag"}]}` |
| `POST /jtp/v1/uploads/{id}/complete` `{"parts"?:[n…]}` | `s3:PutObject` | assemble (default: every received part, in order) → `{"key","etag","size","versionId"}` |
| `DELETE /jtp/v1/uploads/{id}` | `s3:AbortMultipartUpload` | abort (`204`) |

To resume: `GET` the session, upload the parts not listed, complete.
Abandoned sessions expire with the multipart retention.

## 11. Prefetch budgets and caching — implemented (`prefetch: true`)

`GET /jtp/v1/prefetch` (authenticated) tells clients how much speculative
work the node welcomes right now, from the adaptive governor's mode:

| Mode | `bytesPerMinute` | `concurrency` |
|---|---|---|
| performance | 64 MiB | 4 |
| balanced | 32 MiB | 2 |
| protection | 4 MiB | 1 |
| critical, recovery | 0 | 0 |

```json
{ "mode": "balanced", "bytesPerMinute": 33554432, "concurrency": 2, "ttlSeconds": 30,
  "cache": { "etag": true, "immutableVariants": true, "immutableChunks": true } }
```

Delivery and manifest responses also carry
`x-jafari-prefetch: bytes-per-minute=…, concurrency=…, mode=…`, so clients
follow the load without polling. Clients must stop prefetching at a zero
budget and never let prefetch delay a user-initiated request (the
JavaScript SDK's `PrefetchScheduler` implements this).

Cache negotiation: manifests carry an `ETag` and answer `If-None-Match`
with `304`; delivery URLs addressed by `versionId` (or `variant` plus
`versionId`) are `immutable`; chunks are immutable by construction.

## 12. Search — implemented (`semanticSearch: true`)

`GET /jtp/v1/search?q=&bucket=&prefix=&type=&intent=&mode=&limit=&after=`
(authenticated callers only; the capability `search` object lists the
modes the node offers and its bounds).

| Parameter | Meaning |
|---|---|
| `q` | words (≤ 512 bytes; at most 16 terms are used; no words → no results) |
| `bucket` | one bucket (`s3:ListBucket` on it, else `403`) — default: every bucket of the caller's tenant it may list |
| `prefix`, `type`, `intent` | key prefix, content-type prefix (`image/`), exact intent (each ≤ 1024 bytes) |
| `mode` | `text` (full-text; `keyword` is an alias), `semantic` (embeddings), `hybrid` (both, fused) — default `hybrid` when the node has an embedder, else `text` |
| `limit` | results per page, 1–100 (default 20; larger values are clamped) |
| `after` | the `next` cursor of the previous page |

```json
{ "query": "budget", "mode": "hybrid", "next": "20.5f1c0e7a9b3d2c41", "results": [
  { "bucket": "work", "key": "notes/q3.md", "versionId": "…", "contentType": "text/markdown",
    "intent": null, "size": 812, "lastModified": "2026-11-27T10:00:00Z",
    "score": 0.032, "snippet": "Marketing [budget] for the third quarter" } ] }
```

| Field | Meaning |
|---|---|
| `query`, `mode` | the query as received and the mode used (`keyword` reports `text`) |
| `results[]` | `bucket`, `key`, `versionId`, `contentType`, `intent`, `size`, `lastModified`, `score` (higher is better; comparable only within one response's mode), `snippet` (may be `null`) |
| `next` | cursor of the next page, `null` on the last one |

**Pagination.** The ranking is deterministic (ties are broken by bucket
and key), so pages of one query join up into exactly the list a single
larger request returns while the index does not change. The cursor is
opaque: it encodes the position in the ranking and a fingerprint of `q`,
`mode`, `bucket`, `prefix`, `type` and `intent`; sending it with any other
query answers `400 InvalidArgument`. It carries no authority — every page
re-checks access. Results past position `maxResults` (200) are not
reachable; refine the query instead. The index is eventually consistent,
so a write between two pages can shift results by a position.

Errors: `400 InvalidArgument` (oversized `q` or filter, unknown `mode`,
foreign or malformed `after`, `semantic` on a node without an embedder),
`403 AccessDenied` (anonymous caller, or an explicit `bucket` the caller
may not list), `404 NoSuchBucket`, `501 NotImplemented` (search disabled).

* The index holds the **latest version of every key**: the key as words,
  user metadata, tags, and the text of text-like objects (plain text,
  Markdown, CSV, JSON, XML, HTML without markup, YAML, source code) up to
  `search.max_content_bytes`. It follows writes, overwrites and deletes
  through the outbox (eventually consistent, typically within a second).
* `text`: every term must match as a word prefix; ranked by BM25 (SQLite
  FTS5) or `ts_rank_cd` (PostgreSQL), key words weigh more than content.
  Matches in `snippet` are wrapped in `[` `]` (render as text, never HTML).
* `semantic`: cosine similarity of embeddings — the built-in `hashing`
  embedder (words and character trigrams; tolerant of typos and word
  forms, no model download) or a local model server (`search.embedder =
  "http"`).
  When the searched buckets hold at least `search.ann.threshold` vectors
  (default 10 000), candidates come from an approximate nearest-neighbour
  (HNSW) index instead of a full scan: the same filters and authorization
  apply, scores are still exact cosine similarities, and the ranking
  matches exact search with recall@10 ≥ 0.95.
* `hybrid`: reciprocal rank fusion (k = 60) of both lists.
* Results only come from buckets the caller may list, so search never
  reveals keys that a listing would not.

## 13. Object health passports — implemented (`objectHealth: true`)

`GET /jtp/v1/health/{bucket}/{key}?versionId=` (`s3:GetObject`, or
`s3:GetObjectVersion` with `versionId`) — the integrity record of one
object version, from the scrubber's verdicts and the placement registry.
It answers for damaged objects too (that is when it matters); a delete
marker answers `404 NoSuchKey` as for `GetObject`.

```json
{
  "bucket": "work", "key": "notes/q3.md", "versionId": "null", "etag": "…",
  "size": 812, "lastModified": "2026-11-27T10:00:00Z",
  "status": "healthy", "readable": true, "quarantined": false,
  "lastVerified": "2026-11-27T10:00:00.120Z",
  "checksum": { "algorithm": "blake3", "status": "ok" },
  "segments": { "total": 1, "healthy": 1, "unverified": 0, "corrupted": 0, "missing": 0 },
  "copies": {
    "minimum": 2, "maximum": 2, "damaged": 0,
    "placements": [
      { "kind": "node", "zone": "zone-a", "jurisdiction": "eu", "segments": 1, "damaged": 0,
        "lastVerified": "2026-11-27T10:00:00.120Z" },
      { "kind": "backend", "zone": null, "jurisdiction": "eu", "segments": 1, "damaged": 0,
        "lastVerified": null }
    ]
  }
}
```

| Field | Meaning |
|---|---|
| `status` | `healthy` (every segment verified, no damaged copy) · `unverified` (readable; some segment predates health tracking and was never read back) · `degraded` (readable; a copy failed verification and self-healing replaces it) · `damaged` (a segment failed verification or is missing — the object is not served until repaired) |
| `readable` | `false` exactly when `status` is `damaged` |
| `quarantined` | some bytes failed their digest and were moved aside as evidence |
| `lastVerified` | oldest end-to-end verification of any segment — on write (every byte is hashed on the way in) or by the scrubber; `null` while some segment was never verified, and for empty objects |
| `checksum` | digest the segments are verified against, and its verdict: `ok`, `unverified`, `mismatch`, `missing` |
| `segments` | the version's physical segments by verdict; identical segments (deduplicated chunks) count once |
| `copies.minimum` / `maximum` | fewest good copies any segment has / most copies any segment has (`0` when the node records no copies) |
| `copies.damaged` | copies marked damaged across all placements |
| `copies.placements[]` | one entry per storage location (at most 64): `kind` (`node` of this cluster or external `backend`), `zone` (failure domain, nodes only), `jurisdiction` (residency label), `segments` held there, `damaged` copies there, `lastVerified` in place (`null` while some copy there was never verified in place) |

Rules:

1. A passport never reveals node ids or URLs, backend names, endpoints or
   buckets, blob ids or file paths; placements are described by kind,
   zone and jurisdiction only.
2. The cost is constant per request (aggregated in the metadata store),
   whatever the number of segments.
3. Responses carry `Cache-Control: no-store`: a passport changes with every
   scrub.

Errors: `403 AccessDenied`, `404 NoSuchBucket` / `NoSuchKey` (also for an
unknown `versionId` or a delete marker), `400 InvalidArgument` (malformed `versionId`).

## 14. Planned resources

| Resource | Purpose |
|---|---|
| `objects`, `buckets`, `events`, `batch` | Stable-id object access, event subscription, batching |

Each resource gets its own section, with request/response schemas, an OpenAPI
document and conformance tests, before its capability flag is turned on.

## 15. Security requirements

* Authenticate every request except capabilities/health.
* Re-check authorization on every response, including cached ones.
* Never reveal the existence of chunks or objects outside the caller's
  deduplication scope (default: tenant).
* Validate every client-supplied manifest; never trust declared hashes or
  sizes without verifying them server-side.
* Bound every list, traversal and batch operation.
