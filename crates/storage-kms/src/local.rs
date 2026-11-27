//! Local KEK keyring sealed by the master key.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use async_trait::async_trait;
use storage_core::errors::{Result, StorageError};
use storage_core::ports::KeyProvider;
use storage_core::types::WrappedKey;

const WRAP_VERSION: u8 = 1;
const NONCE_LEN: usize = 12;

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut out = [0u8; N];
    getrandom::fill(&mut out).map_err(|e| StorageError::internal(format!("no randomness: {e}")))?;
    Ok(out)
}

fn seal(cipher: &Aes256Gcm, plaintext: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
    let nonce = random::<NONCE_LEN>()?;
    let sealed = cipher
        .encrypt(
            &Nonce::from(nonce),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| StorageError::internal("key wrapping failed"))?;
    let mut out = Vec::with_capacity(1 + NONCE_LEN + sealed.len());
    out.push(WRAP_VERSION);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&sealed);
    Ok(out)
}

fn open(cipher: &Aes256Gcm, sealed: &[u8], aad: &[u8]) -> Option<Vec<u8>> {
    if sealed.len() < 1 + NONCE_LEN + 16 || sealed[0] != WRAP_VERSION {
        return None;
    }
    let nonce: [u8; NONCE_LEN] = sealed[1..1 + NONCE_LEN].try_into().ok()?;
    cipher
        .decrypt(
            &Nonce::from(nonce),
            Payload {
                msg: &sealed[1 + NONCE_LEN..],
                aad,
            },
        )
        .ok()
}

struct Kek {
    version: u32,
    cipher: Aes256Gcm,
}

/// KEK versions `<dir>/<n>.kek`, each a 32-byte key sealed by the master key
/// with `kek:<n>` as associated data. The highest version is current.
pub struct LocalKeyring {
    dir: PathBuf,
    master: Aes256Gcm,
    keks: RwLock<Vec<Kek>>,
}

impl std::fmt::Debug for LocalKeyring {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalKeyring")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

fn io(err: std::io::Error) -> StorageError {
    StorageError::internal(format!("keyring: {err}"))
}

impl LocalKeyring {
    /// Open (creating version 1 if empty) the keyring in `dir`.
    pub fn open(dir: &Path, master_key: &[u8; 32]) -> Result<Self> {
        fs::create_dir_all(dir).map_err(io)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(io)?;
        }
        let keyring = Self {
            dir: dir.to_path_buf(),
            master: Aes256Gcm::new(master_key.into()),
            keks: RwLock::new(Vec::new()),
        };
        let mut keks = Vec::new();
        for entry in fs::read_dir(dir).map_err(io)? {
            let path = entry.map_err(io)?.path();
            let Some(version) = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_suffix(".kek"))
                .and_then(|n| n.parse::<u32>().ok())
            else {
                continue;
            };
            let sealed = fs::read(&path).map_err(io)?;
            let raw = open(
                &keyring.master,
                &sealed,
                format!("kek:{version}").as_bytes(),
            )
            .ok_or_else(|| {
                StorageError::internal(format!(
                    "cannot unseal KEK {version}: wrong master key or damaged file"
                ))
            })?;
            let key: [u8; 32] = raw
                .try_into()
                .map_err(|_| StorageError::internal("KEK has the wrong length"))?;
            keks.push(Kek {
                version,
                cipher: Aes256Gcm::new(&key.into()),
            });
        }
        keks.sort_by_key(|k| k.version);
        *keyring.keks.write().expect("keyring poisoned") = keks;
        if keyring.keks.read().expect("keyring poisoned").is_empty() {
            keyring.add_version()?;
        }
        Ok(keyring)
    }

    fn add_version(&self) -> Result<u32> {
        let mut keks = self.keks.write().expect("keyring poisoned");
        let version = keks.last().map_or(1, |k| k.version + 1);
        let key = random::<32>()?;
        let sealed = seal(&self.master, &key, format!("kek:{version}").as_bytes())?;
        // Write-then-rename: a crash never leaves a half-written KEK.
        let tmp = self.dir.join(format!("{version}.kek.tmp"));
        let path = self.dir.join(format!("{version}.kek"));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let _ = fs::remove_file(&tmp);
        let mut file = options.open(&tmp).map_err(io)?;
        file.write_all(&sealed).map_err(io)?;
        file.sync_all().map_err(io)?;
        fs::rename(&tmp, &path).map_err(io)?;
        if let Ok(dir) = fs::File::open(&self.dir) {
            let _ = dir.sync_all();
        }
        keks.push(Kek {
            version,
            cipher: Aes256Gcm::new(&key.into()),
        });
        Ok(version)
    }

    fn current(&self) -> u32 {
        self.keks
            .read()
            .expect("keyring poisoned")
            .last()
            .map_or(0, |k| k.version)
    }
}

