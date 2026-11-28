//! Get/Put/DeleteBucketLifecycle(Configuration).

use axum::body::Body;
use axum::response::Response;
use chrono::{DateTime, Utc};
use http::StatusCode;
use storage_core::bucket::lifecycle::{
    Expiration, LifecycleConfiguration, LifecycleFilter, LifecycleRule, NoncurrentExpiration,
    NoncurrentTransition, Transition, TransitionTime,
};
use storage_core::types::Tag;

use super::{Call, empty_response, xml_response};
use crate::auth::{prepare_payload, read_small_body};
use crate::error::S3Error;
use crate::xml::{self, LifecycleConfigurationXml, LifecycleRuleXml, XmlWriter};

const MAX_LIFECYCLE_DOCUMENT: usize = 256 * 1024;

fn tag(t: xml::TagXml) -> Tag {
    Tag {
        key: t.key,
        value: t.value,
    }
}

fn parse_date(raw: &str) -> Result<DateTime<Utc>, S3Error> {
    DateTime::parse_from_rfc3339(raw.trim())
        .map(|d| d.with_timezone(&Utc))
        .map_err(|_| S3Error::invalid_argument("'Date' must be in ISO 8601 format"))
}

/// Lifecycle documents may name only storage classes Jafari knows.
fn storage_class(raw: Option<String>, action: &str) -> Result<String, S3Error> {
    let class = raw
        .map(|c| c.trim().to_owned())
        .filter(|c| !c.is_empty())
        .ok_or_else(|| S3Error::malformed_xml(format!("{action} needs a StorageClass")))?;
    if !storage_core::storage_class::is_known(&class) {
        return Err(S3Error::malformed_xml(format!(
            "{action} names an unknown StorageClass"
        )));
    }
    Ok(class)
}

fn convert_transitions(
    transitions: Vec<xml::TransitionXml>,
    noncurrent: Vec<xml::NoncurrentTransitionXml>,
) -> Result<(Vec<Transition>, Vec<NoncurrentTransition>), S3Error> {
    let current = transitions
        .into_iter()
        .map(|t| {
            let when = match (t.days, t.date) {
                (Some(days), None) => TransitionTime::Days(days),
                (None, Some(date)) => TransitionTime::Date(parse_date(&date)?),
                _ => {
                    return Err(S3Error::malformed_xml(
                        "Transition needs exactly one of Days or Date",
                    ));
                }
            };
            Ok(Transition {
                when,
                storage_class: storage_class(t.storage_class, "Transition")?,
            })
        })
        .collect::<Result<_, _>>()?;
    let noncurrent = noncurrent
        .into_iter()
        .map(|t| {
            Ok::<_, S3Error>(NoncurrentTransition {
                days: t.noncurrent_days.ok_or_else(|| {
                    S3Error::malformed_xml("NoncurrentVersionTransition needs NoncurrentDays")
                })?,
                newer_noncurrent_versions: t.newer_noncurrent_versions,
                storage_class: storage_class(t.storage_class, "NoncurrentVersionTransition")?,
            })
        })
        .collect::<Result<_, _>>()?;
    Ok((current, noncurrent))
}

