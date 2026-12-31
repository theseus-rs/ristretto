#!/usr/bin/env bash
# Launches the `qemu-system-mipsel -M malta` Linux VM (`ristretto-ps2-vm:latest`) at configurable
# RAM (`128M` PCSX2 TOOL parity or `32M` real PS2 parity, zero swap) to verify:
#   - Static MIPS II soft-float musl `java` & `jpc_doom` with live MIPS32/R5900 JIT
#   - `/dev/fb0` (32-bpp & 16-bpp), `/dev/uinput` DualShock 2 (`BTN_JOYSTICK`), ALSA `ioctl`, OSS `/dev/dsp`
#   - End-to-end JPC Shareware DOOM v1.9 boot & exact `VmHWM` / `/proc/pid/smaps` footprint
#
# Usage:
#   ./packaging/ps2/test-ps2-vm.sh [hw-only|full|smaps|probe32] [128M|32M]
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
MODE="${1:-full}"
VM_RAM="${2:-128M}"
TIMEOUT_SEC="${PS2_VM_TIMEOUT_SEC:-1200}"
VM_XMX="${PS2_VM_XMX:-32}"
VM_JPC_MODE="${PS2_VM_JPC_MODE:---doom}"
VM_HEADLESS_SEC="${RISTRETTO_JPC_HEADLESS_TIMEOUT_SEC:-1800}"
JDK_HOST="${PS2_JDK_HOST:-$HOME/.ristretto/linux-x64/25.0.5.1.2}"

if [ ! -f "$JDK_HOST/lib/modules" ]; then
    echo "[error] Unmodified little-endian JDK 25 not found at $JDK_HOST (set PS2_JDK_HOST)" >&2
    exit 1
fi

# Ensure Java probe classes exist for clean checkouts (`packaging/ps2/probes/*.java`).
PROBE_SRC_DIR="$SCRIPT_DIR/probes"
PROBE_OUT_DIR="$REPO_ROOT/target/ps2-smoke"
if [ -d "$PROBE_SRC_DIR" ]; then
    mkdir -p "$PROBE_OUT_DIR"
    NEED_JAVAC=0
    for src in "$PROBE_SRC_DIR"/*.java; do
        base="$(basename "$src" .java)"
        if [ ! -f "$PROBE_OUT_DIR/$base.class" ] || [ "$src" -nt "$PROBE_OUT_DIR/$base.class" ]; then
            NEED_JAVAC=1
            break
        fi
    done
    if [ "$NEED_JAVAC" -eq 1 ]; then
        JAVAC_BIN=""
        if [ -x "$JDK_HOST/bin/javac" ]; then
            JAVAC_BIN="$JDK_HOST/bin/javac"
        elif command -v javac >/dev/null 2>&1; then
            JAVAC_BIN="$(command -v javac)"
        fi
        if [ -z "$JAVAC_BIN" ]; then
            echo "[error] javac not found (checked $JDK_HOST/bin/javac and PATH)" >&2
            exit 1
        fi
        "$JAVAC_BIN" -d "$PROBE_OUT_DIR" "$PROBE_SRC_DIR"/*.java
    fi
fi

QEMU_MEM="$VM_RAM"
DISPLAY_ARGS=(-device "bochs-display,romfile=")
if [ "$VM_RAM" = "32M" ]; then
    # Debian's 6.1 4kc-malta kernel + initrd decompression requires >= 40 MiB physical RAM;
    # booting with `-m 48M` without bochs-display leaves ~32 MiB of usable zero-swap RAM.
    QEMU_MEM="48M"
    DISPLAY_ARGS=()
fi

exec docker run --rm \
    -v "$REPO_ROOT:/workspace" \
    -v "$JDK_HOST:/jdk25-le:ro" \
    ristretto-ps2-vm:latest \
    timeout "$TIMEOUT_SEC" qemu-system-mipsel \
        -M malta -cpu 24Kf -m "$QEMU_MEM" \
        -nographic -nodefaults -serial stdio \
        "${DISPLAY_ARGS[@]}" \
        -kernel /opt/ps2-vm/vmlinux \
        -initrd /opt/ps2-vm/initrd.cpio.gz \
        -append "console=ttyS0 rdinit=/init quiet PS2_VM_MODE=$MODE PS2_VM_RAM=$VM_RAM PS2_VM_XMX=$VM_XMX PS2_VM_JPC_MODE=$VM_JPC_MODE RISTRETTO_JPC_HEADLESS_TIMEOUT_SEC=$VM_HEADLESS_SEC" \
        -virtfs local,path=/workspace,mount_tag=ws,security_model=none,id=ws \
        -virtfs local,path=/jdk25-le,mount_tag=jdk,security_model=none,id=jdk
