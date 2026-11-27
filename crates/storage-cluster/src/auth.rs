//! Authentication between nodes: every internal request carries
//! `x-jafari-cluster: <node id>:<unix ms>:<hex HMAC-SHA256>` over
//! `METHOD\npath?query\n<unix ms>\n<node id>` with the cluster secret.
//! Requests older than five minutes (or from the future) are refused.

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use subtle::ConstantTimeEq;

pub const HEADER: &str = "x-jafari-cluster";
const MAX_SKEW_MS: i64 = 5 * 60 * 1000;

fn mac(secret: &[u8], method: &str, path: &str, ts: i64, node: &str) -> Vec<u8> {
    let mut m = <Hmac<Sha256> as KeyInit>::new_from_slice(secret).expect("any key size");
    m.update(format!("{method}\n{path}\n{ts}\n{node}").as_bytes());
    m.finalize().into_bytes().to_vec()
}

pub fn sign(secret: &[u8], node: &str, method: &str, path: &str) -> String {
    let ts = chrono::Utc::now().timestamp_millis();
    format!(
        "{node}:{ts}:{}",
        hex::encode(mac(secret, method, path, ts, node))
    )
}

/// The calling node's id when the header is valid.
pub fn verify(secret: &[u8], header: &str, method: &str, path: &str) -> Option<String> {
    let mut parts = header.rsplitn(3, ':');
    let sig = hex::decode(parts.next()?).ok()?;
    let ts: i64 = parts.next()?.parse().ok()?;
    let node = parts.next()?;
    if (chrono::Utc::now().timestamp_millis() - ts).abs() > MAX_SKEW_MS {
        return None;
    }
    let expected = mac(secret, method, path, ts, node);
    bool::from(expected.ct_eq(&sig)).then(|| node.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signatures_bind_method_path_and_node() {
        let h = sign(b"secret", "n1", "GET", "/internal/v1/blobs/x?offset=1");
        assert_eq!(
            verify(b"secret", &h, "GET", "/internal/v1/blobs/x?offset=1").as_deref(),
            Some("n1")
        );
        assert!(verify(b"other", &h, "GET", "/internal/v1/blobs/x?offset=1").is_none());
        assert!(verify(b"secret", &h, "DELETE", "/internal/v1/blobs/x?offset=1").is_none());
        assert!(verify(b"secret", &h, "GET", "/internal/v1/blobs/y").is_none());
        let forged = h.replacen("n1", "n2", 1);
        assert!(verify(b"secret", &forged, "GET", "/internal/v1/blobs/x?offset=1").is_none());
        let old = format!(
            "n1:{}:{}",
            0,
            hex::encode(mac(b"secret", "GET", "/p", 0, "n1"))
        );
        assert!(verify(b"secret", &old, "GET", "/p").is_none(), "replayed");
    }
}
