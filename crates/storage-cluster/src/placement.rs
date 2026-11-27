//! Where copies of a blob should live: weighted rendezvous hashing over
//! the eligible nodes, spreading copies across zones first.
//!
//! Rendezvous (highest-random-weight) hashing is stable: adding or removing
//! a node only moves the copies that node gains or loses, and every node
//! computes the same answer without coordination.

use storage_core::types::BlobId;

#[derive(Debug, Clone, Copy)]
pub struct Candidate<'a> {
    pub id: &'a str,
    pub zone: &'a str,
    pub weight: u32,
}

/// Weighted rendezvous score of `node` for `blob` (higher wins).
pub fn score(blob: &BlobId, node: &str, weight: u32) -> f64 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(blob.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(node.as_bytes());
    let digest = hasher.finalize();
    let x = u64::from_le_bytes(digest.as_bytes()[..8].try_into().expect("8 bytes"));
    // Uniform in (0, 1); -w / ln(u) gives each node a share proportional to w.
    let u = (x as f64 + 1.0) / (u64::MAX as f64 + 2.0);
    -f64::from(weight.max(1)) / u.ln()
}

/// Candidates in preference order for `blob`.
pub fn rank<'a>(blob: &BlobId, candidates: &[Candidate<'a>]) -> Vec<Candidate<'a>> {
    let mut scored: Vec<(f64, Candidate<'a>)> = candidates
        .iter()
        .map(|c| (score(blob, c.id, c.weight), *c))
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.id.cmp(b.1.id)));
    scored.into_iter().map(|(_, c)| c).collect()
}

/// The `replicas` nodes that should hold `blob`: the best-ranked node of
/// each zone first, then the next best overall.
pub fn desired(blob: &BlobId, candidates: &[Candidate<'_>], replicas: usize) -> Vec<String> {
    let ranked = rank(blob, candidates);
    let mut chosen: Vec<&str> = Vec::with_capacity(replicas);
    let mut zones: Vec<&str> = Vec::new();
    for c in &ranked {
        if chosen.len() == replicas {
            break;
        }
        if !zones.contains(&c.zone) {
            zones.push(c.zone);
            chosen.push(c.id);
        }
    }
    for c in &ranked {
        if chosen.len() == replicas {
            break;
        }
        if !chosen.contains(&c.id) {
            chosen.push(c.id);
        }
    }
    chosen.into_iter().map(str::to_owned).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nodes() -> Vec<Candidate<'static>> {
        vec![
            Candidate {
                id: "a1",
                zone: "a",
                weight: 100,
            },
            Candidate {
                id: "a2",
                zone: "a",
                weight: 100,
            },
            Candidate {
                id: "b1",
                zone: "b",
                weight: 100,
            },
            Candidate {
                id: "c1",
                zone: "c",
                weight: 100,
            },
        ]
    }

    #[test]
    fn spreads_across_zones_and_is_stable() {
        let all = nodes();
        for _ in 0..200 {
            let blob = BlobId::generate();
            let d = desired(&blob, &all, 3);
            assert_eq!(d.len(), 3);
            let zones: std::collections::HashSet<char> =
                d.iter().map(|id| id.chars().next().unwrap()).collect();
            assert_eq!(zones.len(), 3, "one copy per zone: {d:?}");
            assert_eq!(d, desired(&blob, &all, 3), "deterministic");
            // Removing a node that is not chosen changes nothing.
            let unused: Vec<Candidate> = all
                .iter()
                .copied()
                .filter(|c| d.contains(&c.id.to_owned()) || c.zone != "a")
                .collect();
            assert_eq!(desired(&blob, &unused, 3), d);
        }
        // Fewer nodes than replicas: everyone.
        assert_eq!(desired(&BlobId::generate(), &all[..2], 3).len(), 2);
    }

    #[test]
    fn weights_shift_the_share() {
        let nodes = [
            Candidate {
                id: "small",
                zone: "z",
                weight: 100,
            },
            Candidate {
                id: "big",
                zone: "z",
                weight: 300,
            },
        ];
        let big = (0..4000)
            .filter(|_| desired(&BlobId::generate(), &nodes, 1)[0] == "big")
            .count();
        assert!((2700..3300).contains(&big), "{big}");
    }
}
