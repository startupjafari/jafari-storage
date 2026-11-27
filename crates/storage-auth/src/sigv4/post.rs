//! SigV4 signatures of browser-based (HTML form) POST uploads.
//!
//! The browser cannot sign the request itself, so the application signs the
//! base64-encoded *policy document* instead and embeds the signature in the
//! form: `x-amz-signature = hex(HMAC-SHA256(signing_key, policy_base64))`.
//! The policy (see [`crate::post_policy`]) then constrains what the form may
//! upload.

use chrono::{DateTime, Utc};

use super::{
    ALGORITHM, AuthError, CredentialScope, SigningContext, VerifyOptions, constant_time_eq,
    hmac_sha256, parse_amz_date, parse_credential, signing_key,
};

/// Longest a POST policy may stay valid after its signing date. SigV4 keys
/// are scoped to a day, and S3 presigned URLs are capped at 7 days; the same
/// bound keeps leaked forms from living forever.
pub const MAX_POST_POLICY_LIFETIME_SECS: i64 = 7 * 24 * 3600;

/// The signature fields of a POST form, parsed but not yet verified.
#[derive(Debug, Clone)]
pub struct PostSignature {
    pub access_key_id: String,
    pub scope: CredentialScope,
    pub amz_date: String,
    pub timestamp: DateTime<Utc>,
    pub signature: String,
}

/// Parse the `x-amz-algorithm`, `x-amz-credential`, `x-amz-date` and
/// `x-amz-signature` form fields.
pub fn parse_post_signature(
    algorithm: Option<&str>,
    credential: Option<&str>,
    amz_date: Option<&str>,
    signature: Option<&str>,
) -> Result<PostSignature, AuthError> {
    match algorithm {
        Some(ALGORITHM) => {}
        Some(other) => {
            return Err(AuthError::Unsupported(format!(
                "x-amz-algorithm '{other}' is not supported; use {ALGORITHM}"
            )));
        }
        None => {
            return Err(AuthError::Malformed(
                "the form must contain an x-amz-algorithm field".into(),
            ));
        }
    }
    let (Some(credential), Some(amz_date), Some(signature)) = (credential, amz_date, signature)
    else {
        return Err(AuthError::Malformed(
            "the form must contain x-amz-credential, x-amz-date and x-amz-signature fields".into(),
        ));
    };
    let (access_key_id, scope) = parse_credential(credential)?;
    let timestamp = parse_amz_date(amz_date)?;
    Ok(PostSignature {
        access_key_id,
        scope,
        amz_date: amz_date.to_owned(),
        timestamp,
        signature: signature.to_owned(),
    })
}

/// Sign a base64-encoded policy, as an application does when it prepares a
/// form (`x-amz-signature`).
pub fn sign_post_policy(secret: &str, scope: &CredentialScope, policy_base64: &str) -> String {
    hex::encode(hmac_sha256(
        &signing_key(secret, scope),
        policy_base64.as_bytes(),
    ))
}

