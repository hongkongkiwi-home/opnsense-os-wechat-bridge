#!/usr/bin/env sh
# Deploy OPNsense WeChat Bridge plugin + Rust daemon to an OPNsense host over SSH.
# Usage: ./scripts/deploy.sh [root@192.168.30.1]
set -eu

HOST="${1:-root@192.168.30.1}"
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
BIN="$REPO_ROOT/dist/wechatbridge-daemon-freebsd-amd64"

if [ ! -f "$BIN" ]; then
    echo "FreeBSD binary not found at $BIN — attempting to build..."
    "$SCRIPT_DIR/build-freebsd.sh"
fi

CTL_DIR="$(mktemp -d /tmp/wechatbridge-deploy.XXXXXX)"
CTL_SOCK="$CTL_DIR/ssh.sock"
SSH_OPTS="-o ControlMaster=auto -o ControlPath=$CTL_SOCK -o ControlPersist=60"
trap 'ssh -o ControlPath="$CTL_SOCK" -O exit "$HOST" >/dev/null 2>&1 || true; rm -rf "$CTL_DIR"' EXIT

if [ -d "$REPO_ROOT/src" ]; then
    echo "==> Syncing OPNsense PHP/XML/Volt/rc.d/template plugin files to $HOST:/usr/local/ ..."
    COPYFILE_DISABLE=1 tar --no-xattrs --no-mac-metadata --uid 0 --gid 0 --uname root --gname wheel -C "$REPO_ROOT/src" -cf - etc opnsense | \
        ssh $SSH_OPTS "$HOST" "tar --no-same-owner --no-same-permissions -C /usr/local -xf -"
else
    echo "==> No src/ plugin tree yet (daemon-only project): deploying the daemon binary only"
fi

echo "==> Installing executable scripts & Rust daemon binary..."
scp -o ControlPath="$CTL_SOCK" "$BIN" "$HOST:/usr/local/bin/wechatbridge-daemon.new"
ssh $SSH_OPTS "$HOST" /bin/sh <<'EOF'
chown root:wheel /usr/local/etc /usr/local/opnsense/mvc/app/controllers/OPNsense /usr/local/bin/wechatbridge-daemon.new 2>/dev/null || true
chmod 0755 \
    /usr/local/bin/wechatbridge-daemon.new \
    /usr/local/etc/rc.d/wechatbridge \
    /usr/local/etc/rc.syshook.d/start/91-wechatbridge \
    /usr/local/opnsense/scripts/OPNsense/WechatBridge/* 2>/dev/null || true
mv -f /usr/local/bin/wechatbridge-daemon.new /usr/local/bin/wechatbridge-daemon
EOF

echo "==> Running OPNsense plugin registration, migrations, template reload, and cache flush..."
ssh $SSH_OPTS "$HOST" /bin/sh <<'EOF'
if [ ! -d /usr/local/opnsense/mvc/app/controllers/OPNsense/WechatBridge ] \
   && [ ! -f /usr/local/etc/rc.syshook.d/start/91-wechatbridge ]; then
    echo "==> Plugin integration not provisioned on this host; skipping configd/migrations/syshook"
    exit 0
fi
if [ -f /usr/local/etc/rc.d/configd ]; then
    /usr/local/etc/rc.d/configd restart
fi
if [ -f /usr/local/opnsense/mvc/script/run_migrations.php ]; then
    /usr/local/opnsense/mvc/script/run_migrations.php OPNsense/WechatBridge
fi
if [ -x /usr/local/sbin/configctl ]; then
    /usr/local/sbin/configctl template reload OPNsense/WechatBridge >/dev/null 2>&1 || true
fi
if [ -f /usr/local/etc/rc.configure_plugins ]; then
    /usr/local/etc/rc.configure_plugins POST_INSTALL
fi
if [ -f /usr/local/etc/rc.syshook.d/start/91-wechatbridge ]; then
    /usr/local/etc/rc.syshook.d/start/91-wechatbridge --no-reconfigure
fi
EOF

echo "==> Done! Open OPNsense GUI -> Services -> WeChat Bridge"
