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
    // §Phase 7: media downloads live per account under
    // `accounts/<id>/media/`; the legacy `<data_dir>/media` stays in the
    // scan for pre-upgrade files. Deterministic order (default account
    // first, then sorted ids) — names are seq-prefixed so cross-account
    // collisions are a corner case, not a design assumption.
    let mut roots: Vec<std::path::PathBuf> = Vec::new();
    let default = state.default_account();
    if let Some(d) = &default {
        roots.push(crate::store::session::account_dir(&state.cfg.data_dir, d).join("media"));
    }
    let mut others: Vec<std::path::PathBuf> = state
        .accounts_snapshot()
        .into_iter()
        .filter(|(id, _, _)| Some(id) != default.as_ref())
        .map(|(id, _, _)| {
            crate::store::session::account_dir(&state.cfg.data_dir, &id).join("media")
        })
        .collect();
    others.sort();
    roots.extend(others);
    roots.push(state.cfg.data_dir.join("media"));
    for media_dir in &roots {
        let path = media_dir.join(&file);
        // Belt and braces: the canonical path must stay inside the media
        // dir (both sides canonicalized — temp dirs are often under
        // symlinks).
        let canonical_base = path
            .parent()
            .and_then(|p| {
                // The file may not exist yet; canonicalize its dir chain.
                p.canonicalize().ok().or_else(|| media_dir.canonicalize().ok())
            })
            .unwrap_or_else(|| media_dir.clone());
        if !path
            .canonicalize()
            .map(|p| p.starts_with(&canonical_base))
            .unwrap_or(false)
        {
            continue;
        }
        if let Ok(bytes) = tokio::fs::read(&path).await {
            return (
                [
                    (header::CONTENT_TYPE, content_type(&file)),
                    // Never cached outside this origin and never MIME-sniffed
                    // (user-generated content).
                    (header::CACHE_CONTROL, "private, no-store"),
                    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                ],
                bytes,
            )
                .into_response();
        }
    }
    (
        StatusCode::NOT_FOUND,
        Json(err_body("media file not found")),
    )
        .into_response()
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
