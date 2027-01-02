#!/usr/bin/env bash
# Launches the `qemu-system-mipsel -M malta` Linux VM (`ristretto-ps2-vm:latest`) at configurable
# RAM (`128M` PCSX2 TOOL parity or `32M` real PS2 parity, zero swap) to verify:
#   - Static MIPS II soft-float musl `java` & `jpc_doom` with live MIPS32/R5900 JIT
#   - `/dev/fb0` (32-bpp & 16-bpp), `/dev/uinput` DualShock 2 (`BTN_JOYSTICK`), ALSA `ioctl`, OSS `/dev/dsp`
#   - End-to-end JPC Shareware DOOM v1.9 boot & exact `VmHWM` / `/proc/pid/smaps` footprint
#
# Usage:
#   ./packaging/ps2/test-ps2-vm.sh [hw-only|doom|full|smaps|probe32] [128M|32M]
set -euo pipefail

if [ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ]; then
    cat <<'EOF'
Usage: test-ps2-vm.sh [hw-only|doom|full|smaps|probe32] [128M|32M]

Environment overrides:
  PS2_VM_TIMEOUT_SEC                 Host timeout for QEMU VM execution (default: 1200)
  PS2_VM_XMX                         Java heap size in MiB for jpc_doom (default: 32; min: 12)
  PS2_VM_JPC_MODE                    JPC boot mode: --doom|--freedos|--linux (default: --doom)
  RISTRETTO_JPC_HEADLESS_TIMEOUT_SEC Guest headless JPC timeout in seconds (default: 1800)
  PS2_JDK_HOST                       Host path to unmodified little-endian JDK 25 runtime
  PS2_JAVAC                          Path to javac for compiling Ps2Probe/Ps2HwProbe
  PS2_VM_MUSL_DIR                    Guest path to musl-static binaries (optional)
  PS2_VM_JAR                         Guest path to jpc-doom.jar (optional)
EOF
    exit 0
fi

if [ "$#" -gt 2 ]; then
    echo "[error] Too many arguments (expected at most 2: [mode] [128M|32M])" >&2
    exit 2
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
MODE="${1:-full}"
VM_RAM="${2:-128M}"
TIMEOUT_SEC="${PS2_VM_TIMEOUT_SEC:-1200}"
VM_XMX="${PS2_VM_XMX:-32}"
VM_JPC_MODE="${PS2_VM_JPC_MODE:---doom}"
VM_HEADLESS_SEC="${RISTRETTO_JPC_HEADLESS_TIMEOUT_SEC:-1800}"
JDK_HOST="${PS2_JDK_HOST:-$HOME/.ristretto/linux-x64/25.0.5.1.2}"
VM_MUSL_DIR="${PS2_VM_MUSL_DIR:-}"
VM_JAR="${PS2_VM_JAR:-}"

case "$MODE" in
    hw-only|doom|full|smaps|probe32) ;;
    *)
        echo "[error] Invalid mode '$MODE' (expected hw-only, doom, full, smaps, or probe32)" >&2
        exit 2
        ;;
esac
case "$VM_RAM" in
    128M|32M) ;;
    *)
        echo "[error] Invalid VM RAM '$VM_RAM' (expected 128M or 32M)" >&2
        exit 2
        ;;
esac
case "$VM_JPC_MODE" in
    --doom|--freedos|--linux) ;;
    *)
        echo "[error] Invalid PS2_VM_JPC_MODE '$VM_JPC_MODE' (expected --doom, --freedos, or --linux)" >&2
        exit 2
        ;;
esac
for num_var in TIMEOUT_SEC VM_XMX VM_HEADLESS_SEC; do
    val="${!num_var}"
    if ! [[ "$val" =~ ^[0-9]+$ ]] || [ "$val" -le 0 ]; then
        echo "[error] $num_var must be a positive integer (got '$val')" >&2
        exit 2
    fi
done
if [ "$VM_XMX" -lt 12 ]; then
    echo "[error] PS2_VM_XMX must be >= 12 MiB (got '$VM_XMX')" >&2
    exit 2
fi

APPEND_EXTRA=""
if [ -n "$VM_MUSL_DIR" ]; then
    if ! [[ "$VM_MUSL_DIR" =~ ^/[A-Za-z0-9._/+-]+$ ]]; then
        echo "[error] Invalid PS2_VM_MUSL_DIR '$VM_MUSL_DIR' (must be an absolute guest path without whitespace)" >&2
        exit 2
    fi
    APPEND_EXTRA="$APPEND_EXTRA PS2_VM_MUSL_DIR=$VM_MUSL_DIR"
fi
if [ -n "$VM_JAR" ]; then
    if ! [[ "$VM_JAR" =~ ^/[A-Za-z0-9._/+-]+$ ]]; then
        echo "[error] Invalid PS2_VM_JAR '$VM_JAR' (must be an absolute guest path without whitespace)" >&2
        exit 2
    fi
    APPEND_EXTRA="$APPEND_EXTRA PS2_VM_JAR=$VM_JAR"
