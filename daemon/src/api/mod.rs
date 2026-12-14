//! Canonical HTTP API (`/api/v1`): auth middleware, router, shared state.
//!
//! The API is a *consumer* of the Phase 2 engine: handlers clone the engine
//! handle, drive its public methods and map [`crate::engine::outbound::SendResponse`]
//! values onto HTTP in one place (`api::send`) so engine evolution stays local.

pub mod auth;
pub mod apps;
pub mod compat;
pub mod events;
pub mod facade;
pub mod media;
pub mod messages;
pub mod qr;
pub mod send;
pub mod sse;
pub mod status;
pub mod webhooks;
pub mod webhooks_adapters;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use axum::response::{IntoResponse, Response};
use axum::{http::StatusCode, routing::{delete, get, post}, Json, Router};
use serde_json::json;
use tokio::sync::watch;

use crate::config::Config;
use crate::engine::Engine;
use crate::net::client::Transport;
use crate::webhook::WebhookDispatcher;

/// Test-only harness, compiled into the lib (not `#[cfg(test)]`) so
/// integration tests in `tests/` can drive the real API through it.
#[doc(hidden)]
pub mod testutil;

/// Aggregated daemon state shared by every handler. `engine`/`poll_ctl` are
/// swapped on QR re-login / logout; everything else is fixed at startup.
pub struct AppState {
    pub cfg: Config,
    /// Resolved API token (`WECHAT_TOKEN` or `<data_dir>/api-token`).
    pub token: String,
    /// §status uptime_s (task 3.2).
    #[allow(dead_code)]
    pub started_at: Instant,
    /// Shared iLink transport (QR login + rebuilt engines; tasks 3.2/3.3).
    #[allow(dead_code)]
    pub transport: Arc<dyn Transport>,
    /// Shared signed webhook dispatcher handle (one worker, cloned handles).
    pub webhook: WebhookDispatcher,
    /// Current engine, when a session is installed.
    engine: Mutex<Option<Arc<Engine>>>,
    /// Watch sender stopping the current poll loop (`true` = stop). A fresh
    /// channel is minted per installed engine.
    poll_ctl: Mutex<Option<watch::Sender<bool>>>,
    /// In-flight QR logins keyed by login_id (§Task 3.2).
    pub qr: Mutex<HashMap<String, qr::QrEntry>>,
    /// MCP server state (Phase 3b), set by main when `WECHAT_MCP_ENABLED=1`.
    /// Kept in a OnceLock because McpState holds an Arc back to this state.
    pub mcp: std::sync::OnceLock<crate::mcp::McpState<SharedState>>,
    /// SSE hub: ring + live fan-out for `/api/v1/events`.
    pub sse: sse::Hub,
    /// Facade app credentials (`apps.json`, §Task 6.1).
    pub apps: apps::AppStore,
    /// How long the facade `getupdates` long poll holds when the journal is
    /// quiet, in milliseconds (§Task 6.2; tests shorten this).
    pub facade_hold_ms: std::sync::atomic::AtomicU64,
    /// Stored acctweb real-name ticket (openclaw flow): set by
    /// `POST /api/v1/qr/realname`, consumed by the next `qr/start`.
    pub realname: Mutex<Option<crate::ilink::acctweb::TicketContext>>,
}
pub type SharedState = Arc<AppState>;

/// Lock helper that survives a poisoned mutex (a panic in a handler must not
/// take the whole API down; state fields are Option/atomic so a partially
/// updated state is still consistent to read).
pub(crate) fn lock_or_recover<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl AppState {
    pub fn new(
        cfg: Config,
        token: String,
        transport: Arc<dyn Transport>,
        webhook: WebhookDispatcher,
    ) -> Self {
        let data_dir = cfg.data_dir.clone();
        Self {
            cfg,
            token,
            started_at: Instant::now(),
            transport,
            webhook,
            engine: Mutex::new(None),
            poll_ctl: Mutex::new(None),
            qr: qr::qr_map(),
            mcp: std::sync::OnceLock::new(),
            sse: sse::Hub::new(),
            apps: apps::AppStore::load(&data_dir),
            facade_hold_ms: std::sync::atomic::AtomicU64::new(25_000),
            realname: Mutex::new(None),
        }
    }

    /// Clone the current engine handle (None until a session is installed).
    #[allow(dead_code)] // task 3.2 status/qr handlers
    pub fn engine(&self) -> Option<Arc<Engine>> {
        lock_or_recover(&self.engine).clone()
    }

    /// Install an engine: stops any previous poller, persists the slot, and
    /// spawns the poll loop + SSE pump on a fresh shutdown channel. Used by
    /// main at startup and by the QR login flow.
    pub fn install_engine(self: &Arc<Self>, engine: Arc<Engine>) {
        self.remove_engine(false);
        let (tx, rx) = watch::channel(false);
        let pump_rx = rx.clone();
        *lock_or_recover(&self.engine) = Some(engine.clone());
        *lock_or_recover(&self.poll_ctl) = Some(tx);
        self.sse.set_journal(engine.journal.clone());
        tokio::spawn(engine.clone().run(rx));
        // Subscribe to the bus BEFORE spawning the pump: the receiver
        // buffers until the pump task first polls, so a `login` emitted by
        // the caller right after install (QR confirm flow) is delivered to
        // connected /api/v1/events clients instead of being lost.
        let bus_rx = engine.subscribe();
        tokio::spawn(sse::pump(engine, self.sse.clone(), bus_rx, pump_rx));
    }

    /// Stop the current poller. `notify` fans the logout event out through
    /// the (still installed) engine first.
    pub fn remove_engine(&self, notify: bool) {
        if let Some(engine) = lock_or_recover(&self.engine).clone()
            && notify
        {
            engine.notify_logout();
        }
        if let Some(tx) = lock_or_recover(&self.poll_ctl).take() {
            let _ = tx.send(true);
        }
        *lock_or_recover(&self.engine) = None;
    }

    /// True while a poll loop is running (watch sender present and not fired).
    #[allow(dead_code)] // task 3.2 status handler
    pub fn poll_running(&self) -> bool {
        lock_or_recover(&self.poll_ctl)
            .as_ref()
            .map(|tx| !*tx.borrow())
            .unwrap_or(false)
    }

    /// A receiver on the current poller's shutdown watch: fires (`true`) on
    /// stop, closes when the engine is removed/swapped. The facade long poll
    /// selects against it so a hold never outlives the session (§Task 6.2).
    pub fn poll_ctl_subscribe(&self) -> Option<watch::Receiver<bool>> {
        lock_or_recover(&self.poll_ctl)
            .as_ref()
            .map(watch::Sender::subscribe)
    }
}

