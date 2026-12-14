//! QR login lifecycle (`/api/v1/qr/*`, `/api/v1/logout`): drives the
//! [`crate::ilink::login`] state machine one poll per request, renders the
//! liteapp URL as an inline SVG (`qrcode` crate) and swaps a freshly built
//! engine in on confirmation (§Canonical API: "on confirmed the session is
//! persisted and polling starts").

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use qrcode::QrCode;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::engine::Engine;
use crate::ilink::login::{Credentials, QrEvent, QrLogin};
use crate::store::session::{account_dir, delete_session_for, save_session_for, Session};
use crate::store::unix_now;

use super::{err_resp, lock_or_recover, SharedState};

/// QR validity window surfaced as `expires_in` (seconds).
pub const QR_TTL_SECS: u64 = 300;

/// In-flight QR login: the stateful [`QrLogin`] plus the caller deadline.
pub struct QrEntry {
    pub login: QrLogin,
    pub deadline: Instant,
}

/// Deserialize handler bodies tolerantly (serde ignores missing Option
/// fields; extra fields are dropped).
#[derive(Deserialize, Default)]
pub struct QrVerifyBody {
    #[serde(default)]
    pub login_id: String,
    #[serde(default)]
    pub verify_code: String,
}

#[derive(Deserialize)]
pub struct QrStatusQuery {
    pub login_id: String,
}

pub async fn start(State(state): State<SharedState>) -> Response {
    qr_start_core(&state).await
}

/// `POST /api/v1/qr/realname` — fetch an acctweb real-name ticket
/// (openclaw fetchBotSpamTicket): returns the browser `auth_url` the
/// operator must open plus the stored ticket metadata. The stored ticket
/// upgrades the next `POST /api/v1/qr/start`.
pub async fn realname_start(State(state): State<SharedState>) -> Response {
    match crate::ilink::acctweb::get_auth_url(&*state.transport, unix_now()).await {
        Ok(ctx) => {
            let body = json!({
                "ok": true,
                "bot_spam_ticket": ctx.bot_spam_ticket,
                "auth_url": ctx.auth_url,
                "expire_time": ctx.expire_time,
                "auth_wait_s": crate::ilink::acctweb::AUTH_WAIT_SECS,
                "next": "open auth_url in a browser, then GET /api/v1/qr/realname to poll, then POST /api/v1/qr/start",
            });
            *lock_or_recover(&state.realname) = Some(ctx);
            Json(body).into_response()
        }
        Err(e) => err_resp(StatusCode::BAD_GATEWAY, e),
    }
}

/// `GET /api/v1/qr/realname` — poll `query_auth_result` for the stored
/// ticket (openclaw queryBotSpamAuthResult). `passed` means the next
/// `qr/start` may proceed with the ticket.
pub async fn realname_status(State(state): State<SharedState>) -> Response {
    let ticket = lock_or_recover(&state.realname)
        .as_ref()
        .map(|t| t.bot_spam_ticket.clone());
    let Some(ticket) = ticket else {
        return err_resp(
            StatusCode::NOT_FOUND,
            "no realname ticket; POST /api/v1/qr/realname first",
        );
    };
    match crate::ilink::acctweb::query_auth_result(&*state.transport, &ticket).await {
        Ok(status) => Json(json!({
            "ok": true,
            "auth_status": status.as_str(),
            "bot_spam_ticket": ticket,
        }))
        .into_response(),
        Err(e) => err_resp(StatusCode::BAD_GATEWAY, e),
    }
}

