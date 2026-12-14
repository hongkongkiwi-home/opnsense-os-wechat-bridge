# os-wechat-bridge

OPNsense plugin + pure-Rust daemon (`wechatbridge-daemon`) that owns a WeChat
**iLink Bot API** session on the router (QR login) and exposes it via:

- Canonical REST + SSE + signed webhook API (`/api/v1/*`)
- WeChat-Bridge compatible routes (`/api/send`, `/api/status`, ...)
- iLink facade (`/ilink/bot/*`) so LAN clients share the router-hosted session

Pure Rust — zero C dependencies (rustls + RustCrypto provider), mandatory for
the FreeBSD cross-compile. See `docs/plan.md` for the full implementation plan.

## Connect in OPNsense

1. Open **Services → Messaging Bridges → WeChat → Settings**. Enable the bridge, review the listen address and port (default `0.0.0.0:9511`) and select **Save & Apply**.
2. On **Overview**, choose **Generate QR code**. In WeChat, tap **+ → Scan**, scan the code and confirm on your phone. Enter the verification code if prompted.
3. Send a **Text message** to a user ID or a remark without spaces. Choose **Notification** to use the saved Notify Target. If WeChat queues the message, check **Queued messages** before sending again.
4. Use **API & webhooks** to copy the API token or test a configured webhook. Check **Logs** for connection problems. If the session expires, link again from **Overview**.

## Endpoint map

| Scope | Routes | Auth |
|---|---|---|
| Canonical API | `/api/v1/*` — status, QR login, send, messages, contacts, delivery, events (SSE), webhooks, `ilink/apps` facade credentials | API token (`Bearer`/`X-Api-Token`/`?token=`) + CIDR |
| yuuouu compat | `/api/*` | API token; `GET /api/status` open, as upstream |
| iLink facade | `/ilink/bot/getupdates`, `/ilink/bot/sendmessage`, `/ilink/bot/getconfig`, `/ilink/bot/sendtyping`, `/ilink/bot/getuploadurl`, `/ilink/*/notifystart|stop`, `/ilink/bot/get_bot_qrcode(+status)` — see `docs/facade.md` | Facade app token or API token |
| MCP | `POST /mcp` (`WECHAT_MCP_ENABLED=1`) | MCP token |
| Unauthenticated | `/healthz`, `/ui`, `/media/*` | — |

```sh
sh scripts/build-freebsd.sh   # dist/wechatbridge-daemon-freebsd-amd64
sh scripts/build-pkg.sh       # staged FreeBSD package
```

## Notifications (`configctl wechatbridge.notify`)

The daemon can push a WeChat message to a fixed recipient — handy for router
alerts from cron jobs or shell scripts. OPNsense's notification pipeline
(`/usr/local/etc/inc/notices.inc`, System → Settings → Notifications) does not
accept plugin backends, so the bridge exposes a configd action instead; wire
it through the standard cron scheduler:

1. Set **Notify Target** under **Services → Messaging Bridges → WeChat → Settings** (a contact name or user
   ID; default is WeChat's file-transfer assistant `filehelper`).
2. System → Settings → Cron → add a job:
   - Command: `/usr/local/sbin/configctl`
   - Parameters: `wechatbridge notify "nightly health ping: router is alive"`
3. From scripts/shells the same call is
   `configctl wechatbridge notify 'text'`; the one-line JSON answer
   (`{"ok":true,…}`) is the delivery receipt.

Nightly-health-ping example (direct crontab style):

```
0 5 * * * root /usr/local/sbin/configctl wechatbridge notify 'nightly health ping' >/dev/null 2>&1
```

## yuuouu WeChat-Bridge compatibility (`/api/*`)

The `/api/*` routes mirror the yuuouu WeChat-Bridge surface so existing
integrations (qinglong, ntfy, luci-app-wechatpush, Bark-style posters) keep
working unchanged. Every route requires the API token (same three spellings
as `/api/v1`) and sits behind the same CIDR allow-list — the one exception is
`GET /api/status`, unauthenticated exactly as upstream ships it. Deliberate
deltas (checked against upstream integrations, which match on `ok`/`error`
presence, not message text):

- Unknown-contact sends answer
  `{"ok":false,"error":"找不到联系人「x」。对方需先给你发过消息才会出现在联系人列表中"}`
  with HTTP 400 — the upstream string, preserved verbatim.
- 401 answers `{"ok":false,"error":"not logged in"}` (English) instead of
  `未登录`; the unauthorized-token envelope stays `{"error":"unauthorized"}`.
- There is no default-contact fallback: yuuouu sends to a remembered last
  recipient when `to` is omitted; this bridge always requires `to`
  (multicast comma lists supported).
- `markdown=true|normalize` are accepted and sent verbatim (render modes are
  a Phase 8 concern); `markdown=plain` maps to the canonical `strip`.
- `POST /api/logout` answers the canonical JSON envelope instead of yuuouu's
  302-to-`/` web redirect.
- `/api/events` is live-only SSE with `{"event":…,"data":…}` frames — no
  journal replay (upstream has none either); replay-capable SSE lives at
  `/api/v1/events`.
- Single-account build: `bot_id` parameters are accepted and ignored;
  `/api/contacts?all=1` returns the same payload as without it.
