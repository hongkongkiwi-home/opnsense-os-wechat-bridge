//! wechatbridge-daemon — always-on WeChat iLink bridge daemon for OPNsense.
//!
//! Phase 0 skeleton: parse `WECHAT_*` env config, init logging, emit a
//! startup line. HTTP API, poller and stores arrive in later phases.

mod config;
#[allow(dead_code)]
mod engine;
#[allow(dead_code)]
mod ilink;
/// Wired into the engine/api from Phase 2 onward; the compiler cannot see
/// those consumers yet.
#[allow(dead_code)]
mod store;
/// Wired into the iLink client from Phase 1 onward; the compiler cannot see
/// those consumers yet.
#[allow(dead_code)]
mod net;
/// Signed webhook dispatcher, wired by the engine (Phase 2).
#[allow(dead_code)]
mod webhook;
/// MCP server for downstream agents (Phase 3b). The permission-gated
/// router mounts into the Phase 3 API router; tools call the same engine
/// capabilities the REST API exposes.
#[allow(dead_code)]
mod mcp;

fn main() {
    let cfg = match config::Config::from_env() {
        Ok(cfg) => cfg,
        Err(e) => {
            eprintln!("wechatbridge-daemon: config error: {e}");
            std::process::exit(2);
        }
    };
    env_logger::Builder::new()
        .filter_level(cfg.log_level.parse().unwrap_or(log::LevelFilter::Info))
        .format_timestamp_secs()
        .init();
    log::info!(
        "wechatbridge-daemon {} starting: listen={} data_dir={}",
        env!("CARGO_PKG_VERSION"),
        cfg.listen,
        cfg.data_dir.display()
    );
}
