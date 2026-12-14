//! `wechatbridge-daemon ctl <subcommand>` — the configd `script_output`
//! bridge (§Task 3.6, Rust only, no python3): reads
//! `//OPNsense/WechatBridge/general` from `/conf/config.xml` (quick-xml),
//! the API token from `<data_dir>/api-token`, calls the local HTTP API on
//! `127.0.0.1:<port>` with `Authorization: Bearer` and prints exactly ONE
//! JSON line. Exit 0 on ok:true, 1 otherwise; never panics.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::Path;
use std::time::Duration;

use base64::Engine as _;
use serde_json::{json, Value};

use crate::config::Config;
use crate::net::client::{HyperTls, Transport};

/// Default OPNsense config location (configd contract).
pub const CONFIG_XML: &str = "/conf/config.xml";

/// HTTP timeout for regular ctl round trips.
const CTL_TIMEOUT: Duration = Duration::from_secs(20);
/// HTTP timeout for QR long-poll subcommands (exceeds iLink's 35s poll).
const QR_CTL_TIMEOUT: Duration = Duration::from_secs(45);

fn ctl_timeout(sub: &str) -> Duration {
    match sub {
        "qr-status" | "qr-verify" | "tools" => QR_CTL_TIMEOUT,
        _ => CTL_TIMEOUT,
    }
}

/// Entry point used by main: returns the process exit code. Any failure
/// still prints exactly one JSON line (`{"ok":false,"error":…}`).
pub fn run_ctl(args: &[String]) -> i32 {
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            let _ = writeln!(
                out,
                "{}",
                json!({"ok": false, "error": format!("cannot start runtime: {e}")})
            );
            return 1;
        }
    };
    match rt.block_on(ctl(args, Path::new(CONFIG_XML), &mut out)) {
        Ok(()) => 0,
        Err(e) => {
            // ctl prints its own error line; this only covers a poisoned
            // writer scenario.
            if !e.is_empty() {
                let _ = writeln!(out, "{}", json!({"ok": false, "error": e}));
            }
            1
        }
    }
}

/// Print the failure envelope (the ONE JSON line) and return the error exit.
fn fail(out: &mut impl std::io::Write, msg: &str) -> Result<(), String> {
    let _ = writeln!(out, "{}", json!({"ok": false, "error": msg}));
    Err(String::new())
}

