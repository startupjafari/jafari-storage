//! Canonical request construction.

use std::borrow::Cow;

use http::request::Parts;
use percent_encoding::percent_decode_str;

/// RFC 3986 encoding as SigV4 defines it: everything except unreserved
/// characters is `%XX`-encoded (upper-case hex). `/` is kept in paths.
pub fn uri_encode(input: &[u8], encode_slash: bool) -> String {
    let mut out = String::with_capacity(input.len() * 3 / 2);
    for &byte in input {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            b'/' if !encode_slash => out.push('/'),
            _ => {
                out.push('%');
                out.push_str(&format!("{byte:02X}"));
            }
        }
    }
    out
}

/// Percent-decode (no `+` → space translation, matching AWS clients).
pub(crate) fn decode(raw: &str) -> String {
    percent_decode_str(raw).decode_utf8_lossy().into_owned()
}

fn decode_bytes(raw: &str) -> Cow<'_, [u8]> {
    percent_decode_str(raw).into()
}

fn canonical_uri(raw_path: &str) -> String {
    if raw_path.is_empty() {
        return "/".to_owned();
    }
    // S3 does not normalise paths: decode once and re-encode once, so any
    // equivalent client encoding of the same key yields the same result.
    uri_encode(&decode_bytes(raw_path), false)
}

fn canonical_query(raw_query: &str, presigned: bool) -> String {
    let mut pairs: Vec<(String, String)> = raw_query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            (
                uri_encode(&decode_bytes(k), true),
                uri_encode(&decode_bytes(v), true),
            )
        })
        .filter(|(k, _)| !(presigned && k == "X-Amz-Signature"))
        .collect();
    pairs.sort();
    pairs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

/// Trim and collapse runs of spaces/tabs into one space.
fn canonical_header_value(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for ch in text.trim_matches(|c| c == ' ' || c == '\t').chars() {
        if ch == ' ' || ch == '\t' {
            pending_space = true;
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(ch);
        }
    }
    out
}

pub fn canonical_request(
    parts: &Parts,
    signed_headers: &[String],
    payload_hash: &str,
    presigned: bool,
) -> String {
    let mut headers = String::new();
    for name in signed_headers {
        let values: Vec<String> = parts
            .headers
            .get_all(name.as_str())
            .iter()
            .map(|v| canonical_header_value(v.as_bytes()))
            .collect();
        let value = if values.is_empty() && name == "host" {
            // HTTP/2 carries the host in the :authority pseudo-header.
            parts
                .uri
                .authority()
                .map(|a| a.as_str().to_owned())
                .unwrap_or_default()
        } else {
            values.join(",")
        };
        headers.push_str(name);
        headers.push(':');
        headers.push_str(&value);
        headers.push('\n');
    }
    format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        parts.method.as_str(),
        canonical_uri(parts.uri.path()),
        canonical_query(parts.uri.query().unwrap_or(""), presigned),
        headers,
        signed_headers.join(";"),
        payload_hash
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_like_aws() {
        assert_eq!(uri_encode(b"a b+c/d~e", false), "a%20b%2Bc/d~e");
        assert_eq!(uri_encode(b"a/b", true), "a%2Fb");
        assert_eq!(
            uri_encode("ключ".as_bytes(), false),
            "%D0%BA%D0%BB%D1%8E%D1%87"
        );
    }

    #[test]
    fn query_is_sorted_and_reencoded() {
        assert_eq!(
            canonical_query("uploads&prefix=a%2Fb&list-type=2", false),
            "list-type=2&prefix=a%2Fb&uploads="
        );
        assert_eq!(canonical_query("X-Amz-Signature=abc&b=1", true), "b=1");
    }

    #[test]
    fn header_values_are_normalised() {
        assert_eq!(canonical_header_value(b"  a   b \t c  "), "a b c");
    }
}
