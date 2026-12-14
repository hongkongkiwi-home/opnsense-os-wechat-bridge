#!/usr/bin/env sh
# Cross-compile wechatbridge-daemon (Rust) for FreeBSD amd64 (OPNsense 26.x / FreeBSD 14.x)
# Works natively on macOS/Linux using rustup + rust-lld + a tiny cached FreeBSD 14.4 sysroot
# (no Docker, no GitHub Actions, no zig required), or natively on FreeBSD.
#
# The sysroot stays C-free: the crate has ZERO C dependencies (rustls + the
# RustCrypto provider; spike-proven 2026-12-14). `ring` / aws-lc-rs /
# aws-lc-sys / openssl-sys are forbidden deps — the guard test in
# daemon/tests/forbidden_deps.rs fails `cargo test` if they ever appear in
# daemon/Cargo.lock.
set -eu

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
TARGET="x86_64-unknown-freebsd"
OUT_DIR="$REPO_ROOT/dist"
OUT_BIN="$OUT_DIR/wechatbridge-daemon-freebsd-amd64"
SYSROOT_DIR="${FREEBSD_SYSROOT:-$REPO_ROOT/.freebsd-sysroot}"
FREEBSD_REL="${FREEBSD_REL:-14.4-RELEASE}"
BASE_TXZ_URL="https://download.freebsd.org/releases/amd64/${FREEBSD_REL}/base.txz"

mkdir -p "$OUT_DIR"

if [ "$(uname -s)" = "FreeBSD" ]; then
  echo "==> Building natively on FreeBSD..."
  cd "$REPO_ROOT/daemon"
  cargo build --release
  cp "target/release/wechatbridge-daemon" "$OUT_BIN"
  chmod +x "$OUT_BIN"
  ls -lh "$OUT_BIN"
  exit 0
fi

# Ensure Rust target is installed
if ! rustup target list --installed | grep -q "^${TARGET}$"; then
  echo "==> Installing Rust target ${TARGET}..."
  rustup target add "$TARGET"
fi

# Find rust-lld shipped with rustup toolchain
SYSROOT_HOST="$(rustc --print sysroot)"
RUST_LLD="$(find "$SYSROOT_HOST" -name 'rust-lld' -type f 2>/dev/null | head -n 1 || true)"
if [ -z "$RUST_LLD" ]; then
  echo "ERROR: rust-lld not found under $SYSROOT_HOST" >&2
  exit 1
fi

# Fetch minimal FreeBSD 14.4 linker sysroot (crt*.o + core shared libs) once and cache locally.
# Only linker artifacts are extracted — nothing here is compiled from C.
if [ ! -f "$SYSROOT_DIR/usr/lib/crt1.o" ] || [ ! -f "$SYSROOT_DIR/lib/librt.so.1" ]; then
  echo "==> Downloading minimal FreeBSD ${FREEBSD_REL} linker sysroot into ${SYSROOT_DIR}..."
  rm -rf "$SYSROOT_DIR"
  mkdir -p "$SYSROOT_DIR"
  curl -fL "$BASE_TXZ_URL" | tar -xJf - -C "$SYSROOT_DIR" \
    './usr/lib/crt*.o' \
    './usr/lib/Scrt*.o' \
    './usr/lib/libc.so*' \
    './usr/lib/libc_nonshared.a' \
    './usr/lib/libssp_nonshared.a' \
    './usr/lib/libm.so*' \
    './usr/lib/libthr.so*' \
    './usr/lib/libpthread.so*' \
    './usr/lib/librt.so*' \
    './usr/lib/libutil.so*' \
    './usr/lib/libgcc_s.so*' \
    './usr/lib/libcompiler_rt.a' \
    './usr/lib/libgcc.a' \
    './usr/lib/libexecinfo.so*' \
    './usr/lib/libelf.so*' \
    './usr/lib/libkvm.so*' \
    './usr/lib/libprocstat.so*' \
    './usr/lib/libmemstat.so*' \
    './usr/lib/libdevstat.so*' \
    './lib/libc.so*' \
    './lib/libm.so*' \
    './lib/librt.so*' \
    './lib/libthr.so*' \
    './lib/libutil.so*' \
    './lib/libgcc_s.so*' \
    './lib/libelf.so*' \
    './lib/libkvm.so*' \
    './lib/libdevstat.so*' \
    2>/dev/null || true

  if [ ! -f "$SYSROOT_DIR/usr/lib/crt1.o" ] || [ ! -f "$SYSROOT_DIR/lib/librt.so.1" ]; then
    echo "ERROR: Failed to extract FreeBSD sysroot from $BASE_TXZ_URL" >&2
    exit 1
  fi
fi

# Create tiny linker wrapper invoking rust-lld with FreeBSD PIE CRT objects (Scrt1/crti/crtbeginS...crtendS/crtn)
LINKER_WRAPPER="$SYSROOT_DIR/freebsd-lld.sh"
cat > "$LINKER_WRAPPER" <<EOF
#!/usr/bin/env sh
if [ "\${1:-}" = "-flavor" ]; then
  f1="\$1"; f2="\$2"; shift 2
  exec "$RUST_LLD" "\$f1" "\$f2" \\
    "$SYSROOT_DIR/usr/lib/Scrt1.o" \\
    "$SYSROOT_DIR/usr/lib/crti.o" \\
    "$SYSROOT_DIR/usr/lib/crtbeginS.o" \\
    "\$@" \\
    "$SYSROOT_DIR/usr/lib/crtendS.o" \\
    "$SYSROOT_DIR/usr/lib/crtn.o"
else
  exec "$RUST_LLD" \\
    "$SYSROOT_DIR/usr/lib/Scrt1.o" \\
    "$SYSROOT_DIR/usr/lib/crti.o" \\
    "$SYSROOT_DIR/usr/lib/crtbeginS.o" \\
    "\$@" \\
    "$SYSROOT_DIR/usr/lib/crtendS.o" \\
    "$SYSROOT_DIR/usr/lib/crtn.o"
fi
EOF
chmod +x "$LINKER_WRAPPER"

echo "==> Cross-compiling wechatbridge-daemon for ${TARGET} (FreeBSD ${FREEBSD_REL})..."
cd "$REPO_ROOT/daemon"
CARGO_TARGET_X86_64_UNKNOWN_FREEBSD_LINKER="$LINKER_WRAPPER" \
RUSTFLAGS="-C linker-flavor=ld.lld -C link-arg=--sysroot=${SYSROOT_DIR} -C link-arg=-L${SYSROOT_DIR}/usr/lib -C link-arg=-L${SYSROOT_DIR}/lib -C link-arg=--dynamic-linker=/libexec/ld-elf.so.1" \
  cargo build --release --target "$TARGET"

cp "target/${TARGET}/release/wechatbridge-daemon" "$OUT_BIN"
chmod +x "$OUT_BIN"
file "$OUT_BIN"
ls -lh "$OUT_BIN"
