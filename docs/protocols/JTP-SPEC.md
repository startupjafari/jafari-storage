# Jafari Transfer Protocol (JTP) — specification

**Status:** draft, protocol version `1.0`. Only the capability and health
endpoints are implemented in Jafari Storage 0.1.0. Everything else in this
document is normative intent for upcoming releases and may change before it
is marked *stable*.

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
    "adaptiveDelivery": false,
    "intentPolicies": false,
    "intentMetadata": true,
    "objectGraph": true,
    "mediaManifest": false,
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

## 4. Intents — partially implemented

Today a write may carry the header `x-jafari-intent: <name>` on the S3 API.
The name must match `[a-z0-9-]{1,64}`. It is validated, persisted with the
object version, returned on reads, and included in the `ObjectCreated`
outbox event. Policies are **not** applied yet (`intentPolicies: false`).

Built-in intent names reserved by the specification: `avatar`, `social-feed`,
`story`, `video`, `audio`, `voice-message`, `document`, `confidential`,
`backup`, `archive`, `chat-attachment`, `application-assets`,
`software-release`, `raw`.

Intent can never widen access: authorization is evaluated before any intent
policy, and administrator restrictions take precedence.

## 5. Authentication of resources

Every resource below authenticates exactly like S3: a SigV4 `Authorization`
header or presigned query (credential scope service `s3`), or no signature
at all — then the request is anonymous and only passes where a bucket policy
allows `Principal: "*"`. Authorization uses the S3 action named for each
endpoint, with the caller's role, bucket scope and the bucket policy, so JTP
can never grant more than S3. Failed authentications count towards the same
per-address block. Responses carry `x-request-id`; errors use §2.1 with
`requestId` and `retryable`.

## 6. Object graph — implemented (`objectGraph: true`)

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

## 7. Planned resources

| Resource | Purpose |
|---|---|
| `uploads` | Resumable upload sessions: `POST /uploads`, `PUT /uploads/{id}/parts/{n}`, `POST /uploads/{id}/complete`, `GET`/`DELETE /uploads/{id}` |
| `delta` | Content-defined-chunking manifests; the server answers which chunks it is missing; commit assembles a new version |
| `chunks` | Upload of individual content-addressed chunks, verified server-side |
| `manifests` | Media manifests (placeholder, variants, dimensions) |
| `delivery` | Variant selection from client constraints (viewport, DPR, formats, byte and latency budgets) |
| `intents` | Read the intent registry and versioned policies |
| `health` | Object health passports (last verification, replica state) |
| `objects`, `buckets`, `search`, `events`, `batch` | Stable-id object access, search, event subscription, batching |

Each resource gets its own section, with request/response schemas, an OpenAPI
document and conformance tests, before its capability flag is turned on.

## 8. Security requirements

* Authenticate every request except capabilities/health.
* Re-check authorization on every response, including cached ones.
* Never reveal the existence of chunks or objects outside the caller's
  deduplication scope (default: tenant).
* Validate every client-supplied manifest; never trust declared hashes or
  sizes without verifying them server-side.
* Bound every list, traversal and batch operation.