pub(crate) fn convert_rule(rule: LifecycleRuleXml) -> Result<LifecycleRule, S3Error> {
    let (transitions, noncurrent_transitions) =
        convert_transitions(rule.transitions, rule.noncurrent_transitions)?;
    let enabled = match rule.status.as_str() {
        "Enabled" => true,
        "Disabled" => false,
        _ => return Err(S3Error::malformed_xml("Status must be Enabled or Disabled")),
    };
    let legacy_prefix = rule.prefix.is_some();
    let filter = match (rule.prefix, rule.filter) {
        (Some(_), Some(_)) => {
            return Err(S3Error::malformed_xml(
                "A rule may contain either Prefix or Filter, not both",
            ));
        }
        (Some(prefix), None) => LifecycleFilter {
            prefix,
            ..Default::default()
        },
        (None, None) => LifecycleFilter::default(),
        (None, Some(f)) => {
            let and = f.and.unwrap_or_default();
            let mut tags: Vec<Tag> = and.tags.into_iter().map(tag).collect();
            tags.extend(f.tag.map(tag));
            LifecycleFilter {
                prefix: f.prefix.or(and.prefix).unwrap_or_default(),
                tags,
                size_greater_than: f.size_greater_than.or(and.size_greater_than),
                size_less_than: f.size_less_than.or(and.size_less_than),
            }
        }
    };
    let expiration = match rule.expiration {
        None => None,
        Some(e) => Some(match (e.days, e.date, e.expired_object_delete_marker) {
            (Some(days), None, None | Some(false)) => Expiration::Days(days),
            (None, Some(date), None | Some(false)) => Expiration::Date(parse_date(&date)?),
            (None, None, Some(true)) => Expiration::ExpiredObjectDeleteMarker,
            _ => {
                return Err(S3Error::malformed_xml(
                    "Expiration needs exactly one of Days, Date or ExpiredObjectDeleteMarker",
                ));
            }
        }),
    };
    Ok(LifecycleRule {
        // S3 assigns an ID to rules that have none.
        id: Some(
            rule.id
                .filter(|id| !id.is_empty())
                .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string()),
        ),
        enabled,
        filter,
        legacy_prefix,
        expiration,
        noncurrent_expiration: rule.noncurrent.map(|n| NoncurrentExpiration {
            days: n.noncurrent_days,
            newer_noncurrent_versions: n.newer_noncurrent_versions,
        }),
        abort_incomplete_multipart_days: rule.abort.map(|a| a.days_after_initiation),
        transitions,
        noncurrent_transitions,
    })
}

pub async fn put_bucket_lifecycle(call: Call<'_>, body: Body) -> Result<Response, S3Error> {
    let payload = prepare_payload(body, call.ctx.headers(), call.auth)?;
    let body = read_small_body(payload, MAX_LIFECYCLE_DOCUMENT).await?;
    let document: LifecycleConfigurationXml = xml::parse(&body)?;
    let config = LifecycleConfiguration {
        rules: document
            .rules
            .into_iter()
            .map(convert_rule)
            .collect::<Result<_, _>>()?,
    };
    call.ctx
        .core()
        .put_bucket_lifecycle(call.rc, call.ctx.target.bucket(), &config)
        .await?;
    Ok(empty_response(StatusCode::OK))
}

fn write_filter(out: &mut XmlWriter, f: &LifecycleFilter) {
    let criteria = usize::from(!f.prefix.is_empty())
        + f.tags.len()
        + usize::from(f.size_greater_than.is_some())
        + usize::from(f.size_less_than.is_some());
    out.open("Filter");
    if criteria > 1 {
        out.open("And");
    }
    if !f.prefix.is_empty() || criteria == 0 {
        out.element("Prefix", &f.prefix);
    }
    for t in &f.tags {
        write_tag(out, t);
    }
    if let Some(gt) = f.size_greater_than {
        out.element("ObjectSizeGreaterThan", &gt.to_string());
    }
    if let Some(lt) = f.size_less_than {
        out.element("ObjectSizeLessThan", &lt.to_string());
    }
    if criteria > 1 {
        out.close("And");
    }
    out.close("Filter");
}

fn write_tag(out: &mut XmlWriter, tag: &Tag) {
    out.open("Tag");
    out.element("Key", &tag.key);
    out.element("Value", &tag.value);
    out.close("Tag");
}

