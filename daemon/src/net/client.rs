//! Minimal pure-Rust HTTPS/HTTP client on hyper 1 + rustls (rustcrypto provider).
//! One process-wide ClientConfig; connects are per-request (iLink long polls hold 35 s).

use futures_util::future::BoxFuture;
use http_body_util::{BodyExt, Full};
use hyper_util::rt::TokioIo;
use tokio_rustls::TlsConnector;

/// Failure modes of a transport request.
#[derive(Debug)]
pub enum NetError {
    Io(std::io::Error),
    /// Reserved for direct-rustls error surfaces (tokio-rustls wraps in io::Error today).
    #[allow(dead_code)]
    Tls(rustls::Error),
    Timeout,
    BadUrl(String),
    Hyper(hyper::Error),
    /// Declared (Content-Length) or actual body exceeded the per-request cap.
    BodyTooLarge(usize),
}

impl std::fmt::Display for NetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NetError::Io(e) => write!(f, "io error: {e}"),
            NetError::Tls(e) => write!(f, "tls error: {e}"),
            NetError::Timeout => write!(f, "request timed out"),
            NetError::BadUrl(u) => write!(f, "bad url: {u}"),
            NetError::Hyper(e) => write!(f, "http error: {e}"),
            NetError::BodyTooLarge(n) => write!(f, "body too large ({n} bytes)"),
        }
    }
}

impl std::error::Error for NetError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            NetError::Io(e) => Some(e),
            NetError::Tls(e) => Some(e),
            NetError::Hyper(e) => Some(e),
            _ => None,
        }
    }
}

/// Transport-agnostic response: status, lowercased header pairs, full body.
#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    /// Lowercased header pairs; consumed by the media pipeline (x-encrypted-param).
    #[allow(dead_code)]
    pub headers: Vec<(String, String)>,
    pub body: bytes::Bytes,
}

/// Pluggable transport so unit tests run against a fake server without TLS.
pub trait Transport: Send + Sync {
    /// `max_body` (when set) rejects the response BEFORE the body is
    /// buffered: a Content-Length over the cap fails the request outright,
    /// and the collected body is re-checked afterwards.
    fn request(
        &self,
        method: http::Method,
        url: &str,
        headers: &[(String, String)],
        body: Option<bytes::Bytes>,
        timeout: std::time::Duration,
        max_body: Option<usize>,
    ) -> BoxFuture<'_, Result<HttpResponse, NetError>>;
}

/// hyper 1 + rustls (RustCrypto provider) transport.
pub struct HyperTls {
    cfg: std::sync::Arc<rustls::ClientConfig>,
}

impl HyperTls {
    pub fn new() -> Self {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let cfg = rustls::ClientConfig::builder_with_provider(rustls_rustcrypto::provider().into())
            .with_protocol_versions(&[&rustls::version::TLS12, &rustls::version::TLS13])
            .expect("protocol versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        Self {
            cfg: std::sync::Arc::new(cfg),
        }
    }
}

impl Default for HyperTls {
    fn default() -> Self {
        Self::new()
    }
}

/// (scheme, host, port, path_and_query)
fn parse_url(url: &str) -> Result<(bool, String, u16, String), NetError> {
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| NetError::BadUrl(url.to_string()))?;
    let use_tls = match scheme {
        "https" => true,
        "http" => false,
        _ => return Err(NetError::BadUrl(url.to_string())),
    };
    let (authority, path) = match rest.split_once('/') {
        Some((a, p)) => (a, p),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return Err(NetError::BadUrl(url.to_string()));
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => {
            let port: u16 = p
                .parse()
                .map_err(|_| NetError::BadUrl(url.to_string()))?;
            (h.to_string(), port)
        }
        None => (authority.to_string(), if use_tls { 443 } else { 80 }),
    };
    if host.is_empty() {
        return Err(NetError::BadUrl(url.to_string()));
    }
    let path_and_query = if path.is_empty() {
        "/".to_string()
    } else {
        format!("/{path}")
    };
    Ok((use_tls, host, port, path_and_query))
}

