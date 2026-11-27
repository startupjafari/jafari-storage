//! JTP FastCDC v1 — the content-defined chunking profile shared by every
//! Jafari SDK (identical boundaries in every language, so chunks dedupe
//! across clients).
//!
//! * Gear table: 256 values of SplitMix64 seeded with `0x4A61666172694344`
//!   ("JafariCD"), in order.
//! * Rolling hash: `h = (h << 1) + GEAR[byte]` (wrapping, 64 bit), reset at
//!   each chunk start; the first `min` bytes of a chunk are skipped.
//! * Cut when `h & mask == 0`, with the stricter `mask_s` (top `bits + 1`
//!   bits) before `avg` bytes and the looser `mask_l` (top `bits - 1` bits)
//!   after, `bits = log2(avg)`; a chunk never exceeds `max`.
//! * Default profile: min 256 KiB, avg 1 MiB, max 4 MiB.

/// Chunk size bounds (avg must be a power of two).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Profile {
    pub min: usize,
    pub avg: usize,
    pub max: usize,
}

impl Profile {
    pub const DEFAULT: Profile = Profile {
        min: 256 * 1024,
        avg: 1024 * 1024,
        max: 4 * 1024 * 1024,
    };
}

impl Default for Profile {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// SplitMix64 (used for the gear table and the test-vector data).
pub fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

pub const GEAR_SEED: u64 = 0x4A61_6661_7269_4344;

fn gear() -> &'static [u64; 256] {
    static GEAR: std::sync::OnceLock<[u64; 256]> = std::sync::OnceLock::new();
    GEAR.get_or_init(|| {
        let mut state = GEAR_SEED;
        let mut table = [0u64; 256];
        for slot in &mut table {
            *slot = splitmix64(&mut state);
        }
        table
    })
}

/// Length of the chunk starting at `data[0]`.
pub fn cut(data: &[u8], profile: Profile) -> usize {
    let n = data.len();
    if n <= profile.min {
        return n;
    }
    let bits = profile.avg.trailing_zeros();
    let mask_s = !0u64 << (64 - (bits + 1));
    let mask_l = !0u64 << (64 - (bits - 1));
    let end = n.min(profile.max);
    let normal = n.min(profile.avg);
    let gear = gear();
    let mut hash = 0u64;
    let mut i = profile.min;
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

/// Chunk boundaries of `data` as (offset, length).
pub fn chunks(data: &[u8], profile: Profile) -> Vec<(usize, usize)> {
    assert!(
        profile.avg.is_power_of_two() && profile.min < profile.avg && profile.avg < profile.max
    );
    let mut out = Vec::new();
    let mut offset = 0;
    while offset < data.len() {
        let len = cut(&data[offset..], profile);
        out.push((offset, len));
        offset += len;
    }
    out
}

/// Deterministic test data: little-endian SplitMix64 words from `seed`.
pub fn test_data(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed;
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        out.extend_from_slice(&splitmix64(&mut state).to_le_bytes());
    }
    out.truncate(len);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMALL: Profile = Profile {
        min: 4096,
        avg: 16384,
        max: 65536,
    };

    #[test]
    fn matches_the_shared_vectors() {
        let vectors: serde_json::Value =
            serde_json::from_str(include_str!("../../cdc-vectors.json")).unwrap();
        assert_eq!(
            vectors["gear"][0].as_str().unwrap(),
            format!("{:016x}", gear()[0])
        );
        assert_eq!(
            vectors["gear"][255].as_str().unwrap(),
            format!("{:016x}", gear()[255])
        );
        for case in vectors["cases"].as_array().unwrap() {
            let p = &case["profile"];
            let profile = Profile {
                min: p["min"].as_u64().unwrap() as usize,
                avg: p["avg"].as_u64().unwrap() as usize,
                max: p["max"].as_u64().unwrap() as usize,
            };
            let data = test_data(
                case["seed"].as_u64().unwrap(),
                case["length"].as_u64().unwrap() as usize,
            );
            let got = chunks(&data, profile);
            let lengths: Vec<u64> = got.iter().map(|(_, l)| *l as u64).collect();
            let expected: Vec<u64> = case["lengths"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_u64().unwrap())
                .collect();
            assert_eq!(lengths, expected, "{}", case["name"]);
            let hashes: Vec<String> = got
                .iter()
                .map(|&(o, l)| blake3::hash(&data[o..o + l]).to_hex().to_string())
                .collect();
            let expected: Vec<&str> = case["blake3"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect();
            assert_eq!(hashes, expected, "{}", case["name"]);
        }
    }

    #[test]
    fn bounds_and_locality() {
        let data = test_data(7, 2_000_000);
        let cuts = chunks(&data, SMALL);
        assert_eq!(cuts.iter().map(|c| c.1).sum::<usize>(), data.len());
        for &(_, len) in &cuts[..cuts.len() - 1] {
            assert!((SMALL.min..=SMALL.max).contains(&len), "{len}");
        }
        // An insertion only changes the chunks around it.
        let mut edited = data.clone();
        edited.splice(1_000_000..1_000_000, b"inserted bytes".iter().copied());
        let before: std::collections::HashSet<_> = cuts
            .iter()
            .map(|&(o, l)| blake3::hash(&data[o..o + l]))
            .collect();
        let after = chunks(&edited, SMALL);
        let shared = after
            .iter()
            .filter(|&&(o, l)| before.contains(&blake3::hash(&edited[o..o + l])))
            .count();
        assert!(
            shared + 3 >= after.len(),
            "{shared} of {} shared",
            after.len()
        );
    }

    /// Regenerates `sdks/cdc-vectors.json` (run with `--ignored`).
    #[test]
    #[ignore]
    fn write_vectors() {
        let cases = [
            ("small-1MiB", 1u64, 1_048_576usize, SMALL),
            ("small-odd", 2, 200_003, SMALL),
            ("default-6MiB", 3, 6 * 1024 * 1024, Profile::DEFAULT),
        ];
        let json = serde_json::json!({
            "spec": "JTP FastCDC v1 (see sdks/rust/src/cdc.rs and docs/protocols/JTP-SPEC.md)",
            "gearSeed": format!("{GEAR_SEED:016x}"),
            "gear": gear().iter().map(|g| format!("{g:016x}")).collect::<Vec<_>>(),
            "cases": cases.iter().map(|(name, seed, len, p)| {
                let data = test_data(*seed, *len);
                let cuts = chunks(&data, *p);
                serde_json::json!({
                    "name": name, "seed": seed, "length": len,
                    "profile": { "min": p.min, "avg": p.avg, "max": p.max },
                    "lengths": cuts.iter().map(|c| c.1).collect::<Vec<_>>(),
                    "blake3": cuts.iter().map(|&(o, l)| blake3::hash(&data[o..o + l]).to_hex().to_string()).collect::<Vec<_>>(),
                })
            }).collect::<Vec<_>>(),
        });
        std::fs::write(
            concat!(env!("CARGO_MANIFEST_DIR"), "/../cdc-vectors.json"),
            serde_json::to_string_pretty(&json).unwrap(),
        )
        .unwrap();
    }
}
