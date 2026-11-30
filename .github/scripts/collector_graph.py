"""Verify the Cargo dependency identity of the unified collector."""
import subprocess


def check_shipping_source(package, root):
    """Verify the packaged crate root contains its Cargo manifest."""
    if not (root / "Cargo.toml").is_file() and not (root / "src").is_dir():
        raise ValueError(f"invalid {package} package root: {root}")


def check_tree(output, expected):
    collectors = set()
    for line in output.splitlines():
        if not line:  # Cargo separates workspace roots with empty lines.
            continue
        package_id, _features = line.removesuffix(" (*)").rsplit("|", 1)
        name = package_id.split()[0]
        if name == "ristretto_gc":
            collectors.add(package_id)
    if collectors != {expected}:
        raise ValueError(f"expected {expected}, found {sorted(collectors)}")


def verify_tree(manifest, expected, *, target=None, package=None, feature_args=(), build_deps=True,
                cargo_cwd=None):
    args = ["cargo", "tree", "--locked", "--manifest-path", manifest,
            "--edges", "normal,build" if build_deps else "normal",
            "--prefix", "none", "--format", "{p}|{f}"]
    if package:
        args.extend(["--package", package])
    args.extend(feature_args)
    if target:
        args.extend(["--target", target])
    check_tree(subprocess.check_output(args, cwd=cargo_cwd or manifest.parent, text=True), expected)


def verify_workspace_tree(manifest, expected):
    """Check workspace-wide development, benchmark and target-specific dependencies."""
    args = ["cargo", "tree", "--locked", "--manifest-path", manifest, "--workspace",
            "--all-features", "--target", "all", "--edges", "normal,build,dev",
            "--prefix", "none", "--format", "{p}|{f}"]
    check_tree(subprocess.check_output(args, cwd=manifest.parent, text=True), expected)
