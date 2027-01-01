#!/usr/bin/env bash
# Launches the 256 MiB RAM / 64 KiB-page `qemu-system-ppc64` Linux VM (`ristretto-ps3-vm:latest`)
# to verify ELFv2 static musl + ELFv1 glibc binaries, `/dev/fb0`, `evdev`/`uinput`, ALSA `S16_BE`,
# and Shareware DOOM peak RSS with zero swap.
#
# Usage:
#   ./packaging/ps3/test-ps3-vm.sh [hw-only|full|smaps] [release|release-tests]
set -euo pipefail

if [ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ]; then
    cat <<'EOF'
Usage: test-ps3-vm.sh [hw-only|full|smaps] [profile]

Environment overrides:
  PS3_VM_TIMEOUT_SEC                 Host timeout for QEMU VM execution (default: 900)
  PS3_VM_XMX                         Java heap size in MiB for jpc_doom (default: 48)
  PS3_VM_JPC_MODE                    JPC boot mode: --doom|--freedos|--linux (default: --doom)
  RISTRETTO_JPC_HEADLESS_TIMEOUT_SEC Guest headless JPC timeout in seconds (default: 1800)
  PS3_JAVAC                          Path to javac for compiling Ps3Probe/Ps3HwProbe
EOF
    exit 0
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
MODE="${1:-full}"
PROFILE="${2:-release}"
TIMEOUT_SEC="${PS3_VM_TIMEOUT_SEC:-900}"
VM_XMX="${PS3_VM_XMX:-48}"
VM_JPC_MODE="${PS3_VM_JPC_MODE:---doom}"
VM_HEADLESS_SEC="${RISTRETTO_JPC_HEADLESS_TIMEOUT_SEC:-1800}"

case "$MODE" in
    full|hw-only|smaps) ;;
    *)
        echo "[error] Invalid mode '$MODE' (expected full, hw-only, or smaps)" >&2
        exit 2
        ;;
esac
case "$PROFILE" in
    ""|*[[:space:]]*)
        echo "[error] Invalid profile '$PROFILE'" >&2
        exit 2
        ;;
esac
case "$VM_JPC_MODE" in
    --doom|--freedos|--linux) ;;
    *)
        echo "[error] Invalid PS3_VM_JPC_MODE '$VM_JPC_MODE' (expected --doom, --freedos, or --linux)" >&2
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
if [ "$VM_XMX" -lt 16 ]; then
    echo "[error] PS3_VM_XMX must be >= 16 MiB (got '$VM_XMX')" >&2
    exit 2
fi

find_javac() {
    if [ -n "${PS3_JAVAC:-}" ] && [ -x "$PS3_JAVAC" ]; then
        echo "$PS3_JAVAC"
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
    for candidate in "$HOME"/.ristretto/*/*/bin/javac; do
        if [ -x "$candidate" ]; then
            echo "$candidate"
            return 0
        fi
    done
    return 1
}

if [ "$MODE" != "smaps" ]; then
    SMOKE_DIR="$REPO_ROOT/target/ps3-smoke"
    mkdir -p "$SMOKE_DIR"
    NEED_COMPILE=0
    for cls in Ps3Probe Ps3HwProbe; do
        src="$SCRIPT_DIR/${cls}.java"
        out="$SMOKE_DIR/${cls}.class"
        if [ ! -f "$out" ] || [ "$src" -nt "$out" ]; then
            NEED_COMPILE=1
            break
        fi
    done
    if [ "$NEED_COMPILE" -eq 1 ]; then
        if JAVAC_BIN="$(find_javac)"; then
            echo "[vm-host] Compiling Ps3Probe.java and Ps3HwProbe.java -> $SMOKE_DIR"
            "$JAVAC_BIN" --release 8 -d "$SMOKE_DIR" \
                "$SCRIPT_DIR/Ps3Probe.java" \
                "$SCRIPT_DIR/Ps3HwProbe.java"
        else
            echo "[error] Missing compiled smoke probes in $SMOKE_DIR and no javac found (set PS3_JAVAC or JAVA_HOME)" >&2
            exit 1
        fi
    fi
fi

LOG_FILE="$(mktemp)"
trap 'rm -f "$LOG_FILE"' EXIT

DOCKER_RC=0
docker run --rm \
    -v "$REPO_ROOT:/workspace" \
    ristretto-ps3-vm:latest \
    timeout "$TIMEOUT_SEC" qemu-system-ppc64 \
        -M pseries -cpu power7 -m 256M -smp 2 \
        -nographic -nodefaults -serial stdio -device bochs-display,romfile="" \
        -kernel /opt/ps3-vm/vmlinuz \
        -initrd /opt/ps3-vm/initrd.cpio.gz \
        -append "console=hvc0 rdinit=/init quiet PS3_VM_MODE=$MODE PS3_VM_PROFILE=$PROFILE PS3_VM_XMX=$VM_XMX PS3_VM_JPC_MODE=$VM_JPC_MODE RISTRETTO_JPC_HEADLESS_TIMEOUT_SEC=$VM_HEADLESS_SEC" \
        -virtfs local,path=/workspace,mount_tag=ws,security_model=none,id=ws \
    | tee "$LOG_FILE" || DOCKER_RC=$?

if [ "$DOCKER_RC" -ne 0 ]; then
    echo "[error] PS3 VM container/QEMU exited with status $DOCKER_RC" >&2
    exit "$DOCKER_RC"
fi

GUEST_RC="$(tr -d '\r' < "$LOG_FILE" | sed -n 's/^=== VM_TEST_EXIT_CODE=\([0-9][0-9]*\) ===$/\1/p' | tail -n 1)"
if [ -z "$GUEST_RC" ]; then
    echo "[error] Guest VM exited without emitting VM_TEST_EXIT_CODE" >&2
    exit 1
fi
if [ "$GUEST_RC" -ne 0 ]; then
    echo "[error] PS3 VM guest tests failed with exit code $GUEST_RC" >&2
fi
exit "$GUEST_RC"
