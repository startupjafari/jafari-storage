//! Erasure coding: durability policies, the stripe layout, the
//! Reed–Solomon codec and where shards go.
//!
//! A blob stored with policy `ec:K+M` is cut into stripes of `K` cells of
//! `cell_size` bytes (its stored bytes, i.e. after compression and
//! encryption; the last stripe is zero-padded). Every stripe gets `M`
//! parity cells; shard `i` (on its own node) holds cell `i` of every
//! stripe. Any `K` of the `K + M` shards rebuild the blob, so up to `M`
//! shards (nodes) can be lost. Shards `0..K` are the data itself, so a
//! read with all of them healthy decodes nothing.
//!
//! The coding math is `reed-solomon-simd` (GF(2^16), runtime SIMD
//! selection); this module only arranges cells.

use std::collections::HashMap;

use bytes::{Bytes, BytesMut};
use reed_solomon_simd::{ReedSolomonDecoder, ReedSolomonEncoder};
use storage_core::errors::{Result, StorageError};
use storage_core::ports::ErasureLayout;
use storage_core::types::BlobId;
use storage_engine::shards::{ShardGeometry, TAG_LEN, cell_tag};

use crate::placement::{self, Candidate};

/// Most shards (data + parity) a blob may have.
pub const MAX_SHARDS: u16 = 64;

/// How a blob survives node loss.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    /// `cluster.replicas` full copies (the default).
    Replicas,
    /// Reed–Solomon with `data` data shards and `parity` parity shards.
    Erasure { data: u16, parity: u16 },
}

impl Policy {
    /// `replicas`, `replicas:N` (N must be the cluster's replica count) or
    /// `ec:K+M`.
    pub fn parse(raw: &str, replicas: usize) -> std::result::Result<Self, String> {
        let raw = raw.trim();
        if raw == "replicas" {
            return Ok(Self::Replicas);
        }
        if let Some(n) = raw.strip_prefix("replicas:") {
            return match n.parse::<usize>() {
                Ok(n) if n == replicas => Ok(Self::Replicas),
                Ok(n) => Err(format!(
                    "policy {raw:?}: replicated blobs use cluster.replicas ({replicas}), not {n}"
                )),
                Err(_) => Err(format!("policy {raw:?}: invalid replica count")),
            };
        }
        let Some((k, m)) = raw.strip_prefix("ec:").and_then(|s| s.split_once('+')) else {
            return Err(format!(
                "policy {raw:?} is not one of replicas, replicas:N, ec:K+M"
            ));
        };
        let (Ok(data), Ok(parity)) = (k.trim().parse::<u16>(), m.trim().parse::<u16>()) else {
            return Err(format!("policy {raw:?}: K and M must be numbers"));
        };
        if data == 0 || parity == 0 || data + parity > MAX_SHARDS {
            return Err(format!(
                "policy {raw:?}: need K >= 1, M >= 1 and K + M <= {MAX_SHARDS}"
            ));
        }
        if !ReedSolomonEncoder::supports(data.into(), parity.into()) {
            return Err(format!("policy {raw:?} is not supported by the codec"));
        }
        Ok(Self::Erasure { data, parity })
    }
}

impl Policy {
    /// How durable the policy is, as a sort key (greater is stronger):
    /// node losses survived first (`R − 1` for `R` replicas, `M` for
    /// `ec:K+M`), then redundancy (stored bytes per byte: `R` against
    /// `(K+M)/K`), then replicas before erasure coding (cheaper reads).
    /// Distinct policies never tie, so the strongest of a set is unique.
    pub fn durability(&self, replicas: usize) -> (u32, u64, bool) {
        // Redundancy in parts per 2^20, exact enough to order K, M ≤ 64.
        const SCALE: u64 = 1 << 20;
        match *self {
            Self::Replicas => {
                let r = replicas.max(1) as u64;
                ((r - 1) as u32, r * SCALE, true)
            }
            Self::Erasure { data, parity } => (
                u32::from(parity),
                u64::from(data + parity) * SCALE / u64::from(data),
                false,
            ),
        }
    }
}

impl std::fmt::Display for Policy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Replicas => f.write_str("replicas"),
            Self::Erasure { data, parity } => write!(f, "ec:{data}+{parity}"),
        }
    }
}

/// Durability policies of the cluster.
#[derive(Debug, Clone)]
pub struct ErasureSettings {
    /// Policy for storage classes without their own.
    pub default: Policy,
    /// Per S3 storage class (`STANDARD`, `STANDARD_IA`, …).
    pub classes: HashMap<String, Policy>,
    /// Blobs whose stored size is below this stay replicated: small blobs
    /// gain little and pay a full stripe of padding per shard.
    pub min_bytes: u64,
    /// Bytes per cell (even).
    pub cell_size: u32,
    /// Shards beyond `K` that must be written before a write is
    /// acknowledged (capped at `M`).
    pub write_extra: u16,
}

