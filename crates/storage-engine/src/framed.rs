//! The `JSB1` framed blob layout: per-block compression and encryption with
//! an index for range reads.
//!
//! ```text
//! header  16 B   "JSB1" | version (1) | flags (bit 0: encrypted) | 0 0 | block_size u32 LE | 0 u32
//! block_i        flag u8 (bit 0: zstd) | payload [| GCM tag 16 B]
//! index          block_count × stored length u32 LE (flag byte included)
//! footer  32 B   plaintext_size u64 | block_count u64 | index_offset u64 | block_size u32 | "JSBF"
//! ```
//!
//! * Each block holds `block_size` plaintext bytes; the final block holds
//!   the remainder (possibly nothing) and is the only one marked "last", so
//!   there are always `size / block_size + 1` blocks.
//! * A block is stored compressed only when zstd saves at least
//!   `1 - min_ratio` of it; incompressible data costs one flag byte per block.
//! * Encryption: AES-256-GCM under the blob's own data key. The nonce is the
//!   block index (unique per key, since every blob has a fresh key); the AAD
//!   binds blob id, block index, the "last block" marker and the flag byte, so
//!   reordering, truncation, splicing between blobs and flag tampering all
//!   fail authentication.
//! * Range reads decode only the blocks that overlap the range.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};

use aes_gcm::Aes256Gcm;
use aes_gcm::aead::{AeadInOut, KeyInit, Nonce, Tag};
use storage_core::types::BlobId;

pub const MAGIC: &[u8; 4] = b"JSB1";
pub const FOOTER_MAGIC: &[u8; 4] = b"JSBF";
pub const HEADER_LEN: u64 = 16;
pub const FOOTER_LEN: u64 = 32;
pub const TAG_LEN: usize = 16;
const FLAG_COMPRESSED: u8 = 1;
const FLAG_ENCRYPTED: u8 = 1;

/// Compression settings of a writer.
#[derive(Debug, Clone, Copy)]
pub struct Compression {
    pub level: i32,
    /// Keep a block compressed only if `compressed <= min_ratio * plain`.
    pub min_ratio: f64,
}

pub struct Cipher {
    aead: Aes256Gcm,
    blob_id: BlobId,
}

impl Cipher {
    pub fn new(key: &[u8; 32], blob_id: BlobId) -> Self {
        Self {
            aead: Aes256Gcm::new(key.into()),
            blob_id,
        }
    }

    fn nonce(index: u64) -> Nonce<Aes256Gcm> {
        let mut n = [0u8; 12];
        n[4..].copy_from_slice(&index.to_be_bytes());
        Nonce::<Aes256Gcm>::from(n)
    }

    fn aad(&self, index: u64, last: bool, flag: u8) -> Vec<u8> {
        let mut aad = Vec::with_capacity(32 + 10);
        aad.extend_from_slice(self.blob_id.as_str().as_bytes());
        aad.extend_from_slice(&index.to_be_bytes());
        aad.push(u8::from(last));
        aad.push(flag);
        aad
    }
}

fn corrupt(detail: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, detail.into())
}

/// Streams plaintext into the framed layout.
pub struct FramedWriter<W: Write> {
    out: W,
    block_size: usize,
    compression: Option<Compression>,
    cipher: Option<Cipher>,
    buffer: Vec<u8>,
    lengths: Vec<u32>,
    written: u64,
    plaintext: u64,
    /// The first block did not compress: stop trying (saves CPU on media).
    gave_up: bool,
}

impl<W: Write> FramedWriter<W> {
    pub fn new(
        mut out: W,
        block_size: usize,
        compression: Option<Compression>,
        cipher: Option<Cipher>,
    ) -> io::Result<Self> {
        let mut header = [0u8; HEADER_LEN as usize];
        header[..4].copy_from_slice(MAGIC);
        header[4] = 1;
        header[5] = if cipher.is_some() { FLAG_ENCRYPTED } else { 0 };
        header[8..12].copy_from_slice(&(block_size as u32).to_le_bytes());
        out.write_all(&header)?;
        Ok(Self {
            out,
            block_size,
            compression,
            cipher,
            buffer: Vec::with_capacity(block_size),
            lengths: Vec::new(),
            written: HEADER_LEN,
            plaintext: 0,
            gave_up: false,
        })
    }

