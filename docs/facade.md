# iLink facade — client guides (Hermes / OpenClaw / generic SDKs)

The facade is the `/ilink/*` surface that emulates the upstream iLink Bot API
(`ilinkai.weixin.qq.com`) against the bridge's own session. **The bridge owns
the session**: clients never QR-login through it — they mint per-client
credentials and poll/send like a bot SDK would. Reference clients
(`hermes/weixin/adapter.py`, `openclaw/src/api/api.ts`, `muse/ilink.py`,
`acp/src/weixin/*`) work unmodified; wire shapes mirror upstream and errors
always answer `{"ret":-1,"errmsg":…}` (clients check `ret`).

## 1. Mint credentials (`POST /api/v1/ilink/apps`)

Authenticate with the main API token (the one from
`/var/db/wechat-bridge/api-token` or `WECHAT_TOKEN`):

```sh
curl -s -X POST http://<router>:9511/api/v1/ilink/apps \
  -H "Authorization: Bearer $BRIDGE_TOKEN" \
  -d '{"name":"hermes"}'
```

```json
{"ok":true,"name":"hermes",
 "base_url":"http://192.168.1.1:9511",
 "account_id":"wxid_xxx@im.wechat",
 "token":"<32-hex app token>"}
```

- `base_url` — the address clients point at (derived from the daemon's
  configured listen address). A wildcard listen (`0.0.0.0`/`::`) renders as
  `http://<router>:9511` with a `hint` field telling you to substitute the
  router's LAN address.
- `account_id` — the `ilink_user_id` of the logged-in WeChat account; this is
  the `userId`/`WEIXIN_ACCOUNT_ID` clients ask for.
- `token` — shown exactly once. `GET /api/v1/ilink/apps` lists names and
  creation times but **never returns tokens**; `DELETE /api/v1/ilink/apps/{name}`
  revokes the credential and its cursor.

Names match `[A-Za-z0-9_-]{1,32}`; duplicates answer HTTP 409.

## 2. Facade endpoints

All `/ilink/*` routes accept `Authorization: Bearer <app token>` or
`X-Api-Token: <app token>` (the main API token also works) and sit behind
the same CIDR allow-list as the REST API. The facade gate is
**header-only**: `?token=` is rejected (401) so app tokens never land in
proxy logs — `/api/v1` still accepts `?token=`. Facade business errors
answer HTTP 200/4xx/5xx with the upstream
`ret`/`errmsg` envelope — check `ret` first.

| Endpoint | Method | Behavior |
|---|---|---|
| `/ilink/bot/getupdates` | POST | Journaled replay (below). |
| `/ilink/bot/sendmessage` | POST | Text sends through the engine's outbound path (10-limit, idempotency, spacing). |
| `/ilink/bot/getconfig` | POST | Verbatim passthrough (typing ticket; per bot session). |
| `/ilink/bot/sendtyping` | POST | Verbatim passthrough. |
| `/ilink/bot/getuploadurl` | POST | Fail fast: `{"ret":-1,"errmsg":"media not supported via facade; upload+send via POST /api/v1/send/{image|video|file}"}`. Media goes through the canonical `/api/v1/send/{image\|video\|file}` routes with the plaintext bytes. |
| `/ilink/bot/msg/notifystart` `/ilink/bot/msg/notifystop` (+ `/ilink/msg/notifystart` `/ilink/msg/notifystop`) | POST | `{"ret":0,"errmsg":""}` no-ops (openclaw lifecycle pings; the daemon already drives the upstream notify endpoints around its own poll loop). |
| `/ilink/bot/get_bot_qrcode` | GET/POST | HTTP 409 `{"ret":-1,"errmsg":"already logged in via bridge; use POST /api/v1/ilink/apps"}`. When no session exists, the real upstream endpoint is proxied verbatim (rare path — recovery logins happen on the router GUI). |
| `/ilink/bot/get_qrcode_status` | GET/POST | Same gate; proxy honors `qrcode` and optional `verify_code`. |

Unknown `/ilink/*` paths answer `{"ret":-1,"errmsg":"not found"}`.

## 3. `getupdates` — cursors and offline replay

Request (first poll sends an empty buf):

```sh
curl -s -X POST http://<router>:9511/ilink/bot/getupdates \
  -H "Authorization: Bearer $APP_TOKEN" \
  -d '{"get_updates_buf":""}'
```

Response mirrors upstream:

```json
{"ret":0,
 "msgs":[{ "seq": 12, "message_id": 18446744073709551000, "from_user_id":"…@im.wechat",
           "message_type":1, "message_state":2, "item_list":[…], "context_token":"…", "…":"verbatim upstream JSON" }],
 "get_updates_buf":"wbj1.12.1a2b3c4d",
 "longpolling_timeout_ms":25000}
```

Semantics (identical to the upstream contract clients already implement):

- **Treat `get_updates_buf` as opaque.** It encodes a journal seq plus an
  HMAC; the daemon verifies it on receipt. A tampered, foreign, or
  legacy-upstream buf is logged and treated as a first poll — replay starts
  from the beginning of the retained journal (clients dedupe by `message_id`
  as they already do for upstream redeliveries).
