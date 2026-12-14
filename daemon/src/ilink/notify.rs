//! Poll lifecycle notifications (§Protocol, corespeed protocol.md:246-249,
//! openclaw api.ts:662-687, yuuouu ilink.py:565-582): `notifystart` when the
//! poller starts and `notifystop` when it stops — `base_info`-only bodies.
//! Failures are NOT fatal (best-effort signal to the backend).

use std::time::Duration;

use serde_json::json;

use crate::ilink::errors::IlinkError;
use crate::ilink::types::BaseInfo;
use crate::net::client::Transport;
use crate::net::headers::{build_with_body, IlinkHeaders};

const NOTIFY_TIMEOUT: Duration = Duration::from_secs(10);

/// `POST /ilink/bot/msg/notifystart` (`start = true`) or
/// `POST /ilink/bot/msg/notifystop`. Callers log-and-ignore failures.
pub async fn lifecycle_notify(
    t: &dyn Transport,
    headers: &IlinkHeaders,
    start: bool,
) -> Result<(), IlinkError> {
    let path = if start {
        "/ilink/bot/msg/notifystart"
    } else {
        "/ilink/bot/msg/notifystop"
    };
    let body = json!({"base_info": BaseInfo::new()});
    let http = build_with_body(headers, path, None, &body);
    let resp = super::send(t, http, NOTIFY_TIMEOUT).await?;
    // Tolerant parse (§Protocol error matrix): ret/errcode/code all checked.
    let v: serde_json::Value =
        serde_json::from_slice(&resp.body).map_err(IlinkError::Json)?;
    let ret = v
        .get("ret")
        .and_then(|r| r.as_i64())
        .or_else(|| v.get("errcode").and_then(|r| r.as_i64()))
        .or_else(|| v.get("code").and_then(|r| r.as_i64()))
        .unwrap_or(0);
    if ret != 0 {
        return Err(IlinkError::Upstream {
            code: ret,
            errmsg: v
                .get("errmsg")
                .and_then(|e| e.as_str())
                .unwrap_or("notifystart/stop rejected")
                .to_string(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ilink::testutil::FakeTransport;

    fn headers() -> IlinkHeaders {
        IlinkHeaders {
            base_url: "https://ilinkai.weixin.qq.com".into(),
            token: Some("tok".into()),
            channel_version: crate::net::headers::CHANNEL_VERSION.into(),
        }
    }

    #[tokio::test]
    async fn notifystart_posts_base_info_only() {
        let fake = FakeTransport::new(vec![]);
        fake.push_json(200, &json!({"ret": 0}));
        lifecycle_notify(&fake, &headers(), true)
            .await
            .expect("notify start");
        let req = fake.request(0);
        assert!(req.url.contains("/ilink/bot/msg/notifystart"), "{}", req.url);
        let body = req.body_json();
        assert!(body["base_info"]["channel_version"].is_string());
    }

    #[tokio::test]
    async fn notifystop_posts_the_stop_path() {
        let fake = FakeTransport::new(vec![]);
        fake.push_json(200, &json!({"ret": 0}));
        lifecycle_notify(&fake, &headers(), false)
            .await
            .expect("notify stop");
        assert!(fake.request(0).url.contains("notifystop"));
    }

    #[tokio::test]
    async fn nonzero_ret_maps_to_upstream_error() {
        let fake = FakeTransport::new(vec![]);
        fake.push_json(200, &json!({"ret": -1, "errmsg": "no"}));
        let err = lifecycle_notify(&fake, &headers(), true)
            .await
            .expect_err("ret -1");
        assert!(matches!(err, IlinkError::Upstream { code: -1, .. }));
    }
}
