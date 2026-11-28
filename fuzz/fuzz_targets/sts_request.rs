//! STS `AssumeRoleWithWebIdentity` requests: form decoding, parameter
//! validation and `RoleArn` parsing (everything before the token is
//! validated).
#![no_main]

use libfuzzer_sys::fuzz_target;
use storage_auth::sts::{parse_request, parse_role_arn, validate_session_name};
use storage_core::types::TenantId;

fuzz_target!(|data: &[u8]| {
    let tenant = TenantId::from_raw("ten_default");
    if let Ok(request) = parse_request(data) {
        let _ = parse_role_arn(&request.role_arn, &tenant);
        let _ = validate_session_name(&request.session_name);
        let _ = format!("{request:?}");
    }
    if let Ok(raw) = std::str::from_utf8(data) {
        let _ = parse_role_arn(raw, &tenant);
    }
});
