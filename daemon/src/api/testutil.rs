//! Shared API test helpers: a loopback axum server plus request helpers
//! built on the crate's own [`HyperTls`] transport (no tower oneshot; the
//! same pattern the webhook tests use with a local plain-http server).

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use serde_json::Value;

use crate::config::Config;
use crate::ilink::testutil::FakeTransport;
use crate::net::client::{HyperTls, Transport};
use crate::net::headers::rand_u32;

use super::{AppState, SharedState};

pub const TEST_TOKEN: &str = "test-token-0123456789abcdef";

/// Test config: token fixed, temp data dir, zero send spacing (fast tests).
pub fn test_config(cidr: &str) -> (Config, PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "wxbr-api-{}-{}",
        std::process::id(),
        rand_u32()
    ));
    std::fs::create_dir_all(&dir).expect("temp data dir");
    let map = [
        ("WECHAT_TOKEN".to_string(), TEST_TOKEN.to_string()),
        ("WECHAT_DATA_DIR".to_string(), dir.to_string_lossy().into_owned()),
        ("WECHAT_SEND_SPACING_MS".to_string(), "0".to_string()),
        ("WECHAT_ALLOWED_CIDR".to_string(), cidr.to_string()),
    ]
    .into_iter()
    .collect::<std::collections::HashMap<_, _>>();
    let cfg = Config::from_lookup(|k| map.get(k).cloned()).expect("test config");
    (cfg, dir)
}

/// AppState with a FakeTransport underneath (scripts drive ilink responses).
pub fn test_state(cidr: &str) -> (SharedState, PathBuf, Arc<FakeTransport>) {
    test_state_with(cidr, Arc::new(FakeTransport::new(Vec::new())))
}

/// AppState over a caller-built transport (looping fakes for engine-backed
/// lifecycle tests).
pub fn test_state_with(
    cidr: &str,
    fake: Arc<FakeTransport>,
) -> (SharedState, PathBuf, Arc<FakeTransport>) {
    let (cfg, dir) = test_config(cidr);
    let transport: Arc<dyn Transport> = fake.clone();
    let webhook = crate::webhook::WebhookDispatcher::start(
        transport.clone(),
        None,
        cfg.webhook_secret.clone().unwrap_or_else(|| TEST_TOKEN.into()),
        Arc::new(Vec::new()),
        Duration::ZERO,
        1,
    );
    let token = cfg.resolve_token().expect("token");
    let state = Arc::new(AppState::new(cfg, token, transport, webhook.0));
    (state, dir, fake)
}

/// A minimal inbound user message for journal seeding.
pub fn test_message(from: &str, text: &str, id: u64) -> crate::ilink::types::Message {
    use crate::ilink::types::{Item, Message, MessageId};
    Message {
        seq: None,
        message_id: Some(MessageId(id)),
        from_user_id: Some(from.into()),
        to_user_id: None,
        client_id: None,
        create_time_ms: None,
        update_time_ms: None,
        delete_time_ms: None,
        session_id: None,
        group_id: None,
        message_type: Some(1),
        message_state: None,
        item_list: Some(vec![Item::text(text)]),
        context_token: None,
        run_id: None,
        extra: Default::default(),
    }
}

/// Append a message to the engine's journal, returning its seq.
pub fn journal_append(
    engine: &crate::engine::Engine,
    from: &str,
    text: &str,
    id: u64,
) -> u64 {
    let m = test_message(from, text, id);
    let raw = serde_json::to_value(&m).expect("serialize");
    engine
        .journal
        .append(&m, &raw)
        .expect("append")
        .expect("fresh id")
        .seq
}

/// Bind the router on a loopback port and serve in the background.
pub async fn spawn_app(state: SharedState) -> SocketAddr {
    let app = super::router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .expect("serve");
    });
    addr
}

/// A minimal confirmed session for engine installs in tests.
pub fn test_session(account: &str) -> crate::store::session::Session {
    crate::store::session::Session {
        account_id: account.into(),
        ilink_user_id: account.into(),
        ilink_bot_id: "bot-1".into(),
        token: "tok".into(),
        base_url: crate::config::DEFAULT_ILINK_BASE_URL.into(),
        cdn_base_url: crate::config::DEFAULT_ILINK_CDN_BASE_URL.into(),
        created_at: crate::store::unix_now(),
        last_refresh_at: crate::store::unix_now(),
        last_poll_at: None,
        spam_ticket: None,
    }
}

/// Fast engine options for tests: no spacing, no sweeper.
pub fn fast_engine_opts() -> crate::engine::EngineOptions {
    crate::engine::EngineOptions {
        auto_flush: true,
        send_spacing: Duration::ZERO,
        stale_retry: Duration::from_secs(1),
        pending_ttl_hours: 72,
        text_chunk_limit: 4000,
        flush_budget: 20,
        sweep_interval: Duration::ZERO,
        builtin_commands: false,
        alert_to: None,
    }
}

/// Build an engine from the state's transport/webhook (stores under the
/// account's namespaced dir, §Phase 7).
pub fn build_engine(
    state: &SharedState,
    account: &str,
) -> Arc<crate::engine::Engine> {
    let session = test_session(account);
    let dir = crate::store::session::account_dir(&state.cfg.data_dir, account);
    crate::engine::Engine::new(
        &dir,
        &session,
        fast_engine_opts(),
        state.transport.clone(),
        state.webhook.clone(),
    )
    .expect("engine")
}

