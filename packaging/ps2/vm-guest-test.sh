#!/bin/sh
# Runs inside the `qemu-system-mipsel -M malta` Linux VM (`/mnt/ws` = repo root).
# Modes:
#   hw-only : Ps2Probe + /dev/fb0 (32-bpp & 16-bpp) + DualShock 2 uinput/evdev + ALSA ioctl + OSS /dev/dsp
#   doom    : JPC Shareware DOOM v1.9 (--xmx 32 -ram 6) with peak VmHWM, RssAnon & OOM check
#   full    : hw-only + doom
#   smaps   : Detailed /proc/pid/smaps breakdown of jpc_doom under 0 swap
#   probe32 : Minimal 32 MiB zero-swap RAM budget test (Ps2Probe + jpc_doom --xmx 12 -ram 6)
set -eu

WS=/mnt/ws
mkdir -p /mnt/jdk
mount -t 9p -o trans=virtio,version=9p2000.u,msize=262144,cache=loose,ro jdk /mnt/jdk 2>/dev/null || true
JDK=/mnt/jdk
MUSL_DIR="${PS2_VM_MUSL_DIR:-$WS/dist/ps2/bin/musl-static}"
JAR="${PS2_VM_JAR:-$WS/dist/ps2/jpc-doom.jar}"
MODE="${PS2_VM_MODE:-full}"
VM_RAM="${PS2_VM_RAM:-128M}"

echo "============================================================"
echo " PS2 MIPS32 4 KiB-Page Linux VM Verification (mode=$MODE ram=$VM_RAM)"
echo "============================================================"
echo "MUSL_DIR=$MUSL_DIR"
echo "JDK=$JDK"
echo "JAR=$JAR"

if [ ! -x "$MUSL_DIR/java" ] || [ ! -x "$MUSL_DIR/jpc_doom" ]; then
    echo "[error] Missing cross-built mipsel musl binaries in $MUSL_DIR"
    exit 1
fi

# Reclaim initramfs kernel modules after modprobe (mirrors real disk/USB boot where /lib/modules
# does not sit in tmpfs RAM).
rm -rf /lib/modules /usr/share 2>/dev/null || true
free -m

export RISTRETTO_CDS_AUTO_DUMP=0

run_with_hwm() {
    LABEL="$1"
    shift
    PEAK_KB=0
    PEAK_ANON_KB=0
    "$@" &
    RPID=$!
    while kill -0 "$RPID" 2>/dev/null; do
        if [ -r "/proc/$RPID/status" ]; then
            HWM=$(awk '/^VmHWM:/{print $2}' "/proc/$RPID/status" 2>/dev/null || echo 0)
            ANON=$(awk '/^RssAnon:/{print $2}' "/proc/$RPID/status" 2>/dev/null || echo 0)
            if [ "${HWM:-0}" -gt "$PEAK_KB" ]; then PEAK_KB="$HWM"; fi
            if [ "${ANON:-0}" -gt "$PEAK_ANON_KB" ]; then PEAK_ANON_KB="$ANON"; fi
        fi
        sleep 1
    done
    RRC=0
    wait "$RPID" || RRC=$?
    echo "[mem] $LABEL: exit=$RRC peak_VmHWM=${PEAK_KB} KiB ($((PEAK_KB / 1024)) MiB) peak_RssAnon=${PEAK_ANON_KB} KiB ($((PEAK_ANON_KB / 1024)) MiB)"
    return "$RRC"
}

if [ "$MODE" = "probe32" ]; then
    RC1=0
    RC2=0
    echo "--- [32 MiB Zero-Swap Test 1/2] Ps2Probe (-Xmx12m) ---"
    run_with_hwm "MIPS32 32MiB Ps2Probe" env RISTRETTO_JDK_HOME="$JDK" \
        "$MUSL_DIR/java" -Xmx12m -cp "$WS/target/ps2-smoke" Ps2Probe || RC1=$?
    dmesg | grep -iE "Out of memory|Killed process" || echo "[ok] No OOM during Ps2Probe"
    echo "--- [32 MiB Zero-Swap Test 2/2] jpc_doom (--xmx 12 -ram 6 --freedos) ---"
    DISK_DIR="$WS/target/ps2-vm-disks-32m"
    rm -rf "$DISK_DIR" && mkdir -p "$DISK_DIR"
    run_with_hwm "MIPS32 32MiB jpc_doom" env RISTRETTO_JPC_HEADLESS_TIMEOUT_SEC=180 \
        "$MUSL_DIR/jpc_doom" --java-home "$JDK" --jar "$JAR" --xmx 12 \
        --headless-test --freedos -ram 6 --no-audio --file-backed-disks --disk-dir "$DISK_DIR" || RC2=$?
    rm -rf "$DISK_DIR"
    dmesg | grep -iE "Out of memory|Killed process" || echo "[ok] No OOM during 32MiB jpc_doom"
    free -m
    echo "[probe32] Ps2Probe exit=$RC1, jpc_doom exit=$RC2"
    if [ "$RC1" -ne 0 ] || [ "$RC2" -ne 0 ]; then
        exit 1
    fi
    exit 0
