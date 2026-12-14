//! Daemon configuration from environment variables rendered by the
//! OPNsense plugin into /etc/rc.conf.d/wechatbridge.

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

/// iLink API base (Tencent default; QR confirm may return a different base).
pub const DEFAULT_ILINK_BASE_URL: &str = "https://ilinkai.weixin.qq.com";
/// iLink CDN base for media upload/download.
pub const DEFAULT_ILINK_CDN_BASE_URL: &str = "https://novac2c.cdn.weixin.qq.com/c2c";

/// Later phases wire every field into the API/engine; until then the
/// compiler cannot see all consumers, so dead_code is silenced at the
/// definition sites rather than scattering allows.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct Config {
    /// Socket the HTTP API binds to (WECHAT_LISTEN, e.g. 0.0.0.0:9511).
    pub listen: SocketAddr,
    /// Persistent data directory (WECHAT_DATA_DIR): session, journal, token file.
    pub data_dir: PathBuf,
    /// API bearer token (WECHAT_TOKEN); generated and stored in data_dir/api-token when absent.
    pub token: Option<String>,
    /// Optional webhook endpoint receiving every bridge event as JSON (WECHAT_WEBHOOK_URL).
    pub webhook_url: Option<String>,
    /// HMAC secret for webhook signing (WECHAT_WEBHOOK_SECRET); defaults to the API token.
    pub webhook_secret: Option<String>,
    /// Log verbosity (WECHAT_LOG_LEVEL): error|warn|info|debug|trace.
    pub log_level: String,
    /// Optional CIDR allow-list for API access (WECHAT_ALLOWED_CIDR, comma separated).
    pub allowed_cidrs: Vec<(IpAddr, u8)>,
    /// Forward inbound only from these comma-separated user_ids (WECHAT_ALLOWED_SENDERS).
    pub allowed_senders: Vec<String>,
    /// Outbound markdown handling (WECHAT_MARKDOWN_MODE): raw|strip (strip is Phase 8).
    pub markdown_mode: String,
    /// Flush buffered outbound messages on inbound reply (WECHAT_AUTO_FLUSH, default 1).
    pub auto_flush: bool,
    /// Hard outbound text chunk limit in chars (WECHAT_TEXT_CHUNK_LIMIT, default 4000).
    pub text_chunk_limit: usize,
    /// Spacing between outbound sends in ms (WECHAT_SEND_SPACING_MS, default 300).
    pub send_spacing_ms: u64,
    /// Retained received messages for /api/v1/messages (WECHAT_MESSAGE_RETENTION, default 500).
    pub message_retention: usize,
    /// Handle /help /uid /pull /status from WeChat (WECHAT_BUILTIN_COMMANDS, default 0).
    pub builtin_commands: bool,
    /// iLink API base override (WECHAT_ILINK_BASE_URL).
    pub ilink_base_url: String,
    /// iLink CDN base override (WECHAT_ILINK_CDN_BASE_URL).
    pub ilink_cdn_base_url: String,
    /// Hours a buffered outbound message waits for a reply before the TTL
    /// sweeper discards it (WECHAT_PENDING_TTL_HOURS, default 72; 0
    /// disables sweeping). Time-sensitive entries expire at 24 h and media
    /// at 168 h regardless; this knob sets the plain-text class.
    pub pending_ttl_hours: u64,
    /// Hours to keep the poller paused after a stale session (-14) before it
    /// probes again (WECHAT_STALE_RETRY_HOURS, default 1; 0 = stop until
    /// re-login). Deviation from muse's hard-coded 1 h keep-trying.
    pub stale_retry_hours: u64,
}

fn parse_cidrs(raw: &str) -> Result<Vec<(IpAddr, u8)>, String> {
    let mut out = Vec::new();
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (addr, bits) = match part.split_once('/') {
            Some((a, b)) => (a, b),
            None => (part, if part.contains(':') { "128" } else { "32" }),
        };
        let ip: IpAddr = addr
            .parse()
            .map_err(|_| format!("invalid CIDR address '{addr}'"))?;
        let bits: u8 = bits
            .parse()
            .map_err(|_| format!("invalid CIDR prefix length in '{part}'"))?;
        let max = match ip {
            IpAddr::V4(_) => 32,
            IpAddr::V6(_) => 128,
        };
        if bits > max {
            return Err(format!("CIDR prefix {bits} too large for {ip}"));
        }
        out.push((ip, bits));
    }
    Ok(out)
}

