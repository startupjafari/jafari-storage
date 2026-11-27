//! Intent policy documents, validation and the built-in defaults.

use serde::{Deserialize, Serialize};
use storage_media::{Fit, ImageFormat, ImageProfile, VideoFormat, VideoProfile};

pub const MAX_VARIANTS: usize = 16;
pub const MAX_POLICY_BYTES: usize = 16 * 1024;

/// Intent names reserved by the specification (JTP-SPEC §4).
pub const BUILTIN_INTENTS: [&str; 14] = [
    "avatar",
    "social-feed",
    "story",
    "video",
    "audio",
    "voice-message",
    "document",
    "confidential",
    "backup",
    "archive",
    "chat-attachment",
    "application-assets",
    "software-release",
    "raw",
];

pub fn valid_intent_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Write-time admission rules.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AcceptRules {
    /// Allowed `Content-Type`s; `type/*` wildcards. Empty = any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub content_types: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImagePolicy {
    /// Renditions of still images — and of video posters.
    #[serde(default)]
    pub variants: Vec<ImageProfile>,
    /// Compute BlurHash and ThumbHash.
    #[serde(default = "yes")]
    pub placeholders: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VideoPolicy {
    /// Extract a poster frame (stored as variant `poster`, JPEG); image
    /// variants and placeholders are then rendered from it.
    #[serde(default = "yes")]
    pub poster: bool,
    #[serde(default)]
    pub variants: Vec<VideoProfile>,
}

fn yes() -> bool {
    true
}

/// A versioned intent policy.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IntentPolicy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accept: Option<AcceptRules>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<ImagePolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video: Option<VideoPolicy>,
    /// Delete the object this many days after it was written (if it is
    /// still the latest version then).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expire_after_days: Option<u32>,
    /// `Cache-Control` for delivered renditions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<String>,
    /// Never derive anything (no renditions, no placeholders): for content
    /// that must not be copied.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_derivatives: bool,
}

impl IntentPolicy {
    pub fn parse(document: &str) -> Result<Self, String> {
        if document.len() > MAX_POLICY_BYTES {
            return Err(format!("a policy may be at most {MAX_POLICY_BYTES} bytes"));
        }
        let policy: Self =
            serde_json::from_str(document).map_err(|e| format!("invalid policy: {e}"))?;
        policy.validate()?;
        Ok(policy)
    }

    pub fn validate(&self) -> Result<(), String> {
        let image = self.image.as_ref().map_or(&[][..], |i| &i.variants[..]);
        let video = self.video.as_ref().map_or(&[][..], |v| &v.variants[..]);
        if image.len() + video.len() > MAX_VARIANTS {
            return Err(format!(
                "a policy may define at most {MAX_VARIANTS} variants"
            ));
        }
        let mut names = std::collections::HashSet::new();
        for profile in image {
            profile.validate()?;
            if !names.insert(profile.name.as_str()) {
                return Err(format!("duplicate variant name '{}'", profile.name));
            }
        }
        for profile in video {
            profile.validate()?;
            if !names.insert(profile.name.as_str()) {
                return Err(format!("duplicate variant name '{}'", profile.name));
            }
        }
        if names.contains("poster") {
            return Err("'poster' is reserved for the video poster frame".into());
        }
        if let Some(accept) = &self.accept {
            for pattern in &accept.content_types {
                let ok = pattern.split_once('/').is_some_and(|(t, s)| {
                    !t.is_empty()
                        && !s.is_empty()
                        && !t.contains('*')
                        && (s == "*" || !s.contains('*'))
                });
                if !ok {
                    return Err(format!(
                        "content type pattern '{pattern}' must be type/subtype or type/*"
                    ));
                }
            }
        }
        if self.expire_after_days == Some(0) {
            return Err("expireAfterDays must be at least 1".into());
        }
        if let Some(cc) = &self.cache_control
            && (cc.len() > 256 || !cc.bytes().all(|b| (0x20..0x7f).contains(&b)))
        {
            return Err("cacheControl must be printable ASCII of at most 256 bytes".into());
        }
        if self.no_derivatives && (!image.is_empty() || !video.is_empty()) {
            return Err("noDerivatives forbids variants".into());
        }
        Ok(())
    }

