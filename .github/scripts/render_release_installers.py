#!/usr/bin/env python3
"""Render unified Ristretto installers and Homebrew tap formula from release checksums."""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import re

HOMEBREW_TARGETS: tuple[str, ...] = (
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
    "aarch64-unknown-linux-gnu",
    "x86_64-unknown-linux-gnu",
)

SHA256_RE = re.compile(r"^([0-9a-f]{64})\s+\*?(\S+)$")


def normalize_tag_and_version(tag: str) -> tuple[str, str]:
    clean_tag = tag.strip()
    if not clean_tag:
        raise ValueError("release tag must not be empty")
    version = clean_tag.removeprefix("v")
    if not version:
        raise ValueError(f"invalid release tag: {tag!r}")
    return clean_tag, version


def read_checksum(checksum_dir: Path, archive_name: str) -> str:
    checksum_path = checksum_dir / f"{archive_name}.sha256"
    if not checksum_path.is_file():
        raise FileNotFoundError(f"missing checksum file: {checksum_path}")
    raw = checksum_path.read_text(encoding="utf-8").strip().splitlines()
    if not raw:
        raise ValueError(f"empty checksum file: {checksum_path}")
    match = SHA256_RE.match(raw[0].strip())
    if not match:
        raise ValueError(f"invalid checksum line in {checksum_path}: {raw[0]!r}")
    digest, recorded_name = match.groups()
    if Path(recorded_name).name != archive_name:
        raise ValueError(
            f"checksum filename mismatch in {checksum_path}: expected {archive_name}, got {recorded_name}"
        )
    return digest


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def render_shell_installer(*, repo: str, tag: str) -> str:
    return f"""#!/usr/bin/env sh
# Unified installer for the Ristretto JVM and JDK toolchain.
# Installs all Ristretto CLI tools into ${{RISTRETTO_INSTALL_DIR:-$HOME/.local/bin}}.
set -eu

REPO="{repo}"
VERSION="${{RISTRETTO_VERSION:-{tag}}}"
INSTALL_DIR="${{RISTRETTO_INSTALL_DIR:-$HOME/.local/bin}}"

say() {{
  printf '%s\\n' "$*"
}}

err() {{
  printf 'error: %s\\n' "$*" >&2
  exit 1
}}

need_cmd() {{
  if ! command -v "$1" >/dev/null 2>&1; then
    err "required command not found: $1"
  fi
}}

detect_libc() {{
  if [ -e /etc/alpine-release ]; then
    printf 'musl'
    return
  fi
  if command -v ldd >/dev/null 2>&1; then
    if ldd --version 2>&1 | grep -qi musl; then
      printf 'musl'
      return
    fi
  fi
  for loader in /lib/ld-musl-*.so.1 /usr/lib/ld-musl-*.so.1; do
    if [ -e "$loader" ]; then
      printf 'musl'
      return
    fi
  done
  printf 'gnu'
}}

detect_target() {{
  if [ -n "${{RISTRETTO_TARGET:-}}" ]; then
    printf '%s' "$RISTRETTO_TARGET"
    return
  fi

  os="$(uname -s)"
  arch="$(uname -m)"

  case "$os" in
    Darwin)
      case "$arch" in
        arm64|aarch64) printf 'aarch64-apple-darwin' ;;
        x86_64) printf 'x86_64-apple-darwin' ;;
        *) err "unsupported macOS architecture: $arch" ;;
      esac
      ;;
    Linux)
      libc="$(detect_libc)"
      case "$arch" in
        x86_64|amd64) printf 'x86_64-unknown-linux-%s' "$libc" ;;
        aarch64|arm64) printf 'aarch64-unknown-linux-%s' "$libc" ;;
        riscv64) printf 'riscv64gc-unknown-linux-%s' "$libc" ;;
        s390x) printf 's390x-unknown-linux-gnu' ;;
        ppc64le) printf 'powerpc64le-unknown-linux-gnu' ;;
        ppc64) printf 'powerpc64-unknown-linux-gnu' ;;
        loongarch64) printf 'loongarch64-unknown-linux-%s' "$libc" ;;
        sparc64) printf 'sparc64-unknown-linux-gnu' ;;
        i686|i386) printf 'i686-unknown-linux-%s' "$libc" ;;
        armv7*|armhf) printf 'armv7-unknown-linux-%seabihf' "$libc" ;;
        *) err "unsupported Linux architecture: $arch" ;;
      esac
      ;;
    FreeBSD)
      case "$arch" in
        amd64|x86_64) printf 'x86_64-unknown-freebsd' ;;
        i386|i686) printf 'i686-unknown-freebsd' ;;
        *) err "unsupported FreeBSD architecture: $arch" ;;
      esac
      ;;
    NetBSD)
      case "$arch" in
        amd64|x86_64) printf 'x86_64-unknown-netbsd' ;;
        *) err "unsupported NetBSD architecture: $arch" ;;
      esac
      ;;
    DragonFly)
      case "$arch" in
        x86_64) printf 'x86_64-unknown-dragonfly' ;;
        *) err "unsupported DragonFly architecture: $arch" ;;
      esac
      ;;
    SunOS)
      case "$arch" in
        i86pc|amd64|x86_64) printf 'x86_64-pc-solaris' ;;
        sun4v|sun4u|sparc*) printf 'sparcv9-sun-solaris' ;;
        *) err "unsupported SunOS architecture: $arch" ;;
      esac
      ;;
    *)
      err "unsupported operating system: $os"
      ;;
  esac
}}

verify_sha256() {{
  expected_file="$1"
  archive_file="$2"
  expected="$(awk '{{print $1; exit}}' "$expected_file")"
  [ -n "$expected" ] || err "empty checksum file: $expected_file"

  if command -v sha256sum >/dev/null 2>&1; then
    actual="$(sha256sum "$archive_file" | awk '{{print $1}}')"
  elif command -v shasum >/dev/null 2>&1; then
    actual="$(shasum -a 256 "$archive_file" | awk '{{print $1}}')"
  else
    err "neither sha256sum nor shasum is available to verify download integrity"
  fi

  if [ "$expected" != "$actual" ]; then
    err "SHA-256 mismatch for $archive_file (expected $expected, got $actual)"
  fi
}}

main() {{
  need_cmd curl
  need_cmd tar
  need_cmd awk
  need_cmd mktemp

  target="$(detect_target)"
  archive="ristretto-${{target}}.tar.xz"
  base_url="https://github.com/${{REPO}}/releases/download/${{VERSION}}"

  tmp_dir="$(mktemp -d)"
  trap 'rm -rf "$tmp_dir"' EXIT INT TERM

  say "Downloading Ristretto ${{VERSION}} (${{target}})..."
  curl --proto '=https' --tlsv1.2 --fail --silent --show-error --location \
    "${{base_url}}/${{archive}}" -o "${{tmp_dir}}/${{archive}}"
  curl --proto '=https' --tlsv1.2 --fail --silent --show-error --location \
    "${{base_url}}/${{archive}}.sha256" -o "${{tmp_dir}}/${{archive}}.sha256"

  verify_sha256 "${{tmp_dir}}/${{archive}}.sha256" "${{tmp_dir}}/${{archive}}"

  mkdir -p "${{tmp_dir}}/extract"
  tar -xJf "${{tmp_dir}}/${{archive}}" -C "${{tmp_dir}}/extract"

  bin_src="${{tmp_dir}}/extract/ristretto-${{target}}/bin"
  [ -d "$bin_src" ] || err "unexpected archive layout: missing ristretto-${{target}}/bin"

  mkdir -p "$INSTALL_DIR"
  installed=""
  for bin in "$bin_src"/*; do
    [ -f "$bin" ] || continue
    name="$(basename "$bin")"
    cp -f "$bin" "${{INSTALL_DIR}}/${{name}}"
    chmod 0755 "${{INSTALL_DIR}}/${{name}}"
    installed="${{installed}} ${{name}}"
  done

  say "Installed Ristretto ${{VERSION}} tools to ${{INSTALL_DIR}}:${{installed}}"

  case ":${{PATH}}:" in
    *":${{INSTALL_DIR}}:"*) ;;
    *)
      say ""
      say "Add ${{INSTALL_DIR}} to your PATH to run Ristretto tools directly:"
      say "  export PATH=\\"${{INSTALL_DIR}}:\\$PATH\\""
      ;;
  esac
}}

main "$@"
"""


