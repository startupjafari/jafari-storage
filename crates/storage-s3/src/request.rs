//! Request target parsing and operation identification.

use http::{HeaderMap, Method, StatusCode, Uri};
use percent_encoding::percent_decode_str;
use storage_auth::S3Action;

use crate::error::S3Error;

/// Path prefixes owned by Jafari protocols on the data-plane listener.
/// The matching bucket names are reserved in the core.
pub const RESERVED_PATH_PREFIXES: &[&str] = &["/jtp/", "/jafari/"];

/// Decoded query parameters in request order.
#[derive(Debug, Default, Clone)]
pub struct Query(Vec<(String, String)>);

impl Query {
    pub(crate) fn parse(raw: &str) -> Result<Self, S3Error> {
        let mut pairs = Vec::new();
        for pair in raw.split('&').filter(|p| !p.is_empty()) {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            pairs.push((decode(k)?, decode(v)?));
        }
        Ok(Self(pairs))
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    pub fn has(&self, name: &str) -> bool {
        self.0.iter().any(|(k, _)| k == name)
    }

    /// Parse an optional numeric parameter.
    pub fn number<T: std::str::FromStr>(&self, name: &str) -> Result<Option<T>, S3Error> {
        self.get(name)
            .map(|v| {
                v.parse().map_err(|_| {
                    S3Error::invalid_argument(format!("{name} must be a non-negative integer"))
                })
            })
            .transpose()
    }
}

fn decode(raw: &str) -> Result<String, S3Error> {
    percent_decode_str(raw)
        .decode_utf8()
        .map(|s| s.into_owned())
        .map_err(|_| {
            S3Error::new(
                StatusCode::BAD_REQUEST,
                "InvalidURI",
                "Couldn't parse the specified URI.",
            )
        })
}

/// Bucket, key and sub-resources addressed by a request (path-style).
#[derive(Debug, Clone)]
pub struct Target {
    pub bucket: Option<String>,
    pub key: Option<String>,
    pub query: Query,
}

impl Target {
    pub fn parse(uri: &Uri) -> Result<Self, S3Error> {
        let path = uri.path();
        let path = path.strip_prefix('/').unwrap_or(path);
        let (bucket, key) = match path.split_once('/') {
            Some((bucket, key)) => (bucket, key),
            None => (path, ""),
        };
        Ok(Self {
            bucket: (!bucket.is_empty()).then(|| decode(bucket)).transpose()?,
            key: (!key.is_empty()).then(|| decode(key)).transpose()?,
            query: Query::parse(uri.query().unwrap_or(""))?,
        })
    }

    pub fn resource(&self) -> String {
        match (&self.bucket, &self.key) {
            (Some(b), Some(k)) => format!("/{b}/{k}"),
            (Some(b), None) => format!("/{b}"),
            _ => "/".to_owned(),
        }
    }

    pub fn bucket(&self) -> &str {
        self.bucket.as_deref().unwrap_or_default()
    }

