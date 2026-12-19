# JPC x86 Emulator (FreeDOS + Shareware DOOM v1.9)

Runs the pure-Java [JPC](https://github.com/ianopolous/JPC) x86 PC emulator inside Ristretto's
embedded JVM with Bochs BIOS/VGABIOS, FreeDOS, and **DOOM v1.9 Shareware** (`C:\DOOM\DOOM.EXE`).

## Quick Run

Boot FreeDOS into an interactive DOS prompt (with a **Launch DOOM** toolbar button):

```shell
cargo run --release -p jpc
```

Boot FreeDOS and automatically launch **Shareware DOOM v1.9**:

```shell
cargo run --release -p jpc -- --doom
```

Run a headless FreeDOS + Shareware DOOM verification check:

```shell
cargo run --release -p jpc -- --headless-test --doom
```

> **Note:** Always run with `--release` so the JVM JIT and x86 emulator run at full speed.

## Controls

- **DOS prompt:** Type commands directly (`c:`, `dir`, `doom` or `cd doom` then `doom`).
- **DOOM Shareware:**
  - `Arrow keys`: Move / Turn
  - `Ctrl`: Fire
  - `Space`: Open doors / Activate switches
  - `Alt` + `Left`/`Right`: Strafe
  - `Shift`: Run
  - `Esc`: Menu, `Enter`: Confirm, `1`–`7`: Weapons

## First-Run Caching

No third-party binaries or game assets are committed to the Ristretto repository. On first run, the
example downloads and SHA-256-verifies the pinned `ianopolous/JPC` source archive and Shareware
DOOM v1.9 (`doom_dos.ZIP`) directly on your machine, compiles JPC with the resolved JDK's
`javac --release 8`, builds a clean 16 MiB FAT16 hard-disk image containing `C:\DOOM\` (excluding
JPC's bundled `dosgames.img`), and caches the resulting local JAR under `~/.ristretto/jpc/`
(override with `RISTRETTO_JPC_CACHE_DIR`). Subsequent launches start immediately from cache.

## Licensing & Third-Party Software

- **Ristretto example Rust code (`examples/jpc/src/`)**: Dual-licensed `MIT OR Apache-2.0` (unpublished workspace example; downloads upstream archives locally on demand).
- **`RistrettoJpcLauncher.java`**: Licensed under the **MIT License** (`SPDX-License-Identifier: MIT`), which is compatible with GPL-2.0-only when compiled locally against JPC.
- **Downloaded upstream software (fetched locally at runtime, not redistributed by Ristretto)**:
  - **JPC**: GNU General Public License v2 only (`GPL-2.0-only`, `https://github.com/ianopolous/JPC`).
  - **FreeDOS** (`floppy.img`): GNU GPL v2.
  - **Bochs BIOS / VGABIOS** (`bios.bin`, `vgabios.bin`): GNU LGPL v2.1.
  - **DOOM v1.9 Shareware**: Proprietary non-commercial shareware by id Software (1993–1995), subject to id Software's shareware license terms.
