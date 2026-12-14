# Consumer guide — wechat-bridge

Every consumer integrates over the same HTTP API — there are no special
endpoints per consumer. Default listen address: `0.0.0.0:9511`
(`WECHAT_LISTEN`). All examples below are copy-paste: set the two
environment variables first.

```sh
BASE=http://127.0.0.1:9511
TOKEN=$(cat /var/db/wechat-bridge/api-token)   # 0600, written on first run
```

`/api/v1/*` routes take `Authorization: Bearer <token>`; the yuuouu
compat routes (`/api/send`, `/api/push`, …) also accept `?token=<token>`
in the query string.

---

## Recipe 1 — Muse hook (webhook in, reply out)

Muse (or any AI assistant) subscribes to the daemon's webhook and replies
over the API. Rapid-message merging, typing indicators, the 10-message
per-contact limit and buffering are the bridge's job.

**Subscribe:** point the daemon at your hook endpoint:

```sh
WECHAT_WEBHOOK_URL=http://127.0.0.1:7080/hook      # your receiver
WECHAT_WEBHOOK_SECRET=…                            # optional; defaults to the API token
```

Every event arrives as one signed JSON POST. Verify authenticity, then
read the fields:

```sh
# inside your receiver (illustrative shell): verify then inspect
curl -s $BASE/api/v1/status >/dev/null  # (receiver side is a plain HTTP server)
```

A `message.received` payload:

```json
{
  "source": "wechat-bridge",
  "event": "message.received",
  "account_id": "wxid_…",
  "from_user": "user-1@im.wechat.com",
  "from_name": "Alice",
  "text": "hello bridge",
  "msg_type": 1,
  "message_id": 1001,
  "reference": null,
  "media": null,
  "timestamp": 1737000000,
  "is_command": false
}
```

Headers: `x-wb-event: message.received`,
`x-wb-signature: sha256=<hex HMAC-SHA256(secret, raw body)>`. Verify with:

```sh
printf '%s' "$RAW_BODY" | openssl dgst -sha256 -hmac "$SECRET" -hex
# compare against x-wb-signature (after the "sha256=" prefix)
```

**Reply** to the sender (the bridge owns context tokens — proactive
pushes are plain sends too):

```sh
curl -s -X POST "$BASE/api/v1/send" \
  -H "Authorization: Bearer $TOKEN" \
  -H "content-type: application/json" \
  -d '{"to": "Alice", "text": "here is your answer"}'
```

```json
{"ok": true, "message_id": 42, "delivery_stage": "direct",
 "stage": {"direct": {"message_id": 42}}}
```

`delivery_stage` is `direct` or `accepted_unconfirmed` (acked without a
message id — surfaced, never retried). If the contact hit the
10-consecutive-message limit you still get **HTTP 200**:

```json
{"ok": true, "buffered": true, "entry_id": "b7e6…",
 "blocked_reason": "quota_10", "delivery_stage": "buffered"}
```

Log it and move on — the message flushes when the user replies (or via
`POST /api/v1/pull`). Never retry a buffered send.

**Command filter:** when `WECHAT_BUILTIN_COMMANDS=1`, inbound
`/help`, `/uid`, `/pull`, `/status` are answered by the daemon itself and
the webhook payload is marked `"is_command": true` plus `command` and
`args` fields, so your pipeline can skip them. Unknown `/commands` and
plain text fan out untouched (still `is_command: true` for any `/`-led
text, with the `command`/`args` split).

### Watchdog (any consumer)

Poll status and alert on drift:

```sh
curl -s -H "Authorization: Bearer $TOKEN" "$BASE/api/v1/status" | jq '{logged_in, last_poll_at, last_error, uptime_s}'
```

Healthy means `"logged_in": true` with a fresh `last_poll_at`; watch
`last_error` for `session.expired` aftermath. The same alert-class events
(`session.expired`, `login`, `logout`, `delivery.buffered`) also arrive on
the webhook and on `GET /api/v1/events` (SSE).

### hook-definition.json template

Adapted from `reference/muse-wechat-ilink-skill/references/hook-definition.json`
(same schema; the file-based batch contract is replaced by webhook + API
reply). Fill in the `<…>` placeholders:

