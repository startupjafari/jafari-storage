//! # Jafari Media Engine
//!
//! Probing, image variants (libvips), video posters and transcodes (FFmpeg)
//! and image placeholders (BlurHash, ThumbHash), each run as a sandboxed
//! process ([`sandbox`]) with CPU, memory, time and pixel limits. The engine
//! works on local files; the caller moves bytes in and out of storage.
//!
//! Profiles are **bounded**: dimensions, formats and quality are validated
//! here, so a policy can never ask for an arbitrarily large or exotic output.

pub mod sandbox;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use serde::{Deserialize, Serialize};

pub use sandbox::{SandboxLimits, Tools};

/// Largest width or height of any rendition.
pub const MAX_DIMENSION: u32 = 8192;
pub const MAX_VIDEO_HEIGHT: u32 = 2160;

#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    /// The tools or sandbox are not available on this host.
    #[error("media processing unavailable: {0}")]
    Unavailable(String),
    /// The input is not acceptable (too many pixels, too long, not media,
    /// resource limits hit). Retrying will not help.
    #[error("input rejected: {0}")]
    Rejected(String),
    /// The tool failed; may be transient.
    #[error("media tool failed: {0}")]
    Failed(String),
    #[error("media tool timed out after {0:?}")]
    Timeout(Duration),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl MediaError {
    /// Whether retrying later could succeed.
    pub fn is_permanent(&self) -> bool {
        matches!(self, Self::Rejected(_))
    }
}

// ---------------------------------------------------------------------------
// Profiles
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageFormat {
    Webp,
    Avif,
    Jpeg,
    Png,
}

impl ImageFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Webp => "webp",
            Self::Avif => "avif",
            Self::Jpeg => "jpg",
            Self::Png => "png",
        }
    }

    pub fn content_type(self) -> &'static str {
        match self {
            Self::Webp => "image/webp",
            Self::Avif => "image/avif",
            Self::Jpeg => "image/jpeg",
            Self::Png => "image/png",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Webp => "webp",
            Self::Avif => "avif",
            Self::Jpeg => "jpeg",
            Self::Png => "png",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Fit {
    /// Fill the box, cropping the overflow (centre).
    Cover,
    /// Fit inside the box, keeping the aspect ratio.
    #[default]
    Inside,
}

/// One image rendition. Images are never upscaled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageProfile {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default)]
    pub fit: Fit,
    pub format: ImageFormat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoFormat {
    /// H.264 + AAC, fast start.
    Mp4,
    /// VP9 + Opus.
    Webm,
}

impl VideoFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Webm => "webm",
        }
    }

    pub fn content_type(self) -> &'static str {
        match self {
            Self::Mp4 => "video/mp4",
            Self::Webm => "video/webm",
        }
    }

    pub fn as_str(self) -> &'static str {
        self.extension()
    }
}

/// One video rendition (height-bound, never upscaled).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VideoProfile {
    pub name: String,
    pub height: u32,
    pub format: VideoFormat,
    /// Constant rate factor (quality); format default when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crf: Option<u8>,
}

fn valid_name(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        && name != "original"
}

impl ImageProfile {
    pub fn validate(&self) -> Result<(), String> {
        if !valid_name(&self.name) {
            return Err(format!(
                "variant name '{}' must match [a-z0-9_-]{{1,32}} and not be 'original'",
                self.name
            ));
        }
        if self.width.is_none() && self.height.is_none() {
            return Err(format!("variant '{}' needs a width or a height", self.name));
        }
        for d in [self.width, self.height].into_iter().flatten() {
            if !(1..=MAX_DIMENSION).contains(&d) {
                return Err(format!(
                    "variant '{}': dimensions must be 1..={MAX_DIMENSION}",
                    self.name
                ));
            }
        }
        if self.fit == Fit::Cover && (self.width.is_none() || self.height.is_none()) {
            return Err(format!(
                "variant '{}': fit 'cover' needs both width and height",
                self.name
            ));
        }
        if self.quality.is_some_and(|q| !(1..=100).contains(&q)) {
            return Err(format!("variant '{}': quality must be 1..=100", self.name));
        }
        Ok(())
    }
}