    /// Does `content_type` pass the accept rules?
    pub fn accepts_type(&self, content_type: Option<&str>) -> bool {
        let Some(rules) = &self.accept else {
            return true;
        };
        if rules.content_types.is_empty() {
            return true;
        }
        let Some(ct) = content_type else {
            return false;
        };
        let essence = ct
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        rules.content_types.iter().any(|pattern| {
            let pattern = pattern.to_ascii_lowercase();
            match pattern.strip_suffix("/*") {
                Some(major) => essence.split('/').next() == Some(major),
                None => essence == pattern,
            }
        })
    }

    pub fn max_bytes(&self) -> Option<u64> {
        self.accept.as_ref().and_then(|a| a.max_bytes)
    }

    /// Whether the policy asks for any media work.
    pub fn processes_media(&self) -> bool {
        !self.no_derivatives && (self.image.is_some() || self.video.is_some())
    }

    /// All variant names (for delivery and manifests).
    pub fn variant_names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = Vec::new();
        if let Some(image) = &self.image {
            names.extend(image.variants.iter().map(|p| p.name.as_str()));
        }
        if let Some(video) = &self.video {
            if video.poster {
                names.push("poster");
            }
            names.extend(video.variants.iter().map(|p| p.name.as_str()));
        }
        names
    }
}

fn img(name: &str, w: u32, h: Option<u32>, fit: Fit, format: ImageFormat) -> ImageProfile {
    ImageProfile {
        name: name.into(),
        width: Some(w),
        height: h,
        fit,
        format,
        quality: None,
    }
}

fn vid(name: &str, height: u32) -> VideoProfile {
    VideoProfile {
        name: name.into(),
        height,
        format: VideoFormat::Mp4,
        crf: None,
    }
}

const MIB: u64 = 1024 * 1024;
const IMMUTABLE: &str = "public, max-age=31536000, immutable";

