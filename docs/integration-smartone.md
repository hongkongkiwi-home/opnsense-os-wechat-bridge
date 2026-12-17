# Integrating opnsense-os-smartone-aon (SMS → WeChat fan-out)

How the sibling daemon `smartone-aon-daemon`
(`/Users/andy/Development/hongkongkiwi-opnsense/opnsense-os-smartonebridge`) talks to
this bridge. It already has the right seam: `daemon/src/bridge.rs` there
defines `Bridge::Sibling` — chat-bridge plugins auto-detected in
`/conf/config.xml` (`config.rs::detect_siblings`) — next to the manual WAHA
backend. This bridge is designed to be discovered the same way.

## Discovery

The MVC model exposes the exact sibling-detectable shape:

```
//OPNsense/WechatBridge/general/{enabled, listen_address, listen_port, data_dir}
```

— the same fields smartone's walker reads from os-whatsapp-bridge. No extra
endpoint needed.

## Credentials

`smartone-aon-daemon` runs as root on the same router; it reads the API token
straight from `<data_dir>/api-token` (`/var/db/wechat-bridge/api-token`,
mode 0600, written by this daemon on first run). No shared secret
distribution.

## Contract (the only calls smartone needs)

| Call | Purpose |
|---|---|
| `GET /api/v1/status` | `check()`: `logged_in == true` → healthy. |
| `POST /api/v1/send {"to": "<contact name or user_id>", "text": "<formatted SMS>"}` | Forward one SMS. Success: `{"ok":true,"message_id","delivery_stage":"direct"\|"accepted_unconfirmed"}`. Buffered (contact hit the 10-limit): HTTP 200 `{"ok":true,"buffered":true,...}` — smartone should log it, not retry. Blocked with `allow_buffer=false`: HTTP 400. |
| `GET /api/v1/contacts` | Target picker for the GUI (names + `can_proactive`). |
| `POST /api/v1/pull {"to": …}` | Optional GUI button: flush buffered messages. |

All calls need `Authorization: Bearer <token from /var/db/wechat-bridge/api-token>`.

## SMS-burst caveat (document this in the smartone GUI)

The 10-consecutive-message iLink limit is **per WeChat contact**. A burst of
more than 10 SMS to one contact with no reply gets buffered by this bridge and
flushes when the user replies (auto-flush), via the GUI pull button, or via
`POST /api/v1/pull`. Text is reused from smartone's existing
`message_template`.

## Reference client (smartone side; mirrors `SiblingClient`)

For that repo, not this one:

```rust
pub struct WechatClient { agent: ureq::Agent, base_url: String, token: String }
impl WechatClient {
    pub fn detect(config_path: &str) -> Option<Self> {
        // read //OPNsense/WechatBridge/general from config.xml; token from <data_dir>/api-token
    }
    pub fn check(&self) -> Result<String, String> { /* GET /api/v1/status -> logged_in */ }
    pub fn send_text(&self, to: &str, text: &str) -> Result<Option<String>, String> {
        // POST /api/v1/send {"to": to, "text": text} with Authorization: Bearer <token>
        // returns message_id; treats {"ok":true,"buffered":true} as Ok(None)
    }
}
```

## Fan-out modes (smartone-side config)

Extend `detect_siblings` for the wechat plugin, add `WechatClient`, config
fields (`wechat_enabled`, `wechat_target`), and a fan-out mode selector:

- **whatsapp-only** — current behaviour, wechat ignored.
- **wechat-only** — SMS goes to the WeChat target only.
- **both** — each SMS fans out to the WhatsApp backend and the WeChat target;
  a WeChat failure must not fail the WhatsApp send (log and continue).

Add a `test-bridge` path that calls `check()` plus one test send, matching the
existing WhatsApp bridge test button.

Smartone-side work is tracked in that repo (after this bridge's Phase 3
milestone); the contract above is frozen by `daemon/tests/smartone_contract.rs`
on this side.
