//! Checksums used across Jafari Storage.
//!
//! * **Protocol checksums** — the S3 `x-amz-checksum-*` family, negotiated
//!   with clients. Values are big-endian digests encoded as base64.
//! * **Integrity hashing** — BLAKE3 for every stored blob, independent of what
//!   the client asked for.
//!
//! Only audited implementations are used; no primitive is implemented here.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use md5::Md5;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use storage_core::types::ChecksumAlgorithm;

/// Incremental hasher for any supported protocol checksum.
#[derive(Clone)]
pub struct ChecksumHasher {
    algorithm: ChecksumAlgorithm,
    state: State,
}

#[derive(Clone)]
enum State {
    Crc32(crc32fast::Hasher),
    Crc32c(u32),
    Crc64Nvme(crc64fast_nvme::Digest),
    Sha1(Sha1),
    Sha256(Sha256),
}

impl ChecksumHasher {
    pub fn new(algorithm: ChecksumAlgorithm) -> Self {
        let state = match algorithm {
            ChecksumAlgorithm::Crc32 => State::Crc32(crc32fast::Hasher::new()),
            ChecksumAlgorithm::Crc32c => State::Crc32c(0),
            ChecksumAlgorithm::Crc64Nvme => State::Crc64Nvme(crc64fast_nvme::Digest::new()),
            ChecksumAlgorithm::Sha1 => State::Sha1(Sha1::new()),
            ChecksumAlgorithm::Sha256 => State::Sha256(Sha256::new()),
        };
        Self { algorithm, state }
    }

    pub fn algorithm(&self) -> ChecksumAlgorithm {
        self.algorithm
    }

    pub fn update(&mut self, data: &[u8]) {
        match &mut self.state {
            State::Crc32(h) => h.update(data),
            State::Crc32c(crc) => *crc = crc32c::crc32c_append(*crc, data),
            State::Crc64Nvme(h) => h.write(data),
            State::Sha1(h) => h.update(data),
            State::Sha256(h) => h.update(data),
        }
    }

    /// Raw big-endian digest bytes.
    pub fn finalize_raw(self) -> Vec<u8> {
        match self.state {
            State::Crc32(h) => h.finalize().to_be_bytes().to_vec(),
            State::Crc32c(crc) => crc.to_be_bytes().to_vec(),
            State::Crc64Nvme(h) => h.sum64().to_be_bytes().to_vec(),
            State::Sha1(h) => h.finalize().to_vec(),
            State::Sha256(h) => h.finalize().to_vec(),
        }
    }

    /// Wire representation (base64 of the big-endian digest).
    pub fn finalize_base64(self) -> String {
        BASE64.encode(self.finalize_raw())
    }
}

/// One-shot protocol checksum, base64 encoded.
pub fn checksum_base64(algorithm: ChecksumAlgorithm, data: &[u8]) -> String {
    let mut hasher = ChecksumHasher::new(algorithm);
    hasher.update(data);
    hasher.finalize_base64()
}

/// One-shot MD5 (S3 ETag / Content-MD5 compatibility only — never used for integrity).
pub fn md5(data: &[u8]) -> [u8; 16] {
    Md5::digest(data).into()
}

/// One-shot SHA-256.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

/// One-shot BLAKE3, lowercase hex.
pub fn blake3_hex(data: &[u8]) -> String {
    blake3::hash(data).to_hex().to_string()
}

pub use blake3::Hasher as Blake3Hasher;
pub use md5::Md5 as Md5Hasher;
pub use sha2::Digest as DigestExt;
pub use sha2::Sha256 as Sha256Hasher;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_vectors() {
        let data = b"123456789";
        // Standard check values for the respective CRC catalogues.
        assert_eq!(
            hex(checksum_raw(ChecksumAlgorithm::Crc32, data)),
            "cbf43926"
        );
        assert_eq!(
            hex(checksum_raw(ChecksumAlgorithm::Crc32c, data)),
            "e3069283"
        );
        assert_eq!(
            hex(checksum_raw(ChecksumAlgorithm::Crc64Nvme, data)),
            "ae8b14860a799888"
        );
        assert_eq!(
            checksum_base64(ChecksumAlgorithm::Sha256, b""),
            "47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU="
        );
    }

    #[test]
    fn incremental_equals_one_shot() {
        for algorithm in ChecksumAlgorithm::ALL {
            let mut h = ChecksumHasher::new(algorithm);
            h.update(b"hello ");
            h.update(b"world");
            assert_eq!(
                h.finalize_base64(),
                checksum_base64(algorithm, b"hello world")
            );
        }
    }

    fn checksum_raw(algorithm: ChecksumAlgorithm, data: &[u8]) -> Vec<u8> {
        let mut h = ChecksumHasher::new(algorithm);
        h.update(data);
        h.finalize_raw()
    }

    fn hex(bytes: Vec<u8>) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }
}
