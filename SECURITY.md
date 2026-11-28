# Security Policy

## Reporting a vulnerability

Please report suspected vulnerabilities privately to the maintainer
(Mehman Jafari, Jafari Technologies) rather than in public issues. Include
the affected version, the configuration involved, reproduction steps and the
impact you observed. We aim to acknowledge reports within 3 working days.

## Supported versions

| Version | Supported |
|---|---|
| 0.1.x | ✅ (pre-release: fixes land on `main`) |

## Security model (0.1.0)

**Implemented**

* AWS SigV4 authentication for every S3 request (header, presigned, and
  streaming chunk/trailer signatures), with constant-time signature
  comparison, clock-skew enforcement (15 minutes by default) and presigned
  expiry of at most 7 days. Anonymous access and SigV2 are refused.
* Access-key secrets are sealed at rest with AES-256-GCM under a 256-bit
  master key; the key id is bound as associated data. Secrets are shown once
  at creation and never listed or logged.
* Role-based authorization: every access key has a role (`owner`,
  `read-write`, `read-only`) and an optional bucket scope; further roles can
  be bound to it (RBAC, below). Tenant isolation is enforced again in the
  core.
* The admin API runs on a separate listener (loopback by default) and needs a
  bearer token: the static admin token (at least 16 characters, compared in
  constant time, every permission — the break-glass credential) or an admin
  session opened through OpenID Connect or with an admin account's username
  and password, limited to the permissions of its roles.
* **RBAC** (migration 0013): roles are lists of permissions over a fixed
  vocabulary — every S3 action (`s3:GetObject`, …) and admin-plane groups
  (`admin:Read`, `admin:ReadAudit`, `admin:ManageAccessKeys`,
  `admin:ManageRoles`, `admin:ManageQuotas`, `admin:ManageIntents`,
  `admin:ManageEncryption`, `admin:ManageCluster`, `admin:RunMaintenance`,
  `admin:ManageStsSessions`, `admin:ManageUsers`),
  as exact names or patterns ending in `*`. Data-plane permissions can be
  limited to a bucket (or bucket-name prefix) and a key prefix (object keys,
  and the `prefix` of listings). Built-in roles (`admin`, `operator`,
  `viewer`, `auditor`, `owner`, `read-write`, `read-only`) are seeded and
  immutable; custom roles are managed under `/admin/v1/roles`. Bindings
  (`/admin/v1/bindings`) grant a role to an access key, an OIDC user, an
  OIDC group or an admin account (`admin-user`, by username). Permissions only add rights: a key's bucket scope and explicit
  `Deny` statements in bucket policies still win. Admin routes that are not
  mapped to a permission need `admin:*` (fail closed). Role and binding
  changes are audited (`rbac.role.*`, `rbac.binding.*`) and apply at once on
  the node that made them (other nodes: after the credential cache TTL).
  `admin:ManageRoles`, `admin:ManageAccessKeys` and `admin:ManageUsers`
  amount to full control (their holder can grant themselves anything, or
  set the password of an administrator's account): give them to
  administrators only. Granting roles while creating an account needs
  `admin:ManageRoles` as well.
* **OpenID Connect sign-in** (`[admin.oidc]`): the admin listener is a
  confidential or public OIDC client using the authorization code flow
  with PKCE (S256). `state` (bound to the browser by an `HttpOnly`,
  `SameSite=Lax` cookie), `nonce` and the PKCE verifier stay on the server
  for 10 minutes; the code is exchanged over the back channel, so ID and
  access tokens never reach the browser. The ID token is validated with
  `jsonwebtoken`: asymmetric algorithms only (never `none` or HMAC), a key
  from the provider's JWKS (found through discovery, whose `issuer` must
  match exactly; cached, refetched on an unknown `kid` at most every
  `jwks_min_refresh_secs` and after `jwks_ttl_secs`, so rotation works and
  random key ids cannot hammer the provider), `iss`, `aud` (one of
  `audiences`, default the client id), `azp`, `exp` and `nbf` with
  `clock_skew_secs` of leeway, and the login's `nonce`. Provider URLs must
  use HTTPS (HTTP only on loopback), redirects are not followed and
  responses are size-capped. The callback hands the console a one-time
  code (60 s, single use) in the redirect URL, which the console trades for
  a session token (256 random bits, stored as a SHA-256 hash, valid
  `session_ttl_secs`, revocable with `POST /admin/v1/auth/logout`). The
  session's permissions are resolved from bindings of the user
  (`user_claim`, `sub` by default) and of its groups (`groups_claim`) plus
  `group_roles` on every request; sign-ins without any role are refused.
  Sign-ins, denials and failures are audited (`admin.session.create`,
  `admin.access`, `admin.auth`); failed callbacks count towards the
  per-address block. Sessions live in the memory of the node that issued
  them: a restart signs everyone out, and behind a load balancer the admin
  listener needs sticky sessions.
