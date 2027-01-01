#!/usr/bin/env bash
# PlayStation 3 Linux launcher for Ristretto JPC Shareware DOOM v1.9.
#
# Auto-detects:
#   - Binary ABI: defaults to static ELFv2 musl (`bin/elfv2-musl-static/jpc_doom`, works on ANY
#     64-bit PS3 Linux kernel including 32-bit userland!), falling back to ELFv1 glibc
#     (`bin/elfv1-glibc/jpc_doom`). Override with `--abi elfv1|elfv2`.
#   - Display backend: uses lightweight software X11 (`gui-x11-soft`) when `$DISPLAY` is set,
#     otherwise direct `/dev/fb0` (`ps3fb`) with VMX/AltiVec 2x scaling (`RISTRETTO_FBDEV_SCALE`).
#   - Big-endian Java 25 `JAVA_HOME` (verifies `CA FE DA DA` header before starting).
#   - PS3-tuned low-RAM / PPE flags: `--xmx 96 --borderless --file-backed-disks --audio-rate 22050`.
#
# Environment overrides:
#   JAVA_HOME                 Path to Big-Endian Java 25 runtime
#   RISTRETTO_JPC_JAR         Path to prebuilt `jpc-doom.jar`
#   RISTRETTO_PS3_XMX         Max Java heap in MiB (default: 96)
#   RISTRETTO_PS3_AUDIO_RATE  SoundBlaster output Hz (default: 22050)
#   RISTRETTO_FBDEV_SCALE     fbdev scaling: auto | 1x | fill (default: auto)
#   RISTRETTO_PS3_DISK_DIR    Directory for extracted file-backed disk images (default: ./disks)
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ABI="${RISTRETTO_PS3_ABI:-auto}"
XMX="${RISTRETTO_PS3_XMX:-96}"
AUDIO_RATE="${RISTRETTO_PS3_AUDIO_RATE:-22050}"
DISK_DIR="${RISTRETTO_PS3_DISK_DIR:-$SCRIPT_DIR/disks}"
EXTRA_ARGS=()

require_opt_arg() {
    if [ "$1" -lt 2 ] || [ -z "${3:-}" ]; then
        echo "[error] $2 requires an argument" >&2
        exit 2
    fi
}

while [ $# -gt 0 ]; do
    case "$1" in
        --abi)
            require_opt_arg $# "$1" "${2:-}"
            ABI="$2"
            shift 2
            ;;
        --xmx)
            require_opt_arg $# "$1" "${2:-}"
            XMX="$2"
            shift 2
            ;;
        --audio-rate)
            require_opt_arg $# "$1" "${2:-}"
            AUDIO_RATE="$2"
            shift 2
            ;;
        --disk-dir)
            require_opt_arg $# "$1" "${2:-}"
            DISK_DIR="$2"
            shift 2
            ;;
        -h|--help)
            cat <<'EOF'
Usage: ps3-launch.sh [launcher options] [extra jpc_doom / JPC args...]

Launcher options:
  --abi auto|elfv2|elfv1   Select static ELFv2 musl (default) or ELFv1 glibc binary
  --xmx <MiB>              Max Java heap size in MiB (default: 96)
  --audio-rate <Hz>        Audio sample rate in Hz (default: 22050)
  --disk-dir <dir>         Directory for file-backed DOS/DOOM disk images
  -h, --help               Show this help

Controls (PS3 USB/Bluetooth Keyboard or DualShock 3 / Sixaxis):
  Keyboard: Arrows = Move/Turn, Ctrl = Fire, Space = Use, Shift = Run, Enter = Menu, Esc = Menu
  Gamepad:  D-Pad / Left Stick = Move/Turn, Cross/R2 = Fire, Circle/Triangle = Use,
            L1/R1 = Strafe, Start = Menu, Select = Map

Any unrecognized arguments (e.g. --headless-test, --freedos, --no-sound) are passed through.
EOF
            exit 0
            ;;
        *)
            EXTRA_ARGS+=("$1")
            shift
            ;;
    esac
done

# 1. Select jpc_doom binary
pick_binary() {
    local elfv2="$SCRIPT_DIR/bin/elfv2-musl-static/jpc_doom"
    local elfv1="$SCRIPT_DIR/bin/elfv1-glibc/jpc_doom"
    case "$ABI" in
        elfv2|musl)
            [ -x "$elfv2" ] && { echo "$elfv2"; return 0; }
            echo "[error] Requested ELFv2 binary not found: $elfv2" >&2
            return 1
            ;;
        elfv1|glibc)
            [ -x "$elfv1" ] && { echo "$elfv1"; return 0; }
            echo "[error] Requested ELFv1 binary not found: $elfv1" >&2
            return 1
            ;;
        auto)
            if [ -x "$elfv2" ]; then
                echo "$elfv2"
            elif [ -x "$elfv1" ]; then
                echo "$elfv1"
            else
                echo "[error] No jpc_doom binary found under $SCRIPT_DIR/bin/" >&2
                return 1
            fi
            ;;
        *)
            echo "[error] Unknown --abi '$ABI' (expected auto, elfv2, or elfv1)" >&2
            return 1
            ;;
    esac
}