    pub fn key(&self) -> &str {
        self.key.as_deref().unwrap_or_default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    ListBuckets,
    CreateBucket,
    DeleteBucket,
    HeadBucket,
    GetBucketLocation,
    GetBucketVersioning,
    PutBucketVersioning,
    GetBucketCors,
    PutBucketCors,
    DeleteBucketCors,
    GetBucketPolicy,
    PutBucketPolicy,
    DeleteBucketPolicy,
    GetBucketLifecycle,
    PutBucketLifecycle,
    DeleteBucketLifecycle,
    ListObjects,
    ListObjectsV2,
    ListObjectVersions,
    ListMultipartUploads,
    DeleteObjects,
    PostObject,
    PutObject,
    CopyObject,
    GetObject,
    HeadObject,
    DeleteObject,
    GetObjectTagging,
    PutObjectTagging,
    DeleteObjectTagging,
    CreateMultipartUpload,
    UploadPart,
    CompleteMultipartUpload,
    AbortMultipartUpload,
    ListParts,
    /// A bucket sub-resource we do not store yet; reads answer "not configured".
    UnconfiguredBucketSubresource(&'static str),
}

/// Bucket sub-resources that are recognised but not configurable yet, with
/// the error S3 returns when they are absent.
const UNCONFIGURED: &[(&str, &str, &str)] = &[
    ("tagging", "NoSuchTagSet", "The TagSet does not exist"),
    (
        "website",
        "NoSuchWebsiteConfiguration",
        "The specified bucket does not have a website configuration",
    ),
    (
        "encryption",
        "ServerSideEncryptionConfigurationNotFoundError",
        "The server side encryption configuration was not found",
    ),
    (
        "object-lock",
        "ObjectLockConfigurationNotFoundError",
        "Object Lock configuration does not exist for this bucket",
    ),
    (
        "replication",
        "ReplicationConfigurationNotFoundError",
        "The replication configuration was not found",
    ),
];

pub fn unconfigured_error(subresource: &str) -> S3Error {
    UNCONFIGURED
        .iter()
        .find(|(name, _, _)| *name == subresource)
        .map(|(_, code, message)| S3Error::new(StatusCode::NOT_FOUND, code, *message))
        .unwrap_or_else(|| S3Error::not_implemented(subresource))
}

const UNSUPPORTED_BUCKET: &[&str] = &[
    "acl",
    "logging",
    "notification",
    "accelerate",
    "requestPayment",
    "ownershipControls",
    "publicAccessBlock",
    "intelligent-tiering",
    "inventory",
    "metrics",
    "analytics",
    "metadataTable",
    "session",
];
const UNSUPPORTED_OBJECT: &[&str] = &[
    "acl",
    "retention",
    "legal-hold",
    "torrent",
    "restore",
    "select",
    "attributes",
    "renameObject",
];

impl Operation {
    pub fn identify(
        method: &Method,
        target: &Target,
        headers: &HeaderMap,
    ) -> Result<Self, S3Error> {
        let q = &target.query;
        let not_allowed = || {
            S3Error::new(
                StatusCode::METHOD_NOT_ALLOWED,
                "MethodNotAllowed",
                "The specified method is not allowed against this resource.",
            )
        };
        let op = match (&target.bucket, &target.key) {
            (None, _) => match *method {
                Method::GET => Self::ListBuckets,
                _ => return Err(not_allowed()),
            },
            (Some(_), None) => {
                if let Some(sub) = UNSUPPORTED_BUCKET.iter().find(|s| q.has(s)) {
                    return Err(S3Error::not_implemented(&format!("bucket ?{sub}")));
                }
                if q.has("policy") {
                    return match *method {
                        Method::GET => Ok(Self::GetBucketPolicy),
                        Method::PUT => Ok(Self::PutBucketPolicy),
                        Method::DELETE => Ok(Self::DeleteBucketPolicy),
                        _ => Err(not_allowed()),
                    };
                }
                if q.has("lifecycle") {
                    return match *method {
                        Method::GET => Ok(Self::GetBucketLifecycle),
                        Method::PUT => Ok(Self::PutBucketLifecycle),
                        Method::DELETE => Ok(Self::DeleteBucketLifecycle),
                        _ => Err(not_allowed()),
                    };
                }
                if q.has("cors") {
                    return match *method {
                        Method::GET => Ok(Self::GetBucketCors),
                        Method::PUT => Ok(Self::PutBucketCors),
                        Method::DELETE => Ok(Self::DeleteBucketCors),
                        _ => Err(not_allowed()),
                    };
                }
                if let Some((sub, _, _)) = UNCONFIGURED.iter().find(|(s, _, _)| q.has(s)) {
                    return match *method {
                        Method::GET => Ok(Self::UnconfiguredBucketSubresource(sub)),
                        _ => Err(S3Error::not_implemented(&format!("bucket ?{sub}"))),
                    };
                }
                match *method {
                    Method::GET if q.has("versioning") => Self::GetBucketVersioning,
                    Method::GET if q.has("location") => Self::GetBucketLocation,
                    Method::GET if q.has("versions") => Self::ListObjectVersions,
                    Method::GET if q.has("uploads") => Self::ListMultipartUploads,
                    Method::GET if q.get("list-type") == Some("2") => Self::ListObjectsV2,
                    Method::GET => Self::ListObjects,
                    Method::PUT if q.has("versioning") => Self::PutBucketVersioning,
                    Method::PUT => Self::CreateBucket,
                    Method::HEAD => Self::HeadBucket,
                    Method::DELETE => Self::DeleteBucket,
                    Method::POST if q.has("delete") => Self::DeleteObjects,
                    Method::POST => Self::PostObject,
                    _ => return Err(not_allowed()),
                }
            }
            (Some(_), Some(_)) => {
                if let Some(sub) = UNSUPPORTED_OBJECT.iter().find(|s| q.has(s)) {
                    return Err(S3Error::not_implemented(&format!("object ?{sub}")));
                }
                let copy = headers.contains_key("x-amz-copy-source");
                match *method {
                    Method::PUT if q.has("tagging") => Self::PutObjectTagging,
                    Method::PUT if q.has("partNumber") && q.has("uploadId") => {
                        if copy {
                            return Err(S3Error::not_implemented("UploadPartCopy"));
                        }
                        Self::UploadPart
                    }
                    Method::PUT if copy => Self::CopyObject,
                    Method::PUT => Self::PutObject,
                    Method::GET if q.has("tagging") => Self::GetObjectTagging,
                    Method::GET if q.has("uploadId") => Self::ListParts,
                    Method::GET => Self::GetObject,
                    Method::HEAD => Self::HeadObject,
                    Method::DELETE if q.has("tagging") => Self::DeleteObjectTagging,
                    Method::DELETE if q.has("uploadId") => Self::AbortMultipartUpload,
                    Method::DELETE => Self::DeleteObject,
                    Method::POST if q.has("uploads") => Self::CreateMultipartUpload,
                    Method::POST if q.has("uploadId") => Self::CompleteMultipartUpload,
                    _ => return Err(not_allowed()),
                }
            }
        };
        Ok(op)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::ListBuckets => "ListBuckets",
            Self::CreateBucket => "CreateBucket",
            Self::DeleteBucket => "DeleteBucket",
            Self::HeadBucket => "HeadBucket",
            Self::GetBucketLocation => "GetBucketLocation",
            Self::GetBucketVersioning => "GetBucketVersioning",
            Self::PutBucketVersioning => "PutBucketVersioning",
            Self::GetBucketCors => "GetBucketCors",
            Self::PutBucketCors => "PutBucketCors",
            Self::DeleteBucketCors => "DeleteBucketCors",
            Self::GetBucketPolicy => "GetBucketPolicy",
            Self::PutBucketPolicy => "PutBucketPolicy",
            Self::DeleteBucketPolicy => "DeleteBucketPolicy",
            Self::GetBucketLifecycle => "GetBucketLifecycleConfiguration",
            Self::PutBucketLifecycle => "PutBucketLifecycleConfiguration",
            Self::DeleteBucketLifecycle => "DeleteBucketLifecycle",
            Self::ListObjects => "ListObjects",
            Self::ListObjectsV2 => "ListObjectsV2",
            Self::ListObjectVersions => "ListObjectVersions",
            Self::ListMultipartUploads => "ListMultipartUploads",
            Self::DeleteObjects => "DeleteObjects",
            Self::PostObject => "PostObject",
            Self::PutObject => "PutObject",
            Self::CopyObject => "CopyObject",
            Self::GetObject => "GetObject",
            Self::HeadObject => "HeadObject",
            Self::DeleteObject => "DeleteObject",
            Self::GetObjectTagging => "GetObjectTagging",
            Self::PutObjectTagging => "PutObjectTagging",
            Self::DeleteObjectTagging => "DeleteObjectTagging",
            Self::CreateMultipartUpload => "CreateMultipartUpload",
            Self::UploadPart => "UploadPart",
            Self::CompleteMultipartUpload => "CompleteMultipartUpload",
            Self::AbortMultipartUpload => "AbortMultipartUpload",
            Self::ListParts => "ListParts",
            Self::UnconfiguredBucketSubresource(_) => "GetBucketSubresource",
        }
    }

    /// The IAM-style action checked before execution.
    pub fn action(self, query: &Query) -> S3Action {
        let versioned = query.has("versionId");
        match self {
            Self::ListBuckets => S3Action::ListAllMyBuckets,
            Self::CreateBucket => S3Action::CreateBucket,
            Self::DeleteBucket => S3Action::DeleteBucket,
            Self::HeadBucket | Self::ListObjects | Self::ListObjectsV2 => S3Action::ListBucket,
            Self::GetBucketLocation => S3Action::GetBucketLocation,
            Self::GetBucketVersioning => S3Action::GetBucketVersioning,
            Self::PutBucketVersioning => S3Action::PutBucketVersioning,
            Self::GetBucketCors => S3Action::GetBucketCors,
            // S3 authorizes DeleteBucketCors with s3:PutBucketCORS as well.
            Self::PutBucketCors | Self::DeleteBucketCors => S3Action::PutBucketCors,
            Self::GetBucketPolicy => S3Action::GetBucketPolicy,
            Self::PutBucketPolicy => S3Action::PutBucketPolicy,
            Self::DeleteBucketPolicy => S3Action::DeleteBucketPolicy,
            Self::GetBucketLifecycle => S3Action::GetLifecycleConfiguration,
            // S3 authorizes DeleteBucketLifecycle with s3:PutLifecycleConfiguration.
            Self::PutBucketLifecycle | Self::DeleteBucketLifecycle => {
                S3Action::PutLifecycleConfiguration
            }
            Self::ListObjectVersions => S3Action::ListBucketVersions,
            Self::ListMultipartUploads => S3Action::ListBucketMultipartUploads,
            Self::DeleteObjects | Self::DeleteObject if versioned => S3Action::DeleteObjectVersion,
            Self::DeleteObjects | Self::DeleteObject => S3Action::DeleteObject,
            Self::PutObject
            | Self::PostObject
            | Self::CopyObject
            | Self::CreateMultipartUpload
            | Self::UploadPart
            | Self::CompleteMultipartUpload => S3Action::PutObject,
            Self::GetObject | Self::HeadObject if versioned => S3Action::GetObjectVersion,
            Self::GetObject | Self::HeadObject => S3Action::GetObject,
            Self::GetObjectTagging => S3Action::GetObjectTagging,
            Self::PutObjectTagging => S3Action::PutObjectTagging,
            Self::DeleteObjectTagging => S3Action::DeleteObjectTagging,
            Self::AbortMultipartUpload => S3Action::AbortMultipartUpload,
            Self::ListParts => S3Action::ListMultipartUploadParts,
            Self::UnconfiguredBucketSubresource(_) => S3Action::ListBucket,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(uri: &str) -> Target {
        Target::parse(&uri.parse().unwrap()).unwrap()
    }

    #[test]
    fn parses_path_style_targets() {
        let t = target("/bucket/dir/sub%20dir/file%2Bname.txt?versionId=abc");
        assert_eq!(t.bucket(), "bucket");
        assert_eq!(t.key(), "dir/sub dir/file+name.txt");
        assert_eq!(t.query.get("versionId"), Some("abc"));
        let t = target("/bucket/");
        assert_eq!(t.key, None);
        let t = target("/bucket//leading");
        assert_eq!(t.key(), "/leading");
        let t = target("/");
        assert_eq!(t.bucket, None);
    }

    #[test]
    fn identifies_operations() {
        let h = HeaderMap::new();
        let id = |m: Method, uri: &str| Operation::identify(&m, &target(uri), &h).unwrap();
        assert_eq!(id(Method::GET, "/"), Operation::ListBuckets);
        assert_eq!(id(Method::GET, "/b?list-type=2"), Operation::ListObjectsV2);
        assert_eq!(id(Method::GET, "/b"), Operation::ListObjects);
        assert_eq!(id(Method::POST, "/b?delete"), Operation::DeleteObjects);
        assert_eq!(id(Method::POST, "/b"), Operation::PostObject);
        assert_eq!(
            id(Method::POST, "/b/k?uploads"),
            Operation::CreateMultipartUpload
        );
        assert_eq!(
            id(Method::PUT, "/b/k?partNumber=1&uploadId=x"),
            Operation::UploadPart
        );
        assert_eq!(
            id(Method::DELETE, "/b/k?uploadId=x"),
            Operation::AbortMultipartUpload
        );
        assert_eq!(
            id(Method::GET, "/b?website"),
            Operation::UnconfiguredBucketSubresource("website")
        );
        assert_eq!(
            id(Method::PUT, "/b?lifecycle"),
            Operation::PutBucketLifecycle
        );
        assert_eq!(id(Method::GET, "/b?policy"), Operation::GetBucketPolicy);
        assert_eq!(id(Method::PUT, "/b?policy"), Operation::PutBucketPolicy);
        assert_eq!(
            id(Method::DELETE, "/b?policy"),
            Operation::DeleteBucketPolicy
        );
        assert_eq!(id(Method::GET, "/b?cors"), Operation::GetBucketCors);
        assert_eq!(id(Method::PUT, "/b?cors"), Operation::PutBucketCors);
        assert_eq!(id(Method::DELETE, "/b?cors"), Operation::DeleteBucketCors);
        let mut copy = HeaderMap::new();
        copy.insert("x-amz-copy-source", "/a/b".parse().unwrap());
        assert_eq!(
            Operation::identify(&Method::PUT, &target("/b/k"), &copy).unwrap(),
            Operation::CopyObject
        );
    }
}
