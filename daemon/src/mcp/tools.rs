//! Static MCP tool descriptors.
//!
//! Each tool maps one-to-one onto a canonical `/api/v1` capability so the
//! MCP surface stays a thin permission-gated veneer over the REST API the
//! plan defines (§Canonical HTTP API). `tools/list` only ever returns the
//! descriptors the configured permission set allows.

use serde_json::{Value, json};

use super::perm::Group;

/// One exposed MCP tool.
pub struct ToolDesc {
    /// Stable tool name (what agents call and what `WECHAT_MCP_TOOLS`
    /// allow-lists).
    pub name: &'static str,
    /// Permission group the tool belongs to (preset selection).
    pub group: Group,
    pub description: &'static str,
    /// JSON Schema for `arguments` (draft 2020-12 shape, MCP convention).
    pub input_schema: Value,
}

/// Bool-schema helper: no arguments accepted.
fn no_args() -> Value {
    json!({"type": "object", "properties": {}, "additionalProperties": false})
}

/// Every tool the daemon can expose. Order is the `tools/list` order
/// (read, send, session — the preset inclusion order).
pub fn all() -> &'static [ToolDesc] {
    TOOLS.as_slice()
}

static TOOLS: std::sync::LazyLock<Vec<ToolDesc>> = std::sync::LazyLock::new(|| {
    vec![
    ToolDesc {
        name: "bridge_status",
        group: Group::Read,
        description: "WeChat bridge status: login state, poller health, contact count, \
                      pending buffer, session age, last error.",
        input_schema: no_args(),
    },
    ToolDesc {
        name: "list_contacts",
        group: Group::Read,
        description: "WeChat contacts known to the bridge with `can_proactive` \
                      (fresh context tokens = safe to message proactively).",
        input_schema: no_args(),
    },
    ToolDesc {
        name: "get_messages",
        group: Group::Read,
        description: "Message history from the bridge journal (both directions), \
                      newest last. Page backwards with before_seq or poll forward \
                      with after_seq (cursor parity with /api/v1/messages).",
        input_schema: json!({
            "type": "object",
            "properties": {
                "before_seq": {"type": "integer", "description": "Return entries strictly older than this journal seq"},
                "after_seq": {"type": "integer", "description": "Cursor: return entries strictly newer than this journal seq (oldest first)"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 500, "description": "Max entries (default 50)"}
            },
            "additionalProperties": false
        }),
    },
    ToolDesc {
        name: "get_delivery",
        group: Group::Read,
        description: "Delivery stage for a sent message id: direct, confirmed, \
                      accepted_unconfirmed, buffered, pulled, uncertain, discarded or failed.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "id": {"type": "string", "description": "Bridge delivery id (from send_text/send_media result)"}
            },
            "required": ["id"],
            "additionalProperties": false
        }),
    },
    ToolDesc {
        name: "send_text",
        group: Group::Send,
        description: "Send a WeChat text message. `to` is a user_id or display-name \
                      substring (comma list = multicast). Honours the 10-message \
                      reply limit: excess messages buffer until the contact replies \
                      unless allow_buffer=false.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "to": {"type": "string"},
                "text": {"type": "string", "description": "Text to send (auto-chunked at the configured limit)"},
                "request_id": {"type": "string", "description": "Idempotency key; retries with the same key do not double-send"},
                "allow_buffer": {"type": "boolean", "description": "Buffer past the reply limit instead of failing (default true)"}
            },
            "required": ["to", "text"],
            "additionalProperties": false
        }),
    },
    ToolDesc {
        name: "send_media",
        group: Group::Send,
        description: "Send an image (10 MiB cap), video (50 MiB) or file to a WeChat \
                      contact. Payload is base64 in data_b64.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "to": {"type": "string"},
                "kind": {"type": "string", "enum": ["image", "video", "file"]},
                "data_b64": {"type": "string", "description": "Base64-encoded media bytes"},
                "file_name": {"type": "string"},
                "text": {"type": "string", "description": "Optional caption (files only)"}
            },
            "required": ["to", "kind", "data_b64"],
            "additionalProperties": false
        }),
    },
    ToolDesc {
        name: "send_typing",
        group: Group::Send,
        description: "Start or stop the typing indicator for a contact.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "to": {"type": "string"},
                "state": {"type": "string", "enum": ["start", "stop"], "description": "Default start"}
            },
            "required": ["to"],
            "additionalProperties": false
        }),
    },
    ToolDesc {
        name: "flush_pending",
        group: Group::Send,
        description: "Flush buffered outbound messages to a contact now (bypasses \
                      waiting for their reply; still capped by the reply quota).",
        input_schema: json!({
            "type": "object",
            "properties": {"to": {"type": "string"}},
            "required": ["to"],
            "additionalProperties": false
        }),
    },
    ToolDesc {
        name: "qr_login_start",
        group: Group::Session,
        description: "Start a WeChat QR login: returns an SVG QR code for the user to \
                      scan with the WeChat app.",
        input_schema: no_args(),
    },
    ToolDesc {
        name: "qr_login_status",
        group: Group::Session,
        description: "Poll a QR login: wait | scanned | confirmed | expired | \
                      need_verifycode. On confirmed the session persists and polling starts.",
        input_schema: json!({
            "type": "object",
            "properties": {"login_id": {"type": "string"}},
            "required": ["login_id"],
            "additionalProperties": false
        }),
    },
    ToolDesc {
        name: "qr_login_verify",
        group: Group::Session,
        description: "Submit the verification code when a QR login reports need_verifycode.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "login_id": {"type": "string"},
                "verify_code": {"type": "string"}
            },
            "required": ["login_id", "verify_code"],
            "additionalProperties": false
        }),
    },
    ToolDesc {
        name: "logout",
        group: Group::Session,
        description: "Log out the WeChat session: clears it and stops the poller. \
                      Requires a fresh QR login to message again.",
        input_schema: no_args(),
    },
]
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_names_are_unique_and_cover_all_groups() {
        let tools = all();
        let mut names: Vec<_> = tools.iter().map(|t| t.name).collect();
        names.sort_unstable();
        let len = names.len();
        names.dedup();
        assert_eq!(names.len(), len, "duplicate tool name in TOOLS");
        assert!(tools.iter().any(|t| t.group == Group::Read));
        assert!(tools.iter().any(|t| t.group == Group::Send));
        assert!(tools.iter().any(|t| t.group == Group::Session));
    }

    #[test]
    fn schemas_are_objects() {
        for t in all() {
            assert_eq!(t.input_schema["type"], "object", "{}: schema not an object", t.name);
        }
    }
}