```json
{
  "delivery": { "surface": "side_chat", "to": "<DELIVERY_CHAT_ID>" },
  "enabled": false,
  "id": "wechat-bridge-hook",
  "poll_interval_secs": 5,
  "presentation_locale": "en-US",
  "prompt": "You were woken by the wechat-bridge webhook. POST /api/v1/send {\"to\": <from_user>, \"text\": …} replies to the sender; the bridge owns context tokens, message merging and buffering. Skip payloads with is_command true. A 200 {buffered:true} reply is normal under burst load — log it, never retry. Lead with the conclusion; one composed reply per burst, 2-3 short bubbles max. On session.expired or a watchdog miss (GET /api/v1/status logged_in false), tell the owner once in this side chat that a QR re-login is needed.",
  "script_path": "<HOOK_WRAPPER_SCRIPT_ABSOLUTE_PATH>",
  "script_timeout_secs": 600,
  "version": 1
}
```

---

## Recipe 2 — Pull consumer (cursor over the journal)

For agents that can't hold an SSE connection: own a cursor, poll, reply.

```sh
AFTER=0
while true; do
  PAGE=$(curl -s -H "Authorization: Bearer $TOKEN" \
    "$BASE/api/v1/messages?after_seq=$AFTER&limit=50")
  echo "$PAGE" | jq -r '.messages[] | "\(.seq) \(.from_name // .from): \(.text // "<media>")"'
  NEXT=$(echo "$PAGE" | jq '.messages[-1].seq // 0')
  [ "$NEXT" -gt "$AFTER" ] && AFTER=$NEXT
  sleep 2
done
```

Response shape (entries strictly after the cursor, oldest first,
at-least-once — the consumer owns the cursor):

```json
{"ok": true,
 "messages": [{"seq": 1, "ts": 1737000000, "from": "user-1@im.wechat.com",
               "from_name": "Alice", "msg_type": 1, "text": "hi",
               "message_id": 1001}],
 "has_more": false}
```

Optional `media` and `reference` fields appear when the message has
attachments or a quote. Reply with the same `/api/v1/send` call as
Recipe 1. Flush stuck buffered messages for one contact on demand:

```sh
curl -s -X POST "$BASE/api/v1/pull" \
  -H "Authorization: Bearer $TOKEN" \
  -H "content-type: application/json" \
  -d '{"to": "Alice"}'
```

```json
{"ok": true, "to": "user-1@im.wechat.com",
 "flushed": [{"entry_id": "b7e6…", "message_id": 77,
              "delivery_stage": "pulled", "stage": {"pulled": {"message_id": 77}}}],
 "stopped_reason": null}
```

`stopped_reason` is `"quota_10"` (with empty `flushed`) until the contact
replies and resets the per-contact limit.

---

## Recipe 3 — yuuouu async-reply (compat route)

Existing yuuouu integrations keep their contract: webhook POST → process
→ `POST /api/send` with `to = from_user`. Query params work as a
fallback, and `?token=` auth is accepted:

```sh
curl -s -X POST "$BASE/api/send" \
  -H "Authorization: Bearer $TOKEN" \
  -H "content-type: application/json" \
  -d '{"to": "Alice", "title": "提醒", "text": "该喝水了"}'
```

`title` and `text` compose into one bubble (`title\ntext`). Add
`request_id` for idempotent retries — a replay returns the original
result. Unknown contacts answer yuuouu's exact error:

```json
{"ok": false, "error": "找不到联系人「老婆」。对方需先给你发过消息才会出现在联系人列表中"}
```

Quick-push GET style (`/api/push`, qinglong/ntfy/bark):

```sh
curl -s "$BASE/api/push?to=Alice&title=备份&text=done&token=$TOKEN"
```

**Multicast caveat:** `to` accepts a comma list
(`"to": "Alice, Bob"`), but the top-level `ok` is **not an aggregate** —
a single success flips it. Always inspect `results`:

```json
{"ok": true, "summary": "成功 1/2",
 "results": [{"to": "Alice", "ok": true, "message_id": 42, "delivery_stage": "direct"},
             {"to": "Bob", "ok": false, "error": "…"}]}
```

---

## Agent consumers: prefer MCP

With `WECHAT_MCP_ENABLED=1` the daemon serves an MCP server at
`POST /mcp` (own bearer token: `WECHAT_MCP_TOKEN`, or the generated
`<data_dir>/mcp-token`; separate from the REST token). Agents should use
it instead of raw curl — same operations, permission-gated and typed:
`bridge_status`, `list_contacts`, `get_messages`, `get_delivery`,
`send_text`, `send_media`, `send_typing`, `flush_pending`,
`qr_login_start`, `qr_login_status`, `qr_login_verify`, `logout`.

A muse-in-wechat / Muse SDK adapter (Phase 8.6) will wrap this same API
for the Muse client; the recipes above are its contract.
