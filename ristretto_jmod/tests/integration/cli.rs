//! Integration tests for the `ristretto_jmod` `OpenJDK` 25 compatible CLI, binary execution,
//! and differential parity against local `OpenJDK` 25 `jmod` (when installed).

use ristretto_classfile::attributes::{
    Attribute, Exports, ExportsFlags, ModuleAccessFlags, ModuleAttribute, Provides, Requires,
    RequiresFlags,
};
use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, JAVA_25};
use ristretto_jmod::cli::{EXIT_ABNORMAL, EXIT_CMDERR, EXIT_OK, EXIT_SYSERR, run};
#[cfg(not(target_family = "wasm"))]
use ristretto_jmod::{JmodArchive, compute_jmod_hash};
use std::fs;
use std::io::Write;
use std::path::Path;
#[cfg(not(target_family = "wasm"))]
use std::path::PathBuf;
#[cfg(not(target_family = "wasm"))]
use std::process::Command;

fn run_cli(args: &[&str]) -> (u8, String, String) {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = run(&owned, &mut stdout, &mut stderr);
    (
        code,
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    )
}

fn create_tempdir() -> std::io::Result<tempfile::TempDir> {
    #[cfg(target_family = "wasm")]
    {
        tempfile::tempdir_in("/tmp")
    }
    #[cfg(not(target_family = "wasm"))]
    {
        tempfile::tempdir()
    }
}

fn minimal_class_bytes(internal_name: &str) -> Result<Vec<u8>, ristretto_classfile::Error> {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class(internal_name)?;
    let super_class = cp.add_class("java/lang/Object")?;
    let cf = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        this_class,
        super_class,
        ..ClassFile::default()
    };
    let mut bytes = Vec::new();
    cf.to_bytes(&mut bytes)?;
    Ok(bytes)
}

fn build_module_info(
    name: &str,
    requires_mods: &[(&str, RequiresFlags)],
    exports_pkgs: &[&str],
    provides: Option<(&str, &[&str])>,
) -> Result<Vec<u8>, ristretto_classfile::Error> {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("module-info")?;
    let module_name_index = cp.add_module(name)?;
    let attr_name = cp.add_utf8("Module")?;

    let mut requires = Vec::new();
    for &(req, flags) in requires_mods {
        requires.push(Requires {
            index: cp.add_module(req)?,
            flags,
            version_index: 0,
        });
    }
    let mut exports = Vec::new();
    for &pkg in exports_pkgs {
        exports.push(Exports {
            index: cp.add_package(pkg)?,
            flags: ExportsFlags::empty(),
            to_index: vec![],
        });
    }
    let mut provides_vec = Vec::new();
    if let Some((svc, impls)) = provides {
        let index = cp.add_class(svc)?;
        let mut with_index = Vec::new();
        for &imp in impls {
            with_index.push(cp.add_class(imp)?);
        }
        provides_vec.push(Provides { index, with_index });
    }

    let cf = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::MODULE,
        this_class,
        attributes: vec![Attribute::Module {
            name_index: attr_name,
            module: Box::new(ModuleAttribute {
                module_name_index,
                flags: ModuleAccessFlags::empty(),
                version_index: 0,
                requires,
                exports,
                opens: vec![],
                uses: vec![],
                provides: provides_vec,
            }),
        }],
        ..ClassFile::default()
    };
    let mut bytes = Vec::new();
    cf.to_bytes(&mut bytes)?;
    Ok(bytes)
}

struct FailingWriter;

