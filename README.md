# os-wechat-bridge

OPNsense plugin + pure-Rust daemon (`wechatbridge-daemon`) that owns a WeChat
**iLink Bot API** session on the router (QR login) and exposes it via:

- Canonical REST + SSE + signed webhook API (`/api/v1/*`)
- WeChat-Bridge compatible routes (`/api/send`, `/api/status`, ...)
- iLink facade (`/ilink/bot/*`) so LAN clients share the router-hosted session

Pure Rust — zero C dependencies (rustls + RustCrypto provider), mandatory for
the FreeBSD cross-compile. See `docs/plan.md` for the full implementation plan.

```sh
sh scripts/build-freebsd.sh   # dist/wechatbridge-daemon-freebsd-amd64
sh scripts/build-pkg.sh       # staged FreeBSD package
```
