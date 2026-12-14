//! Per-request headers shared by all iLink calls.

use base64::Engine as _;

/// iLink app id (hermes parity).
pub const ILINK_APP_ID: &str = "bot";
/// iLink client version: 2<<16|2<<8|0 = "2.2.0" encoded; keep configurable via IlinkHeaders.
pub const ILINK_CLIENT_VERSION: &str = "131584";
/// channel_version sent in every POST body's base_info.
pub const CHANNEL_VERSION: &str = "2.2.0";

/// X-WECHAT-UIN: base64(decimal string of a random u32). New value per request.
/// (openclaw api.ts:230, hermes adapter.py:155, muse ilink.py:1564)
pub fn x_wechat_uin() -> String {
    let v: u32 = rand_u32();
    base64::engine::general_purpose::STANDARD.encode(v.to_string().as_bytes())
}

/// getrandom-equivalent: read 4 bytes from /dev/urandom — no extra crate.
/// Falls back to a time/pid mix if the OS entropy device cannot be read
/// (never a constant across requests).
pub fn rand_u32() -> u32 {
    let mut b = [0u8; 4];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut b))
        .is_ok()
    {
        return u32::from_be_bytes(b);
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    nanos
        .rotate_left(17)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(std::process::id() as u64) as u32
}

/// Shared iLink header state (session-scoped).
#[derive(Clone, Debug)]
pub struct IlinkHeaders {
    /// API base, no trailing slash.
    pub base_url: String,
    /// Bearer bot token; None before QR login.
    pub token: Option<String>,
    /// "2.2.0" — base_info.channel_version (read inside BaseInfo::new()).
    #[allow(dead_code)]
    pub channel_version: String,
}

fn split_base(base_url: &str) -> (&str, &str) {
    base_url
        .strip_prefix("https://")
        .map(|rest| ("https", rest))
        .or_else(|| base_url.strip_prefix("http://").map(|rest| ("http", rest)))
        .unwrap_or(("https", base_url))
}

#[allow(dead_code)] // GET builder kept alongside build_with_body (compat)
fn default_body(channel_version: &str) -> serde_json::Value {
    serde_json::json!({"base_info": {"channel_version": channel_version}})
}

/// POST JSON request with the full §Protocol header table; body carries
/// base_info only (callers use `build_with_body` for richer payloads).
#[allow(dead_code)] // GET request builder (unused so far; QR polls use build_get)
pub fn build(base: &IlinkHeaders, path: &str, query: Option<&str>) -> http::Request<bytes::Bytes> {
    build_with_body(base, path, query, &default_body(&base.channel_version))
}

/// POST JSON request with a caller-supplied body (base_info included by the caller).
pub fn build_with_body(
    base: &IlinkHeaders,
    path: &str,
    query: Option<&str>,
    body: &serde_json::Value,
) -> http::Request<bytes::Bytes> {
    let (_, authority) = split_base(&base.base_url);
    let host = authority.split('/').next().unwrap_or(authority);
    let uri = match query {
        Some(q) => format!("{}{path}?{q}", base.base_url),
        None => format!("{}{path}", base.base_url),
    };
    let mut builder = http::Request::builder()
        .method(http::Method::POST)
        .uri(&uri)
        .header("host", host)
        .header("content-type", "application/json")
        .header("authorizationtype", "ilink_bot_token")
        .header("x-wechat-uin", x_wechat_uin())
        .header("ilink-app-id", ILINK_APP_ID)
        .header("ilink-app-clientversion", ILINK_CLIENT_VERSION);
    if let Some(token) = &base.token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    builder
        .body(bytes::Bytes::from(body.to_string()))
        .expect("static request parts are valid")
}

/// GET request carrying only iLink-App-Id + iLink-App-ClientVersion (pre-login
/// QR endpoints per §Protocol; no auth/content headers on GETs).
pub fn build_get(base: &IlinkHeaders, path: &str, query: Option<&str>) -> http::Request<bytes::Bytes> {
    let (_, authority) = split_base(&base.base_url);
    let host = authority.split('/').next().unwrap_or(authority);
    let uri = match query {
        Some(q) => format!("{}{path}?{q}", base.base_url),
        None => format!("{}{path}", base.base_url),
    };
    http::Request::builder()
        .method(http::Method::GET)
        .uri(&uri)
        .header("host", host)
        .header("ilink-app-id", ILINK_APP_ID)
        .header("ilink-app-clientversion", ILINK_CLIENT_VERSION)
        .body(bytes::Bytes::new())
        .expect("static request parts are valid")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers() -> IlinkHeaders {
        IlinkHeaders {
            base_url: "https://ilinkai.weixin.qq.com".into(),
            token: Some("tok123".into()),
            channel_version: CHANNEL_VERSION.into(),
        }
    }

    #[test]
    fn uin_is_base64_of_decimal_u32_and_fresh() {
        let a = x_wechat_uin();
        let b = x_wechat_uin();
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&a)
            .expect("valid base64");
        let s = String::from_utf8(decoded).expect("decimal ascii");
        s.parse::<u32>().expect("decimal u32");
        assert_ne!(a, b, "uin should be fresh per request");
    }

    #[test]
    fn post_carries_protocol_headers() {
        let req = build(&headers(), "/ilink/bot/getupdates", None);
        assert_eq!(req.method(), http::Method::POST);
        assert_eq!(req.uri(), "https://ilinkai.weixin.qq.com/ilink/bot/getupdates");
        let h = req.headers();
        assert_eq!(h.get("content-type").unwrap(), "application/json");
        assert_eq!(h.get("authorizationtype").unwrap(), "ilink_bot_token");
        assert_eq!(h.get("authorization").unwrap(), "Bearer tok123");
        assert_eq!(h.get("ilink-app-id").unwrap(), "bot");
        assert_eq!(h.get("ilink-app-clientversion").unwrap(), "131584");
        assert!(h.contains_key("x-wechat-uin"));
    }

    #[test]
    fn post_body_has_base_info_and_query_appends() {
        let req = build(&headers(), "/ilink/bot/get_qrcode_status", Some("qrcode=abc"));
        assert!(req.uri().to_string().ends_with("?qrcode=abc"));
        let body: serde_json::Value = serde_json::from_slice(req.body()).unwrap();
        assert_eq!(
            body,
            serde_json::json!({"base_info": {"channel_version": "2.2.0"}})
        );
    }

    #[test]
    fn post_omits_authorization_pre_login() {
        let mut base = headers();
        base.token = None;
        let req = build(&base, "/ilink/bot/get_bot_qrcode", None);
        assert!(req.headers().get("authorization").is_none());
    }

    #[test]
    fn get_carries_only_ilink_headers() {
        let req = build_get(&headers(), "/ilink/bot/get_bot_qrcode", Some("bot_type=3"));
        assert_eq!(req.method(), http::Method::GET);
        let h = req.headers();
        assert_eq!(h.get("ilink-app-id").unwrap(), "bot");
        assert!(h.get("content-type").is_none());
        assert!(h.get("authorization").is_none());
        assert!(h.get("authorizationtype").is_none());
        assert_eq!(req.body().as_ref(), b"");
    }
}
