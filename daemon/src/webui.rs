//! `/ui` — the embedded single-file web UI (§Task 3.2: token prompt, QR
//! panel, status, recent events via SSE; zero external/CDN dependencies).

/// The full HTML document (include_str! keeps it a compile-time asset).
pub fn html() -> &'static str {
    include_str!("webui.html")
}