pub async fn get_bucket_lifecycle(call: Call<'_>) -> Result<Response, S3Error> {
    let config = call
        .ctx
        .core()
        .get_bucket_lifecycle(call.rc, call.ctx.target.bucket())
        .await?
        .ok_or_else(|| {
            S3Error::new(
                StatusCode::NOT_FOUND,
                "NoSuchLifecycleConfiguration",
                "The lifecycle configuration does not exist",
            )
        })?;
    let mut out = XmlWriter::new();
    out.root("LifecycleConfiguration");
    for rule in &config.rules {
        out.open("Rule");
        out.element_opt("ID", rule.id.as_deref());
        if rule.legacy_prefix {
            out.element("Prefix", &rule.filter.prefix);
        } else {
            write_filter(&mut out, &rule.filter);
        }
        out.element("Status", if rule.enabled { "Enabled" } else { "Disabled" });
        match &rule.expiration {
            Some(Expiration::Days(days)) => {
                out.open("Expiration");
                out.element("Days", &days.to_string());
                out.close("Expiration");
            }
            Some(Expiration::Date(date)) => {
                out.open("Expiration");
                out.element("Date", &xml::iso8601(*date));
                out.close("Expiration");
            }
            Some(Expiration::ExpiredObjectDeleteMarker) => {
                out.open("Expiration");
                out.element("ExpiredObjectDeleteMarker", "true");
                out.close("Expiration");
            }
            None => {}
        }
        for t in &rule.transitions {
            out.open("Transition");
            match t.when {
                TransitionTime::Days(days) => out.element("Days", &days.to_string()),
                TransitionTime::Date(date) => out.element("Date", &xml::iso8601(date)),
            }
            out.element("StorageClass", &t.storage_class);
            out.close("Transition");
        }
        for t in &rule.noncurrent_transitions {
            out.open("NoncurrentVersionTransition");
            out.element("NoncurrentDays", &t.days.to_string());
            if let Some(keep) = t.newer_noncurrent_versions {
                out.element("NewerNoncurrentVersions", &keep.to_string());
            }
            out.element("StorageClass", &t.storage_class);
            out.close("NoncurrentVersionTransition");
        }
        if let Some(n) = &rule.noncurrent_expiration {
            out.open("NoncurrentVersionExpiration");
            out.element("NoncurrentDays", &n.days.to_string());
            if let Some(keep) = n.newer_noncurrent_versions {
                out.element("NewerNoncurrentVersions", &keep.to_string());
            }
            out.close("NoncurrentVersionExpiration");
        }
        if let Some(days) = rule.abort_incomplete_multipart_days {
            out.open("AbortIncompleteMultipartUpload");
            out.element("DaysAfterInitiation", &days.to_string());
            out.close("AbortIncompleteMultipartUpload");
        }
        out.close("Rule");
    }
    out.close("LifecycleConfiguration");
    Ok(xml_response(StatusCode::OK, out.finish()))
}

