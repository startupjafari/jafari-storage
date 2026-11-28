//! Access-key generation and sealing of secret keys at rest.
//!
//! SigV4 is an HMAC scheme: the server must know the plaintext secret to
//! verify a signature, so secrets cannot be stored as one-way hashes. They are
//! instead encrypted with AES-256-GCM under a server master key. The access
//! key id is bound as associated data, so a sealed secret cannot be swapped
//! onto another key id without detection.
//!
//! Sealed format: `version (1 byte) ‖ nonce (12 bytes) ‖ ciphertext+tag`.

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use storage_core::errors::{Result, StorageError};

const SEAL_VERSION: u8 = 1;
const NONCE_LEN: usize = 12;
pub const MASTER_KEY_LEN: usize = 32;

const KEY_ID_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
const SECRET_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

pub fn random_bytes<const N: usize>() -> Result<[u8; N]> {
    let mut buf = [0u8; N];
    getrandom::fill(&mut buf)
        .map_err(|e| StorageError::internal(format!("OS RNG failure: {e}")))?;
    Ok(buf)
}

/// Uniformly random string over `alphabet` (rejection sampling, no modulo bias).
fn random_string(alphabet: &[u8], len: usize) -> Result<String> {
    let limit = 256 - (256 % alphabet.len());
    let mut out = String::with_capacity(len);
    while out.len() < len {
        for byte in random_bytes::<64>()? {
            if (byte as usize) < limit {
                out.push(alphabet[byte as usize % alphabet.len()] as char);
                if out.len() == len {
                    break;
                }
            }
        }
    }
    Ok(out)
}

/// A 20-character access key id, `JS` + 18 random upper-case alphanumerics.
pub fn generate_access_key_id() -> Result<String> {
    Ok(format!("JS{}", random_string(KEY_ID_ALPHABET, 18)?))
}

/// Prefix of the access key ids of temporary (STS) credentials; long-term
/// keys start with `JS`.
pub const SESSION_KEY_PREFIX: &str = "JT";

/// Whether `id` has the shape of a temporary (STS) access key id.
pub fn is_session_key_id(id: &str) -> bool {
    id.len() == 20 && id.starts_with(SESSION_KEY_PREFIX)
}

/// A 20-character temporary access key id, `JT` + 18 random upper-case
/// alphanumerics.
pub fn generate_session_key_id() -> Result<String> {
    Ok(format!(
        "{SESSION_KEY_PREFIX}{}",
        random_string(KEY_ID_ALPHABET, 18)?
    ))
}

/// A 96-character random session token (≈571 bits of entropy). Only its
/// SHA-256 hash is stored.
pub fn generate_session_token() -> Result<String> {
    random_string(SECRET_ALPHABET, 96)
}

/// A 40-character random secret (≈238 bits of entropy).
pub fn generate_secret_key() -> Result<String> {
    random_string(SECRET_ALPHABET, 40)
}

pub fn generate_master_key() -> Result<[u8; MASTER_KEY_LEN]> {
    random_bytes()
}

/// Validate a user-supplied access key id (e.g. for bootstrap credentials).
pub fn validate_access_key_id(id: &str) -> Result<()> {
    if !(3..=128).contains(&id.len()) || !id.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(StorageError::invalid_argument(
            "access key id must be 3-128 ASCII letters or digits",
        ));
    }
    Ok(())
}

pub fn validate_secret_key(secret: &str) -> Result<()> {
    if !(8..=128).contains(&secret.len()) || secret.chars().any(|c| c.is_control()) {
        return Err(StorageError::invalid_argument(
            "secret key must be 8-128 printable characters",
        ));
    }
    Ok(())
}

pub struct SecretSealer {
    cipher: Aes256Gcm,
}

impl std::fmt::Debug for SecretSealer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretSealer(..)")
    }
}

impl SecretSealer {
    pub fn new(master_key: &[u8; MASTER_KEY_LEN]) -> Self {
        Self {
            cipher: Aes256Gcm::new(master_key.into()),
        }
    }

    pub fn seal(&self, access_key_id: &str, secret: &str) -> Result<Vec<u8>> {
        let nonce_bytes = random_bytes::<NONCE_LEN>()?;
        let ciphertext = self
            .cipher
            .encrypt(
                &Nonce::from(nonce_bytes),
                Payload {
                    msg: secret.as_bytes(),
                    aad: access_key_id.as_bytes(),
                },
            )
            .map_err(|_| StorageError::internal("failed to seal secret"))?;
        let mut out = Vec::with_capacity(1 + NONCE_LEN + ciphertext.len());
        out.push(SEAL_VERSION);
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&ciphertext);
        Ok(out)
    }

    pub fn open(&self, access_key_id: &str, sealed: &[u8]) -> Result<String> {
        let invalid = || {
            StorageError::internal(
                "cannot unseal access key secret (wrong master key or corrupted record)",
            )
        };
        if sealed.len() < 1 + NONCE_LEN + 16 || sealed[0] != SEAL_VERSION {
            return Err(invalid());
        }
        let nonce: [u8; NONCE_LEN] = sealed[1..1 + NONCE_LEN].try_into().map_err(|_| invalid())?;
        let plaintext = self
            .cipher
            .decrypt(
                &Nonce::from(nonce),
                Payload {
                    msg: &sealed[1 + NONCE_LEN..],
                    aad: access_key_id.as_bytes(),
                },
            )
            .map_err(|_| invalid())?;
        String::from_utf8(plaintext).map_err(|_| invalid())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_roundtrip_and_binding() {
        let sealer = SecretSealer::new(&generate_master_key().unwrap());
        let sealed = sealer.seal("JSKEY1", "s3cr3t-value").unwrap();
        assert_eq!(sealer.open("JSKEY1", &sealed).unwrap(), "s3cr3t-value");
        // Bound to the key id.
        assert!(sealer.open("JSKEY2", &sealed).is_err());
        // Tamper-evident.
        let mut tampered = sealed.clone();
        *tampered.last_mut().unwrap() ^= 1;
        assert!(sealer.open("JSKEY1", &tampered).is_err());
        // Wrong master key.
        let other = SecretSealer::new(&generate_master_key().unwrap());
        assert!(other.open("JSKEY1", &sealed).is_err());
    }

    #[test]
    fn generated_credentials_have_expected_shape() {
        let id = generate_access_key_id().unwrap();
        assert_eq!(id.len(), 20);
        assert!(id.starts_with("JS"));
        validate_access_key_id(&id).unwrap();
        let secret = generate_secret_key().unwrap();
        assert_eq!(secret.len(), 40);
        validate_secret_key(&secret).unwrap();
        assert_ne!(generate_secret_key().unwrap(), secret);
        let session = generate_session_key_id().unwrap();
        assert!(is_session_key_id(&session));
        assert!(!is_session_key_id(&id));
        validate_access_key_id(&session).unwrap();
        assert_eq!(generate_session_token().unwrap().len(), 96);
    }
}
