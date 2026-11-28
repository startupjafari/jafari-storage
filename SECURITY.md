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
* Role-based authorization (`owner`, `read-write`, `read-only`) with optional
  per-key bucket scope. Tenant isolation is enforced again in the core.
* The admin API runs on a separate listener (loopback by default) and needs a
  bearer token of at least 16 characters, compared in constant time.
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
  `frame-ancestors 'none'`); the admin token is kept in session storage
  only and sent as a bearer token.

**Not yet implemented — plan deployments accordingly**

* Encryption at rest is off by default and covers blob content only:
  metadata (keys, names, sizes, tags, the SQLite database) is not
  encrypted — use full-disk encryption for it. Compression before
  encryption can leak information through stored sizes for
  attacker-influenced content; set `compression.enabled = false` where that
  matters. Blobs written before encryption was enabled stay unencrypted.
* No OIDC yet. Rate limits and the policy cache are per node (in memory).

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
  `owner` keys for administration.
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
