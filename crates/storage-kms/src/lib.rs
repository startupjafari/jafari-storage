//! # Key management for encryption at rest
//!
//! Envelope encryption: every blob is encrypted with its own random 256-bit
//! data key (DEK); the DEK is stored *wrapped* by a key-encryption key (KEK)
//! in the metadata store. Two KEK providers implement
//! [`storage_core::ports::KeyProvider`]:
//!
//! * [`LocalKeyring`] — KEK versions in `<data_dir>/keys/kek/`, each sealed
//!   with the node's master key (AES-256-GCM). Rotation adds a version.
//! * [`VaultTransit`] — HashiCorp Vault's Transit engine: DEKs are wrapped
//!   and unwrapped by Vault, the KEK never leaves it. Rotation rotates the
//!   Vault key.
//!
//! Rotating a KEK never rewrites object data: a background pass re-wraps the
//! DEKs of older blobs (metadata only).

mod local;
mod vault;

pub use local::LocalKeyring;
pub use vault::{VaultConfig, VaultTransit};