fi

if [ "$MODE" = "smaps" ]; then
    DISK_DIR="$WS/target/ps2-vm-disks-smaps"
    rm -rf "$DISK_DIR" && mkdir -p "$DISK_DIR"
    "$MUSL_DIR/jpc_doom" --java-home "$JDK" --jar "$JAR" --xmx "${PS2_VM_XMX:-32}" \
        --headless-test --doom -ram 6 --file-backed-disks --disk-dir "$DISK_DIR" --audio-rate 22050 &
    P=$!
    for s in 15 35 60; do
        sleep 15
        if ! kill -0 "$P" 2>/dev/null; then
            echo "[smaps] process exited early at t=${s}s"
            break
        fi
        echo "=== [smaps t=${s}s] /proc/$P/status ==="
        grep -E "VmSize|VmRSS|VmHWM|RssAnon|RssFile|RssShmem|Threads" "/proc/$P/status" || true
        awk '/^[0-9a-f]+-/{hdr=$0; size=0; rss=0; anon=0} /^Size:/{size=$2} /^Rss:/{rss=$2} /^Anonymous:/{anon=$2; if (rss >= 256) printf "%8d KiB rss (%8d anon, %8d size)  %s\n", rss, anon, size, hdr}' "/proc/$P/smaps" | sort -rn | head -n 15
    done
    kill -9 "$P" 2>/dev/null || true
    rm -rf "$DISK_DIR"
    exit 0
fi

if [ "$MODE" != "doom" ]; then
echo "--- [1/4] Verify static MIPS II soft-float musl Java 25 + live MIPS32/R5900 JIT ---"
run_with_hwm "MIPS32 Ps2Probe" env RISTRETTO_JDK_HOME="$JDK" \
    "$MUSL_DIR/java" -Xmx32m -cp "$WS/target/ps2-smoke" Ps2Probe
echo "[ok] Ps2Probe passed!"

echo "--- [2/4] Verify /dev/fb0 (32-bpp & 16-bpp) + evdev/uinput + ALSA ioctl + OSS /dev/dsp ---"
UINPUT_PID=""
if [ -e /dev/uinput ]; then
    /usr/bin/ps2_uinput_probe &
    UINPUT_PID=$!
    sleep 1
else
    echo "[info] Malta kernel built without CONFIG_INPUT_UINPUT; using live /dev/input/event0 (evdev) + host unit tests for DualShock 2 BTN_JOYSTICK"