impl VideoProfile {
    pub fn validate(&self) -> Result<(), String> {
        if !valid_name(&self.name) {
            return Err(format!(
                "variant name '{}' must match [a-z0-9_-]{{1,32}} and not be 'original'",
                self.name
            ));
        }
        if !(144..=MAX_VIDEO_HEIGHT).contains(&self.height) {
            return Err(format!(
                "video variant '{}': height must be 144..={MAX_VIDEO_HEIGHT}",
                self.name
            ));
        }
        if self.crf.is_some_and(|c| c > 51) {
            return Err(format!("video variant '{}': crf must be 0..=51", self.name));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Results
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaKind {
    Image,
    Video,
    Audio,
}

impl MediaKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Video => "video",
            Self::Audio => "audio",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "image" => Some(Self::Image),
            "video" => Some(Self::Video),
            "audio" => Some(Self::Audio),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaInfo {
    pub kind: MediaKind,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration_ms: Option<u64>,
    /// Frames/pages of a still image (animated GIF/WebP > 1).
    pub pages: Option<u32>,
    /// Decoder that recognised the input (`jpegload`, `mov,mp4,…`).
    pub format: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Placeholders {
    pub blurhash: String,
    /// Base64 ThumbHash.
    pub thumbhash: String,
}

/// A rendition written to disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendition {
    pub path: PathBuf,
    pub content_type: &'static str,
    pub format: &'static str,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

// ---------------------------------------------------------------------------
// Engine
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct MediaEngine {
    tools: Tools,
    limits: SandboxLimits,
    /// Largest width × height × pages accepted for decoding.
    max_pixels: u64,
    max_video_duration: Duration,
}

fn args<I, S>(items: I) -> Vec<OsString>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    items.into_iter().map(Into::into).collect()
}

fn tool<'a>(path: &'a Option<PathBuf>, name: &str) -> Result<&'a Path, MediaError> {
    path.as_deref()
        .ok_or_else(|| MediaError::Unavailable(format!("{name} is not installed")))
}

impl MediaEngine {
    pub fn new(
        tools: Tools,
        limits: SandboxLimits,
        max_pixels: u64,
        max_video_duration: Duration,
    ) -> Self {
        Self {
            tools,
            limits,
            max_pixels,
            max_video_duration,
        }
    }

    pub fn tools(&self) -> &Tools {
        &self.tools
    }

    pub fn limits(&self) -> &SandboxLimits {
        &self.limits
    }

    async fn run(
        &self,
        tool: &Path,
        argv: Vec<OsString>,
        workdir: &Path,
    ) -> Result<Vec<u8>, MediaError> {
        Ok(
            sandbox::run(&self.tools, &self.limits, tool, &argv, workdir)
                .await?
                .stdout,
        )
    }

    /// Identify `input`. Images are recognised by libvips, audio and video
    /// by FFprobe. Inputs over the pixel or duration limits are rejected.
    pub async fn probe(&self, input: &Path, workdir: &Path) -> Result<MediaInfo, MediaError> {
        if self.tools.images()
            && let Ok(info) = self.probe_image(input, workdir).await
        {
            let pixels = u64::from(info.width.unwrap_or(0))
                * u64::from(info.height.unwrap_or(0))
                * u64::from(info.pages.unwrap_or(1).max(1));
            if pixels > self.max_pixels {
                return Err(MediaError::Rejected(format!(
                    "{pixels} pixels exceed the limit of {}",
                    self.max_pixels
                )));
            }
            return Ok(info);
        }
        if self.tools.video() {
            let info = self.probe_av(input, workdir).await?;
            if let Some(ms) = info.duration_ms
                && ms > self.max_video_duration.as_millis() as u64
            {
                return Err(MediaError::Rejected(format!(
                    "duration {ms} ms exceeds the limit of {} s",
                    self.max_video_duration.as_secs()
                )));
            }
            if info.kind == MediaKind::Video {
                let pixels =
                    u64::from(info.width.unwrap_or(0)) * u64::from(info.height.unwrap_or(0));
                if pixels > self.max_pixels {
                    return Err(MediaError::Rejected(format!(
                        "{pixels} pixels per frame exceed the limit of {}",
                        self.max_pixels
                    )));
                }
            }
            return Ok(info);
        }
        Err(MediaError::Unavailable(
            "no media tools are available".into(),
        ))
    }

    async fn probe_image(&self, input: &Path, workdir: &Path) -> Result<MediaInfo, MediaError> {
        let out = self
            .run(
                tool(&self.tools.vipsheader, "vipsheader")?,
                args([OsString::from("-a"), input.into()]),
                workdir,
            )
            .await?;
        let text = String::from_utf8_lossy(&out);
        let field = |name: &str| {
            text.lines().find_map(|l| {
                l.strip_prefix(name)
                    .and_then(|rest| rest.strip_prefix(':'))
                    .map(|v| v.trim().to_owned())
            })
        };
        let number = |name: &str| field(name).and_then(|v| v.parse::<u32>().ok());
        let width = number("width").ok_or_else(|| MediaError::Rejected("not an image".into()))?;
        Ok(MediaInfo {
            kind: MediaKind::Image,
            width: Some(width),
            height: number("height"),
            duration_ms: None,
            pages: number("n-pages").or(Some(1)),
            format: field("vips-loader"),
        })
    }

