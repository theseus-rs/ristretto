# JPC x86 Emulator — FreeDOS & Shareware DOOM v1.9

Runs the pure-Java [JPC](https://github.com/ianopolous/JPC) x86 PC emulator inside Ristretto's
embedded JVM to boot **FreeDOS** and immediately launch **DOOM v1.9 Shareware** (`C:\DOOM\DOOM.EXE`)
with Sound Blaster 16 SFX and AdLib OPL3 music. Also includes a clean **FreeDOS 1.4** mode
(`--freedos`) without games.

## Quick Run

Boot FreeDOS and immediately play **Shareware DOOM v1.9** with audio (pass `--no-sound` to mute):

```shell
cargo run --release -p jpc_doom
```

Boot modern **FreeDOS 1.4** into an interactive DOS prompt (clean 16 MiB `C:` drive, no games):

```shell
cargo run --release -p jpc_doom -- --freedos
```

Run headless verification checks:

```shell
cargo run --release -p jpc_doom -- --headless-test
cargo run --release -p jpc_doom -- --headless-test --freedos
```

> **Note:** Always run with `--release` so the JVM JIT and x86 emulator run at full speed.
> Looking for Linux inside JPC? See [`examples/jpc_linux`](../jpc_linux/README.md).

## Controls

- **DOOM Shareware (default):**
  - `Arrow keys`: Move / Turn
  - `Ctrl`: Fire
  - `Space`: Open doors / Activate switches
  - `Alt` + `Left`/`Right`: Strafe
  - `Shift`: Run
  - `Esc`: Menu, `Enter`: Confirm, `1`–`7`: Weapons
- **FreeDOS 1.4 (`--freedos`):** Type DOS commands directly (`ver`, `mem`, `dir`, `c:`, `fdisk`, etc.).

## First-Run Caching

No third-party binaries or OS/game images are committed to the Ristretto repository. On first run,
the example downloads and SHA-256-verifies the pinned `ianopolous/JPC` source archive, the official
**FreeDOS 1.4 Floppy Edition** (`FD14-FloppyEdition.zip`), and Shareware DOOM v1.9 (`doom_dos.ZIP`)
directly on your machine, compiles JPC with the resolved JDK's `javac --release 8`, builds a clean
16 MiB FAT16 hard-disk image for FreeDOS 1.4 (without games) and a separate Shareware-DOOM-only
image (excluding JPC's bundled `dosgames.img`), and caches the resulting local JAR under
`~/.ristretto/jpc/` (override with `RISTRETTO_JPC_CACHE_DIR`). Subsequent launches start immediately
from cache.

## Licensing & Third-Party Software

- **Ristretto example Rust code (`examples/jpc_doom/src/`)**: Dual-licensed `MIT OR Apache-2.0` (unpublished workspace example; downloads upstream archives locally on demand).
- **`RistrettoJpcLauncher.java`**: Licensed under the **MIT License** (`SPDX-License-Identifier: MIT`), which is compatible with GPL-2.0-only when compiled locally against JPC.
- **Downloaded upstream software (fetched locally at runtime, not redistributed by Ristretto)**:
  - **JPC**: GNU General Public License v2 only (`GPL-2.0-only`, `https://github.com/ianopolous/JPC`).
  - **FreeDOS 1.4** (`FD14-FloppyEdition.zip`): GNU GPL v2 (`https://www.freedos.org/`).
  - **Bochs BIOS / VGABIOS** (`bios.bin`, `vgabios.bin`): GNU LGPL v2.1.
  - **DOOM v1.9 Shareware**: Proprietary non-commercial shareware by id Software (1993–1995), subject to id Software's shareware license terms.