async fn roundtrip(
    cfg: &std::sync::Arc<rustls::ClientConfig>,
    method: http::Method,
    url: &str,
    headers: &[(String, String)],
    body: Option<bytes::Bytes>,
    timeout: std::time::Duration,
    max_body: Option<usize>,
) -> Result<HttpResponse, NetError> {
    let (use_tls, host, port, path_and_query) = parse_url(url)?;

    let tcp = tokio::net::TcpStream::connect((host.as_str(), port))
        .await
        .map_err(NetError::Io)?;
    tcp.set_nodelay(true).ok();

    let req = build_request(method, &host, &path_and_query, headers, body)?;
    if use_tls {
        let name = rustls::pki_types::ServerName::try_from(host.clone())
            .map_err(|e| NetError::BadUrl(format!("{host}: {e}")))?;
        // tokio-rustls surfaces handshake failures as io::Error.
        let tls = TlsConnector::from(std::sync::Arc::clone(cfg))
            .connect(name, tcp)
            .await
            .map_err(NetError::Io)?;
        send_on(TokioIo::new(tls), req, timeout, max_body).await
    } else {
        send_on(TokioIo::new(tcp), req, timeout, max_body).await
    }
}

/// Build the wire request: origin-form URI (hyper 1 writes the request line
/// from it; scheme/authority only feed the Host header) + §Headers.
fn build_request(
    method: http::Method,
    host: &str,
    path_and_query: &str,
    headers: &[(String, String)],
    body: Option<bytes::Bytes>,
) -> Result<http::Request<Full<bytes::Bytes>>, NetError> {
    let uri = http::Uri::builder()
        .scheme("http")
        .authority(host)
        .path_and_query(path_and_query)
        .build()
        .map_err(|e| NetError::BadUrl(e.to_string()))?;
    let mut builder = http::Request::builder().method(method).uri(&uri);
    if !headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("host"))
    {
        builder = builder.header("host", host);
    }
    for (k, v) in headers {
        builder = builder.header(k.as_str(), v.as_str());
    }
    builder
        .body(Full::new(body.unwrap_or_default()))
        .map_err(|e| NetError::BadUrl(e.to_string()))
}

async fn send_on<I>(
    io: I,
    req: http::Request<Full<bytes::Bytes>>,
    timeout: std::time::Duration,
    max_body: Option<usize>,
) -> Result<HttpResponse, NetError>
where
    I: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .map_err(NetError::Hyper)?;
    tokio::spawn(async move {
        if let Err(e) = conn.await {
            log::debug!("http connection closed: {e}");
        }
    });

    let resp = match tokio::time::timeout(timeout, sender.send_request(req)).await {
        Ok(r) => r.map_err(NetError::Hyper)?,
        Err(_elapsed) => return Err(NetError::Timeout),
    };
    let status = resp.status().as_u16();
    let resp_headers = resp
        .headers()
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().to_ascii_lowercase(),
                String::from_utf8_lossy(v.as_bytes()).into_owned(),
            )
        })
        .collect();
    // Reject oversized payloads BEFORE buffering: a declared Content-Length
    // over the cap fails the request without reading the body.
    let declared_len = resp
        .headers()
        .get(http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok());
    if let Some(declared) = declared_len.filter(|n| max_body.is_some_and(|cap| *n > cap)) {
        return Err(NetError::BodyTooLarge(declared));
    }
    // The body read gets the same deadline as the request: connect +
    // handshake + body collection together bound one round trip.
    let collected =
        match tokio::time::timeout(timeout, resp.into_body().collect()).await {
            Ok(r) => r.map_err(NetError::Hyper)?,
            Err(_elapsed) => return Err(NetError::Timeout),
        };
    let body = collected.to_bytes();
    if max_body.is_some_and(|cap| body.len() > cap) {
        return Err(NetError::BodyTooLarge(body.len()));
    }
    Ok(HttpResponse {
        status,
        headers: resp_headers,
        body,
    })
}