/// Verify the signature over `policy_base64` (exactly as sent in the form).
///
/// Expiry is enforced by the policy's own `expiration`, checked together with
/// the conditions; `policy_expiration` is passed here only to bound its
/// distance from the signing date.
pub fn verify_post_signature(
    signed: &PostSignature,
    policy_base64: &str,
    policy_expiration: DateTime<Utc>,
    secret: &str,
    options: &VerifyOptions,
) -> Result<SigningContext, AuthError> {
    if signed.scope.service != options.service {
        return Err(AuthError::Malformed(format!(
            "credential scope service must be '{}'",
            options.service
        )));
    }
    if signed.scope.region != options.region {
        return Err(AuthError::WrongRegion {
            expected: options.region.clone(),
            got: signed.scope.region.clone(),
        });
    }
    if !signed.amz_date.starts_with(&signed.scope.date) {
        return Err(AuthError::Malformed(
            "credential scope date does not match x-amz-date".into(),
        ));
    }
    // The signature is checked before anything the policy says, so a tampered
    // policy is always reported as a signature mismatch.
    let key = signing_key(secret, &signed.scope);
    let expected = hex::encode(hmac_sha256(&key, policy_base64.as_bytes()));
    if !constant_time_eq(&expected, &signed.signature) {
        tracing::debug!(access_key_id = %signed.access_key_id, "POST policy signature mismatch");
        return Err(AuthError::SignatureDoesNotMatch);
    }
    if signed.timestamp - options.max_skew > options.now {
        return Err(AuthError::AccessDenied(
            "the policy is not yet valid".into(),
        ));
    }
    if (policy_expiration - signed.timestamp).num_seconds() > MAX_POST_POLICY_LIFETIME_SECS {
        return Err(AuthError::AccessDenied(
            "the policy expiration is more than 7 days after x-amz-date".into(),
        ));
    }
    Ok(SigningContext {
        key,
        amz_date: signed.amz_date.clone(),
        scope: signed.scope.render(),
        seed_signature: signed.signature.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";

    /// The worked example of "Example: Browser-Based Upload using HTTP POST
    /// (Using AWS Signature Version 4)" in the Amazon S3 documentation.
    const AWS_POLICY: &str = "eyAiZXhwaXJhdGlvbiI6ICIyMDE1LTEyLTMwVDEyOjAwOjAwLjAwMFoiLA0KICAiY29uZGl0aW9ucyI6IFsNCiAgICB7ImJ1Y2tldCI6ICJzaWd2NGV4YW1wbGVidWNrZXQifSwNCiAgICBbInN0YXJ0cy13aXRoIiwgIiRrZXkiLCAidXNlci91c2VyMS8iXSwNCiAgICB7ImFjbCI6ICJwdWJsaWMtcmVhZCJ9LA0KICAgIHsic3VjY2Vzc19hY3Rpb25fcmVkaXJlY3QiOiAiaHR0cDovL3NpZ3Y0ZXhhbXBsZWJ1Y2tldC5zMy5hbWF6b25hd3MuY29tL3N1Y2Nlc3NmdWxfdXBsb2FkLmh0bWwifSwNCiAgICBbInN0YXJ0cy13aXRoIiwgIiRDb250ZW50LVR5cGUiLCAiaW1hZ2UvIl0sDQogICAgeyJ4LWFtei1tZXRhLXV1aWQiOiAiMTQzNjUxMjM2NTEyNzQifSwNCiAgICB7IngtYW16LXNlcnZlci1zaWRlLWVuY3J5cHRpb24iOiAiQUVTMjU2In0sDQogICAgWyJzdGFydHMtd2l0aCIsICIkeC1hbXotbWV0YS10YWciLCAiIl0sDQoNCiAgICB7IngtYW16LWNyZWRlbnRpYWwiOiAiQUtJQUlPU0ZPRE5ON0VYQU1QTEUvMjAxNTEyMjkvdXMtZWFzdC0xL3MzL2F3czRfcmVxdWVzdCJ9LA0KICAgIHsieC1hbXotYWxnb3JpdGhtIjogIkFXUzQtSE1BQy1TSEEyNTYifSwNCiAgICB7IngtYW16LWRhdGUiOiAiMjAxNTEyMjlUMDAwMDAwWiIgfQ0KICBdDQp9";
    const AWS_SIGNATURE: &str = "8afdbf4008c03f22c2cd3cdb72e4afbb1f6a588f3255ac628749a66d7f09699e";

    fn options(now: &str) -> VerifyOptions {
        VerifyOptions {
            region: "us-east-1".into(),
            service: "s3",
            max_skew: chrono::Duration::minutes(15),
            now: DateTime::parse_from_rfc3339(now).unwrap().into(),
        }
    }

    fn signed(signature: &str) -> PostSignature {
        parse_post_signature(
            Some(ALGORITHM),
            Some("AKIAIOSFODNN7EXAMPLE/20151229/us-east-1/s3/aws4_request"),
            Some("20151229T000000Z"),
            Some(signature),
        )
        .unwrap()
    }

    fn expiration() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2015-12-30T12:00:00Z")
            .unwrap()
            .into()
    }

    #[test]
    fn aws_documentation_example_verifies() {
        verify_post_signature(
            &signed(AWS_SIGNATURE),
            AWS_POLICY,
            expiration(),
            SECRET,
            &options("2015-12-29T10:00:00Z"),
        )
        .unwrap();
    }

    #[test]
    fn signing_matches_the_documented_signature() {
        assert_eq!(
            sign_post_policy(SECRET, &signed(AWS_SIGNATURE).scope, AWS_POLICY),
            AWS_SIGNATURE
        );
    }

    #[test]
    fn tampering_is_detected() {
        let opts = options("2015-12-29T10:00:00Z");
        let mut wrong = AWS_SIGNATURE.to_owned();
        wrong.replace_range(0..1, "9");
        assert_eq!(
            verify_post_signature(&signed(&wrong), AWS_POLICY, expiration(), SECRET, &opts)
                .unwrap_err(),
            AuthError::SignatureDoesNotMatch
        );
        let altered = format!("{AWS_POLICY}A");
        assert_eq!(
            verify_post_signature(
                &signed(AWS_SIGNATURE),
                &altered,
                expiration(),
                SECRET,
                &opts
            )
            .unwrap_err(),
            AuthError::SignatureDoesNotMatch
        );
        assert_eq!(
            verify_post_signature(
                &signed(AWS_SIGNATURE),
                AWS_POLICY,
                expiration(),
                "another-secret",
                &opts
            )
            .unwrap_err(),
            AuthError::SignatureDoesNotMatch
        );
    }

    #[test]
    fn scope_and_lifetime_are_checked() {
        let mut opts = options("2015-12-29T10:00:00Z");
        opts.region = "eu-central-1".into();
        assert!(matches!(
            verify_post_signature(
                &signed(AWS_SIGNATURE),
                AWS_POLICY,
                expiration(),
                SECRET,
                &opts
            ),
            Err(AuthError::WrongRegion { .. })
        ));
        let opts = options("2015-12-28T10:00:00Z");
        assert!(matches!(
            verify_post_signature(
                &signed(AWS_SIGNATURE),
                AWS_POLICY,
                expiration(),
                SECRET,
                &opts
            ),
            Err(AuthError::AccessDenied(_))
        ));
        let opts = options("2015-12-29T10:00:00Z");
        let far = expiration() + chrono::Duration::days(30);
        assert!(matches!(
            verify_post_signature(&signed(AWS_SIGNATURE), AWS_POLICY, far, SECRET, &opts),
            Err(AuthError::AccessDenied(_))
        ));
    }

    #[test]
    fn form_fields_are_required() {
        assert!(matches!(
            parse_post_signature(
                None,
                Some("a/20151229/us-east-1/s3/aws4_request"),
                Some("20151229T000000Z"),
                Some("x")
            ),
            Err(AuthError::Malformed(_))
        ));
        assert!(matches!(
            parse_post_signature(Some("AWS4-ECDSA-P256-SHA256"), None, None, None),
            Err(AuthError::Unsupported(_))
        ));
        assert!(matches!(
            parse_post_signature(
                Some(ALGORITHM),
                Some("bad"),
                Some("20151229T000000Z"),
                Some("x")
            ),
            Err(AuthError::Malformed(_))
        ));
    }
}