pub async fn delete_bucket_lifecycle(call: Call<'_>) -> Result<Response, S3Error> {
    call.ctx
        .core()
        .delete_bucket_lifecycle(call.rc, call.ctx.target.bucket())
        .await?;
    Ok(empty_response(StatusCode::NO_CONTENT))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(doc: &str) -> Result<LifecycleConfiguration, S3Error> {
        let document: LifecycleConfigurationXml = xml::parse(doc.as_bytes())?;
        Ok(LifecycleConfiguration {
            rules: document
                .rules
                .into_iter()
                .map(convert_rule)
                .collect::<Result<_, _>>()?,
        })
    }

    #[test]
    fn parses_minio_js_document() {
        // What minio-js setBucketLifecycle sends for StudentHub's stories TTL.
        let config = parse(
            "<LifecycleConfiguration><Rule><ID>expire-after-1d</ID><Status>Enabled</Status>\
             <Filter><Prefix></Prefix></Filter><Expiration><Days>1</Days></Expiration></Rule>\
             </LifecycleConfiguration>",
        )
        .unwrap();
        let rule = &config.rules[0];
        assert!(rule.enabled);
        assert_eq!(rule.filter.prefix, "");
        assert_eq!(rule.expiration, Some(Expiration::Days(1)));
    }

    #[test]
    fn parses_filters_and_actions() {
        let config = parse(
            r#"<LifecycleConfiguration xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
              <Rule><ID>a</ID><Filter><And><Prefix>tmp/</Prefix>
                <Tag><Key>kind</Key><Value>temp</Value></Tag>
                <ObjectSizeGreaterThan>10</ObjectSizeGreaterThan></And></Filter>
                <Status>Disabled</Status>
                <Expiration><Date>2026-12-01T00:00:00.000Z</Date></Expiration>
                <NoncurrentVersionExpiration><NoncurrentDays>7</NoncurrentDays>
                  <NewerNoncurrentVersions>2</NewerNoncurrentVersions></NoncurrentVersionExpiration>
              </Rule>
              <Rule><Prefix>uploads/</Prefix><Status>Enabled</Status>
                <AbortIncompleteMultipartUpload><DaysAfterInitiation>3</DaysAfterInitiation></AbortIncompleteMultipartUpload>
              </Rule>
              <Rule><Filter/><Status>Enabled</Status>
                <Expiration><ExpiredObjectDeleteMarker>true</ExpiredObjectDeleteMarker></Expiration></Rule>
            </LifecycleConfiguration>"#,
        )
        .unwrap();
        assert_eq!(config.rules.len(), 3);
        let a = &config.rules[0];
        assert!(!a.enabled);
        assert_eq!(a.filter.prefix, "tmp/");
        assert_eq!(a.filter.tags.len(), 1);
        assert_eq!(a.filter.size_greater_than, Some(10));
        assert!(matches!(a.expiration, Some(Expiration::Date(_))));
        assert_eq!(
            a.noncurrent_expiration,
            Some(NoncurrentExpiration {
                days: 7,
                newer_noncurrent_versions: Some(2)
            })
        );
        assert_eq!(config.rules[1].filter.prefix, "uploads/");
        assert_eq!(config.rules[1].abort_incomplete_multipart_days, Some(3));
        assert_eq!(
            config.rules[2].expiration,
            Some(Expiration::ExpiredObjectDeleteMarker)
        );
    }

    #[test]
    fn parses_transitions() {
        let config = parse(
            "<LifecycleConfiguration><Rule><ID>tiers</ID><Filter><Prefix>logs/</Prefix></Filter>\
             <Status>Enabled</Status>\
             <Transition><Days>30</Days><StorageClass>STANDARD_IA</StorageClass></Transition>\
             <Transition><Days>90</Days><StorageClass>GLACIER</StorageClass></Transition>\
             <NoncurrentVersionTransition><NoncurrentDays>30</NoncurrentDays>\
               <NewerNoncurrentVersions>2</NewerNoncurrentVersions>\
               <StorageClass>DEEP_ARCHIVE</StorageClass></NoncurrentVersionTransition>\
             <Expiration><Days>365</Days></Expiration></Rule>\
             <Rule><Filter/><Status>Enabled</Status>\
             <Transition><Date>2027-01-01T00:00:00.000Z</Date><StorageClass>GLACIER_IR</StorageClass></Transition>\
             </Rule></LifecycleConfiguration>",
        )
        .unwrap();
        config.validate().unwrap();
        let rule = &config.rules[0];
        assert_eq!(
            rule.transitions,
            [
                Transition {
                    when: TransitionTime::Days(30),
                    storage_class: "STANDARD_IA".into()
                },
                Transition {
                    when: TransitionTime::Days(90),
                    storage_class: "GLACIER".into()
                },
            ]
        );
        assert_eq!(
            rule.noncurrent_transitions,
            [NoncurrentTransition {
                days: 30,
                newer_noncurrent_versions: Some(2),
                storage_class: "DEEP_ARCHIVE".into()
            }]
        );
        assert!(matches!(
            config.rules[1].transitions[0].when,
            TransitionTime::Date(_)
        ));
    }

    #[test]
    fn rejects_what_it_cannot_do() {
        for (doc, code) in [
            (
                "<LifecycleConfiguration><Rule><Status>Enabled</Status><Filter/>\
                 <Transition><Days>30</Days><StorageClass>COLD</StorageClass></Transition></Rule></LifecycleConfiguration>",
                "MalformedXML",
            ),
            (
                "<LifecycleConfiguration><Rule><Status>Enabled</Status><Filter/>\
                 <Transition><Days>30</Days></Transition></Rule></LifecycleConfiguration>",
                "MalformedXML",
            ),
            (
                "<LifecycleConfiguration><Rule><Status>Enabled</Status><Filter/>\
                 <Transition><Days>30</Days><Date>2027-01-01T00:00:00Z</Date>\
                 <StorageClass>GLACIER</StorageClass></Transition></Rule></LifecycleConfiguration>",
                "MalformedXML",
            ),
            (
                "<LifecycleConfiguration><Rule><Status>On</Status><Filter/>\
                 <Expiration><Days>1</Days></Expiration></Rule></LifecycleConfiguration>",
                "MalformedXML",
            ),
            (
                "<LifecycleConfiguration><Rule><Status>Enabled</Status><Prefix>a</Prefix><Filter/>\
                 <Expiration><Days>1</Days></Expiration></Rule></LifecycleConfiguration>",
                "MalformedXML",
            ),
            (
                "<LifecycleConfiguration><Rule><Status>Enabled</Status><Filter/>\
                 <Expiration><Days>1</Days><Date>2026-12-01T00:00:00Z</Date></Expiration></Rule></LifecycleConfiguration>",
                "MalformedXML",
            ),
        ] {
            assert_eq!(parse(doc).unwrap_err().code, code, "{doc}");
        }
    }
}
