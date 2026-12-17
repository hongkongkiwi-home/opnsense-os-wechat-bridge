# Implementation Plan — os-wechat-bridge (Rust iLink bridge daemon for OPNsense)

**Goal.** Build `wechatbridge-daemon`, a single pure-Rust binary that owns a WeChat **iLink Bot API**
session (QR login) on the OPNsense router — always on — and exposes it to other applications through:

1. **Canonical REST + SSE + signed webhook API** (`/api/v1/*`) — the interface consumed first by the
   sibling **opnsense-os-smartone-aon** daemon: SMS received on SmarTone add-on numbers is forwarded
   as WeChat messages (see §Primary integration). This is the reason the bridge exists.
2. **WeChat-Bridge compatible routes** (`/api/send`, `/api/push`, `/api/send_image`, `/api/status`, …)
   so existing yuuouu/WeChat-Bridge integrations (iStoreOS, Qinglong, luci-app-wechatpush, Grafana
   webhook configs, n8n flows) work by swapping base URL + token.
3. **iLink facade** (`/ilink/bot/*`) — *optional later phase*: the bridge acts as an iLink-protocol-
   compatible server for LAN clients. Hermes (`WEIXIN_BASE_URL`), OpenClaw (`baseUrl` in the account
   file), wechat-acp and any iLink SDK can consume the router-hosted session instead of doing their
   own QR login and polling.

Plus the full OPNsense plugin packaging (`os-wechat-bridge`): MVC settings page, QR login in the GUI,
service controls, syslog, dashboard widget, and the house build/deploy/pkg/release scripts.

**Non-goals** (upstream iLink limitations — do not implement, return clear errors instead):
- Outbound voice messages (iLink silently drops them; verified by muse bridge + multiple SDKs).
- Group chats (iLink bot API is DM-only), contact enumeration, moments, main-account access.
- Outbound quote/reference replies (sendmessage has no ref field upstream; inbound quotes ARE supported).
- On-router SILK→WAV transcoding and voice transcription (iLink delivers a transcript; consumers transcode).

**Why the router**: single always-on session owner; messages journaled while downstream apps are
offline (cursor-based replay); push gateway for every LAN device; no per-app QR logins.

## Architecture

```
                        ┌──────────────────────────────────────────────────────┐
                        │ OPNsense router — wechatbridge-daemon (Rust/tokio)   │
 Tencent iLink          │                                                      │
 ilinkai.weixin.qq.com  │  poller ──► journal (inbound.jsonl, raw msg Values)  │
 ◄──────long poll───────┤    │          │                                      │
 ◄──────sendmessage─────┤    │          ├─► SSE broadcast (/api/v1/events)     │
 ◄──────typing/upload───┤    │          ├─► signed webhook dispatch (HMAC+retry) │
                        │    │          └─► contacts + context tokens       │
                        │  outbound serializer ── delivery state machine      │
                        │   (10-limit, buffering, /pull, idempotency)         │
                        │                                                      │
                        │  axum HTTP API                                       │
                        │   /api/v1/*   canonical REST+SSE  ◄── smartone-aon   │
                        │   /api/*      WeChat-Bridge compatible               │
                        │   /ilink/*    iLink facade (optional, Phase 6)       │
                        │   /ui/*       QR login + status page                 │
                        └──────────────────────────────────────────────────────┘
                             ▲                ▲                    ▲
                  smartone-aon-daemon   n8n / scripts     OPNsense GUI (MVC)
                  (SMS→WeChat, primary  (REST/webhook)    (configd → ctl.sh → REST)
                   API consumer)
```

Layering (all in one crate, `daemon/`):

| Module | Responsibility |
|---|---|
| `ilink/` | iLink protocol client: headers, QR login, long-poll, send, typing, media AES/CDN. `Transport` trait so unit tests run against a fake server without TLS. |
| `store/` | Durable state in `data_dir`: `session.json`, `contacts.json`, `inbound.jsonl` (journal), `pending.jsonl`, `cursor.json`, `api-token`, `apps.json`. Atomic writes (tmp+rename), capped JSONL rotation (flash-friendly, no SQLite). |
| `engine/` | Per-account engine: poll loop, inbound fan-out, outbound serializer (single-flight per contact), delivery state machine (10-message limit, buffering, pull, idempotency), keepalive-free expiry handling driven by upstream responses. |
| `api/` | axum router: auth middleware (token + CIDR), `/api/v1`, compat routes, facade, webui. |
| `mcp/` | MCP server for downstream agents (Phase 3b): hand-rolled JSON-RPC on the same axum stack, `/mcp` Streamable HTTP (stateless), token + CIDR auth, preset/explicit tool permissions. |
| `webhook.rs` | HMAC-SHA256-signed dispatch, bounded retries with backoff, event types. |
| `webui.rs` | Embedded single-file HTML (QR display, status, recent log). Zero CDN deps (house rule). |

**Tech stack** (pinned; **all pure Rust — no C deps**, mandatory for the lld-sysroot cross-compile):

- Runtime: `tokio 1` (rt-multi-thread, macros, signal, sync, time, net, io-util, rt) · `tokio-stream 0.1` (sync) · `axum 0.8` (json, query, multipart) · `futures-util 0.3`.
- **HTTP client: `hyper 1` (client, http1) + `hyper-util 0.1` (tokio) + `http-body-util 0.1` + `http 1` + `bytes 1`.** NOT reqwest — its rustls features hard-link `ring`/aws-lc-rs (C), which spike-provably fails cross-compilation.
- **TLS: `rustls 0.23` (default-features=false, std/tls12/logging) + `tokio-rustls 0.26` (tls12) + `rustls-rustcrypto 0.1.0-pre.0` + `webpki-roots 0.26`.** ✅ Validated 2026-12-14: live handshake to `ilinkai.weixin.qq.com` (POST get_bot_qrcode returned `{"qrcode":"…","ret":0}`) **and** FreeBSD 14.4 ELF produced via the house lld-sysroot script. Caveat to carry in README: provider is RustCrypto-backed but pre-release; fallback plan documented in Task 0.3 (link FreeBSD base OpenSSL via extended sysroot, or FreeBSD-VM CI build with ring).
- Crypto/codec: `hmac 0.12` + `sha2 0.10` · `aes 0.8` + `ecb 0.1` (alloc) · `md-5 0.10` · `base64 0.22` · `qrcode 0.14` (svg) · `uuid 1` (v4) · `percent-encoding 2`.
- Data: `serde 1` + `serde_json 1`. Logging: `log 0.4` + `env_logger 0.11` (stderr → `daemon(8) -S` → syslog tag `wechatbridge`).

Release profile: `opt-level=2, lto=true, codegen-units=1, strip=true` (whatsapp-bridge profile).

## Reference implementations (how the existing projects do it)

Clone once into `reference/` (gitignored) — every task below cites these paths:

```sh
mkdir -p reference && cd reference
git clone --depth 1 https://github.com/yuuouu/WeChat-Bridge.git yuuouu
git clone --depth 1 https://github.com/gfydfhcf/wechat-ilink-muse-bridge.git muse
git clone --depth 1 https://github.com/formulahendry/wechat-acp.git acp
git clone --depth 1 https://github.com/Tencent/openclaw-weixin.git openclaw
git clone --depth 1 --filter=blob:none --sparse https://github.com/NousResearch/hermes-official-plugins.git hermes
(cd hermes && git sparse-checkout set weixin)
# consumer-side references (Muse / agent-consumer patterns)
git clone --depth 1 https://github.com/wong2/muse-in-wechat.git muse-in-wechat
git clone --depth 1 https://github.com/yincongcyincong/MuseBot.git MuseBot
git clone --depth 1 https://github.com/lawrencewzen/wx-bot.git wx-bot
git clone --depth 1 https://github.com/samirlindskog538-web/muse-wechat-ilink-skill.git muse-skill
```

### What each reference contributes

| Repo | Take from it |
|---|---|
| **openclaw-weixin** (official plugin, TS) | Protocol ground truth: request headers (`AuthorizationType`, `X-WECHAT-UIN`, `iLink-App-Id`, `iLink-App-ClientVersion`, `SKRouteTag`), `base_info.channel_version`, QR login incl. `bot_spam_ticket`, per-account state files (`accounts/<id>.json` + `.sync.json` + `.context-tokens.json`), quote store, markdown filter, bot-spam-ticket, inbound batching, `msg/notifystart|stop`. |
| **hermes weixin plugin** (official plugin, Python) | `WEIXIN_BASE_URL`/`WEIXIN_CDN_BASE_URL` override semantics (facade entry point!), env/config precedence, `-2` circuit breaker + stale-session resend-without-context-token retry, chunking (2000/1800, 1.5 s spacing, 4 retries), typing ticket cache 600 s, DM policy (pairing/open/allowlist), home channel. |
| **wechat-acp** (TS) | iLink client in ~700 LOC: poll backoff ladder (2 s retry ×3 → 30 s; `-14` → 1 h sleep), `client_id` idempotency (`wechat-acp-<uuid>`), `TEXT_CHUNK_LIMIT=4000`, `REPLY_SEND_SPACING_MS=150`, pending-text `/acp-more` recovery pattern, media AES key encoding quirk. |
| **muse bridge** (Python, single file) | Protocol doc-of-record (`ilink.py`, 3.9k lines, heavily commented with protocol quirks): send-before-reply merge, no-retry-on-send-failure (server acked-but-dropped double-send problem), inbound dedupe by `message_id` (500-entry disk record), proactive send with cached `context_token`, media upload enum mismatch notes, Range-resume downloads, owner allowlist enforcement at poll stage, health command. |
| **yuuouu WeChat-Bridge** (Python) | The compatibility API surface (exact routes/auth/response shapes — reproduced in Phase 4), delivery protection productization (statuses, TTLs, `/pull`), webhook adapters (grafana/github/uptimekuma/bark). |
| **wx-bot** (TS, consumer-side) | A consumer's view of an iLink bridge: `delivery: "webhook" \| "pull"` modes, `alert` events (login expired / recovered) vs `message` events, reply via send. Adopted as the model for our pull-mode consumption (Task 3.4 `after_seq`) and alert events. |
| **muse-in-wechat** (TS) | How Muse is driven programmatically: Muse SDK tokens (gadgets.muse.ai), `sendMessage(message, {images, sessionId})`. Basis for the optional Muse SDK adapter (Phase 8.6). |
| **muse-wechat-ilink-skill** | Muse-hook deployment patterns: hook definition, watchdog heartbeat, bridge health checks — mapped to our webhook + `/api/v1/status` + `/api/v1/send` in the Muse consumer recipe. |
| **MuseBot** (Go) | Multi-platform LLM bot framework (Telegram/Discord/WeCom/QQ/WeChat); relevance is adapter-only — it would need its own platform adapter to consume us. Not a contract source. |

### Compatibility decisions

- **Facade mode = bridge owns the session** (not a transparent proxy). Rationale:
  - Hermes' `qr_login` and OpenClaw's `fetchQRCode` hard-code `ilinkai.weixin.qq.com`, so clients can
    never QR-login through a proxy anyway — they must be handed a token. Our facade mints per-app
    credentials (`POST /api/v1/ilink/apps`) and serves `/ilink/bot/*` from the journaled session.
  - One poller = one cursor = no multi-poller races; the daemon is the only rate-limit/10-message
    enforcement point; messages received while an app is down are replayed from the journal by cursor.
  - Inbound fidelity is guaranteed by storing **raw upstream message JSON** in the journal and
    replaying it verbatim to facade clients.
- **yuuouu routes are byte-compatible** where behavior is identical, improved where yuuouu is weak
  (webhook signatures, retries, `bot_id` in payloads — documented as additive fields).

## Primary integration — opnsense-os-smartone-aon (SMS → WeChat)

The first consumer is the sibling daemon `smartone-aon-daemon`
(`/Users/andy/Development/hongkongkiwi-opnsense/opnsense-os-smartonebridge`). It already has the right seam:
`daemon/src/bridge.rs` defines `Bridge::Sibling` — chat-bridge plugins auto-detected in
`/conf/config.xml` (`config.rs::detect_siblings`) — next to the manual WAHA backend. This bridge is
designed to be discovered the same way:

