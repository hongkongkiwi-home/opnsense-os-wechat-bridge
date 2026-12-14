//! wechatbridge-daemon — always-on WeChat iLink bridge daemon for OPNsense.
//!
//! Config → state → engine (+poller) → axum server, all under one graceful
//! shutdown. `wechatbridge-daemon ctl …` (configd `script_output`) is
//! dispatched in Phase 3's cli module.

mod api;
mod cli;
mod config;
/// Engine internals still open to later phases (echo maps, sweeper wiring).
#[allow(dead_code)]
mod engine;
/// Media upload/download pipeline wires into the API in Phase 3.
#[allow(dead_code)]
mod ilink;
/// MCP server for downstream agents (Phase 3b): mounted into the API
/// router when WECHAT_MCP_ENABLED=1.
mod mcp;
mod net;
/// Session/cursor helpers consumed by the Phase 3 lifecycle endpoints.
#[allow(dead_code)]
mod store;
/// Signed webhook dispatcher; `configured()`/Clone gain API consumers here.
#[allow(dead_code)]
mod webhook;
/// Embedded single-file web UI (`/ui`).
mod webui;

use std::net::SocketAddr;
use std::sync::Arc;

use engine::Engine;
use net::client::{HyperTls, Transport};
use webhook::{WebhookDispatcher, WEBHOOK_ATTEMPTS, WEBHOOK_BACKOFF_BASE};

fn main() {
    // configd script_output contract: `ctl` never runs the daemon.
    let args: Vec<String> = std::env::args().collect();
    if args.len() >= 2 && args[1] == "ctl" {
        std::process::exit(cli::run_ctl(&args[2..]));
    }
    let code = run_daemon();
    if code != 0 {
        std::process::exit(code);
    }
}

fn run_daemon() -> i32 {
    let cfg = match config::Config::from_env() {
        Ok(cfg) => cfg,
        Err(e) => {
            eprintln!("wechatbridge-daemon: config error: {e}");
            return 2;
        }
    };
    env_logger::Builder::new()
        .filter_level(cfg.log_level.parse().unwrap_or(log::LevelFilter::Info))
        .format_timestamp_secs()
        .init();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("wechatbridge-daemon: cannot start tokio runtime: {e}");
            return 2;
        }
    };
    runtime.block_on(serve(cfg))
}

async fn serve(cfg: config::Config) -> i32 {
    log::info!(
        "wechatbridge-daemon {} starting: listen={} data_dir={}",
        env!("CARGO_PKG_VERSION"),
        cfg.listen,
        cfg.data_dir.display()
    );
    let token = match cfg.resolve_token() {
        Ok(t) => t,
        Err(e) => {
            log::error!("cannot resolve API token: {e}");
            return 2;
        }
    };
    let transport: Arc<dyn Transport> = Arc::new(HyperTls::new());
    let secret = cfg
        .webhook_secret
        .clone()
        .unwrap_or_else(|| token.clone());
    let (webhook, _worker) = WebhookDispatcher::start(
        transport.clone(),
        cfg.webhook_url.clone(),
        secret,
        Arc::new(cfg.allowed_senders.clone()),
        WEBHOOK_BACKOFF_BASE,
        WEBHOOK_ATTEMPTS,
    );
    let state = Arc::new(api::AppState::new(
        cfg.clone(),
        token,
        transport.clone(),
        webhook,
    ));

    // MCP server (Phase 3b): own token/preset/CIDR, mounted into the router
    // only when enabled. A bad preset is a config error: fail loud. The
    // context wraps this state (Arc<AppState>), hence the double Arc.
    if cfg.mcp_enabled {
        match mcp::McpState::from_config(&cfg, Arc::new(state.clone())) {
            Ok(mcp_state) => {
                let _ = state.mcp.set(mcp_state);
                log::info!("mcp endpoint enabled at POST /mcp");
            }
            Err(e) => {
                log::error!("mcp configuration error: {e}");
                return 2;
            }
        }
    }

    // A persisted session resumes the poll loop immediately; without one the
    // API serves status + QR login until a session is confirmed.
    match store::session::load_session(&cfg.data_dir) {
        Ok(Some(session)) => match Engine::new(
            &cfg.data_dir,
            &session,
            cfg.engine_options(),
            transport.clone(),
            state.webhook.clone(),
        ) {
            Ok(engine) => state.install_engine(engine),
            Err(e) => log::error!(
                "cannot open stores under {}: {e}",
                cfg.data_dir.display()
            ),
        },
        Ok(None) => log::info!("no session; waiting for QR login"),
        Err(e) => log::error!("cannot load session: {e}"),
    }

    let app = api::router(state.clone());
    let listener = match tokio::net::TcpListener::bind(cfg.listen).await {
        Ok(l) => l,
        Err(e) => {
            log::error!("cannot bind {}: {e}", cfg.listen);
            return 2;
        }
    };
    log::info!("http api listening on {}", cfg.listen);
    let server = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal(state.clone()));
    if server.await.is_err() {
        log::error!("http server error");
        return 2;
    }
    // Stop the poller so Engine::run can return before the runtime drops.
    state.remove_engine(false);
    log::info!("shutdown complete");
    0
}

async fn shutdown_signal(state: api::SharedState) {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    log::info!("shutdown signal received");
    // Fire the poll watch so Engine::run unwinds while the server drains.
    state.remove_engine(false);
}