def render_powershell_installer(*, repo: str, tag: str) -> str:
    return f"""# Unified installer for the Ristretto JVM and JDK toolchain.
# Installs all Ristretto CLI tools into $env:RISTRETTO_INSTALL_DIR or %LOCALAPPDATA%\\ristretto\\bin.
$ErrorActionPreference = "Stop"

$Repo = "{repo}"
$Version = if ($env:RISTRETTO_VERSION) {{ $env:RISTRETTO_VERSION }} else {{ "{tag}" }}
$InstallDir = if ($env:RISTRETTO_INSTALL_DIR) {{
    $env:RISTRETTO_INSTALL_DIR
}} else {{
    Join-Path $env:LOCALAPPDATA "ristretto\\bin"
}}

function Get-RistrettoTarget {{
    if ($env:RISTRETTO_TARGET) {{
        return $env:RISTRETTO_TARGET
    }}
    $arch = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture
    switch ($arch) {{
        "X64"   {{ return "x86_64-pc-windows-msvc" }}
        "Arm64" {{ return "aarch64-pc-windows-msvc" }}
        default {{ throw "Unsupported Windows architecture: $arch" }}
    }}
}}

$Target = Get-RistrettoTarget
$Archive = "ristretto-$Target.zip"
$BaseUrl = "https://github.com/$Repo/releases/download/$Version"
$TempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("ristretto-install-" + [System.Guid]::NewGuid().ToString("N"))

try {{
    New-Item -ItemType Directory -Path $TempDir -Force | Out-Null
    $ArchivePath = Join-Path $TempDir $Archive
    $ChecksumPath = Join-Path $TempDir "$Archive.sha256"

    Write-Host "Downloading Ristretto $Version ($Target)..."
    Invoke-WebRequest -Uri "$BaseUrl/$Archive" -OutFile $ArchivePath -UseBasicParsing
    Invoke-WebRequest -Uri "$BaseUrl/$Archive.sha256" -OutFile $ChecksumPath -UseBasicParsing

    $ExpectedHash = ((Get-Content -Path $ChecksumPath -Raw).Trim() -split '\\s+')[0].ToLowerInvariant()
    $ActualHash = (Get-FileHash -Path $ArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($ExpectedHash -ne $ActualHash) {{
        throw "SHA-256 mismatch for $Archive (expected $ExpectedHash, got $ActualHash)"
    }}

    $ExtractDir = Join-Path $TempDir "extract"
    Expand-Archive -Path $ArchivePath -DestinationPath $ExtractDir -Force

    $BinSrc = Join-Path $ExtractDir "ristretto-$Target\\bin"
    if (-not (Test-Path -Path $BinSrc -PathType Container)) {{
        throw "Unexpected archive layout: missing ristretto-$Target\\bin"
    }}

    New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    $Installed = @()
    Get-ChildItem -Path $BinSrc -File | ForEach-Object {{
        Copy-Item -Path $_.FullName -Destination (Join-Path $InstallDir $_.Name) -Force
        $Installed += $_.Name
    }}

    Write-Host ("Installed Ristretto $Version tools to $InstallDir`: " + ($Installed -join ", "))

    $PathEntries = @($env:PATH -split ';') | ForEach-Object {{ $_.TrimEnd('\\') }}
    if ($PathEntries -notcontains $InstallDir.TrimEnd('\\')) {{
        Write-Host ""
        Write-Host "Add $InstallDir to your PATH to run Ristretto tools directly:"
        Write-Host "  `$env:PATH = `"$InstallDir;`$env:PATH`""
        Write-Host "To persist for your user account:"
        Write-Host "  [Environment]::SetEnvironmentVariable('PATH', `"$InstallDir;`" + [Environment]::GetEnvironmentVariable('PATH', 'User'), 'User')"
    }}
}} finally {{
    if (Test-Path -Path $TempDir) {{
        Remove-Item -Path $TempDir -Recurse -Force -ErrorAction SilentlyContinue
    }}
}}
"""