fi
ls -la /dev/input/event* /dev/fb* /dev/snd/* /dev/dsp* 2>/dev/null || true

# 2a. Test default 32-bpp fbdev + ALSA ioctl S16_LE + DualShock 2 evdev
run_with_hwm "MIPS32 Ps2HwProbe (32bpp+ALSA)" env RISTRETTO_FBDEV_SCALE=auto RISTRETTO_JDK_HOME="$JDK" \
    "$MUSL_DIR/java" -Xmx32m -cp "$WS/target/ps2-smoke" Ps2HwProbe
if [ -e /dev/fb0 ]; then
    /usr/bin/ps2_fb_check
    echo "[ok] 32-bpp /dev/fb0 pixels verified!"
    # 2b. Test 16-bpp fbdev mode if framebuffer driver supports FBIOPUT_VSCREENINFO 16bpp
    if /usr/bin/ps2_fb_check --set16; then
        run_with_hwm "MIPS32 Ps2HwProbe (16bpp)" env RISTRETTO_FBDEV_SCALE=auto RISTRETTO_JDK_HOME="$JDK" \
            "$MUSL_DIR/java" -Xmx32m -cp "$WS/target/ps2-smoke" Ps2HwProbe
        /usr/bin/ps2_fb_check
        echo "[ok] 16-bpp /dev/fb0 pixels verified!"
        /usr/bin/ps2_fb_check --set32 || true
    else
        echo "[info] Malta bochs-drm fbdev is fixed 32-bpp; 16-bpp formats verified via unit tests."
    fi
fi

# 2c. Test OSS `/dev/dsp` automatic fallback when `/dev/snd/pcm*` is absent (PS2 `ps2snd` parity)
if [ -e /dev/dsp ]; then
    if [ -d /dev/snd ]; then mv /dev/snd /dev/snd.bak; fi
    OSS_RC=0
    run_with_hwm "MIPS32 Ps2HwProbe (OSS /dev/dsp)" env RISTRETTO_JDK_HOME="$JDK" \
        "$MUSL_DIR/java" -Xmx32m -Djava.awt.headless=true -cp "$WS/target/ps2-smoke" Ps2HwProbe || OSS_RC=$?
    if [ -d /dev/snd.bak ]; then mv /dev/snd.bak /dev/snd; fi
    if [ "$OSS_RC" -ne 0 ]; then exit "$OSS_RC"; fi
    echo "[ok] OSS /dev/dsp audio fallback verified!"
fi

if [ -n "$UINPUT_PID" ]; then
    kill "$UINPUT_PID" 2>/dev/null || true
    wait "$UINPUT_PID" 2>/dev/null || true
fi

if [ "$MODE" = "hw-only" ]; then
    echo "=== HW-ONLY PS2 VM VERIFICATION PASSED ==="
    exit 0
fi
fi

echo "--- [3/4] Verify JPC Shareware DOOM v1.9 inside $VM_RAM RAM (0 swap) & measure peak RSS ---"
DISK_DIR="$WS/target/ps2-vm-disks"
rm -rf "$DISK_DIR" && mkdir -p "$DISK_DIR"
PEAK_KB=0
PEAK_ANON_KB=0
TICKS=0
VM_XMX="${PS2_VM_XMX:-32}"
VM_JPC_MODE="${PS2_VM_JPC_MODE:---doom}"
echo "[vm] Launching jpc_doom --xmx $VM_XMX $VM_JPC_MODE -ram 6 --file-backed-disks --audio-rate 22050"
RISTRETTO_JPC_HEADLESS_TIMEOUT_SEC="${RISTRETTO_JPC_HEADLESS_TIMEOUT_SEC:-1800}" \
    "$MUSL_DIR/jpc_doom" \
    --java-home "$JDK" \
    --jar "$JAR" \
    --xmx "$VM_XMX" \
    --headless-test "$VM_JPC_MODE" -ram 6 --file-backed-disks --disk-dir "$DISK_DIR" --audio-rate 22050 &
DOOM_PID=$!

while kill -0 "$DOOM_PID" 2>/dev/null; do
    if [ -r "/proc/$DOOM_PID/status" ]; then
        HWM=$(awk '/^VmHWM:/{print $2}' "/proc/$DOOM_PID/status" 2>/dev/null || echo 0)
        ANON=$(awk '/^RssAnon:/{print $2}' "/proc/$DOOM_PID/status" 2>/dev/null || echo 0)
        if [ "${HWM:-0}" -gt "$PEAK_KB" ]; then PEAK_KB="$HWM"; fi
        if [ "${ANON:-0}" -gt "$PEAK_ANON_KB" ]; then PEAK_ANON_KB="$ANON"; fi
        TICKS=$((TICKS + 1))
        if [ $((TICKS % 30)) -eq 0 ]; then
            echo "[vm-rss t=${TICKS}s] VmHWM=$((PEAK_KB / 1024)) MiB  RssAnon=$((ANON / 1024)) MiB (peak $((PEAK_ANON_KB / 1024)) MiB)"
        fi
    fi
    sleep 1
done
DOOM_RC=0
wait "$DOOM_PID" || DOOM_RC=$?
rm -rf "$DISK_DIR"
echo "=== JPC DOOM in $VM_RAM VM: exit=$DOOM_RC peak_VmHWM=${PEAK_KB} KiB ($((PEAK_KB / 1024)) MiB) peak_RssAnon=${PEAK_ANON_KB} KiB ($((PEAK_ANON_KB / 1024)) MiB) ==="

echo "--- [4/4] Check kernel dmesg for OOM kills ---"
if dmesg | grep -iE "Out of memory|Killed process"; then
    echo "[error] OOM killer triggered inside $VM_RAM VM!"
    exit 2
fi
free -m
exit "$DOOM_RC"
