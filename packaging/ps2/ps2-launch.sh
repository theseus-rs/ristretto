#!/bin/sh
# PlayStation 2 Linux (PCSX2 128 MiB TOOL & real PS2 hardware) launcher for Ristretto JPC
# Shareware DOOM v1.9. Pure POSIX `/bin/sh` so it runs directly inside BusyBox initramfs.
#
# Auto-detects:
#   - Static MIPS II soft-float musl binary (`bin/musl-static/jpc_doom`, works on `frno7/linux`
#     PS2 Linux 5.x/6.x and generic MIPS32 Linux with zero shared library dependencies).
#   - Display backend: lightweight software X11 (`gui-x11-soft`) when `$DISPLAY` is set,
#     otherwise direct `/dev/fb0` (PS2 GS 32-bpp ABGR8888 / 16-bpp RGBA5551 / RGB565).
#   - Standard unmodified little-endian Java 25 `JAVA_HOME` (verifies `DA DA FE CA` LE magic).
#   - PS2-tuned defaults: `--xmx 32 -ram 6 --borderless --file-backed-disks --audio-rate 22050`.
#   - Writable disk extraction directory (defaults to `$SCRIPT_DIR/disks`, falling back to
#     `/tmp/ristretto-jpc-disks` when launched from a read-only USB/CD/HDD mount).
#
# Environment overrides:
#   JAVA_HOME                 Path to standard little-endian Java 25 runtime (`lib/modules`)
#   RISTRETTO_JPC_JAR         Path to prebuilt `jpc-doom.jar`
#   RISTRETTO_PS2_XMX         Max Java heap in MiB (default: 32)
#   RISTRETTO_PS2_GUEST_RAM   Guest x86 PC RAM in MiB (default: 6)
#   RISTRETTO_PS2_AUDIO_RATE  SoundBlaster output Hz (default: 22050)
#   RISTRETTO_FBDEV_SCALE     fbdev scaling: auto | 1x | fill (default: auto)
#   RISTRETTO_MIPS_MMI        Opt-in R5900 128-bit MMI SIMD: 1 | 0 (default: 0; requires a kernel
#                             patched to save/restore full 128-bit GPRs across interrupts)
#   RISTRETTO_PS2_DISK_DIR    Directory for extracted file-backed disk images
set -eu

SCRIPT_DIR="$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)"
XMX="${RISTRETTO_PS2_XMX:-32}"
GUEST_RAM="${RISTRETTO_PS2_GUEST_RAM:-6}"
AUDIO_RATE="${RISTRETTO_PS2_AUDIO_RATE:-22050}"
DISK_DIR="${RISTRETTO_PS2_DISK_DIR:-}"

# Parse launcher options while preserving any pass-through arguments cleanly in "$@" (POSIX sh).
PASS_COUNT=0
ORIG_COUNT=$#
while [ "$ORIG_COUNT" -gt 0 ]; do
    ARG="$1"
    shift
    ORIG_COUNT=$((ORIG_COUNT - 1))
    case "$ARG" in
        --xmx)
            [ "$ORIG_COUNT" -ge 1 ] && [ -n "$1" ] || { echo "[error] --xmx requires a value" >&2; exit 2; }
            XMX="$1"
            shift
            ORIG_COUNT=$((ORIG_COUNT - 1))
            ;;
        -ram|--ram)
            [ "$ORIG_COUNT" -ge 1 ] && [ -n "$1" ] || { echo "[error] $ARG requires a value" >&2; exit 2; }
            GUEST_RAM="$1"
            shift
            ORIG_COUNT=$((ORIG_COUNT - 1))
            ;;
        --audio-rate)
            [ "$ORIG_COUNT" -ge 1 ] && [ -n "$1" ] || { echo "[error] --audio-rate requires a value" >&2; exit 2; }
            AUDIO_RATE="$1"
            shift
            ORIG_COUNT=$((ORIG_COUNT - 1))
            ;;
        --disk-dir)
            [ "$ORIG_COUNT" -ge 1 ] && [ -n "$1" ] || { echo "[error] --disk-dir requires a value" >&2; exit 2; }
            DISK_DIR="$1"
            shift
            ORIG_COUNT=$((ORIG_COUNT - 1))
            ;;
        -h|--help)
            cat <<'EOF'
Usage: ps2-launch.sh [launcher options] [extra jpc_doom / JPC args...]

Launcher options:
  --xmx <MiB>              Max Java heap size in MiB (default: 32; min: 12)
  -ram <MiB>               Guest x86 PC RAM in MiB (default: 6)
  --audio-rate <Hz>        Audio sample rate in Hz (default: 22050)
  --no-audio               Disable SoundBlaster/OPL audio synthesis for maximum FPS
  --disk-dir <dir>         Directory for file-backed DOS/DOOM disk images
  -h, --help               Show this help

