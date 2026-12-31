#!/bin/sh
# Runs inside the 256 MiB RAM, 64 KiB-page `qemu-system-ppc64` Linux VM (`/mnt/ws` = repo root).
# Tests:
#   1. Both ELFv2 static musl & ELFv1 glibc `java` binaries on a real 64 KiB-page PPC64BE kernel
#   2. Real `/dev/fb0` framebuffer rendering (`FbdevBackend` + VMX 2x scaler) verified via `ps3_fb_check`
#   3. Real `/dev/uinput` -> `/dev/input/event*` virtual DualShock 3 + keyboard (`evdev_input`)
#   4. Real `/dev/snd/pcmC0D0p` (`snd-aloop`) S16_BE PCM playback via pure-Rust Linux ALSA `ioctl`
#   5. End-to-end JPC Shareware DOOM v1.9 boot under `-Xmx96m --file-backed-disks` with peak RSS (`VmHWM`)
set -eu

WS=/mnt/ws
JDK="$WS/target/ps3-jdk25-be"
PROFILE="${PS3_VM_PROFILE:-release}"
MUSL_DIR="$WS/target-ppc64-musl/powerpc64-unknown-linux-musl/$PROFILE"
GNU_DIR="$WS/target-ppc64-gnu/powerpc64-unknown-linux-gnu/$PROFILE"
JAR="${PS3_VM_JAR:-$WS/target/ps3-smoke/jpc-doom.jar}"
MODE="${PS3_VM_MODE:-full}"

echo "============================================================"
echo " PS3 256 MiB / 64 KiB-Page PPC64BE VM Verification (mode=$MODE)"
echo "============================================================"
echo "MUSL_DIR=$MUSL_DIR"
echo "GNU_DIR=$GNU_DIR"
echo "JDK=$JDK"
echo "JAR=$JAR"

if [ ! -x "$MUSL_DIR/java" ] || [ ! -x "$GNU_DIR/java" ]; then
    echo "[error] Missing cross-built java binaries in $MUSL_DIR or $GNU_DIR"
    exit 1
fi

# Reclaim RAM-resident initramfs files no longer needed after boot (mirrors disk-booted PS3 Linux
# where /lib/modules and docs do not occupy tmpfs RAM).
rm -rf /lib/modules /usr/share/doc /usr/share/man /usr/share/locale /usr/share/info 2>/dev/null || true
free -m

echo "--- [1/4] Verify both ELFv2 static musl and ELFv1 glibc Java 25 + live JIT + 64 KiB pageSize ---"
export RISTRETTO_CDS_AUTO_DUMP=0
export MIMALLOC_PURGE_DELAY="${MIMALLOC_PURGE_DELAY:-0}"
export MIMALLOC_EAGER_COMMIT="${MIMALLOC_EAGER_COMMIT:-0}"
export MIMALLOC_ARENA_EAGER_COMMIT="${MIMALLOC_ARENA_EAGER_COMMIT:-0}"
export MIMALLOC_PURGE_DECOMMITS="${MIMALLOC_PURGE_DECOMMITS:-1}"

if [ "$MODE" = "smaps" ]; then
    rm -rf /usr/lib/powerpc64-linux-gnu /usr/lib64 /lib64 /usr/bin/kmod 2>/dev/null || true
    free -m
    DISK_DIR="$WS/target/ps3-vm-disks"
    rm -rf "$DISK_DIR" && mkdir -p "$DISK_DIR"
    "$MUSL_DIR/jpc_doom" --java-home "$JDK" --jar "$JAR" --xmx "${PS3_VM_XMX:-48}" \
        --headless-test --freedos --file-backed-disks --disk-dir "$DISK_DIR" --audio-rate 22050 &
    P=$!
    for s in 15 35 55; do
        sleep 15
        if ! kill -0 "$P" 2>/dev/null; then
            echo "[smaps] process exited early at t=${s}s"
            break
        fi
        echo "=== [smaps t=${s}s] /proc/$P/status ==="
        grep -E "VmSize|VmRSS|VmHWM|RssAnon|RssFile|RssShmem|Threads" "/proc/$P/status" || true
        awk '/^[0-9a-f]+-/{hdr=$0; size=0; rss=0; anon=0} /^Size:/{size=$2} /^Rss:/{rss=$2} /^Anonymous:/{anon=$2; if (rss >= 512) printf "%8d KiB rss (%8d anon, %8d size)  %s\n", rss, anon, size, hdr}' "/proc/$P/smaps" | sort -rn | head -n 15
    done
    kill -9 "$P" 2>/dev/null || true
    rm -rf "$DISK_DIR"
    exit 0
fi

run_with_hwm() {
    LABEL="$1"
    shift
    PEAK_KB=0
    "$@" &
    RPID=$!
    while kill -0 "$RPID" 2>/dev/null; do
        if [ -r "/proc/$RPID/status" ]; then
            HWM=$(awk '/^VmHWM:/{print $2}' "/proc/$RPID/status" 2>/dev/null || echo 0)
            if [ "${HWM:-0}" -gt "$PEAK_KB" ]; then
                PEAK_KB="$HWM"
            fi
        fi
        sleep 1
    done
    wait "$RPID"
    RRC=$?
    echo "[mem] $LABEL: exit=$RRC peak_VmHWM=${PEAK_KB} KiB ($((PEAK_KB / 1024)) MiB)"
    return "$RRC"
}

run_with_hwm "ELFv2 Ps3Probe" env RISTRETTO_JDK_HOME="$JDK" "$MUSL_DIR/java" -Xmx96m -cp "$WS/target/ps3-smoke" Ps3Probe
echo "[ok] ELFv2 static musl Ps3Probe passed"

