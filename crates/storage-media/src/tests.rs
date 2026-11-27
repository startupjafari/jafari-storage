use std::process::Command;

use super::*;

async fn engine(max_pixels: u64) -> Option<MediaEngine> {
    let tools = Tools::discover(None, None, true, false).await;
    if !tools.images() || !tools.video() {
        eprintln!("skipping: libvips/FFmpeg/prlimit not installed");
        return None;
    }
    Some(MediaEngine::new(
        tools,
        SandboxLimits::default(),
        max_pixels,
        Duration::from_secs(600),
    ))
}

/// A 400×300 test image with a gradient (not a flat colour).
fn test_image(dir: &Path) -> PathBuf {
    let out = dir.join("in.jpg");
    let ok = Command::new("vips")
        .args(["xyz", dir.join("xyz.v").to_str().unwrap(), "400", "300"])
        .status()
        .unwrap()
        .success()
        && Command::new("vips")
            .args([
                "extract_band",
                dir.join("xyz.v").to_str().unwrap(),
                dir.join("band.v").to_str().unwrap(),
                "0",
            ])
            .status()
            .unwrap()
            .success()
        && Command::new("vips")
            .args([
                "bandjoin",
                &format!(
                    "{} {} {}",
                    dir.join("band.v").display(),
                    dir.join("band.v").display(),
                    dir.join("band.v").display()
                ),
                dir.join("rgb.v").to_str().unwrap(),
            ])
            .status()
            .unwrap()
            .success()
        && Command::new("vips")
            .args([
                "cast",
                dir.join("rgb.v").to_str().unwrap(),
                out.to_str().unwrap(),
                "uchar",
            ])
            .status()
            .unwrap()
            .success();
    assert!(ok, "vips can build the test image");
    out
}

fn test_video(dir: &Path) -> PathBuf {
    let out = dir.join("in.mp4");
    let ok = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=2:size=320x240:rate=25",
            "-f",
            "lavfi",
            "-i",
            "sine=duration=2",
            "-c:v",
            "libx264",
            "-c:a",
            "aac",
            "-shortest",
            "-y",
            out.to_str().unwrap(),
        ])
        .status()
        .unwrap()
        .success();
    assert!(ok, "ffmpeg can build the test video");
    out
}

fn profile(
    name: &str,
    w: Option<u32>,
    h: Option<u32>,
    fit: Fit,
    format: ImageFormat,
) -> ImageProfile {
    ImageProfile {
        name: name.into(),
        width: w,
        height: h,
        fit,
        format,
        quality: None,
    }
}

#[test]
fn profiles_are_bounded() {
    let ok = profile("thumb", Some(128), Some(128), Fit::Cover, ImageFormat::Webp);
    assert!(ok.validate().is_ok());
    for bad in [
        profile("original", Some(10), None, Fit::Inside, ImageFormat::Webp),
        profile("Bad Name", Some(10), None, Fit::Inside, ImageFormat::Webp),
        profile("x", None, None, Fit::Inside, ImageFormat::Webp),
        profile("x", Some(100_000), None, Fit::Inside, ImageFormat::Webp),
        profile("x", Some(100), None, Fit::Cover, ImageFormat::Webp),
    ] {
        assert!(bad.validate().is_err(), "{bad:?}");
    }
    let video = VideoProfile {
        name: "4k".into(),
        height: 4320,
        format: VideoFormat::Mp4,
        crf: None,
    };
    assert!(video.validate().is_err());
}

#[test]
fn ppm_parser() {
    let mut ppm = b"P6\n#vips2ppm - comment\n2 1\n255\n".to_vec();
    ppm.extend_from_slice(&[1, 2, 3, 4, 5, 6]);
    let (w, h, data) = parse_ppm(&ppm).unwrap();
    assert_eq!((w, h, data), (2, 1, &[1u8, 2, 3, 4, 5, 6][..]));
    assert!(parse_ppm(b"P5\n1 1\n255\n\0").is_none());
    assert!(parse_ppm(b"P6\n9 9\n255\n\0").is_none(), "truncated");
}

