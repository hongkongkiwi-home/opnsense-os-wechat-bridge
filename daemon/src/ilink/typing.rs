//! Typing indicator (§getconfig / sendtyping): per-contact ticket cache with
//! 540 s TTL (muse), getconfig on miss, refresh-once-on-failure then skip.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::ilink::errors::{classify, IlinkError};
use crate::ilink::types::{typing_status, BaseInfo, ConfigReq, ConfigResp, TypingReq};
use crate::net::client::Transport;
use crate::net::headers::{build_with_body, IlinkHeaders};

/// Ticket TTL (muse uses 540 s, hermes 600 s — muse is the safer margin).
pub const TICKET_TTL: Duration = Duration::from_secs(540);
/// getconfig/sendtyping timeout (hermes CONFIG_TIMEOUT_MS = 10 s).
pub const TYPING_TIMEOUT: Duration = Duration::from_secs(10);

/// Typing start/cancel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypingState {
    Start,
    Stop,
}

impl TypingState {
    pub fn status(self) -> i64 {
        match self {
            TypingState::Start => typing_status::START,
            TypingState::Stop => typing_status::STOP,
        }
    }
}

/// Per-contact typing_ticket cache. moka-free per plan: a plain mutex'd map.
pub struct TypingCache {
    inner: Mutex<HashMap<String, (String, Instant)>>,
    ttl: Duration,
}

impl TypingCache {
    pub fn new() -> Self {
        Self::with_ttl(TICKET_TTL)
    }

    pub fn with_ttl(ttl: Duration) -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
            ttl,
        }
    }

    /// Fresh (unexpired) ticket for a contact, if cached.
    pub fn get_fresh(&self, user_id: &str) -> Option<String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match inner.get(user_id) {
            Some((ticket, at)) if at.elapsed() < self.ttl => Some(ticket.clone()),
            _ => None,
        }
    }

    pub fn store(&self, user_id: &str, ticket: &str) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(user_id.to_string(), (ticket.to_string(), Instant::now()));
    }

    pub fn invalidate(&self, user_id: &str) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(user_id);
    }

    pub fn len(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }
}

impl Default for TypingCache {
    fn default() -> Self {
        Self::new()
    }
}

/// Fetch (or use cached) ticket, then send the typing status. On a failed
/// send the ticket is force-refreshed once; a second failure is returned as
/// an error (the engine skips typing silently — it must never block sends).
pub async fn send_typing(
    t: &dyn Transport,
    headers: &IlinkHeaders,
    cache: &TypingCache,
    ilink_user_id: &str,
    ctx: Option<&str>,
    state: TypingState,
) -> Result<(), IlinkError> {
    let mut ticket = match cache.get_fresh(ilink_user_id) {
        Some(t) => t,
        None => fetch_ticket(t, headers, cache, ilink_user_id, ctx).await?,
    };
    for attempt in 0..2 {
        if send_typing_raw(t, headers, ilink_user_id, &ticket, state).await.is_ok() {
            return Ok(());
        }
        if attempt == 0 {
            // Force-refresh once, then retry the send with the new ticket.
            cache.invalidate(ilink_user_id);
            ticket = fetch_ticket(t, headers, cache, ilink_user_id, ctx).await?;
        }
    }
    Err(IlinkError::Upstream {
        code: -1,
        errmsg: "sendtyping failed after ticket refresh".into(),
    })
}

/// getconfig on cache miss: {ilink_user_id, context_token?, base_info}.
async fn fetch_ticket(
    t: &dyn Transport,
    headers: &IlinkHeaders,
    cache: &TypingCache,
    ilink_user_id: &str,
    ctx: Option<&str>,
) -> Result<String, IlinkError> {
    let req = ConfigReq {
        ilink_user_id: ilink_user_id.to_string(),
        context_token: ctx.map(str::to_string),
        base_info: BaseInfo::new(),
    };
    let http = build_with_body(
        headers,
        "/ilink/bot/getconfig",
        None,
        &serde_json::to_value(&req)?,
    );
    let resp = super::send(t, http, TYPING_TIMEOUT).await?;
    let body: ConfigResp = serde_json::from_slice(&resp.body)?;
    if let Some(ret) = body.ret.filter(|r| *r != 0) {
        return Err(classify(ret, body.errmsg.as_deref().unwrap_or("")));
    }
    let ticket = body.typing_ticket.ok_or(IlinkError::Upstream {
        code: -1,
        errmsg: "getconfig returned no typing_ticket".into(),
    })?;
    if ticket.is_empty() {
        return Err(IlinkError::Upstream {
            code: -1,
            errmsg: "getconfig returned an empty typing_ticket".into(),
        });
    }
    cache.store(ilink_user_id, &ticket);
    Ok(ticket)
}

