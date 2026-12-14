# AGENTS.md — os-wechat-bridge

- Binary: `daemon/` crate → `wechatbridge-daemon`; env prefix `WECHAT_`;
  default listen `0.0.0.0:9511`; data dir `/var/db/wechat-bridge` (0700).
- **Zero C dependencies** — no `ring` / `aws-lc-*` / `openssl-sys`; TLS is
  rustls + rustls-rustcrypto. A guard test fails `cargo test` if they appear
  in `Cargo.lock`. Keep `Cargo.lock` tracked. The vendored
  `daemon/vendor/silkr-core` SILK decoder is pure Rust (`#![no_std]`,
  `#![forbid(unsafe_code)]`, zero deps) — no C toolchain involved.
- One commit per plan task; `cargo test && cargo clippy -- -D warnings` before
  every commit. Plan of record: `docs/plan.md`.
- Reference upstream clones live in `reference/` (gitignored, do not commit).
- Scripts: `build-freebsd.sh` (cross-compile), `build-pkg.sh`, `deploy.sh`,
  `install.sh`. House conventions copied from the sibling OPNsense plugins.
