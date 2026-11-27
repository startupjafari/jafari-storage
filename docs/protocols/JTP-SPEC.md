# Jafari Transfer Protocol (JTP) — specification

**Status:** draft, protocol version `1.0`. Implemented: capabilities,
health, intents, media manifests, adaptive delivery and the object graph
(§3–§8). The resources in §9 are normative intent for upcoming releases and
may change before this document is marked *stable*.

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
    "resumableUpload": false,
    "deltaTransfer": false,
    "adaptiveDelivery": true,
    "intentPolicies": true,
    "intentMetadata": true,
    "objectGraph": true,
    "mediaManifest": true,
    "semanticSearch": false,
    "objectHealth": false,
    "http3": false
  },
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

## 9. Planned resources

| Resource | Purpose |
|---|---|
| `uploads` | Resumable upload sessions: `POST /uploads`, `PUT /uploads/{id}/parts/{n}`, `POST /uploads/{id}/complete`, `GET`/`DELETE /uploads/{id}` |
| `delta` | Content-defined-chunking manifests; the server answers which chunks it is missing; commit assembles a new version |
| `chunks` | Upload of individual content-addressed chunks, verified server-side |
| `health` | Object health passports (last verification, replica state) |
| `objects`, `buckets`, `search`, `events`, `batch` | Stable-id object access, search, event subscription, batching |

Each resource gets its own section, with request/response schemas, an OpenAPI
document and conformance tests, before its capability flag is turned on.

## 10. Security requirements

* Authenticate every request except capabilities/health.
* Re-check authorization on every response, including cached ones.
* Never reveal the existence of chunks or objects outside the caller's
  deduplication scope (default: tenant).
* Validate every client-supplied manifest; never trust declared hashes or
  sizes without verifying them server-side.
* Bound every list, traversal and batch operation.