/// Built-in policy (version 0) of a reserved intent.
pub fn builtin(intent: &str) -> Option<IntentPolicy> {
    use Fit::{Cover, Inside};
    use ImageFormat::{Avif, Webp};
    let images = |types: &[&str], max: u64| AcceptRules {
        content_types: types.iter().map(|t| (*t).to_owned()).collect(),
        max_bytes: Some(max),
    };
    Some(match intent {
        "avatar" => IntentPolicy {
            description: Some("Profile pictures: small square renditions and placeholders".into()),
            accept: Some(images(&["image/*"], 20 * MIB)),
            image: Some(ImagePolicy {
                variants: vec![
                    img("s64", 64, Some(64), Cover, Webp),
                    img("s128", 128, Some(128), Cover, Webp),
                    img("s256", 256, Some(256), Cover, Webp),
                    img("s256-avif", 256, Some(256), Cover, Avif),
                    img("s512", 512, Some(512), Cover, Webp),
                ],
                placeholders: true,
            }),
            cache_control: Some(IMMUTABLE.into()),
            ..Default::default()
        },
        "social-feed" => IntentPolicy {
            description: Some("Feed media: responsive widths, AVIF/WebP, video posters".into()),
            accept: Some(images(&["image/*", "video/*"], 512 * MIB)),
            image: Some(ImagePolicy {
                variants: vec![
                    img("w320", 320, None, Inside, Webp),
                    img("w640", 640, None, Inside, Webp),
                    img("w1080", 1080, None, Inside, Webp),
                    img("w1080-avif", 1080, None, Inside, Avif),
                ],
                placeholders: true,
            }),
            video: Some(VideoPolicy {
                poster: true,
                variants: vec![vid("360p", 360), vid("720p", 720)],
            }),
            cache_control: Some(IMMUTABLE.into()),
            ..Default::default()
        },
        "story" => IntentPolicy {
            description: Some("Ephemeral stories: expire after a day".into()),
            accept: Some(images(&["image/*", "video/*"], 256 * MIB)),
            image: Some(ImagePolicy {
                variants: vec![
                    img("w720", 720, None, Inside, Webp),
                    img("w720-avif", 720, None, Inside, Avif),
                ],
                placeholders: true,
            }),
            video: Some(VideoPolicy {
                poster: true,
                variants: vec![vid("720p", 720)],
            }),
            expire_after_days: Some(1),
            cache_control: Some("public, max-age=3600".into()),
            ..Default::default()
        },
        "video" => IntentPolicy {
            description: Some("Long-form video: poster, 360p and 720p H.264".into()),
            accept: Some(images(&["video/*"], 4096 * MIB)),
            image: Some(ImagePolicy {
                variants: vec![img("poster-w640", 640, None, Inside, Webp)],
                placeholders: true,
            }),
            video: Some(VideoPolicy {
                poster: true,
                variants: vec![vid("360p", 360), vid("720p", 720)],
            }),
            cache_control: Some(IMMUTABLE.into()),
            ..Default::default()
        },
        "chat-attachment" => IntentPolicy {
            description: Some("Chat attachments: previews for images and videos".into()),
            accept: Some(AcceptRules {
                content_types: Vec::new(),
                max_bytes: Some(100 * MIB),
            }),
            image: Some(ImagePolicy {
                variants: vec![img("preview", 480, None, Inside, Webp)],
                placeholders: true,
            }),
            video: Some(VideoPolicy {
                poster: true,
                variants: Vec::new(),
            }),
            ..Default::default()
        },
        "audio" | "voice-message" => IntentPolicy {
            description: Some("Audio: accepted as is".into()),
            accept: Some(images(
                &["audio/*", "video/webm", "video/ogg", "application/ogg"],
                if intent == "voice-message" {
                    25 * MIB
                } else {
                    512 * MIB
                },
            )),
            ..Default::default()
        },
        "confidential" => IntentPolicy {
            description: Some("Confidential: never processed, never cached".into()),
            cache_control: Some("private, no-store".into()),
            no_derivatives: true,
            ..Default::default()
        },
        "document" | "backup" | "archive" | "application-assets" | "software-release" | "raw" => {
            IntentPolicy {
                description: Some("Stored as is".into()),
                ..Default::default()
            }
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_are_valid_and_cover_the_reserved_names() {
        for name in BUILTIN_INTENTS {
            let policy = builtin(name).unwrap_or_else(|| panic!("{name} has a built-in"));
            policy.validate().unwrap_or_else(|e| panic!("{name}: {e}"));
        }
        assert!(builtin("custom").is_none());
    }

    #[test]
    fn documents_are_validated() {
        let ok = r#"{"accept":{"contentTypes":["image/*"],"maxBytes":1000},
                     "image":{"variants":[{"name":"t","width":64,"height":64,"fit":"cover","format":"webp"}]}}"#;
        let policy = IntentPolicy::parse(ok).unwrap();
        assert!(policy.image.as_ref().unwrap().placeholders, "default on");
        for bad in [
            r#"{"unknown":1}"#,
            r#"{"image":{"variants":[{"name":"a","width":1,"format":"gif"}]}}"#,
            r#"{"image":{"variants":[{"name":"a","width":1,"format":"webp"},{"name":"a","width":2,"format":"webp"}]}}"#,
            r#"{"accept":{"contentTypes":["*/png"]}}"#,
            r#"{"expireAfterDays":0}"#,
            r#"{"noDerivatives":true,"image":{"variants":[{"name":"a","width":1,"format":"webp"}]}}"#,
            r#"{"image":{"variants":[{"name":"poster","width":1,"format":"webp"}]}}"#,
        ] {
            assert!(IntentPolicy::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn accept_rules() {
        let policy = builtin("avatar").unwrap();
        assert!(policy.accepts_type(Some("image/png")));
        assert!(policy.accepts_type(Some("IMAGE/JPEG; charset=binary")));
        assert!(!policy.accepts_type(Some("application/pdf")));
        assert!(!policy.accepts_type(None));
        assert!(builtin("raw").unwrap().accepts_type(None));
    }
}
