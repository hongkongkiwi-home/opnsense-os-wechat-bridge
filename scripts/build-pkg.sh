#!/bin/sh
# Build a native FreeBSD/OPNsense .pkg archive (os-wechat-bridge-0.1.0.pkg).
# Run on FreeBSD/OPNsense (uses `pkg create`), or stage the package tree on macOS/Linux.
set -eu

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
# Packages MUST carry FreeBSD:14:amd64 to install on the house routers
# (OPNsense 25.x — same pin as the release.yml VM). Hosts running a newer
# FreeBSD would otherwise auto-detect a mismatching ABI; require an explicit
# WECHATBRIDGE_ABI override to build for anything else.
ABI="${WECHATBRIDGE_ABI:-FreeBSD:14:amd64}"
DEFAULT_VERSION="$(awk -F= '/^PLUGIN_VERSION/ {gsub(/[ \t]/, "", $2); print $2; exit}' "$REPO_ROOT/Makefile" 2>/dev/null || echo 0.1.0)"
VERSION="${WECHATBRIDGE_VERSION:-${DEFAULT_VERSION:-0.1.0}}"
STAGE="$REPO_ROOT/dist/pkg-stage"
OUT_DIR="$REPO_ROOT/dist"

rm -rf "$STAGE"
mkdir -p "$STAGE/usr/local/bin" "$OUT_DIR"

if [ ! -f "$REPO_ROOT/dist/wechatbridge-daemon-freebsd-amd64" ]; then
  echo "ERROR: dist/wechatbridge-daemon-freebsd-amd64 not found. Run scripts/build-freebsd.sh first." >&2
  exit 1
fi

# Plugin MVC/service files arrive with Phase 5; stage them when present.
if [ -d "$REPO_ROOT/src/etc" ] && [ -d "$REPO_ROOT/src/opnsense" ]; then
  cp -R "$REPO_ROOT/src/etc" "$REPO_ROOT/src/opnsense" "$STAGE/usr/local/"
  chmod 0755 "$STAGE/usr/local/etc/rc.d/wechatbridge" \
             "$STAGE/usr/local/etc/rc.syshook.d/start/91-wechatbridge" \
             "$STAGE/usr/local/opnsense/scripts/OPNsense/WechatBridge/"* 2>/dev/null || true
else
  echo "==> WARNING: src/etc + src/opnsense not present yet (Phase 5); staging the daemon binary only."
fi

# Keep the staged plugin version file (Firmware page / /api/v1/status parity)
# in sync with the package version, whatever VERSION was resolved to.
VERSION_JSON="$STAGE/usr/local/opnsense/version/wechat-bridge"
if [ -f "$VERSION_JSON" ]; then
  sed -i '' "s/\"product_version\": \"[^\"]*\"/\"product_version\": \"${VERSION}\"/" "$VERSION_JSON" 2>/dev/null ||
    sed -i "s/\"product_version\": \"[^\"]*\"/\"product_version\": \"${VERSION}\"/" "$VERSION_JSON"
fi

install -m 0755 "$REPO_ROOT/dist/wechatbridge-daemon-freebsd-amd64" "$STAGE/usr/local/bin/wechatbridge-daemon"

# Generate pkg-plist from staged files
(cd "$STAGE" && find usr -type f | sed 's|^|/|' | sort) > "$STAGE/plist"

cat >"$STAGE/+MANIFEST" <<EOF
name: "os-wechat-bridge"
version: "${VERSION}"
origin: "net/os-wechat-bridge"
categories: ["net"]
licenses: ["BSD2CLAUSE"]
comment: "Always-on WeChat (iLink) bridge with a REST and SSE API"
www: "https://github.com/hongkongkiwi-home/opnsense-os-wechat-bridge"
maintainer: "andy@starship.nexus"
prefix: "/"
abi: "${ABI}"
desc: "OPNsense plugin that hosts an always-on WeChat iLink bridge on the router. The bundled pure-Rust daemon owns the QR-login session and exposes canonical REST + SSE + signed webhook routes, WeChat-Bridge compatible endpoints, and an iLink facade so LAN applications share one router-hosted session."
scripts: {
  post-install: "if [ -f /usr/local/etc/rc.d/configd ]; then /usr/local/etc/rc.d/configd restart; fi\nif [ -f /usr/local/opnsense/mvc/script/run_migrations.php ]; then /usr/local/opnsense/mvc/script/run_migrations.php OPNsense/WechatBridge; fi\nif [ -x /usr/local/sbin/configctl ]; then /usr/local/sbin/configctl template reload OPNsense/WechatBridge >/dev/null 2>&1 || true; /usr/local/sbin/configctl template reload OPNsense/Syslog >/dev/null 2>&1 || true; /usr/local/sbin/configctl syslog reload >/dev/null 2>&1 || true; fi\nif [ -f /usr/local/etc/rc.configure_plugins ]; then /usr/local/etc/rc.configure_plugins POST_INSTALL; fi\n/usr/local/etc/rc.syshook.d/start/91-wechatbridge --no-reconfigure >/dev/null 2>&1 || true"
  pre-deinstall: "[ -x /usr/local/etc/rc.d/wechatbridge ] && /usr/local/etc/rc.d/wechatbridge stop >/dev/null 2>&1 || true; rm -f /etc/rc.conf.d/wechatbridge"
  post-deinstall: "if [ -f /usr/local/etc/rc.configure_plugins ]; then /usr/local/etc/rc.configure_plugins POST_DEINSTALL; fi"
}
EOF

if command -v pkg >/dev/null 2>&1 && [ "$(uname -s)" = "FreeBSD" ]; then
  pkg create -M "$STAGE/+MANIFEST" -r "$STAGE" -p "$STAGE/plist" -o "$OUT_DIR"
  ls -lh "$OUT_DIR/os-wechat-bridge-${VERSION}.pkg"
else
  echo "==> Staged FreeBSD package manifest & plist in $STAGE (run on FreeBSD with 'pkg create' to emit .pkg)"
fi
