//! QR login flow (§QR login state machine). `start` fetches the QR, `poll`
//! advances the state machine one status response at a time, `run` is the
//! blocking driver used by the daemon (deadline kept across QR refreshes,
//! muse L14 rule).

use std::time::{Duration, Instant};

use percent_encoding::{AsciiSet, utf8_percent_encode, CONTROLS};

/// Query-component encoding: keep RFC 3986 unreserved chars literal
/// (login ids and PINs contain `-` / `_` / `.`).
const QUERY_SET: &AsciiSet = &CONTROLS.add(b' ').add(b'"').add(b'#').add(b'&').add(b'+')
    .add(b'<').add(b'>').add(b'?').add(b'%');

use crate::ilink::errors::IlinkError;
use crate::ilink::types::{QrStartResp, QrStatusResp};
use crate::net::client::Transport;
use crate::net::headers::{build_get, IlinkHeaders};
use crate::store::session::{save_session, Session};

/// Status long poll holds up to 35 s server-side.
pub const QR_POLL_TIMEOUT: Duration = Duration::from_secs(35);
/// QR auto-refresh budget on `expired` (muse: max 3 refreshes, original
/// deadline kept).
pub const MAX_QR_REFRESHES: u8 = 3;
/// Pause between status polls in the blocking driver.
const POLL_PAUSE: Duration = Duration::from_secs(2);

/// Login credentials extracted from a `confirmed` / `binded_redirect` status.
#[derive(Debug, Clone, PartialEq)]
pub struct Credentials {
    pub token: String,
    pub bot_id: String,
    pub user_id: String,
    /// Switched base URL (response `baseurl`, else the poll base).
    pub base_url: String,
}

/// A confirmed/binded response must carry both ids; missing or empty is an
/// upstream error, never a silent "" default.
fn required_id(v: Option<String>, what: &str) -> Result<String, IlinkError> {
    v.filter(|s| !s.trim().is_empty())
        .ok_or(IlinkError::Upstream {
            code: -1,
            errmsg: format!("login response without {what}"),
        })
}

/// One step of the QR state machine.
#[derive(Debug, Clone, PartialEq)]
pub enum QrEvent {
    /// `wait` (and unrecognized statuses — keep polling, muse behavior).
    /// The 35 s long-poll timeout counts as a wait.
    Waiting,
    /// `scaned`: the QR was scanned on the phone, confirmation pending.
    Scanned,
    /// `scaned_but_redirect`: subsequent polls continue on the new host
    /// (already switched in `QrLogin::base_url`).
    Redirected(String),
    /// `need_verifycode` | `confirmed_but_need_verifycode`: surface the PIN
    /// prompt; resubmit with `verify_code`.
    NeedPin,
    /// `verify_code_blocked`: PIN cleared and a fresh QR was fetched; surface
    /// the new QR.
    PinBlocked,
    /// `expired` and the QR was auto-refreshed (≤3, same deadline); carries
    /// the new login id + QR URL.
    Refreshed { login_id: String, qr_url: String },
    /// `expired` with the refresh budget exhausted.
    Expired,
    /// `confirmed`: full credentials.
    Confirmed(Credentials),
    /// `binded_redirect` with a bot token: already bound, reuse the creds.
    AlreadyBound(Credentials),
}

/// Result of the blocking driver (`QrLogin::run`).
#[derive(Debug, Clone, PartialEq)]
pub enum QrOutcome {
    /// Confirmed (or bind-with-token) and persisted when a data_dir was given.
    LoggedIn(Credentials),
    /// A PIN is required; resubmit via `run(.., Some(pin))` with the same
    /// login state.
    NeedPin,
    /// The PIN was rejected too many times; the QR was already refreshed —
    /// surface the new QR (`login_id` / `qr_url` on the QrLogin).
    PinBlocked,
    /// Original deadline reached.
    Deadline,
}

/// In-flight QR login state.
#[derive(Debug, Clone)]
pub struct QrLogin {
    /// Current poll base (switched by `scaned_but_redirect` / QR refresh).
    pub base_url: String,
    /// login_id = the QR token.
    pub login_id: String,
    /// Renderable QR target (liteapp URL) for the GUI.
    pub qr_url: String,
    /// Pause between polls in the blocking driver (2 s; shortened in tests).
    pub poll_pause: Duration,
    refreshes: u8,
}

