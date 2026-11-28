//! Bucket policy documents: parsing, validation and evaluation.
#![no_main]

use libfuzzer_sys::fuzz_target;
use storage_auth::S3Action;
use storage_auth::bucket_policy::{BucketPolicy, RequestFacts, resource_arn};

fuzz_target!(|data: &[u8]| {
    let Ok(document) = std::str::from_utf8(data) else {
        return;
    };
    let Ok(policy) = BucketPolicy::parse("fuzz-bucket", document) else {
        return;
    };
    let resource = resource_arn("fuzz-bucket", Some("a/b.txt"));
    for action in [
        S3Action::GetObject,
        S3Action::PutObject,
        S3Action::ListBucket,
    ] {
        for (key, role_arn, session_arn) in [
            (None, None, None),
            (Some("AKIAFUZZ"), None, None),
            (
                Some("JTFUZZ"),
                Some("arn:jafari:iam::ten_default:role/ci"),
                Some("arn:jafari:sts::ten_default:assumed-role/ci/run"),
            ),
        ] {
            let _ = policy.evaluate(&RequestFacts {
                access_key_id: key,
                role_arn,
                session_arn,
                action,
                resource: &resource,
                source_ip: Some("10.1.2.3".parse().unwrap()),
                secure_transport: key.is_some(),
                referer: Some("https://example.com/page"),
                user_agent: Some("fuzz"),
                prefix: Some("a/"),
            });
        }
    }
});
