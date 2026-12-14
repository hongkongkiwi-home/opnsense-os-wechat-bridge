//! Facade app credentials (§Task 6.1 / §State `apps.json`): per-client
//! bearer tokens for the `/ilink/*` facade (Phase 6). The store keeps
//! `[{name, token, created_at}]` in `apps.json` (0600, atomic write) and one
//! facade poll cursor per app under `apps/<name>.cursor`. Listing never
//! re-reads or returns secrets — tokens are shown once, at creation.

use std::path::PathBuf;
use std::sync::Mutex;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{err_resp, SharedState};

/// Names are filesystem-safe (they name `apps/<name>.cursor` files) and
/// short: `[A-Za-z0-9_-]{1,32}`.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FacadeApp {
    pub name: String,
    pub token: String,
    pub created_at: u64,
    /// §Phase 7: the account this app is pinned to (None = every installed
    /// account — the pre-multi-account behavior, unchanged for old entries
    /// via the serde default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
}

/// Why a create failed (mapped to HTTP in [`create`]).
#[derive(Debug)]
pub enum CreateError {
    BadName,
    Duplicate,
    Io(std::io::Error),
}

/// In-memory handle over `apps.json`. The daemon is the only writer;
/// `load` archives a corrupt file via [`crate::store::load_or_init`].
pub struct AppStore {
    path: PathBuf,
    cursor_dir: PathBuf,
    apps: Mutex<Vec<FacadeApp>>,
}