    pub fn write(&mut self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            let room = self.block_size - self.buffer.len();
            let take = room.min(data.len());
            self.buffer.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.buffer.len() == self.block_size {
                // A full block is only known to be the last one at finish.
                self.flush_block(false)?;
            }
        }
        Ok(())
    }

    fn flush_block(&mut self, last: bool) -> io::Result<()> {
        let index = self.lengths.len() as u64;
        let plain = std::mem::take(&mut self.buffer);
        self.plaintext += plain.len() as u64;
        let mut flag = 0u8;
        let mut payload = plain;
        if let Some(c) = self.compression
            && !self.gave_up
            && !payload.is_empty()
        {
            let packed = zstd::bulk::compress(&payload, c.level)?;
            if (packed.len() as f64) <= c.min_ratio * payload.len() as f64 {
                payload = packed;
                flag |= FLAG_COMPRESSED;
            } else if index == 0 {
                self.gave_up = true;
            }
        }
        if let Some(cipher) = &self.cipher {
            let aad = cipher.aad(index, last, flag);
            let tag = cipher
                .aead
                .encrypt_inout_detached(&Cipher::nonce(index), &aad, payload.as_mut_slice().into())
                .map_err(|_| io::Error::other("encryption failed"))?;
            payload.extend_from_slice(&tag);
        }
        self.out.write_all(&[flag])?;
        self.out.write_all(&payload)?;
        let stored = 1 + payload.len();
        self.lengths.push(stored as u32);
        self.written += stored as u64;
        self.buffer = Vec::with_capacity(self.block_size);
        Ok(())
    }

    /// Write the last block, the index and the footer. Returns the writer
    /// and the bytes written.
    pub fn finish(mut self) -> io::Result<(W, u64)> {
        // The last block is always written (possibly empty), marked last.
        self.flush_block(true)?;
        let index_offset = self.written;
        for len in &self.lengths {
            self.out.write_all(&len.to_le_bytes())?;
        }
        self.written += 4 * self.lengths.len() as u64;
        let mut footer = [0u8; FOOTER_LEN as usize];
        footer[..8].copy_from_slice(&self.plaintext.to_le_bytes());
        footer[8..16].copy_from_slice(&(self.lengths.len() as u64).to_le_bytes());
        footer[16..24].copy_from_slice(&index_offset.to_le_bytes());
        footer[24..28].copy_from_slice(&(self.block_size as u32).to_le_bytes());
        footer[28..32].copy_from_slice(FOOTER_MAGIC);
        self.out.write_all(&footer)?;
        self.written += FOOTER_LEN;
        Ok((self.out, self.written))
    }
}

/// Random access to a framed blob, from a file or any other seekable
/// source of the stored bytes (e.g. shards of an erasure-coded blob).
pub struct FramedReader<R = File> {
    file: R,
    cipher: Option<Cipher>,
    pub plaintext_size: u64,
    pub block_size: u64,
    /// Start offset of each block, plus the index offset at the end.
    offsets: Vec<u64>,
}

impl FramedReader<File> {
    pub fn open(file: File, cipher: Option<Cipher>) -> io::Result<Self> {
        let len = file.metadata()?.len();
        Self::from_reader(file, len, cipher)
    }
}

