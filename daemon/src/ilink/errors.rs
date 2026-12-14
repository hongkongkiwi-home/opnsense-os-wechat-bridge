//! iLink error classification (§Protocol error matrix). The upstream error
//! field varies by deployment (`ret`, `errcode` or `code` — muse sees
//! `code`), so all three are checked before classifying.

use crate::net::client::NetError;

/// Failure modes of an iLink call.
#[derive(Debug)]
pub enum IlinkError {
    Net(NetError),
    Json(serde_json::Error),
    /// A non-zero upstream code that is neither stale nor rate-limited.
    Upstream { code: i64, errmsg: String },
    /// ret == -14: the bot session is gone; re-QR required.
    StaleSession,
    /// ret == -2 (iLink frequency limit). `stale_variant` marks the
    /// "-2 + unknown error/prepare failed/context" shape, which is a stale
    /// session in disguise (send retries once without context_token).
    RateLimited { stale_variant: bool },
    /// Client-side timeout of a request.
    Timeout,
    /// ret == 0 but no message_id: silent server drop, outcome uncertain.
    NoMessageId,
    /// CDN upload succeeded (HTTP 2xx) but no x-encrypted-param header.
    NoEncryptedParam,
    /// SSRF guard: download host outside the allow-list (§Media download).
    BlockedHost(String),
    /// Media larger than the 100 MB single-POST cap.
    TooLarge(usize),
}

impl std::fmt::Display for IlinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IlinkError::Net(e) => write!(f, "network error: {e}"),
            IlinkError::Json(e) => write!(f, "bad json: {e}"),
            IlinkError::Upstream { code, errmsg } => {
                write!(f, "upstream error {code}: {errmsg}")
            }
            IlinkError::StaleSession => write!(f, "session expired (-14); re-QR login required"),
            IlinkError::RateLimited { stale_variant } => {
                if *stale_variant {
                    write!(f, "rate limited (-2, stale-session variant)")
                } else {
                    write!(f, "rate limited (-2)")
                }
            }
            IlinkError::Timeout => write!(f, "request timed out"),
            IlinkError::NoMessageId => write!(f, "send acked without message_id; outcome uncertain"),
            IlinkError::NoEncryptedParam => {
                write!(f, "CDN upload response missing x-encrypted-param")
            }
            IlinkError::BlockedHost(h) => write!(f, "download host not allowed: {h}"),
            IlinkError::TooLarge(n) => write!(f, "media exceeds 100 MB cap ({n} bytes)"),
        }
    }
}

impl std::error::Error for IlinkError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            IlinkError::Net(e) => Some(e),
            IlinkError::Json(e) => Some(e),
            _ => None,
        }
    }
}

impl From<NetError> for IlinkError {
    fn from(e: NetError) -> Self {
        match e {
            NetError::Timeout => IlinkError::Timeout,
            NetError::BodyTooLarge(n) => IlinkError::TooLarge(n),
            other => IlinkError::Net(other),
        }
    }
}

impl From<serde_json::Error> for IlinkError {
    fn from(e: serde_json::Error) -> Self {
        IlinkError::Json(e)
    }
}

impl From<http::Error> for IlinkError {
    fn from(e: http::Error) -> Self {
        IlinkError::Upstream {
            code: -1,
            errmsg: format!("invalid request: {e}"),
        }
    }
}

impl From<std::io::Error> for IlinkError {
    fn from(e: std::io::Error) -> Self {
        IlinkError::Net(NetError::Io(e))
    }
}

/// Classify one non-zero upstream code (§Task 1.2 matrix):
/// `-14` → StaleSession; `-2` with a stale-session errmsg shape
/// ("unknown error" / "prepare failed" / "context" / Chinese context
/// variants) → RateLimited{stale_variant:true}; anything else → Upstream.
pub fn classify(body_ret: i64, errmsg: &str) -> IlinkError {
    match body_ret {
        -14 => IlinkError::StaleSession,
        -2 => {
            let lower = errmsg.to_lowercase();
            let stale = lower.contains("unknown error")
                || lower.contains("prepare failed")
                || lower.contains("context")
                || errmsg.contains("会话上下文");
            IlinkError::RateLimited { stale_variant: stale }
        }
        code => IlinkError::Upstream {
            code,
            errmsg: errmsg.to_string(),
        },
    }
}

/// First non-zero of the three upstream error fields (`ret|errcode|code`),
/// since servers vary on which one carries the failure (§getupdates).
pub fn first_error(ret: Option<i64>, errcode: Option<i64>, code: Option<i64>) -> Option<i64> {
    [ret, errcode, code].into_iter().find(|c| c.unwrap_or(0) != 0).flatten()
}

/// Classify a full response body: returns None on success (all fields zero
/// or absent), otherwise the classified error.
pub fn classify_fields(
    ret: Option<i64>,
    errcode: Option<i64>,
    code: Option<i64>,
    errmsg: &str,
) -> Option<IlinkError> {
    first_error(ret, errcode, code).map(|c| classify(c, errmsg))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_driven_classification() {
        // (ret, errmsg, expected description of variant)
        let cases: Vec<(i64, &str, &str)> = vec![
            (-14, "", "stale"),
            (-14, "session expired", "stale"),
            (-2, "unknown error", "stale-variant"),
            (-2, "prepare failed", "stale-variant"),
            (-2, " Prepare Failed ", "stale-variant"),
            (-2, "session context expired", "stale-variant"),
            (-2, "invalid 会话上下文 token", "stale-variant"),
            (-2, "too many requests", "plain-ratelimit"),
            (-2, "", "plain-ratelimit"),
            (-1, "server busy", "upstream"),
            (7, "bad request", "upstream"),
        ];
        for (ret, errmsg, kind) in cases {
            let e = classify(ret, errmsg);
            match (kind, &e) {
                ("stale", IlinkError::StaleSession) => {}
                ("stale-variant", IlinkError::RateLimited { stale_variant: true }) => {}
                ("plain-ratelimit", IlinkError::RateLimited { stale_variant: false }) => {}
                ("upstream", IlinkError::Upstream { .. }) => {}
                _ => panic!("classify({ret}, {errmsg:?}) => {e:?}, want {kind}"),
            }
        }
    }

    #[test]
    fn muse_style_code_field_is_checked() {
        // muse deployments put -14 in `code`, not `ret`.
        assert!(matches!(
            classify_fields(None, None, Some(-14), "session expired"),
            Some(IlinkError::StaleSession)
        ));
        // openclaw-style `ret` is checked too.
        assert!(matches!(
            classify_fields(Some(-14), None, None, "session expired"),
            Some(IlinkError::StaleSession)
        ));
        assert!(matches!(
            classify_fields(None, Some(-2), None, "prepare failed"),
            Some(IlinkError::RateLimited { stale_variant: true })
        ));
        // Success: all fields zero or absent.
        assert!(classify_fields(Some(0), None, None, "").is_none());
        assert!(classify_fields(None, None, None, "").is_none());
    }

    #[test]
    fn net_timeout_maps_to_ilink_timeout() {
        let e: IlinkError = NetError::Timeout.into();
        assert!(matches!(e, IlinkError::Timeout));
        let e: IlinkError = NetError::Io(std::io::Error::other("reset")).into();
        assert!(matches!(e, IlinkError::Net(_)));
    }
}