impl Write for FailingWriter {
    fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("simulated write failure"))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn cli_help_version_and_error_exit_codes() {
    // No arguments -> exit 2
    let (code, out, err) = run_cli(&[]);
    assert_eq!(code, EXIT_CMDERR);
    assert_eq!(out, "");
    assert!(err.contains("one of create, extract, list, describe, or hash must be specified"));
    assert!(err.contains("Usage: jmod"));

    // Unknown mode -> exit 2
    let (code, _, err) = run_cli(&["bogus"]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("mode must be one of create, extract, list, describe, or hash: bogus"));

    // Help flags -> stdout, exit 0
    for flag in ["--help", "-h", "-?"] {
        let (code, out, err) = run_cli(&[flag]);
        assert_eq!(code, EXIT_OK, "flag={flag}");
        assert!(out.contains("Usage: jmod (create|extract|list|describe|hash)"));
        assert!(!out.contains("--warn-if-resolved"));
        assert_eq!(err, "");
    }

    // --help-extra includes extra options
    let (code, out, err) = run_cli(&["--help-extra"]);
    assert_eq!(code, EXIT_OK);
    assert!(out.contains("--do-not-resolve-by-default"));
    assert!(out.contains("--warn-if-resolved"));
    assert_eq!(err, "");

    // --version -> stdout, exit 0
    let (code, out, err) = run_cli(&["--version"]);
    assert_eq!(code, EXIT_OK);
    assert!(out.trim().starts_with("25."));
    assert_eq!(err, "");

    // Missing jmod-file for list/describe/extract/create -> exit 2
    for mode in ["list", "describe", "extract", "create"] {
        let (code, _, err) = run_cli(&[mode]);
        assert_eq!(code, EXIT_CMDERR, "mode={mode}");
        assert!(err.contains("jmod-file must be specified"));
    }

    // Missing file on disk -> exit 2
    for mode in ["list", "describe", "extract"] {
        let (code, _, err) = run_cli(&[mode, "/definitely/missing/file.jmod"]);
        assert_eq!(code, EXIT_CMDERR, "mode={mode}");
        assert!(err.contains("no jmod file found"));
    }

    // Unknown option -> exit 2
    let (code, _, err) = run_cli(&["create", "--bogus-opt", "out.jmod"]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("bogus-opt is not a recognized option"));

    // Mode-mismatched options -> exit 2
    let (code, _, err) = run_cli(&["list", "--dir", "/tmp", "a.jmod"]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("--dir is only valid in extract mode"));

    let (code, _, err) = run_cli(&["create", "--dry-run", "a.jmod"]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("--dry-run is only valid in hash mode"));

    let (code, _, err) = run_cli(&["describe", "--main-class", "Main", "a.jmod"]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("--main-class is only valid in create mode"));

    let (code, _, err) = run_cli(&["hash", "unexpected.jmod"]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("too many arguments"));

    // Invalid --compress, --date, --warn-if-resolved, --module-version
    let (code, _, err) = run_cli(&["create", "--compress=zip-99", "a.jmod"]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("--compress"));

    let (code, _, err) = run_cli(&["create", "--date=bad-date", "a.jmod"]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("--date"));

    let (code, _, err) = run_cli(&["create", "--warn-if-resolved=nope", "a.jmod"]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("--warn-if-resolved"));

    let (code, _, err) = run_cli(&["create", "--module-version=abc", "a.jmod"]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("invalid module version"));

    // Hash missing required options -> exit 2
    let (code, _, err) = run_cli(&["hash"]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("--hash-modules"));

    let (code, _, err) = run_cli(&["hash", "--hash-modules", ".*"]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("--module-path"));

    // Bad magic file -> EXIT_ABNORMAL (4)
    let dir = create_tempdir().unwrap();
    let bad_file = dir.path().join("bad.jmod");
    fs::write(&bad_file, b"NOT_A_JMOD").unwrap();
    let (code, _, err) = run_cli(&["list", bad_file.to_str().unwrap()]);
    assert_eq!(code, EXIT_ABNORMAL);
    assert!(err.contains("Invalid JMOD file"));

    // Failing stdout writer -> EXIT_SYSERR (3)
    let mut err_buf = Vec::new();
    let code = run(&["--version".to_string()], &mut FailingWriter, &mut err_buf);
    assert_eq!(code, EXIT_SYSERR);
    assert!(String::from_utf8_lossy(&err_buf).contains("simulated write failure"));
}