impl<R: Read + Seek> FramedReader<R> {
    /// Open the framed blob held by `file`, whose stored length is `len`.
    pub fn from_reader(mut file: R, len: u64, cipher: Option<Cipher>) -> io::Result<Self> {
        if len < HEADER_LEN + FOOTER_LEN {
            return Err(corrupt("framed blob is truncated"));
        }
        let mut header = [0u8; HEADER_LEN as usize];
        file.seek(SeekFrom::Start(0))?;
        file.read_exact(&mut header)?;
        if &header[..4] != MAGIC || header[4] != 1 {
            return Err(corrupt("not a JSB1 blob"));
        }
        let encrypted = header[5] & FLAG_ENCRYPTED != 0;
        if encrypted != cipher.is_some() {
            return Err(corrupt(if encrypted {
                "blob is encrypted but no key was given"
            } else {
                "blob is not encrypted"
            }));
        }
        file.seek(SeekFrom::Start(len - FOOTER_LEN))?;
        let mut footer = [0u8; FOOTER_LEN as usize];
        file.read_exact(&mut footer)?;
        if &footer[28..32] != FOOTER_MAGIC {
            return Err(corrupt("framed blob footer is missing"));
        }
        let u64_at = |i: usize| u64::from_le_bytes(footer[i..i + 8].try_into().expect("8 bytes"));
        let plaintext_size = u64_at(0);
        let block_count = u64_at(8);
        let index_offset = u64_at(16);
        let block_size = u64::from(u32::from_le_bytes(
            footer[24..28].try_into().expect("4 bytes"),
        ));
        if block_size == 0
            || index_offset < HEADER_LEN
            || index_offset.checked_add(block_count.checked_mul(4).ok_or_else(|| corrupt("bad index"))?)
                != Some(len - FOOTER_LEN)
            // Full blocks, then one final (possibly empty) block marked last.
            || block_count != plaintext_size / block_size + 1
        {
            return Err(corrupt("framed blob index is inconsistent"));
        }
        file.seek(SeekFrom::Start(index_offset))?;
        let mut raw = vec![0u8; (block_count * 4) as usize];
        file.read_exact(&mut raw)?;
        let mut offsets = Vec::with_capacity(block_count as usize + 1);
        let mut at = HEADER_LEN;
        for chunk in raw.as_chunks::<4>().0 {
            offsets.push(at);
            at += u64::from(u32::from_le_bytes(*chunk));
        }
        if at != index_offset {
            return Err(corrupt("framed blob block lengths do not add up"));
        }
        offsets.push(at);
        Ok(Self {
            file,
            cipher,
            plaintext_size,
            block_size,
            offsets,
        })
    }

    pub fn block_count(&self) -> u64 {
        (self.offsets.len() - 1) as u64
    }

    /// Decode block `index` (authenticating it when encrypted).
    pub fn block(&mut self, index: u64) -> io::Result<Vec<u8>> {
        let start = self.offsets[index as usize];
        let end = self.offsets[index as usize + 1];
        let mut stored = vec![0u8; (end - start) as usize];
        self.file.seek(SeekFrom::Start(start))?;
        self.file.read_exact(&mut stored)?;
        let (&flag, rest) = stored
            .split_first()
            .ok_or_else(|| corrupt("empty block record"))?;
        let mut payload = rest.to_vec();
        if let Some(cipher) = &self.cipher {
            if payload.len() < TAG_LEN {
                return Err(corrupt("encrypted block is too short"));
            }
            let tag_at = payload.len() - TAG_LEN;
            let tag: [u8; TAG_LEN] = payload[tag_at..].try_into().expect("16 bytes");
            payload.truncate(tag_at);
            let last = index + 1 == self.block_count();
            let aad = cipher.aad(index, last, flag);
            cipher
                .aead
                .decrypt_inout_detached(
                    &Cipher::nonce(index),
                    &aad,
                    payload.as_mut_slice().into(),
                    &Tag::<Aes256Gcm>::from(tag),
                )
                .map_err(|_| corrupt(format!("block {index} failed authentication")))?;
        }
        let expected = if index + 1 == self.block_count() {
            self.plaintext_size - index * self.block_size
        } else {
            self.block_size
        };
        let plain = if flag & FLAG_COMPRESSED != 0 {
            zstd::bulk::decompress(&payload, expected as usize)
                .map_err(|e| corrupt(format!("block {index} does not decompress: {e}")))?
        } else {
            payload
        };
        if plain.len() as u64 != expected {
            return Err(corrupt(format!("block {index} has the wrong length")));
        }
        Ok(plain)
    }

