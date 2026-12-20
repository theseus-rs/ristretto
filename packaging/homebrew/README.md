# Homebrew Packaging Guide

Ristretto supports two Homebrew distribution channels using the same formula layout
(`keg_only :shadowed_by_macos` on macOS and `conflicts_with "openjdk"` on Linux, installing all 20
CLI binaries into `opt/ristretto/bin/`):

1. **`homebrew/homebrew-core` (`brew install ristretto`)** — source-built by Homebrew CI into
   official bottles from GitHub release tag archives (`vX.Y.Z.tar.gz`).
2. **`theseus-rs/homebrew-tap` (`brew install theseus-rs/tap/ristretto`)** — automated on every
   release by `.github/workflows/release.yml`, serving prebuilt `ristretto-<target>.tar.xz` bundles
   and retiring the 19 legacy `ristretto_*.rb` formulas (with `formula_renames.json` migrating
   `ristretto_java` -> `ristretto`).

## Submitting `ristretto` to `homebrew/homebrew-core`

### Pre-submission Checklist

- [ ] Cut a release tag (e.g. `v0.38.0`) that includes the `tls-rustls-aws-lc-rs` default features,
      `Cargo.lock`, and clean builds across macOS and Linux.
- [ ] Update the GitHub repository **About -> Website** URL from
      `https://theseus-rs.github.io/ristretto/ristretto_java/` to
      `https://theseus-rs.github.io/ristretto/`.
- [ ] Confirm `Cargo.toml`'s `workspace.package.rust-version` is less than or equal to Homebrew
      Core's current `rust` formula (`brew info rust`).
- [ ] Copy [`ristretto.rb`](ristretto.rb) to `Formula/r/ristretto.rb` in a fork of
      `Homebrew/homebrew-core`, remove the template header comments, set `url` to the released tag
      tarball, and fill in its `sha256`:
      ```shell
      curl -LsSf https://github.com/theseus-rs/ristretto/archive/refs/tags/vX.Y.Z.tar.gz | shasum -a 256
      ```

### Local Verification Before Opening the PR

```shell
HOMEBREW_NO_INSTALL_FROM_API=1 brew install --build-from-source --verbose Formula/r/ristretto.rb
HOMEBREW_NO_INSTALL_FROM_API=1 brew test Formula/r/ristretto.rb
HOMEBREW_NO_INSTALL_FROM_API=1 brew audit --new --formula --strict Formula/r/ristretto.rb
```

> **Build-time / LTO fallback:** The formula inherits `[profile.release]` (`lto = true`,
> `codegen-units = 1`). If Homebrew Core's `brew test-bot` runners hit timeout or memory limits
> linking all 20 binaries, add `ENV["CARGO_PROFILE_RELEASE_LTO"] = "thin"` at the top of
> `def install` (which keeps shared compilation while cutting link time and peak RSS 5–10x).

### Ongoing Updates

Once accepted into `homebrew/homebrew-core`, Homebrew's built-in `livecheck` and `autobump` track
standard GitHub release tags (`vX.Y.Z`) automatically—no extra PAT or push workflow is required.
Keep `workspace.package.rust-version` at or below Homebrew's stable `rust` version when cutting
releases so automated version-bump PRs build cleanly on day one.
