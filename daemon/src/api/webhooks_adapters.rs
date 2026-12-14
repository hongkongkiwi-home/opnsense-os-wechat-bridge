//! Inbound webhook receiver adapters (§Task 4.2): `POST /api/webhook` and
//! `POST /api/webhook/{grafana|github|uptimekuma|bark}` (+ `?type=`),
//! converting third-party alert payloads to WeChat-friendly text with the
//! exact field picks of yuuouu's `app/webapp/webhook_parser.py`, then
//! sending through the compat send path (canonical buffering semantics,
//! multicast comma lists, preserved 找不到联系人 string). Deltas vs yuuouu
//! (documented in README.md): `to` is required (no default-contact
//! memory), and the unknown-JSON fallback pretty-prints JSON instead of a
//! Python dict repr.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use super::compat::{compat_send, send_params, CompatQuery};
use super::SharedState;

/// yuuouu `parse_webhook_payload`: explicit `schema` wins, otherwise the
/// field-shape auto-detection (grafana: alerts+status; github:
/// repository+action|ref; uptimekuma: heartbeat|monitor; bark and generic
/// always fall through to the generic parser).
pub(crate) fn parse_webhook_payload(data: &Value, schema: &str) -> String {
    let mut schema = schema.to_string();
    if schema.is_empty() {
        if has_key(data, "alerts") && has_key(data, "status") {
            schema = "grafana".into();
        } else if has_key(data, "repository") && (has_key(data, "action") || has_key(data, "ref")) {
            schema = "github".into();
        } else if has_key(data, "heartbeat") || has_key(data, "monitor") {
            schema = "uptimekuma".into();
        }
    }
    match schema.as_str() {
        "grafana" => parse_grafana(data),
        "github" => parse_github(data),
        "uptimekuma" => parse_uptimekuma(data),
        "bark" => parse_bark(data),
        _ => parse_generic(data),
    }
}

/// Python `"k" in d` — key presence regardless of value.
fn has_key(data: &Value, key: &str) -> bool {
    data.as_object().is_some_and(|o| o.contains_key(key))
}

fn get<'a>(data: &'a Value, key: &str) -> Option<&'a Value> {
    data.get(key).filter(|v| !v.is_null())
}

fn str_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn parse_grafana(data: &Value) -> String {
    let status = get(data, "status")
        .map(str_of)
        .unwrap_or_else(|| "unknown".into())
        .to_uppercase();
    let emoji = if status == "FIRING" { "🔴" } else { "✅" };
    let title = get(data, "title")
        .or_else(|| get(data, "ruleName"))
        .map(str_of)
        .unwrap_or_else(|| "Grafana Alert".into());
    let mut lines = vec![format!("## {emoji} {title}"), String::new(), format!("- 状态: {status}")];

    if let Some(message) = get(data, "message") {
        lines.push(format!("- 详情: {}", str_of(message)));
    }
    if let Some(alerts) = get(data, "alerts").and_then(|a| a.as_array()) {
        for alert in alerts.iter().take(5) {
            let name = get(alert, "labels")
                .and_then(|l| get(l, "alertname").or_else(|| get(l, "instance")))
                .map(str_of);
            let summary = get(alert, "annotations")
                .and_then(|a| get(a, "summary").or_else(|| get(a, "description")))
                .map(str_of);
            match (name, summary) {
                (Some(name), Some(summary)) => lines.push(format!("  - {name}: {summary}")),
                (Some(name), None) => lines.push(format!("  - {name}")),
                _ => {}
            }
        }
    }
    // Python `if org:` — 0 and "" are skipped.
    let org = get(data, "orgId").map(str_of).unwrap_or_default();
    if !org.is_empty() && org != "0" {
        lines.push(format!("- 组织: {org}"));
    }
    lines.join("\n")
}

