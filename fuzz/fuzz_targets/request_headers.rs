//! Request routing and header parsing: path-style and virtual-hosted-style
//! targets (`Host`), ranges, copy-source ranges, conditional headers,
//! preconditions, user metadata, tagging, and operation identification.
//!
//! Input: first line `METHOD URI`, the remaining lines are headers.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let (first, rest) = text.split_once('\n').unwrap_or((text, ""));
    let (method, uri) = first.split_once(' ').unwrap_or(("GET", first));
    let headers = storage_s3::fuzzing::header_map(rest);
    storage_s3::fuzzing::request_headers(&headers);
    storage_s3::fuzzing::request_target(method.as_bytes(), uri.trim(), &headers);
});
