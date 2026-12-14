//! iLink protocol client: wire types, QR login, long-poll, send, typing,
//! media AES/CDN. Transport is injected (`net::client::Transport`) so every
//! unit test runs against a scripted fake server without TLS.

pub mod errors;
pub mod types;

#[cfg(test)]
pub(crate) mod testutil;