#[test]
fn cli_full_lifecycle_and_argfiles() {
    let dir = create_tempdir().unwrap();
    let cls_a = dir.path().join("cls_a");
    let cls_b = dir.path().join("cls_b");
    let conf = dir.path().join("conf");
    let cmds = dir.path().join("cmds");
    let libs = dir.path().join("libs");
    let legal = dir.path().join("legal");
    let mods = dir.path().join("mods");

    fs::create_dir_all(cls_a.join("pkg/a")).unwrap();
    fs::create_dir_all(cls_a.join("pkg/internal")).unwrap();
    fs::create_dir_all(cls_b.join("pkg/b")).unwrap();
    fs::create_dir_all(&conf).unwrap();
    fs::create_dir_all(&cmds).unwrap();
    fs::create_dir_all(&libs).unwrap();
    fs::create_dir_all(&legal).unwrap();
    fs::create_dir_all(&mods).unwrap();

    fs::write(
        cls_a.join("module-info.class"),
        build_module_info(
            "demo.a",
            &[("java.base", RequiresFlags::MANDATED)],
            &["pkg/a"],
            Some(("java/lang/Runnable", &["pkg/a/Main"])),
        )
        .unwrap(),
    )
    .unwrap();
    fs::write(
        cls_a.join("pkg/a/Main.class"),
        minimal_class_bytes("pkg/a/Main").unwrap(),
    )
    .unwrap();
    fs::write(
        cls_a.join("pkg/internal/Helper.class"),
        minimal_class_bytes("pkg/internal/Helper").unwrap(),
    )
    .unwrap();
    fs::write(cls_a.join("pkg/a/skip.tmp"), b"ignored").unwrap();
    fs::write(conf.join("app.conf"), b"x=1\n").unwrap();
    fs::write(cmds.join("demo-bin"), b"#!/bin/sh\n").unwrap();
    fs::write(libs.join("libdemo.so"), b"ELF").unwrap();
    fs::write(legal.join("LICENSE"), b"Apache-2.0\n").unwrap();

    fs::write(
        cls_b.join("module-info.class"),
        build_module_info(
            "demo.b",
            &[
                ("java.base", RequiresFlags::MANDATED),
                ("demo.a", RequiresFlags::empty()),
            ],
            &["pkg/b"],
            None,
        )
        .unwrap(),
    )
    .unwrap();
    fs::write(
        cls_b.join("pkg/b/App.class"),
        minimal_class_bytes("pkg/b/App").unwrap(),
    )
    .unwrap();

    let jmod_a = mods.join("demo.a.jmod");
    let jmod_b = mods.join("demo.b.jmod");

    // Create demo.a using @argfile!
    let argfile = dir.path().join("create.args");
    let esc = |p: &Path| p.display().to_string().replace('\\', "\\\\");
    fs::write(
        &argfile,
        format!(
            "# Create demo.a via argfile\n\
             \"cre\\\r\n  ate\r\n\
             --class-path \"{}\"\n\
             --config \"{}\"\n\
             --cmds \"{}\"\n\
             --libs \"{}\"\n\
             --legal-notices \"{}\"\n\
             --main-class pkg.a.Main\n\
             --module-version 1.0.0\n\
             --target-platform linux-amd64\n\
             --do-not-resolve-by-default\n\
             --warn-if-resolved incubating\n\
             --exclude glob:**/*.tmp\n\
             --compress=zip-6\n\
             --date=2022-02-12T12:30:00-05:00\n\
             \"{}\"\n",
            esc(&cls_a),
            esc(&conf),
            esc(&cmds),
            esc(&libs),
            esc(&legal),
            esc(&jmod_a),
        ),
    )
    .unwrap();
    let at_arg = format!("@{}", argfile.display());
    let (code, _, err) = run_cli(&[&at_arg]);
    assert_eq!(code, EXIT_OK, "err={err}");

    // Refuses to overwrite existing jmod
    let (code, _, err) = run_cli(&[&at_arg]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("file already exists"));

    // Create demo.b
    let (code, _, err) = run_cli(&[
        "create",
        "--class-path",
        cls_b.to_str().unwrap(),
        jmod_b.to_str().unwrap(),
    ]);
    assert_eq!(code, EXIT_OK, "err={err}");

    // List demo.a
    let (code, out, err) = run_cli(&["list", jmod_a.to_str().unwrap()]);
    assert_eq!(code, EXIT_OK, "err={err}");
    assert!(out.contains("classes/module-info.class\n"));
    assert!(out.contains("classes/pkg/a/Main.class\n"));
    assert!(!out.contains("skip.tmp"));
    assert!(out.contains("conf/app.conf\n"));
    assert!(out.contains("bin/demo-bin\n"));
    assert!(out.contains("lib/libdemo.so\n"));
    assert!(out.contains("legal/LICENSE\n"));

    // Extract demo.a
    let extract_dir = dir.path().join("extracted");
    let (code, _, err) = run_cli(&[
        "extract",
        "--dir",
        extract_dir.to_str().unwrap(),
        jmod_a.to_str().unwrap(),
    ]);
    assert_eq!(code, EXIT_OK, "err={err}");
    assert_eq!(
        fs::read(extract_dir.join("conf/app.conf")).unwrap(),
        b"x=1\n"
    );
    assert_eq!(
        fs::read(extract_dir.join("legal/LICENSE")).unwrap(),
        b"Apache-2.0\n"
    );

    // Hash dry-run & real
    let (code, dry_out, err) = run_cli(&[
        "hash",
        "-p",
        mods.to_str().unwrap(),
        "--hash-modules",
        r"demo\..*",
        "--dry-run",
    ]);
    assert_eq!(code, EXIT_OK, "err={err}");
    assert!(dry_out.starts_with("Dry run:\ndemo.a\n  hashes demo.b SHA-256 "));

    let (code, hash_out, err) = run_cli(&[
        "hash",
        "--module-path",
        mods.to_str().unwrap(),
        "--hash-modules",
        r"demo\..*",
    ]);
    assert_eq!(code, EXIT_OK, "err={err}");
    assert_eq!(hash_out, "Hashes are recorded in module demo.a\n");

    // Describe demo.a reflects recorded hash
    let (code, desc_out, err) = run_cli(&["describe", jmod_a.to_str().unwrap()]);
    assert_eq!(code, EXIT_OK, "err={err}");
    assert!(desc_out.contains("demo.a@1.0.0\n"));
    assert!(desc_out.contains("main-class pkg.a.Main\n"));
    assert!(desc_out.contains("platform linux-amd64\n"));
    assert!(desc_out.contains("contains pkg.internal\n"));
    assert!(desc_out.contains("hashes demo.b SHA-256 "));
    assert!(desc_out.ends_with("\n\n"));

    // Recursive argfile depth limit -> EXIT_CMDERR
    let loop_file = dir.path().join("loop.args");
    fs::write(&loop_file, format!("@{}", loop_file.display())).unwrap();
    let (code, _, err) = run_cli(&[&format!("@{}", loop_file.display())]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("argument file nesting too deep"));
}