**Discovery.** Our MVC model must expose the exact sibling-detectable shape
`//OPNsense/WechatBridge/general/{enabled, listen_address, listen_port, data_dir}` — the same
fields smartone's walker reads from os-whatsapp-bridge. No extra endpoint needed.

**Credentials.** `smartone-aon-daemon` runs as root on the same router; it reads the API token
straight from `<data_dir>/api-token` (`/var/db/wechat-bridge/api-token`, 0600). No shared secret
distribution.

**Contract (the only calls smartone needs):**

| Call | Purpose |
|---|---|
| `GET /api/v1/status` | `check()`: `logged_in == true` → healthy. |
| `POST /api/v1/send {"to": "<contact name or user_id>", "text": "<formatted SMS>"}` | Forward one SMS. Success: `{"ok":true,"message_id","delivery_stage":"direct"\|"accepted_unconfirmed"}`. Buffered (contact hit the 10-limit): HTTP 200 `{"ok":true,"buffered":true,...}` — smartone should log it, not retry. Blocked with `allow_buffer=false`: HTTP 400. |
| `GET /api/v1/contacts` | Target picker for the GUI (names + `can_proactive`). |
| `POST /api/v1/pull {"to": …}` | Optional GUI button: flush buffered messages. |

**SMS-burst caveat (must be documented in the smartone GUI):** the 10-consecutive-message iLink
limit is per WeChat contact. A burst of >10 SMS to one contact with no reply gets buffered by this
bridge and flushes when the user replies (auto-flush) or via `/api/v1/pull`. Text is reused from
smartone's existing `message_template`.

**Reference client** (smartone style, mirrors `SiblingClient` — for that repo, not this one):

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

Smartone-side work (separate repo, after Phase 3 milestone): extend `detect_siblings` for the
wechat plugin, add `WechatClient`, config fields (`wechat_enabled`, `wechat_target`, fan-out mode:
whatsapp-only / wechat-only / both), and a `test-bridge` path that calls `check()` + a test send.

## Consumer recipes (Muse and other AI-assistant hooks)

Three supported consumption patterns; all run over the canonical API — no special endpoints:

1. **Muse hook** (replaces deploying the gfydfhcf Python bridge + its skill): Muse's hook subscribes
   to the **webhook** (`message.received` carries `from_user`, `text`, `reference`, `media.path`);
   the hook replies with `POST /api/v1/send {"to": from_user, "text": …}`; the watchdog polls
   `GET /api/v1/status` (`logged_in`, `last_poll_at`); proactive pushes are plain sends (the bridge
   owns context tokens). Rapid-message merge, typing indicators, 10-limit buffering and
   `session.expired` alerts are the bridge's job — exactly what the muse bridge productized.
