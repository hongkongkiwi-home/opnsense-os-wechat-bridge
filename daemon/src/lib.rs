//! Library target for `wechatbridge-daemon`: the daemon binary is a thin
//! `fn main` over these modules, and integration tests (`tests/`) drive the
//! real API through [`api::testutil`] (smartone-aon contract, §Task 4.4).

pub mod api;
pub mod cli;
pub mod config;
/// Engine internals still open to later phases (echo maps, sweeper wiring).
#[allow(dead_code)]
pub mod engine;
/// Media upload/download pipeline wires into the API in Phase 3.
#[allow(dead_code)]
pub mod ilink;
/// MCP server for downstream agents (Phase 3b): mounted into the API
/// router when WECHAT_MCP_ENABLED=1.
pub mod mcp;
pub mod net;
/// Session/cursor helpers consumed by the Phase 3 lifecycle endpoints.
#[allow(dead_code)]
pub mod store;
/// Signed webhook dispatcher; `configured()`/Clone gain API consumers here.
#[allow(dead_code)]
pub mod webhook;
/// Embedded single-file web UI (`/ui`).
pub mod webui;