/// The identical `{"ok":false,"error":…}` envelope (§Canonical API).
pub(crate) fn err_body(error: impl std::fmt::Display) -> serde_json::Value {
    json!({"ok": false, "error": error.to_string()})
}

#[allow(dead_code)] // task 3.2+ handlers
pub(crate) fn err_resp(status: StatusCode, error: impl std::fmt::Display) -> Response {
    (status, Json(err_body(error))).into_response()
}

/// Router: `/healthz`, `/ui`, `/media/*`, the whole `/api/v1` scope, the
/// yuuouu-compatible `/api` scope (§Task 4.1 — same CIDR layer; its own
/// token layer exempts exactly `GET /api/status`) and — when MCP is
/// enabled — the permission-gated `POST /mcp` endpoint. The MCP endpoint
/// brings its own token + CIDR gate (a separate secret from the REST API)
/// and therefore mounts OUTSIDE the global CIDR layer.
pub fn router(state: SharedState) -> Router {
    let api = Router::new()
        .route("/status", get(status::status))
        .route("/qr/start", post(qr::start))
        .route("/qr/realname", get(qr::realname_status).post(qr::realname_start))
        .route("/qr/status", get(qr::status))
        .route("/qr/verify", post(qr::verify))
        .route("/logout", post(qr::logout))
        .route("/send", post(send::send))
        .route("/send/{kind}", post(send::send_media))
        .route("/send/voice", post(send::voice_dropped))
        .route("/typing", post(send::typing))
        .route("/pull", post(send::pull))
        .route("/messages", get(messages::messages))
        .route("/contacts", get(messages::contacts))
        .route("/delivery", get(messages::delivery))
        .route("/events", get(events::events))
        .route("/webhook/test", post(webhooks::webhook_test))
        .route(
            "/ilink/apps",
            post(apps::create).get(apps::list),
        )
        .route("/ilink/apps/{name}", delete(apps::revoke))
        // Unknown /api/v1 paths still answer with the JSON envelope — and
        // keep the router non-empty so the auth layer actually runs.
        .fallback(|| async { err_resp(StatusCode::NOT_FOUND, "not found") })
        // GET on a POST-only route (and friends) answers with the same
        // JSON envelope instead of axum's empty 405 — both fallbacks sit
        // inside the auth layer.
        .method_not_allowed_fallback(|| async {
            err_resp(StatusCode::METHOD_NOT_ALLOWED, "method not allowed")
        })
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth::auth,
        ));
    // yuuouu-compatible /api scope (§Task 4.1): token-gated except
    // GET /api/status (see compat.rs). Mounted before the shared CIDR layer
    // so both /api/v1 and /api sit behind it; matchit resolves the more
    // specific /api/v1 nest first (static segment priority).
    let compat = compat::compat_router(state.clone());
    let core = Router::new()
        .route("/healthz", get(healthz))
        .route("/media/{*file}", get(media::serve))
        .route("/ui", get(webui_page))
        .route("/ui/", get(webui_page))
        .nest("/api/v1", api)
        .nest("/api", compat)
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth::cidr_check,
        ))
        .with_state(state.clone());
    // §Task 6.2: the /ilink/* facade mounts outside the shared CIDR layer
    // with its own auth + CIDR gate (Bearer = app token or main API token),
    // the same pattern as /mcp.
    let core = core.merge(facade::router(state.clone()));
    match state.mcp.get() {
        Some(mcp) => core.merge(crate::mcp::router(mcp.clone())),
        None => core,
    }
}