* **Admin accounts** (migration 0018): people can sign in to the admin
  API and console with a username (case-insensitive, `[a-z0-9._-]{3,64}`)
  and a password, without an identity provider. Passwords are 12 to 256
  characters and must not be the username; only an argon2id PHC string is
  stored (RustCrypto `argon2`, m = 19 456 KiB, t = 2, p = 1, random 16-byte
  salt; the output is compared in constant time). Hashing runs on the
  blocking thread pool, at most 8 at once per node. `POST
  /admin/v1/auth/login` answers every failure — unknown user, wrong
  password, disabled account — with the same `401 InvalidCredentials` after
  the same work (unknown users are checked against a dummy hash). Failures
  count towards the per-address block and towards a per-username lockout:
  10 failures within 15 minutes lock the username for 15 minutes, whether
  it exists or not (both answer `429 TooManyAttempts` with `Retry-After`).
  The lockout lives in the memory of each node (bounded to 100 000 names;
  beyond that new names are not tracked and only the per-address block
  applies), and loopback addresses are exempt from the per-address block
  but not from the lockout. A successful sign-in opens a session like an
  OIDC one (256 random bits, kept as a SHA-256 hash, valid
  `admin.session_ttl_secs`, 12 hours by default, revocable with logout).
  Its permissions are the bindings of `admin-user:<username>`; the account
  is re-read on every request, so deleting or disabling it, or changing its
  password (on any node: the session remembers when the password was set),
  ends its sessions. (A session on another node that sees no request while
  the account is disabled survives a quick re-enable; set a new password to
  be sure.) Changing one's own password (`POST
  /admin/v1/account/password`, the current password is required and a wrong
  one counts as a failed sign-in) keeps the current session and ends the
  others. Accounts are managed under `/admin/v1/users` (`admin:ManageUsers`;
  an account cannot disable or delete itself, and the last enabled account
  bound to `admin` cannot be deleted) or with `jafari-storage admin-user`.
  The first account can come from `bootstrap.admin_username` /
  `bootstrap.admin_password`, created with the `admin` role only while no
  account exists. Sign-ins (`admin.session.create`, actor `admin-user`),
  failures (`admin.auth`), denials (`admin.access`) and every change
  (`admin.user.*`, `account.update`, `account.password`) are audited;
  passwords and hashes never appear in logs, the audit log or the API.
* **STS on the data plane** (`[sts]`, migration 0016): `AssumeRoleWithWebIdentity`
  trades a JWT from one configured OpenID Connect provider for temporary
  S3 credentials. Trust model: whoever holds a valid token of that issuer
  for one of `sts.audiences` is the identity in it (`sub`, the user claim,
  the groups claim); the request itself is unsigned, as in AWS — the token
  is the credential. The token is validated exactly like an admin ID token
  (discovery whose `issuer` must match, JWKS cache and rotation,
  asymmetric algorithms only, `iss`, `aud`, `exp`, `nbf`, `iat`; `azp` is
  not tied to a client). The identity may assume an RBAC role only when
  `sts.subject_roles` (by user claim) or `sts.group_roles` lists it, or —
  with `sts.use_bindings`, meant for when the STS issuer *is* the admin
  plane's provider — when the role is bound to the user or a group;
  everything else is `AccessDenied`, unknown roles included. The
  credentials act with that role's permissions only (no access-key role,
  no bucket scope; bucket policies apply, and may name the role ARN or the
  assumed-role ARN as principal and test `aws:PrincipalArn`). Session
  policies (`Policy`, `PolicyArns`) are refused rather than ignored.
  Lifetimes are bounded by `sts.min_duration_secs`/`max_duration_secs`
  (default 1 h, at most 12 h), at most `sts.max_sessions_per_subject`
  sessions per subject are active at once, requests are rate-limited per
  address (`sts.requests_per_second`, `burst`) and size-capped
  (`sts.max_request_bytes`), and refused tokens count towards the
  per-address block like bad signatures. Issued credentials: an access key
  id `JT…`, a 40-character secret sealed at rest like access-key secrets
  (AES-256-GCM, key id as associated data), and a 96-character session
  token of which only the SHA-256 hash is stored (it is compared, never
  needed in clear; a database dump cannot be replayed). Requests must
  present the token (`X-Amz-Security-Token`, signed by SDKs; the presigned
  parameter; the POST form field, which the policy must cover): missing →
  `InvalidAccessKeyId`, wrong → `InvalidToken` (counts as a failed
  authentication), expired → `ExpiredToken`; long-term keys must not carry
  one. Secrets and tokens appear only in the STS response (sent with
  `Cache-Control: no-store`) and never in logs or the admin API.
  Revocation: `DELETE /admin/v1/sts/sessions/{accessKeyId}` or `POST
  /admin/v1/sts/sessions/revoke {"subject"}` (`admin:ManageStsSessions`),
  effective at once on the node that revoked and after the credential cache
  TTL (`security.credential_cache_ttl_secs`) elsewhere; listing needs
  `admin:Read`. Expired sessions are deleted by maintenance every 5
  minutes. A session keeps working until it expires even if its token's
  groups or the configuration change (revoke it to cut it short); a deleted
  role leaves its sessions without permissions. Issues
  (`sts.session.create`, actor `oidc-user`), revocations
  (`sts.session.revoke`), refused tokens (`sts.auth`) and denials
  (`sts.access`) are audited.
* Path traversal is impossible by construction: object keys never become
  file paths.
* XML hardening: DTD and entity declarations are rejected and bodies are
  size-capped. Header-read timeouts and connection limits guard against
  slow clients, and load is shed with `503 SlowDown`.
* Integrity: BLAKE3 on every blob, verified on read and by `jafari-storage verify`.
* Unsupported security headers (SSE-*, object lock) are rejected rather than
  silently ignored.
* Logs never contain secrets, tokens or query strings (presigned signatures).
* Audit log of administrative actions (access keys, buckets, bucket
  configuration) and of authentication failures and denials, with actor,
  source address and outcome (`GET /admin/v1/audit`, `jafari-storage audit`).
* Optional per-access-key rate limit, and a temporary block of addresses
  that repeatedly fail authentication (20 failures per minute → 5 minutes by
  default).
* Bucket CORS and SigV4 POST policies for browser uploads; CORS never grants
  access by itself.
* Bucket policies (IAM subset) with explicit deny, per-key grants, public
  read for `Principal: "*"`, and IP / referer / user-agent / prefix
  conditions. Unsupported policy elements are rejected, never ignored.
  Anonymous access exists only where a policy grants it.

* **TLS:** native TLS 1.2/1.3 (rustls, `ring`) on the data and admin
  listeners (`[server.tls]`, `[admin.tls]`), with `min_version = "1.3"`
  available and certificates reloaded from disk after renewal. Alternatively
  terminate TLS at a proxy and set `server.trust_forwarded_for`. Keep the
  admin port private either way.
* **Quotas:** per-bucket and per-tenant byte and object limits.
* **Media processing:** untrusted uploads are decoded only by libvips and
  FFmpeg in separate processes with prlimit limits (address space, CPU
  time, written file size, open files, no core dumps), in an empty network
  namespace where user namespaces are available, with a timeout, a cleared
  environment and a private directory; inputs above the pixel or duration
  limits are refused before decoding, libvips untrusted loaders (SVG, PDF,
  …) are blocked and FFmpeg may only read local files. Keep libvips and
  FFmpeg patched. The `confidential` intent never produces renditions.
* **JTP:** every resource authenticates and authorizes like S3; traversals
  omit objects the caller may not read. Uploaded chunks are hashed
  server-side and refused unless they match their BLAKE3 name; chunk
  existence is only revealed within the caller's tenant, and chunks are only
  served through an object version the caller may read.
* **Encryption at rest** (`[encryption] enabled = true`): envelope
  encryption with a random 256-bit data key per blob and AES-256-GCM per
  block; the authenticated data binds the blob id, block index, last-block
  flag and compression flag, so blocks cannot be moved, reordered,
  truncated or altered. Data keys are wrapped by a key-encryption key from
  the local keyring (sealed by the master key), HashiCorp Vault Transit,
  AWS KMS or Google Cloud KMS, and never written in clear. With Vault and
  the cloud KMSs the KEK never leaves the key service, and every wrapped key
  is bound to its blob (Vault: a hash in the wrapped plaintext; AWS: the
  encryption context; GCP: additional authenticated data), so a wrapped key
  copied to another blob does not unwrap. Plaintext data keys and the
  buffers that carry them to and from the key service are zeroized after
  use; cloud credentials (session tokens, OAuth tokens, service-account
  keys) live in zeroizing buffers and are never logged. KEK rotation re-wraps data keys without
  rewriting data (`POST /admin/v1/encryption/rotate`, audited as
  `encryption.kek.rotate`).
* **Deduplication** is scoped to one tenant and never reveals whether
  another tenant stores the same content.
* **Cluster:** nodes authenticate every internal request with HMAC-SHA256
  under the shared `cluster.secret` (method, path, time and node id; a
  5-minute window). Copies travel and rest in stored form (encrypted blobs
  stay encrypted) and are verified end to end before a node keeps them.
  The internal listener can use native TLS (`[cluster.tls]`).
* **Portable Objects:** backend secrets are sealed with the master key and
  never returned by the API; backends only ever receive stored bytes, so
  with encryption at rest a third-party bucket holds ciphertext. Residency
  rules keep a bucket's copies inside the allowed jurisdictions (checked
  for every blob, including blobs shared through deduplication).
* **Search** only returns keys from buckets the caller may list
  (`s3:ListBucket`, bucket scope and bucket policy apply), and needs an
  authenticated caller.
* **Web console:** static files under `/console/` on the admin listener
  with a strict Content-Security-Policy (`default-src 'self'`,
  `frame-ancestors 'none'`); the admin token or session token is kept
  in session storage only and sent as a bearer token.

**Not yet implemented — plan deployments accordingly**

* Encryption at rest is off by default and covers blob content only:
  metadata (keys, names, sizes, tags, the SQLite database) is not
  encrypted — use full-disk encryption for it. Compression before
  encryption can leak information through stored sizes for
  attacker-influenced content; set `compression.enabled = false` where that
  matters. Blobs written before encryption was enabled stay unencrypted.
* Only `AssumeRoleWithWebIdentity` with one OIDC provider: no `AssumeRole`,
  SAML, session policies or session tags. Rate limits, the policy cache,
  admin sessions and the sign-in lockout are per node (in memory).
* Admin accounts have no second factor and no password expiry; put the
  admin listener behind a private network or an identity-aware proxy, or
  use OpenID Connect with your provider's MFA for production.

## Operational guidance

* Generate the master key yourself (`openssl rand -base64 32`), provide it
  as `JAFARI_SECURITY__MASTER_KEY` from a secret store, and back it up
  separately from the data. If you let the server generate
  `<data_dir>/keys/master.key`, keep it `0600` (the server warns otherwise).
* With `provider = "local"`, KEKs are only as safe as the master key: keep
  the master key outside `data_dir` (environment or secret store). With
  Vault, give the server a token limited to `encrypt`, `decrypt` and (for
  rotation) `rotate` on its Transit key, and back up the Transit key — data
  is unreadable without it.
* With AWS KMS, use a customer-managed symmetric key and give the node's
  role only `kms:Encrypt`, `kms:Decrypt` and `kms:DescribeKey` on it (plus
  `kms:RotateKeyOnDemand` if it should rotate); a key-policy condition on
  `kms:EncryptionContextKeys` = `jafari:blob` keeps the key from being used
  without a blob binding. Prefer roles (IRSA, Pod Identity, instance
  profile) over static keys; never put a secret key in a config file —
  use `JAFARI_ENCRYPTION__AWS__SECRET_ACCESS_KEY` if you must. Never
  schedule deletion of a key that wrapped data keys: their blobs are
  unreadable without it. Re-pointing `key_id` or its alias moves data keys
  to the new key by re-wrapping; keep the old key enabled until
  `jafari-storage encryption status` shows no blob uses it.
* With Google Cloud KMS, grant the service account
  `roles/cloudkms.cryptoKeyEncrypterDecrypter` and `cloudkms.cryptoKeys.get`
  on the key (plus `cloudkms.cryptoKeyVersions.create` and
  `cloudkms.cryptoKeys.update` and `cloudkms.cryptoKeyVersions.get` if the
  node should rotate). Prefer the
  metadata server / Workload Identity to key files; a key file must be
  readable by the server user only, and an inline key belongs in
  `JAFARI_ENCRYPTION__GCP__CREDENTIALS_JSON`. Do not disable or destroy an
  older key version until no blob uses it (`encryption status`).
* Every node of a cluster must reach the same KEK provider and key: a
  wrapped data key is only usable through it. A node has one provider, and
  switching `provider` does not convert existing data keys: blobs wrapped
  by the previous provider become unreadable, so do not switch providers
  on a node that holds encrypted data.
* In a cluster every node needs the same master key (it seals access-key
  and backend secrets in the shared metadata); nodes refuse to start in
  cluster mode rather than generate one of their own.
* Keep the cluster listener (`cluster.listen`) on a private network, or
  enable `[cluster.tls]`: HMAC authenticates nodes but does not encrypt the
  plaintext range reads that nodes serve each other. Use a long random
  `cluster.secret` (`openssl rand -base64 48`) from a secret store.
* With `search.embedder = "http"`, object text is sent to the embedding
  server: point it at a server you run (Ollama, TEI, llama.cpp), never at a
  third-party service for confidential data. Exclude confidential buckets
  by not enabling search, or use `embedder = "hashing"` (in process).
* Grant backend credentials only on the backend bucket they need.
* Rotate KEKs periodically (`jafari-storage encryption rotate`), and check
  `jafari-storage encryption status` until no blob uses an old key.
* Never commit `.env`. The repository ignores it.
* Prefer `read-only` or bucket-scoped keys for applications; reserve
  `owner` keys for administration. To give a key a little more (uploads
  under one prefix, say), bind a narrow custom role to it rather than
  raising its role.
* With admin accounts or OIDC in place, keep the static admin token as
  break-glass only: store it offline, or unset `JAFARI_ADMIN__TOKEN` and set
  it again when needed. Remove `JAFARI_BOOTSTRAP__ADMIN_PASSWORD` from the
  environment once the first account exists (it is never used again), give
  each person their own account, and bind the narrowest role.
  Map provider groups to the narrowest built-in role (`viewer`, `auditor`,
  `operator`), and review bindings (`/admin/v1/bindings`) like any other
  grant. Serve the admin listener over TLS when browsers reach it from
  other machines (the session token is a bearer token).
* With `[sts]`, trust only a provider whose tokens you control (your own
  IdP, or a CI provider such as GitHub Actions with `sts.audiences` set to
  an audience nobody else requests) and map narrow custom roles, not
  `owner`, to its subjects or groups. Use short `max_duration_secs`, and
  revoke a leaked session (or all of a subject's) through the admin API.
  Enable `use_bindings` only when the STS issuer is the admin plane's
  provider, since bindings name users and groups of that provider.
* Keep public buckets narrow: grant `s3:GetObject` on a key prefix rather
  than `s3:*`, and remember that a policy `Allow` adds rights to keys whose
  role would not have them.
* Run as an unprivileged user (see `deployments/systemd` and the Dockerfile).
* Behind a reverse proxy, set `server.trust_forwarded_for = true` (and make
  the proxy append the client address to `X-Forwarded-For`), or every client
  shares the proxy's address in the audit log, and the failed-authentication
  block cannot tell clients apart. Never enable it without such a proxy.
* Review `jafari-storage audit --outcome failure` regularly, and alert on
  `jafari_auth_failures_total`.