/// Install an engine WITHOUT spawning the poll loop (no background getupdates
/// consumer racing the scripted responses). The SSE pump IS spawned so live
/// bus events reach `/api/v1/events`; the poll watch is still minted so
/// logout/poll_running behave.
pub fn set_engine(state: &SharedState, engine: Arc<crate::engine::Engine>) {
    let (tx, rx) = tokio::sync::watch::channel(false);
    super::lock_or_recover(&state.accounts).insert(
        engine.account_id.clone(),
        super::AccountSlot { engine: engine.clone(), poll_ctl: tx },
    );
    let mut default = super::lock_or_recover(&state.default_account);
    if default.is_none() {
        *default = Some(engine.account_id.clone());
    }
    drop(default);
    state.sse.set_journal(&engine.account_id, engine.journal.clone());
    // Subscribe before spawning (see AppState::install_account) so events
    // emitted right after install are buffered, not lost. The poll watch is
    // minted but engine.run is NOT spawned — scripted transports don't want
    // a live getupdates loop.
    let bus_rx = engine.subscribe();
    tokio::spawn(super::sse::pump(engine, state.sse.clone(), bus_rx, rx));
}

/// Full install (poll loop + sse pump) — only for tests whose fake loops a
/// getupdates tail (qr lifecycle). qr.rs tests call [`AppState::install_account`]
/// directly.
#[allow(dead_code)]
pub fn install_engine(state: &SharedState, engine: Arc<crate::engine::Engine>) {
    state.install_account(engine);
}

/// Raw HTTP/1.1 SSE reader (endpoint tests): sends the GET, accumulates
/// bytes for `read_for`, returns the SSE frames (event:/id:/data: blocks).
pub async fn read_sse(
    addr: std::net::SocketAddr,
    path_and_query: String,
    headers: Vec<(String, String)>,
    read_for: std::time::Duration,
) -> Vec<String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect");
    let mut req = format!(
        "GET {} HTTP/1.1\r\nHost: test\r\naccept: text/event-stream\r\n",
        path_and_query
    );
    for (k, v) in &headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.expect("write");
    let deadline = tokio::time::Instant::now() + read_for;
    let mut buf = Vec::new();
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let mut chunk = [0u8; 8192];
        match tokio::time::timeout(deadline - now, stream.read(&mut chunk)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => buf.extend_from_slice(&chunk[..n]),
            Ok(Err(_)) => break,
            Err(_) => break, // read timeout = deadline reached
        }
    }
    let text = String::from_utf8_lossy(&buf);
    text.split("\n\n")
        .filter(|f| f.contains("event:") || f.contains("data:"))
        .map(str::to_string)
        .collect()
}

/// Thin HTTP client over the crate transport for endpoint tests.
pub struct TestClient {
    addr: SocketAddr,
    transport: HyperTls,
}

pub struct TestResponse {
    pub status: u16,
    #[allow(dead_code)] // task 3.4 SSE header assertions
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
}

impl TestResponse {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    #[allow(dead_code)] // task 3.4 SSE header assertions
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

impl TestClient {
    pub fn new(addr: SocketAddr) -> Self {
        Self {
            addr,
            transport: HyperTls::new(),
        }
    }

    pub async fn send(
        &self,
        method: http::Method,
        path: &str,
        headers: Vec<(String, String)>,
        body: Option<Bytes>,
    ) -> TestResponse {
        let url = format!("http://{}{}{}", self.addr, path, "");
        let resp = self
            .transport
            .request(method, &url, &headers, body, Duration::from_secs(20), None)
            .await
            .expect("test request");
        TestResponse {
            status: resp.status,
            headers: resp.headers,
            body: resp.body,
        }
    }

    #[allow(dead_code)] // task 3.2+ endpoint tests
    pub async fn get(&self, path: &str, token: Option<&str>) -> TestResponse {
        self.send(http::Method::GET, path, auth_headers(token), None)
            .await
    }

    #[allow(dead_code)] // task 3.2+ endpoint tests
    pub async fn post_json(&self, path: &str, token: Option<&str>, body: Value) -> TestResponse {
        self.send(
            http::Method::POST,
            path,
            auth_headers(token),
            Some(Bytes::from(body.to_string())),
        )
        .await
    }

    #[allow(dead_code)] // task 3.2+ endpoint tests
    pub async fn post_empty(&self, path: &str, token: Option<&str>) -> TestResponse {
        self.send(http::Method::POST, path, auth_headers(token), None)
            .await
    }
}

/// Standard JSON + auth headers (`Authorization: Bearer …`).
pub fn auth_headers(token: Option<&str>) -> Vec<(String, String)> {
    let mut headers = vec![("content-type".to_string(), "application/json".to_string())];
    if let Some(t) = token {
        headers.push(("authorization".to_string(), format!("Bearer {t}")));
    }
    headers
}

/// Default bearer headers with the shared test token.
#[allow(dead_code)] // task 3.2+ endpoint tests
pub fn bearer() -> Vec<(String, String)> {
    auth_headers(Some(TEST_TOKEN))
}