/// One ctl invocation: parse args → config → token → HTTP → one JSON line.
/// Public for tests (config path + writer injected). Every failure path
/// prints exactly one JSON line before returning Err.
pub async fn ctl(
    args: &[String],
    config_path: &Path,
    out: &mut impl std::io::Write,
) -> Result<(), String> {
    let (sub, opts) = match parse_args(args) {
        Ok(x) => x,
        Err(e) => return fail(out, &e),
    };
    let cfg = match config_from_opnsense(config_path) {
        Ok(cfg) => cfg,
        Err(e) => return fail(out, &e),
    };
    if sub == "tools" && opts.get("operation").map(String::as_str) == Some("mcp-token") {
        if !cfg.mcp_enabled {
            return fail(out, "Enable MCP in Settings first");
        }
        let token = std::fs::read_to_string(cfg.data_dir.join("mcp-token"))
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        return match token {
            Some(token) => writeln!(out, "{}", json!({"ok": true, "token": token}))
                .map_err(|e| format!("cannot write output: {e}")),
            None => fail(out, "MCP token unavailable. Start the service and try again"),
        };
    }
    let token = match read_api_token(&cfg.data_dir) {
        Ok(t) => t,
        Err(e) => return fail(out, &e),
    };
    let transport = HyperTls::new();
    let base = format!("http://127.0.0.1:{}", cfg.listen.port());
    let (method, path, body) = match sub.as_str() {
        "tools" => match tool_request(&opts) {
            Ok(request) => request,
            Err(error) => return fail(out, &error),
        },
        "status" => (http::Method::GET, "/api/v1/status".to_string(), None),
        "token" => {
            // No HTTP round trip: the token file IS the answer.
            let _ = writeln!(
                out,
                "{}",
                json!({"ok": true, "token": token, "data_dir": cfg.data_dir.display().to_string()})
            );
            return Ok(());
        }
        "qr" => (
            http::Method::POST,
            "/api/v1/qr/start".to_string(),
            Some(json!({})),
        ),
        "qr-status" => {
            let login_id = opts
                .get("login-id")
                .ok_or("qr-status requires --login-id <id>")?;
            (
                http::Method::GET,
                format!("/api/v1/qr/status?login_id={}", encode(login_id)),
                None,
            )
        }
        "qr-verify" => {
            let login_id = opts
                .get("login-id")
                .ok_or("qr-verify requires --login-id <id>")?;
            let code = opts.get("code").ok_or("qr-verify requires --code <code>")?;
            (
                http::Method::POST,
                "/api/v1/qr/verify".to_string(),
                Some(json!({"login_id": login_id, "verify_code": code})),
            )
        }
        "logout" => (
            http::Method::POST,
            "/api/v1/logout".to_string(),
            Some(json!({})),
        ),
        "account-default" => {
            // §Phase 7: switch the implicit (default) identity.
            let account_id = opts
                .get("account-id")
                .ok_or("account-default requires --account-id <id>")?;
            (
                http::Method::POST,
                "/api/v1/accounts/default".to_string(),
                Some(json!({"account_id": account_id})),
            )
        }
        "account-remove" => {
            // §Phase 7: stop + forget one identity (session file dropped;
            // stores stay on disk for re-login).
            let account_id = opts
                .get("account-id")
                .ok_or("account-remove requires --account-id <id>")?;
            (
                http::Method::DELETE,
                format!("/api/v1/accounts/{}", encode(account_id)),
                None,
            )
        }
        "pull" => {
            let to = opts.get("to").ok_or("pull requires --to <contact>")?;
            (
                http::Method::POST,
                "/api/v1/pull".to_string(),
                Some(json!({"to": to})),
            )
        }
        "send" => {
            let to = opts.get("to").ok_or("send requires --to <contact>")?;
            // Invalid base64 → the one JSON error line + exit 1.
            let text = match text_arg(&opts, "send") {
                Ok(t) => t,
                Err(e) => return fail(out, &e),
            };
            (
                http::Method::POST,
                "/api/v1/send".to_string(),
                Some(json!({"to": to, "text": text})),
            )
        }
        "notify" => {
            let text = match text_arg(&opts, "notify") {
                Ok(t) => t,
                Err(e) => return fail(out, &e),
            };
            let text = text.trim();
            if text.is_empty() {
                return fail(out, "notify requires --text <text> or --text-b64 <base64>");
            }
            let to = notify_recipient(&opts, &cfg);
            (
                http::Method::POST,
                "/api/v1/send".to_string(),
                Some(json!({"to": to, "text": text})),
            )
        }
        "webhook-test" => (
            http::Method::POST,
            "/api/v1/webhook/test".to_string(),
            Some(json!({})),
        ),
        other => {
            return fail(
                out,
                &format!(
                    "unknown ctl subcommand '{other}' (want status|token|qr|qr-status|qr-verify|logout|account-default|account-remove|pull|send|notify|webhook-test)"
                ),
            );
        }
    };
    let resp = match transport
        .request(
            method,
            &format!("{base}{path}"),
            &[
                ("authorization".to_string(), format!("Bearer {token}")),
                ("content-type".to_string(), "application/json".to_string()),
                ("accept".to_string(), "application/json".to_string()),
            ],
            body.map(|v| bytes::Bytes::from(v.to_string())),
            ctl_timeout(sub.as_str()),
            None,
        )
        .await
    {
        Ok(resp) => resp,
        Err(e) => return fail(out, &format!("daemon not reachable at {base}: {e}")),
    };
    // Exactly one JSON line: parse (tolerant of trailing junk), re-serialize
    // compact, and honour the envelope's ok field for the exit code.
    let value: Value = match serde_json::from_slice(&resp.body) {
        Ok(v) => v,
        Err(e) => {
            return fail(
                out,
                &format!("daemon returned non-JSON (HTTP {}): {e}", resp.status),
            );
        }
    };
    let ok = value.get("ok").and_then(Value::as_bool).unwrap_or(false);
    writeln!(out, "{value}").map_err(|e| format!("cannot write output: {e}"))?;
    if (200..300).contains(&resp.status) && ok {
        Ok(())
    } else {
        Err(String::new()) // empty error: the JSON line already carries it
    }
}