impl Default for ErasureSettings {
    fn default() -> Self {
        Self {
            default: Policy::Replicas,
            classes: HashMap::new(),
            min_bytes: 1024 * 1024,
            cell_size: 256 * 1024,
            write_extra: 1,
        }
    }
}

impl ErasureSettings {
    /// The policy of a storage class.
    pub fn policy(&self, storage_class: Option<&str>) -> Policy {
        storage_class
            .and_then(|c| self.classes.get(c))
            .copied()
            .unwrap_or(self.default)
    }

    /// Shards that must be stored before a write is acknowledged.
    pub fn write_quorum(&self, data: u16, parity: u16) -> u16 {
        data + self.write_extra.min(parity)
    }

    /// The policy an existing blob should have now. A blob is one set of
    /// bytes whatever uses it (deduplication), so it gets the **most
    /// durable** policy (see [`Policy::durability`]) among the storage
    /// classes of the versions and uploads using it, renditions counting
    /// as written without a class. Blobs whose stored size is below
    /// `min_bytes` stay replicated, as at write time. `None` when nothing
    /// uses the blob (it waits for garbage collection).
    pub fn target(
        &self,
        classes: &[String],
        renditions: bool,
        stored_size: u64,
        replicas: usize,
    ) -> Option<Policy> {
        let strongest = classes
            .iter()
            .map(|c| self.policy(Some(c)))
            .chain(renditions.then(|| self.policy(None)))
            .max_by_key(|p| p.durability(replicas))?;
        Some(if stored_size < self.min_bytes {
            Policy::Replicas
        } else {
            strongest
        })
    }
}

/// Geometry of every shard of a blob.
pub fn geometry(layout: &ErasureLayout) -> ShardGeometry {
    ShardGeometry {
        cell_size: layout.cell_size as usize,
        stripes: layout.stripes(),
    }
}

/// Check a layout read from the registry before trusting it.
pub fn check_layout(blob: &BlobId, layout: &ErasureLayout) -> Result<()> {
    let ok = layout.data_shards >= 1
        && layout.parity_shards >= 1
        && layout.total_shards() <= MAX_SHARDS
        && layout.cell_size >= 2
        && layout.cell_size.is_multiple_of(2);
    if ok {
        Ok(())
    } else {
        Err(StorageError::Integrity {
            blob_id: blob.to_string(),
            detail: format!("invalid erasure layout {layout:?}"),
        })
    }
}

/// One cell with its tag, as a shard file stores it.
pub fn record(blob: &BlobId, shard: u16, stripe: u64, cell: &[u8]) -> Bytes {
    let mut out = BytesMut::with_capacity(cell.len() + TAG_LEN);
    out.extend_from_slice(cell);
    out.extend_from_slice(&cell_tag(blob, shard, stripe, cell));
    out.freeze()
}

fn codec_error(err: reed_solomon_simd::Error) -> StorageError {
    StorageError::internal(format!("erasure codec: {err}"))
}

/// Reed–Solomon encoder and decoder for one layout.
pub struct Codec {
    data: usize,
    parity: usize,
    cell: usize,
    encoder: ReedSolomonEncoder,
    decoder: ReedSolomonDecoder,
}

impl Codec {
    pub fn new(layout: &ErasureLayout) -> Result<Self> {
        let (data, parity, cell) = (
            usize::from(layout.data_shards),
            usize::from(layout.parity_shards),
            layout.cell_size as usize,
        );
        Ok(Self {
            data,
            parity,
            cell,
            encoder: ReedSolomonEncoder::new(data, parity, cell).map_err(codec_error)?,
            decoder: ReedSolomonDecoder::new(data, parity, cell).map_err(codec_error)?,
        })
    }

    /// The parity cells of a stripe (`data` cells of `cell` bytes each).
    pub fn encode(&mut self, data: &[Bytes]) -> Result<Vec<Bytes>> {
        if data.len() != self.data || data.iter().any(|c| c.len() != self.cell) {
            return Err(StorageError::internal("erasure encode: wrong stripe shape"));
        }
        for cell in data {
            self.encoder.add_original_shard(cell).map_err(codec_error)?;
        }
        let result = self.encoder.encode().map_err(codec_error)?;
        Ok(result.recovery_iter().map(Bytes::copy_from_slice).collect())
    }

