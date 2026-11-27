//! Hashing throughput on the write path (every upload computes BLAKE3 and
//! MD5, plus SHA-256 / a CRC when the client asks).

use std::hint::black_box;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use storage_checksum::{ChecksumHasher, blake3_hex, md5, sha256};
use storage_core::types::ChecksumAlgorithm;

fn hashing(c: &mut Criterion) {
    let data = vec![0x5au8; 4 * 1024 * 1024];
    let mut group = c.benchmark_group("hash-4MiB");
    group.throughput(Throughput::Bytes(data.len() as u64));
    group.bench_function("blake3", |b| b.iter(|| blake3_hex(black_box(&data))));
    group.bench_function("md5", |b| b.iter(|| md5(black_box(&data))));
    group.bench_function("sha256", |b| b.iter(|| sha256(black_box(&data))));
    for algorithm in [
        ChecksumAlgorithm::Crc32,
        ChecksumAlgorithm::Crc32c,
        ChecksumAlgorithm::Crc64Nvme,
        ChecksumAlgorithm::Sha1,
    ] {
        group.bench_function(algorithm.as_str(), |b| {
            b.iter(|| {
                let mut hasher = ChecksumHasher::new(algorithm);
                hasher.update(black_box(&data));
                hasher.finalize_raw()
            })
        });
    }
    group.finish();
}

criterion_group!(benches, hashing);
criterion_main!(benches);
