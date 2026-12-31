#!/usr/bin/env bash
# Launches the 256 MiB RAM / 64 KiB-page `qemu-system-ppc64` Linux VM (`ristretto-ps3-vm:latest`)
# to verify ELFv2 static musl + ELFv1 glibc binaries, `/dev/fb0`, `evdev`/`uinput`, ALSA `S16_BE`,
# and Shareware DOOM peak RSS with zero swap.
#
# Usage:
#   ./packaging/ps3/test-ps3-vm.sh [hw-only|full] [release|release-tests]
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
MODE="${1:-full}"
PROFILE="${2:-release}"
TIMEOUT_SEC="${PS3_VM_TIMEOUT_SEC:-900}"
VM_XMX="${PS3_VM_XMX:-48}"
VM_JPC_MODE="${PS3_VM_JPC_MODE:---doom}"
VM_HEADLESS_SEC="${RISTRETTO_JPC_HEADLESS_TIMEOUT_SEC:-1800}"

exec docker run --rm \
    -v "$REPO_ROOT:/workspace" \
    ristretto-ps3-vm:latest \
    timeout "$TIMEOUT_SEC" qemu-system-ppc64 \
        -M pseries -cpu power7 -m 256M -smp 2 \
        -nographic -nodefaults -serial stdio -device bochs-display,romfile="" \
        -kernel /opt/ps3-vm/vmlinuz \
        -initrd /opt/ps3-vm/initrd.cpio.gz \
        -append "console=hvc0 rdinit=/init quiet PS3_VM_MODE=$MODE PS3_VM_PROFILE=$PROFILE PS3_VM_XMX=$VM_XMX PS3_VM_JPC_MODE=$VM_JPC_MODE RISTRETTO_JPC_HEADLESS_TIMEOUT_SEC=$VM_HEADLESS_SEC" \
        -virtfs local,path=/workspace,mount_tag=ws,security_model=none,id=ws
