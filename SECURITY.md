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
  omit objects the caller may not read.

**Not yet implemented — plan deployments accordingly**

* No encryption at rest for object data (planned with envelope encryption and KMS).
* No OIDC yet. Rate limits and the policy cache are per node (in memory).

## Operational guidance

* Generate the master key yourself (`openssl rand -base64 32`), provide it
  as `JAFARI_SECURITY__MASTER_KEY` from a secret store, and back it up
  separately from the data. If you let the server generate
  `<data_dir>/keys/master.key`, keep it `0600` (the server warns otherwise).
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
