//! CDC profile benchmark: how much of a file's second version a delta
//! upload reuses, and at what cost in chunks, for candidate chunking
//! profiles.
//!
//! ```text
//! benchmarks/cdc/make-corpora.sh /tmp/corpora
//! cargo run --release -p jafari-sdk --example cdc_profiles -- /tmp/corpora
//! ```
//!
//! For every pair `NAME.v1` / `NAME.v2` in the directory and every profile:
//! the chunks of v2 whose BLAKE3 already occurs among v1's chunks are reused
//! (not uploaded); the rest is uploaded. Transfer cost adds the manifest
//! (each chunk is listed in `chunks/query` and `delta/commit`) and one HTTP
//! request per uploaded chunk. Chunking throughput is measured on the
//! largest v1 file (boundaries only, best of three).
//!
//! The JTP FastCDC v1 profile is computed with the SDK's own chunker; the
//! candidates use the same algorithm with other sizes and normalization
//! levels (checked against the SDK for v1's parameters).

use std::collections::HashSet;
use std::time::Instant;

use jafari_sdk::cdc;

/// Bytes per chunk entry in `chunks/query` plus `delta/commit` JSON.
const MANIFEST_BYTES_PER_CHUNK: u64 = 2 * 90;
/// Request and response overhead of one `PUT /jtp/v1/chunks/{hash}`
/// (SigV4 headers, status line).
const REQUEST_BYTES: u64 = 1024;

#[derive(Clone, Copy)]
struct Candidate {
    name: &'static str,
    min: usize,
    avg: usize,
    max: usize,
    /// FastCDC normalization level (v1 = 1); `None` = fixed-size blocks.
    level: Option<u32>,
}

const KIB: usize = 1024;
const MIB: usize = 1024 * 1024;

const CANDIDATES: &[Candidate] = &[
    Candidate {
        name: "fixed 1M",
        min: MIB,
        avg: MIB,
        max: MIB,
        level: None,
    },
    Candidate {
        name: "64K/256K/1M",
        min: 64 * KIB,
        avg: 256 * KIB,
        max: MIB,
        level: Some(1),
    },
    Candidate {
        name: "128K/512K/2M",
        min: 128 * KIB,
        avg: 512 * KIB,
        max: 2 * MIB,
        level: Some(1),
    },
    Candidate {
        name: "v1 256K/1M/4M",
        min: 256 * KIB,
        avg: MIB,
        max: 4 * MIB,
        level: Some(1),
    },
    Candidate {
        name: "256K/1M/4M nl0",
        min: 256 * KIB,
        avg: MIB,
        max: 4 * MIB,
        level: Some(0),
    },
    Candidate {
        name: "256K/1M/4M nl2",
        min: 256 * KIB,
        avg: MIB,
        max: 4 * MIB,
        level: Some(2),
    },
    Candidate {
        name: "128K/1M/4M nl2",
        min: 128 * KIB,
        avg: MIB,
        max: 4 * MIB,
        level: Some(2),
    },
    Candidate {
        name: "512K/2M/8M",
        min: 512 * KIB,
        avg: 2 * MIB,
        max: 8 * MIB,
        level: Some(1),
    },
];

fn gear() -> [u64; 256] {
    let mut state = cdc::GEAR_SEED;
    let mut table = [0u64; 256];
    for slot in &mut table {
        *slot = cdc::splitmix64(&mut state);
    }
    table
}

/// Length of the chunk at `data[0]` (JTP FastCDC with a normalization level).
fn cut(data: &[u8], c: Candidate, gear: &[u64; 256]) -> usize {
    let n = data.len();
    let Some(level) = c.level else {
        return n.min(c.avg);
    };
    if n <= c.min {
        return n;
    }
    let bits = c.avg.trailing_zeros();
    let mask_s = !0u64 << (64 - (bits + level));
    let mask_l = !0u64 << (64 - (bits - level));
    let end = n.min(c.max);
    let normal = n.min(c.avg);
    let mut hash = 0u64;
    let mut i = c.min;
    while i < normal {
        hash = (hash << 1).wrapping_add(gear[data[i] as usize]);
        if hash & mask_s == 0 {
            return i + 1;
        }
        i += 1;
    }
    while i < end {
        hash = (hash << 1).wrapping_add(gear[data[i] as usize]);
        if hash & mask_l == 0 {
            return i + 1;
        }
        i += 1;
    }
    end
}

fn chunks(data: &[u8], c: Candidate, gear: &[u64; 256]) -> Vec<(usize, usize)> {
    if c.name.starts_with("v1") {
        // The SDK's chunker, exactly as clients run it.
        return cdc::chunks(data, cdc::Profile::DEFAULT);
    }
    let mut out = Vec::new();
    let mut offset = 0;
    while offset < data.len() {
        let len = cut(&data[offset..], c, gear);
        out.push((offset, len));
        offset += len;
    }
    out
}

#[derive(Default, Clone, Copy)]
struct Outcome {
    size: u64,
    chunks: u64,
    reused_bytes: u64,
    uploaded_chunks: u64,
}

impl Outcome {
    fn uploaded_bytes(&self) -> u64 {
        self.size - self.reused_bytes
    }