/// Text from `--text-b64 <base64>` (the configd path: base64 keeps free
/// text out of the root-sh `%s` interpolation) or plain `--text` (direct
/// shell users). Invalid base64 or non-UTF-8 → Err; ctl prints the one
/// JSON error line and exits 1.
fn text_arg(opts: &HashMap<String, String>, sub: &str) -> Result<String, String> {
    if let Some(b64) = opts.get("text-b64") {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64.trim().as_bytes())
            .map_err(|e| format!("invalid --text-b64 (not base64): {e}"))?;
        return String::from_utf8(bytes)
            .map_err(|_| "--text-b64 must decode to UTF-8 text".to_string());
    }
    opts.get("text")
        .cloned()
        .ok_or_else(|| format!("{sub} requires --text <text> or --text-b64 <base64>"))
}

/// Translate browser actions into fixed loopback API requests.
fn tool_request(
    opts: &HashMap<String, String>,
) -> Result<(http::Method, String, Option<Value>), String> {
    use http::Method;
    let encoded = opts.get("payload").ok_or("Missing tool payload")?;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| "Invalid tool payload")?;
    let body: Value = serde_json::from_slice(&decoded).map_err(|_| "Invalid tool payload")?;
    if !body.is_object() {
        return Err("Invalid tool payload".into());
    }
    let field = |name| body.get(name).and_then(Value::as_str).filter(|s| !s.is_empty());
    let operation = opts.get("operation").map(String::as_str);
    let account = field("account_id").map(tool_component);
    let (method, mut route, body) = match operation {
        Some("contacts") => (Method::GET, "/contacts".into(), None),
        Some("messages") => {
            let mut path = "/messages?limit=50".to_string();
            if let Some(before) = body.get("before_seq").and_then(Value::as_u64) {
                path.push_str(&format!("&before_seq={before}"));
            }
            (Method::GET, path, None)
        }
        Some("delivery") => {
            let id = field("id").ok_or("Enter a delivery ID")?;
            (Method::GET, format!("/delivery?id={}", tool_component(id)), None)
        }
        Some("apps") => (Method::GET, "/ilink/apps".into(), None),
        Some("app-create") => (Method::POST, "/ilink/apps".into(), Some(body)),
        Some("app-revoke") => {
            let name = field("name").filter(|s| crate::api::apps::valid_name(s))
                .ok_or("Invalid iLink app name")?;
            (Method::DELETE, format!("/ilink/apps/{name}"), None)
        }
        Some("verify-start") => (Method::POST, "/qr/realname".into(), Some(json!({}))),
        Some("verify-status") => (Method::GET, "/qr/realname".into(), None),
        _ => return Err("Unsupported tool request".into()),
    };
    if let Some(account) = account.filter(|_| {
        matches!(operation, Some("contacts" | "messages" | "delivery"))
    }) {
        route.push(if route.contains('?') { '&' } else { '?' });
        route.push_str(&format!("account_id={account}"));
    }
    Ok((method, format!("/api/v1{route}"), body))
}

fn tool_component(value: &str) -> String {
    percent_encoding::utf8_percent_encode(value, percent_encoding::NON_ALPHANUMERIC).to_string()
}

fn encode(raw: &str) -> String {
    static CTL: &percent_encoding::AsciiSet = &percent_encoding::CONTROLS
        .add(b'&')
        .add(b'=')
        .add(b'%');
    percent_encoding::utf8_percent_encode(raw, CTL).to_string()
}

