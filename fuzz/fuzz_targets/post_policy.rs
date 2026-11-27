//! Browser POST policies: base64 + JSON decoding and condition checks, and
//! the signature form fields.
//!
//! Input: first line is the base64 policy, the remaining lines are
//! `name=value` form fields.
#![no_main]

use libfuzzer_sys::fuzz_target;
use storage_auth::post_policy::PostPolicy;
use storage_auth::sigv4::parse_post_signature;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let (policy, rest) = text.split_once('\n').unwrap_or((text, ""));
    let fields: Vec<(String, String)> = rest
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.to_ascii_lowercase(), v.to_owned()))
        .collect();
    let field = |name: &str| {
        fields
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    let _ = parse_post_signature(
        field("x-amz-algorithm"),
        field("x-amz-credential"),
        field("x-amz-date"),
        field("x-amz-signature"),
    );
    if let Ok(policy) = PostPolicy::decode(policy.trim()) {
        let _ = policy.content_length_range();
        let now = chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let _ = policy.check(&fields, "fuzz-bucket", now);
    }
});
