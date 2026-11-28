//! # Key management for encryption at rest
//!
//! Envelope encryption: every blob is encrypted with its own random 256-bit
//! data key (DEK); the DEK is stored *wrapped* by a key-encryption key (KEK)
//! in the metadata store. Four KEK providers implement
//! [`storage_core::ports::KeyProvider`]:
//!
//! * [`LocalKeyring`] — KEK versions in `<data_dir>/keys/kek/`, each sealed
//!   with the node's master key (AES-256-GCM). Rotation adds a version.
//! * [`VaultTransit`] — HashiCorp Vault's Transit engine: DEKs are wrapped
//!   and unwrapped by Vault, the KEK never leaves it. Rotation rotates the
//!   Vault key.
//! * [`AwsKms`] — AWS KMS `Encrypt`/`Decrypt` with the blob id as
//!   encryption context; credentials from the standard AWS chain.
//! * [`GcpKms`] — Google Cloud KMS `encrypt`/`decrypt` with the blob id as
//!   additional authenticated data; service-account, user or metadata-server
//!   credentials. Rotation creates a new primary crypto key version.
//!
//! Rotating a KEK never rewrites object data: a background pass re-wraps the
//! DEKs of older blobs (metadata only). The remote providers share bounded
//! retries with backoff and the `jafari_kms_*` metrics ([`RetryPolicy`]).

mod aws;
mod env;
mod gcp;
mod http;
mod local;
#[cfg(test)]
mod testing;
mod vault;

pub use aws::{AwsCredentialsConfig, AwsKms, AwsKmsConfig};
pub use env::Env;
pub use gcp::{GcpCredentials, GcpKms, GcpKmsConfig};
pub use http::RetryPolicy;
pub use local::LocalKeyring;
pub use vault::{VaultConfig, VaultTransit};
pub use zeroize::Zeroizing;