/// QR start core (shared with the MCP `qr_login_start` tool).
pub(crate) async fn qr_start_core(state: &SharedState) -> Response {
    // A stored real-name ticket (from `POST /api/v1/qr/realname`) upgrades
    // the start to the POST variant and is consumed on use (openclaw
    // consumes it once the QR fetch succeeds).
    let ticket = lock_or_recover(&state.realname)
        .as_ref()
        .map(|t| t.bot_spam_ticket.clone());
    let login = match match ticket.as_deref() {
        Some(t) => QrLogin::start_with_ticket(&*state.transport, &state.cfg.ilink_base_url, Some(t))
            .await,
        None => QrLogin::start(&*state.transport, &state.cfg.ilink_base_url).await,
    } {
        Ok(l) => l,
        Err(e) => return err_resp(StatusCode::BAD_GATEWAY, e),
    };
    if ticket.is_some() {
        lock_or_recover(&state.realname).take();
    }
    let svg = match render_qr_svg(&login.qr_url) {
        Ok(svg) => svg,
        Err(e) => return err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    let body = json!({
        "ok": true,
        "login_id": login.login_id,
        "qrcode_url": login.qr_url,
        "qrcode_svg": svg,
        "expires_in": QR_TTL_SECS,
    });
    {
        // Opportunistic prune: deadline-elapsed entries die here too, so
        // abandoned logins cannot leak (review finding 9).
        let mut qrs = lock_or_recover(&state.qr);
        let now = Instant::now();
        qrs.retain(|_, e| now < e.deadline);
        qrs.insert(
            login.login_id.clone(),
            QrEntry {
                login,
                deadline: Instant::now() + Duration::from_secs(QR_TTL_SECS),
            },
        );
    }
    Json(body).into_response()
}

pub async fn status(
    State(state): State<SharedState>,
    Query(q): Query<QrStatusQuery>,
) -> Response {
    poll_step(state, q.login_id, None).await
}

pub async fn verify(
    State(state): State<SharedState>,
    Json(body): Json<QrVerifyBody>,
) -> Response {
    if body.login_id.is_empty() {
        return err_resp(StatusCode::BAD_REQUEST, "login_id is required");
    }
    poll_step(state, body.login_id, Some(body.verify_code)).await
}

/// One `get_qrcode_status` round for the given login; on confirmation the
/// session persists and a new engine takes over the poll loop.
/// Shared with the MCP `qr_login_status`/`qr_login_verify` tools.
pub(crate) async fn poll_step(
    state: SharedState,
    login_id: String,
    verify_code: Option<String>,
) -> Response {
    // Take the entry out (single-flight per login: a concurrent poll of the
    // same id 404s until this round finishes), so no state lock is held
    // across the network round trip. Other deadline-elapsed entries are
    // opportunistically pruned here; the polled entry keeps its explicit
    // "expired" response below.
    let entry = {
        let mut qrs = lock_or_recover(&state.qr);
        let now = Instant::now();
        qrs.retain(|id, e| id == &login_id || now < e.deadline);
        qrs.remove(&login_id)
    };
    let mut entry = match entry {
        Some(entry) => entry,
        None => return err_resp(StatusCode::NOT_FOUND, "unknown or expired login_id"),
    };
    if Instant::now() >= entry.deadline {
        return qr_body("expired", "QR login window elapsed; start again");
    }
    let event = match entry.login.poll(&*state.transport, verify_code.as_deref()).await {
        Ok(ev) => ev,
        Err(e) => {
            // Put the entry back so the GUI can retry after a hiccup.
            lock_or_recover(&state.qr).insert(login_id, entry);
            return err_resp(StatusCode::BAD_GATEWAY, e);
        }
    };
    // The refresh budget may have moved the entry's qr_url: re-insert first.
    lock_or_recover(&state.qr).insert(login_id.clone(), entry);
    match event {
        QrEvent::Waiting => qr_body("wait", "waiting for the QR to be scanned"),
        QrEvent::Scanned => qr_body("scanned", "scanned; awaiting confirmation"),
        QrEvent::Redirected(host) => {
            qr_body("wait", &format!("polling via redirect host {host}"))
        }
        QrEvent::NeedPin => qr_body(
            "need_verifycode",
            "enter the verification code shown on the phone",
        ),
        QrEvent::Refreshed { .. } | QrEvent::PinBlocked => {
            // The QR was auto-refreshed (expired budget or rejected PIN):
            // surface the NEW QR; the same login_id continues.
            let qr = {
                let qrs = lock_or_recover(&state.qr);
                qrs.get(&login_id).map(|e| e.login.qr_url.clone())
            };
            match qr {
                Some(url) => {
                    let mut body = match render_qr_svg(&url) {
                        Ok(svg) => json!({
                            "ok": true,
                            "status": "expired",
                            "message": if matches!(event, QrEvent::PinBlocked) {
                                "verify code rejected; scan the new QR"
                            } else {
                                "QR expired and refreshed; scan the new QR"
                            },
                            "login_id": login_id,
                            "qrcode_url": url,
                            "qrcode_svg": svg,
                        }),
                        Err(e) => return err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
                    };
                    if event == QrEvent::PinBlocked {
                        // Polling continues with the new QR — treat as wait
                        // with a fresh image, not a dead session.
                        body["status"] = Value::String("wait".into());
                    }
                    Json(body).into_response()
                }
                None => qr_body("expired", "QR login window elapsed; start again"),
            }
        }
        QrEvent::Expired => {
            lock_or_recover(&state.qr).remove(&login_id);
            qr_body("expired", "QR expired (refresh budget exhausted); start again")
        }
        QrEvent::Confirmed(creds) | QrEvent::AlreadyBound(creds) => {
            lock_or_recover(&state.qr).remove(&login_id);
            match finalize_login(&state, &creds).await {
                Ok(()) => Json(json!({
                    "ok": true,
                    "status": "confirmed",
                    "message": "login confirmed; polling started",
                    "account_id": creds.user_id,
                }))
                .into_response(),
                Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
            }
        }
    }
}

fn qr_body(status: &str, message: &str) -> Response {
    Json(json!({
        "ok": true,
        "status": status,
        "message": message,
    }))
    .into_response()
}

/// Persist the confirmed session, build the engine and start the poll loop.
async fn finalize_login(state: &SharedState, creds: &Credentials) -> Result<(), String> {
    let session = Session {
        account_id: creds.user_id.clone(),
        ilink_user_id: creds.user_id.clone(),
        ilink_bot_id: creds.bot_id.clone(),
        token: creds.token.clone(),
        base_url: creds.base_url.clone(),
        cdn_base_url: state.cfg.ilink_cdn_base_url.clone(),
        created_at: unix_now(),
        last_refresh_at: unix_now(),
        last_poll_at: None,
        spam_ticket: None,
    };
    save_session_for(&state.cfg.data_dir, &session).map_err(|e| {
        format!("cannot persist session: {e}")
    })?;
    // §Phase 7: every store for this account roots at its own directory.
    let dir = account_dir(&state.cfg.data_dir, &session.account_id);
    let engine = Engine::new(
        &dir,
        &session,
        state.cfg.engine_options(),
        state.transport.clone(),
        state.webhook.clone(),
    )
    .map_err(|e| format!("cannot open stores: {e}"))?;
    // Install BEFORE notify_login: install_account subscribes the SSE pump
    // to the engine bus, so the login event reaches connected
    // /api/v1/events clients (notify-then-install dropped it — review
    // finding).
    state.install_account(engine.clone());
    engine.notify_login();
    Ok(())
}

pub async fn logout(State(state): State<SharedState>) -> Response {
    logout_core(&state).await
}

/// Logout core (shared with the MCP `logout` tool). Logs out the DEFAULT
/// account (§Phase 7 task 7.2 adds per-account logout).
pub(crate) async fn logout_core(state: &SharedState) -> Response {
    let Some(account_id) = state.default_account() else {
        return err_resp(StatusCode::NOT_FOUND, "no account installed");
    };
    state.remove_engine(true);
    if let Err(e) = delete_session_for(&state.cfg.data_dir, &account_id) {
        return err_resp(StatusCode::INTERNAL_SERVER_ERROR, format!("logout failed: {e}"));
    }
    Json(json!({
        "ok": true,
        "logged_in": false,
        "message": "session cleared; poller stopped",
    }))
    .into_response()
}

/// Render the QR target (liteapp URL) as a self-contained SVG string.
pub(crate) fn render_qr_svg(url: &str) -> Result<String, String> {
    let code = QrCode::new(url.as_bytes()).map_err(|e| format!("cannot render QR: {e}"))?;
    Ok(code
        .render::<qrcode::render::svg::Color>()
        .dark_color(qrcode::render::svg::Color("#111111"))
        .light_color(qrcode::render::svg::Color("#ffffff"))
        .build())
}

/// QR state map constructor (owned by AppState).
pub fn qr_map() -> Mutex<HashMap<String, QrEntry>> {
    Mutex::new(HashMap::new())
}

#[cfg(test)]
mod tests {
    use super::super::testutil::{read_sse, spawn_app, test_state_with, TestClient, TEST_TOKEN};
    use super::*;
    use crate::ilink::testutil::FakeTransport;
    use serde_json::json;
    use std::sync::Arc;

    /// QR script + a getupdates tail the spawned engine poller can loop on.
    fn qr_fake() -> Arc<FakeTransport> {
        Arc::new(FakeTransport::new_looping(vec![
            Scripted::Resp(crate::net::client::HttpResponse {
                status: 200,
                headers: vec![("content-type".into(), "application/json".into())],
                body: bytes::Bytes::from(
                    json!({"ret":0,"qrcode":"lid-1","qrcode_img_content":"https://liteapp.weixin.qq.com/q/lid-1"})
                        .to_string(),
                ),
            }),
            json_resp(&json!({"status":"wait"})),
            json_resp(&json!({"status":"scaned"})),
            json_resp(&json!({"status":"need_verifycode"})),
            json_resp(&json!({
                "ret":0,"status":"confirmed","bot_token":"bot-tok-123",
                "ilink_bot_id":"bot-1","ilink_user_id":"user-9",
                "baseurl":"https://ilinkai.weixin.qq.com"})),
            json_resp(&json!({"ret":0,"get_updates_buf":"b1","msgs":[]})),
        ]))
    }

    fn json_resp(v: &serde_json::Value) -> Scripted {
        Scripted::Resp(crate::net::client::HttpResponse {
            status: 200,
            headers: vec![("content-type".into(), "application/json".into())],
            body: bytes::Bytes::from(v.to_string()),
        })
    }

    use crate::ilink::testutil::Scripted;

    async fn bearer_get(client: &TestClient, path: &str) -> (u16, serde_json::Value) {
        let r = client.get(path, Some(TEST_TOKEN)).await;
        (r.status, r.json())
    }
    #[tokio::test]
    async fn realname_flow_ticket_then_status_then_start_consumes_it() {
        let (state, dir, fake) = test_state_with(
            "",
            Arc::new(FakeTransport::new_looping(vec![
                // get_auth_url → ticket.
                json_resp(&json!({
                    "bot_spam_ticket": "c".repeat(32),
                    "auth_url": "https://weixin110.qq.com/security/verify?x=1",
                    "expire_time": 9999999999u64,
                })),
                // query_auth_result → pending.
                json_resp(&json!({"auth_status": 0})),
                // get_bot_qrcode (POST, ticket) → qr.
                json_resp(&json!({"ret":0,"qrcode":"lid-rn","qrcode_img_content":"https://liteapp.weixin.qq.com/q/lid-rn"})),
            ])),
        );
        let addr = spawn_app(state.clone()).await;
        let client = TestClient::new(addr);
        // 404 before any ticket exists.
        let (status, _) = bearer_get(&client, "/api/v1/qr/realname").await;
        assert_eq!(status, 404);
        // Start: fetches + stores the ticket.
        let r = client.post_empty("/api/v1/qr/realname", Some(TEST_TOKEN)).await;
        assert_eq!(r.status, 200, "{}", r.body.len());
        let b = r.json();
        assert_eq!(b["ok"], true);
        assert_eq!(b["auth_url"], "https://weixin110.qq.com/security/verify?x=1");
        assert_eq!(b["bot_spam_ticket"], "c".repeat(32));
        // Status: pending.
        let (status, b) = bearer_get(&client, "/api/v1/qr/realname").await;
        assert_eq!(status, 200);
        assert_eq!(b["auth_status"], "pending");
        // qr/start consumes the ticket (POST variant upstream).
        let r = client.post_empty("/api/v1/qr/start", Some(TEST_TOKEN)).await;
        assert_eq!(r.status, 200, "{}", r.body.len());
        assert_eq!(r.json()["login_id"], "lid-rn");
        // The upstream request carried the ticket in the POST body.
        let req = fake.request(2);
        assert_eq!(req.method, "POST");
        assert_eq!(req.body_json()["bot_spam_ticket"], "c".repeat(32));
        // Consumed: status 404s again.
        let (status, _) = bearer_get(&client, "/api/v1/qr/realname").await;
        assert_eq!(status, 404);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn qr_lifecycle_wait_scanned_pin_confirm_then_status_and_logout() {
        let (state, dir, _fake) = test_state_with("", qr_fake());
        let addr = spawn_app(state).await;
        let client = TestClient::new(addr);

        // start: renders the liteapp URL as SVG
        let r = client.post_empty("/api/v1/qr/start", Some(TEST_TOKEN)).await;
        assert_eq!(r.status, 200, "{}", r.body.len());
        let b = r.json();
        assert_eq!(b["ok"], true);
        assert_eq!(b["login_id"], "lid-1");
        assert_eq!(b["qrcode_url"], "https://liteapp.weixin.qq.com/q/lid-1");
        assert!(
            b["qrcode_svg"].as_str().unwrap_or("").contains("<svg"),
            "qrcode_svg must be an SVG document"
        );
        assert_eq!(b["expires_in"], 300);

        // wait → scanned → need_verifycode
        for expected in ["wait", "scanned", "need_verifycode"] {
            let (status, b) =
                bearer_get(&client, "/api/v1/qr/status?login_id=lid-1").await;
            assert_eq!(status, 200);
            assert_eq!(b["status"], expected, "body: {b}");
        }

        // verify with the PIN → confirmed; session persisted + poller starts
        let r = client
            .post_json(
                "/api/v1/qr/verify",
                Some(TEST_TOKEN),
                json!({"login_id":"lid-1","verify_code":"2468"}),
            )
            .await;
        assert_eq!(r.status, 200);
        let b = r.json();
        assert_eq!(b["status"], "confirmed");
        assert_eq!(b["account_id"], "user-9");

        // §status reflects the new session
        let (status, b) = bearer_get(&client, "/api/v1/status").await;
        assert_eq!(status, 200);
        assert_eq!(b["logged_in"], true);
        assert_eq!(b["account_id"], "user-9");
        assert_eq!(b["user_id"], "user-9");
        assert_eq!(b["base_url"], "https://ilinkai.weixin.qq.com");
        assert_eq!(b["poll_running"], true);
        assert_eq!(b["contacts"], 0);
        assert_eq!(b["pending_total"], 0);
        assert!(b["uptime_s"].is_u64());
        assert_eq!(b["version"], env!("CARGO_PKG_VERSION"));
        assert!(b["session_age_s"].is_u64());
        assert!(b["last_poll_at"].is_null() || b["last_poll_at"].is_u64());
        assert!(b["last_error"].is_null());

        // session.json persisted under the account's namespaced dir
        assert!(dir.join("accounts/user-9/session.json").exists());

        // logout: stops the poller and clears the session
        let r = client.post_empty("/api/v1/logout", Some(TEST_TOKEN)).await;
        assert_eq!(r.status, 200);
        assert_eq!(r.json()["logged_in"], false);
        assert!(!dir.join("accounts/user-9/session.json").exists());
        let (_status, b) = bearer_get(&client, "/api/v1/status").await;
        assert_eq!(b["logged_in"], false);
        assert_eq!(b["poll_running"], false);

        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn qr_status_unknown_login_id_is_404() {
        let (state, dir, _fake) = test_state_with("", qr_fake());
        let addr = spawn_app(state).await;
        let client = TestClient::new(addr);
        let r = client
            .get("/api/v1/qr/status?login_id=nope", Some(TEST_TOKEN))
            .await;
        assert_eq!(r.status, 404);
        assert_eq!(r.json()["ok"], false);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn qr_verify_requires_login_id() {
        let (state, dir, _fake) = test_state_with("", qr_fake());
        let addr = spawn_app(state).await;
        let client = TestClient::new(addr);
        let r = client
            .post_json(
                "/api/v1/qr/verify",
                Some(TEST_TOKEN),
                json!({"verify_code":"1"}),
            )
            .await;
        assert_eq!(r.status, 400);
        assert_eq!(r.json()["ok"], false);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn sse_client_connected_before_confirm_receives_login() {
        let (state, dir, _fake) = test_state_with("", qr_fake());
        let addr = spawn_app(state).await;
        let client = TestClient::new(addr);

        // Drive the QR flow up to "scanned" so only the confirm step is left.
        let r = client.post_empty("/api/v1/qr/start", Some(TEST_TOKEN)).await;
        assert_eq!(r.status, 200);
        for expected in ["wait", "scanned", "need_verifycode"] {
            let (status, b) = bearer_get(&client, "/api/v1/qr/status?login_id=lid-1").await;
            assert_eq!(status, 200);
            assert_eq!(b["status"], expected);
        }

        // The SSE client connects BEFORE the confirm request — the login
        // event must still reach it (pump subscribes at install, before
        // notify_login fires). The settle sleep lets the GET /events
        // handler reach its bus subscribe before the verify POST fires
        // (same pattern as the SSE tests in messages.rs).
        let reader = tokio::spawn(read_sse(
            addr,
            format!("/api/v1/events?token={TEST_TOKEN}"),
            Vec::new(),
            std::time::Duration::from_millis(1500),
        ));
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        let r = client
            .post_json(
                "/api/v1/qr/verify",
                Some(TEST_TOKEN),
                json!({"login_id":"lid-1","verify_code":"2468"}),
            )
            .await;
        assert_eq!(r.status, 200);
        assert_eq!(r.json()["status"], "confirmed");

        let frames = reader.await.expect("reader");
        assert!(
            frames.iter().any(|f| f.contains("event: login")),
            "SSE client connected before confirm must receive login: {frames:?}"
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn start_prunes_deadline_elapsed_entries() {
        let fake = Arc::new(FakeTransport::new_looping(vec![
            json_resp(&json!({"ret":0,"qrcode":"lid-1","qrcode_img_content":"https://liteapp.weixin.qq.com/q/lid-1"})),
            json_resp(&json!({"ret":0,"qrcode":"lid-2","qrcode_img_content":"https://liteapp.weixin.qq.com/q/lid-2"})),
        ]));
        let (state, dir, _fake) = test_state_with("", fake);
        let addr = spawn_app(state.clone()).await;
        let client = TestClient::new(addr);

        let r = client.post_empty("/api/v1/qr/start", Some(TEST_TOKEN)).await;
        assert_eq!(r.json()["login_id"], "lid-1");
        // Expire lid-1 in place (its window elapsed).
        {
            let mut qrs = lock_or_recover(&state.qr);
            qrs.get_mut("lid-1")
                .expect("lid-1 entry")
                .deadline = std::time::Instant::now() - std::time::Duration::from_secs(1);
        }
        // A subsequent start opportunistically prunes the dead entry.
        let r = client.post_empty("/api/v1/qr/start", Some(TEST_TOKEN)).await;
        assert_eq!(r.json()["login_id"], "lid-2");
        let qrs = lock_or_recover(&state.qr);
        assert!(!qrs.contains_key("lid-1"), "expired entry pruned by start");
        assert!(qrs.contains_key("lid-2"), "live entry kept");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn qr_svg_renders_a_scannable_document() {
        let svg = render_qr_svg("https://liteapp.weixin.qq.com/q/demo").unwrap();
        // The crate emits an xml declaration before the root element.
        assert!(svg.contains("<svg"), "svg: {svg}");
        assert!(svg.contains("viewBox") || svg.contains("shape-rendering"));
    }
}