fn parse_github(data: &Value) -> String {
    let repo = get(data, "repository")
        .and_then(|r| get(r, "full_name"))
        .map(str_of)
        .unwrap_or_else(|| "unknown".into());
    let sender = get(data, "sender")
        .and_then(|s| get(s, "login"))
        .map(str_of)
        .unwrap_or_else(|| "unknown".into());

    if has_key(data, "commits") {
        let ref_ = get(data, "ref")
            .map(str_of)
            .unwrap_or_default()
            .replace("refs/heads/", "");
        let commits = get(data, "commits")
            .and_then(|c| c.as_array())
            .cloned()
            .unwrap_or_default();
        let mut lines = vec![
            format!("## 📦 {repo} 推送到 {ref_}"),
            String::new(),
            format!("- 推送者: {sender}"),
        ];
        for commit in commits.iter().take(5) {
            let msg = get(commit, "message")
                .map(str_of)
                .unwrap_or_default()
                .split('\n')
                .next()
                .unwrap_or_default()
                .to_string();
            let sha: String = get(commit, "id")
                .map(str_of)
                .unwrap_or_default()
                .chars()
                .take(7)
                .collect();
            lines.push(format!("  - `{sha}` {msg}"));
        }
        if commits.len() > 5 {
            lines.push(format!("  - ... 共 {} 个提交", commits.len()));
        }
        return lines.join("\n");
    }

    let action = get(data, "action").map(str_of).unwrap_or_default();
    if has_key(data, "issue") {
        let issue = get(data, "issue").expect("checked");
        return format!(
            "## 📋 {repo} Issue #{}\n\n- {action}: {}\n- 来自: {sender}",
            get(issue, "number").map(str_of).unwrap_or_default(),
            get(issue, "title").map(str_of).unwrap_or_default(),
        );
    }
    if has_key(data, "pull_request") {
        let pr = get(data, "pull_request").expect("checked");
        return format!(
            "## 🔀 {repo} PR #{}\n\n- {action}: {}\n- 来自: {sender}",
            get(pr, "number").map(str_of).unwrap_or_default(),
            get(pr, "title").map(str_of).unwrap_or_default(),
        );
    }
    if action == "created" && has_key(data, "starred_at") {
        return format!("⭐ {sender} starred {repo}");
    }
    if has_key(data, "release") {
        let release = get(data, "release").expect("checked");
        return format!(
            "## 🚀 {repo} 发布 {}\n\n- {}\n- 来自: {sender}",
            get(release, "tag_name").map(str_of).unwrap_or_default(),
            get(release, "name").map(str_of).unwrap_or_default(),
        );
    }
    format!(
        "## 📢 GitHub: {repo} ({})\n\n- 来自: {sender}",
        if action.is_empty() { "event" } else { &action }
    )
}

fn parse_uptimekuma(data: &Value) -> String {
    let heartbeat = get(data, "heartbeat").cloned().unwrap_or(Value::Null);
    let monitor = get(data, "monitor").cloned().unwrap_or(Value::Null);
    let name = get(&monitor, "name")
        .or_else(|| get(data, "name"))
        .map(str_of)
        .unwrap_or_else(|| "未知服务".into());
    let status = get(&heartbeat, "status")
        .or_else(|| get(data, "status"))
        .and_then(|v| v.as_i64())
        .unwrap_or(-1);
    let msg = get(&heartbeat, "msg")
        .or_else(|| get(data, "msg"))
        .map(str_of)
        .unwrap_or_default();
    let (emoji, status_text) = match status {
        1 => ("✅", "恢复正常".to_string()),
        0 => ("🔴", "服务宕机".to_string()),
        other => ("⚠️", format!("状态: {other}")),
    };
    let mut lines = vec![format!("## {emoji} {name}"), String::new(), format!("- 状态: {status_text}")];
    if !msg.is_empty() {
        lines.push(format!("- 详情: {msg}"));
    }
    if let Some(ping) = get(&heartbeat, "ping") {
        lines.push(format!("- 延迟: {}ms", str_of(ping)));
    }
    lines.join("\n")
}

fn parse_bark(data: &Value) -> String {
    let title = get(data, "title").map(str_of).unwrap_or_default();
    let body = get(data, "body")
        .or_else(|| get(data, "content"))
        .or_else(|| get(data, "text"))
        .map(str_of)
        .unwrap_or_default();
    if !title.is_empty() && !body.is_empty() {
        return format!("## {title}\n\n{body}");
    }
    if !title.is_empty() {
        return title;
    }
    if !body.is_empty() {
        return body;
    }
    data.to_string()
}

fn parse_generic(data: &Value) -> String {
    for key in ["text", "content", "message", "msg", "body", "description", "summary"] {
        if let Some(v) = get(data, key)
            && let Some(val) = v.as_str()
            && !val.trim().is_empty()
        {
            let val = val.trim().to_string();
            if let Some(title) = get(data, "title").map(str_of).filter(|t| !t.is_empty()) {
                return format!("## {title}\n\n{val}");
            }
            return val;
        }
    }
    // Unknown JSON: pretty-print (truncated) — JSON, not a Python repr.
    let mut formatted = serde_json::to_string_pretty(data).unwrap_or_default();
    if formatted.chars().count() > 500 {
        let cut: String = formatted.chars().take(500).collect();
        formatted = format!("{cut}\n... (已截断)");
    }
    format!("## 📩 收到 Webhook\n\n```json\n{formatted}\n```")
}