/// sendtyping {ilink_user_id, typing_ticket, status, base_info}.
async fn send_typing_raw(
    t: &dyn Transport,
    headers: &IlinkHeaders,
    ilink_user_id: &str,
    ticket: &str,
    state: TypingState,
) -> Result<(), IlinkError> {
    let req = TypingReq {
        ilink_user_id: ilink_user_id.to_string(),
        typing_ticket: ticket.to_string(),
        status: state.status(),
        base_info: BaseInfo::new(),
    };
    let http = build_with_body(
        headers,
        "/ilink/bot/sendtyping",
        None,
        &serde_json::to_value(&req)?,
    );
    let resp = super::send(t, http, TYPING_TIMEOUT).await?;
    let body: ConfigResp = serde_json::from_slice(&resp.body)?;
    match body.ret.filter(|r| *r != 0) {
        Some(ret) => Err(classify(ret, body.errmsg.as_deref().unwrap_or(""))),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ilink::testutil::{block_on, FakeTransport, Scripted};
    use crate::net::client::HttpResponse;
    use bytes::Bytes;

    fn json_resp(v: &serde_json::Value) -> Scripted {
        Scripted::Resp(HttpResponse {
            status: 200,
            headers: vec![("content-type".into(), "application/json".into())],
            body: Bytes::from(v.to_string()),
        })
    }

    fn headers() -> IlinkHeaders {
        IlinkHeaders {
            base_url: "https://ilinkai.weixin.qq.com".into(),
            token: Some("tok".into()),
            channel_version: crate::net::headers::CHANNEL_VERSION.into(),
        }
    }

    #[test]
    fn cache_miss_fetches_ticket_then_sends_typing() {
        let t = FakeTransport::new(vec![
            json_resp(&serde_json::json!({"ret":0,"errmsg":"","typing_ticket":"cGljaw=="})),
            json_resp(&serde_json::json!({"ret":0,"errmsg":""})),
            // Second send_typing: cache is warm → only a sendtyping.
            json_resp(&serde_json::json!({"ret":0,"errmsg":""})),
        ]);
        let h = headers();
        let cache = TypingCache::new();
        let out = block_on(send_typing(&t, &h, &cache, "peer", Some("ctx"), TypingState::Start));
        assert!(out.is_ok());

        // getconfig body shape.
        let cfg = t.request(0).body_json();
        assert_eq!(cfg["ilink_user_id"], serde_json::json!("peer"));
        assert_eq!(cfg["context_token"], serde_json::json!("ctx"));
        assert_eq!(cfg["base_info"]["channel_version"], serde_json::json!("2.2.0"));
        // sendtyping body shape: status 1 = start.
        let typing = t.request(1).body_json();
        assert_eq!(typing["ilink_user_id"], serde_json::json!("peer"));
        assert_eq!(typing["typing_ticket"], serde_json::json!("cGljaw=="));
        assert_eq!(typing["status"], serde_json::json!(1));

        // Warm cache: second call skips getconfig.
        let out2 = block_on(send_typing(&t, &h, &cache, "peer", None, TypingState::Stop));
        assert!(out2.is_ok());
        assert_eq!(t.request_count(), 3);
        assert_eq!(t.request(2).body_json()["status"], serde_json::json!(2));
    }

    #[test]
    fn failed_send_force_refreshes_once_then_skips() {
        let t = FakeTransport::new(vec![
            json_resp(&serde_json::json!({"ret":0,"typing_ticket":"old"})),
            // sendtyping with stale ticket fails.
            json_resp(&serde_json::json!({"ret":-1,"errmsg":"bad ticket"})),
            // Force-refresh…
            json_resp(&serde_json::json!({"ret":0,"typing_ticket":"new"})),
            // …and the retry succeeds.
            json_resp(&serde_json::json!({"ret":0,"errmsg":""})),
        ]);
        let h = headers();
        let cache = TypingCache::new();
        let out = block_on(send_typing(&t, &h, &cache, "peer", None, TypingState::Start));
        assert!(out.is_ok());
        assert_eq!(t.request_count(), 4);
        assert_eq!(t.request(2).body_json()["ilink_user_id"], serde_json::json!("peer"));
        assert_eq!(t.request(3).body_json()["typing_ticket"], serde_json::json!("new"));
    }

    #[test]
    fn failed_send_after_refresh_is_error() {
        let t = FakeTransport::new(vec![
            json_resp(&serde_json::json!({"ret":0,"typing_ticket":"t1"})),
            json_resp(&serde_json::json!({"ret":-1,"errmsg":"bad"})),
            json_resp(&serde_json::json!({"ret":0,"typing_ticket":"t2"})),
            json_resp(&serde_json::json!({"ret":-1,"errmsg":"still bad"})),
        ]);
        let h = headers();
        let cache = TypingCache::new();
        let out = block_on(send_typing(&t, &h, &cache, "peer", None, TypingState::Start));
        assert!(matches!(out, Err(IlinkError::Upstream { .. })));
        assert_eq!(t.request_count(), 4);
    }

    #[test]
    fn getconfig_failure_never_sends_typing() {
        let t = FakeTransport::new(vec![json_resp(&serde_json::json!(
            {"ret":-14,"errmsg":"session expired"}
        ))]);
        let h = headers();
        let cache = TypingCache::new();
        let out = block_on(send_typing(&t, &h, &cache, "peer", None, TypingState::Start));
        assert!(matches!(out, Err(IlinkError::StaleSession)));
        assert_eq!(t.request_count(), 1);
    }

    #[test]
    fn getconfig_without_ticket_is_error() {
        let t = FakeTransport::new(vec![json_resp(&serde_json::json!({"ret":0,"errmsg":""}))]);
        let h = headers();
        let cache = TypingCache::new();
        let out = block_on(send_typing(&t, &h, &cache, "peer", None, TypingState::Start));
        assert!(matches!(out, Err(IlinkError::Upstream { .. })));
    }

    #[test]
    fn ticket_cache_expires_at_ttl() {
        let cache = TypingCache::with_ttl(Duration::from_millis(10));
        cache.store("peer", "tk");
        assert_eq!(cache.get_fresh("peer").as_deref(), Some("tk"));
        std::thread::sleep(Duration::from_millis(15));
        assert_eq!(cache.get_fresh("peer"), None);
        assert_eq!(cache.len(), 1, "expired entries stay until refetch");
        cache.invalidate("peer");
        assert_eq!(cache.len(), 0);
    }
}
