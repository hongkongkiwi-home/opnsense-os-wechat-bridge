#!/bin/sh
# 1-line self-contained installer for OPNsense WeChat Bridge (run directly on OPNsense as root).
# Usage:
#   fetch -o - https://raw.githubusercontent.com/hongkongkiwi-selfhosted/opnsense-os-wechat-bridge/main/scripts/install.sh | sh
set -eu

REPO="${WECHATBRIDGE_REPO:-hongkongkiwi-selfhosted/opnsense-os-wechat-bridge}"
BRANCH="${WECHATBRIDGE_BRANCH:-main}"
WORKDIR="$(mktemp -d /tmp/wechatbridge_install.XXXXXX)"
trap 'rm -rf "$WORKDIR"' EXIT

echo "==> Downloading OPNsense WeChat Bridge ($REPO@$BRANCH)..."
TARBALL_URL="https://github.com/${REPO}/archive/refs/heads/${BRANCH}.tar.gz"
if command -v curl >/dev/null 2>&1; then
  curl -fsSL "$TARBALL_URL" -o "$WORKDIR/repo.tar.gz"
else
  fetch -o "$WORKDIR/repo.tar.gz" "$TARBALL_URL"
fi

tar -xzf "$WORKDIR/repo.tar.gz" -C "$WORKDIR"
SRC_DIR="$(find "$WORKDIR" -maxdepth 1 -type d -name "${REPO##*/}-*" | head -n 1)"
if [ -z "$SRC_DIR" ]; then
  echo "ERROR: Could not locate extracted repository directory" >&2
  exit 1
fi

echo "==> Installing OPNsense MVC/GUI/rc.d/template plugin files..."
cp -R "$SRC_DIR/src/etc" "$SRC_DIR/src/opnsense" /usr/local/

echo "==> Installing wechatbridge-daemon (FreeBSD amd64)..."
if [ -f "$SRC_DIR/dist/wechatbridge-daemon-freebsd-amd64" ]; then
  install -m 0755 "$SRC_DIR/dist/wechatbridge-daemon-freebsd-amd64" /usr/local/bin/wechatbridge-daemon
else
  echo "WARNING: Prebuilt daemon binary not found in tarball; building natively with cargo..."
  (cd "$SRC_DIR/daemon" && cargo build --release && install -m 0755 target/release/wechatbridge-daemon /usr/local/bin/wechatbridge-daemon)
fi

chmod 0755 /usr/local/etc/rc.d/wechatbridge \
           /usr/local/etc/rc.syshook.d/start/92-wechatbridge \
           /usr/local/opnsense/scripts/OPNsense/WechatBridge/*.php \
           /usr/local/opnsense/scripts/OPNsense/WechatBridge/*.sh 2>/dev/null || true

echo "==> Registering plugin with OPNsense (configd, migrations, templates, cache flush)..."
[ -f /usr/local/etc/rc.d/configd ] && /usr/local/etc/rc.d/configd restart
[ -f /usr/local/opnsense/mvc/script/run_migrations.php ] && /usr/local/opnsense/mvc/script/run_migrations.php OPNsense/WechatBridge
[ -x /usr/local/sbin/configctl ] && /usr/local/sbin/configctl template reload OPNsense/WechatBridge >/dev/null 2>&1 || true
[ -f /usr/local/etc/rc.configure_plugins ] && /usr/local/etc/rc.configure_plugins POST_INSTALL
/usr/local/etc/rc.syshook.d/start/92-wechatbridge

echo "==> Done! Open OPNsense GUI -> Services -> Messaging Bridges -> WeChat"