def render_tap_formula(*, repo: str, tag: str, version: str, checksums: dict[str, str]) -> str:
    base_url = f"https://github.com/{repo}/releases/download/{tag}"
    return f"""# frozen_string_literal: true

class Ristretto < Formula
  desc "Java Virtual Machine (JVM) and JDK toolchain written in Rust"
  homepage "https://theseus-rs.github.io/ristretto/"
  version "{version}"
  license any_of: ["Apache-2.0", "MIT"]

  keg_only :shadowed_by_macos

  on_macos do
    on_arm do
      url "{base_url}/ristretto-aarch64-apple-darwin.tar.xz"
      sha256 "{checksums['aarch64-apple-darwin']}"
    end
    on_intel do
      url "{base_url}/ristretto-x86_64-apple-darwin.tar.xz"
      sha256 "{checksums['x86_64-apple-darwin']}"
    end
  end

  on_linux do
    on_arm do
      url "{base_url}/ristretto-aarch64-unknown-linux-gnu.tar.xz"
      sha256 "{checksums['aarch64-unknown-linux-gnu']}"
    end
    on_intel do
      url "{base_url}/ristretto-x86_64-unknown-linux-gnu.tar.xz"
      sha256 "{checksums['x86_64-unknown-linux-gnu']}"
    end

    conflicts_with "openjdk", because: "both install Java toolchain binaries"
  end

  def install
    bin.install Dir["bin/*"]
  end

  test do
    assert_match version.to_s, shell_output("#{{bin}}/java --version")

    (testpath/"src/java/lang/Object.java").write <<~JAVA
      package java.lang;
      public class Object {{}}
    JAVA
    (testpath/"src/Hello.java").write <<~JAVA
      public class Hello {{
        public static int answer() {{
          return 42;
        }}
      }}
    JAVA

    out_dir = testpath/"classes"
    system bin/"javac", "--system", "none", "-d", out_dir,
           testpath/"src/java/lang/Object.java",
           testpath/"src/Hello.java"
    assert_path_exists out_dir/"Hello.class"

    javap_out = shell_output("#{{bin}}/javap -c #{{out_dir}}/Hello.class")
    assert_match "public static int answer();", javap_out

    jar_path = testpath/"hello.jar"
    system bin/"jar", "--create", "--file", jar_path, "-C", out_dir, "Hello.class"
    assert_match "Hello.class", shell_output("#{{bin}}/jar --list --file #{{jar_path}}")
  end
end
"""