BIN="$(pick_binary)"

# 2. Locate prebuilt jpc-doom.jar
JAR="${RISTRETTO_JPC_JAR:-}"
if [ -z "$JAR" ]; then
    CACHE_DIR="${RISTRETTO_JPC_CACHE_DIR:-$HOME/.ristretto/jpc}"
    for candidate in \
        "$SCRIPT_DIR/jpc-doom.jar" \
        "$CACHE_DIR"/jpc-doom-*.jar; do
        if [ -f "$candidate" ]; then
            JAR="$candidate"
            break
        fi
    done
fi
if [ -z "$JAR" ] || [ ! -f "$JAR" ]; then
    echo "[error] jpc-doom.jar not found. Set RISTRETTO_JPC_JAR or place jpc-doom.jar in $SCRIPT_DIR" >&2
    exit 1
fi

# 3. Locate & verify Big-Endian Java 25 JAVA_HOME
JDK="${JAVA_HOME:-${RISTRETTO_JDK_HOME:-}}"
if [ -z "$JDK" ]; then
    for candidate in \
        "$SCRIPT_DIR/jdk25-be" \
        "/usr/lib/jvm/java-25-openjdk-ppc64" \
        "$HOME/.ristretto/linux-ppc64/25.0.5.1.2" \
        "$HOME/.ristretto/jdk25-be"; do
        if [ -f "$candidate/lib/modules" ]; then
            JDK="$candidate"
            break
        fi
    done
fi
if [ -z "$JDK" ] || [ ! -f "$JDK/lib/modules" ]; then
    echo "[error] Java 25 JAVA_HOME not found. Set JAVA_HOME or run ./prepare-be-jdk25.sh first." >&2
    exit 1
fi

MAGIC="$(od -An -tx1 -N4 "$JDK/lib/modules" | tr -d ' \n')"
if [ "$MAGIC" != "cafedada" ]; then
    echo "[error] $JDK/lib/modules is NOT Big-Endian (magic=$MAGIC, expected cafedada)." >&2
    echo "        Run: ./prepare-be-jdk25.sh \"$JDK\" \"$SCRIPT_DIR/jdk25-be\"" >&2
    exit 1
fi

# 4. Display & hardware diagnostics
export JAVA_HOME="$JDK"
export RISTRETTO_JDK_HOME="$JDK"
export RISTRETTO_FBDEV_SCALE="${RISTRETTO_FBDEV_SCALE:-auto}"
# Keep mimalloc RSS tight on 256 MiB / 64 KiB-page PlayStation 3 Linux (zero swap).
export MIMALLOC_PURGE_DELAY="${MIMALLOC_PURGE_DELAY:-0}"
export MIMALLOC_EAGER_COMMIT="${MIMALLOC_EAGER_COMMIT:-0}"
export MIMALLOC_ARENA_EAGER_COMMIT="${MIMALLOC_ARENA_EAGER_COMMIT:-0}"
export MIMALLOC_PURGE_DECOMMITS="${MIMALLOC_PURGE_DECOMMITS:-1}"
if [ -n "${DISPLAY:-}" ]; then
    echo "[ps3] Display: X11 software backend (DISPLAY=$DISPLAY)"
elif [ -w /dev/fb0 ]; then
    echo "[ps3] Display: direct /dev/fb0 (ps3fb, scale=$RISTRETTO_FBDEV_SCALE)"
elif [ -e /dev/fb0 ]; then
    echo "[warn] /dev/fb0 exists but is not writable by $(id -un); add user to 'video' group or run as root." >&2
fi

if ! ls /dev/input/event* >/dev/null 2>&1; then
    echo "[warn] No /dev/input/event* nodes visible (evdev input requires 'input' group or root)." >&2
fi
if ! ls /dev/snd/pcmC*D*p >/dev/null 2>&1; then
    echo "[warn] No /dev/snd/pcmC*D*p playback devices visible (audio will run silently)." >&2
fi

mkdir -p "$DISK_DIR"

echo "[ps3] Binary:    $BIN"
echo "[ps3] JAVA_HOME: $JDK (Big-Endian JImage verified)"
echo "[ps3] JAR:       $JAR"
echo "[ps3] Flags:     --xmx $XMX --borderless --file-backed-disks --disk-dir $DISK_DIR --audio-rate $AUDIO_RATE"

exec "$BIN" \
    --java-home "$JDK" \
    --jar "$JAR" \
    --xmx "$XMX" \
    --borderless \
    --file-backed-disks \
    --disk-dir "$DISK_DIR" \
    --audio-rate "$AUDIO_RATE" \
    ${EXTRA_ARGS[@]+"${EXTRA_ARGS[@]}"}