impl AppStore {
    pub fn load(data_dir: &std::path::Path) -> Self {
        let path = data_dir.join("apps.json");
        let apps = crate::store::load_or_init::<Vec<FacadeApp>>(&path, &Vec::new())
            .unwrap_or_else(|e| {
                log::warn!("apps.json unavailable ({e}); starting with no facade apps");
                Vec::new()
            });
        let cursor_dir = data_dir.join("apps");
        let _ = crate::store::ensure_dir(&cursor_dir);
        Self {
            path,
            cursor_dir,
            apps: Mutex::new(apps),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<FacadeApp>> {
        self.apps.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn persist(&self, apps: &[FacadeApp]) -> std::io::Result<()> {
        // fsync: a minted token lost to a crash would be unrecoverable
        // (returned exactly once) — durability beats the extra ms here.
        crate::store::atomic_write(&self.path, &serde_json::to_vec(apps)?, true)
    }

    /// Register an app: validate the name, mint a 32-hex token, persist.
    /// `account` pins the app to one installed identity (None = all).
    pub fn create(&self, name: &str, account: Option<String>) -> Result<FacadeApp, CreateError> {
        if !valid_name(name) {
            return Err(CreateError::BadName);
        }
        let mut apps = self.lock();
        if apps.iter().any(|a| a.name == name) {
            return Err(CreateError::Duplicate);
        }
        let bytes = crate::ilink::media::random_bytes(16)
            .map_err(|e| CreateError::Io(std::io::Error::other(e.to_string())))?;
        let token = crate::ilink::media::hex_encode(&bytes);
        let app = FacadeApp {
            name: name.to_string(),
            token,
            created_at: crate::store::unix_now(),
            account,
        };
        apps.push(app.clone());
        self.persist(&apps).map_err(CreateError::Io)?;
        Ok(app)
    }

    /// Snapshot for listing (the caller decides which fields to expose).
    pub fn list(&self) -> Vec<FacadeApp> {
        self.lock().clone()
    }

    /// Revoke: drop the credential and its cursor file. Returns false when
    /// the name is unknown.
    pub fn revoke(&self, name: &str) -> std::io::Result<bool> {
        let removed = {
            let mut apps = self.lock();
            let before = apps.len();
            apps.retain(|a| a.name != name);
            let removed = apps.len() != before;
            if removed {
                self.persist(&apps)?;
            }
            removed
        };
        if removed {
            match std::fs::remove_file(self.cursor_path(name)) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(removed)
    }

    /// The app whose token matches `supplied` (constant time per entry;
    /// `find_map` so every candidate is compared without short-circuit
    /// leakage beyond the match itself).
    pub fn find_by_token(&self, supplied: &str) -> Option<String> {
        self.lock()
            .iter()
            .find_map(|a| super::auth::ct_eq(supplied, &a.token).then(|| a.name.clone()))
    }

    /// Per-app facade cursor file (`apps/<name>.cursor`).
    pub fn cursor_path(&self, name: &str) -> PathBuf {
        self.cursor_dir.join(format!("{name}.cursor"))
    }
}

/// POST /api/v1/ilink/apps {"name": "hermes"[, "account": "<id>"]} — mint
/// facade credentials. `account` pins the app to one installed identity;
/// omitted = every installed account (pre-multi-account behavior). The
/// token is returned exactly once.
pub async fn create(State(state): State<SharedState>, Json(body): Json<serde_json::Value>) -> Response {
    let name = body
        .get("name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim();
    let binding = body
        .get("account")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(id) = binding {
        let known = super::lock_or_recover(&state.accounts).contains_key(id);
        if !known {
            return err_resp(StatusCode::NOT_FOUND, format!("unknown account '{id}'"));
        }
    }
    let Some(engine) = state.engine() else {
        return err_resp(StatusCode::SERVICE_UNAVAILABLE, "not logged in");
    };
    match state.apps.create(name, binding.map(str::to_owned)) {
        Ok(app) => {
            // Wildcard listen (0.0.0.0/::) is not a usable client address:
            // render the docs' <router> placeholder and hint at it.
            let listen = state.cfg.listen;
            let (base_url, hint) = if listen.ip().is_unspecified() {
                (
                    format!("http://<router>:{}", listen.port()),
                    Some(format!(
                        "daemon listens on {listen}; replace <router> with \
                         the address clients use to reach it"
                    )),
                )
            } else {
                (format!("http://{listen}"), None)
            };
            let mut body = json!({
                "ok": true,
                "name": app.name,
                "base_url": base_url,
                "account_id": engine.account_id,
                "token": app.token,
            });
            if let Some(hint) = hint {
                body["hint"] = json!(hint);
            }
            Json(body).into_response()
        }
        Err(CreateError::BadName) => err_resp(
            StatusCode::BAD_REQUEST,
            "name must match [A-Za-z0-9_-]{1,32}",
        ),
        Err(CreateError::Duplicate) => {
            err_resp(StatusCode::CONFLICT, format!("app '{name}' already exists"))
        }
        Err(CreateError::Io(e)) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

/// GET /api/v1/ilink/apps — list app names and creation times; never tokens.
pub async fn list(State(state): State<SharedState>) -> Response {
    let apps: Vec<serde_json::Value> = state
        .apps
        .list()
        .iter()
        .map(|a| {
            json!({
                "name": a.name,
                "created_at": a.created_at,
                "account": a.account,
            })
        })
        .collect();
    Json(json!({"ok": true, "apps": apps})).into_response()
}

/// DELETE /api/v1/ilink/apps/{name} — revoke the credential and its cursor.
pub async fn revoke(State(state): State<SharedState>, Path(name): Path<String>) -> Response {
    match state.apps.revoke(&name) {
        Ok(true) => Json(json!({"ok": true, "revoked": true, "name": name})).into_response(),
        Ok(false) => err_resp(StatusCode::NOT_FOUND, format!("no such app '{name}'")),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[cfg(test)]
mod tests {
    use crate::api::testutil::{self, build_engine, set_engine, test_state, TestClient, TEST_TOKEN};
    use super::*;
    use std::net::SocketAddr;
    use std::path::PathBuf;

    /// State with an installed engine (so `account_id` resolves) + spawned app.
    async fn authed_app() -> (SharedState, PathBuf, SocketAddr) {
        let (state, dir, _fake) = test_state("");
        set_engine(&state, build_engine(&state, "acct@im.wechat"));
        let addr = testutil::spawn_app(state.clone()).await;
        (state, dir, addr)
    }

    async fn post_app(client: &TestClient, name: &str) -> testutil::TestResponse {
        client
            .post_json(
                "/api/v1/ilink/apps",
                Some(TEST_TOKEN),
                serde_json::json!({"name": name}),
            )
            .await
    }

    #[tokio::test]
    async fn create_returns_credentials_once() {
        let (_state, dir, addr) = authed_app().await;
        let client = TestClient::new(addr);
        let resp = post_app(&client, "hermes").await;
        assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
        let v = resp.json();
        assert_eq!(v["ok"], true);
        assert_eq!(v["name"], "hermes");
        assert_eq!(v["account_id"], "acct@im.wechat");
        // base_url derives from the configured listen address (§Task 6.1),
        // not the ephemeral test port. The test config listens on the
        // wildcard 0.0.0.0 → the docs' <router> placeholder + a hint.
        assert_eq!(v["base_url"], "http://<router>:9511");
        assert!(v["hint"]
            .as_str()
            .unwrap_or("")
            .contains("replace <router>"));
        let token = v["token"].as_str().expect("token").to_string();
        assert_eq!(token.len(), 32);
        assert!(token.chars().all(|c| c.is_ascii_hexdigit()));
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn duplicate_and_invalid_names() {
        let (_state, dir, addr) = authed_app().await;
        let client = TestClient::new(addr);
        assert_eq!(post_app(&client, "hermes").await.status, 200);
        assert_eq!(post_app(&client, "hermes").await.status, 409);
        for bad in ["", "has space", "has/slash", "über", &"a".repeat(33)] {
            assert_eq!(post_app(&client, bad).await.status, 400, "name {bad:?}");
        }
        // Boundary: 32 chars is fine.
        assert_eq!(post_app(&client, &"a".repeat(32)).await.status, 200);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn list_omits_tokens() {
        let (_state, dir, addr) = authed_app().await;
        let client = TestClient::new(addr);
        post_app(&client, "hermes").await;
        post_app(&client, "openclaw").await;
        let v = client
            .get("/api/v1/ilink/apps", Some(TEST_TOKEN))
            .await
            .json();
        let apps = v["apps"].as_array().expect("apps array");
        assert_eq!(apps.len(), 2);
        assert!(apps.iter().all(|a| a.get("token").is_none()), "{apps:?}");
        assert_eq!(apps[0]["name"], "hermes");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn revoke_removes_app_and_cursor_file() {
        let (state, dir, addr) = authed_app().await;
        let client = TestClient::new(addr);
        let token = post_app(&client, "hermes").await.json()["token"]
            .as_str()
            .unwrap()
            .to_string();
        // A facade cursor file exists (as the getupdates facade writes it).
        let cursor = state.apps.cursor_path("hermes");
        std::fs::write(&cursor, b"wbj1.7.abcd1234").unwrap();
        let resp = client
            .send(
                axum::http::Method::DELETE,
                "/api/v1/ilink/apps/hermes",
                testutil::auth_headers(Some(TEST_TOKEN)),
                None,
            )
            .await;
        assert_eq!(resp.status, 200);
        assert!(!cursor.exists(), "cursor file deleted");
        assert!(state.apps.find_by_token(&token).is_none(), "token revoked");
        // Unknown name → 404 envelope.
        assert_eq!(
            client
                .send(
                    axum::http::Method::DELETE,
                    "/api/v1/ilink/apps/hermes",
                    testutil::auth_headers(Some(TEST_TOKEN)),
                    None,
                )
                .await
                .status,
            404
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn name_validation() {
        assert!(valid_name("hermes"));
        assert!(valid_name("a-b_c9"));
        assert!(!valid_name(""));
        assert!(!valid_name("has space"));
        assert!(!valid_name("a/b"));
        assert!(!valid_name(&"a".repeat(33)));
        assert!(valid_name(&"a".repeat(32)));
    }

    #[test]
    fn app_store_round_trip_and_token_auth() {
        let dir = std::env::temp_dir().join(format!(
            "wxbr-apps-{}-{}",
            std::process::id(),
            crate::net::headers::rand_u32()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = AppStore::load(&dir);
        let app = store.create("hermes", None).expect("create");
        assert_eq!(app.token.len(), 32);
        assert_eq!(store.find_by_token(&app.token).as_deref(), Some("hermes"));
        assert_eq!(store.find_by_token("nope"), None);
        // Reload: credentials survive a restart.
        let reloaded = AppStore::load(&dir);
        assert_eq!(reloaded.find_by_token(&app.token).as_deref(), Some("hermes"));
        assert!(reloaded.revoke("hermes").expect("revoke"));
        assert_eq!(reloaded.find_by_token(&app.token), None);
        std::fs::remove_dir_all(dir).ok();
    }
}
