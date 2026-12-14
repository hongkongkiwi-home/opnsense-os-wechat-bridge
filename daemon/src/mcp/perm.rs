//! MCP permission model: presets over tool groups, or an explicit
//! tool allow-list that overrides the preset entirely.
//!
//! Config inputs (see `config.rs`): `WECHAT_MCP_PRESET` selects a preset by
//! name; `WECHAT_MCP_TOOLS` is a comma-separated exact-name allow-list.
//! Unknown allow-list entries are a config error — failing loud beats
//! silently exposing more (or less) than configured.

use std::collections::BTreeSet;

use super::tools::{ToolDesc, all};

/// Tool groups a preset can include.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    /// Status, contacts, history, delivery lookup.
    Read,
    /// Sending text/media/typing and flushing the buffer.
    Send,
    /// QR login and logout — account control, the dangerous tier.
    Session,
}

/// Preset name → included groups. `full` is the default (agents fully
/// control WeChat); narrow to `agent`/`readonly` for untrusted consumers.
pub const PRESETS: &[(&str, &[Group])] = &[
    ("readonly", &[Group::Read]),
    ("agent", &[Group::Read, Group::Send]),
    ("full", &[Group::Read, Group::Send, Group::Session]),
];

/// The resolved set of exposed tool names.
#[derive(Debug, Clone)]
pub struct Permissions {
    allowed: BTreeSet<String>,
}

impl Permissions {
    /// Resolves from a preset name and an explicit allow-list (the list
    /// wins). Validated against [`all()`] so a typo never silently changes
    /// the exposed surface.
    pub fn from_config(preset: &str, tools: &[String]) -> Result<Self, String> {
        let allowed = if tools.is_empty() {
            let groups = PRESETS
                .iter()
                .find(|(name, _)| *name == preset)
                .map(|(_, groups)| *groups)
                .ok_or_else(|| {
                    format!("invalid WECHAT_MCP_PRESET '{preset}' (want readonly|agent|full)")
                })?;
            all()
                .iter()
                .filter(|t| groups.contains(&t.group))
                .map(|t| t.name.to_string())
                .collect::<BTreeSet<_>>()
        } else {
            let mut allowed = BTreeSet::new();
            for name in tools {
                if !all().iter().any(|t| t.name == name) {
                    let known: Vec<&str> = all().iter().map(|t| t.name).collect();
                    return Err(format!(
                        "unknown tool '{name}' in WECHAT_MCP_TOOLS (known: {})",
                        known.join(", ")
                    ));
                }
                allowed.insert(name.clone());
            }
            allowed
        };
        Ok(Self { allowed })
    }

    pub fn allows(&self, tool: &str) -> bool {
        self.allowed.contains(tool)
    }

    /// Descriptors `tools/list` should return, in canonical order.
    pub fn visible_tools(&self) -> Vec<&'static ToolDesc> {
        all().iter().filter(|t| self.allows(t.name)).collect()
    }

    /// How many tools the active permission set exposes.
    #[allow(dead_code)] // surfaced by configd status in a later phase
    pub fn tool_count(&self) -> usize {
        self.allowed.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(perms: &Permissions) -> Vec<&str> {
        perms.visible_tools().iter().map(|t| t.name).collect()
    }

    #[test]
    fn preset_full_exposes_everything() {
        let p = Permissions::from_config("full", &[]).unwrap();
        assert_eq!(p.tool_count(), all().len());
        assert!(p.allows("logout"));
        assert!(p.allows("qr_login_start"));
        assert!(p.allows("send_text"));
        assert!(p.allows("bridge_status"));
    }

    #[test]
    fn preset_agent_excludes_session_tools() {
        let p = Permissions::from_config("agent", &[]).unwrap();
        let names = names(&p);
        assert!(names.contains(&"send_text"));
        assert!(names.contains(&"get_messages"));
        assert!(!names.contains(&"logout"));
        assert!(!names.contains(&"qr_login_verify"));
        assert!(!p.allows("logout"));
    }

    #[test]
    fn preset_readonly_is_read_only() {
        let p = Permissions::from_config("readonly", &[]).unwrap();
        let names = names(&p);
        // Canonical order = declaration order in tools.rs.
        assert_eq!(names, ["bridge_status", "list_contacts", "get_messages", "get_delivery"]);
        assert!(!p.allows("send_text"));
    }

    #[test]
    fn unknown_preset_is_error() {
        let err = Permissions::from_config("everything", &[]).unwrap_err();
        assert!(err.contains("invalid WECHAT_MCP_PRESET"), "{err}");
    }

    #[test]
    fn explicit_list_overrides_preset() {
        let tools = vec!["send_text".to_string(), "bridge_status".to_string()];
        let p = Permissions::from_config("readonly", &tools).unwrap();
        // Preset says readonly but the explicit list wins.
        assert_eq!(names(&p), ["bridge_status", "send_text"]);
    }

    #[test]
    fn explicit_list_can_expose_session_tools_alone() {
        let tools = vec!["logout".to_string()];
        let p = Permissions::from_config("agent", &tools).unwrap();
        assert!(p.allows("logout"));
        assert!(!p.allows("send_text"));
        assert!(!p.allows("bridge_status"));
    }

    #[test]
    fn unknown_tool_in_list_is_error() {
        let tools = vec!["send_text".to_string(), "nuke_everything".to_string()];
        let err = Permissions::from_config("full", &tools).unwrap_err();
        assert!(err.contains("unknown tool 'nuke_everything'"), "{err}");
        assert!(err.contains("bridge_status"), "error should list known tools: {err}");
    }
}