    /// The data cells of a stripe from any `data` of its `data + parity`
    /// cells (`cells[i]` is cell `i`, `None` when unavailable).
    pub fn reconstruct(&mut self, cells: &[Option<Bytes>]) -> Result<Vec<Bytes>> {
        if cells.len() != self.data + self.parity {
            return Err(StorageError::internal("erasure decode: wrong stripe shape"));
        }
        if cells[..self.data].iter().all(Option::is_some) {
            return Ok(cells[..self.data].iter().flatten().cloned().collect());
        }
        let present = cells.iter().filter(|c| c.is_some()).count();
        if present < self.data {
            return Err(StorageError::internal(format!(
                "erasure decode: {present} of {} cells needed",
                self.data
            )));
        }
        for (i, cell) in cells.iter().enumerate() {
            let Some(cell) = cell else { continue };
            if i < self.data {
                self.decoder
                    .add_original_shard(i, cell)
                    .map_err(codec_error)?;
            } else {
                self.decoder
                    .add_recovery_shard(i - self.data, cell)
                    .map_err(codec_error)?;
            }
        }
        let result = self.decoder.decode().map_err(codec_error)?;
        (0..self.data)
            .map(|i| match &cells[i] {
                Some(cell) => Ok(cell.clone()),
                None => result
                    .restored_original(i)
                    .map(Bytes::copy_from_slice)
                    .ok_or_else(|| StorageError::internal("erasure decode: cell not restored")),
            })
            .collect()
    }

    /// Every cell of a stripe (data then parity) from its data cells.
    pub fn all_cells(&mut self, data: Vec<Bytes>) -> Result<Vec<Bytes>> {
        let parity = self.encode(&data)?;
        let mut cells = data;
        cells.extend(parity);
        Ok(cells)
    }
}

/// Cut stripe bytes (up to `data × cell` of them) into zero-padded cells.
pub fn cells_of(bytes: &[u8], data: usize, cell: usize) -> Vec<Bytes> {
    (0..data)
        .map(|i| {
            let start = (i * cell).min(bytes.len());
            let end = ((i + 1) * cell).min(bytes.len());
            let mut c = BytesMut::zeroed(cell);
            c[..end - start].copy_from_slice(&bytes[start..end]);
            c.freeze()
        })
        .collect()
}

/// Distinct nodes for `count` shards of `blob`: zones take turns (ordered
/// by their best node's rendezvous rank) and each turn takes the zone's
/// next best node, so shards spread as evenly over zones as the nodes
/// allow. Shard `i` goes to the `i`-th node. Fewer nodes than shards:
/// every node, once.
pub fn shard_nodes(blob: &BlobId, candidates: &[Candidate<'_>], count: usize) -> Vec<String> {
    let ranked = placement::rank(blob, candidates);
    let mut zones: Vec<(&str, Vec<&str>)> = Vec::new();
    for c in &ranked {
        match zones.iter_mut().find(|(z, _)| *z == c.zone) {
            Some((_, nodes)) => nodes.push(c.id),
            None => zones.push((c.zone, vec![c.id])),
        }
    }
    let mut chosen = Vec::with_capacity(count);
    let mut round = 0;
    while chosen.len() < count {
        let mut took = false;
        for (_, nodes) in &zones {
            if chosen.len() == count {
                break;
            }
            if let Some(id) = nodes.get(round) {
                chosen.push((*id).to_owned());
                took = true;
            }
        }
        if !took {
            break;
        }
        round += 1;
    }
    chosen
}

/// A node for a shard that needs a new home: not holding any shard of
/// the blob yet, in a zone with as few of the blob's shards as possible,
/// best rendezvous rank first. `zone_load` counts the blob's shards per
/// zone.
pub fn repair_target<'a>(
    blob: &BlobId,
    candidates: &[Candidate<'a>],
    busy: &[String],
    zone_load: &HashMap<String, usize>,
) -> Option<Candidate<'a>> {
    placement::rank(blob, candidates)
        .into_iter()
        .filter(|c| !busy.iter().any(|b| b == c.id))
        .enumerate()
        .min_by_key(|(rank, c)| (zone_load.get(c.zone).copied().unwrap_or(0), *rank))
        .map(|(_, c)| c)
}