fi

if [ ! -f "$JDK_HOST/lib/modules" ]; then
    echo "[error] Unmodified little-endian JDK 25 not found at $JDK_HOST (set PS2_JDK_HOST)" >&2
    exit 1
fi

find_javac() {
    if [ -n "${PS2_JAVAC:-}" ] && [ -x "$PS2_JAVAC" ]; then
        echo "$PS2_JAVAC"
        return 0
    fi
    if [ -x "$JDK_HOST/bin/javac" ]; then
        echo "$JDK_HOST/bin/javac"
        return 0
    fi
    if [ -n "${JAVA_HOME:-}" ] && [ -x "$JAVA_HOME/bin/javac" ]; then
        echo "$JAVA_HOME/bin/javac"
        return 0
    fi
    if command -v javac >/dev/null 2>&1; then
        command -v javac
        return 0
    fi
    return 1
}

# Ensure Java probe classes exist for modes that run Ps2Probe / Ps2HwProbe.
if [ "$MODE" != "smaps" ] && [ "$MODE" != "doom" ]; then
    PROBE_SRC_DIR="$SCRIPT_DIR/probes"
    PROBE_OUT_DIR="$REPO_ROOT/target/ps2-smoke"
    mkdir -p "$PROBE_OUT_DIR"
    NEED_JAVAC=0
    for cls in Ps2Probe Ps2HwProbe; do
        src="$PROBE_SRC_DIR/${cls}.java"
        out="$PROBE_OUT_DIR/${cls}.class"
        if [ ! -f "$src" ]; then
            echo "[error] Missing probe source file: $src" >&2
            exit 1
        fi
        if [ ! -f "$out" ] || [ "$src" -nt "$out" ]; then
            NEED_JAVAC=1
            break
        fi
    done
    if [ "$NEED_JAVAC" -eq 1 ]; then
        if JAVAC_BIN="$(find_javac)"; then
            echo "[vm-host] Compiling Ps2Probe.java and Ps2HwProbe.java -> $PROBE_OUT_DIR"
            "$JAVAC_BIN" --release 8 -d "$PROBE_OUT_DIR" \
                "$PROBE_SRC_DIR/Ps2Probe.java" \
                "$PROBE_SRC_DIR/Ps2HwProbe.java"
        else
            echo "[error] Missing compiled smoke probes in $PROBE_OUT_DIR and no javac found (set PS2_JAVAC or PS2_JDK_HOST)" >&2
            exit 1
        fi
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

LOG_FILE="$(mktemp)"
trap 'rm -f "$LOG_FILE"' EXIT

DOCKER_RC=0
docker run --rm \
    -v "$REPO_ROOT:/workspace" \
    -v "$JDK_HOST:/jdk25-le:ro" \
    ristretto-ps2-vm:latest \
    timeout "$TIMEOUT_SEC" qemu-system-mipsel \
        -M malta -cpu 24Kf -m "$QEMU_MEM" \
        -nographic -nodefaults -serial stdio \
        "${DISPLAY_ARGS[@]}" \
        -kernel /opt/ps2-vm/vmlinux \
        -initrd /opt/ps2-vm/initrd.cpio.gz \
        -append "console=ttyS0 rdinit=/init quiet PS2_VM_MODE=$MODE PS2_VM_RAM=$VM_RAM PS2_VM_XMX=$VM_XMX PS2_VM_JPC_MODE=$VM_JPC_MODE RISTRETTO_JPC_HEADLESS_TIMEOUT_SEC=$VM_HEADLESS_SEC${APPEND_EXTRA}" \
        -virtfs local,path=/workspace,mount_tag=ws,security_model=none,id=ws \
        -virtfs local,path=/jdk25-le,mount_tag=jdk,security_model=none,id=jdk \
    | tee "$LOG_FILE" || DOCKER_RC=$?

if [ "$DOCKER_RC" -ne 0 ]; then
    echo "[error] PS2 VM container/QEMU exited with status $DOCKER_RC" >&2
    exit "$DOCKER_RC"
fi

GUEST_RC="$(tr -d '\r' < "$LOG_FILE" | sed -n 's/^=== PS2_VM_EXIT_CODE=\([0-9][0-9]*\) ===$/\1/p' | tail -n 1)"
if [ -z "$GUEST_RC" ]; then
    echo "[error] Guest VM exited without emitting PS2_VM_EXIT_CODE" >&2
    exit 1
fi
if [ "$GUEST_RC" -ne 0 ]; then
    echo "[error] PS2 VM guest tests failed with exit code $GUEST_RC" >&2
fi
exit "$GUEST_RC"
