<div align="center">

# os-wechat-bridge

**Always-on pure-Rust WeChat (iLink Bot API) bridge for OPNsense, with QR login, REST + SSE API, signed webhooks, and an optional MCP endpoint.**

<p>
  <a href="https://github.com/hongkongkiwi-selfhosted/opnsense-os-wechat-bridge/actions/workflows/release.yml"><img src="https://github.com/hongkongkiwi-selfhosted/opnsense-os-wechat-bridge/actions/workflows/release.yml/badge.svg" alt="CI Status" /></a>
  <a href="https://github.com/hongkongkiwi-selfhosted/opnsense-os-wechat-bridge/releases/latest"><img src="https://img.shields.io/github/v/release/hongkongkiwi-selfhosted/opnsense-os-wechat-bridge?label=release" alt="Latest Release" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-BSD--2--Clause-blue.svg" alt="License: BSD-2-Clause" /></a>
  <img src="https://img.shields.io/badge/OPNsense-24%20%2F%2025%20%2F%2026-D94F00.svg" alt="OPNsense 24 / 25 / 26" />
  <img src="https://img.shields.io/badge/FreeBSD-14%20amd64-AB2B28.svg" alt="FreeBSD 14 amd64" />
</p>

<p>
  <a href="#installation">Installation</a> ·
  <a href="#connect-in-opnsense">Connect</a> ·
  <a href="#building-from-source">Building</a> ·
  <a href="#endpoint-map">API</a> ·
  <a href="#documentation">Documentation</a> ·
  <a href="#related-opnsense-plugins">Related</a>
</p>

</div>

---

OPNsense plugin (`os-wechat-bridge`, v0.1.0) + pure-Rust daemon (`wechatbridge-daemon`) that owns a WeChat **iLink Bot API** session on the router (QR login) and exposes it via:

- Canonical REST + SSE + signed webhook API (`/api/v1/*`)
- WeChat-Bridge compatible routes (`/api/send`, `/api/status`, ...)
- iLink facade (`/ilink/bot/*`) so LAN clients share one router-hosted session without per-app QR logins
- Optional permission-gated MCP server (`POST /mcp`) for downstream AI agents
- OPNsense Web UI (**Services → Messaging Bridges → WeChat**), dashboard widget, syslog integration, and CLI/`configctl` notifications

Pure Rust — zero C dependencies (`rustls` + RustCrypto provider, enforced by [`daemon/tests/forbidden_deps.rs`](daemon/tests/forbidden_deps.rs)), mandatory for the FreeBSD cross-compile. See [docs/plan.md](docs/plan.md) for the full implementation plan.

