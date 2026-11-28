# S3 API compatibility — Jafari Storage 0.1.0

Jafari Storage does **not** claim full Amazon S3 compatibility. This table
lists what is implemented, how it is verified, and what is missing.

**Verified with:** AWS SDK for Rust (`aws-sdk-s3` 1.162 and `aws-sdk-sts`
1.129, `tests/s3-compatibility`),
the Ceph s3-tests suite (boto3), AWS CLI, rclone, the MinIO client and
StudentHub's `minio` 8.0.7 (see [Test suites](#test-suites)). Addressing is
**path style** (`http://host:9000/bucket/key`) everywhere and, for the base
domains in `server.virtual_host_domains`, **virtual-hosted style**
(`http://bucket.s3.example.com:9000/key`).

Legend: ✅ implemented and covered by automated tests · 🟡 implemented with
documented limitations · ⛔ answers `501 NotImplemented` · — not applicable.

## Authentication

| Feature | Status | Notes |
|---|---|---|
| SigV4 `Authorization` header | ✅ | AWS test vectors + SDK tests; constant-time comparison |
| SigV4 presigned URLs (`X-Amz-*`) | ✅ | Max 7 days; expiry and not-yet-valid checks |
| SigV4 POST policy (browser form uploads) | ✅ | `x-amz-signature` over the base64 policy (AWS documentation vector); policy may be valid at most 7 days after `x-amz-date` |
| `UNSIGNED-PAYLOAD` / hex `x-amz-content-sha256` | ✅ | SHA-256 verified before the object is committed |
| `STREAMING-AWS4-HMAC-SHA256-PAYLOAD` (signed chunks) | ✅ | Chunk signatures verified as they stream (AWS test vector) |
| `STREAMING-AWS4-HMAC-SHA256-PAYLOAD-TRAILER` | ✅ | Chunk + trailer signatures |
| `STREAMING-UNSIGNED-PAYLOAD-TRAILER` | ✅ | Default for current AWS SDKs |
| Signature Version 2 (header or presigned) | ⛔ | Rejected on purpose. boto3: set `Config(signature_version="s3v4")` for presigning |
| SigV4a (ECDSA) | ⛔ | |
| Temporary credentials (`X-Amz-Security-Token`) | ✅ | Credentials from [STS](#sts-assumerolewithwebidentity): the session token as a header, presigned query parameter or POST form field (which the POST policy must cover). Without the token `InvalidAccessKeyId`, with another token `InvalidToken`, after expiry `ExpiredToken`, after revocation `InvalidAccessKeyId`. Long-term keys sent with a token get `InvalidToken`. JTP accepts them too |
| Anonymous access / public buckets | ✅ | Only where a bucket policy allows `Principal: "*"`; unsigned bodies must be plain or carry a literal SHA-256 (no aws-chunked) |
| Virtual-hosted-style addressing | ✅ | `bucket.<domain>` for each configured base domain (`server.virtual_host_domains`; any port, case-insensitive, longest domain wins); path style keeps working on every host and is the only style when none is configured. SigV4 headers, presigned URLs, POST policies and CORS work in both styles. A host label that is not a valid bucket name answers `InvalidBucketName`. Bucket hosts take precedence over the `/jtp/` routes, so such keys stay objects. Needs wildcard DNS (and a wildcard certificate for TLS) |

## Buckets

| Operation | Status | Notes |
|---|---|---|
| CreateBucket | ✅ | S3 naming rules; `LocationConstraint` must match the server region; `jtp`/`jafari` reserved |
| DeleteBucket | ✅ | `BucketNotEmpty` if any version exists; aborts in-progress multipart uploads |
| HeadBucket | ✅ | Returns `x-amz-bucket-region` |
| ListBuckets | ✅ | `prefix`, `max-buckets`, `continuation-token` |
| GetBucketLocation | ✅ | |
| Get/PutBucketVersioning | ✅ | Enabled / Suspended; MFA delete ⛔ |
| Get/Put/DeleteBucketCors | ✅ | Up to 100 rules; one `*` wildcard per origin/header; methods GET, PUT, POST, DELETE, HEAD; owner role required to change |
| CORS preflight (`OPTIONS`) | ✅ | Answered before authentication from the bucket configuration; first matching rule wins |
| CORS headers on actual requests | ✅ | `Access-Control-Allow-Origin` (`*` for wildcard rules, otherwise the origin plus `Allow-Credentials`), `Expose-Headers`, `Max-Age`, `Vary`; also on error responses. CORS never grants access |
| Get/Put/DeleteBucketPolicy | ✅ | IAM subset (see below); invalid or unsupported documents answer `MalformedPolicy`; owner role required to change, any role may read |
| Get/PutBucketLifecycleConfiguration, DeleteBucketLifecycle | ✅ | Up to 1000 rules; `Filter` with `Prefix`, `Tag`, `ObjectSizeGreaterThan/LessThan`, `And` (or legacy rule `Prefix`); `Expiration` `Days` / `Date` / `ExpiredObjectDeleteMarker`; `NoncurrentVersionExpiration` with `NewerNoncurrentVersions`; `AbortIncompleteMultipartUpload`; `Transition` (`Days` / `Date`) and `NoncurrentVersionTransition` (`NoncurrentDays`, `NewerNoncurrentVersions`) to configured storage classes (see [Storage classes and transitions](#storage-classes-and-transitions)). Owner role required to change |
| GetBucketTagging / Encryption / Website / ObjectLock / Replication | 🟡 | Answer the S3 "not configured" error (e.g. `NoSuchTagSet`) |
| Put* for the sub-resources above, ACLs, logging, notifications, … | ⛔ | |

## Objects

| Operation | Status | Notes |
|---|---|---|
| PutObject | ✅ | Streaming, size-checked, `Content-MD5`, `x-amz-checksum-*`, `x-amz-meta-*`, `x-amz-tagging`, `x-amz-storage-class` (configured classes only, else `InvalidStorageClass`) |
| Conditional PutObject (`If-None-Match: *` or ETags, `If-Match`) | ✅ | Evaluated atomically in the metadata transaction |
| PostObject (HTML form upload, presigned POST) | ✅ | Policy conditions `eq`, `starts-with`, `content-length-range` (enforced while streaming); every field must be covered; `${filename}`; `success_action_status` 200/201/204, `success_action_redirect`; `Content-Type`/`Cache-Control`/… , `x-amz-meta-*`, `tagging`, `x-amz-checksum-*`, `x-jafari-intent`. ACLs other than `private` ⛔; anonymous POST ⛔ |
| GetObject | ✅ | Streaming with back-pressure; end-to-end BLAKE3 verification |
| Range requests | ✅ | Single range (`a-b`, `a-`, `-n`); multi-range ignored as in S3 |
| Conditional reads (`If-Match`, `If-None-Match`, `If-(Un)Modified-Since`) | ✅ | 304 / 412 semantics per S3 |
| `response-*` header overrides | ✅ | |
| GetObject `partNumber` | ⛔ | |
| HeadObject | ✅ | |
| DeleteObject | ✅ | Delete markers in versioned buckets |
| DeleteObjects | ✅ | Up to 1000 keys, quiet mode, per-key errors |
| CopyObject | ✅ | Zero-copy (shared, reference-counted blobs); `COPY`/`REPLACE` directives; `x-amz-copy-source-if-*`; `x-amz-storage-class` (the copy is `STANDARD` without it, as in S3; changing only the class makes a copy onto itself legal) |
| ListObjects (V1) | ✅ | `marker`, `delimiter`, `encoding-type=url`, `x-amz-optional-object-attributes: RestoreStatus` |
| ListObjectsV2 | ✅ | `continuation-token`, `start-after`, `fetch-owner`, `encoding-type=url`, `x-amz-optional-object-attributes: RestoreStatus` |
| RestoreObject | ✅ | `POST /{bucket}/{key}?restore[&versionId]` for `GLACIER` / `DEEP_ARCHIVE`: `Days` 1–36500, `GlacierJobParameters/Tier` `Expedited` / `Standard` (default) / `Bulk`. `202` for a new restore, `200` when already restored (the expiry is extended), `409 RestoreAlreadyInProgress`, `403 InvalidObjectState` for other classes (also `GLACIER_IR`). `x-amz-restore` on HEAD/GET. Instant by default; AWS archive semantics per class with `[restore] required_classes` (see [Restores](#restores)). `Type=SELECT` ⛔. Action `s3:RestoreObject` |
| Get/Put/DeleteObjectTagging | ✅ | Up to 10 tags |
| Object checksums (`x-amz-checksum-mode`) | 🟡 | CRC32, CRC32C, CRC64NVME, SHA1, SHA256 stored and returned for single-part objects; multipart objects get the S3 composite checksum (`ChecksumType: COMPOSITE`) except CRC64NVME, which S3 defines as full-object only |
| Server-side encryption headers (SSE-S3/KMS/C) | ⛔ | Rejected rather than ignored, so nothing claims encryption that does not exist |
| Object Lock / Legal Hold / Retention | ⛔ | |
| SelectObjectContent, GetObjectAttributes, ACLs | ⛔ | |

## Multipart uploads

| Operation | Status | Notes |
|---|---|---|
| CreateMultipartUpload | ✅ | Metadata, tags, checksum algorithm |
| UploadPart | ✅ | Re-uploading a part number replaces it |
| UploadPartCopy | ✅ | `x-amz-copy-source` with `versionId`, `x-amz-copy-source-range: bytes=first-last` (other forms `InvalidArgument`, beyond the source `416 InvalidRange`), `x-amz-copy-source-if-*` (every failure is `412`), at most `storage.max_part_size` (5 GiB) per copy, `CopyPartResult` with part checksum when the upload declares an algorithm, `x-amz-copy-source-version-id`. Reading the source is authorized per key like CopyObject. A whole single-part source is shared (zero-copy, reference-counted); ranges and multipart sources are streamed into a new part blob. Part size rules apply at completion |
| CompleteMultipartUpload | ✅ | Validates order, ETags, 5 MiB minimum; S3-style `md5-of-md5s-N` ETag; composite checksum computed, checked against `x-amz-checksum-*` (`BadDigest`) and returned; `If-Match` / `If-None-Match`; metadata-only (no data copy) |
| AbortMultipartUpload | ✅ | |
| ListParts | ✅ | Pagination |
| ListMultipartUploads | ✅ | `prefix`, `delimiter`, markers |
| Automatic cleanup of abandoned uploads | ✅ | `maintenance.multipart_expiry_hours` |

## Versioning

| Feature | Status |
|---|---|
| Unversioned / Enabled / Suspended semantics (`null` version) | ✅ |
| GET/HEAD/DELETE by `versionId` | ✅ |
| Delete markers, `x-amz-delete-marker` | ✅ |
| ListObjectVersions with markers and delimiter (and `RestoreStatus` on request) | ✅ |

## Bucket policies

| Element | Supported |
|---|---|
| `Version` | `2012-10-17`, `2008-10-17` |
| `Effect` | `Allow`, `Deny` (an explicit deny always wins) |
| `Principal` | `"*"`, `{"AWS": "*"}`, `{"AWS": ["<access key id>", …]}`, role ARNs `arn:jafari:iam::<tenant>:role/<name>` (every STS session of the role) and assumed-role ARNs `arn:jafari:sts::<tenant>:assumed-role/<role>/<session name>`. Other ARNs, `Service`, `Federated`, `CanonicalUser` and `NotPrincipal` are rejected |
| `Action` / `NotAction` | `s3:*`-style names with `*` and `?` wildcards (case-insensitive) |
| `Resource` / `NotResource` | `arn:aws:s3:::<this bucket>` and `arn:aws:s3:::<this bucket>/<key pattern>` with wildcards |
| `Condition` | `StringEquals`, `StringNotEquals`, `StringEqualsIgnoreCase`, `StringNotEqualsIgnoreCase`, `StringLike`, `StringNotLike` on `aws:Referer`, `aws:UserAgent`, `s3:prefix`, `aws:PrincipalArn` (the role ARN of an STS session; absent for access keys); `IpAddress` / `NotIpAddress` on `aws:SourceIp` (IPv4/IPv6 CIDR); `Bool` on `aws:SecureTransport`. Other keys, operators and `…IfExists` are rejected |

Decision order: a bucket-scoped key stays inside its scope; an explicit
`Deny` refuses; an `Allow` or the key's role permits; anything else is
refused. Multi-object delete and the source of CopyObject and
UploadPartCopy are decided per key. Policy management (`s3:GetBucketPolicy`, `s3:PutBucketPolicy`,
`s3:DeleteBucketPolicy`) follows the role only: owners can always repair a
policy that denies them, and a policy cannot hand these actions to anyone.
Policies are cached for at most 5 s; local changes apply immediately.
`aws:SecureTransport` is true for requests on the node's own TLS listener,
or when `server.trust_forwarded_for` is set and the proxy sends
`X-Forwarded-Proto: https`.

Verified with StudentHub's provisioning code (`minio` 8.0.7
`setBucketPolicy` / `getBucketPolicy` with its public-read policy).

## STS (AssumeRoleWithWebIdentity)

With `[sts] enabled = true` the data-plane listener also answers the AWS
STS Query API at `/`, so `aws sts assume-role-with-web-identity`,
`AWS_WEB_IDENTITY_TOKEN_FILE` + `AWS_ROLE_ARN` in the SDKs and similar
tooling work against Jafari Storage (point the STS endpoint at the node's
base URL, not at a virtual-hosted bucket host).

| Feature | Status | Notes |
|---|---|---|
| `AssumeRoleWithWebIdentity` (`POST /` form, `GET /?Action=…`) | ✅ | Unsigned, as in AWS; `Version=2011-06-15`. Verified with `aws-sdk-sts` |
| `RoleArn` | ✅ | `arn:jafari:iam::<tenant>:role/<name>` (standalone: tenant `ten_default`, which may be left empty), the same with `arn:aws:`, or the bare RBAC role name |
| `RoleSessionName`, `WebIdentityToken`, `DurationSeconds` | ✅ | 2–64 characters of `[\w+=,.@-]`; JWTs up to 20,000 characters; duration within `sts.min_duration_secs`–`sts.max_duration_secs` (default 1 h) |
| Response | ✅ | `Credentials` (`AccessKeyId` `JT…`, `SecretAccessKey`, `SessionToken`, `Expiration`), `SubjectFromWebIdentityToken`, `AssumedRoleUser` (`arn:jafari:sts::<tenant>:assumed-role/<role>/<session>`, `<role>:<session>`), `Audience`, `Provider` (the issuer) |
| Errors | ✅ | `ErrorResponse` XML: `InvalidIdentityToken`, `ExpiredTokenException`, `IDPCommunicationError`, `AccessDenied` (403), `ValidationError`, `MissingAction`, `InvalidAction`, `Throttling` (with `Retry-After`) |
| Session policies (`Policy`, `PolicyArns`), `ProviderId` | ⛔ | Refused with `ValidationError` rather than ignored: scope the RBAC role instead |
| `AssumeRole`, `GetSessionToken`, `GetCallerIdentity`, `AssumeRoleWithSAML` | ⛔ | `InvalidAction` |
| Source identity, session tags, transitive tags | — | Not issued |

Who may assume which role is configuration (`sts.subject_roles`,
`sts.group_roles`) and, with `sts.use_bindings`, the RBAC bindings of the
user (`oidc-user`) and its groups (`oidc-group`). The credentials act with
the role's permissions alone (no access-key role, no bucket scope) plus
bucket policies. Sessions are listed and revoked through
`/admin/v1/sts/sessions` (see [SECURITY.md](../../SECURITY.md)).

## Lifecycle

Rules run in the background every `maintenance.lifecycle_interval_secs`
(hourly), at most `lifecycle_max_actions_per_pass` changes per bucket and
pass. Due dates follow S3: creation (or "became noncurrent") time plus the
days, rounded up to the next midnight UTC. Expiring a current version
deletes it in unversioned buckets and places a delete marker in versioned
ones. Every change is applied with an atomic precondition, so an object that
was overwritten (or a version that became current again) after planning is
skipped, never deleted. Each pass that changed a bucket writes one
`lifecycle.run` audit entry with the counts.

Preview before trusting a rule: `jafari-storage lifecycle <bucket> [--at
<RFC 3339>]` or `POST /admin/v1/buckets/<bucket>/lifecycle/run?at=…`
(dry run by default; `dryRun=false` applies now and is audited).

Verified with StudentHub's provisioning code (`minio` 8.0.7
`setBucketLifecycle` / `getBucketLifecycle`, stories TTL).

## Storage classes and transitions

`STANDARD` is always accepted and lives on the node (or cluster). Every
other class is accepted on writes (`x-amz-storage-class` on PutObject,
CreateMultipartUpload, CopyObject, POST) and as a lifecycle transition
target only when it is listed in `[storage_classes]`:

```toml
[storage_classes]
STANDARD_IA = "local"      # a label: the data stays where STANDARD data lives
GLACIER = "archive"        # name (or id) of a registered backend
DEEP_ARCHIVE = "off"       # refused with InvalidStorageClass
```

Known classes: `REDUCED_REDUNDANCY`, `STANDARD_IA`, `INTELLIGENT_TIERING`,
`ONEZONE_IA`, `GLACIER_IR`, `GLACIER`, `DEEP_ARCHIVE`. By default all of
them are `local`, which keeps the behaviour of earlier releases (the class
is recorded and reported, nothing moves). Unknown class names answer
`InvalidStorageClass`; `OUTPOSTS` and `EXPRESS_ONEZONE` are no longer
accepted. The class is reported by HeadObject/GetObject
(`x-amz-storage-class`), ListObjects(V2), ListObjectVersions and the
multipart listings.

**Transitions** follow S3: a version moves to the coldest class that is due
and never to a warmer one (waterfall `STANDARD` → `STANDARD_IA` →
`INTELLIGENT_TIERING` → `ONEZONE_IA` → `GLACIER_IR` → `GLACIER` →
`DEEP_ARCHIVE`); expiration wins when both are due. Validation rejects, as
S3 does: `STANDARD`/`REDUCED_REDUNDANCY` as targets, two transitions to one
class in a rule, fewer than 30 days before `STANDARD_IA`/`ONEZONE_IA`,
colder classes that are not later (and less than 30 days spent in an
infrequent-access class before the next one), expirations not later than
every transition, mixed `Days`/`Date`, `Date` not at midnight UTC and
`NewerNoncurrentVersions` outside 1–100 (`InvalidArgument`); unknown
classes (`MalformedXML`); classes not configured here
(`InvalidStorageClass`). Dry runs list `transition-current` /
`transition-noncurrent` actions and report `transitioned` and
`noncurrentTransitioned`.

When the class maps to a **backend**, a transition (or a write or copy in
that class) queues a *tier move* in the same metadata transaction. The
tiering worker (`[portable] tiering_*`) copies the version's blobs to the
backend, then drops the node copies of blobs that nothing else needs
(blobs shared with objects of other classes, renditions or uploads keep
them; residency rules can keep a blob here). Moves are idempotent and
retried with back-off until they succeed.

Differences from S3: by default every class is *instant retrieval* —
`GLACIER` and `DEEP_ARCHIVE` objects are read directly (through the Smart
Cache); RestoreObject is accepted and completes at once (see
[Restores](#restores), which also describes the opt-in AWS behaviour).
There is no 128 KiB minimum object size for transitions (use
`ObjectSizeGreaterThan` to get one) and no minimum storage duration
charge. Copying a tiered object to `STANDARD` does not bring its data
back; use a Portable Objects `recall` migration for that. Changing a
class's backend later leaves already-moved data where it is (still
readable).

## Restores

`RestoreObject` applies to the archive classes `GLACIER` and
`DEEP_ARCHIVE` (other classes, including `STANDARD` and the instant
`GLACIER_IR`, answer `403 InvalidObjectState`, as in S3). Each class
behaves in one of two ways:

```toml
[restore]
required_classes = []                 # default: every class reads instantly
# required_classes = ["GLACIER", "DEEP_ARCHIVE"]   # AWS archive semantics
```

* **Instant (default).** Archived objects are read like any other. A
  restore request is accepted with `202 Accepted` and completes at once:
  HEAD/GET return `x-amz-restore: ongoing-request="false",
  expiry-date="…"` until the expiry, so clients written for S3 (restore,
  poll HEAD, then GET) work unchanged.
* **Restore required** (the class is listed in `required_classes`). GET,
  the source of CopyObject and UploadPartCopy, and JTP chunk downloads and
  original deliveries of an object that is not restored answer
  `403 InvalidObjectState`; HEAD and the listings keep working (HEAD
  returns `x-amz-storage-class` and no `x-amz-restore`). RestoreObject
  starts a restore job (`x-amz-restore: ongoing-request="true"`): the
  restore worker (`[restore] interval_secs`) brings data that the class
  keeps on a backend back as a temporary copy on the nodes (verified, like
  a Portable Objects recall); data kept locally only changes state. The
  object is then readable until the expiry, after which a maintenance pass
  removes the temporary copy (the data stays on the backend) and the
  object is unreadable again until the next restore. The rule applies to
  every version in the class: objects already stored in it, and objects a
  lifecycle transition moves into it, become unreadable (until restored)
  as soon as the class is listed or the transition is applied.

Both modes share the request rules: `Days` is required and 1–36500;
`GlacierJobParameters/Tier` is `Expedited`, `Standard` (default) or
`Bulk` (anything else is `MalformedXML`); the expiry is `Days` after
completion, rounded up to the next midnight UTC. A new restore answers
`202`, a request for a version that is restored answers `200` and moves
the expiry to `Days` from now, a request while a restore runs answers
`409 RestoreAlreadyInProgress`. `versionId` restores a specific version;
missing keys, versions and buckets answer the usual 404s, a delete marker
addressed by `versionId` `405 MethodNotAllowed`. Restores of the `SELECT` type (`Type`, `SelectParameters`,
`OutputLocation`) answer `501 NotImplemented`. The action is
`s3:RestoreObject` (granted to `owner` and `read-write` keys and to the
built-in `read-write` role, not to `read-only`; usable in bucket
policies).

ListObjects, ListObjectsV2 and ListObjectVersions return `RestoreStatus`
(`IsRestoreInProgress`, `RestoreExpiryDate`) for objects with a running or
valid restore when the request carries
`x-amz-optional-object-attributes: RestoreStatus` (any other attribute is
`InvalidArgument`).

Differences from S3: the tier does not change how long a restore takes;
it only orders the queue (Expedited first, Bulk last), and a restore
takes as long as copying the data from the backend (local data: one worker
pass). Deleting a version (or a lifecycle expiration) drops its restore.
There are no restore notification events and no restore charges.

## Quotas

Quotas are set by operators (admin API or CLI), not through S3. A write that
would take a bucket or tenant over its quota fails with `403 QuotaExceeded`
(the code Ceph RGW uses). When the request carries `Content-Length` and
cannot fit, it is refused before the body is read; otherwise (an overwrite
might shrink usage, or a copy or multipart completion) the check runs in the
commit transaction. Deletes are always allowed. All versions count; delete
markers do not.

| Error | Status | When |
|---|---|---|
| `QuotaExceeded` | 403 | the write would exceed `maxBytes` or `maxObjects` |
| `InternalError` | 500 | the object uses a blob the integrity scrubber found damaged |

## Test suites

**Ceph s3-tests** (`scripts/s3-tests.sh`, commit `5b39871`, `test_s3.py` and
`test_headers.py`; features outside the implemented subset are deselected by
marker): **288 passed**, 183 failed, 1 skipped, 414 deselected (2026-11-28).
CI fails if fewer than 288 pass. The failures, by cause (counted on the
previous run with 281 passes, except the GetObjectAttributes row; UploadPartCopy
and `partNumber` reads pass since):

| Failures | Cause | Status |
|---|---|---|
| 56 | ACLs (`Get/Put{Bucket,Object}Acl`, canned ACL headers) | ⛔ not planned; use bucket policies |
| 38 | Object Lock, retention, legal hold | ⛔ planned |
| 24 | Browser POST signed with SigV2 (`AWSAccessKeyId` + HMAC-SHA1) | rejected on purpose; SigV4 POST works |
| 9 | GetObjectAttributes, bucket tagging, torrent | ⛔ planned |
| 9 | Public access block, policy status | ⛔ |
| 9 | Cross-account and tenant scenarios | standalone mode has one tenant, so the "alt" user owns everything too |
| 8 | Policy conditions we do not evaluate (`s3:ExistingObjectTag`, `s3:x-amz-acl`, …), cross-bucket resources, IAM ARN principals | rejected with `MalformedPolicy` instead of being ignored |
| 6 | Full-object CRC checksums for multipart (`ChecksumType: FULL_OBJECT`) | composite checksums work; full-object CRC combination is planned |
| 19 | Smaller differences (below) | |

Smaller differences: repeating a CompleteMultipartUpload after success
answers `NoSuchUpload`; `Transfer-Encoding: chunked` without
`Content-Length` is refused (`411`, as in S3); out-of-range or negative
`X-Amz-Expires` is `400` (RGW answers `403`); `PUT` in a suspended bucket
returns `x-amz-version-id: null`; tags are returned in the order given;
`HEAD` of a missing key answers `403` when the caller may not list the
bucket; a few tests rely on public-read ACLs.

**Client smoke tests** (`scripts/smoke-clients.sh`): AWS CLI 2.27, rclone
1.70 and the MinIO client (RELEASE.2025-04-16, built from source: the project
is archived and no longer publishes binaries) all pass: bucket create/delete,
multipart upload (24 MiB), recursive sync/copy/mirror up and down with
SHA-256 comparison, listing, `head-object`/`stat`, tagging, presigned GET.

## Error format

Errors use the S3 XML document (`Code`, `Message`, `Resource`, `RequestId`)
and S3 status codes. Every response carries `x-amz-request-id`. `HEAD`
errors carry no body, as in S3.

## Known differences

* ETag of single-part objects is the MD5 of the content (as in S3); clients
  must not assume this for multipart objects.
* Bucket names are unique per deployment (S3 global namespace semantics).
* The server enforces the configured region in the SigV4 credential scope.
* Browser features are verified with StudentHub's client (`minio` 8.0.7):
  `presignedPutObject`, `presignedGetObject` and `presignedPostPolicy` from a
  browser-style `fetch` with an `Origin` header, plus CORS preflight.
* A POST policy must carry a signature; S3's anonymous POST to public
  buckets is not supported. Fields after `file` are ignored, as in S3.
* `x-jafari-intent` (Jafari extension) is accepted on writes, validated,
  stored and returned on reads. Intent *policies* are not applied yet.