2. **Pull consumer** (wx-bot-style agents that can't hold SSE): `GET /api/v1/messages?after_seq=<N>`
   returns journal entries past a cursor (consumer owns the cursor, ack-free at-least-once); reply
   via `/api/v1/send`; bridge anomalies arrive as webhook/SSE `alert`-class events
   (`session.expired`, `login`, `logout`, `delivery.buffered`).
3. **yuuouu async-reply** (existing integrations): webhook POST → process → `POST /api/send`
   (compat route) with `to = from_user`.

Guides land in `docs/consumers.md` (Task 4.5) with copy-paste `curl` and hook-definition templates
adapted from `reference/muse-skill/references/hook-definition.json`.



## iLink protocol reference (verified across openclaw / hermes / muse / acp)

Paths are relative to `reference/`. Fact sources: `openclaw/src/api/api.ts`,
`openclaw/src/auth/login-qr.ts`, `hermes/weixin/adapter.py`, `muse/ilink.py`,
`acp/src/weixin/{api,send,media}.ts`.

### Endpoints & transport

| Purpose | Call |
|---|---|
| API base | `https://ilinkai.weixin.qq.com` (default); QR confirm may return `baseurl` → switch base. |
| CDN base | `https://novac2c.cdn.weixin.qq.com/c2c` |
| QR fetch | `GET ilink/bot/get_bot_qrcode?bot_type=3` (hermes/muse style; openclaw POSTs `{local_token_list:[…], bot_spam_ticket?}` only for bind-to-other-owner — not needed for self-bind) |
| QR poll | `GET ilink/bot/get_qrcode_status?qrcode=<id>[&verify_code=<pin>]` (35 s long poll) |
| Long poll | `POST ilink/bot/getupdates` |
| Send | `POST ilink/bot/sendmessage` |
| Typing cfg | `POST ilink/bot/getconfig` |
| Typing send | `POST ilink/bot/sendtyping` |
| Media upload URL | `POST ilink/bot/getuploadurl` |
| Notify | `POST ilink/bot/msg/notifystart` / `msg/notifystop` (openclaw only; {base_info} → {ret,errmsg}) |
| CDN upload | `POST {upload_full_url}` or `{cdn}/upload?encrypted_query_param=…&filekey=…` — **POST not PUT**, body = AES ciphertext, `Content-Type: application/octet-stream`, 120 s timeout |
| CDN download | `GET {media.full_url}` or `{cdn}/download?encrypted_query_param=<urlencoded>` |

### Headers (every request)

```
Content-Type: application/json                  (POST)
AuthorizationType: ilink_bot_token              (POST)
Authorization: Bearer <bot_token>               (POST; omit pre-login)
X-WECHAT-UIN: base64(decimal_string(random_u32_be))   ← NEW value per request, never persisted
iLink-App-Id: bot                               (we use hermes parity)
iLink-App-ClientVersion: 131584                 (2<<16|2<<8|0 = "2.2.0"; keep configurable)
```
GETs carry only `iLink-App-Id`, `iLink-App-ClientVersion` (+optional `SKRouteTag`/`_cradle_hostname=g<tag>`, openclaw-only features — accepted, optional).

`base_info` on every POST body: `{"channel_version": "2.2.0"}` (+optional `bot_agent`, openclaw-only).

```rust
// net/headers.rs
pub fn x_wechat_uin() -> String {
    let v = rand_u32(); // std RandomState trick or getrandom via uuid dep chain — keep a small local PRNG seeded from /dev/urandom
    base64_std(v.to_string().as_bytes())
}
```

### QR login state machine

Statuses returned by `get_qrcode_status` (exact spellings): `wait`, `scaned` (sic, one 'n'),
`scaned_but_redirect`, `need_verifycode`, `confirmed_but_need_verifycode`, `verify_code_blocked`,
`binded_redirect` (= already bound — success, reuse existing creds), `confirmed`, `expired`.

- `scaned_but_redirect` → response `redirect_host` → switch poll base to `https://<redirect_host>`.
- `need_verifycode` → surface to UI; resubmit with `&verify_code=<6-digit>`; `verify_code_blocked` → clear + fresh QR.
- `expired` → re-fetch QR, max 3 refreshes, keep original deadline (muse behavior).
- `confirmed` → response carries `bot_token`, `ilink_bot_id`, `ilink_user_id`, `baseurl`.
  Persist session; subsequent polls use `baseurl`.
- QR render: `qrcode_img_content` is a `https://liteapp.weixin.qq.com/q/…` URL — render it as a QR
  image ourselves (qrcode crate → SVG) for the GUI.

`bot_spam_ticket` (openclaw-only, real-name verify for binding the bot to *someone else*):
`https://weixin110.qq.com/security/acct/botrealnameverifycgi` with `step=get_auth_url` /
`step=query_auth_result&bot_spam_ticket=<32hex>`. Phase 8 optional.

### getupdates

Request `{"get_updates_buf": "<opaque>", "base_info": {…}}` (empty string first time).
Response `{ret?, errcode?, code?, errmsg?, msgs?, get_updates_buf?, longpolling_timeout_ms?}`:

- **Cursor rule**: only persist `get_updates_buf` when it **differs** from what you sent; an empty
  long poll echoes the same buf; client-side timeout keeps the previous buf and retries.
- Server may suggest `longpolling_timeout_ms` — adopt it for the next client timeout (default 35 s).
- **Error field varies by server**: check `ret`, `errcode`, **and** `code` (muse sees `code`, others `ret`).
- `msgs[]` fields: `seq, message_id (u64), from_user_id, to_user_id, client_id, create_time_ms,
  update_time_ms, delete_time_ms, session_id, group_id, message_type, message_state, item_list[],
  context_token, run_id`. `context_token` sits at **message top level** and is echoed verbatim outbound.
  In Rust, keep `message_id` as `u64` (serde_json parses u64 exactly; JS loses precision, we don't).
- `message_type`: 1 = user message (the only one we fan out), 2 = our own bot echo (cache for
  delivery confirmation, never fan out as inbound). `message_state`: 0 NEW / 1 GENERATING / 2 FINISH.
- Retry ladder (adopt hermes/openclaw): failure → 2 s retry; 3 consecutive → 30 s backoff;
  `-14` → session stale: emit `session.expired`, pause polling (1 h timer, then retry), require re-QR.
  `-2` + errmsg `unknown error`/`prepare failed` = stale-session variant (see send).
- Dedupe: upstream redelivers; drop by `message_id` against the journal's last-500 set (all repos do this).

### sendmessage

```json
{"msg": {"from_user_id": "", "to_user_id": "<peer>", "client_id": "wechatbridge-<uuid>",
         "message_type": 2, "message_state": 2,
         "item_list": [{"type": 1, "text_item": {"text": "…"}}],
         "context_token": "<peer token>"},
 "base_info": {"channel_version": "2.2.0"}}
```
- Omit `context_token` entirely when absent (never `null` on the wire).
- `client_id` = idempotency key; server dedupes by it — reuse across retries of the same logical send.
- **Success requires `message_id` in the response** — `ret==0` without `message_id` is a silent
  server drop → treat as `uncertain` (muse contract S5).
- **Never auto-retry an ambiguous send** (timeout/uncertain): the server may have delivered without
  acking; a retry double-sends (muse's documented incident rule).
- Enums: MessageType 0/1/2, item **TEXT=1 IMAGE=2 VOICE=3 FILE=4 VIDEO=5** (TOOL_CALL 11/12 exist but
  are not rendered upstream — do not send), MessageState 0/1/2, Typing 1 TYPING / 2 CANCEL.
- Media items carry `media: {encrypt_query_param, aes_key, encrypt_type: 1}` plus:
  IMAGE `image_item.mid_size` (ciphertext size); VIDEO `video_item.video_size`/`play_length`;
  FILE `file_item.{file_name, md5, len}` with **`len` as a STRING of the plaintext size**.
- **Outbound voice is dropped upstream** (returns success, never rendered) — expose API 400 (see plan §API).
- Stale-session fallback (hermes): on `-14`, or `-2` with errmsg `unknown error`/`prepare failed`,
  retry **once without `context_token`** (degraded proactive send) before failing.
- Text: chunk at **4000 chars** (hard), warn threshold 1800; per-chunk spacing (we default 300 ms,
  `WECHAT_SEND_SPACING_MS`); hermes uses 1.5 s between chunks, acp 150 ms.

### getconfig / sendtyping

`getconfig {ilink_user_id, context_token?, base_info}` → `{ret, errmsg, typing_ticket}` (base64).
`sendtyping {ilink_user_id, typing_ticket, status: 1|2, base_info}`.
Ticket cache per contact, TTL 600 s (hermes) / 540 s (muse); on send failure force-refresh once, else skip silently.

### Media upload pipeline (the fiddly part)

1. Generate: `aes_key` = 16 random bytes; `filekey` = 32-char lowercase hex (16 random bytes hex);
   `rawfilemd5` = hex MD5 of **plaintext**; `rawsize` = plaintext length; ciphertext = AES-128-ECB+PKCS7.
2. `getuploadurl` body (note the **different media_type enum**):
```json
{"filekey": "<32hex>", "media_type": <1|2|3|4>, "to_user_id": "<peer>",
 "rawsize": <plain bytes>, "rawfilemd5": "<hex>", "filesize": <cipher bytes>,
 "no_need_thumb": true, "aeskey": "<HEX STRING of the 16-byte key>", "base_info": {…}}
```
   `media_type` (UploadMediaType): **IMAGE=1, VIDEO=2, FILE=3, VOICE=4** — map from item types
   `{2:1, 5:2, 4:3, 3:4}` (muse does exactly this).
3. Response `{upload_param?, thumb_upload_param?, upload_full_url?}`. Prefer `upload_full_url`;
   else build `{cdn}/upload?encrypted_query_param=<urlencoded upload_param>&filekey=<urlencoded filekey>`.
4. POST ciphertext (octet-stream). **Success requires response header `x-encrypted-param`** — that is
   the download `encrypt_query_param`. 4xx aborts; 5xx retry ×3. Errors surface in `x-error-message`.
5. Outbound `aes_key` in the message item = **base64 of the hex-string bytes** (i.e. base64 of the 32
   ASCII hex chars → 44-char b64) — NOT base64 of the raw 16 bytes (all three repos warn; hermes
   comment: otherwise "images render as grey boxes").

### Media download & inbound keys

- URL: `media.full_url` if present, else `{cdn}/download?encrypted_query_param=<urlencoded>`.
- SSRF guard: allow-list hosts `novac2c.cdn.weixin.qq.com, ilinkai.weixin.qq.com, wx.qlogo.cn,
  thirdwx.qlogo.cn, res.wx.qq.com, mmbiz.qpic.cn, mmbiz.qlogo.cn` (hermes list).
- Key: `parse_aes_key` accepts **both** inbound forms — base64 → 16 raw bytes, or base64 → 32 hex
  chars → 16 bytes; images often carry `image_item.aeskey` as plain hex (prefer it over
  `media.aes_key`). Image with no key = download as-is. Decrypt = AES-128-ECB + tolerant PKCS7 unpad.
- Caps/timeouts: 100 MB max; DL timeouts image 30 s / file 60 s / voice 60 s / video 120 s.
  Range-resume (muse-style `Range: bytes=<n>-` + Content-Range parse, ≤4 attempts) — Phase 8 nice-to-have.
- Inbound extensions by item type: 2→jpg, 3→silk, 4→bin, 5→mp4; voice keeps `voice_item.text`
  (Tencent STT) alongside the .silk file.
- Limits: uploads are a single POST → cap 100 MB.


## State & persistence (no SQLite — flash-friendly JSON/JSONL)

All state lives under `data_dir` (default `/var/db/wechat-bridge`, `WECHAT_DATA_DIR`). Files, all
`0600`, written via temp-file + `rename(2)` (atomic; no fsync except `session.json` and `cursor.json`):

| File | Format | Contents |
|---|---|---|
| `api-token` | text | Auto-generated 32-hex API token (created on first run if missing/short, like whatsapp-bridge). |
| `session.json` | JSON | `{account_id, ilink_user_id, ilink_bot_id, token, base_url, cdn_base_url, created_at, last_refresh_at, last_poll_at, spam_ticket?}` — the login credential. Treat as a password. |
| `cursor.json` | JSON | `{get_updates_buf, updated_at}` — upstream poll cursor; write-behind every 5 s + on shutdown. |
| `contacts.json` | JSON | `{"<user_id>": {name, remark?, last_context_token, context_token_at, last_inbound_at, consecutive_sends, delivery_status, muted_until, pending_session_id?}}` — learned **only** from inbound messages (iLink has no contact enumeration). |
| `inbound.jsonl` (+ `.1` rotated) | JSONL, size-capped | One line per inbound message: `{seq, ts, raw: <verbatim upstream msg Value>, parsed: {from, from_name, type, text?, media?, quote?}}`. Powers SSE `Last-Event-ID` replay, facade `getupdates` cursors, `/api/v1/messages`, dedupe. Cap: 5 MB ×2 (rotate). |
| `pending.jsonl` | JSONL | Buffered outbound: `{id, to, kind, payload, source, state: pending\|pulled\|uncertain\|discarded, blocked_reason, created_at, updated_at}`. Rewritten whole-file on change (small). |
| `apps.json` | JSON | Facade clients: `[{name, token, created_at}]`; per-app poll cursor in `apps/<name>.cursor` (opaque `wbj1.<seq>…` strings). |
| `qr.json` | JSON | In-flight QR login session (transient). |
| `media/` | files | Downloaded/decrypted inbound media, named `<seq>-<filename>`; served at `/media/<file>`; TTL cleanup task. |

In-memory only (rebuilt from journal/contacts on start): message ring for `/api/v1/messages`
(retention default 500), SSE replay ring (500 events), delivery counters (mirrored in contacts.json).

**Dedupe**: upstream occasionally redelivers; every inbound is checked against a `message_id`
set derived from the journal (last 500 per account) before fan-out — same as muse/`wechat-acp`.

## Delivery protection (the 10-message reality, productized)

iLink blocks a bot after ~10 consecutive outbound messages to a user who hasn't replied (counter
resets on any inbound from that user; no stable TTL). Design (driven by upstream responses, not a
local 24 h timer — yuuouu ≥1.4.0 behavior):

- Per contact: `consecutive_sends` since last inbound. At the **10th** send, a one-line warning is
  appended; further sends are **buffered** (`blocked_reason=quota_10`), HTTP 200 with
  `{"ok":true,"buffered":true,...}` (yuuouu-compatible) on `/api/send`; canonical API may pass
  `allow_buffer=false` to get HTTP 400 instead.
- Upstream hard failures (`ret=-2` context/session errors) mark the message `pending` with
  `blocked_reason=api_limit` and keep the queue ordered per contact.
- On inbound from that user: counter resets; if `auto_flush` (default on) the buffered messages are
  flushed oldest-first with spacing; `POST /api/v1/pull {"to"}` forces a flush; `/pull` from WeChat
  does the same when built-in commands are enabled.
- Outbound sends are **never auto-retried** on timeout/uncertain (server may have delivered despite
  no ack — double-send is worse than loss; muse's documented rule). `uncertain` state is surfaced
  via `/api/v1/delivery?id=…`.
- Sends to one contact are serialized (single-flight per contact, global spacing default 300 ms;
  chunked texts split at 4000 chars — configurable — and **every chunk counts** toward the contact's
  limit, matching upstream message counting; `uncertain` outcomes also count conservatively
  (delivered-assumption, yuuouu ≥1.4.0 semantics) so the warning footer can never repeat inside a
  window).

Review amendments (Phase 2 implementation):
- **Flush re-checks the limit**: buffered flush consults `reserve` per entry — a Warn entry carries
  the footer, a refilled quota stops the flush (`FlushStop::Quota10`, entry stays Pending); auto-flush
  budget defaults to 20.
- **Idempotency claims intent before sending** (muse send-ledger parity): duplicate `request_id`s can
  never double-send, even across crashes mid-send.
- **TTL sweeper runs in the engine loop** (default 600 s, `0` disables) and also prunes terminal
  pending entries older than 168 h.
- **Webhook queue is bounded**: max 8 in-flight deliveries, queue cap 256 with drop-oldest + error
  log; at process shutdown queued-but-undelivered events are dropped (SSE/journal remain the
  replay source) — bounded-loss by design, matching the plan's "drop with a logged error".

## Canonical HTTP API (`/api/v1`)

Auth: `Authorization: Bearer <token>` | `X-Api-Token: <token>` | `?token=<token>`; optional CIDR
allow-list (`WECHAT_ALLOWED_CIDR`); identical error envelope `{"ok":false,"error":"…"}`.

| Method & path | Purpose |
|---|---|
| `GET /healthz` | liveness (unauthenticated, loopback-friendly). |
| `GET /api/v1/status` | `{logged_in, account_id, user_id, base_url, poll_running, contacts, pending_total, uptime_s, version, session_age_s, last_poll_at, last_error}`. |
| `POST /api/v1/qr/start` | `{}` → `{login_id, qrcode_url, qrcode_svg, expires_in}` (QR rendered locally, `qrcode` crate). |
| `GET /api/v1/qr/status?login_id=` | `{status: wait\|scanned\|confirmed\|expired\|need_verifycode, message}`; on `confirmed` session is persisted and polling starts. |
| `POST /api/v1/qr/verify` | `{login_id, verify_code}` for `need_verifycode`. |
| `POST /api/v1/logout` | Clears session, stops poller. |
| `POST /api/v1/send` | `{to, text, markdown?: "raw"\|"strip", request_id?, allow_buffer?}` → send result (see delivery contract above). `to` = user_id, display-name substring, or comma list (multicast → `{results:[…]}`). |
| `POST /api/v1/send/image` | multipart `to`,`image` or JSON `{to, image_b64, file_name?}` (10 MiB). |
| `POST /api/v1/send/video` | same shape, 50 MiB. |
| `POST /api/v1/send/file` | same shape + optional `text`. |
| `POST /api/v1/send/voice` | Always `400 {"ok":false,"error":"outbound voice is dropped by iLink upstream"}` (documents reality). |
| `POST /api/v1/typing` | `{to, state?: "start"\|"stop"}`. |
| `POST /api/v1/pull` | `{to}` → flush buffered messages now; returns per-message delivery stages. |
| `GET /api/v1/messages` | `?limit=200&before_seq=` — journal-backed history. |
| `GET /api/v1/contacts` | contacts + which have fresh context tokens (`can_proactive`). |
| `GET /api/v1/delivery?id=` | delivery stage for a message id (direct/accepted_unconfirmed/buffered/pulled/uncertain/discarded/failed). |
| `GET /api/v1/events` | SSE; `id:` = journal seq (enables `Last-Event-ID` replay), events `message.received`, `message.sent`, `login`, `logout`, `session.expired`, `delivery.buffered`, `delivery.flushed`; 15 s `: keepalive`. |
| `POST /api/v1/webhook/test` | sends a synthetic signed event. |
| `POST /api/v1/ilink/apps` | `{name}` → `{base_url: "http://<router>:<port>", account_id, token}` — credentials for Hermes/OpenClaw-style facade clients. `GET /api/v1/ilink/apps` lists; `DELETE` revokes. |

Webhook outbound (configured via `WECHAT_WEBHOOK_URL` + `WECHAT_WEBHOOK_SECRET`):
`POST` JSON with headers `X-WB-Signature: sha256=<hex hmac(body)>`, `X-WB-Event: <event>`,
`X-WB-Message-Id`. Payload: `{"source":"wechat-bridge","event":"message.received","account_id",
"from_user","from_name","text","msg_type","message_id","reference":{…}|null,
"media":{path,mime,size}|null,"timestamp","is_command"}`. Retries: 5 attempts, 1 s→60 s exp backoff
(+ jitter), then drop with a logged error (SSE still has it).


## Repo layout & OPNsense packaging (house conventions from the sibling plugins)

```
opnsense-os-wechat-bridge/
├── Makefile                      # PLUGIN_NAME=wechat-bridge … (whatsapp-bridge style)
├── pkg-descr
├── LICENSE                       # BSD-2-Clause
├── README.md  AGENTS.md  CHANGELOG.md  llms.txt
├── .gitignore                    # copy of stealth-tunnels (+ /reference/)
├── docs/plan.md                  # this file
├── daemon/                       # the Rust crate
│   ├── Cargo.toml  Cargo.lock    # lock tracked (binary repo, house rule)
│   ├── src/main.rs               # config → state → tasks → axum → shutdown
│   ├── src/config.rs             # WECHAT_* env parsing (rendered rc.conf.d)
│   ├── src/net/{mod,client,headers}.rs      # hyper+rustls client, Transport trait
│   ├── src/ilink/{mod,types,login,poll,send,typing,media,errors}.rs
│   ├── src/store/{mod,session,cursor,contacts,journal,pending,apps}.rs
│   ├── src/engine/{mod,poller,outbound,delivery,commands}.rs
│   ├── src/api/{mod,auth,status,qr,send,messages,events,apps,compat,webhooks_adapters}.rs
│   ├── src/mcp/{mod,perm,tools}.rs          # MCP server for agents (Phase 3b)
│   ├── src/webhook.rs            # signed dispatcher
│   ├── src/markdown.rs           # strip mode (Phase 8)
│   ├── src/webui.rs  src/webui.html        # embedded, zero CDN deps
│   └── tests/fixtures/*.json     # recorded iLink payloads
├── reference/                    # gitignored clones of the 5 repos
├── scripts/
│   ├── build-freebsd.sh          # cross-compile (stealth-tunnels script, renamed)
│   ├── build-pkg.sh              # stages src/etc + src/opnsense + daemon binary → .pkg
│   ├── deploy.sh                 # tar over SSH → /usr/local, configd restart, template reload
│   └── install.sh                # fetch|sh installer on the router
├── .github/workflows/release.yml # php lint + cargo test + vmactions build + release
├── src/etc/
│   ├── rc.d/wechatbridge
│   ├── rc.syshook.d/start/91-wechatbridge
│   └── inc/plugins.inc.d/wechatbridge.inc
└── src/opnsense/
    ├── mvc/app/controllers/OPNsense/WechatBridge/{IndexController.php, Api/{GeneralController.php, ServiceController.php}, forms/general.xml}
    ├── mvc/app/models/OPNsense/WechatBridge/{General.php, General.xml, ACL/ACL.xml, Menu/Menu.xml, Migrations/M1_0_0.php}
    ├── mvc/app/views/OPNsense/WechatBridge/index.volt
    ├── www/js/widgets/{WechatBridge.js, Metadata/WechatBridge.xml}
    ├── scripts/OPNsense/WechatBridge/{wechatbridge_ctl.sh, read_logs.sh}
    ├── service/conf/actions.d/actions_wechatbridge.conf
    ├── service/templates/OPNsense/{WechatBridge/{wechatbridge, +TARGETS}, Syslog/local/wechatbridge.conf}
    └── version/wechat-bridge     # {"product_id":"os-wechat-bridge","product_version":"…"}
```

**Names & constants**: service/rc.conf.d/syslog tag `wechatbridge`; binary `/usr/local/bin/wechatbridge-daemon`;
PID `/var/run/wechatbridge.pid`; data `/var/db/wechat-bridge` (0700); listen default `0.0.0.0:9511`;
MVC namespace `OPNsense\WechatBridge`; ACL `page-services-wechatbridge`; menu under Services →
WeChat Bridge; product `os-wechat-bridge`.

**Config (env → daemon)**, rendered by the Jinja template into `/etc/rc.conf.d/wechatbridge` —
same pattern as whatsapp-bridge's `whatsappbridge` template:

| Env | Model field | Default |
|---|---|---|
| `WECHAT_LISTEN` | listen_address + listen_port | `0.0.0.0:9511` |
| `WECHAT_DATA_DIR` | data_dir | `/var/db/wechat-bridge` |
| `WECHAT_TOKEN` | (none — auto-generated in data_dir/api-token) | — |
| `WECHAT_LOG_LEVEL` | log_level | `info` |
| `WECHAT_WEBHOOK_URL` / `WECHAT_WEBHOOK_SECRET` | webhook_url / webhook_secret | — / defaults to API token |
| `WECHAT_ALLOWED_CIDR` | allowed_cidr | — (allow-list) |
| `WECHAT_ALLOWED_SENDERS` | allowed_senders (comma user_ids; empty = forward all inbound) | — |
| `WECHAT_MARKDOWN_MODE` | markdown_mode | `raw` (`strip` Phase 8) |
| `WECHAT_AUTO_FLUSH` | auto_flush | `1` |
| `WECHAT_TEXT_CHUNK_LIMIT` | text_chunk_limit | `4000` |
| `WECHAT_SEND_SPACING_MS` | send_spacing_ms | `300` |
| `WECHAT_MESSAGE_RETENTION` | message_retention | `500` |
| `WECHAT_BUILTIN_COMMANDS` | builtin_commands | `0` |
| `WECHAT_ILINK_BASE_URL` / `WECHAT_ILINK_CDN_BASE_URL` | (advanced) | Tencent defaults |

**configd actions** (`actions_wechatbridge.conf`): `reconfigure`, `start`, `stop`, `restart`,
`status`, `token`, `qr` (start login, prints JSON), `qrstatus` (`%s` = login_id), `qrverify`
(`%s %s`), `logout`, `pull` (`%s` = to), `sendtext` (`%s %s`), `webhooktest`. **All actions run in
Rust**: configd invokes `wechatbridge-daemon` CLI subcommands (smartone-aon-daemon house pattern —
NOT the python3-in-shell approach from the older whatsapp-bridge sibling). `wechatbridge-daemon ctl
<subcommand>` reads `//OPNsense/WechatBridge/general` from `/conf/config.xml` via quick-xml (already
the house pattern in smartone's `config.rs`), reads `<data_dir>/api-token`, calls the local HTTP API
on `127.0.0.1:<port>` with `Authorization: Bearer`, and prints one JSON line (configd
`script_output` feeds it straight to the GUI). Shell remains only where the platform requires it:
`rc.d/wechatbridge` (rc.subr) and `reconfigure` template reload glue.

**rc.d** (`src/etc/rc.d/wechatbridge`): copy of whatsapp-bridge's script with renames
(`daemon -r -S -T wechatbridge -p /var/run/wechatbridge.pid /usr/bin/env …`),
`start_precmd` mkdir -m 700 of the data dir.

**GUI & OPNsense section hooks** (all under `src/opnsense/`, copy-adapt from whatsapp-bridge +
rustdesk widget):
- **Services → WeChat Bridge page**: `index.volt` with settings form + status + QR panel; the QR
  panel polls `qr`/`qrstatus` configd actions and renders the daemon's SVG (no external JS).
- **Dashboard widget (mandatory)**: `www/js/widgets/WechatBridge.js` + `Metadata/WechatBridge.xml`
  (new-format OPNsense dashboard widget, same as whatsapp-bridge's). Tile: status dot (green =
  `logged_in` and last poll ≤ 2 min, amber ≤ 30 min, red otherwise), account id, contact count,
  pending-queue depth, session age with re-scan hint. Auto-refresh via the standard widget data
  policy calling `configctl wechatbridge.status`; click-through to the Services page.
- **Services list**: `plugins.inc.d/wechatbridge.inc` `services()` (pidfile + configd restart/
  start/stop) — appears in OPNsense's built-in Services dashboard widget for free.
- **Notifications**: `wechatbridge-daemon ctl notify` + configd action `notify` so any OPNsense
  subsystem (cron jobs, scripts, Gateway-monitoring hooks) can push alerts to WeChat via
  `configctl wechatbridge.notify 'text'`; research whether the notification pipeline
  (`notices.inc` / System → Settings → Notifications) accepts a plugin backend — if yes, wire a
  WeChat provider into that page like the built-in Telegram one; if no, document the cron wiring.
- **Syslog**: `Syslog/local/wechatbridge.conf` filter → `/var/log/wechatbridge/`.
- **Cron**: exposed actions are cron-ready (`System → Settings → Cron` can call configd commands).

**Release workflow** (`release.yml`): job 1 `find src -name '*.php' | xargs php -l`, `sh -n` all shell
scripts, XML validation of `src/**.xml`, `cd daemon && cargo test`; job 2 `vmactions/freebsd-vm`
build → `dist/wechatbridge-daemon-freebsd-amd64` + `.pkg` → GitHub Release on tags (stealth-tunnels pattern).


## Tasks

Conventions for every task: work on `main`, one commit per task (`feat: …` / `test: …` /
`chore: …`), `cargo test -p` green + `cargo clippy -- -D warnings` clean before each commit,
reference paths relative to `reference/`. Commands run from the repo root unless noted.

### Phase 0 — Scaffold & build proof

**Task 0.1 — Repo scaffold** (~10 min)
- Create: `.gitignore` (copy `../opnsense-os-stealth-tunnels/.gitignore`, add `/reference/`),
  `LICENSE` (BSD-2-Clause), `Makefile` (copy whatsapp-bridge's, `PLUGIN_NAME=wechat-bridge`,
  `PLUGIN_VERSION=0.1.0`, `PLUGIN_COMMENT=Always-on WeChat (iLink) bridge with a REST and SSE API`,
  `PLUGIN_WWW=https://github.com/hongkongkiwi-opnsense/opnsense-os-wechat-bridge`), `pkg-descr` (adapt
  whatsapp-bridge's wording to WeChat/iLink), README stub, `AGENTS.md` stub, clone the 5 reference
  repos (commands at top of this plan) into `reference/`.
- Verify: `git status` shows only intended files; `sh -n scripts/*.sh 2>/dev/null || true` no-op.
- Commit `chore: scaffold repo`.

**Task 0.2 — Daemon crate skeleton** (~20 min)
- Create `daemon/Cargo.toml`:
```toml
[package]
name = "wechatbridge-daemon"
version = "0.1.0"
edition = "2024"
rust-version = "1.95"
description = "Always-on WeChat iLink bridge daemon (REST + SSE API) for the OPNsense os-wechat-bridge plugin"
license = "BSD-2-Clause"

[dependencies]
tokio = { version = "1", features = ["rt-multi-thread", "macros", "signal", "sync", "time", "net", "io-util", "rt", "fs"] }
tokio-stream = { version = "0.1", features = ["sync"] }
axum = { version = "0.8", features = ["json", "query", "multipart"] }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
futures-util = { version = "0.3", default-features = false, features = ["std"] }
http = "1"
http-body-util = "0.1"
hyper = { version = "1", features = ["client", "http1"] }
hyper-util = { version = "0.1", features = ["tokio"] }
bytes = "1"
rustls = { version = "0.23", default-features = false, features = ["std", "tls12", "logging"] }
rustls-rustcrypto = "0.1.0-pre.0"
tokio-rustls = { version = "0.26", default-features = false, features = ["tls12"] }
webpki-roots = "0.26"
qrcode = { version = "0.14", default-features = false, features = ["svg"] }
log = "0.4"
env_logger = { version = "0.11", default-features = false, features = ["humantime"] }
hmac = "0.12"
sha2 = "0.10"
md-5 = "0.10"
aes = "0.8"
ecb = { version = "0.1", features = ["alloc"] }
base64 = "0.22"
uuid = { version = "1", features = ["v4"] }
percent-encoding = "2"

[profile.release]
opt-level = 2
lto = true
codegen-units = 1
strip = true
```
- `src/main.rs`: parse env (`config.rs` with the table from §Packaging; reuse whatsapp-bridge's
  `Config` + `parse_cidrs` shape), init `env_logger`, print a one-line startup log. No server yet.
- Unit tests in `config.rs`: env defaults, CIDR parsing (incl. reject `bits > max`), token resolve
  (tempdir: creates `api-token` 0600, ≥16 chars).
- Verify: `cd daemon && cargo test && cargo clippy -- -D warnings` → green.
- Commit `feat(daemon): config + logging skeleton`.

**Task 0.3 — net module: TLS client + Transport trait** (~45 min) — **the risk-retirement task**
- Create `src/net/headers.rs`:
```rust
//! Per-request headers shared by all iLink calls.
use base64::Engine as _;

/// X-WECHAT-UIN: base64(decimal string of a random u32). New value per request.
/// (openclaw api.ts:230, hermes adapter.py:155, muse ilink.py:1564)
pub fn x_wechat_uin() -> String {
    let v: u32 = rand_u32();
    base64::engine::general_purpose::STANDARD.encode(v.to_string().as_bytes())
}

pub fn rand_u32() -> u32 {
    // getrandom-equivalent: read /dev/urandom (8 bytes) — no extra crate
    let mut b = [0u8; 4];
    std::fs::File::open("/dev/urandom").and_then(|mut f| std::io::Read::read_exact(&mut f, &mut b)).ok();
    u32::from_be_bytes(b)
}

#[derive(Clone, Debug)]
pub struct IlinkHeaders {
    pub base_url: String,          // no trailing slash
    pub token: Option<String>,
    pub channel_version: String,   // "2.2.0"
}

pub fn build(base: &IlinkHeaders, path: &str, query: Option<&str>) -> http::Request<bytes::Bytes> { /* POST json request with the header table from §Protocol */ }
```
- Create `src/net/client.rs`:
```rust
//! Minimal pure-Rust HTTPS/HTTP client on hyper 1 + rustls(rustcrypto provider).
//! One process-wide ClientConfig; connects are per-request (iLink long polls hold 35 s).
use futures_util::future::BoxFuture;

pub struct HttpResponse { pub status: u16, pub headers: Vec<(String, String)>, pub body: bytes::Bytes }

pub trait Transport: Send + Sync {
    fn request(
        &self,
        method: http::Method,
        url: &str,
        headers: &[(String, String)],
        body: Option<bytes::Bytes>,
        timeout: std::time::Duration,
    ) -> BoxFuture<'_, Result<HttpResponse, NetError>>;
}

pub struct HyperTls { cfg: std::sync::Arc<rustls::ClientConfig> }

impl HyperTls {
    pub fn new() -> Self {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let cfg = rustls::ClientConfig::builder_with_provider(rustls_rustcrypto::provider().into())
            .with_protocol_versions(&[&rustls::version::TLS12, &rustls::version::TLS13])
            .expect("protocol versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        Self { cfg: std::sync::Arc::new(cfg) }
    }
}
```
  Implementation notes (this exact shape was spike-validated 2026-12-14, see `wxspike` history in
  this plan's header): `TcpStream::connect((host, port))` → `ServerName::try_from(host)` →
  `TlsConnector::from(cfg).connect(name, tcp)` → wrap in `hyper_util::rt::TokioIo` →
  `hyper::client::conn::http1::handshake(io)` → spawn the connection future → `send_request`
  inside `tokio::time::timeout` → collect body with `BodyExt::collect`. Host goes in the
  `host:` header; `http` scheme skips TLS entirely (used by the fake-transport tests).
  Map errors into `NetError::{Io, Tls, Timeout, BadUrl, Hyper}`.
- Tests (`#[cfg(test)]` in client.rs): a local `tokio::spawn` hyper **server** on 127.0.0.1 via
  plain http exercising the non-TLS path (assert headers/body/timeout); a `#[tokio::test]
  #[ignore]` live test POSTing get_bot_qrcode asserting `ret==0` (run on demand:
  `cargo test -- --ignored`).
- Verify: `cargo test` green; `cargo test -- --ignored` with internet prints `ret 0`.
- Commit `feat(daemon): pure-rust tls http client + transport trait`.

**Task 0.4 — Cross-compile & packaging scripts** (~30 min)
- Copy `../opnsense-os-stealth-tunnels/scripts/{build-freebsd.sh,build-pkg.sh,deploy.sh,install.sh}`,
  rename binary `stealthtunnels-daemon` → `wechatbridge-daemon`, plugin prefix `STEALTHTUNNELS_` →
  `WECHATBRIDGE_`, plugin name `os-stealth-tunnels` → `os-wechat-bridge`, remove the
  `install-cores.sh` step (not needed), keep ABI default `FreeBSD:15:amd64` and sysroot default
  `14.4-RELEASE`. Note in build-freebsd.sh comments: sysroot stays **C-free** because the crate has
  zero C dependencies (spike-proven; `ring`/aws-lc-rs are forbidden deps — add a CI guard test that
  greps `Cargo.lock` for `^name = "(ring|aws-lc-sys|aws-lc-rs|openssl-sys)"` and fails).
- Create `scripts/build-pkg.sh` variant that copies `dist/wechatbridge-daemon-freebsd-amd64` into
  `$STAGE/usr/local/bin/` (stealth-tunnels build-pkg already does this pattern).
- Verify: `sh scripts/build-freebsd.sh` → `dist/wechatbridge-daemon-freebsd-amd64` (`file` output:
  `ELF 64-bit LSB pie executable, x86-64, … FreeBSD 14.4`); `sh scripts/build-pkg.sh` stages pkg tree.
- Commit `build: freebsd cross-compile + pkg staging`.

### Phase 1 — iLink protocol client

**Task 1.1 — types.rs + fixtures** (~40 min)
- `src/ilink/types.rs` with `#[serde(rename_all = "snake_case")]` structs:
  `BaseInfo {channel_version, bot_agent?}`, `QrStartResp {qrcode, qrcode_img_content, ret}`, 
  `QrStatusResp {status, redirect_host?, bot_token?, ilink_bot_id?, ilink_user_id?, baseurl?, ret?}`,
  `UpdatesReq {get_updates_buf, base_info}`, `UpdatesResp {ret?, errcode?, code?, errmsg?, msgs?: Vec<Message>, get_updates_buf?, longpolling_timeout_ms?}`,
  `Message {seq?, message_id: MessageId, from_user_id, to_user_id?, client_id?, create_time_ms?, message_type?, message_state?, item_list?: Vec<Item>, context_token: Option<String>, run_id?}` with
  `MessageId(u64)` + custom serde (accept number **or** string),
  `Item {type: i64, text_item?, image_item?, video_item?, file_item?, voice_item?, ref_msg?}` — keep
  unknown fields via `#[serde(flatten)] extra: serde_json::Map<String, Value>`,
  `SendReq {msg: MsgEnvelope, base_info}`, `SendResp {message_id: Option<MessageId>, ret?, code?, errmsg?}`,
  `ConfigResp {ret?, errmsg?, typing_ticket?}`, `UploadReq/UploadResp {upload_param?, thumb_upload_param?, upload_full_url?}`,
  `CdnMedia {encrypt_query_param?, aes_key?, encrypt_type?}`.
- Fixtures: `tests/fixtures/{qr_start.json, qr_confirmed.json, updates_batch.json, updates_err14.json, send_ok.json, send_no_id.json, upload_resp.json, inbound_media.json, inbound_quote.json}` —
  copy real shapes from `muse/ilink.py` docstrings/tests, `openclaw/src/api/api.test.ts`, and the
  live QR spike output.
- Tests: serde round-trips incl. `message_id` as number and as string; unknown-field preservation.
- Commit `feat(ilink): wire types + fixtures`.

**Task 1.2 — errors.rs** (~20 min)
- `IlinkError { Net(NetError), Json, Upstream{code: i64, errmsg}, StaleSession, RateLimited{stale_variant: bool}, Timeout, NoMessageId, NoEncryptedParam }`
  + `classify(body_ret: i64, errmsg: &str) -> IlinkError` implementing the §Protocol error matrix
  (`-14` → StaleSession; `-2` + errmsg contains "unknown error"|"prepare failed"|"context"|"会话上下文"
  → RateLimited{stale_variant:true}; other → Upstream).
- Tests: table-driven over the documented variants (incl. muse's `code` field).
- Commit `feat(ilink): error classification`.

**Task 1.3 — login.rs QR flow** (~60 min)
- `QrLogin::start(t) -> (login_id, qr_url)` (GET get_bot_qrcode?bot_type=3; `login_id` = qrcode token);
  `poll(t, login_id, verify_code: Option<&str>) -> QrEvent` driving the §Protocol state machine:
  `wait|scaned` → keep polling (35 s timeout = wait), `scaned_but_redirect` → store
  `redirect_host` and continue on it, `need_verifycode|confirmed_but_need_verifycode` → NeedPin,
  `verify_code_blocked` → reset pin + fresh QR, `expired` → auto re-fetch ≤3 keeping deadline,
  `binded_redirect` → AlreadyBound, `confirmed` → `Credentials {token, bot_id, user_id, base_url}`.
- Persist to `store/session.rs::save_session` (0600 atomic). `logout()` deletes it.
- Tests: FakeTransport (scripted QrStatusResp sequence incl. redirect + verifycode + confirm) →
  expected state transitions and final session.json content.
- Commit `feat(ilink): qr login flow`.

**Task 1.4 — poll.rs** (~60 min)
- `Poller`: loop with `timeout = longpolling_timeout_ms.unwrap_or(35_000)`; cursor rules (persist
  only on change); per §Protocol retry ladder; dedupe via journal; fan-out to engine (Phase 2.5).
  Runs as a owned tokio task with `CancellationToken`-style shutdown via `tokio::sync::watch`.
- `-14` handling: emit `session.expired`, stop polling, restart only on re-login (UI event) —
  document deviation from muse (1 h keep-trying) as a config `WECHAT_STALE_RETRY_HOURS` (default 1).
- Tests: fake server returns empty echo buf → then batch → assert cursor persisted only on change,
  dedupe of replayed `message_id`, backoff timings (use tokio pause-free short durations).
- Commit `feat(ilink): getupdates poller`.

**Task 1.5 — send.rs** (~60 min)
- `send_text(t, to, text, ctx: Option<&str>, client_id: &str) -> SendOutcome {Sent{message_id},
  Uncertain, Failed(IlinkError)}` implementing: envelope per §Protocol, `context_token` omission,
  chunking (limit 4000 / warn 1800), client_id reuse per chunk batch (`wechatbridge-<uuid>` once,
  `<uuid>-n` per chunk), success-requires-message_id rule, stale-session tokenless single retry,
  **no retry on timeout** (Uncertain).
- Tests: envelope golden test (assert exact JSON keys); chunk splits; `-2 prepare failed` →
  tokenless retry then RateLimited; `ret=0` w/o message_id → Uncertain; timeout → Uncertain (no retry).
- Commit `feat(ilink): sendmessage with idempotency + stale-session fallback`.

**Task 1.6 — typing.rs** (~30 min)
- Ticket cache (moka-free: `Mutex<HashMap<user_id, (String, Instant)>>`, TTL 540 s),
  `getconfig` on miss, `send_typing(user_id, start|stop)`: refresh-once-on-ret!=0 then skip.
- Tests with FakeTransport.
- Commit `feat(ilink): typing indicator`.

**Task 1.7 — media.rs** (~90 min) — the fiddly one, follow §Media step-by-step
- `encrypt_ecb_pkcs7(key, data) / decrypt_ecb_pkcs7_tolerant(key, data)` (aes + ecb crates);
  `parse_aes_key(s)` dual-format; `cdn_download_url(base, param)`; `upload_media(t, cdn_base, to,
  kind, bytes, file_name) -> CdnMedia` implementing the 5-step pipeline incl. UploadMediaType map
  `{2:1,5:2,4:3,3:4}`, hex-string aeskey, `x-encrypted-param` requirement (else NoEncryptedParam),
  5xx ×3 retry, 100 MB cap; `download_media(t, url_or_param, key) -> Bytes` with host allow-list +
  per-type timeouts.
- Tests: AES-128-ECB PKCS7 vectors (NIST SP 800-38A ECB-AES128 vectors + a hand-made PKCS7 case),
  dual key parsing (raw vs hex-string, both base64), upload URL building, allow-list rejection,
  a golden test asserting the `getuploadurl` body exactly matches §Media (field names `filekey`,
  `aeskey` hex-string, `rawsize`/`rawfilemd5`/`filesize`).
- Commit `feat(ilink): media upload/download with cdn crypto`.

### Phase 2 — Stores & delivery engine

**Task 2.1 — store helpers** (~30 min): `atomic_write(path, bytes)` (tmp+rename, 0600),
`append_jsonl(path, &serde_json::Value, max_bytes)` with rotation to `.1`, `read_jsonl_tail(path, n)`,
`load_or_init<T>(path, default)`. Tests in tempdir.
Commit `feat(store): atomic files + capped jsonl`.

**Task 2.2 — session/cursor/contacts stores** (~40 min): serde types per §State; contacts update
rules: on inbound (upsert name/context_token/last_inbound_at, reset consecutive_sends, clear mute
recovery), `find_to(query)` (exact id → `@im.wechat` contains → case-insensitive name substring →
error string identical in spirit to yuuouu's 找不到联系人 but in English: `"contact not found: <q> (user must message the bot first)"`).
Tests for resolution ordering + context_token freshness (`can_proactive = context_token_at within 24 h`).
Commit `feat(store): session, cursor, contacts`.

**Task 2.3 — journal** (~40 min): append with monotonically increasing `seq` (in-memory AtomicU64 +
recover-from-tail on start), `raw` preserved verbatim (store the whole upstream `Message` as
`serde_json::Value` alongside `parsed`), dedupe set (last 500 ids), `read_range(from_seq, limit)` for
SSE replay + facade cursors, rotation keeping seq continuity. Tests: crash-tail recovery (dup line tolerance), rotation.
Commit `feat(store): inbound journal with seq + dedupe`.

**Task 2.4 — delivery state machine** (~90 min) — most logic-dense task
- Types: `DeliveryStatus {Normal, Warned, Buffering}`, `BlockedReason {Quota10, ApiLimit, Muted, SendError}`,
  `PendingState {Pending, Pulled, Uncertain, Discarded}` per §State.
- `OutboundGate::reserve(user_id) -> Decision {Allow, Warn(append_footer), Buffer(reason)}`:
  reads `consecutive_sends`; ≥10 → Buffer(Quota10); ==9 → Warn (append the yuuouu-style one-liner,
  English: `"> [!] reply limit reached (~10 messages) — reply to the bot to reset; buffered messages: /api/v1/pull"`).
- `register_send_result(user_id, outcome)`: Sent → count+=1; Uncertain → mark pending Uncertain, no
  count bump; Failed(ApiLimit) → pending Pending(ApiLimit); Failed(other) → Failed + audit log.
- `on_inbound(user_id)`: reset counter, if pending and `auto_flush` → flush (Task 2.5 hook),
  else status READY_PULL.
- `flush(user_id, budget)`: sends pending oldest-first with spacing, marks Pulled/Uncertain, stops at
  first failure; `ttl_sweeper` marks Discarded (72 h normal / 24 h time-sensitive / 168 h media;
  `WECHAT_PENDING_TTL_HOURS` overrides, 0 disables).
- Idempotency: `request_id` map (sha256 fingerprint `user_id\0text\0source`) — replay returns the
  original result with `deduplicated:true`; conflict → `blocked_reason=idempotency_conflict`.
- Tests: exhaustive state machine table (the 10-limit, warn on 10th, reset on inbound, flush stops at
  first failure, TTL boundaries, idempotency replay + conflict).
- Commit `feat(engine): delivery state machine + pending queue`.

**Task 2.5 — engine wiring** (~60 min)
- `Engine` struct owning: IlinkClient, stores, gate, broadcast::Sender<Event>, webhook handle,
  typing cache; tasks: poller, ttl sweeper, cursor write-behind (5 s), webhook dispatcher worker.
- Inbound path: poller msg → dedupe → journal.append → contacts.update → gate.on_inbound →
  bus.send(Event::MessageReceived) → webhook.dispatch → auto_flush maybe → optional builtin command
  handling (Phase 4.3).
- Outbound path: api handler → resolve `to` → gate.reserve → (send_text|send_media) → typing
  start/stop around long sends → register_result → bus + webhook → build response payload
  (canonical + buffered semantics).
- Global per-contact single-flight: `MutexMap<user_id>`; global spacing `send_spacing_ms`.
- Tests: full inbound→outbound round trip against FakeTransport with assertions on journal, contacts,
  pending queue, events observed.
- Commit `feat(engine): wire poller/outbound/fan-out`.

### Phase 3 — Canonical HTTP API

**Task 3.1 — auth middleware + router skeleton** (~40 min)
- `api/auth.rs`: CIDR check (whatsapp-bridge logic), token via `Authorization: Bearer` |
  `X-Api-Token` | `?token=`, constant-time compare (hmac crate `verify_slice`), 401/403 JSON
  envelopes; `/healthz` + `/api/status` + `/api/web_check` + `/media/*` unauthenticated
  (yuuouu parity); everything else gated.
```rust
pub async fn auth(state: State<AppState>, req: Request, next: Next) -> Response {
    if let Some(resp) = cidr_reject(&state, &req) { return resp; }
    match supplied_token(&req) {
        Some(t) if ct_eq(&t, &state.token) => next.run(req).await,
        _ => (StatusCode::UNAUTHORIZED, Json(json!({"ok": false, "error": "unauthorized"}))).into_response(),
    }
}
```
- Tests: oneshot requests — all three token locations, wrong token, CIDR allow/deny.
- Commit `feat(api): auth + router skeleton`.

**Task 3.2 — status + QR endpoints + webui** (~60 min): `/api/v1/status`, QR start/status/verify/
logout (task 1.3 flows exposed; `qrcode_svg` via qrcode crate rendering `qrcode_img_content`),
`/ui/` single-file page (`webui.html` embedded: token prompt, QR panel, status, recent events via
SSE; zero external deps, house rule). Tests: QR endpoint lifecycle against FakeTransport.
Commit `feat(api): status + qr login + webui`.

**Task 3.3 — send + typing + pull endpoints** (~60 min): canonical per §API incl. multipart +
JSON-b64 media bodies, size caps, `send/voice` static 400, multicast comma lists. Tests: oneshot
for each endpoint incl. buffered-200 semantics and `allow_buffer=false` → 400.
Commit `feat(api): canonical send/typing/pull`.

**Task 3.4 — messages/contacts/delivery + SSE** (~45 min): journal-backed `messages` with both
directions — `?before_seq=` (history pages) and **`?after_seq=` (pull-consumer cursor mode,
wx-bot-style; consumer owns the cursor, at-least-once)** — `contacts`, `delivery?id`; SSE with
`id:` = seq, `Last-Event-ID` replay from journal+ring, 15 s keepalive. Tests: SSE stream assertion
with `axum` body polling; pull-mode cursor tests (fresh install → empty, gaps, replay).
Commit `feat(api): history + sse replay`.

**Task 3.5 — webhook dispatcher** (~45 min): event envelope per §API, `X-WB-Signature` HMAC-SHA256
(secret defaults to API token), `X-WB-Event`, retries 5× (1 s→60 s exp + jitter), `webhook/test`.
Tests: signature golden vectors; retry/backoff against a local axum server that fails N times.
Commit `feat(webhook): signed dispatch with backoff`.

**Task 3.6 — ctl CLI subcommands (Rust, no python3)** (~45 min)
- `src/cli.rs`: `wechatbridge-daemon ctl <status|token|qr|qr-status --login-id|qr-verify --login-id --code|logout|pull --to|send --to --text|webhook-test>` — reads `//OPNsense/WechatBridge/general`
  from `/conf/config.xml` (add `quick-xml = { version = "0.37", features = ["serialize"] }`, pure
  Rust, reuses the existing Transport + headers helpers), reads `<data_dir>/api-token`, calls
  `127.0.0.1:<port>` + Bearer, prints exactly one JSON line to stdout (configd `script_output`
  contract); exit code 0/1; never panics. Unit tests: config.xml parsing (missing nodes → defaults),
  one-JSON-line output shape, token-file handling.
- Verify: `cargo test`; manual: run the server locally, `daemon/target/debug/wechatbridge-daemon ctl status`
  → single JSON line with `"ok"`.
- Commit `feat(daemon): ctl cli subcommands (configd script_output)`.

**Milestone check (end of Phase 3)**: `sh scripts/build-freebsd.sh && sh scripts/deploy.sh root@192.168.30.1`,
then on the router: configure plugin (Phase 5 will formalize; for now run the binary manually with
env vars), QR login from `/ui/`, send to yourself via `/api/v1/send`, receive via `/api/v1/events`.
This is the first real-world proof — do not proceed until a live WeChat message round-trips.

### Phase 3b — MCP server for downstream agents

**Why**: downstream AI agents (Muse hook, OpenClaw, Claude/other MCP clients) get first-class
tool access to WeChat through the same daemon — no HTTP client glue per consumer. Hand-rolled
JSON-RPC 2.0 on the existing axum stack (zero new dependencies; the guard test stays green).
Transport: MCP Streamable HTTP in **stateless mode** at `POST /mcp` (one JSON response per
POST; notifications → 202; `GET`/`DELETE` → 405 — no server-initiated SSE, agents poll
`get_messages`). Batches are rejected (removed from the spec in 2025-06-18). Protocol
negotiation: `SUPPORTED_PROTOCOL_VERSIONS = ["2025-06-18", "2025-11-25"]`, echo the client's
when supported, else newest.

**Authentication** (transport level, all enforced before the protocol runs):
- Dedicated bearer token, separate from the REST API token so agent access can be revoked
  without touching API consumers: `WECHAT_MCP_TOKEN`, else `data_dir/mcp-token` (0600,
  auto-generated via `Config::resolve_mcp_token`, same contract as `api-token`).
- Accepted at `Authorization: Bearer` | `X-Api-Token` | `?token=` (parity with the REST API);
  constant-time compare (HMAC both sides under a fixed key + `verify_slice`).
- Optional CIDR allow-list `WECHAT_MCP_ALLOWED_CIDR`; unset → inherits `WECHAT_ALLOWED_CIDR`.
  Peer IP comes from `ConnectInfo<SocketAddr>` (serve with
  `into_make_service_with_connect_info`). 401 carries `WWW-Authenticate: Bearer`; 403 for CIDR.

**Permissions** — what an agent may do is config, not code:
- `WECHAT_MCP_PRESET`: `readonly` (read group) | `agent` (read+send) | `full`
  (read+send+session; **default** — the daemon's stance is agents fully control WeChat,
  narrow it for untrusted consumers).
- `WECHAT_MCP_TOOLS`: explicit comma-separated allow-list that **overrides** the preset;
  unknown names are a config error (fail loud, never silently expose differently).
- The gate hides tools from `tools/list` and rejects `tools/call` for non-exposed tools with
  a vague `-32602 "unknown or not permitted tool"` (typos and hidden tools are
  indistinguishable — no existence oracle).

| Group | Tools |
|---|---|
| read | `bridge_status`, `list_contacts`, `get_messages` (before_seq/limit), `get_delivery` |
| send | `send_text` (to/text/request_id/allow_buffer), `send_media` (image 10 MiB / video 50 MiB / file, b64), `send_typing`, `flush_pending` |
| session | `qr_login_start`, `qr_login_status`, `qr_login_verify`, `logout` |

Tool results wrap the canonical API's JSON in a text-content CallToolResult (`isError` true
on engine errors). `McpContext::call(tool, args)` is the single seam: implemented by the
Phase 3 `AppState` (engine + ilink login flows + stores), faked in tests — only permitted
tool names ever reach it.

**Tasks** (module + config landed ahead of the router; mounting is Task 3b.2):

- **Task 3b.1 — protocol + auth + permissions** (done 2026-12-14, ahead of Phase 3):
  `src/mcp/{mod,perm,tools}.rs`, config knobs (`WECHAT_MCP_ENABLED`, `WECHAT_MCP_TOKEN`,
  `WECHAT_MCP_ALLOWED_CIDR`, `WECHAT_MCP_PRESET`, `WECHAT_MCP_TOOLS`) with tests;
  JSON-RPC framing (initialize/ping/tools list/tools call/notifications, -32700/-32600/-32601/
  -32602), ct-eq auth, CIDR gate, preset/allow-list permission model, tower-oneshot test
  suite. `WECHAT_MCP_ENABLED=0` default (server off until configured).
  Commit `feat(mcp): JSON-RPC MCP server — token auth, CIDR gate, permission presets`.

- **Task 3b.2 — mount + real context + plugin config** (~60 min, lands with/after Phase 3):
  implement `McpContext` on `AppState` (status snapshot, contacts, journal paging, send
  via `engine.outbound`, login flows, delivery lookup), merge `mcp::router(mcp_state)` into
  the API router, serve with connect info, and add the five `WECHAT_MCP_*` fields to the
  OPNsense plugin form (Phase 5 section). Docs: README/llms.txt agent-onboarding snippet
  (claude_desktop_config / mcp config JSON pointing at `http://<router>:9511/mcp`).
  Commit `feat(mcp): mount /mcp with engine-backed tools`.

### Phase 4 — Compatibility layer

**Task 4.1 — yuuouu WeChat-Bridge routes** (~90 min)
- `api/compat.rs` implementing the exact surface from the compatibility report (source of truth:
  `yuuouu/app/webapp/api_handlers.py:748-917` + docs/api-reference.md):
  `GET/POST /api/send` (`to`, `text|content`, `title` → `【title】\ntext`, `markdown`, `request_id`,
  `allow_buffer`; buffered → HTTP 200 `{"ok":true,"buffered":true,"delivery_stage":"buffered",…}`;
  multicast comma-list → `{"ok":<n>0,"summary","results"}`), `GET/POST /api/push` (`title`+`text|content`),
  `POST /api/send_image` (multipart `image` | JSON `image` b64 | raw body + `?to=`; 100 B–10 MiB),
  `POST /api/send_video` (b64 ≤50 MiB), `POST /api/send_file`, `POST /api/typing`,
  `GET /api/contacts?all=1` (contacts + `context_tokens` truncated to 20 chars+"..."),
  `GET /api/status` (unauthenticated, yuuouu field names incl. `logged_in`, `contacts_count`,
  `poll_running`, `pending_total`, `version`), `GET /api/events` (SSE, `{"event":…,"data":…}` frames,
  `: keepalive` every 15 s, no replay), `GET/POST /api/accounts` (single account list shape for now),
  `POST /api/accounts/qr` + `GET /api/accounts/qr_status` (`login_id`+`verify_code` params, yuuouu
  status strings), `POST /api/logout`.
- Keep yuuouu error strings for the common cases (401 `未登录`-equivalent: use English
  `not logged in`; document deltas in README — we do not fake Chinese strings except where an
  existing integration matches on them; checked: integrations match on `ok` and `error` presence,
  not the message text).
- Tests: oneshot matrix over every route incl. GET-with-query sends and the three send_image body styles.
- Commit `feat(api): wechat-bridge compatible routes`.

**Task 4.2 — inbound webhook adapters** (~60 min)
- `api/webhooks_adapters.rs`: `POST /api/webhook` + `POST /api/webhook/<schema>` (`?type=` also
  accepted) converting Grafana / GitHub / Uptime-Kuma / Bark payloads to WeChat-friendly text and
  sending to `?to=` (or default contact). Conversion rules: copy the field picks from
  `yuuouu/app/webapp/webhook_parser.py` (title/body extraction per schema), append rule annotations
  (`{{value}}`, `{{title}}` templating as yuuouu supports). Unknown JSON → pretty-printed fallback.
- Tests: fixture payloads for all four adapters (grab from yuuouu webhook-examples docs/tests).
- Commit `feat(api): webhook receiver adapters`.

**Task 4.3 — WeChat-side built-in commands** (~30 min, default OFF)
- `/help`, `/uid` (reply with sender user_id), `/pull`, `/status`; enabled by
  `WECHAT_BUILTIN_COMMANDS=1`. Must intercept before webhook fan-out and mark `is_command:true` in
  the webhook payload. Tests: command parsing table.
- Commit `feat(engine): builtin commands (opt-in)`.

**Task 4.4 — smartone-aon contract verification** (~30 min)
- `docs/integration-smartone.md`: the §Primary integration contract (discovery shape, token path,
  call table, SMS-burst caveat) + the `WechatClient` snippet, written for the smartone repo.
- `daemon/tests/smartone_contract.rs`: integration test that spins the API, reads the token file,
  and asserts `GET /api/v1/status` + `POST /api/v1/send` request/response shapes **byte-match** what
  `WechatClient` will send (guards against accidental contract drift).
- Verify: `cargo test -p wechatbridge-daemon --test smartone_contract` green.
- Commit `test(api): smartone-aon integration contract`.

**Task 4.5 — AI-assistant consumer docs** (~30 min)
- `docs/consumers.md`: the three §Consumer recipes (Muse hook, pull consumer, yuuouu async-reply)
  with copy-paste curl sequences, a `hook-definition.json` template adapted from
  `reference/muse-skill/references/hook-definition.json`, and a watchdog recipe against
  `/api/v1/status`. Mentions the muse-in-wechat/Muse SDK adapter pointer (Phase 8.6).
- Verify: docs build none; sanity-run every curl in the doc against a local daemon (manual step
  recorded in commit body).
- Commit `docs: consumer recipes (muse hook, pull, async-reply)`.

### Phase 5 — OPNsense plugin

**Task 5.1 — MVC + service scaffolding** (~2 h)
- Copy-adapt from `../opnsense-os-whatsapp-bridge/src/` (file-per-file mapping is in §Packaging):
  controllers (`OPNsense\WechatBridge`), `General.xml` model with the §Packaging fields,
  `forms/general.xml`, `index.volt` (add QR panel + events feed), ACL, Menu, Migrations,
  `plugins.inc.d/wechatbridge.inc` (service entry, pidfile `/var/run/wechatbridge.pid`),
  rc.d script, rc.syshook `91-wechatbridge`, `actions_wechatbridge.conf` (actions listed in
  §Packaging — each invokes `wechatbridge-daemon ctl …`, no python3 anywhere),
  `wechatbridge_ctl.sh` reduced to the two platform-required sh wrappers (`reconfigure`:
  template reload + service restart; `read_logs.sh`: syslog tail), Syslog filter, `+TARGETS` (`wechatbridge:/etc/rc.conf.d/wechatbridge`),
  Jinja template writing `whatsappbridge_enable` → `wechatbridge_enable` env line, version JSON,
  widget JS + Metadata XML (status: logged-in, contacts, pending count).
- Review note: the shipped index.volt has no events feed (status + last_poll_age instead); the
  SSE events feed stays API-only (`/api/v1/events`).
- PHP substitution map: `WhatsappBridge`→`WechatBridge`, `whatsappbridge`→`wechatbridge`,
  `whatsapp-bridge`→`wechat-bridge`, `WhatsApp`→`WeChat`, port `9510`→`9511`,
  `WHATSAPP_`→`WECHAT_`.
- Verify: `find src -name '*.php' -print0 | xargs -0 -n1 php -l`; `sh -n` every shell script;
  XML well-formedness check (python ET over `src/**/*.xml`); `sh scripts/build-pkg.sh` stages.
- Commit `feat(plugin): opnsense mvc + service integration`.

**Task 5.2 — Dashboard widget + notifications hook** (~90 min)
- Widget (mandatory, not optional): `www/js/widgets/WechatBridge.js` + `Metadata/WechatBridge.xml`,
  copy-adapted from `../opnsense-os-whatsapp-bridge/src/opnsense/www/js/widgets/`. Content per
  §Packaging (status dot with poll-age thresholds, account, contacts, pending depth, session-age
  hint; auto-refresh via configd; click-through). Files land under `src/opnsense/www` so
  `build-pkg.sh` stages them automatically.
- Notifications: implement `wechatbridge-daemon ctl notify --text "…"` (uses the local API send to
  the default contact or a configured notify target) + configd action `[notify]` in
  `actions_wechatbridge.conf`. Timebox 30 min of research into hooking OPNsense's notification
  pipeline (`/usr/local/etc/inc/notices.inc`, System → Settings → Notifications — the Telegram
  provider shows the shape): if a plugin can register a backend cleanly, add the WeChat provider to
  that page; otherwise document cron/script wiring (`configctl wechatbridge.notify`) with a ready
  nightly-health-ping cron row example.
- Verify: widget visible on the dashboard after deploy with live values; `configctl
  wechatbridge.notify 'test'` delivers to WeChat.
- Commit `feat(plugin): dashboard widget + notify action`.

**Task 5.3 — deploy & live round-trip on the router** (~1 h)
- `sh scripts/deploy.sh root@192.168.30.1`; in GUI: Services → WeChat Bridge → enable → apply;
  `configctl wechatbridge.status` → JSON `ok:true`; QR login by scanning (real WeChat);
  `configctl wechatbridge.sendtext 'filehelper' 'hello from opnsense'`.
- Verify: message appears in WeChat file helper; `/ui/` shows status; syslog contains
  `wechatbridge` entries in `/var/log/wechatbridge/`.
- Commit `docs: deployment notes` (capture router ABI/version quirks found).

**Task 5.4 — release pipeline** (~40 min): `release.yml` (php lint, shell syntax, XML validation,
`cargo test`, guard-test for forbidden C deps, vmactions build → artifacts → Release on `v*` tags).
Verify: green run on main; tagged pre-release produces `os-wechat-bridge-0.1.0.pkg`.
Commit `ci: build + release pipeline`.

### Phase 6 — iLink facade (OpenClaw / Hermes / SDK clients)

**Task 6.1 — app credentials** (~30 min)
- `POST /api/v1/ilink/apps {"name":"hermes"}` → `{base_url, account_id, token}`; token =
  32-hex stored in `apps.json`; `GET` lists (no secret re-read), `DELETE /api/v1/ilink/apps/{name}`
  revokes. Facade auth: `Authorization: Bearer <app token or main API token>`.
- Commit `feat(facade): app credentials`.

**Task 6.2 — /ilink/bot/getupdates facade** (~90 min)
- Per-app cursor: opaque string `wbj1.<journal_seq>.<8hex sig>` (sig = hmac(api_token, name+seq)
  — clients treat it as opaque). Response shape mirrors upstream exactly:
  `{ret:0, msgs:[<verbatim journal raw Values with seq> cursor_seq], get_updates_buf:<minted>,
  longpolling_timeout_ms: 5000}`. Long-poll hold: await journal growth up to 25 s, then return
  empty with the same buf (empty polls echo the cursor — same semantics upstream clients already
  handle). A client sending an unknown/legacy upstream buf → treat as seq 0 replay from journal tail
  (log it). `msgs` carry `message_type` passthrough so clients' own filters behave identically.
```rust
async fn facade_getupdates(State(st): State<AppState>, Json(body): Json<Value>) -> Response {
    let app = facade_auth(&st, &body)?;                       // Bearer token → app id
    let seq = decode_buf(body.get("get_updates_buf"))?;       // minted cursor → journal seq
    let batch = st.journal.read_after(seq, 50).await;         // raw Values, verbatim
    let new_seq = batch.last().map(|m| m.seq).unwrap_or(seq);
    // hold up to 25 s if empty (bounded long poll; we never forward upstream cursors)
    Json(json!({"ret":0, "msgs": batch.msgs, "get_updates_buf": mint_buf(&st, app, new_seq),
                "longpolling_timeout_ms": 5000})).into_response()
}
```
- Tests: two fake apps, independent cursors, replay-after-restart, verbatim payload equality.
- Commit `feat(facade): journaled getupdates`.

**Task 6.3 — sendmessage/getconfig/sendtyping/getuploadurl/notifystart|stop facade** (~90 min)
- `sendmessage`: accept the upstream envelope verbatim → substitute `context_token` from contacts
  (keep client's if non-empty and fresh) → route through the engine's outbound gate (10-limit
  applies; if buffered respond `{ret:0}` **without** `message_id` + `errmsg:"buffered"` — clients
  treat no-message_id as retryable; document). Response: `{message_id, ret:0, errmsg:""}` on send.
  `client_id` passthrough = engine idempotency key.
- `getconfig`/`sendtyping`: forward to ilink module (typing ticket is per-bot-session; shared).
- `getuploadurl`: pass through to upstream (client uploads to CDN directly), **but** rewrite the
  response `aeskey` echo? (no — pass verbatim; the hex-string form is what clients send).
- `msg/notifystart|stop`: `{ret:0}` no-op (openclaw-only, no upstream counterpart needed by hermes).
- `get_bot_qrcode`/`get_qrcode_status`: if logged in → 409 `{"ret":-1,"errmsg":"already logged in via bridge; use POST /api/v1/ilink/apps"}`; if not → proxy to real endpoints (rare path).
- Tests: envelope translation table; a fake hermes-style client loop over the facade (poll → send)
  asserting delivery through the engine and journal replay.
- Commit `feat(facade): send/config/typing/upload`.

**Task 6.4 — client integration docs + acceptance** (~60 min)
- README: Hermes setup — set `WEIXIN_BASE_URL=http://<router>:9511`, `WEIXIN_ACCOUNT_ID=<from apps
  endpoint>`, `WEIXIN_TOKEN=<app token>` via config (token in config, **not** the account file, so
  the file's `base_url` cannot override — see adapter.py:825-852 precedence) ; OpenClaw — write
  `~/.openclaw/openclaw-weixin/accounts/<id>.json` `{"token":"<app token>","baseUrl":"http://<router>:9511","userId":"<ilink_user_id>"}`
  + register id in `accounts.json` (config `baseUrl` is ignored by openclaw — account file only);
  generic SDKs — point base URL, bearer = app token.
- Acceptance run: Hermes (or any iLink SDK you use) pointed at the bridge sends and receives a real
  DM; restart the client offline for 10 min, confirm journal replay on reconnect (cursor semantics).
- Commit `docs: facade client guides`.

### Phase 7 — Multi-account

Amended 2026-12-15 after code survey (Enabler: `Engine::new` already roots every store —
contacts, journal, pending, quotes, cursor — off the `data_dir` it is handed, so an account
root is just `<data_dir>/accounts/<account_id>/` with **no engine signature change**.
`account_id` = `Credentials.user_id`. Upstream limits are per bot token, so the per-account
gate/spacing comes free. The facade already proves per-app cursors over one journal; apps gain
an account binding and `getupdates` filters by it.)

**Task 7.1** — namespace all stores under `accounts/<account_id>/`; engine map
`HashMap<account_id, Engine>`; default account = first (config `WECHAT_DEFAULT_ACCOUNT`
override). Migration: on startup, legacy `<data_dir>/session.json` moves to
`accounts/<id>/session.json` (legacy read stays as fallback). Journal entries and SSE/webhook
payloads gain an additive `account` field (serde default `""` for old files).
(~90 min) Commit `feat(engine): multi-account layout`.

**Task 7.2** — `POST /api/v1/accounts` (start second QR), `GET /api/v1/accounts` (id, bot_id,
created_at, poll_running, default), `DELETE /api/v1/accounts/{id}[?purge=true]`,
`POST /api/v1/accounts/default {"account_id"}`; `?account_id=` **or `X-Wechat-Account`**
accepted on all v1 routes (default = default account); facade tokens bind to an account
(`POST /api/v1/ilink/apps {"name","account"}`; absent = all accounts, unchanged). `status`
gains `accounts: [...]`, top-level fields stay = default account. (~60 min) Commit
`feat(api): accounts`.

**Task 7.3** — GUI: account selector in index.volt + widget multi-line status. (~30 min)
Commit `feat(plugin): multi-account UI`.

SHIPPED 2026-12-15 (tasks 7.1–7.3): `d1a6d9d` multi-account layout,
`3851908` accounts API + scoping + facade binding, `84cee3a` UI. Follow-ups not built
(deliberate): per-account RBAC beyond the single API token, purge-by-UI (API/CLI only),
cross-account broadcast, account-scoped MCP tool params (MCP tools default the account).

### Phase 8 — Polish

- **8.1 markdown strip mode** (`markdown.rs`): per openclaw markdown-filter.ts — strip H5/H6,
  image syntax, CJK italics; keep fences/tables/bold/HR (WeChat renders those). Off by default.
- **8.2 quote store**: journal-backed `message_id → {text, media_path?}` (30 d / 10 k cap) to render
  inbound quotes as `[引用 <name>: <text>]` prefix on webhook payloads (muse/hermes behavior;
  outbound quotes are not possible upstream).
- **8.3 Range-resume media downloads** (muse ilink.py:128-231 pattern).
- **8.4 bot-spam-ticket bind-other-owner flow** (openclaw bot-spam-ticket.ts) — only if you actually
  need to bind the bot to another WeChat account's owner.
- **8.5 dashboard widget + README/AGENTS.md/llms.txt/CHANGELOG finalization; `v0.1.0` tag.**
- **8.6 (optional) Muse SDK adapter**: a `muse` consumer module in the daemon — inbound
  `message.received` → Muse SDK (`gadgets.muse.ai`, SDK token from config; see
  `reference/muse-in-wechat/index.ts`) → reply via the engine. Only if you actually run Muse;
  the external webhook adapter (§Consumer recipes) needs no daemon code.

## Acceptance criteria (v0.1.0)

1. `cargo test` + `cargo clippy -D warnings` green; forbidden-C-deps guard test green.
2. `sh scripts/build-freebsd.sh` produces a FreeBSD 14.4 ELF from macOS with no Docker/VM.
3. On the router: QR login from the GUI, send/receive round-trip with a real WeChat account,
   webhook received on a LAN host with valid HMAC, SSE replay after disconnect.
4. A yuuouu-style consumer works with only base-URL+token changes (`/api/send`, `/api/status`).
5. **smartone-aon end-to-end**: an SMS received on a SmarTone add-on number appears as a WeChat
   message via the bridge, and bursts >10 to one contact buffer + flush correctly (auto-flush on
   reply, or `/api/v1/pull`). The smartone-side `WechatClient` work happens in that repo.
6. (Optional, Phase 6) An iLink client (Hermes or SDK) polls `getupdates` and sends through the
   facade, including offline replay.
7. `/api/webhook/grafana` alert lands in WeChat as formatted text.
8. Reboot the router: daemon auto-starts, session resumes without re-scan, cursor continues.
9. Dashboard widget shows live status (dot + counters); `configctl wechatbridge.notify 'test'`
   delivers an OPNsense-originated message to WeChat; the plugin appears in the built-in Services
   dashboard widget and `/var/log/wechatbridge/` receives syslog entries.

## Risks & mitigations

| Risk | Mitigation |
|---|---|
| rustls-rustcrypto is pre-release (TLS for the bot token) | Validated live handshake; fallback documented in Task 0.3: (a) link FreeBSD base OpenSSL (`libssl.so.30` + headers exist in 14.4 base.txz, zero C build, runtime lib guaranteed) or (b) FreeBSD-VM CI builds with ring. swappable behind `Transport`. |
| iLink protocol drift (server changes) | All responses parsed tolerantly + raw Values journaled; facade replays verbatim; error fields `ret|errcode|code` all checked. |
| WeChat risk-control (bot account limits/bans) | Self-bind flow only (no spam-ticket tricks), humanlike spacing (300 ms default), 10-limit honored upstream-side, no reverse-engineered endpoints (no contacts/moments). Document: personal-use only. |
| Router flash wear | No SQLite; JSONL rotation, write-behind cursor (5 s), media TTL cleanup; data dir can be pointed at mounted storage via `data_dir`. |
| OPNsense ABI drift (FreeBSD 15) | build script keeps `ABI`/`FREEBSD_REL` env-overridable (stealth-tunnels pattern). |

## Open questions (flag before/while implementing)

1. Do you want the daemon to also keep-alive the session by polling even with zero consumers?
   (default: yes — poller runs whenever logged in; costs one long-poll connection).
2. Should `/api/v1/send` default `allow_buffer=true` (yuuouu parity) — planned yes.
3. Facade buffered-send response shape (`ret:0` w/o `message_id`) — confirm acceptable for the
   specific clients you plan to run (Hermes retries on next inbound; openclaw errors visibly).
4. ~~Widget priority~~ RESOLVED: dashboard widget is mandatory (Task 5.2), plus `notify` configd
   action for OPNsense-originated alerts.
5. smartone-aon delivery mode: wechat-only, or dual-delivery (WhatsApp + WeChat) with per-destination
   enable flags? Decided in the smartone repo; this bridge is agnostic.

## Ecosystem survey (2026-12-15) — parity check + follow-ups

Surveyed the 9 reference clones (all at upstream HEAD) plus the active GitHub iLink ecosystem
(openilink/openilink-hub ★1627, corespeed-io/wechatbot ★719, epiral/weixin-bot ★488,
qufei1993/cc-weixin ★155, Cp0204/WeClawBot-API ★72, anyhui/agent2wechat, lith0924/wechat-ilink-sdk-java,
photon-hq/wechat-ilink-client). Raw protocol: full parity confirmed — the 9 upstream endpoints
+ CDN upload/download pipeline are all implemented; no daemon exposes more of the protocol itself.

Verified NON-gaps (already in the daemon, cited): webhook schema adapters
grafana/github/uptimekuma/bark/generic (api/webhooks_adapters.rs), per-contact typing-ticket cache
with 540 s TTL + getconfig-on-miss (ilink/typing.rs, muse parity), QR auto-refresh ≤3
(ilink/login.rs), session restore on restart (main.rs), typing start/stop (api/send.rs
`state:start|stop`), inbound voice STT transcript (types.rs voice_item.text), CDN media
download/decrypt (ilink/media.rs), echo delivery confirmation, webhook HMAC signing, uint64 id
string parsing. Outbound voice static 400 is CORRECT (muse/hermes/openclaw all report upstream
accepts but silently drops; the Java SDK "voice support" fails the same way invisibly).

Landed from the survey (2026-12-15):
- yuuouu compat: `POST /api/send_voice` (SILK-only, native voice_item 16-bit/8 kHz, silent-drop
  caveat documented), `POST /api/send_reference` (`[引用:…]` text fallback with
  `native_reference:false, fallback:"text_quote"`), `GET /api/delivery?message_id=` (fixed-shape
  parity, stage by entry id or `out-{message_id}`).
- Protocol: `ilink/bot/msg/notifystart|notifystop` around the poll lifecycle (non-fatal).
- Alerts (wx-bot alerts.ts pattern): poller Unreachable/Recovered events (10 failed rounds,
  once per streak) + engine `send_alert` to `WECHAT_ALERT_TO` (default filehelper; empty
  disables) on session_expired / unreachable / recovered. Tokenless proactive send, bypasses
  gate + journal.
- Quote resolution (muse/openclaw pattern): `store/quotes.rs` (message_id → text/media_path +
  svr_id index, 2000-entry cap, 30-day TTL), inbound recording, fan-out payloads carry resolved
  `quoted_text` via the hermes shape ladder (cache → inline item text → title → `[引用: msg <id>]`).
- Acctweb real-name verification (openclaw pattern): `ilink/acctweb.rs` get_auth_url /
  query_auth_result; `QrLogin::start_with_ticket` POST `get_bot_qrcode` variant;
  `POST|GET /api/v1/qr/realname` fetch + poll; `qr/start` consumes the stored ticket.

Remaining refinements (from the four follow-ups, now mostly shipped):
- Quote `partial_text {start,end,startindex,endindex,quotemd5}` verification (openclaw
  partial-quote.ts) — we resolve whole-message text; substring quotes fall back to cache-full
  text without quotemd5 checking.
- Session-alert plumbing to the OPNsense GUI widget (bell icon on session_expired) — the bot
  self-alert ships; the GUI hook is Task 5.x territory.
- Delivery overflow compat fields return null (gate keeps stage only); wire real values if a
  consumer ever asks.
- SILK decode — SHIPPED via the vendored pure-Rust `silkr-core` codec
  (github.com/Oppenheymu/Silkr, MIT, bit-exact vs the Skype SDK oracle, no C
  toolchain). Inbound voice writes `<seq>-voice.wav` next to the `.silk`; the
  fan-out media payload gains `wav_path` + `audio {format, sample_rate,
  duration_ms}`. Failures are non-fatal — `.silk` and the STT transcript stay
  the source of truth.

Negative space (do NOT build): contacts browsing, group/room messaging, Moments — the iLink
bot protocol has no such endpoints and cannot read the main account's chats (muse-wechat-ilink-skill
SKILL.md:23,172; agent2wechat README "只服务绑定者本人"). Group/mention features seen in
WeChatFerry-class projects are Windows hook-based and out of scope by design.

## Execution

Hand off to implementation with the subagent-driven loop: execute phases in order, one task per
delegate run, with a review pass after Phases 1, 2/3, 5, and 6. Tasks are already sized for
2–5-minute-equivalent chunks with exact paths and verification commands. Phase 7 (multi-account)
executes next, locally, one task per commit.