/// Recipient for `ctl notify`: `--to` flag first, then the model's
/// `notify_target`, then WeChat's file-transfer assistant as the
/// out-of-the-box default (§Task 5.2).
fn notify_recipient(opts: &HashMap<String, String>, cfg: &Config) -> String {
    let from_flag = opts.get("to").map(|t| t.trim()).filter(|t| !t.is_empty());
    let from_cfg = cfg
        .notify_target
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty());
    from_flag.or(from_cfg).unwrap_or("filehelper").to_string()
}

/// `qr-status --login-id X`, `send --to A --text B`, … — flags into a map.
fn parse_args(args: &[String]) -> Result<(String, HashMap<String, String>), String> {
    let mut it = args.iter();
    let sub = it
        .next()
        .filter(|s| !s.is_empty())
        .ok_or("usage: wechatbridge-daemon ctl <subcommand> [--flag value]")?
        .clone();
    let mut opts = HashMap::new();
    while let Some(flag) = it.next() {
        let value = it
            .next()
            .ok_or(format!("flag {flag} needs a value"))?;
        let key = flag
            .strip_prefix("--")
            .ok_or(format!("expected a --flag, got '{flag}'"))?
            .to_string();
        opts.insert(key, value.clone());
    }
    Ok((sub, opts))
}

/// Config from the OPNsense model (config.xml) with env-var fallbacks and
/// the same defaults as [`Config::from_env`]. A missing/unparsable file is
/// not fatal: the defaults (plus the token file) still drive the CLI.
fn config_from_opnsense(config_path: &Path) -> Result<Config, String> {
    let xml = std::fs::read_to_string(config_path).unwrap_or_default();
    let model = parse_general_section(&xml);
    let mut map: HashMap<String, String> = HashMap::new();
    // listen_address + listen_port → WECHAT_LISTEN (§Packaging env table).
    let address = model
        .get("listen_address")
        .cloned()
        .unwrap_or_else(|| "0.0.0.0".to_string());
    let port = model
        .get("listen_port")
        .cloned()
        .unwrap_or_else(|| "9511".to_string());
    let listen = if address.contains(':') && !address.starts_with('[') {
        format!("[{address}]:{port}")
    } else {
        format!("{address}:{port}")
    };
    map.insert("WECHAT_LISTEN".into(), listen);
    for (tag, env) in [
        ("data_dir", "WECHAT_DATA_DIR"),
        ("log_level", "WECHAT_LOG_LEVEL"),
        ("webhook_url", "WECHAT_WEBHOOK_URL"),
        ("webhook_secret", "WECHAT_WEBHOOK_SECRET"),
        ("allowed_cidr", "WECHAT_ALLOWED_CIDR"),
        ("allowed_senders", "WECHAT_ALLOWED_SENDERS"),
        ("markdown_mode", "WECHAT_MARKDOWN_MODE"),
        ("text_chunk_limit", "WECHAT_TEXT_CHUNK_LIMIT"),
        ("send_spacing_ms", "WECHAT_SEND_SPACING_MS"),
        ("message_retention", "WECHAT_MESSAGE_RETENTION"),
        ("notify_target", "WECHAT_NOTIFY_TARGET"),
        ("stale_retry_hours", "WECHAT_STALE_RETRY_HOURS"),
        ("alert_to", "WECHAT_ALERT_TO"),
        ("mcp_enabled", "WECHAT_MCP_ENABLED"),
        ("ilink_base_url", "WECHAT_ILINK_BASE_URL"),
        ("ilink_cdn_base_url", "WECHAT_ILINK_CDN_BASE_URL"),
    ] {
        if let Some(v) = model.get(tag).filter(|v| !v.is_empty()) {
            map.insert(env.to_string(), v.clone());
        }
    }
    for tag in ["auto_flush", "builtin_commands"] {
        if let Some(v) = model.get(tag).filter(|v| !v.is_empty()) {
            let on = v == "1" || v.eq_ignore_ascii_case("true");
            map.insert(
                if tag == "auto_flush" {
                    "WECHAT_AUTO_FLUSH".to_string()
                } else {
                    "WECHAT_BUILTIN_COMMANDS".to_string()
                },
                if on { "1".into() } else { "0".into() },
            );
        }
    }
    Config::from_lookup(|k| map.get(k).cloned())
}

