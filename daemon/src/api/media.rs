//! `/media/<file>` — serves downloaded inbound media from `<data_dir>/media`
//! (§State). Unauthenticated (yuuouu parity) but behind the CIDR gate; the
//! file name is a single path segment, so traversal is impossible by route
//! construction and re-checked defensively.

use axum::extract::{Path, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;

use super::{err_body, SharedState};

/// File extension → content type (§Media inbound extensions).
fn content_type(name: &str) -> &'static str {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "mp4" => "video/mp4",
        "silk" => "audio/silk",
        "wav" => "audio/wav",
        "amr" => "audio/amr",
        "txt" => "text/plain; charset=utf-8",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

pub async fn serve(State(state): State<SharedState>, Path(file): Path<String>) -> Response {
    // Route patterns can contain `/` only via the {*rest} wildcard — reject
    // anything that is not one plain segment.
    if file.is_empty() || file.contains('/') || file.contains('\\') || file.contains("..") {
        return (
            StatusCode::NOT_FOUND,
            Json(err_body("media file not found")),
        )
            .into_response();
    }
    let path = state.cfg.data_dir.join("media").join(&file);
    // Belt and braces: the canonical path must stay inside the media dir
    // (both sides canonicalized — temp dirs are often under symlinks).
    let media_dir = state.cfg.data_dir.join("media");
    let canonical_base = path
        .parent()
        .and_then(|p| {
            // The file may not exist yet; canonicalize its directory chain.
            p.canonicalize().ok().or_else(|| media_dir.canonicalize().ok())
        })
        .unwrap_or_else(|| media_dir.clone());
    if !path
        .canonicalize()
        .map(|p| p.starts_with(&canonical_base))
        .unwrap_or(false)
    {
        return (
            StatusCode::NOT_FOUND,
            Json(err_body("media file not found")),
        )
            .into_response();
    }
    match tokio::fs::read(&path).await {
        Ok(bytes) => (
            [
                (header::CONTENT_TYPE, content_type(&file)),
                // Never cached outside this origin and never MIME-sniffed
                // (user-generated content).
                (header::CACHE_CONTROL, "private, no-store"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            bytes,
        )
            .into_response(),
        Err(_) => (
            StatusCode::NOT_FOUND,
            Json(err_body("media file not found")),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_type_by_extension() {
        assert_eq!(content_type("1-photo.jpg"), "image/jpeg");
        assert_eq!(content_type("2-voice.silk"), "audio/silk");
        assert_eq!(content_type("3-clip.mp4"), "video/mp4");
        assert_eq!(content_type("4-data.bin"), "application/octet-stream");
        assert_eq!(content_type("5-notes.txt"), "text/plain; charset=utf-8");
    }
}
