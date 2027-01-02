#!/usr/bin/env bash
# Reproducible static MIPS II O32 soft-float musl build of `jpc_doom` and `java`
# targeting PlayStation 2 Emotion Engine (R5900) and generic MIPS32 Linux (`qemu-system-mipsel`).
#
# Uses custom target spec `packaging/ps2/mipsel-ps2-linux-musl.json` (`cpu = "mips2"`,
# `features = "+soft-float"`) so LLVM emits ZERO MIPS32 SPECIAL2 (`mul`/`clz`), ZERO MIPS32r2
# SPECIAL3 (`seb`/`seh`/`ext`/`ins`/`wsbh`), ZERO `rotr`/`rotrv`, and ZERO COP1/FPU instructions.
#
# Usage:
#   ./packaging/ps2/build-ps2-musl.sh
set -euo pipefail

if [ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ]; then
    cat <<'EOF'
Usage: build-ps2-musl.sh

Environment overrides:
  PS2_TARGET_DIR     Cargo target dir (default: target/ps2-musl)
  PS2_OUT_DIR        Output directory for stripped binaries (default: dist/ps2/bin/musl-static)
  PS2_LTO_MODE       Release LTO mode (default: thin)
  PS2_CODEGEN_UNITS  Release codegen units (default: 16)
EOF
    exit 0
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
TARGET_DIR="${PS2_TARGET_DIR:-target/ps2-musl}"
OUT_DIR="${PS2_OUT_DIR:-dist/ps2/bin/musl-static}"
LTO_MODE="${PS2_LTO_MODE:-thin}"
CGU="${PS2_CODEGEN_UNITS:-16}"

if [[ "$TARGET_DIR" = /* ]]; then
    TARGET_HOST_DIR="$TARGET_DIR"
else
    TARGET_HOST_DIR="$REPO_ROOT/$TARGET_DIR"
fi
if [[ "$OUT_DIR" = /* ]]; then
    OUT_HOST_DIR="$OUT_DIR"
else
    OUT_HOST_DIR="$REPO_ROOT/$OUT_DIR"
fi
mkdir -p "$OUT_HOST_DIR" "$TARGET_HOST_DIR"

CARGO_CACHE_ARGS=(-e CARGO_HOME=/ps2-target/.cargo-home)
HOST_CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
if [ -d "$HOST_CARGO_HOME/registry" ]; then
    mkdir -p "$TARGET_HOST_DIR/.cargo-home"
    CARGO_CACHE_ARGS+=(-v "$HOST_CARGO_HOME/registry:/ps2-target/.cargo-home/registry")
fi

docker run --rm \
    --user "$(id -u):$(id -g)" \
    -e HOME=/tmp \
    -v "$REPO_ROOT:/workspace" \
    -v "$TARGET_HOST_DIR:/ps2-target" \
    -v "$OUT_HOST_DIR:/ps2-out" \
    "${CARGO_CACHE_ARGS[@]}" \
    -w /workspace \
    -e RUSTUP_TOOLCHAIN=1.101.0 \
    -e RUSTC_BOOTSTRAP=1 \
    -e CC_mipsel_ps2_linux_musl=mipsel-musl-cc \
    -e AR_mipsel_ps2_linux_musl=llvm-ar \
    -e RANLIB_mipsel_ps2_linux_musl=llvm-ranlib \
    -e TARGET_CC=mipsel-musl-cc \
    -e CARGO_PROFILE_RELEASE_LTO="$LTO_MODE" \
    -e CARGO_PROFILE_RELEASE_CODEGEN_UNITS="$CGU" \
    -e CARGO_PROFILE_RELEASE_OPT_LEVEL=3 \
    -e CARGO_PROFILE_RELEASE_PANIC=abort \
    ristretto-ps2-dev:latest \
    bash -euo pipefail -c '
        RUSTFLAGS="-C target-feature=+crt-static -C link-self-contained=no -C link-arg=-static -C relocation-model=static" \
        cargo build --release \
            --target /workspace/packaging/ps2/mipsel-ps2-linux-musl.json \
            --target-dir /ps2-target \
            -Z build-std=std,panic_abort \
            -Z json-target-spec \
            -p jpc_doom -p ristretto_java \
            --no-default-features \
            --features "jpc_doom/gui-fbdev,jpc_doom/gui-x11-soft,jpc_doom/audio-alsa-ioctl,ristretto_java/gui-fbdev,ristretto_java/gui-x11-soft,ristretto_java/audio-alsa-ioctl"

        BIN_DIR="/ps2-target/mipsel-ps2-linux-musl/release"

        echo "=== Auditing unstripped ELFs for strict R5900 ISA compliance ==="
        python3 /workspace/packaging/ps2/audit-r5900-elf.py "$BIN_DIR/jpc_doom" "$BIN_DIR/java"

        echo "=== Stripping and staging into /ps2-out ==="
        mipsel-linux-gnu-strip -o /ps2-out/jpc_doom "$BIN_DIR/jpc_doom"
        mipsel-linux-gnu-strip -o /ps2-out/java "$BIN_DIR/java"
        chmod +x /ps2-out/jpc_doom /ps2-out/java
        ls -lh /ps2-out/jpc_doom /ps2-out/java
        file /ps2-out/jpc_doom /ps2-out/java
    '