Controls (PS2 USB Keyboard or DualShock 2 / DualShock 3):
  Keyboard: Arrows = Move/Turn, Ctrl = Fire, Space = Use, Shift = Run, Enter = Menu, Esc = Menu
  DualShock 2: D-Pad / Left Stick = Move/Turn, Cross/R2 = Fire, Circle/Square = Use,
               Triangle/L2 = Run, L1/R1 = Strafe, L3/R3 = Prev/Next Weapon, Start = Menu, Select = Map

Any unrecognized arguments (e.g. --headless-test, --freedos, --no-audio) are passed through.
EOF
            exit 0
            ;;
        *)
            set -- "$@" "$ARG"
            PASS_COUNT=$((PASS_COUNT + 1))
            ;;
    esac
done

BIN="$SCRIPT_DIR/bin/musl-static/jpc_doom"
if [ ! -x "$BIN" ]; then
    echo "[error] jpc_doom binary not found: $BIN" >&2
    exit 1
fi

JAR="${RISTRETTO_JPC_JAR:-}"
if [ -z "$JAR" ]; then
    CACHE_DIR="${RISTRETTO_JPC_CACHE_DIR:-${HOME:-/root}/.ristretto/jpc}"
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

JDK="${JAVA_HOME:-${RISTRETTO_JDK_HOME:-}}"
if [ -z "$JDK" ]; then
    for candidate in \
        "$SCRIPT_DIR/jdk25" \
        "/usr/lib/jvm/java-25-openjdk-mipsel" \
        "${HOME:-/root}/.ristretto/linux-x64/25.0.5.1.2" \
        "${HOME:-/root}/.ristretto/jdk25"; do
        if [ -f "$candidate/lib/modules" ]; then
            JDK="$candidate"
            break
        fi
    done
fi
if [ -z "$JDK" ] || [ ! -f "$JDK/lib/modules" ]; then
    echo "[error] Java 25 JAVA_HOME not found. Set JAVA_HOME to any standard little-endian JDK 25." >&2
    exit 1
fi

MAGIC="$(od -An -tx1 -N4 "$JDK/lib/modules" | tr -d ' \n\r\t')"
if [ "$MAGIC" != "dadafeca" ]; then
    echo "[error] $JDK/lib/modules is NOT Little-Endian (magic=$MAGIC, expected dadafeca)." >&2
    exit 1
fi

if [ -z "$DISK_DIR" ]; then
    if mkdir -p "$SCRIPT_DIR/disks" 2>/dev/null && [ -w "$SCRIPT_DIR/disks" ]; then
        DISK_DIR="$SCRIPT_DIR/disks"
    else
        DISK_DIR="/tmp/ristretto-jpc-disks"
        mkdir -p "$DISK_DIR"
    fi
else
    mkdir -p "$DISK_DIR"
fi

export JAVA_HOME="$JDK"
export RISTRETTO_JDK_HOME="$JDK"
export RISTRETTO_FBDEV_SCALE="${RISTRETTO_FBDEV_SCALE:-auto}"
export RISTRETTO_CDS_AUTO_DUMP=0

if [ -n "${DISPLAY:-}" ]; then
    echo "[ps2] Display: X11 software backend (DISPLAY=$DISPLAY)"
elif [ -w /dev/fb0 ]; then
    echo "[ps2] Display: direct /dev/fb0 (PS2 GS fbdev, scale=$RISTRETTO_FBDEV_SCALE)"
elif [ -e /dev/fb0 ]; then
    echo "[warn] /dev/fb0 exists but is not writable by current user; run as root or add to 'video' group." >&2
fi

if ! ls /dev/input/event* >/dev/null 2>&1; then
    echo "[warn] No /dev/input/event* nodes visible (evdev input requires 'input' group or root)." >&2
fi
if ! ls /dev/snd/pcmC*D*p >/dev/null 2>&1 && [ ! -e /dev/dsp ]; then
    echo "[warn] Neither /dev/snd/pcmC*D*p (ALSA) nor /dev/dsp (OSS) visible (audio will run silently)." >&2
fi

echo "[ps2] Binary:    $BIN"
echo "[ps2] JAVA_HOME: $JDK (Little-Endian JImage verified)"
echo "[ps2] JAR:       $JAR"
echo "[ps2] Flags:     --xmx $XMX -ram $GUEST_RAM --borderless --file-backed-disks --disk-dir $DISK_DIR --audio-rate $AUDIO_RATE"

if [ "$PASS_COUNT" -gt 0 ]; then
    exec "$BIN" \
        --java-home "$JDK" \
        --jar "$JAR" \
        --xmx "$XMX" \
        -ram "$GUEST_RAM" \
        --borderless \
        --file-backed-disks \
        --disk-dir "$DISK_DIR" \
        --audio-rate "$AUDIO_RATE" \
        "$@"
else
    exec "$BIN" \
        --java-home "$JDK" \
        --jar "$JAR" \
        --xmx "$XMX" \
        -ram "$GUEST_RAM" \
        --borderless \
        --file-backed-disks \
        --disk-dir "$DISK_DIR" \
        --audio-rate "$AUDIO_RATE"
fi