/// `POST /api/webhook` — schema from `?type=` (auto-detect when absent).
pub async fn webhook_receive(
    State(state): State<SharedState>,
    Query(q): Query<CompatQuery>,
    bytes: axum::body::Bytes,
) -> Response {
    receive(&state, schema_from(&q, None), q, bytes).await
}

/// `POST /api/webhook/{schema}` — the path segment wins over `?type=`
/// (yuuouu: `schema = path or params["type"]`).
pub async fn webhook_receive_typed(
    State(state): State<SharedState>,
    Path(schema): Path<String>,
    Query(q): Query<CompatQuery>,
    bytes: axum::body::Bytes,
) -> Response {
    let schema = schema.trim_matches('/').to_string();
    receive(&state, schema, q, bytes).await
}

fn schema_from(q: &CompatQuery, path: Option<String>) -> String {
    path.filter(|s| !s.is_empty())
        .or_else(|| q.schema.clone())
        .unwrap_or_default()
}

async fn receive(state: &SharedState, schema: String, q: CompatQuery, bytes: axum::body::Bytes) -> Response {
    let data: Value = if bytes.is_empty() {
        json!({}) // yuuouu: `json.loads(body) if body else {}`
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"ok": false, "error": format!("invalid JSON: {e}")})),
                )
                    .into_response()
            }
        }
    };
    let text = parse_webhook_payload(&data, &schema);
    if text.is_empty() {
        return err_unparseable();
    }
    // `?markdown=` and `request_id`/`allow_buffer` ride the same merge as
    // /api/send; the webhook source tag names the schema for journal and
    // webhook-out attribution.
    let mut p = send_params(&q, None);
    if p.to.is_empty() {
        return err_no_target();
    }
    p.text = text; // the converted payload IS the message body
    p.title = String::new(); // parser output already carries its own heading
    let source = format!("webhook:{}", if schema.is_empty() { "generic" } else { &schema });
    compat_send(state, p, &source, None).await
}

fn err_unparseable() -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"ok": false, "error": "unable to parse webhook content"})),
    )
        .into_response()
}