run_with_hwm "ELFv1 Ps3Probe" env RISTRETTO_JDK_HOME="$JDK" "$GNU_DIR/java" -Xmx96m -cp "$WS/target/ps3-smoke" Ps3Probe
echo "[ok] ELFv1 glibc Ps3Probe passed"

echo "--- [2/4] Verify /dev/fb0 + /dev/uinput (evdev) + /dev/snd/pcmC0D0p (ALSA ioctl S16_BE) ---"
/usr/bin/ps3_uinput_probe &
UINPUT_PID=$!
sleep 1
ls -la /dev/input/event* 2>/dev/null || true

# Run headful Java AWT + javax.sound.sampled probe directly on /dev/fb0 + evdev + ALSA ioctl!
run_with_hwm "ELFv2 Ps3HwProbe" env RISTRETTO_FBDEV_SCALE=auto RISTRETTO_JDK_HOME="$JDK" \
    "$MUSL_DIR/java" -Xmx96m -cp "$WS/target/ps3-smoke" Ps3HwProbe
/usr/bin/ps3_fb_check
echo "[ok] ELFv2 /dev/fb0 pixels + evdev + pure-Rust ALSA ioctl S16_BE verified!"

# Also verify ELFv1 glibc /dev/fb0 + ALSA S16_BE!
run_with_hwm "ELFv1 Ps3HwProbe" env RISTRETTO_FBDEV_SCALE=auto RISTRETTO_JDK_HOME="$JDK" \
    "$GNU_DIR/java" -Xmx96m -cp "$WS/target/ps3-smoke" Ps3HwProbe
/usr/bin/ps3_fb_check
echo "[ok] ELFv1 /dev/fb0 + evdev + ALSA S16_BE verified!"
free -m

kill "$UINPUT_PID" 2>/dev/null || true
wait "$UINPUT_PID" 2>/dev/null || true

if [ "$MODE" = "hw-only" ]; then
    echo "=== HW-ONLY VM VERIFICATION PASSED ==="
    exit 0
fi

echo "--- [3/4] Verify JPC Shareware DOOM v1.9 inside 256 MiB RAM (0 swap) & measure peak RSS ---"
# Reclaim ELFv1 glibc shared libraries from RAM-backed initramfs (already tested in [1/4]-[2/4];
# static ELFv2 musl jpc_doom needs zero shared libraries, mirroring disk-booted PS3 Linux).
rm -rf /usr/lib/powerpc64-linux-gnu /usr/lib64 /lib64 /usr/bin/kmod 2>/dev/null || true
free -m
# Store extracted file-backed disk images on virtio-9p (mirrors real PS3 HDD/USB, zero tmpfs RAM).
DISK_DIR="$WS/target/ps3-vm-disks"
rm -rf "$DISK_DIR" && mkdir -p "$DISK_DIR"
PEAK_KB=0
PEAK_ANON_KB=0
TICKS=0
VM_XMX="${PS3_VM_XMX:-48}"
VM_JPC_MODE="${PS3_VM_JPC_MODE:---doom}"
echo "[vm] Launching jpc_doom --xmx $VM_XMX $VM_JPC_MODE"
RISTRETTO_JPC_HEADLESS_TIMEOUT_SEC="${RISTRETTO_JPC_HEADLESS_TIMEOUT_SEC:-1800}" \
    "$MUSL_DIR/jpc_doom" \
    --java-home "$JDK" \
    --jar "$JAR" \
    --xmx "$VM_XMX" \
    --headless-test "$VM_JPC_MODE" --file-backed-disks --disk-dir "$DISK_DIR" --audio-rate 22050 &
DOOM_PID=$!

while kill -0 "$DOOM_PID" 2>/dev/null; do
    if [ -r "/proc/$DOOM_PID/status" ]; then
        HWM=$(awk '/^VmHWM:/{print $2}' "/proc/$DOOM_PID/status" 2>/dev/null || echo 0)
        ANON=$(awk '/^RssAnon:/{print $2}' "/proc/$DOOM_PID/status" 2>/dev/null || echo 0)
        if [ "${HWM:-0}" -gt "$PEAK_KB" ]; then
            PEAK_KB="$HWM"
        fi
        if [ "${ANON:-0}" -gt "$PEAK_ANON_KB" ]; then
            PEAK_ANON_KB="$ANON"
        fi
        TICKS=$((TICKS + 1))
        if [ $((TICKS % 30)) -eq 0 ]; then
            echo "[vm-rss t=${TICKS}s] VmHWM=$((PEAK_KB / 1024)) MiB  RssAnon=$((ANON / 1024)) MiB (peak $((PEAK_ANON_KB / 1024)) MiB)"
        fi
    fi
    sleep 1
done
wait "$DOOM_PID"
DOOM_RC=$?
rm -rf "$DISK_DIR"
PEAK_MIB=$((PEAK_KB / 1024))
PEAK_ANON_MIB=$((PEAK_ANON_KB / 1024))
echo "=== JPC DOOM in 256 MiB VM: exit=$DOOM_RC peak_VmHWM=${PEAK_KB} KiB (${PEAK_MIB} MiB) peak_RssAnon=${PEAK_ANON_KB} KiB (${PEAK_ANON_MIB} MiB) ==="

echo "--- [4/4] Check kernel dmesg for OOM kills ---"
if dmesg | grep -iE "Out of memory|Killed process"; then
    echo "[error] OOM killer triggered inside 256 MiB VM!"
    exit 2
fi
free -m
exit "$DOOM_RC"
