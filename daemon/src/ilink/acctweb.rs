//! Acctweb real-name verification (openclaw src/auth/bot-spam-ticket.ts):
//! when WeChat demands real-name auth for a bot bind, the client fetches a
//! `bot_spam_ticket` + browser `auth_url` from weixin110.qq.com, the user
//! completes verification, and the ticket feeds the follow-up
//! `get_bot_qrcode` (POST variant). Statuses: 0 pending, 1 passed,
//! 2 rejected, 3 ticket invalid.

use std::time::Duration;

use percent_encoding::{utf8_percent_encode, AsciiSet, CONTROLS};
use serde_json::Value;

use crate::ilink::errors::IlinkError;
use crate::net::client::Transport;
use crate::net::headers::{build_get, IlinkHeaders, CHANNEL_VERSION};

pub const ACCTWEB_ORIGIN: &str = "https://weixin110.qq.com";
const CGI_PATH: &str = "/security/acct/botrealnameverifycgi";
const TIMEOUT: Duration = Duration::from_secs(10);
/// Ticket query-set (login.rs QUERY_SET pattern).
const QUERY_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'&')
    .add(b'+')
    .add(b'%');
/// openclaw REALNAME_AUTH_WAIT_MS — surfaced to clients as the wait budget.
pub const AUTH_WAIT_SECS: u64 = 480;

/// `auth_status` values (openclaw BotSpamAuthStatus).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthStatus {
    Pending,
    Passed,
    Rejected,
    TicketInvalid,
}

impl AuthStatus {
    pub fn from_u64(v: u64) -> Option<Self> {
        Some(match v {
            0 => Self::Pending,
            1 => Self::Passed,
            2 => Self::Rejected,
            3 => Self::TicketInvalid,
            _ => return None,
        })
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Passed => "passed",
            Self::Rejected => "rejected",
            Self::TicketInvalid => "ticket_invalid",
        }
    }
}

/// `step=get_auth_url` result (fields may sit top-level or under `data`).
#[derive(Debug, Clone)]
pub struct TicketContext {
    /// 32 hex chars.
    pub bot_spam_ticket: String,
    /// The URL the operator opens in a browser to verify.
    pub auth_url: String,
    /// Unix seconds.
    pub expire_time: u64,
}

fn body_of(raw: &Value) -> &Value {
    raw.get("data").unwrap_or(raw)
}

fn is_32_hex(s: &str) -> bool {
    s.len() == 32 && s.chars().all(|c| c.is_ascii_hexdigit())
}

fn read_u64(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

fn rejected(ret_field: &str, raw: &Value) -> IlinkError {
    IlinkError::Upstream {
        code: raw
            .get(ret_field)
            .and_then(|r| r.as_i64())
            .unwrap_or(-1),
        errmsg: format!("{ret_field} != 0 from {CGI_PATH}"),
    }
}

/// Parse the `get_auth_url` response (openclaw parseBotSpamTicketContext).
pub fn parse_ticket(raw: &Value, now: u64) -> Result<TicketContext, IlinkError> {
    for field in ["ret", "errcode"] {
        if raw.get(field).and_then(|r| r.as_i64()).is_some_and(|r| r != 0) {
            return Err(rejected(field, raw));
        }
    }
    let body = body_of(raw);
    let ticket = body
        .get("bot_spam_ticket")
        .and_then(Value::as_str)
        .filter(|s| is_32_hex(s))
        .ok_or_else(|| IlinkError::Upstream {
            code: -1,
            errmsg: "bot_spam_ticket missing or not 32 hex".into(),
        })?;
    let auth_url = body
        .get("auth_url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| IlinkError::Upstream {
            code: -1,
            errmsg: "auth_url missing".into(),
        })?;
    let expire_time = body
        .get("expire_time")
        .and_then(read_u64)
        .filter(|&t| t > now)
        .ok_or_else(|| IlinkError::Upstream {
            code: -1,
            errmsg: "expire_time missing or expired".into(),
        })?;
    Ok(TicketContext {
        bot_spam_ticket: ticket.to_string(),
        auth_url: auth_url.to_string(),
        expire_time,
    })
}

/// Parse `query_auth_result` → status (openclaw parseBotSpamAuthStatus).
pub fn parse_auth_status(raw: &Value) -> Result<AuthStatus, IlinkError> {
    if raw.get("ret").and_then(|r| r.as_i64()).is_some_and(|r| r != 0) {
        return Err(rejected("ret", raw));
    }
    let status = body_of(raw)
        .get("auth_status")
        .and_then(read_u64)
        .and_then(AuthStatus::from_u64)
        .ok_or_else(|| IlinkError::Upstream {
            code: -1,
            errmsg: "auth_status missing or invalid".into(),
        })?;
    Ok(status)
}

fn acctweb_headers() -> IlinkHeaders {
    IlinkHeaders {
        base_url: ACCTWEB_ORIGIN.into(),
        token: None,
        channel_version: CHANNEL_VERSION.into(),
    }
}