fn err_no_target() -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({
            "ok": false,
            "error": "to is required (this bridge does not track a default contact)"
        })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::super::testutil::{
        build_engine, set_engine, spawn_app, test_state, TestClient, TEST_TOKEN,
    };
    use super::*;
    use serde_json::json;

    // ---- parser field picks (webhook_parser.py port) ----

    #[test]
    fn auto_detects_schemas_by_field_shape() {
        assert_eq!(
            parse_webhook_payload(&json!({"status":"firing","alerts":[]}), ""),
            parse_webhook_payload(&json!({"status":"firing","alerts":[]}), "grafana")
        );
        assert_eq!(
            parse_webhook_payload(&json!({"repository":{"full_name":"r"},"action":"opened"}), ""),
            parse_webhook_payload(&json!({"repository":{"full_name":"r"},"action":"opened"}), "github")
        );
        assert_eq!(
            parse_webhook_payload(&json!({"heartbeat":{"status":1},"monitor":{"name":"x"}}), ""),
            parse_webhook_payload(&json!({"heartbeat":{"status":1},"monitor":{"name":"x"}}), "uptimekuma")
        );
    }

    #[test]
    fn grafana_firing_alert_block() {
        let text = parse_webhook_payload(
            &json!({
                "status": "firing",
                "title": "HighCPU",
                "message": "cpu > 90",
                "orgId": 1,
                "alerts": [
                    {"labels": {"alertname": "HighCPU", "instance": "web-1"},
                     "annotations": {"summary": "cpu at 95%"}},
                    {"labels": {}, "annotations": {}},
                ],
            }),
            "grafana",
        );
        assert!(text.starts_with("## 🔴 HighCPU"), "{text}");
        assert!(text.contains("- 状态: FIRING"));
        assert!(text.contains("- 详情: cpu > 90"));
        assert!(text.contains("  - HighCPU: cpu at 95%"));
        assert!(text.contains("- 组织: 1"));
    }

    #[test]
    fn github_push_lists_commits() {
        let text = parse_webhook_payload(
            &json!({
                "repository": {"full_name": "demo/repo"},
                "sender": {"login": "yuu"},
                "ref": "refs/heads/main",
                "commits": [{"id": "abcdef123456", "message": "fix: hello"}],
            }),
            "github",
        );
        assert!(text.contains("demo/repo 推送到 main"), "{text}");
        assert!(text.contains("- 推送者: yuu"));
        assert!(text.contains("`abcdef1` fix: hello"), "{text}");
    }

    #[test]
    fn github_issue_pr_release_star_shapes() {
        let issue = parse_webhook_payload(
            &json!({"repository": {"full_name": "r"}, "sender": {"login": "s"},
                    "action": "opened", "issue": {"number": 7, "title": "bug"}}),
            "github",
        );
        assert!(issue.contains("## 📋 r Issue #7"));
        assert!(issue.contains("- opened: bug"));
        let pr = parse_webhook_payload(
            &json!({"repository": {"full_name": "r"}, "sender": {"login": "s"},
                    "action": "opened", "pull_request": {"number": 2, "title": "feat"}}),
            "github",
        );
        assert!(pr.contains("## 🔀 r PR #2"));
        let star = parse_webhook_payload(
            &json!({"repository": {"full_name": "r"}, "sender": {"login": "s"},
                    "action": "created", "starred_at": "t"}),
            "github",
        );
        assert_eq!(star, "⭐ s starred r");
        let release = parse_webhook_payload(
            &json!({"repository": {"full_name": "r"}, "sender": {"login": "s"},
                    "release": {"tag_name": "v1", "name": "First"}}),
            "github",
        );
        assert!(release.contains("## 🚀 r 发布 v1"));
        assert!(release.contains("- First"));
    }

    #[test]
    fn uptimekuma_up_down_and_unknown() {
        let up = parse_webhook_payload(
            &json!({"heartbeat": {"status": 1, "msg": "ok", "ping": 42}, "monitor": {"name": "API"}}),
            "uptimekuma",
        );
        assert!(up.starts_with("## ✅ API"));
        assert!(up.contains("- 状态: 恢复正常"));
        assert!(up.contains("- 延迟: 42ms"));
        let down = parse_webhook_payload(
            &json!({"heartbeat": {"status": 0, "msg": "timeout"}, "monitor": {"name": "API"}}),
            "uptimekuma",
        );
        assert!(down.contains("## 🔴 API"));
        assert!(down.contains("- 状态: 服务宕机"));
        assert!(down.contains("- 详情: timeout"));
        let weird = parse_webhook_payload(
            &json!({"heartbeat": {"status": 7}, "monitor": {}}),
            "uptimekuma",
        );
        assert!(weird.contains("- 状态: 状态: 7"));
    }

    #[test]
    fn bark_title_body_aliases() {
        assert_eq!(
            parse_webhook_payload(&json!({"title": "t", "body": "b"}), "bark"),
            "## t\n\nb"
        );
        assert_eq!(
            parse_webhook_payload(&json!({"title": "t", "content": "c"}), "bark"),
            "## t\n\nc"
        );
        assert_eq!(parse_webhook_payload(&json!({"title": "t"}), "bark"), "t");
        assert_eq!(parse_webhook_payload(&json!({"body": "b"}), "bark"), "b");
    }

    #[test]
    fn generic_picks_first_known_field_and_title() {
        assert_eq!(
            parse_webhook_payload(&json!({"title": "下载完成", "message": "文件已就绪"}), ""),
            "## 下载完成\n\n文件已就绪"
        );
        assert_eq!(parse_webhook_payload(&json!({"text": "plain"}), ""), "plain");
    }

    #[test]
    fn unknown_json_falls_back_to_pretty_print_truncated() {
        let data = json!({"alpha": "a", "nested": {"x": [1, 2, 3]}});
        let text = parse_webhook_payload(&data, "");
        assert!(text.starts_with("## 📩 收到 Webhook\n\n```json"));
        assert!(text.contains("\"nested\""));
        let big = json!({"blob": "x".repeat(600)});
        let text = parse_webhook_payload(&big, "");
        assert!(text.contains("... (已截断)"));
    }

    // ---- endpoint behavior ----

    async fn app_with_contact() -> (
        SharedState,
        std::path::PathBuf,
        std::sync::Arc<crate::ilink::testutil::FakeTransport>,
        TestClient,
    ) {
        let (state, dir, fake) = test_state("");
        let engine = build_engine(&state, "user-9");
        set_engine(&state, engine.clone());
        engine
            .contacts
            .on_inbound("user-1", Some("Alice"), None, Some("ctx-tok"))
            .expect("seed contact");
        let addr = spawn_app(state.clone()).await;
        (state, dir, fake, TestClient::new(addr))
    }

    #[tokio::test]
    async fn typed_route_sends_converted_text() {
        let (_state, dir, fake, client) = app_with_contact().await;
        fake.push_json(200, &json!({"ret":0,"message_id": 11}));
        let r = client
            .post_json(
                "/api/webhook/grafana?to=Alice",
                Some(TEST_TOKEN),
                json!({"status": "firing", "title": "HighCPU",
                       "alerts": [{"labels": {"alertname": "HighCPU"},
                                   "annotations": {"summary": "cpu at 95%"}}]}),
            )
            .await;
        assert_eq!(r.status, 200);
        let b = r.json();
        assert_eq!(b["ok"], true);
        assert_eq!(b["message_id"], 11);
        // The converted text reached the canonical send path.
        let body = fake.last_request().body_json();
        let sent = body["msg"]["item_list"][0]["text_item"]["text"]
            .as_str()
            .expect("sent text")
            .to_string();
        assert!(sent.contains("## 🔴 HighCPU"), "{sent}");
        assert!(sent.contains("- 状态: FIRING"));
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn generic_route_with_type_param() {
        let (_state, dir, fake, client) = app_with_contact().await;
        fake.push_json(200, &json!({"ret":0,"message_id": 12}));
        let r = client
            .post_json(
                &format!("/api/webhook?type=bark&to=Alice&token={TEST_TOKEN}"),
                None,
                json!({"title": "下载完成", "body": "文件已就绪"}),
            )
            .await;
        assert_eq!(r.status, 200);
        assert_eq!(r.json()["ok"], true);
        let body = fake.last_request().body_json();
        let sent = body["msg"]["item_list"][0]["text_item"]["text"]
            .as_str()
            .expect("sent text");
        assert_eq!(sent, "## 下载完成\n\n文件已就绪");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn unknown_json_goes_out_as_fallback_text() {
        let (_state, dir, fake, client) = app_with_contact().await;
        fake.push_json(200, &json!({"ret":0,"message_id": 13}));
        let r = client
            .post_json(
                "/api/webhook?to=Alice",
                Some(TEST_TOKEN),
                json!({"alpha": "a", "nested": {"x": [1, 2, 3]}}),
            )
            .await;
        assert_eq!(r.status, 200);
        let body = fake.last_request().body_json();
        let sent = body["msg"]["item_list"][0]["text_item"]["text"]
            .as_str()
            .expect("sent text");
        assert!(sent.contains("收到 Webhook"), "{sent}");
        assert!(sent.contains("\"nested\""));
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn missing_to_and_bad_json_error() {
        let (_state, dir, _fake, client) = app_with_contact().await;
        let r = client
            .post_json("/api/webhook", Some(TEST_TOKEN), json!({"title": "t", "message": "m"}))
            .await;
        assert_eq!(r.status, 400);
        assert!(r.json()["error"].as_str().unwrap_or("").contains("to is required"));
        let r = client
            .send(
                http::Method::POST,
                "/api/webhook",
                super::super::testutil::auth_headers(Some(TEST_TOKEN)),
                Some(bytes::Bytes::from_static(b"{nope")),
            )
            .await;
        assert_eq!(r.status, 400);
        assert!(r.json()["error"].as_str().unwrap_or("").contains("invalid JSON"));
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn webhook_buffers_through_the_canonical_gate() {
        let (state, dir, _fake, client) = app_with_contact().await;
        let engine = state.engine().expect("engine");
        engine
            .contacts
            .record_sends("user-1", crate::store::contacts::DeliveryStatus::Normal, 10)
            .expect("counter");
        let r = client
            .post_json(
                "/api/webhook/bark?to=Alice",
                Some(TEST_TOKEN),
                json!({"title": "t", "body": "b"}),
            )
            .await;
        assert_eq!(r.status, 200, "buffered webhook sends stay HTTP 200");
        let b = r.json();
        assert_eq!(b["buffered"], true);
        assert_eq!(b["delivery_stage"], "buffered");
        std::fs::remove_dir_all(dir).ok();
    }
}