/// Collect `<general>`'s direct children from
/// `//OPNsense/WechatBridge/general` (case-exact tags; values unescaped).
fn parse_general_section(xml: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if xml.trim().is_empty() {
        return out;
    }
    let mut reader = quick_xml::Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut stack: Vec<String> = Vec::new();
    let mut current_tag: Option<String> = None;
    loop {
        match reader.read_event() {
            Ok(quick_xml::events::Event::Start(start)) => {
                let name = String::from_utf8_lossy(start.name().into_inner()).to_string();
                let in_general =
                    stack.len() >= 2 && stack[stack.len() - 2] == "WechatBridge" && stack[stack.len() - 1] == "general";
                if in_general {
                    current_tag = Some(name.clone());
                } else {
                    // A Start nested under a tracked child: any text inside
                    // it belongs to the nested element, not the outer tag.
                    current_tag = None;
                }
                stack.push(name);
            }
            Ok(quick_xml::events::Event::Empty(start)) => {
                let name = String::from_utf8_lossy(start.name().into_inner()).to_string();
                let in_general =
                    stack.len() >= 2 && stack[stack.len() - 2] == "WechatBridge" && stack[stack.len() - 1] == "general";
                if in_general {
                    out.insert(name, String::new());
                }
            }
            Ok(quick_xml::events::Event::Text(text)) => {
                if let Some(tag) = current_tag.take() {
                    let value = text
                        .unescape()
                        .map(|v| v.trim().to_string())
                        .unwrap_or_default();
                    out.insert(tag, value);
                }
            }
            Ok(quick_xml::events::Event::End(_)) => {
                current_tag = None;
                stack.pop();
            }
            Ok(quick_xml::events::Event::Eof) => break,
            Err(_) => break, // malformed XML → whatever was collected stands
            _ => {}
        }
    }
    out
}

/// `<data_dir>/api-token` (0600, written by the daemon on first run).
fn read_api_token(data_dir: &Path) -> Result<String, String> {
    let path = data_dir.join("api-token");
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let token = raw.trim().to_string();
    if token.len() < 16 {
        return Err(format!(
            "api-token in {} is too short ({})",
            path.display(),
            token.len()
        ));
    }
    Ok(token)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn write_config(xml: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wxbr-cli-{}-{}",
            std::process::id(),
            crate::net::headers::rand_u32()
        ));
        std::fs::create_dir_all(&dir).expect("tmpdir");
        let path = dir.join("config.xml");
        std::fs::write(&path, xml).expect("write config");
        path
    }

    const FULL_XML: &str = r#"<?xml version="1.0"?>
<opnsense>
  <WechatBridge>
    <general>
      <listen_address>192.168.1.1</listen_address>
      <listen_port>9522</listen_port>
      <data_dir>/var/db/wechat-bridge</data_dir>
      <log_level>debug</log_level>
      <auto_flush>0</auto_flush>
      <allowed_cidr>192.168.1.0/24</allowed_cidr>
    </general>
  </WechatBridge>
