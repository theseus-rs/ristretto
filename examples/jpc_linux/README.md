# JPC x86 Emulator — Tiny Core Linux 16.2 (Linux 6.12)

Runs modern **Tiny Core Linux 16.2** (**Linux kernel 6.12.11**, GCC 14.2, BusyBox 1.36.1) inside the
pure-Java [JPC](https://github.com/ianopolous/JPC) x86 PC emulator on Ristretto's embedded JVM.

## Quick Run

Boot Tiny Core Linux 16.2 into an interactive `tc@box:~$` shell (96 MiB RAM, emulated Pentium II):

```shell
cargo run --release -p jpc_linux
```

Run a headless boot test that waits for `tc@box:~$` and verifies `uname -a` reports `6.12.11-tinycore`:

```shell
cargo run --release -p jpc_linux -- --headless-test
```

> **Note:** Always run with `--release` so the JVM JIT and x86 emulator run at full speed.
> Looking for FreeDOS & Shareware DOOM inside JPC? See [`examples/jpc_doom`](../jpc_doom/README.md).

## Commands to Try

Once the `tc@box:~$` prompt appears, try standard Linux commands:

- `uname -a` — inspect the Linux 6.12.11 kernel version
- `free -m` — view available RAM
- `cat /proc/cpuinfo` — inspect the emulated x86 Pentium II CPU
- `ps`, `top`, `dmesg`, `ls -la /`, `busybox` — explore the running system

## First-Run Caching & JPC Patches

No third-party binaries or OS images are committed to the Ristretto repository. On first run, the
example downloads and SHA-256-verifies the pinned `ianopolous/JPC` source archive and the official
**Tiny Core Linux 16.2** ISO (`Core-16.2.iso`), caches them under `~/.ristretto/jpc/` (override with
`RISTRETTO_JPC_CACHE_DIR`), and performs two automated preparation steps:

1. **Uncompressed Initramfs Boot ISO:** Extracts `/boot/vmlinuz`, `/boot/core.gz`, and
   `/boot/isolinux/isolinux.bin` in pure Rust, decompresses `core.gz` once on the host into
   `core.img` so the emulated x86 CPU skips gzip decompression at boot, and writes a cached
   El Torito ISO with instant-autoboot `isolinux.cfg`.
2. **Modern x86 Linux Fixes for JPC:** Patches upstream JPC before `javac --release 8` to fix
   `CR0.WP` supervisor write-protection (required by Linux 5.x/6.x), 32-bit `CMPXCHG8B` decoding
   and segment-base handling (`fs:` per-CPU SLUB atomics), 64-bit `LinearAddressSpace` TLB misses,
   and 4 MiB PSE / 2-way `FastTLB` performance.

Subsequent launches start immediately from cache.

## Licensing & Third-Party Software

- **Ristretto example Rust code (`examples/jpc_linux/src/`)**: Dual-licensed `MIT OR Apache-2.0` (unpublished workspace example; downloads upstream archives locally on demand).
- **`RistrettoJpcLinuxLauncher.java`**: Licensed under the **MIT License** (`SPDX-License-Identifier: MIT`), which is compatible with GPL-2.0-only when compiled locally against JPC.
- **Downloaded upstream software (fetched locally at runtime, not redistributed by Ristretto)**:
  - **JPC**: GNU General Public License v2 only (`GPL-2.0-only`, `https://github.com/ianopolous/JPC`).
  - **Tiny Core Linux 16.2** (`Core-16.2.iso`): Linux kernel, BusyBox, glibc, and Tiny Core scripts (GNU GPL v2 / LGPL, `http://tinycorelinux.net/`).
  - **Bochs BIOS / VGABIOS** (`bios.bin`, `vgabios.bin`): GNU LGPL v2.1.