    fn overhead(&self) -> u64 {
        self.chunks * MANIFEST_BYTES_PER_CHUNK + self.uploaded_chunks * REQUEST_BYTES
    }

    fn transfer(&self) -> u64 {
        self.uploaded_bytes() + self.overhead()
    }

    fn add(&mut self, o: Outcome) {
        self.size += o.size;
        self.chunks += o.chunks;
        self.reused_bytes += o.reused_bytes;
        self.uploaded_chunks += o.uploaded_chunks;
    }
}

fn evaluate(v1: &[u8], v2: &[u8], c: Candidate, gear: &[u64; 256]) -> Outcome {
    let known: HashSet<[u8; 32]> = chunks(v1, c, gear)
        .into_iter()
        .map(|(o, l)| *blake3::hash(&v1[o..o + l]).as_bytes())
        .collect();
    let mut out = Outcome {
        size: v2.len() as u64,
        ..Outcome::default()
    };
    // A chunk repeated within v2 is uploaded once.
    let mut sent: HashSet<[u8; 32]> = HashSet::new();
    for (o, l) in chunks(v2, c, gear) {
        let h = *blake3::hash(&v2[o..o + l]).as_bytes();
        out.chunks += 1;
        if known.contains(&h) || !sent.insert(h) {
            out.reused_bytes += l as u64;
        } else {
            out.uploaded_chunks += 1;
        }
    }
    out
}

fn mib(b: u64) -> String {
    format!("{:.2}", b as f64 / MIB as f64)
}

fn main() {
    let dir = std::env::args()
        .nth(1)
        .expect("usage: cdc_profiles CORPUS_DIR (see benchmarks/cdc/make-corpora.sh)");
    let gear = gear();
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .expect("corpus directory")
        .filter_map(|e| {
            let name = e.ok()?.file_name().into_string().ok()?;
            name.strip_suffix(".v1").map(str::to_owned)
        })
        .collect();
    names.sort();

    let mut totals = vec![Outcome::default(); CANDIDATES.len()];
    let mut largest: Vec<u8> = Vec::new();
    for name in &names {
        let v1 = std::fs::read(format!("{dir}/{name}.v1")).expect("v1");
        let Ok(v2) = std::fs::read(format!("{dir}/{name}.v2")) else {
            continue;
        };
        println!(
            "\n### {name} ({} MiB → {} MiB)\n",
            mib(v1.len() as u64),
            mib(v2.len() as u64)
        );
        println!(
            "| Profile | Chunks (v2) | Mean chunk | Reused | Uploaded MiB | Overhead KiB | Transfer vs full |"
        );
        println!("|---|---:|---:|---:|---:|---:|---:|");
        for (i, &c) in CANDIDATES.iter().enumerate() {
            let o = evaluate(&v1, &v2, c, &gear);
            totals[i].add(o);
            println!(
                "| {} | {} | {} KiB | {:.1} % | {} | {:.1} | {:.1} % |",
                c.name,
                o.chunks,
                o.size / o.chunks.max(1) / 1024,
                100.0 * o.reused_bytes as f64 / o.size.max(1) as f64,
                mib(o.uploaded_bytes()),
                o.overhead() as f64 / 1024.0,
                100.0 * o.transfer() as f64 / o.size.max(1) as f64,
            );
        }
        if v1.len() > largest.len() {
            largest = v1;
        }
    }

    // The generalized chunker matches the SDK's for v1's parameters.
    let v1_like = Candidate {
        name: "check",
        ..CANDIDATES[3]
    };
    let mut offset = 0;
    for (o, l) in cdc::chunks(&largest, cdc::Profile::DEFAULT) {
        assert_eq!(o, offset);
        assert_eq!(l, cut(&largest[o..], v1_like, &gear), "chunker mismatch");
        offset += l;
    }

    println!("\n### All corpora\n");
    println!(
        "| Profile | Chunks | Mean chunk | Reused | Transfer MiB | Transfer vs full | Chunking MiB/s |"
    );
    println!("|---|---:|---:|---:|---:|---:|---:|");
    for (i, &c) in CANDIDATES.iter().enumerate() {
        let o = totals[i];
        let mut best = f64::MAX;
        for _ in 0..3 {
            let started = Instant::now();
            let n = chunks(&largest, c, &gear).len();
            std::hint::black_box(n);
            best = best.min(started.elapsed().as_secs_f64());
        }
        let speed = if c.level.is_some() {
            format!("{:.0}", largest.len() as f64 / MIB as f64 / best)
        } else {
            "—".to_owned() // no content to scan
        };
        println!(
            "| {} | {} | {} KiB | {:.1} % | {} | {:.1} % | {speed} |",
            c.name,
            o.chunks,
            o.size / o.chunks.max(1) / 1024,
            100.0 * o.reused_bytes as f64 / o.size.max(1) as f64,
            mib(o.transfer()),
            100.0 * o.transfer() as f64 / o.size.max(1) as f64,
        );
    }
    let started = Instant::now();
    std::hint::black_box(blake3::hash(&largest));
    println!(
        "\nBLAKE3 over the same file: {:.0} MiB/s (single thread).",
        largest.len() as f64 / MIB as f64 / started.elapsed().as_secs_f64()
    );
}