fn parse_id(key_id: &str) -> Option<u32> {
    key_id.strip_prefix("local:")?.parse().ok()
}

#[async_trait]
impl KeyProvider for LocalKeyring {
    fn name(&self) -> &'static str {
        "local"
    }

    async fn current_key_id(&self) -> Result<String> {
        Ok(format!("local:{}", self.current()))
    }

    async fn wrap(&self, data_key: &[u8; 32], aad: &[u8]) -> Result<WrappedKey> {
        let keks = self.keks.read().expect("keyring poisoned");
        let kek = keks
            .last()
            .ok_or_else(|| StorageError::internal("keyring is empty"))?;
        Ok(WrappedKey {
            key_id: format!("local:{}", kek.version),
            wrapped: seal(&kek.cipher, data_key, aad)?,
        })
    }

    async fn unwrap(&self, key: &WrappedKey, aad: &[u8]) -> Result<[u8; 32]> {
        let version = parse_id(&key.key_id).ok_or_else(|| {
            StorageError::internal(format!("{} is not a local key id", key.key_id))
        })?;
        let keks = self.keks.read().expect("keyring poisoned");
        let kek = keks.iter().find(|k| k.version == version).ok_or_else(|| {
            StorageError::internal(format!("KEK {} is not in the keyring", key.key_id))
        })?;
        open(&kek.cipher, &key.wrapped, aad)
            .and_then(|raw| raw.try_into().ok())
            .ok_or_else(|| {
                StorageError::internal("data key does not unwrap (wrong KEK or tampered)")
            })
    }

    async fn rotate(&self) -> Result<String> {
        let version = self.add_version()?;
        tracing::warn!(
            version,
            "rotated the local KEK; older data keys will be re-wrapped"
        );
        Ok(format!("local:{version}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn wrap_rotate_unwrap_and_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let master = [5u8; 32];
        let ring = LocalKeyring::open(dir.path(), &master).unwrap();
        assert_eq!(ring.current_key_id().await.unwrap(), "local:1");
        let dek = [9u8; 32];
        let w1 = ring.wrap(&dek, b"blob-a").await.unwrap();
        assert_eq!(w1.key_id, "local:1");
        assert_eq!(ring.unwrap(&w1, b"blob-a").await.unwrap(), dek);
        assert!(
            ring.unwrap(&w1, b"blob-b").await.is_err(),
            "bound to its blob"
        );

        assert_eq!(ring.rotate().await.unwrap(), "local:2");
        let w2 = ring.wrap(&dek, b"blob-a").await.unwrap();
        assert_eq!(w2.key_id, "local:2");
        // Old wraps keep working after rotation and after a restart.
        drop(ring);
        let ring = LocalKeyring::open(dir.path(), &master).unwrap();
        assert_eq!(ring.unwrap(&w1, b"blob-a").await.unwrap(), dek);
        assert_eq!(ring.unwrap(&w2, b"blob-a").await.unwrap(), dek);
        // A wrong master key cannot open the keyring.
        assert!(LocalKeyring::open(dir.path(), &[6u8; 32]).is_err());
        // KEK files are sealed, never plain.
        let raw = std::fs::read(dir.path().join("1.kek")).unwrap();
        assert_eq!(raw.len(), 1 + 12 + 32 + 16);
    }
}