def render_formula_renames() -> str:
    return json.dumps({"ristretto_java": "ristretto"}, indent=2, sort_keys=True) + "\n"


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", default="theseus-rs/ristretto", help="GitHub owner/repo")
    parser.add_argument("--tag", required=True, help="Release tag (e.g., v0.38.0)")
    parser.add_argument(
        "--checksum-dir",
        type=Path,
        required=True,
        help="Directory containing ristretto-<target>.tar.xz.sha256 files",
    )
    parser.add_argument(
        "--installers-out",
        type=Path,
        required=True,
        help="Directory to write ristretto-installer.{sh,ps1} and their .sha256 files",
    )
    parser.add_argument(
        "--tap-out",
        type=Path,
        required=True,
        help="Directory to write Formula/ristretto.rb and formula_renames.json",
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    tag, version = normalize_tag_and_version(args.tag)

    checksums = {
        target: read_checksum(args.checksum_dir, f"ristretto-{target}.tar.xz")
        for target in HOMEBREW_TARGETS
    }

    args.installers_out.mkdir(parents=True, exist_ok=True)
    sh_content = render_shell_installer(repo=args.repo, tag=tag).encode("utf-8")
    sh_path = args.installers_out / "ristretto-installer.sh"
    sh_path.write_bytes(sh_content)
    sh_path.chmod(0o755)
    (args.installers_out / "ristretto-installer.sh.sha256").write_text(
        f"{sha256_bytes(sh_content)}  ristretto-installer.sh\n",
        encoding="utf-8",
    )

    ps1_content = render_powershell_installer(repo=args.repo, tag=tag).encode("utf-8")
    ps1_path = args.installers_out / "ristretto-installer.ps1"
    ps1_path.write_bytes(ps1_content)
    (args.installers_out / "ristretto-installer.ps1.sha256").write_text(
        f"{sha256_bytes(ps1_content)}  ristretto-installer.ps1\n",
        encoding="utf-8",
    )

    formula_dir = args.tap_out / "Formula"
    formula_dir.mkdir(parents=True, exist_ok=True)
    (formula_dir / "ristretto.rb").write_text(
        render_tap_formula(repo=args.repo, tag=tag, version=version, checksums=checksums),
        encoding="utf-8",
    )
    (args.tap_out / "formula_renames.json").write_text(
        render_formula_renames(),
        encoding="utf-8",
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