/// `GET …/botrealnameverifycgi?step=get_auth_url&plugin_version=…`
pub async fn get_auth_url(t: &dyn Transport, now: u64) -> Result<TicketContext, IlinkError> {
    let query = format!("step=get_auth_url&plugin_version={CHANNEL_VERSION}");
    let req = build_get(&acctweb_headers(), CGI_PATH, Some(&query));
    let resp = super::send(t, req, TIMEOUT).await?;
    let raw: Value = serde_json::from_slice(&resp.body).map_err(IlinkError::Json)?;
    parse_ticket(&raw, now)
}

/// `GET …/botrealnameverifycgi?step=query_auth_result&bot_spam_ticket=…`
pub async fn query_auth_result(
    t: &dyn Transport,
    ticket: &str,
) -> Result<AuthStatus, IlinkError> {
    let query = format!(
        "step=query_auth_result&bot_spam_ticket={}",
        utf8_percent_encode(ticket, QUERY_SET)
    );
    let req = build_get(&acctweb_headers(), CGI_PATH, Some(&query));
    let resp = super::send(t, req, TIMEOUT).await?;
    let raw: Value = serde_json::from_slice(&resp.body).map_err(IlinkError::Json)?;
    parse_auth_status(&raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ilink::testutil::FakeTransport;
    use serde_json::json;

    #[test]
    fn parse_ticket_top_level_and_data_wrapped() {
        let now = 1000;
        let top = json!({
            "bot_spam_ticket": "a".repeat(32),
            "auth_url": "https://weixin110.qq.com/security/verify?x=1",
            "expire_time": 2000,
        });
        let t = parse_ticket(&top, now).unwrap();
        assert_eq!(t.bot_spam_ticket, "a".repeat(32));
        assert_eq!(t.expire_time, 2000);
        let wrapped = json!({"ret": 0, "data": top});
        assert!(parse_ticket(&wrapped, now).is_ok());
    }

    #[test]
    fn parse_ticket_rejects() {
        let now = 1000;
        let ok = json!({"bot_spam_ticket": "a".repeat(32), "auth_url": "https://x", "expire_time": 2000});
        // ret != 0.
        assert!(parse_ticket(&json!({"ret": -1}), now).is_err());
        // Short ticket.
        assert!(parse_ticket(&json!({"bot_spam_ticket": "abc", "auth_url": "u", "expire_time": 2000}), now).is_err());
        // Expired.
        assert!(parse_ticket(&ok, 2500).is_err());
        // Missing url.
        assert!(parse_ticket(&json!({"bot_spam_ticket": "a".repeat(32), "expire_time": 2000}), now).is_err());
    }

    #[test]
    fn parse_auth_status_variants() {
        assert_eq!(parse_auth_status(&json!({"auth_status": 0})).unwrap(), AuthStatus::Pending);
        assert_eq!(parse_auth_status(&json!({"data": {"auth_status": "1"}})).unwrap(), AuthStatus::Passed);
        assert_eq!(parse_auth_status(&json!({"auth_status": 2})).unwrap(), AuthStatus::Rejected);
        assert_eq!(parse_auth_status(&json!({"auth_status": 3})).unwrap(), AuthStatus::TicketInvalid);
        assert!(parse_auth_status(&json!({"auth_status": 9})).is_err());
        assert!(parse_auth_status(&json!({})).is_err());
    }

    #[tokio::test]
    async fn get_auth_url_builds_the_right_request() {
        let t = FakeTransport::new(vec![json_resp(&json!({
            "bot_spam_ticket": "b".repeat(32),
            "auth_url": "https://weixin110.qq.com/v",
            "expire_time": 9999,
        }))]);
        let ctx = get_auth_url(&t, 1000).await.unwrap();
        assert_eq!(ctx.bot_spam_ticket, "b".repeat(32));
        let req = t.request(0);
        assert!(req.url.contains("weixin110.qq.com"), "{}", req.url);
        assert!(req.url.contains("step=get_auth_url"), "{}", req.url);
        assert!(req.url.contains("plugin_version="), "{}", req.url);
    }

    #[tokio::test]
    async fn query_auth_result_passes_the_ticket() {
        let t = FakeTransport::new(vec![json_resp(&json!({"auth_status": 1}))]);
        let st = query_auth_result(&t, "c".repeat(32).as_str()).await.unwrap();
        assert_eq!(st, AuthStatus::Passed);
        let url = t.request(0).url;
        assert!(url.contains("step=query_auth_result"), "{url}");
        assert!(url.contains("bot_spam_ticket="), "{url}");
    }

    fn json_resp(v: &serde_json::Value) -> crate::ilink::testutil::Scripted {
        use crate::net::client::HttpResponse;
        crate::ilink::testutil::Scripted::Resp(HttpResponse {
            status: 200,
            headers: vec![],
            body: bytes::Bytes::from(v.to_string()),
        })
    }
}