</opnsense>"#;

    #[test]
    fn parse_general_section_ignores_nested_element_text() {
        // A Start nested under a general child must not leak its text into
        // the outer tag (review nit): <key><nested>2</nested></key> leaves
        // the container without a value and never invents a "nested" key.
        let xml = r#"<opnsense><WechatBridge><general><key>1<nested>2</nested><flag/></key></general></WechatBridge></opnsense>"#;
        let out = parse_general_section(xml);
        assert_eq!(out.get("key").map(String::as_str), Some("1"));
        assert!(!out.contains_key("nested"), "{out:?}");
        assert!(!out.contains_key("flag"), "nested empty element is not a general child: {out:?}");
        let nested_only = r#"<opnsense><WechatBridge><general><key><sub>2</sub></key></general></WechatBridge></opnsense>"#;
        let out = parse_general_section(nested_only);
        assert!(out.is_empty(), "container without direct text collects nothing: {out:?}");
    }

    #[test]
    fn config_xml_parses_model_fields() {
        let cfg = config_from_opnsense(Path::new("/nonexistent/config.xml")).expect("defaults");
        // Missing nodes → the §Packaging defaults.
        assert_eq!(cfg.listen, "0.0.0.0:9511".parse().unwrap());
        assert_eq!(cfg.data_dir, PathBuf::from("/var/db/wechat-bridge"));
        assert!(cfg.auto_flush);
        assert!(!cfg.builtin_commands);

        let path = write_config(FULL_XML);
        let cfg = config_from_opnsense(&path).expect("parse");
        assert_eq!(cfg.listen, "192.168.1.1:9522".parse().unwrap());
        assert_eq!(cfg.data_dir, PathBuf::from("/var/db/wechat-bridge"));
        assert_eq!(cfg.log_level, "debug");
        assert!(!cfg.auto_flush);
        assert_eq!(cfg.allowed_cidrs.len(), 1);
        // text_chunk_limit absent → default survives.
        assert_eq!(cfg.text_chunk_limit, 4000);
    }

    #[test]
    fn xml_entities_and_empty_elements_unescape_or_default() {
        let path = write_config(
            r#"<opnsense><WechatBridge><general>
              <webhook_url>http://x/?a=1&amp;b=2</webhook_url>
              <auto_flush/>
            </general></WechatBridge></opnsense>"#,
        );
        let cfg = config_from_opnsense(&path).expect("parse");
        assert_eq!(cfg.webhook_url.as_deref(), Some("http://x/?a=1&b=2"));
        assert!(cfg.auto_flush, "empty element falls back to the default");
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn notify_recipient_prefers_flag_then_model_then_filehelper() {
        let mut opts: HashMap<String, String> = HashMap::new();
        let cfg = config_from_opnsense(Path::new("/nonexistent/config.xml")).expect("defaults");
        assert_eq!(notify_recipient(&opts, &cfg), "filehelper");
        opts.insert("to".to_string(), " alice ".to_string());
        assert_eq!(notify_recipient(&opts, &cfg), "alice");
        // Model-provided target (used when the action has no --to flag).
        let path = write_config(
            r#"<opnsense><WechatBridge><general><notify_target>ops-team</notify_target></general></WechatBridge></opnsense>"#,
        );
        let cfg = config_from_opnsense(&path).expect("parse");
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
        let empty: HashMap<String, String> = HashMap::new();
        assert_eq!(notify_recipient(&empty, &cfg), "ops-team");
        // An empty --to must not win over the model target.
        let mut blank: HashMap<String, String> = HashMap::new();
        blank.insert("to".to_string(), "  ".to_string());
        assert_eq!(notify_recipient(&blank, &cfg), "ops-team");
    }

    #[test]
    fn delivery_tool_encodes_ids_and_only_allows_named_operations() {
        let payload = json!({"id": "x&account_id=other", "account_id": "bot@im.wechat"});
        let mut opts = HashMap::from([
            ("operation".into(), "delivery".into()),
            ("payload".into(), base64::engine::general_purpose::STANDARD.encode(payload.to_string())),
        ]);
        let (method, route, body) = tool_request(&opts).unwrap();
        assert_eq!(method, http::Method::GET);
        assert_eq!(
            route,
            "/api/v1/delivery?id=x%26account%5Fid%3Dother&account_id=bot%40im%2Ewechat"
        );
        assert!(body.is_none());
        opts.insert("operation".into(), "/api/v1/logout".into());
        assert!(tool_request(&opts).is_err());
    }

    #[test]
    fn arg_parsing_flags_and_errors() {
        let args: Vec<String> = ["qr-status".to_string(), "--login-id".to_string(), "abc".to_string()]
            .into_iter()
            .collect();
        let (sub, opts) = parse_args(&args).expect("parse");
        assert_eq!(sub, "qr-status");
        assert_eq!(opts.get("login-id").map(String::as_str), Some("abc"));

        let args: Vec<String> = ["send".to_string(), "--to".to_string(), "u".to_string()].into_iter().collect();
        let (sub, opts) = parse_args(&args).expect("flag shape is valid");
        assert_eq!(sub, "send");
        assert_eq!(opts.get("to").map(String::as_str), Some("u"));
        let args: Vec<String> = vec![];
        assert!(parse_args(&args).is_err());
        let args: Vec<String> = ["send".to_string(), "to".to_string(), "u".to_string()].into_iter().collect();
        assert!(parse_args(&args).is_err(), "flags must start with --");
    }

    #[test]
    fn token_file_handling() {
        let dir = std::env::temp_dir().join(format!(
            "wxbr-cli-tok-{}-{}",
            std::process::id(),
            crate::net::headers::rand_u32()
        ));
        std::fs::create_dir_all(&dir).expect("dir");
        // Missing → error.
        assert!(read_api_token(&dir).is_err());
        // Too short → error.
        std::fs::write(dir.join("api-token"), "short\n").unwrap();
        assert!(read_api_token(&dir).is_err());
        // Trimmed read.
        std::fs::write(dir.join("api-token"), " 0123456789abcdef0123 \n").unwrap();
        assert_eq!(
            read_api_token(&dir).unwrap(),
            "0123456789abcdef0123"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn text_arg_b64_roundtrip_and_errors() {
        use base64::Engine as _;
        // Multi-word text survives the base64 hop byte-exact (configd path).
        let mut opts: HashMap<String, String> = HashMap::new();
        opts.insert(
            "text-b64".to_string(),
            base64::engine::general_purpose::STANDARD.encode("two words  and\ttabs"),
        );
        assert_eq!(text_arg(&opts, "send").expect("decode"), "two words  and\ttabs");
        // Plain --text still works for direct shell users.
        let mut opts: HashMap<String, String> = HashMap::new();
        opts.insert("text".to_string(), "plain text".to_string());
        assert_eq!(text_arg(&opts, "notify").expect("plain"), "plain text");
        // Neither flag → error naming the subcommand.
        let empty: HashMap<String, String> = HashMap::new();
        let err = text_arg(&empty, "send").expect_err("missing text");
        assert!(err.contains("send"), "{err}");
        // Garbage base64 → error (ctl prints it as one JSON line).
        opts.insert("text-b64".to_string(), "!!!not-b64".to_string());
        assert!(text_arg(&opts, "send").is_err());
    }

    #[test]
    fn output_is_exactly_one_json_line() {
        // Through a real loopback daemon: ctl status prints one line ending
        // in \n, valid JSON, ok:true.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        rt.block_on(async {
            let (state, dir, fake) =
                crate::api::testutil::test_state("");
            let engine = crate::api::testutil::build_engine(&state, "acct-1");
            crate::api::testutil::set_engine(&state, engine.clone());
            engine
                .contacts
                .on_inbound("user-1", Some("Alice"), None, Some("ctx-tok"))
                .expect("seed contact");
            let addr = crate::api::testutil::spawn_app(state).await;

            // config.xml pointing at the loopback server + token file.
            let dir2 = std::env::temp_dir().join(format!(
                "wxbr-cli-e2e-{}-{}",
                std::process::id(),
                crate::net::headers::rand_u32()
            ));
            std::fs::create_dir_all(&dir2).expect("dir");
            std::fs::write(dir2.join("api-token"), format!("{TEST_TOKEN_VALUE}\n")).expect("token");
            let config_path = dir2.join("config.xml");
            std::fs::write(
                &config_path,
                format!(
                    "<opnsense><WechatBridge><general><listen_address>127.0.0.1</listen_address><listen_port>{}</listen_port><data_dir>{}</data_dir></general></WechatBridge></opnsense>",
                    addr.port(),
                    dir2.display()
                ),
            )
            .expect("config");

            let mut out = Vec::new();
            let args: Vec<String> = ["status".to_string()].into_iter().collect();
            let result = ctl(&args, &config_path, &mut out).await;
            assert!(result.is_ok(), "ctl failed: {result:?}");
            let printed = String::from_utf8(out).expect("utf8");
            let lines: Vec<&str> = printed.trim_end_matches('\n').split('\n').collect();
            assert_eq!(lines.len(), 1, "exactly one line: {printed:?}");
            let v: Value = serde_json::from_str(lines[0]).expect("valid JSON line");
            assert_eq!(v["ok"], true);
            assert_eq!(v["account_id"], "acct-1");

            // token subcommand (no HTTP).
            let mut out = Vec::new();
            let args: Vec<String> = ["token".to_string()].into_iter().collect();
            let result = ctl(&args, &config_path, &mut out).await;
            assert!(result.is_ok());
            let printed = String::from_utf8(out).expect("utf8");
            let v: Value = serde_json::from_str(printed.trim()).expect("valid JSON");
            assert_eq!(v["ok"], true);
            assert_eq!(v["token"], TEST_TOKEN_VALUE);

            // Unknown subcommand → one JSON error line (never a panic).
            let mut out = Vec::new();
            let args: Vec<String> = ["bogus".to_string()].into_iter().collect();
            let result = ctl(&args, &config_path, &mut out).await;
            assert!(result.is_err());
            let printed = String::from_utf8(out).expect("utf8");
            let v: Value = serde_json::from_str(printed.trim()).expect("one JSON error line");
            assert_eq!(v["ok"], false);
            assert!(printed.matches('\n').count() <= 1);

            // --text-b64 roundtrip: multi-word text must arrive decoded and
            // byte-exact in the send body the daemon received.
            let text_b64 = base64::engine::general_purpose::STANDARD.encode("hello wechat, two words");
            fake.push_json(200, &json!({"ret": 0, "message_id": 7}));
            let mut out = Vec::new();
            let args: Vec<String> = [
                "send".to_string(),
                "--to".to_string(),
                "user-1".to_string(),
                "--text-b64".to_string(),
                text_b64,
            ]
            .into_iter()
            .collect();
            let result = ctl(&args, &config_path, &mut out).await;
            assert!(result.is_ok(), "send failed: {result:?}");
            let printed = String::from_utf8(out).expect("utf8");
            let v: Value = serde_json::from_str(printed.trim()).expect("one JSON line");
            assert_eq!(v["ok"], true);
            assert_eq!(v["message_id"], 7);
            // The recorded transport payload carries the decoded multi-word
            // text: base64 in → decode in ctl → /api/v1/send → engine.
            let sent = fake.last_request();
            let body: Value = serde_json::from_slice(&sent.body.expect("send body")).expect("json body");
            assert_eq!(body["msg"]["to_user_id"], "user-1");
            assert_eq!(
                body["msg"]["item_list"][0]["text_item"]["text"],
                "hello wechat, two words"
            );

            // Invalid --text-b64 → exactly one JSON error line, exit 1.
            let mut out = Vec::new();
            let args: Vec<String> = [
                "notify".to_string(),
                "--text-b64".to_string(),
                "!!!not-b64".to_string(),
            ]
            .into_iter()
            .collect();
            let result = ctl(&args, &config_path, &mut out).await;
            assert!(result.is_err());
            let printed = String::from_utf8(out).expect("utf8");
            let v: Value = serde_json::from_str(printed.trim()).expect("one JSON error line");
            assert_eq!(v["ok"], false);
            assert!(printed.matches('\n').count() <= 1);

            std::fs::remove_dir_all(&dir2).ok();
            std::fs::remove_dir_all(dir).ok();
        });
    }

    /// The shared test token (duplicated to avoid a pub export).
    const TEST_TOKEN_VALUE: &str = "test-token-0123456789abcdef";

    #[test]
    fn qr_poll_subcommands_use_long_poll_timeout() {
        assert_eq!(ctl_timeout("qr-status"), Duration::from_secs(45));
        assert_eq!(ctl_timeout("qr-verify"), Duration::from_secs(45));
        assert_eq!(ctl_timeout("status"), CTL_TIMEOUT);
    }
}