    /// Plaintext bytes `[offset, offset + length)`, block by block.
    pub fn read_range(
        &mut self,
        offset: u64,
        length: u64,
        mut sink: impl FnMut(Vec<u8>) -> bool,
    ) -> io::Result<()> {
        if length == 0 {
            return Ok(());
        }
        let end = offset + length;
        let first = offset / self.block_size;
        let last = (end - 1) / self.block_size;
        for index in first..=last {
            let block = self.block(index)?;
            let block_start = index * self.block_size;
            let from = offset.saturating_sub(block_start) as usize;
            let to = ((end - block_start) as usize).min(block.len());
            let piece = if from == 0 && to == block.len() {
                block
            } else {
                block[from..to].to_vec()
            };
            if !sink(piece) {
                break;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(
        data: &[u8],
        block: usize,
        compress: bool,
        key: Option<[u8; 32]>,
        id: &BlobId,
    ) -> Vec<u8> {
        let mut w = FramedWriter::new(
            Vec::new(),
            block,
            compress.then_some(Compression {
                level: 3,
                min_ratio: 0.9,
            }),
            key.map(|k| Cipher::new(&k, id.clone())),
        )
        .unwrap();
        for chunk in data.chunks(777) {
            w.write(chunk).unwrap();
        }
        w.finish().unwrap().0
    }

    fn reader(bytes: &[u8], key: Option<[u8; 32]>, id: &BlobId) -> io::Result<FramedReader> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("b");
        std::fs::write(&path, bytes).unwrap();
        let file = File::open(&path).unwrap();
        FramedReader::open(file, key.map(|k| Cipher::new(&k, id.clone())))
    }

    fn read_all(r: &mut FramedReader, offset: u64, len: u64) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        r.read_range(offset, len, |piece| {
            out.extend_from_slice(&piece);
            true
        })?;
        Ok(out)
    }

    fn sample(len: usize) -> Vec<u8> {
        // Compressible text with some variation.
        (0..len)
            .map(|i| b"jafari storage "[i % 15] ^ ((i / 4096) as u8 & 1))
            .collect()
    }

    #[test]
    fn roundtrip_ranges_compression_and_encryption() {
        let id = BlobId::generate();
        let data = sample(100_000);
        for (compress, key) in [
            (false, None),
            (true, None),
            (false, Some([7u8; 32])),
            (true, Some([9u8; 32])),
        ] {
            let bytes = write(&data, 4096, compress, key, &id);
            if compress {
                assert!(bytes.len() < data.len() / 2, "compressed: {}", bytes.len());
            }
            let mut r = reader(&bytes, key, &id).unwrap();
            assert_eq!(r.plaintext_size, data.len() as u64);
            assert_eq!(read_all(&mut r, 0, data.len() as u64).unwrap(), data);
            for (o, l) in [
                (0u64, 1u64),
                (4095, 2),
                (4096, 4096),
                (12_345, 54_321),
                (99_999, 1),
            ] {
                assert_eq!(
                    read_all(&mut r, o, l).unwrap(),
                    &data[o as usize..(o + l) as usize]
                );
            }
        }
    }

    #[test]
    fn empty_and_exact_multiples() {
        let id = BlobId::generate();
        for len in [0usize, 4096, 8192] {
            let data = sample(len);
            let bytes = write(&data, 4096, true, Some([1; 32]), &id);
            let mut r = reader(&bytes, Some([1; 32]), &id).unwrap();
            assert_eq!(read_all(&mut r, 0, len as u64).unwrap(), data);
        }
    }

    #[test]
    fn tampering_is_detected() {
        let id = BlobId::generate();
        let key = Some([3u8; 32]);
        let data = sample(20_000);
        let bytes = write(&data, 4096, true, key, &id);
        // Flip a payload bit in block 1.
        let mut evil = bytes.clone();
        let r = reader(&bytes, key, &id).unwrap();
        evil[r.offsets[1] as usize + 3] ^= 1;
        let mut tampered = reader(&evil, key, &id).unwrap();
        assert!(tampered.block(1).is_err());
        assert!(tampered.block(0).is_ok());
        // Wrong key, wrong blob id (splicing), missing key.
        assert!(
            reader(&bytes, Some([4; 32]), &id)
                .unwrap()
                .block(0)
                .is_err()
        );
        assert!(
            reader(&bytes, key, &BlobId::generate())
                .unwrap()
                .block(0)
                .is_err()
        );
        assert!(reader(&bytes, None, &id).is_err());
        // Dropping the last block (and fixing up the footer) is caught by
        // the block count / "last" marker.
        assert!(reader(&bytes[..bytes.len() - 5], key, &id).is_err());
    }

    #[test]
    fn incompressible_data_stays_plain() {
        let id = BlobId::generate();
        let mut state = 1u64;
        let noise: Vec<u8> = (0..50_000)
            .map(|_| {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                (state >> 33) as u8
            })
            .collect();
        let bytes = write(&noise, 4096, true, None, &id);
        // One flag byte per block, plus header, index and footer.
        assert!(bytes.len() <= noise.len() + 13 * 5 + 48 + 16);
        let mut r = reader(&bytes, None, &id).unwrap();
        assert_eq!(read_all(&mut r, 0, noise.len() as u64).unwrap(), noise);
    }
}