- **Only persist the buf when it differs from what you sent.** Empty polls
  echo the same buf.
- Each `msgs[]` entry is the **verbatim upstream message JSON** with the
  journal `seq` stamped at top level. Only `message_type == 1` (user
  messages) replay; the bridge's own bot echoes never appear inbound.
- At most **50 entries per response**; page forward by sending the returned
  buf back.
- When nothing new exists the daemon **holds the request up to 25 s**
  (long poll) and then returns the empty echo.
  `longpolling_timeout_ms` echoes the **actual hold budget** (25000) —
  use it as the client abort timeout for the poll.
- **Offline replay:** a client that was down collects everything published
  while it was away on its next poll — the cursor names the last consumed
  journal seq. Retention is the inbound journal cap (5 MB × 2 generations,
  `inbound.jsonl` + `.1`); entries rotated away are gone, so poll at
  least daily for full fidelity.

## 4. `sendmessage` — the buffered-send contract

Send the upstream envelope verbatim:

```sh
curl -s -X POST http://<router>:9511/ilink/bot/sendmessage \
  -H "Authorization: Bearer $APP_TOKEN" \
  -d '{"msg":{"from_user_id":"","to_user_id":"peer@im.wechat",
             "client_id":"hermes-0197","message_type":2,"message_state":2,
             "item_list":[{"type":1,"text_item":{"text":"hi"}}]},
      "base_info":{"channel_version":"2.2.0"}}'
```

- `context_token` may be omitted — the bridge **always** substitutes the
  freshest token learned from the target contact's record. A
  client-supplied `context_token` is never read or forwarded; the
  contact's fresh record wins unconditionally (stale tokens are never
  sent upstream).
- `client_id` is the **idempotency key**: re-posting the same `client_id`
  returns the original outcome without re-sending. Reuse it across retries
  of one logical send; never across different sends.
- Responses:
  - sent → `{"message_id":"12345","ret":0,"errmsg":""}` — `message_id` is a
    **string** on this wire.
  - buffered (contact hit the 10-consecutive-message limit) →
    `{"ret":0,"errmsg":"buffered"}` with **no `message_id`**. Contract: treat
    a missing `message_id` as retryable — the entry sits in the bridge's
    pending queue and flushes when the user replies or on
    `POST /api/v1/pull {"to":…}`. Retrying with the SAME `client_id` is safe
    (idempotent); with a new one it would queue a duplicate.
  - refused/failed → `{"ret":-1,"errmsg":"…"}` — deterministic refusals
    (unknown contact, media items, idempotency conflict, hard send failure)
    all answer `ret:-1`. `ret:-2` is reserved for throttle-shaped outcomes
    and is not produced by the facade.
- **How reference clients read a buffered send** (`ret:0` without
  `message_id`):

  | Client | `ret:0` + no `message_id` |
  |---|---|
  | hermes | buffered **= success**; the entry sits in the bridge's pending queue |
  | openclaw | success without an id — no retry, no error |
  | muse | surfaced as a **visible SEND_FAILED**; the bridge still flushes the entry later (on the user's reply or `POST /api/v1/pull {"to":…}`), so a muse-side resend would duplicate |

- **Never auto-retry an ambiguous send** (transport timeout): the bridge
  already implements the no-retry rule; clients should surface the failure.
- Text only: `item_list` entries with non-text items answer
  `ret:-1`. Media goes through the canonical
  `POST /api/v1/send/image|video|file` with the plaintext
  bytes (the facade's `getuploadurl` fails fast), or upload to the CDN
  directly and deliver via the canonical API.

## 5. Client setup

### Hermes (`hermes/weixin/adapter.py`)

Set the three environment/config values — via **config**, not the account
file: `adapter.py` lets the account file's `base_url` override the config
(precedence at adapter.py:825-852), and the account file on disk still
points at `ilinkai.weixin.qq.com`, which would bypass the bridge.

```
WEIXIN_BASE_URL=http://<router>:9511
WEIXIN_ACCOUNT_ID=<account_id from /api/v1/ilink/apps>
WEIXIN_TOKEN=<app token>
```

### OpenClaw (`openclaw-weixin`)

OpenClaw ignores the config-level `baseUrl` — the **account file only**.
Write `~/.openclaw/openclaw-weixin/accounts/<id>.json`:

```json
{"token":"<app token>","baseUrl":"http://<router>:9511","userId":"<account_id>"}
```

…and register `<id>` in `~/.openclaw/openclaw-weixin/accounts.json`.

### Generic iLink SDK

Point the SDK's base URL at `http://<router>:9511` and use the app token as
the bearer. Keep the upstream poll loop semantics (cursor rule above, 2 s →
30 s retry ladder, `-14` = session stale → alert and pause). Headers such as
`X-WECHAT-UIN` / `iLink-App-*` are accepted and ignored — the bridge sends
its own upstream headers from the hosted session.
