//! iLink protocol client: wire types, QR login, long-poll, send, typing,
//! media AES/CDN. Transport is injected (`net::client::Transport`) so every
//! unit test runs against a scripted fake server without TLS.

pub mod acctweb;
pub mod errors;
pub mod login;
pub mod media;
pub mod notify;
pub mod poll;
pub mod send;
pub mod silk;
pub mod types;
pub mod typing;

use std::time::Duration;

use crate::net::client::{HttpResponse, Transport};
use crate::net::headers::build_with_body;
use crate::net::headers::IlinkHeaders;

/// Execute a prepared request over the injected transport, mapping transport
/// failures into [`crate::ilink::errors::IlinkError`]. No response size cap.
pub(crate) async fn send(
    t: &dyn Transport,
    req: http::Request<bytes::Bytes>,
    timeout: Duration,
) -> Result<HttpResponse, crate::ilink::errors::IlinkError> {
    send_capped(t, req, timeout, None).await
}

/// Like [`send`], but responses over `max_body` bytes are rejected before the
/// body is buffered (Content-Length check) and re-checked after collection.
pub(crate) async fn send_capped(
    t: &dyn Transport,
    req: http::Request<bytes::Bytes>,
    timeout: Duration,
    max_body: Option<usize>,
) -> Result<HttpResponse, crate::ilink::errors::IlinkError> {
    let url = req.uri().to_string();
    let headers: Vec<(String, String)> = req
        .headers()
        .iter()
        .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or_default().to_string()))
        .collect();
    let resp = t
        .request(
            req.method().clone(),
            &url,
            &headers,
            Some(req.body().clone()),
            timeout,
            max_body,
        )
        .await?;
    Ok(resp)
}

/// POST a JSON body built from the §Headers table plus `base_info`.
pub(crate) async fn post_json<T: serde::de::DeserializeOwned>(
    t: &dyn Transport,
    base: &IlinkHeaders,
    path: &str,
    body: &impl serde::ser::Serialize,
    timeout: Duration,
) -> Result<T, crate::ilink::errors::IlinkError> {
    let req = build_with_body(base, path, None, &serde_json::to_value(body)?);
    let resp = send(t, req, timeout).await?;
    Ok(serde_json::from_slice(&resp.body)?)
}

/// Test-only harness, compiled into the lib (not `#[cfg(test)]`) so
/// integration tests in `tests/` can drive scripted ilink transports.
#[doc(hidden)]
pub mod testutil;