impl Transport for HyperTls {
    fn request(
        &self,
        method: http::Method,
        url: &str,
        headers: &[(String, String)],
        body: Option<bytes::Bytes>,
        timeout: std::time::Duration,
        max_body: Option<usize>,
    ) -> BoxFuture<'_, Result<HttpResponse, NetError>> {
        let cfg = std::sync::Arc::clone(&self.cfg);
        let url = url.to_string();
        let headers: Vec<(String, String)> = headers.to_vec();
        Box::pin(async move {
            roundtrip(&cfg, method, &url, &headers, body, timeout, max_body).await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyper::service::service_fn;

    fn transport() -> HyperTls {
        HyperTls::new()
    }

    /// Local plain-http hyper server: echoes path, x-test header and body back.
    async fn spawn_echo_server(slow: bool) -> std::net::SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (stream, _) = match listener.accept().await {
                    Ok(x) => x,
                    Err(_) => return,
                };
                tokio::spawn(async move {
                    let svc = service_fn(|req: http::Request<hyper::body::Incoming>| async move {
                        if slow {
                            tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                        }
                        let path = req
                            .uri()
                            .path_and_query()
                            .map(|p| p.as_str().to_string())
                            .unwrap_or_else(|| "/".to_string());
                        let xtest = req
                            .headers()
                            .get("x-test")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string();
                        let body = req.into_body().collect().await?.to_bytes();
                        let echo = format!(
                            "path={} xtest={} body={}",
                            path,
                            xtest,
                            String::from_utf8_lossy(&body)
                        );
                        Ok::<_, hyper::Error>(
                            http::Response::new(Full::new(bytes::Bytes::from(echo))),
                        )
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), svc)
                        .await;
                });
            }
        });
        addr
    }

    #[tokio::test]
    async fn http_roundtrip_carries_headers_and_body() {
        let addr = spawn_echo_server(false).await;
        let t = transport();
        let resp = t
            .request(
                http::Method::POST,
                &format!("http://{addr}/ilink/bot/getupdates?x=1"),
                &[("x-test".to_string(), "hello".to_string())],
                Some(bytes::Bytes::from_static(b"ping")),
                std::time::Duration::from_secs(5),
                None,
            )
            .await
            .expect("roundtrip");
        assert_eq!(resp.status, 200);
        assert_eq!(
            resp.body.as_ref(),
            format!("path=/ilink/bot/getupdates?x=1 xtest=hello body=ping").as_bytes()
        );
    }

    #[tokio::test]
    async fn timeout_maps_to_neterror_timeout() {
        let addr = spawn_echo_server(true).await;
        let t = transport();
        let err = t
            .request(
                http::Method::GET,
                &format!("http://{addr}/slow"),
                &[],
                None,
                std::time::Duration::from_millis(200),
            None,
            )
            .await
            .expect_err("must time out");
        assert!(matches!(err, NetError::Timeout), "got: {err:?}");
    }

    #[tokio::test]
    async fn bad_scheme_maps_to_badurl() {
        let t = transport();
        let err = t
            .request(
                http::Method::GET,
                "ftp://example.invalid/x",
                &[],
                None,
                std::time::Duration::from_secs(1),
                None,
            )
            .await
            .expect_err("bad scheme");
        assert!(matches!(err, NetError::BadUrl(_)), "got: {err:?}");
    }

    /// Server that sends response headers but never finishes the body.
    async fn spawn_stalled_body_server() -> std::net::SocketAddr {
        /// A body whose frames never arrive (headers only, then stall).
        struct Stalled;
        impl hyper::body::Body for Stalled {
            type Data = bytes::Bytes;
            type Error = hyper::Error;
            fn poll_frame(
                self: std::pin::Pin<&mut Self>,
                _: &mut std::task::Context<'_>,
            ) -> std::task::Poll<
                Option<Result<hyper::body::Frame<Self::Data>, Self::Error>>,
            > {
                std::task::Poll::Pending
            }
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (stream, _) = match listener.accept().await {
                    Ok(x) => x,
                    Err(_) => return,
                };
                tokio::spawn(async move {
                    let svc = service_fn(
                       |_req| async move { Ok::<_, hyper::Error>(http::Response::new(Stalled)) },
                    );
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), svc)
                        .await;
                });
            }
        });
        addr
    }

    #[tokio::test]
    async fn body_read_gets_the_request_deadline() {
        // A stalled body must hit the client deadline, not hang forever.
        let addr = spawn_stalled_body_server().await;
        let t = transport();
        let started = std::time::Instant::now();
        // Test-level guard so a regression fails the test instead of hanging it.
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            t.request(
                http::Method::GET,
                &format!("http://{addr}/stall"),
                &[],
                None,
                std::time::Duration::from_millis(300),
                None,
            ),
        )
        .await
        .expect("body read hung far past its deadline");
        let err = outcome.expect_err("stalled body must time out");
        assert!(matches!(err, NetError::Timeout), "got: {err:?}");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(3),
            "body deadline must be the request deadline"
        );
    }

    #[tokio::test]
    async fn content_length_over_cap_is_rejected_before_body() {
        // Echo server: a sized Full body ⇒ Content-Length is set on the
        // response, so the pre-read cap check fires without buffering.
        let addr = spawn_echo_server(false).await;
        let t = transport();
        let started = std::time::Instant::now();
        let err = t
            .request(
                http::Method::POST,
                &format!("http://{addr}/big"),
                &[],
                Some(bytes::Bytes::from(vec![b'a'; 4096])),
                std::time::Duration::from_secs(5),
                Some(1024),
            )
            .await
            .expect_err("4096-byte echo over a 1024 cap must be rejected");
        assert!(
            matches!(err, NetError::BodyTooLarge(n) if n > 1024),
            "got: {err:?}"
        );
        assert!(
            started.elapsed() < std::time::Duration::from_millis(500),
            "cap must reject without waiting on the body stream"
        );
        // Same request with a sufficient cap succeeds.
        let ok = t
            .request(
                http::Method::POST,
                &format!("http://{addr}/big"),
                &[],
                Some(bytes::Bytes::from(vec![b'a'; 4096])),
                std::time::Duration::from_secs(5),
                Some(8192),
            )
            .await
            .expect("cap high enough");
        assert_eq!(ok.status, 200);
    }

    /// Live iLink probe (needs internet). Run: `cargo test -- --ignored`
    #[tokio::test]
    #[ignore]
    async fn live_get_bot_qrcode_ret0() {
        let t = transport();
        let base = crate::net::headers::IlinkHeaders {
            base_url: "https://ilinkai.weixin.qq.com".into(),
            token: None,
            channel_version: crate::net::headers::CHANNEL_VERSION.into(),
        };
        let req = crate::net::headers::build(&base, "/ilink/bot/get_bot_qrcode", Some("bot_type=3"));
        let (parts, body) = req.into_parts();
        let hdrs: Vec<(String, String)> = parts
            .headers
            .iter()
            .map(|(k, v)| {
                (
                    k.as_str().to_string(),
                    String::from_utf8_lossy(v.as_bytes()).into_owned(),
                )
            })
            .collect();
        let resp = t
            .request(
                parts.method,
                &parts.uri.to_string(),
                &hdrs,
                Some(body),
                std::time::Duration::from_secs(30),
            None,
            )
            .await
            .expect("live request");
        let val: serde_json::Value = serde_json::from_slice(&resp.body).expect("json body");
        println!("status {}", resp.status);
        println!("ret {}", val.get("ret").unwrap_or(&serde_json::Value::Null));
        println!(
            "qrcode_img_content {}",
            val.get("qrcode_img_content").and_then(|v| v.as_str()).unwrap_or("<none>")
        );
        assert_eq!(resp.status, 200);
        assert_eq!(val.get("ret").and_then(|r| r.as_i64()), Some(0));
        assert!(val.get("qrcode").and_then(|q| q.as_str()).is_some());
    }
}