/// Whether losing any one zone leaves at least `data` shards: no zone may
/// hold more than `parity` shards.
pub fn survives_zone_loss(shards_per_zone: &HashMap<String, usize>, parity: u16) -> bool {
    shards_per_zone.values().all(|&n| n <= usize::from(parity))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(data: u16, parity: u16, cell: u32, stored: u64) -> ErasureLayout {
        ErasureLayout {
            data_shards: data,
            parity_shards: parity,
            cell_size: cell,
            stored_size: stored,
        }
    }

    #[test]
    fn policies_parse_and_validate() {
        assert_eq!(Policy::parse("replicas", 2), Ok(Policy::Replicas));
        assert_eq!(Policy::parse("replicas:3", 3), Ok(Policy::Replicas));
        assert!(Policy::parse("replicas:3", 2).is_err());
        assert_eq!(
            Policy::parse("ec:4+2", 2),
            Ok(Policy::Erasure { data: 4, parity: 2 })
        );
        assert_eq!(
            Policy::parse(" ec:8+3 ", 2),
            Ok(Policy::Erasure { data: 8, parity: 3 })
        );
        for bad in [
            "ec:0+2", "ec:4+0", "ec:60+10", "ec:4", "ec:a+b", "raid5", "",
        ] {
            assert!(Policy::parse(bad, 2).is_err(), "{bad}");
        }
        assert_eq!(Policy::Erasure { data: 4, parity: 2 }.to_string(), "ec:4+2");

        let mut settings = ErasureSettings::default();
        settings
            .classes
            .insert("STANDARD_IA".into(), Policy::Erasure { data: 4, parity: 2 });
        assert_eq!(settings.policy(None), Policy::Replicas);
        assert_eq!(settings.policy(Some("STANDARD")), Policy::Replicas);
        assert_eq!(
            settings.policy(Some("STANDARD_IA")),
            Policy::Erasure { data: 4, parity: 2 }
        );
        assert_eq!(settings.write_quorum(4, 2), 5);
        settings.write_extra = 9;
        assert_eq!(settings.write_quorum(4, 2), 6, "capped at K + M");
    }

    #[test]
    fn shared_blobs_take_the_most_durable_policy() {
        let ec = |data, parity| Policy::Erasure { data, parity };
        let stronger = |a: Policy, b: Policy, r| a.durability(r) > b.durability(r);
        // Losses survived first.
        assert!(stronger(ec(4, 2), Policy::Replicas, 2));
        assert!(stronger(Policy::Replicas, ec(4, 2), 4));
        assert!(stronger(ec(6, 3), ec(4, 2), 2));
        // Then redundancy, then replicas over erasure coding.
        assert!(stronger(ec(4, 2), ec(8, 2), 2));
        assert!(stronger(Policy::Replicas, ec(4, 2), 3));
        assert!(stronger(ec(2, 1), ec(4, 1), 2));
        assert_eq!(ec(4, 2).durability(2), ec(4, 2).durability(2));

        let mut s = ErasureSettings {
            min_bytes: 1000,
            ..ErasureSettings::default()
        };
        s.classes.insert("STANDARD_IA".into(), ec(4, 2));
        s.classes.insert("GLACIER_IR".into(), ec(8, 3));
        let classes = |list: &[&str]| list.iter().map(|c| (*c).to_owned()).collect::<Vec<_>>();
        assert_eq!(s.target(&[], false, 5000, 2), None, "unused");
        assert_eq!(
            s.target(&classes(&["STANDARD"]), false, 5000, 2),
            Some(Policy::Replicas)
        );
        assert_eq!(s.target(&[], true, 5000, 2), Some(Policy::Replicas));
        assert_eq!(
            s.target(&classes(&["STANDARD", "STANDARD_IA"]), false, 5000, 2),
            Some(ec(4, 2))
        );
        assert_eq!(
            s.target(&classes(&["STANDARD", "STANDARD_IA"]), false, 5000, 3),
            Some(Policy::Replicas),
            "3 replicas: as many losses, more redundancy"
        );
        assert_eq!(
            s.target(&classes(&["GLACIER_IR", "STANDARD_IA"]), true, 5000, 2),
            Some(ec(8, 3))
        );
        assert_eq!(
            s.target(&classes(&["GLACIER_IR"]), false, 999, 2),
            Some(Policy::Replicas),
            "small blobs stay replicated"
        );
    }

    #[test]
    fn stripe_layout() {
        let l = layout(4, 2, 1024, 10_000);
        assert_eq!(l.stripe_bytes(), 4096);
        assert_eq!(l.stripes(), 3);
        assert_eq!(geometry(&l).file_len(), 3 * (1024 + 32));
        assert_eq!(layout(4, 2, 1024, 4096).stripes(), 1);
        assert_eq!(layout(4, 2, 1024, 4097).stripes(), 2);
        assert!(check_layout(&BlobId::generate(), &l).is_ok());
        assert!(check_layout(&BlobId::generate(), &layout(4, 2, 1023, 1)).is_err());

        let cells = cells_of(&[7u8; 2500], 4, 1024);
        assert_eq!(cells.len(), 4);
        assert!(cells.iter().all(|c| c.len() == 1024));
        assert_eq!(&cells[2][..452], &[7u8; 452][..]);
        assert!(cells[2][452..].iter().all(|b| *b == 0), "zero padding");
        assert!(cells[3].iter().all(|b| *b == 0));
    }

    #[test]
    fn any_k_cells_rebuild_the_stripe() {
        let l = layout(4, 2, 256, 1024);
        let mut codec = Codec::new(&l).unwrap();
        let bytes: Vec<u8> = (0..1000u32).map(|i| (i * 31 % 251) as u8).collect();
        let data = cells_of(&bytes, 4, 256);
        let all = codec.all_cells(data.clone()).unwrap();
        assert_eq!(all.len(), 6);
        // Every way of losing two cells still yields the data.
        for a in 0..6 {
            for b in a + 1..6 {
                let cells: Vec<Option<Bytes>> = all
                    .iter()
                    .enumerate()
                    .map(|(i, c)| (i != a && i != b).then(|| c.clone()))
                    .collect();
                assert_eq!(codec.reconstruct(&cells).unwrap(), data, "lost {a},{b}");
            }
        }
        // Three lost cells cannot be rebuilt.
        let cells: Vec<Option<Bytes>> = all
            .iter()
            .enumerate()
            .map(|(i, c)| (i > 2).then(|| c.clone()))
            .collect();
        assert!(codec.reconstruct(&cells).is_err());
    }

    #[test]
    fn corrupt_cells_are_caught_by_their_tags_not_decoded() {
        let blob = BlobId::generate();
        let cell = vec![9u8; 64];
        let rec = record(&blob, 3, 7, &cell);
        assert!(storage_engine::shards::check_record(&blob, 3, 7, &rec, 64).is_ok());
        let mut bad = rec.to_vec();
        bad[10] ^= 0x40;
        assert!(storage_engine::shards::check_record(&blob, 3, 7, &bad, 64).is_err());
        // The right bytes in the wrong place fail too.
        assert!(storage_engine::shards::check_record(&blob, 2, 7, &rec, 64).is_err());
        assert!(storage_engine::shards::check_record(&blob, 3, 8, &rec, 64).is_err());
        assert!(storage_engine::shards::check_record(&BlobId::generate(), 3, 7, &rec, 64).is_err());
    }

    fn cand(id: &'static str, zone: &'static str) -> Candidate<'static> {
        Candidate {
            id,
            zone,
            weight: 100,
        }
    }

    #[test]
    fn shards_spread_over_zones_and_distinct_nodes() {
        let nodes = [
            cand("a1", "a"),
            cand("a2", "a"),
            cand("a3", "a"),
            cand("a4", "a"),
            cand("b1", "b"),
            cand("b2", "b"),
            cand("c1", "c"),
            cand("c2", "c"),
        ];
        for _ in 0..100 {
            let blob = BlobId::generate();
            let chosen = shard_nodes(&blob, &nodes, 6);
            assert_eq!(chosen.len(), 6);
            let mut unique = chosen.clone();
            unique.sort();
            unique.dedup();
            assert_eq!(unique.len(), 6, "distinct nodes");
            let mut per_zone: HashMap<String, usize> = HashMap::new();
            for id in &chosen {
                *per_zone.entry(id[..1].to_owned()).or_default() += 1;
            }
            // Two per zone: losing a zone leaves 4 = K of 4+2.
            assert!(per_zone.values().all(|n| *n == 2), "{per_zone:?}");
            assert!(survives_zone_loss(&per_zone, 2));
            assert_eq!(shard_nodes(&blob, &nodes, 6), chosen, "deterministic");
        }
        // Fewer nodes than shards: each node once.
        assert_eq!(shard_nodes(&BlobId::generate(), &nodes[..3], 6).len(), 3);
        // Two zones cannot keep 4+2 alive through a zone loss.
        let two: HashMap<String, usize> = [("a".into(), 3), ("b".into(), 3)].into();
        assert!(!survives_zone_loss(&two, 2));

        // Repairs avoid busy nodes and loaded zones.
        let blob = BlobId::generate();
        let busy = vec!["a1".to_owned(), "a2".to_owned(), "b1".to_owned()];
        let load: HashMap<String, usize> = [("a".into(), 2), ("b".into(), 1)].into();
        let t = repair_target(&blob, &nodes, &busy, &load).unwrap();
        assert_eq!(t.zone, "c");
        assert!(repair_target(&blob, &nodes[..2], &["a1".into(), "a2".into()], &load).is_none());
    }
}
