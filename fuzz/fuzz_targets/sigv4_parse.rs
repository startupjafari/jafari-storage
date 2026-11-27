//! SigV4: Authorization header and presigned query parsing, then
//! verification (canonical request construction) with a fixed secret.
//!
//! Input: first line is the request URI, the remaining lines are headers.
#![no_main]

use libfuzzer_sys::fuzz_target;
use storage_auth::sigv4::{self, PayloadMode, VerifyOptions};

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let (uri, rest) = text.split_once('\n').unwrap_or((text, ""));
    let mut builder = http::Request::builder().method("PUT").uri(uri.trim());
    if builder.uri_ref().is_none() {
        return;
    }
    for (name, value) in storage_s3::fuzzing::header_map(rest).iter() {
        builder = builder.header(name, value);
    }
    let Ok(request) = builder.body(()) else {
        return;
    };
    let (parts, ()) = request.into_parts();
    if let Some(claim) = parts
        .headers
        .get("x-amz-content-sha256")
        .and_then(|v| v.to_str().ok())
    {
        let _ = PayloadMode::parse(claim);
    }
    if let Ok(Some(signed)) = sigv4::parse(&parts) {
        let options = VerifyOptions {
            region: signed.scope.region.clone(),
            service: "s3",
            max_skew: chrono::Duration::minutes(15),
            now: signed.timestamp,
        };
        let _ = sigv4::verify(&parts, &signed, "fuzz-secret-key-0123456789", &options);
    }
});
