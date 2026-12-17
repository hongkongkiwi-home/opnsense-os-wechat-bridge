#!/bin/sh
# configd glue for the OPNsense os-wechat-bridge plugin.
#
# Every data-plane action (status, qr, send, …) runs in Rust via
# `wechatbridge-daemon ctl …` directly from actions_wechatbridge.conf.
# This script exists only for what the platform requires in shell:
# reconfigure = Jinja template reload + start/stop the rc.d service.
set -eu

ACTION="${1:-reconfigure}"
RC="/usr/local/etc/rc.d/wechatbridge"

reconfigure() {
    if [ -x /usr/local/sbin/configctl ]; then
        /usr/local/sbin/configctl template reload OPNsense/WechatBridge >/dev/null 2>&1 || true
        /usr/local/sbin/configctl template reload OPNsense/Syslog >/dev/null 2>&1 || true
    fi
    # The freshly rendered rc.conf.d decides whether the daemon should run.
    # shellcheck disable=SC1091
    if [ -f /etc/rc.conf.d/wechatbridge ]; then
        . /etc/rc.conf.d/wechatbridge
    fi
    if [ -x "$RC" ]; then
        if [ "${wechatbridge_enable:-NO}" = "YES" ]; then
            "$RC" restart </dev/null >/dev/null 2>&1 || "$RC" start </dev/null >/dev/null 2>&1 || true
        else
            "$RC" stop </dev/null >/dev/null 2>&1 || true
        fi
    fi
    echo '{"ok":true,"action":"reconfigure"}'
}

case "$ACTION" in
    reconfigure) reconfigure ;;
    *)
        echo "{\"ok\":false,\"error\":\"unknown action: ${ACTION}\"}"
        exit 1
        ;;
esac
