#!/usr/bin/env bash
# Prepares or verifies a Big-Endian Java 25 runtime directory (`JAVA_HOME`) for Ristretto on
# PlayStation 3 Linux (PowerPC64 Big-Endian).
#
# OpenJDK's Java-side `jdk.internal.jimage.BasicImageReader` reads `lib/modules` in host native
# byte order (`0xCAFEDADA` -> `ca fe da da` on Big-Endian). This script either:
#   1. Verifies an existing native ppc64 big-endian Java 25 `JAVA_HOME`, OR
#   2. Copies a full standard Java 25 runtime tree (e.g. Corretto 25 / OpenJDK 25 from x64 or
#      aarch64, keeping the complete unmodified standard module set — no jlink stripping) and
#      repacks `lib/modules` from little-endian to big-endian using Ristretto's `repack_endian`
#      utility (`ristretto_jimage::ImageWriter`).
#
# Usage:
#   ./prepare-be-jdk25.sh --verify <java-home>
#   ./prepare-be-jdk25.sh <src-jdk25-home> <dst-be-jdk25-home> [--repack-bin <path>]
set -euo pipefail

usage() {
    cat <<'EOF'
Usage:
  prepare-be-jdk25.sh --verify <java-home>
  prepare-be-jdk25.sh <src-jdk25-home> <dst-be-jdk25-home> [--repack-bin <path>]

Options:
  --verify <dir>        Validate that <dir>/lib/modules is a Big-Endian JImage (CA FE DA DA).
  --repack-bin <path>   Path to a prebuilt `repack_endian` helper binary (otherwise runs
                        `cargo run --release -p ristretto_jimage --example repack_endian`).
  -h, --help            Show this help message.
EOF
}

read_jimage_magic() {
    local modules="$1"
    if [ ! -f "$modules" ]; then
        echo "MISSING"
        return 0
    fi
    od -An -tx1 -N4 "$modules" | tr -d ' \n'
}

verify_be_jdk() {
    local home="$1"
    local modules="$home/lib/modules"
    local magic
    magic="$(read_jimage_magic "$modules")"
    case "$magic" in
        cafedada)
            echo "[ok] $home: lib/modules is Big-Endian JImage (CA FE DA DA, $(du -h "$modules" | cut -f1))"
            if [ -f "$home/version.txt" ]; then
                echo "[ok] version.txt: $(cat "$home/version.txt")"
            elif [ -f "$home/release" ]; then
                grep '^JAVA_VERSION=' "$home/release" || true
            else
                echo "[warn] neither version.txt nor release found in $home" >&2
            fi
            return 0
            ;;
        dadafeca)
            echo "[error] $home/lib/modules is Little-Endian (DA DA FE CA); repack with:" >&2
            echo "        $0 \"$home\" \"${home}-be\"" >&2
            return 1
            ;;
        MISSING)
            echo "[error] $modules not found" >&2
            return 1
            ;;
        *)
            echo "[error] $modules has unrecognized JImage magic: $magic" >&2
            return 1
            ;;
    esac
}

if [ $# -lt 1 ]; then
    usage >&2
    exit 2
fi

case "${1:-}" in
    -h|--help)
        usage
        exit 0
        ;;
    --verify)
        [ $# -eq 2 ] || { usage >&2; exit 2; }
        verify_be_jdk "$2"
        exit $?
        ;;
esac

[ $# -ge 2 ] || { usage >&2; exit 2; }
SRC_HOME="$1"
DST_HOME="$2"
shift 2

REPACK_BIN=""
while [ $# -gt 0 ]; do
    case "$1" in
        --repack-bin)
            if [ $# -lt 2 ] || [ -z "$2" ]; then
                echo "[error] --repack-bin requires a path argument" >&2
                usage >&2
                exit 2
            fi
            REPACK_BIN="$2"
            shift 2
            ;;
        *)
            echo "Unknown option: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

if [ ! -f "$SRC_HOME/lib/modules" ]; then
    echo "[error] Source JDK missing $SRC_HOME/lib/modules" >&2
    exit 1
fi

mkdir -p "$DST_HOME"
SRC_REAL="$(cd "$SRC_HOME" && pwd -P)"
DST_REAL="$(cd "$DST_HOME" && pwd -P)"
if [ "$SRC_REAL" = "$DST_REAL" ]; then
    echo "[error] Source and destination JDK directories must differ: $SRC_REAL" >&2
    exit 2
fi

mkdir -p "$DST_HOME/lib"
for f in release version.txt; do
    if [ -f "$SRC_HOME/$f" ]; then
        cp -a "$SRC_HOME/$f" "$DST_HOME/$f"
    fi
done
if [ -d "$SRC_HOME/conf" ]; then
    rm -rf "$DST_HOME/conf"
    cp -a "$SRC_HOME/conf" "$DST_HOME/conf"
fi
# Copy non-native-library Java runtime data files from lib/ (tzdb.dat, security, fontconfig, etc.)
# while skipping host-architecture .so/.dylib/.dll files that cannot be loaded on PS3 PPC64BE.
for item in "$SRC_HOME/lib"/*; do
    [ -e "$item" ] || continue
    base="$(basename "$item")"
    case "$base" in
        modules|*.so|*.so.*|*.dylib|*.dll|server|client|jli)
            continue
            ;;
        *)
            rm -rf "$DST_HOME/lib/$base"
            cp -a "$item" "$DST_HOME/lib/$base"
            ;;
    esac
done

SRC_MAGIC="$(read_jimage_magic "$SRC_HOME/lib/modules")"
if [ "$SRC_MAGIC" = "cafedada" ]; then
    echo "[info] Source lib/modules is already Big-Endian; copying directly."
    rm -f "$DST_HOME/lib/modules"
    cp -a "$SRC_HOME/lib/modules" "$DST_HOME/lib/modules"
elif [ "$SRC_MAGIC" = "dadafeca" ]; then
    echo "[info] Repacking $SRC_HOME/lib/modules (LE) -> $DST_HOME/lib/modules (BE)..."
    if [ -n "$REPACK_BIN" ]; then
        "$REPACK_BIN" "$SRC_HOME/lib/modules" "$DST_HOME/lib/modules" big
    else
        SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
        REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
        cargo run --manifest-path "$REPO_ROOT/Cargo.toml" --release \
            -p ristretto_jimage --example repack_endian -- \
            "$SRC_HOME/lib/modules" "$DST_HOME/lib/modules" big
    fi
else
    echo "[error] Unrecognized JImage magic '$SRC_MAGIC' in $SRC_HOME/lib/modules" >&2
    exit 1
fi

verify_be_jdk "$DST_HOME"