impl QrLogin {
    /// `GET ilink/bot/get_bot_qrcode?bot_type=3` (hermes/muse style).
    pub async fn start(t: &dyn Transport, base_url: &str) -> Result<Self, IlinkError> {
        Self::start_with_ticket(t, base_url, None).await
    }

    /// QR start with an optional acctweb real-name ticket (openclaw
    /// login-qr.ts:174-189): when a ticket is present the upstream call
    /// switches to the POST variant carrying
    /// `{local_token_list: [], bot_spam_ticket}` — the GET variant has no
    /// way to pass it.
    pub async fn start_with_ticket(
        t: &dyn Transport,
        base_url: &str,
        ticket: Option<&str>,
    ) -> Result<Self, IlinkError> {
        let headers = IlinkHeaders {
            base_url: base_url.to_string(),
            token: None,
            channel_version: crate::net::headers::CHANNEL_VERSION.to_string(),
        };
        let resp = match ticket {
            Some(ticket) => {
                let body = serde_json::json!({
                    "local_token_list": [],
                    "bot_spam_ticket": ticket,
                });
                let req = crate::net::headers::build_with_body(
                    &headers,
                    "/ilink/bot/get_bot_qrcode",
                    Some("bot_type=3"),
                    &body,
                );
                super::send(t, req, QR_POLL_TIMEOUT).await?
            }
            None => {
                let req = build_get(&headers, "/ilink/bot/get_bot_qrcode", Some("bot_type=3"));
                super::send(t, req, QR_POLL_TIMEOUT).await?
            }
        };
        let body: QrStartResp = serde_json::from_slice(&resp.body)?;
        Ok(Self {
            base_url: base_url.to_string(),
            qr_url: body
                .qrcode_img_content
                .clone()
                .unwrap_or_else(|| body.qrcode.clone()),
            login_id: body.qrcode,
            poll_pause: POLL_PAUSE,
            refreshes: 0,
        })
    }

    /// Advance the state machine by one `get_qrcode_status` call.
    pub async fn poll(
        &mut self,
        t: &dyn Transport,
        verify_code: Option<&str>,
    ) -> Result<QrEvent, IlinkError> {
        let mut query =
            format!("qrcode={}", utf8_percent_encode(&self.login_id, QUERY_SET));
        if let Some(pin) = verify_code {
            query.push_str(&format!("&verify_code={}", utf8_percent_encode(pin, QUERY_SET)));
        }
        let headers = IlinkHeaders {
            base_url: self.base_url.clone(),
            token: None,
            channel_version: crate::net::headers::CHANNEL_VERSION.to_string(),
        };
        let req = build_get(&headers, "/ilink/bot/get_qrcode_status", Some(&query));
        let resp = match super::send(t, req, QR_POLL_TIMEOUT).await {
            Ok(r) => r,
            // The long-poll timeout is equivalent to a `wait` response.
            Err(IlinkError::Timeout) => return Ok(QrEvent::Waiting),
            Err(e) => return Err(e),
        };
        let body: QrStatusResp = serde_json::from_slice(&resp.body)?;

        match body.status.as_deref() {
            Some("confirmed") => {
                let token = body.bot_token.ok_or(IlinkError::Upstream {
                    code: -1,
                    errmsg: "confirmed without bot_token".into(),
                })?;
                Ok(QrEvent::Confirmed(Credentials {
                    token,
                    bot_id: required_id(body.ilink_bot_id, "ilink_bot_id")?,
                    user_id: required_id(body.ilink_user_id, "ilink_user_id")?,
                    base_url: body.baseurl.unwrap_or_else(|| self.base_url.clone()),
                }))
            }
            Some("binded_redirect") => {
                // Already bound: success only when a token is present (muse:
                // binded_no_token is a failure).
                match body.bot_token {
                    Some(token) => Ok(QrEvent::AlreadyBound(Credentials {
                        token,
                        bot_id: required_id(body.ilink_bot_id, "ilink_bot_id")?,
                        user_id: required_id(body.ilink_user_id, "ilink_user_id")?,
                        base_url: body.baseurl.unwrap_or_else(|| self.base_url.clone()),
                    })),
                    None => Err(IlinkError::Upstream {
                        code: -1,
                        errmsg: "binded_redirect without bot_token".into(),
                    }),
                }
            }
            Some("scaned_but_redirect") => {
                let host = body.redirect_host.ok_or(IlinkError::Upstream {
                    code: -1,
                    errmsg: "scaned_but_redirect without redirect_host".into(),
                })?;
                self.base_url = format!("https://{host}");
                Ok(QrEvent::Redirected(host))
            }
            Some("need_verifycode") | Some("confirmed_but_need_verifycode") => Ok(QrEvent::NeedPin),
            Some("verify_code_blocked") => {
                // Reset the PIN (caller-supplied) and fetch a fresh QR.
                self.refresh_qr(t).await?;
                Ok(QrEvent::PinBlocked)
            }
            Some("expired") => {
                if self.refreshes >= MAX_QR_REFRESHES {
                    return Ok(QrEvent::Expired);
                }
                self.refresh_qr(t).await?;
                Ok(QrEvent::Refreshed {
                    login_id: self.login_id.clone(),
                    qr_url: self.qr_url.clone(),
                })
            }
            Some("scaned") => Ok(QrEvent::Scanned),
            // "wait" and unrecognized spellings → keep polling (muse).
            // "canceled" is terminal: the login was rejected on the phone —
            // fail fast instead of polling to the deadline (muse
            // LOGIN_FAILED:canceled).
            Some("canceled") => Err(IlinkError::Upstream {
                code: -1,
                errmsg: "login canceled".into(),
            }),
            _ => Ok(QrEvent::Waiting),
        }
    }