#[cfg(not(target_family = "wasm"))]
fn jmod_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_jmod"))
}

#[cfg(not(target_family = "wasm"))]
fn local_jdk25_root() -> Option<PathBuf> {
    ristretto_test_util::jdk::find_openjdk_25_home(&["jmod"], &["jmods"])
}

#[cfg(not(target_family = "wasm"))]
fn run_binary(bin: &Path, args: &[&str]) -> std::io::Result<(i32, String, String)> {
    let output = Command::new(bin).args(args).output()?;
    Ok((
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n"),
        String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n"),
    ))
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn binary_executable_smoke_test() {
    let bin = jmod_bin();
    let (rc, out, err) = run_binary(&bin, &["--version"]).unwrap();
    assert_eq!(rc, 0, "err={err}");
    assert!(out.trim().starts_with("25."));

    let (rc, out, _) = run_binary(&bin, &["--help"]).unwrap();
    assert_eq!(rc, 0);
    assert!(out.contains("Usage: jmod"));

    let (rc, _, _) = run_binary(&bin, &[]).unwrap();
    assert_eq!(rc, 2);
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn openjdk25_parity_list_describe_and_recorded_hashes() {
    let Some(jdk) = local_jdk25_root() else {
        return;
    };
    let jdk_jmod = ristretto_test_util::jdk::tool_path(&jdk, "jmod");
    let jmods_dir = jdk.join("jmods");
    let our_jmod = jmod_bin();

    // 1. Exact byte-for-byte `jmod list` parity
    for name in [
        "java.base.jmod",
        "java.logging.jmod",
        "jdk.compiler.jmod",
        "java.sql.jmod",
        "jdk.jshell.jmod",
    ] {
        let path = jmods_dir.join(name);
        let path_str = path.to_str().unwrap();
        let (rc_ours, out_ours, err_ours) = run_binary(&our_jmod, &["list", path_str]).unwrap();
        let (rc_jdk, out_jdk, err_jdk) = run_binary(&jdk_jmod, &["list", path_str]).unwrap();
        assert_eq!(rc_ours, 0, "{name}: {err_ours}");
        assert_eq!(rc_jdk, 0, "{name}: {err_jdk}");
        assert_eq!(out_ours, out_jdk, "jmod list mismatch for {name}");
    }

    // 2. Exact byte-for-byte `jmod describe` parity
    for name in [
        "java.base.jmod",
        "java.logging.jmod",
        "java.sql.jmod",
        "jdk.compiler.jmod",
        "jdk.jshell.jmod",
        "jdk.incubator.vector.jmod",
    ] {
        let path = jmods_dir.join(name);
        let path_str = path.to_str().unwrap();
        let (rc_ours, out_ours, err_ours) = run_binary(&our_jmod, &["describe", path_str]).unwrap();
        let (rc_jdk, out_jdk, err_jdk) = run_binary(&jdk_jmod, &["describe", path_str]).unwrap();
        assert_eq!(rc_ours, 0, "{name}: {err_ours}");
        assert_eq!(rc_jdk, 0, "{name}: {err_jdk}");
        assert_eq!(out_ours, out_jdk, "jmod describe mismatch for {name}");
    }

    // 3. Verify our SHA-256 module hash matches EVERY hash recorded inside OpenJDK 25 java.base.jmod!
    let mut base = JmodArchive::open(jmods_dir.join("java.base.jmod")).unwrap();
    let base_desc = base.module_description().unwrap();
    let recorded = base_desc.hashes.unwrap();
    assert!(!recorded.is_empty());
    let mut checked = 0usize;
    for (mod_name, expected_digest) in &recorded.hashes {
        let mod_path = jmods_dir.join(format!("{mod_name}.jmod"));
        if mod_path.is_file() {
            let computed = compute_jmod_hash(&mod_path).unwrap();
            assert_eq!(
                &computed, expected_digest,
                "SHA-256 module hash mismatch for {mod_name}"
            );
            checked += 1;
        }
    }
    assert!(
        checked > 10,
        "expected to verify many JDK 25 modules, checked={checked}"
    );
}

#[cfg(not(target_family = "wasm"))]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end cross-tool parity test verifying create, list, describe, extract, and hash against OpenJDK 25"
)]
fn openjdk25_cross_tool_create_extract_and_hash_parity() {
    let Some(jdk) = local_jdk25_root() else {
        return;
    };
    let jdk_jmod = ristretto_test_util::jdk::tool_path(&jdk, "jmod");
    let our_jmod = jmod_bin();

    let dir = create_tempdir().unwrap();
    let cls_a = dir.path().join("cls_a");
    let cls_b = dir.path().join("cls_b");
    let cmds = dir.path().join("cmds");
    let conf = dir.path().join("conf");
    let libs = dir.path().join("libs");
    let legal = dir.path().join("legal");
    let ours_mods = dir.path().join("ours_mods");
    let jdk_mods = dir.path().join("jdk_mods");

    fs::create_dir_all(cls_a.join("pkg/a")).unwrap();
    fs::create_dir_all(cls_a.join("pkg/hidden")).unwrap();
    fs::create_dir_all(cls_b.join("pkg/b")).unwrap();
    fs::create_dir_all(&cmds).unwrap();
    fs::create_dir_all(&conf).unwrap();
    fs::create_dir_all(&libs).unwrap();
    fs::create_dir_all(&legal).unwrap();
    fs::create_dir_all(&ours_mods).unwrap();
    fs::create_dir_all(&jdk_mods).unwrap();

    fs::write(
        cls_a.join("module-info.class"),
        build_module_info(
            "cross.a",
            &[("java.base", RequiresFlags::MANDATED)],
            &["pkg/a"],
            Some(("java/lang/Runnable", &["pkg/a/Main"])),
        )
        .unwrap(),
    )
    .unwrap();
    fs::write(
        cls_a.join("pkg/a/Main.class"),
        minimal_class_bytes("pkg/a/Main").unwrap(),
    )
    .unwrap();
    fs::write(
        cls_a.join("pkg/hidden/Secret.class"),
        minimal_class_bytes("pkg/hidden/Secret").unwrap(),
    )
    .unwrap();
    fs::write(cmds.join("tool"), b"#!/bin/sh\necho ok\n").unwrap();
    fs::write(conf.join("tool.properties"), b"k=v\n").unwrap();
    fs::write(libs.join("libtool.so"), b"\x7fELF").unwrap();
    fs::write(legal.join("LICENSE"), b"MIT\n").unwrap();

    fs::write(
        cls_b.join("module-info.class"),
        build_module_info(
            "cross.b",
            &[
                ("java.base", RequiresFlags::MANDATED),
                ("cross.a", RequiresFlags::empty()),
            ],
            &["pkg/b"],
            None,
        )
        .unwrap(),
    )
    .unwrap();
    fs::write(
        cls_b.join("pkg/b/B.class"),
        minimal_class_bytes("pkg/b/B").unwrap(),
    )
    .unwrap();

    // Build cross.b first with our `jmod create`
    let jmod_b = ours_mods.join("cross.b.jmod");
    let (rc, _, err) = run_binary(
        &our_jmod,
        &[
            "create",
            "--class-path",
            cls_b.to_str().unwrap(),
            "--compress=zip-6",
            "--date=2022-02-12T12:30:00-05:00",
            jmod_b.to_str().unwrap(),
        ],
    )
    .unwrap();
    assert_eq!(rc, 0, "err={err}");

    // Build cross.a with ALL major flags including --hash-modules!
    let jmod_a = ours_mods.join("cross.a.jmod");
    let (rc, _, err) = run_binary(
        &our_jmod,
        &[
            "create",
            "--class-path",
            cls_a.to_str().unwrap(),
            "--cmds",
            cmds.to_str().unwrap(),
            "--config",
            conf.to_str().unwrap(),
            "--libs",
            libs.to_str().unwrap(),
            "--legal-notices",
            legal.to_str().unwrap(),
            "--main-class",
            "pkg.a.Main",
            "--module-version",
            "3.1.4",
            "--target-platform",
            "linux-amd64",
            "--do-not-resolve-by-default",
            "--warn-if-resolved",
            "incubating",
            "--compress=zip-6",
            "--date=2022-02-12T12:30:00-05:00",
            "--module-path",
            ours_mods.to_str().unwrap(),
            "--hash-modules",
            r"cross\..*",
            jmod_a.to_str().unwrap(),
        ],
    )
    .unwrap();
    assert_eq!(rc, 0, "err={err}");

    // Inspect our created JMOD using OpenJDK 25 `jmod list`, `jmod describe`, and `jmod extract`!
    let jmod_a_str = jmod_a.to_str().unwrap();
    let (rc1, list_ours, _) = run_binary(&our_jmod, &["list", jmod_a_str]).unwrap();
    let (rc2, list_jdk, err_jdk) = run_binary(&jdk_jmod, &["list", jmod_a_str]).unwrap();
    assert_eq!(rc1, 0);
    assert_eq!(rc2, 0, "jdk list failed: {err_jdk}");
    assert_eq!(list_ours, list_jdk);

    let (rc1, desc_ours, _) = run_binary(&our_jmod, &["describe", jmod_a_str]).unwrap();
    let (rc2, desc_jdk, err_jdk) = run_binary(&jdk_jmod, &["describe", jmod_a_str]).unwrap();
    assert_eq!(rc1, 0);
    assert_eq!(rc2, 0, "jdk describe failed: {err_jdk}");
    assert_eq!(desc_ours, desc_jdk);
    assert!(desc_jdk.contains("hashes cross.b SHA-256 "));

    let jdk_extracted = dir.path().join("jdk_extracted");
    let (rc, _, err) = run_binary(
        &jdk_jmod,
        &[
            "extract",
            "--dir",
            jdk_extracted.to_str().unwrap(),
            jmod_a_str,
        ],
    )
    .unwrap();
    assert_eq!(rc, 0, "jdk extract failed: {err}");
    assert_eq!(
        fs::read(jdk_extracted.join("conf/tool.properties")).unwrap(),
        b"k=v\n"
    );
    assert_eq!(
        fs::read(jdk_extracted.join("legal/LICENSE")).unwrap(),
        b"MIT\n"
    );

    // Cross-tool `jmod hash` parity: copy unhashed JMODs into two dirs and run ours vs OpenJDK 25
    let ours_hash_dir = dir.path().join("hash_ours");
    fs::create_dir_all(&ours_hash_dir).unwrap();
    for target_dir in [&ours_hash_dir, &jdk_mods] {
        let (rc, _, err) = run_binary(
            &our_jmod,
            &[
                "create",
                "--class-path",
                cls_a.to_str().unwrap(),
                target_dir.join("cross.a.jmod").to_str().unwrap(),
            ],
        )
        .unwrap();
        assert_eq!(rc, 0, "err={err}");
        fs::copy(&jmod_b, target_dir.join("cross.b.jmod")).unwrap();
    }

    let (rc1, dry_ours, err1) = run_binary(
        &our_jmod,
        &[
            "hash",
            "--module-path",
            ours_hash_dir.to_str().unwrap(),
            "--hash-modules",
            r"cross\..*",
            "--dry-run",
        ],
    )
    .unwrap();
    let (rc2, dry_jdk, err2) = run_binary(
        &jdk_jmod,
        &[
            "hash",
            "--module-path",
            jdk_mods.to_str().unwrap(),
            "--hash-modules",
            r"cross\..*",
            "--dry-run",
        ],
    )
    .unwrap();
    assert_eq!(rc1, 0, "err={err1}");
    assert_eq!(rc2, 0, "err={err2}");
    assert_eq!(
        dry_ours, dry_jdk,
        "jmod hash --dry-run mismatch vs OpenJDK 25"
    );

    let (rc1, out_ours, err1) = run_binary(
        &our_jmod,
        &[
            "hash",
            "--module-path",
            ours_hash_dir.to_str().unwrap(),
            "--hash-modules",
            r"cross\..*",
        ],
    )
    .unwrap();
    let (rc2, out_jdk, err2) = run_binary(
        &jdk_jmod,
        &[
            "hash",
            "--module-path",
            jdk_mods.to_str().unwrap(),
            "--hash-modules",
            r"cross\..*",
        ],
    )
    .unwrap();
    assert_eq!(rc1, 0, "err={err1}");
    assert_eq!(rc2, 0, "err={err2}");
    assert_eq!(out_ours, out_jdk, "jmod hash stdout mismatch vs OpenJDK 25");

    // Describe both hashed cross.a.jmod files with OpenJDK 25 `jmod describe` -> byte-for-byte identical!
    let (rc1, d1, _) = run_binary(
        &jdk_jmod,
        &[
            "describe",
            ours_hash_dir.join("cross.a.jmod").to_str().unwrap(),
        ],
    )
    .unwrap();
    let (rc2, d2, _) = run_binary(
        &jdk_jmod,
        &["describe", jdk_mods.join("cross.a.jmod").to_str().unwrap()],
    )
    .unwrap();
    assert_eq!(rc1, 0);
    assert_eq!(rc2, 0);
    assert_eq!(d1, d2, "OpenJDK describe mismatch after jmod hash");
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn hash_updates_modular_jars_with_the_openjdk_digest() {
    use ristretto_jmod::ModuleDescription;
    use std::io::Read;
    use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

    let Some(jdk) = local_jdk25_root() else {
        return;
    };
    let reference = ristretto_test_util::jdk::tool_path(&jdk, "jmod");
    for compression in [CompressionMethod::Stored, CompressionMethod::Deflated] {
        let workspace = create_tempdir().unwrap();
        let ours = workspace.path().join("ours");
        let theirs = workspace.path().join("jdk");
        fs::create_dir_all(&ours).unwrap();
        fs::create_dir_all(&theirs).unwrap();
        for name in ["demo.base", "demo.app"] {
            let mut requires = vec![("java.base", RequiresFlags::MANDATED)];
            if name == "demo.app" {
                requires.push(("demo.base", RequiresFlags::empty()));
            }
            let path = ours.join(format!("{name}.jar"));
            let mut zip = ZipWriter::new(fs::File::create(&path).unwrap());
            let options = SimpleFileOptions::default().compression_method(compression);
            zip.start_file("module-info.class", options).unwrap();
            zip.write_all(&build_module_info(name, &requires, &[], None).unwrap())
                .unwrap();
            zip.add_directory("assets/", options).unwrap();
            zip.start_file("assets/content", options).unwrap();
            zip.write_all(name.as_bytes()).unwrap();
            drop(zip.finish().unwrap());
            fs::copy(&path, theirs.join(path.file_name().unwrap())).unwrap();
        }
        let mut digests = Vec::new();
        for (tool, modules) in [(&reference, &theirs), (&jmod_bin(), &ours)] {
            let app = modules.join("demo.app.jar");
            let original_app = fs::read(&app).unwrap();
            let (status, _, err) = run_binary(
                tool,
                &[
                    "hash",
                    "--module-path",
                    modules.to_str().unwrap(),
                    "--hash-modules",
                    r"demo\..*",
                ],
            )
            .unwrap();
            assert_eq!(status, 0, "{err}");
            assert_eq!(fs::read(app).unwrap(), original_app);
            let mut jar =
                ZipArchive::new(fs::File::open(modules.join("demo.base.jar")).unwrap()).unwrap();
            let mut resource = String::new();
            jar.by_name("assets/content")
                .unwrap()
                .read_to_string(&mut resource)
                .unwrap();
            assert_eq!(resource, "demo.base");
            let mut descriptor = Vec::new();
            jar.by_name("module-info.class")
                .unwrap()
                .read_to_end(&mut descriptor)
                .unwrap();
            let hashes = ModuleDescription::from_bytes(&descriptor)
                .unwrap()
                .hashes
                .unwrap();
            assert_eq!(hashes.algorithm, "SHA-256");
            let digest = hashes.hash_for("demo.app").unwrap();
            assert_eq!(digest.len(), 32);
            digests.push(digest.to_vec());
        }
        let [expected, actual] = digests.as_slice() else {
            panic!("expected a digest from each tool");
        };
        assert_eq!(actual, expected, "{compression:?}");
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn unnamed_classes_in_directories_and_jars_are_rejected_before_exclusion() {
    use zip::{ZipWriter, write::SimpleFileOptions};
    let Some(jdk) = local_jdk25_root() else {
        return;
    };
    let reference = ristretto_test_util::jdk::tool_path(&jdk, "jmod");
    let dir = create_tempdir().unwrap();
    let classes = dir.path().join("input classes");
    fs::create_dir_all(&classes).unwrap();
    let descriptor = build_module_info(
        "demo.app",
        &[("java.base", RequiresFlags::MANDATED)],
        &[],
        None,
    )
    .unwrap();
    let top = minimal_class_bytes("Top").unwrap();
    fs::write(classes.join("module-info.class"), &descriptor).unwrap();
    fs::write(classes.join("Top.class"), &top).unwrap();
    let jar = dir.path().join("input classes.jar");
    let mut zip = ZipWriter::new(fs::File::create(&jar).unwrap());
    for (name, bytes) in [("module-info.class", &descriptor), ("Top.class", &top)] {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap();
    let out = dir.path().join("app.jmod");
    for path in [&classes, &jar] {
        for tool in [&reference, &jmod_bin()] {
            let (code, stdout, stderr) = run_binary(
                tool,
                &[
                    "create",
                    "--class-path",
                    path.to_str().unwrap(),
                    "--exclude",
                    "glob:Top.class",
                    out.to_str().unwrap(),
                ],
            )
            .unwrap();
            assert_eq!(code, i32::from(EXIT_ABNORMAL), "{tool:?}: {stdout}{stderr}");
            assert!(format!("{stdout}{stderr}").contains("Top.class in the unnamed package"));
            assert!(!out.exists(), "partial module at {out:?}");
        }
    }
}

#[test]
fn cli_describe_extract_and_option_error_paths() {
    let dir = create_tempdir().unwrap();
    let bad_file = dir.path().join("bad.jmod");
    fs::write(&bad_file, b"NOT_JMOD").unwrap();
    let bad_str = bad_file.to_str().unwrap();

    let (code, _, _) = run_cli(&["describe", bad_str]);
    assert_eq!(code, EXIT_ABNORMAL);
    let (code, _, _) = run_cli(&["extract", bad_str]);
    assert_eq!(code, EXIT_ABNORMAL);

    let mut zip_buf = std::io::Cursor::new(Vec::new());
    {
        let mut w = zip::ZipWriter::new(&mut zip_buf);
        w.start_file("conf/a.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        w.write_all(b"hi").unwrap();
        w.finish().unwrap();
    }
    let mut no_mi = Vec::from(ristretto_jmod::JMOD_MAGIC);
    no_mi.extend_from_slice(zip_buf.get_ref());
    let no_mi_path = dir.path().join("no_mi.jmod");
    fs::write(&no_mi_path, &no_mi).unwrap();
    let (code, _, err) = run_cli(&["describe", no_mi_path.to_str().unwrap()]);
    assert_eq!(code, ristretto_jmod::cli::EXIT_ERROR, "err={err}");

    let mut bad_sec_zip = std::io::Cursor::new(Vec::new());
    {
        let mut w = zip::ZipWriter::new(&mut bad_sec_zip);
        w.start_file("bogus/x.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        w.write_all(b"hi").unwrap();
        w.finish().unwrap();
    }
    let mut bad_sec = Vec::from(ristretto_jmod::JMOD_MAGIC);
    bad_sec.extend_from_slice(bad_sec_zip.get_ref());
    let bad_sec_path = dir.path().join("bad_sec.jmod");
    fs::write(&bad_sec_path, &bad_sec).unwrap();
    let (code, _, err) = run_cli(&[
        "extract",
        "--dir",
        dir.path().join("ex").to_str().unwrap(),
        bad_sec_path.to_str().unwrap(),
    ]);
    assert_eq!(code, ristretto_jmod::cli::EXIT_ERROR, "err={err}");

    let empty_args = dir.path().join("empty.args");
    fs::write(&empty_args, "# only a comment\n").unwrap();
    let (code, _, err) = run_cli(&[&format!("@{}", empty_args.display())]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("one of create, extract, list, describe, or hash"));

    let (code, _, err) = run_cli(&["-p", "/tmp"]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("one of create, extract, list, describe, or hash"));

    let (code, out, err) = run_cli(&["list", "-J-Xmx64m", "--", no_mi_path.to_str().unwrap()]);
    assert_eq!(code, EXIT_OK, "err={err}");
    assert!(out.contains("conf/a.txt"));

    let (code, _, err) = run_cli(&["list", "-J", no_mi_path.to_str().unwrap()]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("invalid use of option: -J"));

    let (code, _, err) = run_cli(&["list", "-p", "/tmp", no_mi_path.to_str().unwrap()]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("--module-path and --hash-modules"));

    let (code, _, err) = run_cli(&["list", "a.jmod", "b.jmod"]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("too many arguments"));

    let (code, _, err) = run_cli(&["hash", "--dry-run=true"]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("does not accept an argument"));
    let (code, _, err) = run_cli(&["create", "--do-not-resolve-by-default=true", "a.jmod"]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("does not accept an argument"));

    let (code, _, err) = run_cli(&["create", "--class-path"]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("requires an argument"));

    let (code, _, err) = run_cli(&["create", "--exclude", "glob:[unclosed", "a.jmod"]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("unclosed"), "err={err}");
}

#[test]
fn cli_create_warnings_extra_sections_and_hash_errors() {
    let dir = create_tempdir().unwrap();
    let cls = dir.path().join("cls");
    let hdr = dir.path().join("hdr");
    let man = dir.path().join("man");
    let empty_mp = dir.path().join("empty_mp");
    fs::create_dir_all(&cls).unwrap();
    fs::create_dir_all(&hdr).unwrap();
    fs::create_dir_all(&man).unwrap();
    fs::create_dir_all(&empty_mp).unwrap();
    fs::write(
        cls.join("module-info.class"),
        build_module_info(
            "demo.warn",
            &[("java.base", RequiresFlags::MANDATED)],
            &[],
            None,
        )
        .unwrap(),
    )
    .unwrap();
    fs::write(hdr.join("demo.h"), b"// h\n").unwrap();
    fs::write(man.join("demo.1"), b".TH DEMO 1\n").unwrap();
    let warn_jmod = dir.path().join("warn.jmod");
    let (code, _, err) = run_cli(&[
        "create",
        "--class-path=",
        "--class-path",
        cls.to_str().unwrap(),
        "--header-files",
        hdr.to_str().unwrap(),
        "--man-pages",
        man.to_str().unwrap(),
        "-p",
        empty_mp.to_str().unwrap(),
        "--hash-modules",
        "nonexistent_.*",
        warn_jmod.to_str().unwrap(),
    ]);
    assert_eq!(code, EXIT_OK, "err={err}");
    assert!(err.contains("Warning: No hashes recorded"));

    let (code, _, err) = run_cli(&[
        "hash",
        "-p",
        empty_mp.to_str().unwrap(),
        "--hash-modules",
        ".*",
    ]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("No hashes recorded"));

    let mut err_buf = Vec::new();
    let code = run(
        &[
            "hash".to_string(),
            "-p".to_string(),
            empty_mp.to_string_lossy().into_owned(),
            "--hash-modules".to_string(),
            ".*".to_string(),
            "--dry-run".to_string(),
        ],
        &mut FailingWriter,
        &mut err_buf,
    );
    assert_eq!(code, EXIT_SYSERR);
}