async fn webui_page() -> Response {
    (
        [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
        crate::webui::html(),
    )
        .into_response()
}

async fn healthz() -> Response {
    Json(json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION"),
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::testutil::{self, spawn_app, test_state, TestClient, TEST_TOKEN};
    use serde_json::Value;

    /// Auth is the outermost `/api/v1` layer: a passing token reaches the
    /// (not yet existing) route and yields 404; a failing token yields the
    /// 401 envelope before routing. Both prove which layer answered.
    async fn probe(cidr: &str, path: &str, token: Option<&str>) -> (u16, Value) {
        let (state, dir, _fake) = test_state(cidr);
        let addr = spawn_app(state).await;
        let client = TestClient::new(addr);
        let resp = client
            .send(
                axum::http::Method::GET,
                path,
                testutil::auth_headers(token),
                None,
            )
            .await;
        let v = resp.json();
        std::fs::remove_dir_all(dir).ok();
        (resp.status, v)
    }

    #[tokio::test]
    async fn ui_page_is_served_without_a_token() {
        let (status, _body) = probe("", "/ui", None).await;
        assert_eq!(status, 200, "/ui is unauthenticated (token prompt lives in the page)");
        let (state, dir, _fake) = test_state("");
        let addr = spawn_app(state).await;
        let client = TestClient::new(addr);
        let r = client.get("/ui/", None).await;
        assert_eq!(r.status, 200);
        assert!(r.header("content-type").unwrap_or("").starts_with("text/html"));
        let html = String::from_utf8_lossy(&r.body).to_string();
        assert!(html.contains("api/v1/qr/start"), "page drives the QR endpoints");
        assert!(html.contains("EventSource"), "events panel uses SSE");
        assert!(!html.contains("http://") && !html.contains("https://"),
            "single-file page: no external URLs");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn missing_token_is_unauthorized() {
        let (status, body) = probe("", "/api/v1/status", None).await;
        assert_eq!(status, 401);
        assert_eq!(body["ok"], false);
        assert_eq!(body["error"], "unauthorized");
    }

    #[tokio::test]
    async fn wrong_token_is_unauthorized() {
        let (status, body) = probe("", "/api/v1/status", Some("not-the-token-value")).await;
        assert_eq!(status, 401);
        assert_eq!(body["error"], "unauthorized");
    }

    #[tokio::test]
    async fn bearer_header_is_accepted() {
        let (status, body) = probe("", "/api/v1/__nope", Some(TEST_TOKEN)).await;
        assert_eq!(status, 404, "past auth; the JSON fallback answers");
        assert_eq!(body["error"], "not found");
    }

    #[tokio::test]
    async fn get_on_post_only_route_is_a_json_405() {
        let (status, body) = probe("", "/api/v1/send", Some(TEST_TOKEN)).await;
        assert_eq!(status, 405);
        assert_eq!(body["ok"], false);
        assert_eq!(body["error"], "method not allowed");
        let (status, body) = probe("", "/api/v1/pull", Some(TEST_TOKEN)).await;
        assert_eq!(status, 405);
        assert_eq!(body["error"], "method not allowed");
    }

    #[tokio::test]
    async fn x_api_token_header_is_accepted() {
        let (state, dir, _fake) = test_state("");
        let addr = spawn_app(state).await;
        let client = TestClient::new(addr);
        let resp = client
            .send(
                axum::http::Method::GET,
                "/api/v1/__nope",
                vec![("x-api-token".to_string(), TEST_TOKEN.to_string())],
                None,
            )
            .await;
        std::fs::remove_dir_all(dir).ok();
        assert_eq!(resp.status, 404, "past auth; the JSON fallback answers");
        assert_eq!(resp.json()["error"], "not found");
    }

    #[tokio::test]
    async fn query_token_is_accepted() {
        let (status, body) = probe(
            "",
            &format!("/api/v1/__nope?token={TEST_TOKEN}&other=1"),
            None,
        )
        .await;
        assert_eq!(status, 404, "past auth; the JSON fallback answers");
        assert_eq!(body["error"], "not found");
    }

    #[tokio::test]
    async fn cidr_deny_is_forbidden_even_on_open_routes() {
        let (status, body) = probe("10.0.0.0/8", "/healthz", None).await;
        assert_eq!(status, 403);
        assert_eq!(body["ok"], false);
        assert_eq!(body["error"], "forbidden");
    }

    #[tokio::test]
    async fn cidr_allow_passes_healthz() {
        let (status, body) = probe("127.0.0.0/8", "/healthz", None).await;
        assert_eq!(status, 200);
        assert_eq!(body["ok"], true);
    }

    #[tokio::test]
    async fn media_route_is_unauthenticated_but_cidr_gated() {
        // Loopback client with an allow-all list: file missing → 404 envelope.
        let (status, body) = probe("", "/media/nope.bin", None).await;
        assert_eq!(status, 404);
        assert_eq!(body["error"], "media file not found");
        // Same request from a non-allowed source address is impossible on
        // loopback — the CIDR gate sits in front of /media (covered by
        // cidr_deny on /healthz, same layer).
    }
}


