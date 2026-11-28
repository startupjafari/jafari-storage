//! Minimal, allocation-friendly XML writer plus request-document parsing.
//!
//! Responses are written by hand to control the exact S3 wire format.
//! Request documents are parsed with quick-xml, which does not resolve
//! external entities or DTDs (no XXE), and body size is capped upstream.

use std::fmt::Write as _;
use std::time::SystemTime;

use chrono::{DateTime, Utc};
use serde::de::DeserializeOwned;

use crate::error::S3Error;

pub const S3_NAMESPACE: &str = "http://s3.amazonaws.com/doc/2006-03-01/";

pub struct XmlWriter {
    buf: String,
}

impl XmlWriter {
    pub fn new() -> Self {
        Self {
            buf: String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n"),
        }
    }

    /// Open the root element with the S3 namespace.
    pub fn root(&mut self, name: &str) {
        let _ = write!(self.buf, "<{name} xmlns=\"{S3_NAMESPACE}\">");
    }

    pub fn open(&mut self, name: &str) {
        let _ = write!(self.buf, "<{name}>");
    }

    pub fn close(&mut self, name: &str) {
        let _ = write!(self.buf, "</{name}>");
    }

    pub fn element(&mut self, name: &str, text: &str) {
        self.open(name);
        escape_into(&mut self.buf, text);
        self.close(name);
    }

    pub fn text(&mut self, text: &str) {
        escape_into(&mut self.buf, text);
    }

    pub fn element_opt(&mut self, name: &str, text: Option<&str>) {
        if let Some(text) = text {
            self.element(name, text);
        }
    }

    pub fn finish(self) -> String {
        self.buf
    }
}

fn escape_into(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => out.push(ch),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "&#x{:X};", c as u32);
            }
            c => out.push(c),
        }
    }
}