    async fn probe_av(&self, input: &Path, workdir: &Path) -> Result<MediaInfo, MediaError> {
        let out = self
            .run(
                tool(&self.tools.ffprobe, "ffprobe")?,
                args([
                    OsString::from("-v"),
                    "error".into(),
                    "-protocol_whitelist".into(),
                    "file".into(),
                    "-show_entries".into(),
                    "stream=codec_type,codec_name,width,height,duration:stream_disposition=attached_pic:format=duration,format_name"
                        .into(),
                    "-of".into(),
                    "json".into(),
                    input.into(),
                ]),
                workdir,
            )
            .await
            .map_err(|e| match e {
                MediaError::Failed(_) => MediaError::Rejected("not a media file".into()),
                other => other,
            })?;
        let doc: serde_json::Value = serde_json::from_slice(&out)
            .map_err(|_| MediaError::Rejected("unreadable probe output".into()))?;
        let streams = doc["streams"].as_array().cloned().unwrap_or_default();
        let video = streams.iter().find(|s| {
            s["codec_type"] == "video" && s["disposition"]["attached_pic"].as_i64() != Some(1)
        });
        let audio = streams.iter().find(|s| s["codec_type"] == "audio");
        let duration_ms = doc["format"]["duration"]
            .as_str()
            .and_then(|d| d.parse::<f64>().ok())
            .map(|s| (s * 1000.0) as u64);
        let format = doc["format"]["format_name"].as_str().map(str::to_owned);
        let dim = |s: &serde_json::Value, k: &str| s[k].as_u64().map(|v| v as u32);
        match (video, audio) {
            (Some(v), _) => Ok(MediaInfo {
                kind: MediaKind::Video,
                width: dim(v, "width"),
                height: dim(v, "height"),
                duration_ms,
                pages: None,
                format,
            }),
            (None, Some(_)) => Ok(MediaInfo {
                kind: MediaKind::Audio,
                width: None,
                height: None,
                duration_ms,
                pages: None,
                format,
            }),
            (None, None) => Err(MediaError::Rejected("no audio or video stream".into())),
        }
    }

    /// Render an image variant (from a still image or a video poster).
    pub async fn image_variant(
        &self,
        input: &Path,
        profile: &ImageProfile,
        workdir: &Path,
    ) -> Result<Rendition, MediaError> {
        profile.validate().map_err(MediaError::Rejected)?;
        let out = workdir.join(format!("{}.{}", profile.name, profile.format.extension()));
        let quality = profile.quality;
        let options = match profile.format {
            ImageFormat::Webp => format!("[Q={},strip]", quality.unwrap_or(80)),
            ImageFormat::Avif => format!("[Q={},strip,effort=4]", quality.unwrap_or(55)),
            ImageFormat::Jpeg => format!(
                "[Q={},strip,optimize-coding,interlace]",
                quality.unwrap_or(82)
            ),
            ImageFormat::Png => "[strip,compression=6]".to_owned(),
        };
        let unbounded = MAX_DIMENSION * 4;
        let mut argv = args([
            OsString::from("thumbnail"),
            input.into(),
            format!("{}{options}", out.display()).into(),
            profile.width.unwrap_or(unbounded).to_string().into(),
            "--height".into(),
            profile.height.unwrap_or(unbounded).to_string().into(),
            "--size".into(),
            "down".into(),
        ]);
        if profile.fit == Fit::Cover {
            argv.extend(args(["--crop", "centre"]));
        }
        self.run(tool(&self.tools.vips, "vips")?, argv, workdir)
            .await?;
        let info = self.probe_image(&out, workdir).await?;
        Ok(Rendition {
            path: out,
            content_type: profile.format.content_type(),
            format: profile.format.as_str(),
            width: info.width,
            height: info.height,
        })
    }

    /// BlurHash and ThumbHash of an image, computed from a small RGB
    /// thumbnail rendered in the sandbox.
    pub async fn placeholders(
        &self,
        input: &Path,
        workdir: &Path,
    ) -> Result<Placeholders, MediaError> {
        let tiny = workdir.join("placeholder.ppm");
        self.run(
            tool(&self.tools.vips, "vips")?,
            args([
                OsString::from("thumbnail"),
                input.into(),
                tiny.clone().into(),
                "64".into(),
                "--height".into(),
                "64".into(),
            ]),
            workdir,
        )
        .await?;
        let bytes = tokio::fs::read(&tiny).await?;
        let (width, height, rgb) = parse_ppm(&bytes)
            .ok_or_else(|| MediaError::Failed("unreadable placeholder thumbnail".into()))?;
        let rgba: Vec<u8> = rgb
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|&[r, g, b]| [r, g, b, 255])
            .collect();
        let blurhash = blurhash::encode(4, 3, width as u32, height as u32, &rgba)
            .map_err(|e| MediaError::Failed(format!("blurhash: {e}")))?;
        let thumbhash = base64::engine::general_purpose::STANDARD
            .encode(thumbhash::rgba_to_thumb_hash(width, height, &rgba));
        Ok(Placeholders {
            blurhash,
            thumbhash,
        })
    }