    /// Fetch a fresh QR on the current base; counts against the refresh
    /// budget. The original deadline is the caller's concern (muse L14).
    async fn refresh_qr(&mut self, t: &dyn Transport) -> Result<(), IlinkError> {
        let fresh = Self::start(t, &self.base_url).await?;
        self.login_id = fresh.login_id;
        self.qr_url = fresh.qr_url;
        self.refreshes += 1;
        Ok(())
    }

    /// Blocking driver: poll until confirmed, PIN needed, PIN blocked, or the
    /// deadline. Transport timeouts are soft (continue polling). Persists the
    /// session on success when `data_dir` is given.
    pub async fn run(
        &mut self,
        t: &dyn Transport,
        data_dir: Option<&std::path::Path>,
        cdn_base_url: &str,
        verify_code: Option<String>,
        deadline: Instant,
    ) -> Result<QrOutcome, IlinkError> {
        loop {
            if Instant::now() >= deadline {
                return Ok(QrOutcome::Deadline);
            }
            let event = match self.poll(t, verify_code.as_deref()).await {
                Ok(ev) => ev,
                // Transient transport/parse hiccups during the login window
                // soft-retry after the poll pause (muse except-continue);
                // only the deadline (checked at the loop top) bounds them.
                Err(e @ (IlinkError::Net(_) | IlinkError::Json(_))) => {
                    log::warn!("qr status poll failed ({e}); retrying");
                    tokio::time::sleep(self.poll_pause).await;
                    continue;
                }
                // Upstream rejections (canceled, missing ids, …) fail fast.
                Err(e) => return Err(e),
            };
            match event {
                QrEvent::Waiting
                | QrEvent::Scanned
                | QrEvent::Redirected(_)
                | QrEvent::Refreshed { .. } => {
                    tokio::time::sleep(self.poll_pause).await;
                }
                QrEvent::NeedPin => return Ok(QrOutcome::NeedPin),
                QrEvent::PinBlocked => {
                    // The PIN was rejected; the QR was refreshed — caller
                    // clears the PIN and surfaces the new QR.
                    return Ok(QrOutcome::PinBlocked);
                }
                QrEvent::Expired => {
                    return Err(IlinkError::Upstream {
                        code: -1,
                        errmsg: "QR expired and refresh budget exhausted".into(),
                    })
                }
                QrEvent::Confirmed(creds) | QrEvent::AlreadyBound(creds) => {
                    if let Some(dir) = data_dir {
                        save_session(
                            dir,
                            &Session {
                                account_id: creds.user_id.clone(),
                                ilink_user_id: creds.user_id.clone(),
                                ilink_bot_id: creds.bot_id.clone(),
                                token: creds.token.clone(),
                                base_url: creds.base_url.clone(),
                                cdn_base_url: cdn_base_url.to_string(),
                                created_at: crate::store::unix_now(),
                                last_refresh_at: crate::store::unix_now(),
                                last_poll_at: None,
                                spam_ticket: None,
                            },
                        )?;
                    }
                    return Ok(QrOutcome::LoggedIn(creds));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ilink::testutil::{block_on, FakeTransport, Scripted};
    use crate::net::client::HttpResponse;
    use bytes::Bytes;
    use std::path::PathBuf;

    fn tempdir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wxbr-login-{name}-{}-{}",
            std::process::id(),
            crate::net::headers::rand_u32()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn json_resp(v: &serde_json::Value) -> Scripted {
        Scripted::Resp(HttpResponse {
            status: 200,
            headers: vec![("content-type".into(), "application/json".into())],
            body: Bytes::from(v.to_string()),
        })
    }

    const BASE: &str = "https://ilinkai.weixin.qq.com";

    #[test]
    fn start_with_ticket_uses_the_post_variant() {
        let t = FakeTransport::new(vec![json_resp(
            &serde_json::json!({"ret":0,"qrcode":"qr-tok-2","qrcode_img_content":"https://liteapp.weixin.qq.com/q/qr-tok-2"}),
        )]);
        let ticket = "a".repeat(32);
        let login = block_on(QrLogin::start_with_ticket(&t, BASE, Some(&ticket))).unwrap();
        assert_eq!(login.login_id, "qr-tok-2");
        let req = t.last_request();
        assert_eq!(req.method, "POST");
        assert!(req.url.ends_with("/ilink/bot/get_bot_qrcode?bot_type=3"));
        let body = req.body_json();
        assert_eq!(body["bot_spam_ticket"], serde_json::json!(ticket));
        assert_eq!(body["local_token_list"], serde_json::json!([]));
    }

    #[test]
    fn start_uses_get_bot_qrcode_bot_type_3() {
        let t = FakeTransport::new(vec![json_resp(
            &serde_json::json!({"ret":0,"qrcode":"qr-tok-1","qrcode_img_content":"https://liteapp.weixin.qq.com/q/qr-tok-1"}),
        )]);
        let mut login = block_on(QrLogin::start(&t, BASE)).unwrap();
        login.poll_pause = Duration::from_millis(1);
        assert_eq!(login.login_id, "qr-tok-1");
        assert_eq!(login.qr_url, "https://liteapp.weixin.qq.com/q/qr-tok-1");
        let req = t.last_request();
        assert_eq!(req.method, "GET");
        assert!(req.url.ends_with("/ilink/bot/get_bot_qrcode?bot_type=3"));
        // GETs carry only iLink-App-Id + ClientVersion (no auth headers).
        assert!(req.header("authorization").is_none());
        assert_eq!(req.header("ilink-app-id"), Some("bot"));
    }

    #[test]
    fn full_flow_redirect_pin_confirm_persists_session() {
        let t = FakeTransport::new(vec![
            json_resp(&serde_json::json!({"ret":0,"qrcode":"qr-tok-1","qrcode_img_content":"https://liteapp.weixin.qq.com/q/qr-tok-1"})),
            json_resp(&serde_json::json!({"status":"wait"})),
            json_resp(&serde_json::json!({"status":"scaned_but_redirect","redirect_host":"redirect.weixin.qq.com"})),
            json_resp(&serde_json::json!({"status":"need_verifycode"})),
            json_resp(&serde_json::json!({"ret":0,"status":"confirmed","bot_token":"tok-9","ilink_bot_id":"bot-7","ilink_user_id":"user-7","baseurl":"https://redirect.weixin.qq.com"})),
        ]);
        let mut login = block_on(QrLogin::start(&t, BASE)).unwrap();
        login.poll_pause = Duration::from_millis(1);

        // wait → keep polling
        let ev = block_on(login.poll(&t, None)).unwrap();
        assert_eq!(ev, QrEvent::Waiting);
        // redirect → poll base switches
        let ev = block_on(login.poll(&t, None)).unwrap();
        assert_eq!(ev, QrEvent::Redirected("redirect.weixin.qq.com".into()));
        assert_eq!(login.base_url, "https://redirect.weixin.qq.com");
        // PIN needed → surface
        let ev = block_on(login.poll(&t, None)).unwrap();
        assert_eq!(ev, QrEvent::NeedPin);
        // Resubmit with the pin: request carries verify_code on the
        // redirected host.
        let ev = block_on(login.poll(&t, Some("123456"))).unwrap();
        assert!(matches!(ev, QrEvent::Confirmed(_)));
        let req = t.last_request();
        assert!(req
            .url
            .starts_with("https://redirect.weixin.qq.com/ilink/bot/get_qrcode_status?"));
        assert!(req.url.contains("qrcode=qr-tok-1"));
        assert!(req.url.contains("verify_code=123456"));
    }

    #[test]
    fn driver_persists_session_on_confirm() {
        let dir = tempdir("driver");
        let t = FakeTransport::new(vec![
            json_resp(&serde_json::json!({"ret":0,"qrcode":"qr-tok-1","qrcode_img_content":"https://liteapp.weixin.qq.com/q/qr-tok-1"})),
            json_resp(&serde_json::json!({"status":"scaned_but_redirect","redirect_host":"redirect.weixin.qq.com"})),
            json_resp(&serde_json::json!({"status":"need_verifycode"})),
        ]);
        let mut login = block_on(QrLogin::start(&t, BASE)).unwrap();
        login.poll_pause = Duration::from_millis(1);
        let outcome = block_on(login.run(
            &t,
            Some(&dir),
            "https://novac2c.cdn.weixin.qq.com/c2c",
            None,
            Instant::now() + Duration::from_secs(10),
        ))
        .unwrap();
        assert_eq!(outcome, QrOutcome::NeedPin);
        // The redirect switch happened inside the driver.
        assert!(t.request(2).url.contains("redirect.weixin.qq.com"));

        // PIN supplied → resumes on the redirected host with verify_code and
        // persists the session.
        let t2 = FakeTransport::new(vec![json_resp(&serde_json::json!(
            {"ret":0,"status":"confirmed","bot_token":"tok-9","ilink_bot_id":"bot-7","ilink_user_id":"user-7","baseurl":"https://redirect.weixin.qq.com"}
        ))]);
        let outcome = block_on(login.run(
            &t2,
            Some(&dir),
            "https://novac2c.cdn.weixin.qq.com/c2c",
            Some("123456".into()),
            Instant::now() + Duration::from_secs(10),
        ))
        .unwrap();
        let creds = match outcome {
            QrOutcome::LoggedIn(c) => c,
            other => panic!("want LoggedIn, got {other:?}"),
        };
        assert_eq!(creds.token, "tok-9");
        assert_eq!(creds.user_id, "user-7");
        assert_eq!(creds.base_url, "https://redirect.weixin.qq.com");
        assert!(t2.last_request().url.contains("verify_code=123456"));

        let session =
            crate::store::session::load_session(&dir).unwrap().expect("session.json");
        assert_eq!(session.token, "tok-9");
        assert_eq!(session.ilink_user_id, "user-7");
        assert_eq!(session.ilink_bot_id, "bot-7");
        assert_eq!(session.base_url, "https://redirect.weixin.qq.com");
        assert_eq!(session.cdn_base_url, "https://novac2c.cdn.weixin.qq.com/c2c");
        assert_eq!(session.account_id, "user-7");
        let (_, mode) = crate::store::session::read_session_file_mode(
            &crate::store::session::session_path(&dir),
        )
        .unwrap();
        assert_eq!(mode, 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn expired_refreshes_keep_login_state() {
        let t = FakeTransport::new(vec![
            json_resp(&serde_json::json!({"ret":0,"qrcode":"qr-tok-1","qrcode_img_content":"https://liteapp.weixin.qq.com/q/qr-tok-1"})),
            json_resp(&serde_json::json!({"status":"expired"})),
            json_resp(&serde_json::json!({"ret":0,"qrcode":"qr-tok-2","qrcode_img_content":"https://liteapp.weixin.qq.com/q/qr-tok-2"})),
            json_resp(&serde_json::json!({"status":"expired"})),
            json_resp(&serde_json::json!({"ret":0,"qrcode":"qr-tok-3","qrcode_img_content":"https://liteapp.weixin.qq.com/q/qr-tok-3"})),
            json_resp(&serde_json::json!({"status":"expired"})),
            json_resp(&serde_json::json!({"ret":0,"qrcode":"qr-tok-4","qrcode_img_content":"https://liteapp.weixin.qq.com/q/qr-tok-4"})),
            json_resp(&serde_json::json!({"status":"expired"})),
            json_resp(&serde_json::json!({"ret":0,"qrcode":"qr-tok-5","qrcode_img_content":"https://liteapp.weixin.qq.com/q/qr-tok-5"})),
            json_resp(&serde_json::json!({"status":"expired"})),
        ]);
        let mut login = block_on(QrLogin::start(&t, BASE)).unwrap();
        login.poll_pause = Duration::from_millis(1);
        // Three refreshes succeed, each producing a new login id.
        for expected in ["qr-tok-2", "qr-tok-3", "qr-tok-4"] {
            let ev = block_on(login.poll(&t, None)).unwrap();
            assert_eq!(
                ev,
                QrEvent::Refreshed {
                    login_id: expected.into(),
                    qr_url: format!("https://liteapp.weixin.qq.com/q/{expected}")
                }
            );
        }
        // Budget exhausted → terminal Expired, no further QR fetches.
        let ev = block_on(login.poll(&t, None)).unwrap();
        assert_eq!(ev, QrEvent::Expired);
        assert_eq!(t.request_count(), 8);
    }

    #[test]
    fn pin_blocked_resets_with_fresh_qr() {
        let t = FakeTransport::new(vec![
            json_resp(&serde_json::json!({"ret":0,"qrcode":"qr-tok-1","qrcode_img_content":"https://liteapp.weixin.qq.com/q/qr-tok-1"})),
            json_resp(&serde_json::json!({"status":"verify_code_blocked"})),
            json_resp(&serde_json::json!({"ret":0,"qrcode":"qr-new","qrcode_img_content":"https://liteapp.weixin.qq.com/q/qr-new"})),
        ]);
        let mut login = block_on(QrLogin::start(&t, BASE)).unwrap();
        login.poll_pause = Duration::from_millis(1);
        let ev = block_on(login.poll(&t, Some("000000"))).unwrap();
        assert_eq!(ev, QrEvent::PinBlocked);
        assert_eq!(login.login_id, "qr-new");
    }

    #[test]
    fn binded_redirect_with_token_is_success() {
        let t = FakeTransport::new(vec![
            json_resp(&serde_json::json!({"ret":0,"qrcode":"qr-tok-1","qrcode_img_content":"https://liteapp.weixin.qq.com/q/qr-tok-1"})),
            json_resp(&serde_json::json!({"status":"binded_redirect","bot_token":"tok-b","ilink_bot_id":"bot-b","ilink_user_id":"user-b"})),
        ]);
        let mut login = block_on(QrLogin::start(&t, BASE)).unwrap();
        login.poll_pause = Duration::from_millis(1);
        let ev = block_on(login.poll(&t, None)).unwrap();
        match ev {
            QrEvent::AlreadyBound(creds) => {
                assert_eq!(creds.token, "tok-b");
                // No baseurl in the response → keep the poll base.
                assert_eq!(creds.base_url, BASE);
            }
            other => panic!("want AlreadyBound, got {other:?}"),
        }
        // Without a token it is a failure (muse: binded_no_token).
        let t2 = FakeTransport::new(vec![
            json_resp(&serde_json::json!({"ret":0,"qrcode":"qr-tok-1","qrcode_img_content":"https://liteapp.weixin.qq.com/q/qr-tok-1"})),
            json_resp(&serde_json::json!({"status":"binded_redirect"})),
        ]);
        let mut login2 = block_on(QrLogin::start(&t2, BASE)).unwrap();
        login2.poll_pause = Duration::from_millis(1);
        assert!(block_on(login2.poll(&t2, None)).is_err());
    }

    #[test]
    fn status_timeout_is_soft_wait() {
        let t = FakeTransport::new(vec![
            json_resp(&serde_json::json!({"ret":0,"qrcode":"qr-tok-1","qrcode_img_content":"https://liteapp.weixin.qq.com/q/qr-tok-1"})),
            Scripted::Timeout,
        ]);
        let mut login = block_on(QrLogin::start(&t, BASE)).unwrap();
        login.poll_pause = Duration::from_millis(1);
        let ev = block_on(login.poll(&t, None)).unwrap();
        assert_eq!(ev, QrEvent::Waiting);
    }

    #[test]
    fn confirmed_without_ids_is_an_upstream_error() {
        let start = json_resp(&serde_json::json!({"ret":0,"qrcode":"qr-tok-1","qrcode_img_content":"u"}));
        // Missing ilink_bot_id.
        let t = FakeTransport::new(vec![
            start.clone(),
            json_resp(&serde_json::json!({"status":"confirmed","bot_token":"tok-9","ilink_user_id":"user-7"})),
        ]);
        let mut login = block_on(QrLogin::start(&t, BASE)).unwrap();
        login.poll_pause = Duration::from_millis(1);
        let err = block_on(login.poll(&t, None)).unwrap_err();
        assert!(
            matches!(err, IlinkError::Upstream { .. }),
            "missing bot id must error, got {err:?}"
        );
        // Empty ilink_user_id is the same failure.
        let t2 = FakeTransport::new(vec![
            start,
            json_resp(&serde_json::json!({"status":"confirmed","bot_token":"tok-9","ilink_bot_id":"bot-7","ilink_user_id":"  "})),
        ]);
        let mut login2 = block_on(QrLogin::start(&t2, BASE)).unwrap();
        login2.poll_pause = Duration::from_millis(1);
        assert!(block_on(login2.poll(&t2, None)).is_err());
        // And a binded_redirect without ids must not produce "" creds either.
        let t3 = FakeTransport::new(vec![
            json_resp(&serde_json::json!({"ret":0,"qrcode":"qr-tok-1","qrcode_img_content":"u"})),
            json_resp(&serde_json::json!({"status":"binded_redirect","bot_token":"tok-b","ilink_bot_id":"bot-b"})),
        ]);
        let mut login3 = block_on(QrLogin::start(&t3, BASE)).unwrap();
        login3.poll_pause = Duration::from_millis(1);
        assert!(block_on(login3.poll(&t3, None)).is_err());
    }

    #[test]
    fn canceled_status_fails_fast() {
        let t = FakeTransport::new(vec![
            json_resp(&serde_json::json!({"ret":0,"qrcode":"qr-tok-1","qrcode_img_content":"u"})),
            json_resp(&serde_json::json!({"status":"canceled"})),
        ]);
        let mut login = block_on(QrLogin::start(&t, BASE)).unwrap();
        login.poll_pause = Duration::from_millis(1);
        // The blocking driver aborts immediately (one extra request, no
        // pause-until-deadline).
        let out = block_on(login.run(
            &t,
            None,
            "https://novac2c.cdn.weixin.qq.com/c2c",
            None,
            Instant::now() + Duration::from_secs(60),
        ));
        assert!(out.is_err(), "canceled must fail fast");
        assert_eq!(t.request_count(), 2);
    }

    #[test]
    fn transient_poll_errors_soft_retry_until_confirm() {
        let t = FakeTransport::new(vec![
            json_resp(&serde_json::json!({"ret":0,"qrcode":"qr-tok-1","qrcode_img_content":"u"})),
            // Transient transport failure then a parse failure → retried.
            Scripted::Io("connection reset".into()),
            // Body is not JSON → transient parse failure → retried.
            Scripted::Resp(HttpResponse {
                status: 200,
                headers: vec![("content-type".into(), "application/json".into())],
                body: Bytes::from_static(b"{not json"),
            }),
            json_resp(&serde_json::json!({"ret":0,"status":"confirmed","bot_token":"tok-9","ilink_bot_id":"bot-7","ilink_user_id":"user-7"})),
        ]);
        let mut login = block_on(QrLogin::start(&t, BASE)).unwrap();
        login.poll_pause = Duration::from_millis(1);
        let out = block_on(login.run(
            &t,
            None,
            "https://novac2c.cdn.weixin.qq.com/c2c",
            None,
            Instant::now() + Duration::from_secs(10),
        ));
        match out.unwrap() {
            QrOutcome::LoggedIn(creds) => assert_eq!(creds.user_id, "user-7"),
            other => panic!("want LoggedIn, got {other:?}"),
        }
        assert_eq!(t.request_count(), 4, "transient failures retried, not fatal");
    }
}
