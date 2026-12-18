#!/usr/bin/env bash
# Build/run wechat-bridge with Apple Container (macOS 26+, Apple silicon).
set -euo pipefail
command -v container >/dev/null || { echo "Apple Container CLI not found (macOS 26+)" >&2; exit 1; }
IMAGE="${IMAGE:-wechat-bridge:local}"
if [ "${PULL:-0}" = "1" ]; then
  container image pull --arch arm64 "${IMAGE}"
else
  container build --arch arm64 -t "$IMAGE" -f Dockerfile .
fi
mkdir -p "${APPDATA:-$PWD/data}"
container delete --force wechat-bridge >/dev/null 2>&1 || true
container run --rm -d --name wechat-bridge --arch arm64 \
  -p "${PORT:-9511}:9511" \
  -e WECHAT_LISTEN=0.0.0.0:9511 \
  -e WECHAT_DATA_DIR=/var/lib/wechat-bridge \
  -v "${APPDATA:-$PWD/data}:/var/lib/wechat-bridge" \
  "$IMAGE"
echo "started wechat-bridge on port 9511"