Part of the [`hongkongkiwi-selfhosted`](https://github.com/hongkongkiwi-selfhosted) OPNsense plugin collection.

## Installation

### Via `opnsense-packages` (once published)

`os-wechat-bridge` is registered in the unified [`hongkongkiwi-selfhosted/opnsense-packages`](https://github.com/hongkongkiwi-selfhosted/opnsense-packages) FreeBSD package repository, but **no `v*` release tag has been published yet** so it is not live in the pkg catalog yet.

Once the first `v*` `.pkg` release is tagged and published, bootstrap the repository on OPNsense (as `root`) and install the plugin with `pkg`:

```sh
fetch -o /tmp/bootstrap.sh https://github.com/hongkongkiwi-selfhosted/opnsense-packages/releases/latest/download/bootstrap.sh && sh /tmp/bootstrap.sh
pkg install os-wechat-bridge
```

### Installing today (pre-release)

Until a tagged `.pkg` release is published, use one of the two working methods below:

1. **Cross-compile and deploy over SSH** from macOS or Linux (requires Rust 1.95+ via `rustup`; no Docker or C toolchain required):

   ```sh
   ./scripts/deploy.sh root@<opnsense-host>
   ```

   [`scripts/deploy.sh`](scripts/deploy.sh) runs [`scripts/build-freebsd.sh`](scripts/build-freebsd.sh) if `dist/wechatbridge-daemon-freebsd-amd64` is not present, syncs `src/` and the daemon binary to `/usr/local/`, restarts `configd`, runs migrations/templates, and registers the plugin.

2. **Install a built `.pkg`** from the `wechatbridge-freebsd-amd64` artifact produced by the [GitHub Actions workflow](.github/workflows/release.yml) (or built on FreeBSD 14 amd64):

   ```sh
   pkg add -f os-wechat-bridge-0.1.0.pkg
   ```

> **Note on [`scripts/install.sh`](scripts/install.sh):** Because `dist/` is gitignored, running `scripts/install.sh` directly on OPNsense falls back to compiling `daemon/` natively with `cargo`, which requires a Rust 1.95+ toolchain on the router. Prefer `scripts/deploy.sh` or a built `.pkg` instead.

## Connect in OPNsense

1. Open **Services → Messaging Bridges → WeChat → Settings**. Enable the bridge, review the listen address and port (default `0.0.0.0:9511`) and select **Save & Apply**.
2. On **Overview**, choose **Generate QR code**. In WeChat, tap **+ → Scan**, scan the code and confirm on your phone. Enter the verification code if prompted.
3. Send a **Text message** to a user ID or a remark without spaces. Choose **Notification** to use the saved Notify Target. If WeChat queues the message, check **Queued messages** before sending again.
4. Use **API & webhooks** to copy the API token or test a configured webhook. Check **Logs** for connection problems. If the session expires, link again from **Overview**.

By default, state and the auto-generated API token (`0600`) are stored under `/var/db/wechat-bridge/` (`/var/db/wechat-bridge/api-token`).

## Building from source

```sh
sh scripts/build-freebsd.sh   # dist/wechatbridge-daemon-freebsd-amd64 (x86_64-unknown-freebsd)
sh scripts/build-pkg.sh       # stages dist/pkg-stage/ (emits dist/os-wechat-bridge-0.1.0.pkg on FreeBSD)
```

Run the Rust test suite (including the forbidden C-dependency guard):

```sh
cd daemon && cargo test
```

Use **Tools** to browse known contacts and recent messages, look up a delivery ID, create or revoke iLink app tokens, or copy the MCP token. Contact, message and delivery views follow the default identity shown in **Overview**. Each iLink app can use one linked account or all linked accounts.

In **Settings → Session recovery**, set the interval for retrying an expired session and choose the recipient for automatic session alerts. The **Notify Target** under **Messages and notifications** still controls manual and scheduled notifications. If WeChat asks for real-name verification, open the verification section next to the QR controls and follow the link before generating another QR code.

Image, video and file uploads are available through the daemon API.

## Endpoint map

| Scope | Routes | Auth |
|---|---|---|
| Canonical API | `/api/v1/*` — status, QR login (`/qr/start`, `/qr/realname`, `/qr/status`, `/qr/verify`, `/logout`), send (`/send`, `/send/{kind}`, `/typing`, `/pull`), messages, contacts, delivery, events (SSE), `/webhook/test`, `/ilink/apps` facade credentials | API token (`Authorization: Bearer`, `X-Api-Token`, or `?token=`) + CIDR allow-list |
| yuuouu compat | `/api/*` — `/send`, `/push`, `/send_image`, `/send_video`, `/send_file`, `/send_voice`, `/send_reference`, `/delivery`, `/typing`, `/contacts`, `/events`, `/accounts/*`, `/logout`, `/webhook[/{schema}]`, `/status` | API token + CIDR allow-list (`GET /api/status` requires no token, matching upstream, but still sits behind the CIDR allow-list) |
| iLink facade | `/ilink/bot/getupdates`, `/ilink/bot/sendmessage`, `/ilink/bot/getconfig`, `/ilink/bot/sendtyping`, `/ilink/bot/getuploadurl`, `/ilink/bot/msg/notifystart\|stop` (+ `/ilink/msg/notifystart\|stop`), `/ilink/bot/get_bot_qrcode`, `/ilink/bot/get_qrcode_status` — see [docs/facade.md](docs/facade.md) | Header-only (`Bearer` or `X-Api-Token`; `?token=` rejected) facade app token or API token + CIDR allow-list |
| MCP | `POST /mcp` (`WECHAT_MCP_ENABLED=1`) | Dedicated MCP token (`WECHAT_MCP_TOKEN` / `<data_dir>/mcp-token`) + optional MCP CIDR allow-list + tool preset (`readonly`/`agent`/`full`) |
| Unauthenticated | `/healthz`, `/ui`, `/media/*` | No token (still subject to the global CIDR allow-list) |

## Notifications

The daemon can push a WeChat message to a fixed recipient — handy for router alerts from cron jobs or shell scripts. OPNsense's built-in notification pipeline (`/usr/local/etc/inc/notices.inc`, System → Settings → Notifications) does not accept plugin backends, so the bridge exposes both a direct CLI subcommand and a `configd` action instead:

1. Set **Notify Target** under **Services → Messaging Bridges → WeChat → Settings** (a contact name or user ID; default is WeChat's file-transfer assistant `filehelper`).
2. From scripts or root crontabs, call the daemon CLI directly with plain text (optional `--to <contact>` overrides Notify Target); the one-line JSON answer (`{"ok":true,…}`) is the delivery receipt:

   ```sh
   /usr/local/bin/wechatbridge-daemon ctl notify --text 'nightly health ping: router is alive'
   ```

   Nightly-health-ping example (direct crontab style):

   ```cron
   0 5 * * * root /usr/local/bin/wechatbridge-daemon ctl notify --text 'nightly health ping' >/dev/null 2>&1
   ```

3. If calling through `configctl`, pass **standard Base64-encoded UTF-8** text — the `notify` action in [`actions_wechatbridge.conf`](src/opnsense/service/conf/actions.d/actions_wechatbridge.conf) invokes `--text-b64` so free text never passes through `configd`'s root-shell `%s` interpolation:

   ```sh
   /usr/local/sbin/configctl wechatbridge notify "$(printf '%s' 'nightly health ping' | openssl base64 -A)"
   ```

   You can also send a quick test notification from **Services → Messaging Bridges → WeChat → Overview**.

## yuuouu WeChat-Bridge compatibility (`/api/*`)

The `/api/*` routes mirror the yuuouu WeChat-Bridge surface so existing integrations (qinglong, ntfy, luci-app-wechatpush, Bark-style posters) keep working unchanged. Every route requires the API token (same three spellings as `/api/v1`) and sits behind the same CIDR allow-list — the one exception is `GET /api/status`, which skips the token check exactly as upstream ships it (while still honoring the CIDR allow-list). Deliberate deltas (checked against upstream integrations, which match on `ok`/`error` presence, not message text):

- Unknown-contact sends answer `{"ok":false,"error":"找不到联系人「x」。对方需先给你发过消息才会出现在联系人列表中"}` with HTTP 400 — the upstream string, preserved verbatim.
- 401 answers `{"ok":false,"error":"not logged in"}` (English) instead of `未登录`; the unauthorized-token envelope is `{"ok":false,"error":"unauthorized"}`.
- There is no default-contact fallback: yuuouu sends to a remembered last recipient when `to` is omitted; this bridge always requires `to` (multicast comma lists supported).
- `markdown=true|normalize|plain` are accepted; `plain` is recognized for the planned `strip` mode, while text is currently sent verbatim (render modes are a Phase 8 concern).
- `POST /api/logout` answers the canonical JSON envelope instead of yuuouu's 302-to-`/` web redirect.
- `/api/events` is live-only SSE with `{"event":…,"data":…}` frames — no journal replay (upstream has none either); replay-capable SSE lives at `/api/v1/events`.

## Documentation

- [docs/consumers.md](docs/consumers.md) — API recipes, signed webhook verification, buffering semantics, and built-in commands
- [docs/facade.md](docs/facade.md) — iLink facade client guides (Hermes, OpenClaw, and generic SDKs)
- [docs/plan.md](docs/plan.md) — Architecture, protocol notes, and phased implementation plan

## TrueNAS / Docker

Also packaged as a TrueNAS SCALE app in [`truenas-packages`](https://github.com/hongkongkiwi-selfhosted/truenas-packages/tree/main/apps/wechat-bridge): container image `ghcr.io/hongkongkiwi-selfhosted/opnsense-os-wechat-bridge` built from this repository's `Dockerfile`.

## Related OPNsense Plugins

Part of the [`hongkongkiwi-selfhosted`](https://github.com/hongkongkiwi-selfhosted) OPNsense plugin collection:

- **[`opnsense-packages`](https://github.com/hongkongkiwi-selfhosted/opnsense-packages)** — Unified signed FreeBSD/OPNsense `pkg` repository.
- **[`os-whatsapp-bridge`](https://github.com/hongkongkiwi-selfhosted/opnsense-os-whatsapp-bridge)** — Always-on WhatsApp bridge with REST + SSE API and signed webhooks.
- **[`os-rustpbx`](https://github.com/hongkongkiwi-selfhosted/opnsense-os-rustpbx)** — Managed RustPBX SIP PBX and WebRTC registrar plugin for OPNsense.

## License

BSD 2-Clause License — see [LICENSE](LICENSE).