/// `2026-01-01T12:00:00.000Z`
pub fn iso8601(time: DateTime<Utc>) -> String {
    time.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// RFC 7231 HTTP-date.
pub fn http_date(time: DateTime<Utc>) -> String {
    httpdate::fmt_http_date(SystemTime::from(time))
}

pub fn quoted_etag(etag: &str) -> String {
    format!("\"{etag}\"")
}

/// Parse a request XML document into `T`.
pub fn parse<T: DeserializeOwned>(body: &[u8]) -> Result<T, S3Error> {
    let text = std::str::from_utf8(body)
        .map_err(|_| S3Error::malformed_xml("The XML you provided was not valid UTF-8."))?;
    if text.contains("<!DOCTYPE") || text.contains("<!ENTITY") {
        return Err(S3Error::malformed_xml(
            "Document type declarations are not allowed.",
        ));
    }
    quick_xml::de::from_str(text).map_err(|err| {
        tracing::debug!(error = %err, "malformed XML request body");
        S3Error::malformed_xml(
            "The XML you provided was not well-formed or did not validate against our published schema.",
        )
    })
}

// ---------------------------------------------------------------------------
// Request documents
// ---------------------------------------------------------------------------

#[derive(Debug, serde::Deserialize)]
pub struct CreateBucketConfiguration {
    #[serde(rename = "LocationConstraint")]
    pub location_constraint: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
pub struct VersioningConfiguration {
    #[serde(rename = "Status")]
    pub status: Option<String>,
    #[serde(rename = "MfaDelete")]
    pub mfa_delete: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
pub struct Delete {
    #[serde(rename = "Object", default)]
    pub objects: Vec<ObjectIdentifier>,
    #[serde(rename = "Quiet")]
    pub quiet: Option<bool>,
}

#[derive(Debug, serde::Deserialize)]
pub struct ObjectIdentifier {
    #[serde(rename = "Key")]
    pub key: String,
    #[serde(rename = "VersionId")]
    pub version_id: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
pub struct CompleteMultipartUpload {
    #[serde(rename = "Part", default)]
    pub parts: Vec<CompletedPart>,
}

#[derive(Debug, serde::Deserialize)]
pub struct CompletedPart {
    #[serde(rename = "PartNumber")]
    pub part_number: u32,
    #[serde(rename = "ETag")]
    pub etag: String,
}

#[derive(Debug, serde::Deserialize)]
pub struct Tagging {
    #[serde(rename = "TagSet")]
    pub tag_set: TagSet,
}

#[derive(Debug, serde::Deserialize)]
pub struct TagSet {
    #[serde(rename = "Tag", default)]
    pub tags: Vec<TagXml>,
}

#[derive(Debug, serde::Deserialize)]
pub struct TagXml {
    #[serde(rename = "Key")]
    pub key: String,
    #[serde(rename = "Value", default)]
    pub value: String,
}

/// `RestoreObject` body.
#[derive(Debug, serde::Deserialize)]
pub struct RestoreRequestXml {
    #[serde(rename = "Days")]
    pub days: Option<i64>,
    #[serde(rename = "GlacierJobParameters")]
    pub glacier_job_parameters: Option<GlacierJobParametersXml>,
    /// Only `SELECT` exists (restore with an S3 Select query).
    #[serde(rename = "Type")]
    pub kind: Option<String>,
    /// The tier of a `SELECT` request.
    #[serde(rename = "Tier")]
    pub tier: Option<String>,
    #[serde(rename = "SelectParameters")]
    pub select_parameters: Option<serde::de::IgnoredAny>,
    #[serde(rename = "OutputLocation")]
    pub output_location: Option<serde::de::IgnoredAny>,
}

#[derive(Debug, serde::Deserialize)]
pub struct GlacierJobParametersXml {
    #[serde(rename = "Tier")]
    pub tier: Option<String>,
}

impl RestoreRequestXml {
    /// Validate: `Days` 1..=36500, tier `Expedited` / `Standard` (default)
    /// / `Bulk`. Select restores are not implemented.
    pub fn into_request(self) -> Result<storage_core::restore::RestoreRequest, S3Error> {
        match self.kind.as_deref() {
            None => {}
            Some("SELECT") => return Err(S3Error::not_implemented("RestoreObject of type SELECT")),
            Some(_) => {
                return Err(S3Error::malformed_xml(
                    "The XML you provided was not well-formed or did not validate against our published schema.",
                ));
            }
        }
        if self.select_parameters.is_some() || self.output_location.is_some() {
            return Err(S3Error::not_implemented("RestoreObject of type SELECT"));
        }
        let tier = self
            .glacier_job_parameters
            .and_then(|p| p.tier)
            .or(self.tier);
        Ok(storage_core::restore::RestoreRequest::new(
            self.days,
            tier.as_deref(),
        )?)
    }
}

/// `PutBucketCors` body. Repeated elements may interleave (S3 accepts any
/// order), hence the `overlapped-lists` feature of quick-xml.
#[derive(Debug, serde::Deserialize)]
pub struct CorsConfigurationXml {
    #[serde(rename = "CORSRule", default)]
    pub rules: Vec<CorsRuleXml>,
}

#[derive(Debug, serde::Deserialize)]
pub struct CorsRuleXml {
    #[serde(rename = "ID")]
    pub id: Option<String>,
    #[serde(rename = "AllowedOrigin", default)]
    pub allowed_origins: Vec<String>,
    #[serde(rename = "AllowedMethod", default)]
    pub allowed_methods: Vec<String>,
    #[serde(rename = "AllowedHeader", default)]
    pub allowed_headers: Vec<String>,
    #[serde(rename = "ExposeHeader", default)]
    pub expose_headers: Vec<String>,
    #[serde(rename = "MaxAgeSeconds")]
    pub max_age_seconds: Option<u32>,
}

/// `PutBucketLifecycleConfiguration` body.
#[derive(Debug, serde::Deserialize)]
pub struct LifecycleConfigurationXml {
    #[serde(rename = "Rule", default)]
    pub rules: Vec<LifecycleRuleXml>,
}

#[derive(Debug, serde::Deserialize)]
pub struct LifecycleRuleXml {
    #[serde(rename = "ID")]
    pub id: Option<String>,
    #[serde(rename = "Status")]
    pub status: String,
    /// Legacy rule-level prefix (pre-2018 documents).
    #[serde(rename = "Prefix")]
    pub prefix: Option<String>,
    #[serde(rename = "Filter")]
    pub filter: Option<LifecycleFilterXml>,
    #[serde(rename = "Expiration")]
    pub expiration: Option<ExpirationXml>,
    #[serde(rename = "NoncurrentVersionExpiration")]
    pub noncurrent: Option<NoncurrentExpirationXml>,
    #[serde(rename = "AbortIncompleteMultipartUpload")]
    pub abort: Option<AbortIncompleteXml>,
    #[serde(rename = "Transition", default)]
    pub transitions: Vec<TransitionXml>,
    #[serde(rename = "NoncurrentVersionTransition", default)]
    pub noncurrent_transitions: Vec<NoncurrentTransitionXml>,
}

#[derive(Debug, serde::Deserialize)]
pub struct TransitionXml {
    #[serde(rename = "Days")]
    pub days: Option<u32>,
    #[serde(rename = "Date")]
    pub date: Option<String>,
    #[serde(rename = "StorageClass")]
    pub storage_class: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
pub struct NoncurrentTransitionXml {
    #[serde(rename = "NoncurrentDays")]
    pub noncurrent_days: Option<u32>,
    #[serde(rename = "NewerNoncurrentVersions")]
    pub newer_noncurrent_versions: Option<u32>,
    #[serde(rename = "StorageClass")]
    pub storage_class: Option<String>,
}

#[derive(Debug, Default, serde::Deserialize)]
pub struct LifecycleFilterXml {
    #[serde(rename = "Prefix")]
    pub prefix: Option<String>,
    #[serde(rename = "Tag")]
    pub tag: Option<TagXml>,
    #[serde(rename = "ObjectSizeGreaterThan")]
    pub size_greater_than: Option<u64>,
    #[serde(rename = "ObjectSizeLessThan")]
    pub size_less_than: Option<u64>,
    #[serde(rename = "And")]
    pub and: Option<LifecycleAndXml>,
}

#[derive(Debug, Default, serde::Deserialize)]
pub struct LifecycleAndXml {
    #[serde(rename = "Prefix")]
    pub prefix: Option<String>,
    #[serde(rename = "Tag", default)]
    pub tags: Vec<TagXml>,
    #[serde(rename = "ObjectSizeGreaterThan")]
    pub size_greater_than: Option<u64>,
    #[serde(rename = "ObjectSizeLessThan")]
    pub size_less_than: Option<u64>,
}

#[derive(Debug, serde::Deserialize)]
pub struct ExpirationXml {
    #[serde(rename = "Days")]
    pub days: Option<u32>,
    #[serde(rename = "Date")]
    pub date: Option<String>,
    #[serde(rename = "ExpiredObjectDeleteMarker")]
    pub expired_object_delete_marker: Option<bool>,
}

#[derive(Debug, serde::Deserialize)]
pub struct NoncurrentExpirationXml {
    #[serde(rename = "NoncurrentDays")]
    pub noncurrent_days: u32,
    #[serde(rename = "NewerNoncurrentVersions")]
    pub newer_noncurrent_versions: Option<u32>,
}

#[derive(Debug, serde::Deserialize)]
pub struct AbortIncompleteXml {
    #[serde(rename = "DaysAfterInitiation")]
    pub days_after_initiation: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_text() {
        let mut xml = XmlWriter::new();
        xml.element("Key", "a<b>&\"c'\u{1}");
        assert!(
            xml.finish()
                .ends_with("<Key>a&lt;b&gt;&amp;&quot;c&apos;&#x1;</Key>")
        );
    }

    #[test]
    fn parses_delete_document() {
        let doc: Delete = parse(
            br#"<Delete xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><Quiet>true</Quiet>
                <Object><Key>a</Key></Object><Object><Key>b</Key><VersionId>v1</VersionId></Object></Delete>"#,
        )
        .unwrap();
        assert_eq!(doc.objects.len(), 2);
        assert_eq!(doc.quiet, Some(true));
        assert_eq!(doc.objects[1].version_id.as_deref(), Some("v1"));
    }

    fn restore(body: &str) -> Result<storage_core::restore::RestoreRequest, S3Error> {
        parse::<RestoreRequestXml>(body.as_bytes())?.into_request()
    }

    #[test]
    fn parses_and_validates_restore_requests() {
        use storage_core::restore::RestoreTier;
        let request = restore(
            r#"<RestoreRequest xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><Days>7</Days>
               <GlacierJobParameters><Tier>Bulk</Tier></GlacierJobParameters></RestoreRequest>"#,
        )
        .unwrap();
        assert_eq!((request.days, request.tier), (7, RestoreTier::Bulk));
        let request = restore("<RestoreRequest><Days>1</Days></RestoreRequest>").unwrap();
        assert_eq!(request.tier, RestoreTier::Standard);
        // Unknown elements are ignored, like S3's optional ones.
        let request = restore(
            "<RestoreRequest><Days>36500</Days><Description>x</Description>\
             <Tier>Expedited</Tier></RestoreRequest>",
        )
        .unwrap();
        assert_eq!(
            (request.days, request.tier),
            (36_500, RestoreTier::Expedited)
        );

        let code = |body: &str| restore(body).unwrap_err().code;
        for days in ["0", "-3", "36501"] {
            assert_eq!(
                code(&format!(
                    "<RestoreRequest><Days>{days}</Days></RestoreRequest>"
                )),
                "InvalidArgument",
                "{days}"
            );
        }
        for malformed in [
            "<RestoreRequest/>",
            "<RestoreRequest><Days>seven</Days></RestoreRequest>",
            "<RestoreRequest><Days>99999999999999999999999</Days></RestoreRequest>",
            "<RestoreRequest><Days>1</Days><GlacierJobParameters><Tier>Fast</Tier>\
             </GlacierJobParameters></RestoreRequest>",
            "<RestoreRequest><Days>1</Days><Type>INVENTORY</Type></RestoreRequest>",
            "",
            "<RestoreRequest><Days>1</Days>",
        ] {
            assert_eq!(code(malformed), "MalformedXML", "{malformed}");
        }
        assert_eq!(
            code(
                "<RestoreRequest><Type>SELECT</Type><Tier>Standard</Tier>\
                 <SelectParameters><Expression>SELECT 1</Expression></SelectParameters>\
                 </RestoreRequest>"
            ),
            "NotImplemented"
        );
        assert_eq!(
            code(
                "<RestoreRequest><Days>1</Days><OutputLocation><S3><BucketName>b</BucketName>\
                 </S3></OutputLocation></RestoreRequest>"
            ),
            "NotImplemented"
        );
    }

    #[test]
    fn rejects_entities() {
        let result: Result<Delete, _> = parse(
            br#"<?xml version="1.0"?><!DOCTYPE x [<!ENTITY e SYSTEM "file:///etc/passwd">]><Delete><Object><Key>&e;</Key></Object></Delete>"#,
        );
        assert!(result.is_err());
    }

    #[test]
    fn parses_cors_with_interleaved_elements() {
        let doc: CorsConfigurationXml = parse(
            br#"<CORSConfiguration xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
                <CORSRule><ID>web</ID><AllowedOrigin>https://a.example</AllowedOrigin>
                  <AllowedMethod>GET</AllowedMethod><AllowedOrigin>https://b.example</AllowedOrigin>
                  <AllowedMethod>PUT</AllowedMethod><AllowedHeader>*</AllowedHeader>
                  <ExposeHeader>ETag</ExposeHeader><MaxAgeSeconds>3000</MaxAgeSeconds></CORSRule>
                <CORSRule><AllowedOrigin>*</AllowedOrigin><AllowedMethod>HEAD</AllowedMethod></CORSRule>
              </CORSConfiguration>"#,
        )
        .unwrap();
        assert_eq!(doc.rules.len(), 2);
        let rule = &doc.rules[0];
        assert_eq!(rule.id.as_deref(), Some("web"));
        assert_eq!(
            rule.allowed_origins,
            ["https://a.example", "https://b.example"]
        );
        assert_eq!(rule.allowed_methods, ["GET", "PUT"]);
        assert_eq!(rule.max_age_seconds, Some(3000));
        assert!(doc.rules[1].allowed_headers.is_empty());
    }

    #[test]
    fn parses_complete_multipart() {
        let doc: CompleteMultipartUpload = parse(
            br#"<CompleteMultipartUpload><Part><ETag>"abc"</ETag><PartNumber>1</PartNumber><ChecksumCRC32>x</ChecksumCRC32></Part></CompleteMultipartUpload>"#,
        )
        .unwrap();
        assert_eq!(doc.parts[0].part_number, 1);
        assert_eq!(doc.parts[0].etag, "\"abc\"");
    }
}
