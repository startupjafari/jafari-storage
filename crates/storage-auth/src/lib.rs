//! # Jafari Storage Auth
//!
//! * [`sigv4`] — AWS Signature Version 4 verification: `Authorization`
//!   header, presigned URLs, and `aws-chunked` streaming payloads with chunk
//!   and trailer signatures. Signatures are compared in constant time.
//! * [`secrets`] — access-key generation and sealing of secret keys at rest
//!   (AES-256-GCM, key-id bound as associated data).
//! * [`credentials`] — credential resolution with a short-lived cache.
//! * [`policy`] — S3 actions and role/bucket-scope authorization.
//! * [`rbac`] — the RBAC action vocabulary, permission validation and
//!   evaluation of role bindings.
//! * [`oidc`] — OpenID Connect: discovery, JWKS caching, the authorization
//!   code exchange and ID token validation for the admin plane.
//! * [`sts`] — `AssumeRoleWithWebIdentity` on the data plane: request
//!   parsing, role checks and temporary credentials.
//! * [`bucket_policy`] — bucket policy documents (IAM subset) and their evaluation.
//! * [`post_policy`] — POST policy documents of browser form uploads.
//! * [`throttle`] — per-key rate limiting and failed-authentication throttling.
//! * [`passwords`] — admin account passwords: policy, argon2id hashing and
//!   the per-username sign-in lockout.
//!
//! No cryptographic primitive is implemented here; HMAC-SHA256, SHA-256,
//! AES-GCM and Argon2 come from the RustCrypto project.

pub mod bucket_policy;
pub mod credentials;
pub mod oidc;
pub mod passwords;
pub mod policy;
pub mod post_policy;
pub mod rbac;
pub mod secrets;
pub mod sigv4;
pub mod sts;
pub mod throttle;

pub use credentials::{CredentialStore, Credentials};
pub use policy::{Principal, S3Action, authorize};
pub use secrets::SecretSealer;
