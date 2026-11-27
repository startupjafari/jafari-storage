//! Serves the web console (a built single-page app) under `/console/` on
//! the admin listener. Paths are resolved strictly inside the console
//! directory; unknown paths fall back to `index.html` (client routing).

use std::path::{Component, Path, PathBuf};

use axum::body::Body;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// `rest` as a relative path with normal components only.
fn safe_relative(rest: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for c in Path::new(rest).components() {
        match c {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            _ => return None,
        }
    }
    Some(out)
}

fn with_security_headers(mut response: Response, immutable: bool) -> Response {
    let h = response.headers_mut();
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; \
             frame-ancestors 'none'; base-uri 'none'; form-action 'self'",
        ),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if immutable {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        }),
    );
    response
}

pub async fn serve(dir: &Path, rest: &str) -> Response {
    let Some(relative) = safe_relative(rest) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut path = dir.join(&relative);
    let is_file = tokio::fs::metadata(&path).await.is_ok_and(|m| m.is_file());
    if !is_file {
        // Missing assets are errors; anything else is a client route.
        if relative.starts_with("assets") {
            return StatusCode::NOT_FOUND.into_response();
        }
        path = dir.join("index.html");
    }
    match tokio::fs::read(&path).await {
        Ok(bytes) => {
            let immutable = relative.starts_with("assets") && is_file;
            let response = Response::builder()
                .header(header::CONTENT_TYPE, content_type(&path))
                .body(Body::from(bytes))
                .expect("valid response");
            with_security_headers(response, immutable)
        }
        Err(_) => (
            StatusCode::NOT_FOUND,
            "the console is not installed on this node (admin.console_dir)",
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_escapes() {
        assert!(safe_relative("../etc/passwd").is_none());
        assert!(safe_relative("/etc/passwd").is_none());
        assert!(safe_relative("assets/../../x").is_none());
        assert_eq!(
            safe_relative("assets/app.js").unwrap(),
            PathBuf::from("assets/app.js")
        );
        assert_eq!(safe_relative("").unwrap(), PathBuf::new());
    }

    #[tokio::test]
    async fn serves_files_and_falls_back_to_index() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("index.html"), "<html>app</html>").unwrap();
        std::fs::create_dir(dir.path().join("assets")).unwrap();
        std::fs::write(dir.path().join("assets/app.js"), "x").unwrap();
        let r = serve(dir.path(), "buckets/photos").await;
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers()[header::CACHE_CONTROL], "no-cache");
        let r = serve(dir.path(), "assets/app.js").await;
        assert!(
            r.headers()[header::CACHE_CONTROL]
                .to_str()
                .unwrap()
                .contains("immutable")
        );
        assert_eq!(
            serve(dir.path(), "assets/missing.js").await.status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            serve(dir.path(), "../secret").await.status(),
            StatusCode::NOT_FOUND
        );
    }
}