    /// A JPEG poster frame of a video (at 10 % of the duration, ≤ 1 s).
    pub async fn video_poster(
        &self,
        input: &Path,
        info: &MediaInfo,
        workdir: &Path,
    ) -> Result<PathBuf, MediaError> {
        let out = workdir.join("poster.jpg");
        let at = info
            .duration_ms
            .map_or(0.0, |ms| (ms as f64 / 1000.0 * 0.1).min(1.0));
        self.run(
            tool(&self.tools.ffmpeg, "ffmpeg")?,
            args([
                OsString::from("-v"),
                "error".into(),
                "-nostdin".into(),
                "-protocol_whitelist".into(),
                "file".into(),
                "-threads".into(),
                self.limits.threads.to_string().into(),
                "-ss".into(),
                format!("{at:.3}").into(),
                "-i".into(),
                input.into(),
                "-frames:v".into(),
                "1".into(),
                "-q:v".into(),
                "3".into(),
                "-y".into(),
                out.clone().into(),
            ]),
            workdir,
        )
        .await?;
        Ok(out)
    }

    /// Transcode a video to a height-bound rendition (never upscaled).
    pub async fn video_variant(
        &self,
        input: &Path,
        profile: &VideoProfile,
        workdir: &Path,
    ) -> Result<Rendition, MediaError> {
        profile.validate().map_err(MediaError::Rejected)?;
        let out = workdir.join(format!("{}.{}", profile.name, profile.format.extension()));
        // Even dimensions (required by yuv420p), height bounded, no upscale.
        let scale = format!(
            "scale=-2:'min({},ih)':flags=lanczos,format=yuv420p",
            profile.height
        );
        let threads = self.limits.threads.to_string();
        let mut argv = args([
            "-v",
            "error",
            "-nostdin",
            "-protocol_whitelist",
            "file",
            "-threads",
            &threads,
            "-i",
        ]);
        argv.push(input.into());
        argv.extend(args(["-vf", &scale, "-map", "0:v:0", "-map", "0:a:0?"]));
        match profile.format {
            VideoFormat::Mp4 => {
                let crf = profile.crf.unwrap_or(23).to_string();
                argv.extend(args([
                    "-c:v",
                    "libx264",
                    "-preset",
                    "veryfast",
                    "-crf",
                    &crf,
                    "-c:a",
                    "aac",
                    "-b:a",
                    "128k",
                    "-movflags",
                    "+faststart",
                ]));
            }
            VideoFormat::Webm => {
                let crf = profile.crf.unwrap_or(33).to_string();
                argv.extend(args([
                    "-c:v",
                    "libvpx-vp9",
                    "-b:v",
                    "0",
                    "-crf",
                    &crf,
                    "-deadline",
                    "realtime",
                    "-cpu-used",
                    "8",
                    "-row-mt",
                    "1",
                    "-c:a",
                    "libopus",
                    "-b:a",
                    "96k",
                ]));
            }
        }
        argv.extend(args(["-y"]));
        argv.push(out.clone().into());
        self.run(tool(&self.tools.ffmpeg, "ffmpeg")?, argv, workdir)
            .await?;
        let info = self.probe_av(&out, workdir).await?;
        Ok(Rendition {
            path: out,
            content_type: profile.format.content_type(),
            format: profile.format.as_str(),
            width: info.width,
            height: info.height,
        })
    }
}

/// Parse a binary PPM (P6, maxval 255) as written by libvips.
fn parse_ppm(bytes: &[u8]) -> Option<(usize, usize, &[u8])> {
    let mut tokens = Vec::new();
    let mut pos = 2;
    if bytes.get(..2)? != b"P6" {
        return None;
    }
    while tokens.len() < 3 {
        match *bytes.get(pos)? {
            b'#' => {
                while *bytes.get(pos)? != b'\n' {
                    pos += 1;
                }
            }
            b if b.is_ascii_whitespace() => pos += 1,
            _ => {
                let start = pos;
                while bytes.get(pos).is_some_and(u8::is_ascii_digit) {
                    pos += 1;
                }
                tokens.push(
                    std::str::from_utf8(&bytes[start..pos])
                        .ok()?
                        .parse::<usize>()
                        .ok()?,
                );
            }
        }
    }
    pos += 1; // single whitespace after maxval
    let (width, height, maxval) = (tokens[0], tokens[1], tokens[2]);
    let data = bytes.get(pos..pos + width.checked_mul(height)?.checked_mul(3)?)?;
    (maxval == 255 && width > 0 && height > 0 && width <= 100 && height <= 100)
        .then_some((width, height, data))
}

#[cfg(test)]
mod tests;