#[tokio::test]
async fn images_probe_render_and_placeholders() {
    let Some(engine) = engine(100_000_000).await else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let input = test_image(dir.path());
    let info = engine.probe(&input, dir.path()).await.unwrap();
    assert_eq!(info.kind, MediaKind::Image);
    assert_eq!((info.width, info.height), (Some(400), Some(300)));
    assert_eq!(info.format.as_deref(), Some("jpegload"));

    let cover = engine
        .image_variant(
            &input,
            &profile("thumb", Some(64), Some(64), Fit::Cover, ImageFormat::Webp),
            dir.path(),
        )
        .await
        .unwrap();
    assert_eq!((cover.width, cover.height), (Some(64), Some(64)));
    assert_eq!(cover.content_type, "image/webp");
    let inside = engine
        .image_variant(
            &input,
            &profile("md", Some(200), None, Fit::Inside, ImageFormat::Avif),
            dir.path(),
        )
        .await
        .unwrap();
    assert_eq!((inside.width, inside.height), (Some(200), Some(150)));
    // Never upscaled.
    let big = engine
        .image_variant(
            &input,
            &profile("xl", Some(2000), None, Fit::Inside, ImageFormat::Jpeg),
            dir.path(),
        )
        .await
        .unwrap();
    assert_eq!(big.width, Some(400));

    let placeholders = engine.placeholders(&input, dir.path()).await.unwrap();
    assert_eq!(
        placeholders.blurhash.len(),
        4 + 2 * 4 * 3,
        "{placeholders:?}"
    );
    assert!(!placeholders.thumbhash.is_empty());
}

#[tokio::test]
async fn limits_reject_large_or_bogus_inputs() {
    let Some(small) = engine(10_000).await else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let input = test_image(dir.path());
    let err = small.probe(&input, dir.path()).await.unwrap_err();
    assert!(err.is_permanent(), "{err}");

    let bogus = dir.path().join("bogus.bin");
    std::fs::write(&bogus, b"definitely not media").unwrap();
    let err = small.probe(&bogus, dir.path()).await.unwrap_err();
    assert!(err.is_permanent(), "{err}");

    // A wall-clock timeout kills the tool.
    let mut tight = engine(100_000_000).await.unwrap();
    tight.limits.wall = Duration::from_millis(1);
    let video = test_video(dir.path());
    let err = tight
        .video_variant(
            &video,
            &VideoProfile {
                name: "p".into(),
                height: 240,
                format: VideoFormat::Mp4,
                crf: None,
            },
            dir.path(),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, MediaError::Timeout(_)), "{err}");
}

#[tokio::test]
async fn video_probe_poster_and_transcode() {
    let Some(engine) = engine(100_000_000).await else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let input = test_video(dir.path());
    let info = engine.probe(&input, dir.path()).await.unwrap();
    assert_eq!(info.kind, MediaKind::Video);
    assert_eq!((info.width, info.height), (Some(320), Some(240)));
    assert!(info.duration_ms.unwrap() >= 1900);

    let poster = engine
        .video_poster(&input, &info, dir.path())
        .await
        .unwrap();
    let poster_info = engine.probe(&poster, dir.path()).await.unwrap();
    assert_eq!(poster_info.kind, MediaKind::Image);

    let small = engine
        .video_variant(
            &input,
            &VideoProfile {
                name: "144p".into(),
                height: 144,
                format: VideoFormat::Mp4,
                crf: Some(30),
            },
            dir.path(),
        )
        .await
        .unwrap();
    assert_eq!(small.height, Some(144));
    assert_eq!(small.width, Some(192));
    assert_eq!(small.content_type, "video/mp4");
}

#[tokio::test]
async fn sandbox_has_no_network_when_namespaces_work() {
    let tools = Tools::discover(None, None, true, false).await;
    if !tools.network_isolation || tools.prlimit.is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    // Inside the sandbox only a loopback device exists, and it is down.
    let out = sandbox::run(
        &tools,
        &SandboxLimits::default(),
        Path::new("/bin/cat"),
        &["/proc/net/dev".into()],
        dir.path(),
    )
    .await
    .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let devices: Vec<&str> = text
        .lines()
        .skip(2)
        .filter_map(|l| l.split(':').next())
        .map(str::trim)
        .collect();
    assert_eq!(devices, vec!["lo"], "{text}");
}