fn comma_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

impl Config {
    /// Reads configuration from the process environment.
    pub fn from_env() -> Result<Self, String> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// Configuration from a lookup function (env in production, a map in tests).
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let get = |key: &str, default: &str| -> String {
            lookup(key)
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| default.to_string())
        };
        let get_opt = |key: &str| -> Option<String> {
            lookup(key).filter(|v| !v.trim().is_empty())
        };
        let data_dir = PathBuf::from(get("WECHAT_DATA_DIR", "/var/db/wechat-bridge"));
        let listen_raw = get("WECHAT_LISTEN", "0.0.0.0:9511");
        let listen: SocketAddr = listen_raw
            .parse()
            .map_err(|_| format!("invalid WECHAT_LISTEN '{listen_raw}' (want host:port)"))?;
        let retention_raw = get("WECHAT_MESSAGE_RETENTION", "500");
        let message_retention: usize = retention_raw
            .parse()
            .map_err(|_| format!("invalid WECHAT_MESSAGE_RETENTION '{retention_raw}'"))?;
        let chunk_raw = get("WECHAT_TEXT_CHUNK_LIMIT", "4000");
        let text_chunk_limit: usize = chunk_raw
            .parse()
            .map_err(|_| format!("invalid WECHAT_TEXT_CHUNK_LIMIT '{chunk_raw}'"))?;
        let spacing_raw = get("WECHAT_SEND_SPACING_MS", "300");
        let send_spacing_ms: u64 = spacing_raw
            .parse()
            .map_err(|_| format!("invalid WECHAT_SEND_SPACING_MS '{spacing_raw}'"))?;
        let allowed_cidrs = parse_cidrs(&get("WECHAT_ALLOWED_CIDR", ""))?;
        let markdown_mode = get("WECHAT_MARKDOWN_MODE", "raw");
        if markdown_mode != "raw" && markdown_mode != "strip" {
            return Err(format!(
                "invalid WECHAT_MARKDOWN_MODE '{markdown_mode}' (want raw|strip)"
            ));
        }
        Ok(Self {
            listen,
            token: get_opt("WECHAT_TOKEN"),
            webhook_url: get_opt("WECHAT_WEBHOOK_URL"),
            webhook_secret: get_opt("WECHAT_WEBHOOK_SECRET"),
            log_level: get("WECHAT_LOG_LEVEL", "info"),
            allowed_senders: comma_list(&get("WECHAT_ALLOWED_SENDERS", "")),
            markdown_mode,
            auto_flush: get("WECHAT_AUTO_FLUSH", "1") == "1",
            text_chunk_limit,
            send_spacing_ms,
            message_retention: message_retention.clamp(10, 100_000),
            builtin_commands: get("WECHAT_BUILTIN_COMMANDS", "0") == "1",
            ilink_base_url: get("WECHAT_ILINK_BASE_URL", DEFAULT_ILINK_BASE_URL)
                .trim_end_matches('/')
                .to_string(),
            ilink_cdn_base_url: get("WECHAT_ILINK_CDN_BASE_URL", DEFAULT_ILINK_CDN_BASE_URL)
                .trim_end_matches('/')
                .to_string(),
            pending_ttl_hours: get("WECHAT_PENDING_TTL_HOURS", "72")
                .parse()
                .map_err(|_| "invalid WECHAT_PENDING_TTL_HOURS (want hours; 0 disables)".to_string())?,
            stale_retry_hours: get("WECHAT_STALE_RETRY_HOURS", "1")
                .parse()
                .map_err(|_| "invalid WECHAT_STALE_RETRY_HOURS (want hours)".to_string())?,
            allowed_cidrs,
            data_dir,
        })
    }

    /// Loads the API token from the explicit env, the token file, or generates one.
    #[allow(dead_code)]
    pub fn resolve_token(&self) -> Result<String, String> {
        if let Some(t) = self.token.as_deref().filter(|t| t.len() >= 16) {
            return Ok(t.to_string());
        }
        let token_file = self.data_dir.join("api-token");
        if let Ok(existing) = std::fs::read_to_string(&token_file) {
            let trimmed = existing.trim().to_string();
            if trimmed.len() >= 16 {
                return Ok(trimmed);
            }
        }
        let token = uuid::Uuid::new_v4().simple().to_string();
        std::fs::create_dir_all(&self.data_dir)
            .map_err(|e| format!("cannot create {}: {e}", self.data_dir.display()))?;
        std::fs::write(&token_file, format!("{token}\n"))
            .map_err(|e| format!("cannot write {}: {e}", token_file.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&token_file, std::fs::Permissions::from_mode(0o600));
        }
        log::info!("generated new API token in {}", token_file.display());
        Ok(token)
    }

    /// Engine tunables derived from this config (main + QR re-login build).
    #[allow(dead_code)] // task 3.2 QR login rebuild path
    pub fn engine_options(&self) -> crate::engine::EngineOptions {
        crate::engine::EngineOptions {
            auto_flush: self.auto_flush,
            send_spacing: std::time::Duration::from_millis(self.send_spacing_ms),
            stale_retry: std::time::Duration::from_secs(
                self.stale_retry_hours.saturating_mul(3600),
            ),
            pending_ttl_hours: self.pending_ttl_hours,
        }
    }

    /// True when the remote IP is allowed to call the API.
    #[allow(dead_code)]
    pub fn ip_allowed(&self, ip: IpAddr) -> bool {
        if self.allowed_cidrs.is_empty() {
            return true;
        }
        self.allowed_cidrs.iter().any(|(base, bits)| match (base, ip) {
            (IpAddr::V4(b), IpAddr::V4(i)) => {
                let b = u32::from(*b);
                let i = u32::from(i);
                let mask = if *bits == 0 { 0 } else { u32::MAX << (32 - *bits) };
                b & mask == i & mask
            }
            (IpAddr::V6(b), IpAddr::V6(i)) => {
                let b = u128::from(*b);
                let i = u128::from(i);
                let mask = if *bits == 0 { 0 } else { u128::MAX << (128 - *bits) };
                b & mask == i & mask
            }
            _ => false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::net::Ipv4Addr;

    fn test_cfg(cidrs: Vec<(IpAddr, u8)>) -> Config {
        Config {
            listen: "127.0.0.1:9511".parse().unwrap(),
            data_dir: PathBuf::from("/tmp/wechatbridge-test"),
            token: None,
            webhook_url: None,
            webhook_secret: None,
            log_level: "info".into(),
            allowed_cidrs: cidrs,
            allowed_senders: Vec::new(),
            markdown_mode: "raw".into(),
            auto_flush: true,
            text_chunk_limit: 4000,
            send_spacing_ms: 300,
            message_retention: 100,
            builtin_commands: false,
            ilink_base_url: DEFAULT_ILINK_BASE_URL.into(),
            ilink_cdn_base_url: DEFAULT_ILINK_CDN_BASE_URL.into(),
            pending_ttl_hours: 72,
            stale_retry_hours: 1,
        }
    }

    #[test]
    fn env_defaults() {
        let cfg = Config::from_lookup(|_| None).unwrap();
        assert_eq!(cfg.listen, "0.0.0.0:9511".parse().unwrap());
        assert_eq!(cfg.data_dir, PathBuf::from("/var/db/wechat-bridge"));
        assert_eq!(cfg.log_level, "info");
        assert!(cfg.auto_flush);
        assert!(!cfg.builtin_commands);
        assert_eq!(cfg.markdown_mode, "raw");
        assert_eq!(cfg.text_chunk_limit, 4000);
        assert_eq!(cfg.send_spacing_ms, 300);
        assert_eq!(cfg.message_retention, 500);
        assert_eq!(cfg.token, None);
        assert_eq!(cfg.ilink_base_url, DEFAULT_ILINK_BASE_URL);
        assert_eq!(cfg.ilink_cdn_base_url, DEFAULT_ILINK_CDN_BASE_URL);
        assert!(cfg.allowed_cidrs.is_empty());
        assert!(cfg.allowed_senders.is_empty());
        assert_eq!(cfg.pending_ttl_hours, 72);
    }

    #[test]
    fn env_overrides() {
        let map: HashMap<String, String> = [
            ("WECHAT_LISTEN", "127.0.0.1:9522"),
            ("WECHAT_DATA_DIR", "/tmp/wxdata"),
            ("WECHAT_LOG_LEVEL", "debug"),
            ("WECHAT_AUTO_FLUSH", "0"),
            ("WECHAT_BUILTIN_COMMANDS", "1"),
            ("WECHAT_MESSAGE_RETENTION", "50"),
            ("WECHAT_ALLOWED_SENDERS", "u1, u2 ,,u3"),
            ("WECHAT_PENDING_TTL_HOURS", "24"),
            ("WECHAT_ILINK_BASE_URL", "https://example.com/"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let cfg = Config::from_lookup(|k| map.get(k).cloned()).unwrap();
        assert_eq!(cfg.listen, "127.0.0.1:9522".parse().unwrap());
        assert_eq!(cfg.data_dir, PathBuf::from("/tmp/wxdata"));
        assert_eq!(cfg.log_level, "debug");
        assert!(!cfg.auto_flush);
        assert_eq!(cfg.pending_ttl_hours, 24);
        assert!(cfg.builtin_commands);
        assert_eq!(cfg.message_retention, 50);
        assert_eq!(cfg.allowed_senders, vec!["u1", "u2", "u3"]);
        assert_eq!(cfg.ilink_base_url, "https://example.com");
    }

    #[test]
    fn env_rejects_bad_values() {
        let map: HashMap<String, String> =
            [("WECHAT_LISTEN", "nope")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        assert!(Config::from_lookup(|k| map.get(k).cloned()).is_err());
        let map: HashMap<String, String> =
            [("WECHAT_MARKDOWN_MODE", "html")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        assert!(Config::from_lookup(|k| map.get(k).cloned()).is_err());
    }

    #[test]
    fn cidr_parsing() {
        let parsed = parse_cidrs("192.168.1.0/24, 10.0.0.5").unwrap();
        assert_eq!(parsed, vec![
            (IpAddr::V4(Ipv4Addr::new(192, 168, 1, 0)), 24),
            (IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)), 32),
        ]);
        assert_eq!(
            parse_cidrs("fd00::1").unwrap(),
            vec![(IpAddr::V6("fd00::1".parse().unwrap()), 128)]
        );
    }

    #[test]
    fn cidr_parsing_rejects() {
        assert!(parse_cidrs("10.0.0.0/33").unwrap_err().contains("too large"));
        assert!(parse_cidrs("::1/129").unwrap_err().contains("too large"));
        assert!(parse_cidrs("notanip/24").unwrap_err().contains("invalid CIDR address"));
        assert!(parse_cidrs("10.0.0.0/x").unwrap_err().contains("invalid CIDR prefix"));
    }

    #[test]
    fn cidr_matching() {
        let cfg = test_cfg(parse_cidrs("192.168.1.0/24, 10.0.0.5").unwrap());
        assert!(cfg.ip_allowed(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 77))));
        assert!(cfg.ip_allowed(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5))));
        assert!(!cfg.ip_allowed(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 6))));
        assert!(!cfg.ip_allowed(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))));
        let open = test_cfg(Vec::new());
        assert!(open.ip_allowed(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))));
    }

    #[test]
    fn token_resolve_creates_file_0600() {
        let dir = std::env::temp_dir().join(format!("wechatbridge-test-{}", uuid::Uuid::new_v4()));
        let mut cfg = test_cfg(Vec::new());
        cfg.data_dir = dir.clone();
        let t1 = cfg.resolve_token().unwrap();
        assert!(t1.len() >= 16, "token too short: {t1}");
        let path = dir.join("api-token");
        let written = std::fs::read_to_string(&path).unwrap();
        assert_eq!(written.trim(), t1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // Second resolve must reuse the stored token.
        assert_eq!(cfg.resolve_token().unwrap(), t1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn token_resolve_prefers_env_and_rejects_short() {
        let mut cfg = test_cfg(Vec::new());
        cfg.token = Some("short".into());
        // Falls back to file/generation when the env token is short (<16).
        cfg.data_dir = std::env::temp_dir().join(format!("wechatbridge-test-{}", uuid::Uuid::new_v4()));
        let t = cfg.resolve_token().unwrap();
        assert!(t.len() >= 16);
        std::fs::remove_dir_all(&cfg.data_dir).ok();

        cfg.token = Some("a-very-long-explicit-token-value".into());
        assert_eq!(cfg.resolve_token().unwrap(), "a-very-long-explicit-token-value");
    }
}
