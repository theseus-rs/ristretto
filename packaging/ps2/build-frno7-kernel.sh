#!/usr/bin/env bash
# Reproducible build script for Fredrik Noring's mainline-based PlayStation 2 Linux kernel
# (`frno7/linux`, CONFIG_CPU_R5900=y, CONFIG_32BIT=y, ps2_defconfig) inside `ristretto-ps2-dev`.
#
# Usage:
#   ./packaging/ps2/build-frno7-kernel.sh [output-vmlinux-path]
#   PS2_KERNEL_COMMIT=<sha> ./packaging/ps2/build-frno7-kernel.sh
set -euo pipefail

if [ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ]; then
    cat <<'EOF'
Usage: build-frno7-kernel.sh [output-vmlinux-path]

Environment overrides:
  PS2_KERNEL_COMMIT   Pinned frno7/linux commit SHA (default: 82c5894db8469566d45c7f45bf4d3f230ce3da3f)
EOF
    exit 0
fi

OUT_ARG="${1:-dist/ps2/vmlinux}"
KERNEL_COMMIT="${PS2_KERNEL_COMMIT:-82c5894db8469566d45c7f45bf4d3f230ce3da3f}"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

if [[ "$OUT_ARG" = /* ]]; then
    OUT_ABS="$OUT_ARG"
else
    OUT_ABS="$REPO_ROOT/$OUT_ARG"
fi
OUT_HOST_DIR="$(dirname "$OUT_ABS")"
OUT_FILE_NAME="$(basename "$OUT_ABS")"
mkdir -p "$OUT_HOST_DIR"

exec docker run --rm \
    --user "$(id -u):$(id -g)" \
    -e HOME=/tmp \
    -v "$OUT_HOST_DIR:/out" \
    -e "PS2_KERNEL_COMMIT=$KERNEL_COMMIT" \
    -e "PS2_OUT_FILE=$OUT_FILE_NAME" \
    ristretto-ps2-dev:latest \
    bash -euo pipefail -c '
        mkdir -p /tmp/frno7/linux
        cd /tmp/frno7/linux
        echo "[ps2-kernel] Fetching pinned frno7/linux commit $PS2_KERNEL_COMMIT..."
        git init -q
        git remote add origin https://github.com/frno7/linux.git
        git fetch --depth 1 origin "$PS2_KERNEL_COMMIT"
        git checkout -q FETCH_HEAD
        echo "[ps2-kernel] Commit: $(git rev-parse --short HEAD) ($(git log -1 --format=%cs))"
        mipsel-linux-gnu-gcc --version | sed -n "1p"
        ARCH=mips CROSS_COMPILE=mipsel-linux-gnu- make ps2_defconfig
        # ps2_defconfig defaults CONFIG_INITRAMFS_SOURCE="../initramfs"; clear it so
        # vmlinux builds standalone and accepts our external dist/ps2/initrd.gz via kloader/PCSX2.
        scripts/config --set-str CONFIG_INITRAMFS_SOURCE ""
        # Ensure initramfs, evdev, uinput, fbdev, and ALSA/OSS sound are enabled if present.
        scripts/config --enable CONFIG_BLK_DEV_INITRD || true
        scripts/config --enable CONFIG_RD_GZIP || true
        scripts/config --enable CONFIG_INPUT_EVDEV || true
        scripts/config --enable CONFIG_INPUT_UINPUT || true
        ARCH=mips CROSS_COMPILE=mipsel-linux-gnu- make olddefconfig
        ARCH=mips CROSS_COMPILE=mipsel-linux-gnu- make -j"$(nproc)" vmlinux
        # Strip DWARF debug info so vmlinux (~7 MiB vs ~70 MiB) fits comfortably in 32/128 MiB RAM.
        mipsel-linux-gnu-strip --strip-debug -o "/out/$PS2_OUT_FILE" vmlinux
        ls -lh "/out/$PS2_OUT_FILE"
        file "/out/$PS2_OUT_FILE"
    '
