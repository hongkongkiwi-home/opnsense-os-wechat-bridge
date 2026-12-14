//! Scripted fake transport shared by ilink unit tests: responses come off a
//! queue, every request is recorded for assertions. No TLS, no network.

use std::collections::VecDeque;
use std::sync::Mutex;

use bytes::Bytes;
use futures_util::future::BoxFuture;

use crate::net::client::{HttpResponse, NetError, Transport};

/// One recorded request.
#[derive(Debug, Clone)]
pub struct RecordedRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

impl RecordedRequest {
    /// Parsed JSON body (empty object when there is no body / bad JSON).
    pub fn body_json(&self) -> serde_json::Value {
        serde_json::from_slice(self.body.as_deref().unwrap_or(&[])).unwrap_or_default()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Scripted outcome per request.
#[derive(Debug, Clone)]
pub enum Scripted {
    Resp(HttpResponse),
    /// Transport-level timeout (the send path must NOT retry these).
    Timeout,
    Io(String),
}

/// Block on a future using a current-thread tokio runtime (tests run without
/// an ambient runtime; `enable_all` covers the timer used by sleep()).
pub fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime")
        .block_on(fut)
}

pub struct FakeTransport {
    script: Mutex<VecDeque<Scripted>>,
    requests: Mutex<Vec<RecordedRequest>>,
}

impl FakeTransport {
    pub fn new(script: Vec<Scripted>) -> Self {
        Self {
            script: Mutex::new(script.into()),
            requests: Mutex::new(Vec::new()),
        }
    }

    /// Append one JSON response (`Content-Type: application/json`).
    pub fn push_json(&self, status: u16, value: &serde_json::Value) {
        self.push(Scripted::Resp(HttpResponse {
            status,
            headers: vec![("content-type".into(), "application/json".into())],
            body: Bytes::from(value.to_string()),
        }));
    }

    /// Append an HTTP 200 JSON response.
    pub fn push_ok(&self, value: &serde_json::Value) {
        self.push_json(200, value);
    }

    /// Append a response carrying extra headers (CDN x-encrypted-param etc.).
    pub fn push_response(&self, status: u16, headers: Vec<(String, String)>, body: &[u8]) {
        self.push(Scripted::Resp(HttpResponse {
            status,
            headers,
            body: Bytes::copy_from_slice(body),
        }));
    }

    pub fn push(&self, scripted: Scripted) {
        self.script.lock().unwrap().push_back(scripted);
    }

    pub fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    pub fn request(&self, n: usize) -> RecordedRequest {
        self.requests.lock().unwrap()[n].clone()
    }

    pub fn last_request(&self) -> RecordedRequest {
        self.requests.lock().unwrap().last().expect("no requests").clone()
    }
}

impl Transport for FakeTransport {
    fn request(
        &self,
        method: http::Method,
        url: &str,
        headers: &[(String, String)],
        body: Option<Bytes>,
        _timeout: std::time::Duration,
    ) -> BoxFuture<'_, Result<HttpResponse, NetError>> {
        self.requests.lock().unwrap().push(RecordedRequest {
            method: method.to_string(),
            url: url.to_string(),
            headers: headers.to_vec(),
            body: body.as_deref().map(<[u8]>::to_vec),
        });
        let next = self
            .script
            .lock()
            .unwrap()
            .pop_front()
            .expect("FakeTransport script exhausted — add a scripted response");
        Box::pin(async move {
            match next {
                Scripted::Resp(r) => Ok(r),
                Scripted::Timeout => Err(NetError::Timeout),
                Scripted::Io(msg) => Err(NetError::Io(std::io::Error::other(msg))),
            }
        })
    }
}
