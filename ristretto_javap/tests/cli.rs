//! Integration tests for the `ristretto_javap` `OpenJDK`-compatible CLI and differential parity
//! checks against `OpenJDK` `javap` when installed locally.

use ristretto_classfile::attributes::{Attribute, ModuleAccessFlags, ModuleAttribute};
use ristretto_classfile::{ClassAccessFlags, ClassFile, Constant, ConstantPool, JAVA_25};
use ristretto_javap::cli::{EXIT_CMDERR, EXIT_ERROR, EXIT_OK, EXIT_SYSERR, run};
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
#[cfg(not(target_family = "wasm"))]
use std::path::PathBuf;
#[cfg(not(target_family = "wasm"))]
use std::process::Command;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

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

#[test]
fn cli_help_version_and_error_exit_codes() {
    // No arguments -> usage on stdout, exit 2
    let (code, out, err) = run_cli(&[]);
    assert_eq!(EXIT_CMDERR, code);
    assert!(out.contains("Usage: javap <options> <classes>"));
    assert_eq!(err, "");

    // Help aliases -> stdout, exit 0
    for flag in ["--help", "-help", "-h", "-?"] {
        let (code, out, err) = run_cli(&[flag]);
        assert_eq!(EXIT_OK, code, "flag {flag}");
        assert!(out.contains("--multi-release <version>"));
        assert_eq!(err, "");
    }

    // Version flags -> stdout, exit 0
    let (code, out, err) = run_cli(&["-version"]);
    assert_eq!(EXIT_OK, code);
    assert!(out.trim().starts_with("25."));
    assert_eq!(err, "");

    let (code, out, err) = run_cli(&["-fullversion"]);
    assert_eq!(EXIT_OK, code);
    assert!(out.contains("ristretto"));
    assert_eq!(err, "");

    // Unknown option -> stderr + short usage on stdout, exit 2
    let (code, out, err) = run_cli(&["-bogus"]);
    assert_eq!(EXIT_CMDERR, code);
    assert!(err.contains("Error: unknown option: -bogus"));
    assert!(out.contains("use --help for a list of possible options"));

    // Options without classes -> stderr, exit 2
    let (code, _out, err) = run_cli(&["-v"]);
    assert_eq!(EXIT_CMDERR, code);
    assert!(err.contains("Error: no classes specified"));

    // Missing value for option -> exit 2
    let (code, out, err) = run_cli(&["-cp"]);
    assert_eq!(EXIT_CMDERR, code);
    assert!(err.contains("Error: invalid use of option: -cp"));
    assert!(out.contains("Usage: javap"));

    // Conflicting visibility options -> exit 2
    let (code, _out, err) = run_cli(&["-public", "-private", "Minimum"]);
    assert_eq!(EXIT_CMDERR, code);
    assert!(err.contains("Error: bad combination of options: -public -private"));

    // Missing class -> exit 1
    let (code, _out, err) = run_cli(&["--system=none", "NoSuchClass999"]);
    assert_eq!(EXIT_ERROR, code);
    assert!(err.contains("Error: class not found: NoSuchClass999"));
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

#[test]
fn cli_disassembles_files_classpath_jars_multi_release_urls_and_argfiles() {
    let dir = create_tempdir().unwrap();
    let min_bytes = include_bytes!("../../classes/Minimum.class");
    let simple_bytes = include_bytes!("../../classes/Simple.class");

    let class_path = dir.path().join("Minimum.class");
    fs::write(&class_path, min_bytes).unwrap();

    // Direct .class path + -J vm option + -l warning without -c
    let (code, out, err) = run_cli(&["-J-Xmx128m", "-l", class_path.to_str().unwrap()]);
    assert_eq!(EXIT_OK, code);
    assert!(out.contains("public class Minimum {"));
    assert!(err.contains("Warning: bad combination of options: -l without -c"));

    // Classpath lookup with GNU `--class-path=<dir>`
    let cp_arg = format!("--class-path={}", dir.path().display());
    let (code, out, err) = run_cli(&["--system=none", &cp_arg, "-c", "Minimum"]);
    assert_eq!(EXIT_OK, code);
    assert_eq!(err, "");
    assert!(out.contains("invokespecial #1"));

    // `file://` URL target
    let file_url = path_to_file_url(&class_path);
    let (code, out, err) = run_cli(&["--system=none", &file_url]);
    assert_eq!(EXIT_OK, code);
    assert_eq!(err, "");
    assert!(out.contains("public class Minimum {"));

    // Multi-release JAR: base has Minimum.class as Demo.class, v21 has Simple.class as Demo.class
    let jar_path = dir.path().join("mr.jar");
    {
        let file = File::create(&jar_path).unwrap();
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        zip.start_file("META-INF/MANIFEST.MF", opts).unwrap();
        zip.write_all(b"Manifest-Version: 1.0\nMulti-Release: true\n")
            .unwrap();
        zip.start_file("Demo.class", opts).unwrap();
        zip.write_all(min_bytes).unwrap();
        zip.start_file("META-INF/versions/21/Demo.class", opts)
            .unwrap();
        zip.write_all(simple_bytes).unwrap();
        zip.finish().unwrap();
    }

    // Base lookup gets Minimum
    let (code, out, err) = run_cli(&[
        "--system=none",
        "-cp",
        jar_path.to_str().unwrap(),
        "--multi-release",
        "base",
        "Demo",
    ]);
    assert_eq!(EXIT_OK, code);
    assert_eq!(err, "");
    assert!(out.contains("public class Minimum {"));

    // Multi-release 25 falls back to version 21 -> Simple
    let (code, out, err) = run_cli(&[
        "--system=none",
        "-classpath",
        jar_path.to_str().unwrap(),
        "--multi-release=25",
        "Demo",
    ]);
    assert_eq!(EXIT_OK, code);
    assert_eq!(err, "");
    assert!(out.contains("public class Simple implements SimpleInterface {"));

    // `jar:file://...!` URL target
    let jar_url = format!("jar:{}!/Demo.class", path_to_file_url(&jar_path));
    let (code, out, err) = run_cli(&["--system=none", "-sysinfo", &jar_url]);
    assert_eq!(EXIT_OK, code);
    assert_eq!(err, "");
    assert!(out.contains("Classfile jar:file://"));
    assert!(out.contains("public class Minimum {"));

    // `@argfile` expansion (escape backslashes for Windows paths inside quoted tokens)
    let argfile = dir.path().join("args.txt");
    let escaped_class_path = class_path.display().to_string().replace('\\', "\\\\");
    fs::write(
        &argfile,
        format!("# comment line\n--system=none\n-s\n\"{escaped_class_path}\"\n"),
    )
    .unwrap();
    let at_arg = format!("@{}", argfile.display());
    let (code, out, err) = run_cli(&[&at_arg]);
    assert_eq!(EXIT_OK, code);
    assert_eq!(err, "");
    assert!(out.contains("descriptor: ()V"));

    // Corrupt classfile -> exit 1
    let bad = dir.path().join("Bad.class");
    fs::write(&bad, b"not a classfile").unwrap();
    let (code, _out, err) = run_cli(&[bad.to_str().unwrap()]);
    assert_eq!(EXIT_ERROR, code);
    assert!(err.contains("Error: Fatal error:"));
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
#[expect(
    clippy::too_many_lines,
    reason = "covers every CLI flag, argfile escape/continuation/recursion, verify, and IO failure"
)]
fn cli_options_argfile_and_io_error_paths() {
    let dir = create_tempdir().unwrap();
    let min_bytes = include_bytes!("../../classes/Minimum.class");
    let min_path = dir.path().join("Minimum.class");
    fs::write(&min_path, min_bytes).unwrap();
    let min_str = min_path.to_str().unwrap();

    // All visibility flags, repeated matching visibility, -verbose, -constants, -verify
    for flags in [
        vec!["--system=none", "-public", min_str],
        vec!["--system=none", "-protected", min_str],
        vec!["--system=none", "-package", min_str],
        vec!["--system=none", "-p", "-private", min_str],
        vec![
            "--system=none",
            "-verbose",
            "-constants",
            "-verify",
            min_str,
        ],
        vec!["--system=none", "--multi-release=runtime", min_str],
        vec!["--system=none", "--multi-release=8", min_str],
        vec!["--system=none", "--multi-release=notanumber", min_str],
    ] {
        let (code, out, err) = run_cli(&flags);
        assert_eq!(EXIT_OK, code, "flags {flags:?}, err={err}");
        assert!(out.contains("public class Minimum"));
    }

    // Precedence between --help, -version, -fullversion
    let (code, out, _) = run_cli(&["-version", "--help"]);
    assert_eq!(EXIT_OK, code);
    assert!(out.contains("Usage: javap"));
    let (code, out, _) = run_cli(&["--help", "-version"]);
    assert_eq!(EXIT_OK, code);
    assert!(out.contains("Usage: javap"));
    let (code, out, _) = run_cli(&["-fullversion", "-version"]);
    assert_eq!(EXIT_OK, code);
    assert_eq!(out.trim(), "25.0.0");
    let (code, out, _) = run_cli(&["-version", "-fullversion"]);
    assert_eq!(EXIT_OK, code);
    assert_eq!(out.trim(), "25.0.0");

    // CLI error cases: bare -J, --help=bad, invalid --system, missing @argfile, `--` literal separator
    let (code, out, err) = run_cli(&["-J"]);
    assert_eq!(EXIT_CMDERR, code);
    assert!(err.contains("invalid use of option: -J"));
    assert!(out.contains("Usage: javap"));

    let (code, _, err) = run_cli(&["--help=extra"]);
    assert_eq!(EXIT_CMDERR, code);
    assert!(err.contains("invalid use of option: --help"));

    let (code, _, err) = run_cli(&["--system=/definitely/nonexistent/jdk/path", "Minimum"]);
    assert_eq!(EXIT_CMDERR, code);
    assert!(err.contains("invalid value for --system"));

    let (code, _, err) = run_cli(&["@/definitely/nonexistent/argfile.txt"]);
    assert_eq!(EXIT_CMDERR, code);
    assert!(err.contains("Error:"));

    // `--` treats subsequent dash-prefixed tokens as literal class names and skips `@` expansion
    let (code, _, err) = run_cli(&["--system=none", "--", "-literal-name", "@not-an-argfile"]);
    assert_eq!(EXIT_ERROR, code);
    assert!(err.contains("class not found: -literal-name"));
    assert!(err.contains("class not found: @not-an-argfile"));

    // Empty `-cp ""` and `-cp "<sep><dir>"` path entries default empty segment to `.`
    let sep = if cfg!(windows) { ';' } else { ':' };
    let empty_and_dir = format!("{sep}{}", dir.path().display());
    let (code, out, _) = run_cli(&["--system=none", "-cp", &empty_and_dir, "Minimum"]);
    assert_eq!(EXIT_OK, code);
    assert!(out.contains("public class Minimum"));
    let (code, _, _) = run_cli(&["--system=none", "-cp", "", "NoSuchClass999"]);
    assert_eq!(EXIT_ERROR, code);

    // Argfile escapes (`\n`, `\r`, `\t`, `\f`, `\\`, line continuations LF & CRLF), single quotes,
    // bare `@`, trailing token without newline, and nested recursion limit
    let rich_argfile = dir.path().join("rich.args");
    let escaped_path = min_path.display().to_string().replace('\\', "\\\\");
    fs::write(
        &rich_argfile,
        format!(
            "'--system=none'\n\"-s\" \"-v\" \\\n\n@ \"{escaped_path}\" \"esc\\n\\r\\t\\f\\x\\\n  cont\\\r\n\tcont2\""
        ),
    )
    .unwrap();
    let rich_at = format!("@{}", rich_argfile.display());
    let (code, out, err) = run_cli(&[&rich_at]);
    // `@` and `"esc..."` are treated as missing class names while Minimum succeeds
    assert_eq!(EXIT_ERROR, code);
    assert!(out.contains("public class Minimum"));
    assert!(err.contains("class not found: @"));
    assert!(err.contains("class not found: esc\n\r\t\u{000c}xcontcont2"));

    // Trailing token without trailing newline in argfile
    let no_nl = dir.path().join("nonl.args");
    fs::write(&no_nl, format!("--system=none {escaped_path}")).unwrap();
    let (code, out, _) = run_cli(&[&format!("@{}", no_nl.display())]);
    assert_eq!(EXIT_OK, code);
    assert!(out.contains("public class Minimum"));

    // Recursive argfile exceeding MAX_INCLUDE_DEPTH
    let loop_file = dir.path().join("loop.args");
    fs::write(&loop_file, format!("@{}", loop_file.display())).unwrap();
    let (code, _, err) = run_cli(&[&format!("@{}", loop_file.display())]);
    assert_eq!(EXIT_CMDERR, code);
    assert!(err.contains("argument file nesting too deep"));

    // Verification failure in CLI (`-verify` on broken classfile) -> EXIT_ERROR + outputs partial class
    let mut bad_pool = ConstantPool::default();
    let bad_this = bad_pool.add_class("BadVerify").unwrap();
    bad_pool.push(Constant::Class(u16::MAX));
    let bad_class = ClassFile {
        version: JAVA_25,
        constant_pool: bad_pool,
        access_flags: ClassAccessFlags::PUBLIC,
        this_class: bad_this,
        ..ClassFile::default()
    };
    let mut bad_bytes = Vec::new();
    bad_class.to_bytes(&mut bad_bytes).unwrap();
    let bad_verify_path = dir.path().join("BadVerify.class");
    fs::write(&bad_verify_path, &bad_bytes).unwrap();
    let (code, out, _) = run_cli(&[
        "--system=none",
        "-verify",
        bad_verify_path.to_str().unwrap(),
    ]);
    assert_eq!(EXIT_ERROR, code);
    assert!(out.contains("public class BadVerify {"));

    // Failing stdout writer returns EXIT_SYSERR on both OK and Verification error paths
    let mut err_buf = Vec::new();
    let code = run(
        &["--system=none".to_string(), min_str.to_string()],
        &mut FailingWriter,
        &mut err_buf,
    );
    assert_eq!(EXIT_SYSERR, code);
    assert!(String::from_utf8_lossy(&err_buf).contains("simulated write failure"));

    let mut err_buf2 = Vec::new();
    let code = run(
        &[
            "--system=none".to_string(),
            "-verify".to_string(),
            bad_verify_path.to_str().unwrap().to_string(),
        ],
        &mut FailingWriter,
        &mut err_buf2,
    );
    assert_eq!(EXIT_SYSERR, code);
    assert!(String::from_utf8_lossy(&err_buf2).contains("simulated write failure"));
}

fn build_module_info_bytes(module_name: &str) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("module-info")?;
    let mod_idx = cp.add_module(module_name)?;
    let attr_name = cp.add_utf8("Module")?;
    let cf = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::MODULE,
        this_class,
        attributes: vec![Attribute::Module {
            name_index: attr_name,
            module: Box::new(ModuleAttribute {
                module_name_index: mod_idx,
                flags: ModuleAccessFlags::empty(),
                version_index: 0,
                requires: vec![],
                exports: vec![],
                opens: vec![],
                uses: vec![],
                provides: vec![],
            }),
        }],
        ..ClassFile::default()
    };
    let mut bytes = Vec::new();
    cf.to_bytes(&mut bytes)?;
    Ok(bytes)
}

fn jimage_hash(value: &str, seed: usize) -> usize {
    const HASH_MULT: usize = 0x0100_0193;
    let hash = value.bytes().fold(seed, |acc, byte| {
        acc.overflowing_mul(HASH_MULT).0 ^ usize::from(byte)
    });
    hash & 0x7FFF_FFFF
}

fn solve_jimage_slots(
    full_names: &[String],
) -> Result<(Vec<i32>, Vec<usize>), Box<dyn std::error::Error>> {
    const HASH_MULT: usize = 0x0100_0193;
    let count = full_names.len();
    let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); count];
    for (idx, name) in full_names.iter().enumerate() {
        let bucket = jimage_hash(name, HASH_MULT) % count;
        buckets
            .get_mut(bucket)
            .ok_or("bucket out of range")?
            .push(idx);
    }

    let mut redirects = vec![0i32; count];
    let mut slot_to_entry: Vec<Option<usize>> = vec![None; count];
    let mut multi_buckets: Vec<(usize, Vec<usize>)> = Vec::new();
    let mut single_buckets: Vec<(usize, usize)> = Vec::new();
    for (bucket_idx, items) in buckets.into_iter().enumerate() {
        if items.len() > 1 {
            multi_buckets.push((bucket_idx, items));
        } else if let Some(&entry_idx) = items.first() {
            single_buckets.push((bucket_idx, entry_idx));
        }
    }

    for (bucket_idx, items) in multi_buckets {
        let mut found = false;
        for seed in 1usize..10_000 {
            let mut used = Vec::new();
            let mut collision = false;
            for &entry_idx in &items {
                let name = full_names.get(entry_idx).ok_or("missing entry name")?;
                let slot = jimage_hash(name, seed) % count;
                if slot_to_entry.get(slot).and_then(|v| *v).is_some() || used.contains(&slot) {
                    collision = true;
                    break;
                }
                used.push(slot);
            }
            if !collision {
                for (&entry_idx, slot) in items.iter().zip(used) {
                    if let Some(cell) = slot_to_entry.get_mut(slot) {
                        *cell = Some(entry_idx);
                    }
                }
                if let Some(cell) = redirects.get_mut(bucket_idx) {
                    *cell = i32::try_from(seed)?;
                }
                found = true;
                break;
            }
        }
        if !found {
            return Err("failed to find perfect hash seed".into());
        }
    }

    let mut next_free = 0usize;
    for (bucket_idx, entry_idx) in single_buckets {
        while slot_to_entry.get(next_free).and_then(|v| *v).is_some() {
            next_free += 1;
        }
        if let Some(cell) = slot_to_entry.get_mut(next_free) {
            *cell = Some(entry_idx);
        }
        if let Some(cell) = redirects.get_mut(bucket_idx) {
            *cell = -1 - i32::try_from(next_free)?;
        }
    }

    let resolved: Vec<usize> = slot_to_entry
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .ok_or("unassigned jimage slot")?;
    Ok((redirects, resolved))
}

/// Build a valid big-endian JDK `lib/modules` jimage containing the given
/// `(module, parent, base, ext, data)` entries.
fn build_synthetic_jimage(
    entries: &[(&str, &str, &str, &str, &[u8])],
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let count = entries.len();
    let full_names: Vec<String> = entries
        .iter()
        .map(|(module, parent, base, ext, _)| {
            if parent.is_empty() {
                format!("/{module}/{base}.{ext}")
            } else {
                format!("/{module}/{parent}/{base}.{ext}")
            }
        })
        .collect();
    let (redirects, slot_to_entry) = solve_jimage_slots(&full_names)?;

    let mut strings = vec![0u8];
    let mut add_str = |text: &str| -> Result<u32, std::num::TryFromIntError> {
        if text.is_empty() {
            return Ok(0);
        }
        let off = u32::try_from(strings.len())?;
        strings.extend_from_slice(text.as_bytes());
        strings.push(0);
        Ok(off)
    };

    let mut data_blob = Vec::new();
    let mut attr_blob = Vec::new();
    let mut attr_offsets = Vec::with_capacity(count);

    for entry_idx in slot_to_entry {
        let &(module, parent, base, ext, payload) =
            entries.get(entry_idx).ok_or("invalid entry index")?;
        let m_off = add_str(module)?;
        let p_off = add_str(parent)?;
        let b_off = add_str(base)?;
        let e_off = add_str(ext)?;
        let d_off = u32::try_from(data_blob.len())?;
        let d_len = u32::try_from(payload.len())?;
        data_blob.extend_from_slice(payload);

        attr_offsets.push(u32::try_from(attr_blob.len())?);
        for (kind, val) in [
            (1u8, m_off),
            (2u8, p_off),
            (3u8, b_off),
            (4u8, e_off),
            (5u8, d_off),
            (7u8, d_len),
        ] {
            attr_blob.push((kind << 3) | 3);
            attr_blob.extend_from_slice(&val.to_be_bytes());
        }
        attr_blob.push(0);
    }

    let mut out = Vec::new();
    out.extend_from_slice(&[0xCA, 0xFE, 0xDA, 0xDA]); // big-endian IMAGE_MAGIC
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&u32::try_from(count)?.to_be_bytes());
    out.extend_from_slice(&u32::try_from(count)?.to_be_bytes());
    out.extend_from_slice(&u32::try_from(attr_blob.len())?.to_be_bytes());
    out.extend_from_slice(&u32::try_from(strings.len())?.to_be_bytes());
    for redirect in redirects {
        out.extend_from_slice(&redirect.to_be_bytes());
    }
    for off in attr_offsets {
        out.extend_from_slice(&off.to_be_bytes());
    }
    out.extend_from_slice(&attr_blob);
    out.extend_from_slice(&strings);
    out.extend_from_slice(&data_blob);
    Ok(out)
}

fn create_zip(path: &Path, entries: &[(&str, &[u8])]) -> Result<(), Box<dyn std::error::Error>> {
    let file = File::create(path)?;
    let mut zip = ZipWriter::new(file);
    let opts = SimpleFileOptions::default();
    for (name, content) in entries {
        zip.start_file(*name, opts)?;
        zip.write_all(content)?;
    }
    zip.finish()?;
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "tests jimage, jmod, module-path, rt.jar, bootclasspath, inner classes, and URL edge cases"
)]
fn cli_resolver_jimage_jmods_modules_rt_jar_bootclasspath_and_urls() {
    let dir = create_tempdir().unwrap();
    let min_bytes = include_bytes!("../../classes/Minimum.class");
    let simple_bytes = include_bytes!("../../classes/Simple.class");
    let java_base_mod_info = build_module_info_bytes("java.base").unwrap();
    let real_mod_info = build_module_info_bytes("real.mod").unwrap();
    let root_mod_info = build_module_info_bytes("root.mod").unwrap();

    // 1. Fake JDK with synthetic `lib/modules` jimage and `jmods/sysmod.jmod`
    let fake_jdk = dir.path().join("jdk25");
    fs::create_dir_all(fake_jdk.join("lib")).unwrap();
    fs::create_dir_all(fake_jdk.join("jmods")).unwrap();
    let jimage_bytes = build_synthetic_jimage(&[
        ("java.base", "", "Minimum", "class", min_bytes),
        ("java.base", "", "module-info", "class", &java_base_mod_info),
        ("custom.mod", "demo", "Extra", "class", simple_bytes),
    ])
    .unwrap();
    fs::write(fake_jdk.join("lib/modules"), &jimage_bytes).unwrap();
    create_zip(
        &fake_jdk.join("jmods/sysmod.jmod"),
        &[("classes/SysJmod.class", min_bytes)],
    )
    .unwrap();
    let sys_flag = format!("--system={}", fake_jdk.display());

    // `jrt:/` URL found and missing (with and without jimage)
    let (code, out, err) = run_cli(&[&sys_flag, "-sysinfo", "jrt:/java.base/Minimum.class"]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(out.contains("Classfile jrt:/java.base/Minimum.class"));
    assert!(out.contains("Last modified "));
    assert!(out.contains("public class Minimum"));

    let (code, _, err) = run_cli(&[&sys_flag, "jrt:/java.base/Missing.class"]);
    assert_eq!(EXIT_ERROR, code);
    assert!(err.contains("class not found"));

    let (code, _, err) = run_cli(&["--system=none", "jrt:/java.base/Minimum.class"]);
    assert_eq!(EXIT_ERROR, code);
    assert!(err.contains("class not found"));

    // `--module` / `-m` via system jimage and via system `jmods/<mod>.jmod`
    let (code, out, err) = run_cli(&[&sys_flag, "--module", "java.base", "Minimum"]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(out.contains("public class Minimum"));

    let (code, out, err) = run_cli(&[&sys_flag, "-m", "java.base", "module-info"]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(out.contains("module java.base"));

    let (code, out, err) = run_cli(&[&sys_flag, "-m", "sysmod", "SysJmod"]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(out.contains("public class Minimum"));

    let (code, _, _) = run_cli(&[&sys_flag, "-m", "java.base", "NoSuchClass"]);
    assert_eq!(EXIT_ERROR, code);

    // System lookup: java.base fast path, non-java.base full jimage scan, slash name, and miss
    let (code, out, err) = run_cli(&[&sys_flag, "Minimum"]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(out.contains("public class Minimum"));

    let (code, out, err) = run_cli(&[&sys_flag, "demo.Extra"]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(out.contains("public class Simple"));

    let (code, out, err) = run_cli(&[&sys_flag, "demo/Extra"]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(out.contains("public class Simple"));

    let (code, _, _) = run_cli(&[&sys_flag, "DefinitelyNotInJimage"]);
    assert_eq!(EXIT_ERROR, code);

    // 2. Fake Java 8 JDK with `jre/lib/rt.jar`
    let fake_jdk8 = dir.path().join("jdk8");
    fs::create_dir_all(fake_jdk8.join("jre/lib")).unwrap();
    create_zip(
        &fake_jdk8.join("jre/lib/rt.jar"),
        &[("RtClass.class", min_bytes)],
    )
    .unwrap();
    let (code, out, err) = run_cli(&[&format!("--system={}", fake_jdk8.display()), "RtClass"]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(out.contains("public class Minimum"));

    // 3. `--module-path`: direct jmod file, modular jar, automatic-module jar, exploded dirs
    let mp_dir = dir.path().join("mods");
    fs::create_dir_all(mp_dir.join("exploded.named")).unwrap();
    fs::create_dir_all(mp_dir.join("plain_sub")).unwrap();
    fs::write(mp_dir.join("exploded.named/ExClass.class"), min_bytes).unwrap();
    fs::write(mp_dir.join("plain_sub/SubClass.class"), simple_bytes).unwrap();
    fs::write(mp_dir.join("DirectRoot.class"), min_bytes).unwrap();

    let app_jmod = mp_dir.join("app.jmod");
    create_zip(&app_jmod, &[("classes/AppClass.class", min_bytes)]).unwrap();
    let mod_jar = mp_dir.join("named.jar");
    create_zip(
        &mod_jar,
        &[
            ("module-info.class", &real_mod_info),
            ("RealModClass.class", simple_bytes),
        ],
    )
    .unwrap();
    let auto_jar = mp_dir.join("automod.jar");
    create_zip(&auto_jar, &[("AutoClass.class", min_bytes)]).unwrap();

    // Direct .jmod file on --module-path (match & mismatch)
    let (code, out, err) = run_cli(&[
        "--system=none",
        "--module-path",
        app_jmod.to_str().unwrap(),
        "-m",
        "app",
        "AppClass",
    ]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(out.contains("public class Minimum"));
    let (code, _, _) = run_cli(&[
        "--system=none",
        "--module-path",
        app_jmod.to_str().unwrap(),
        "-m",
        "other",
        "AppClass",
    ]);
    assert_eq!(EXIT_ERROR, code);

    // Directory --module-path with explicit `-m` for exploded dir, direct jmod, modular jar, auto jar
    let mp_str = mp_dir.to_str().unwrap();
    for (mod_name, cls, expected) in [
        ("exploded.named", "ExClass", "public class Minimum"),
        ("app", "AppClass", "public class Minimum"),
        ("real.mod", "RealModClass", "public class Simple"),
        ("automod", "AutoClass", "public class Minimum"),
    ] {
        let (code, out, err) = run_cli(&[
            "--system=none",
            "--module-path",
            mp_str,
            "-m",
            mod_name,
            cls,
        ]);
        assert_eq!(EXIT_OK, code, "mod={mod_name} cls={cls} err={err}");
        assert!(out.contains(expected));
    }

    // Exploded root directory itself containing `module-info.class`
    let exploded_root = dir.path().join("exploded_root");
    fs::create_dir_all(&exploded_root).unwrap();
    fs::write(exploded_root.join("module-info.class"), &root_mod_info).unwrap();
    fs::write(exploded_root.join("RootClass.class"), min_bytes).unwrap();
    let (code, out, err) = run_cli(&[
        "--system=none",
        "--module-path",
        exploded_root.to_str().unwrap(),
        "-m",
        "root.mod",
        "RootClass",
    ]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(out.contains("public class Minimum"));

    // Un-targeted `--module-path` search (direct file in root, child jar/jmod, child dir)
    for (cls, expected) in [
        ("DirectRoot", "public class Minimum"),
        ("AppClass", "public class Minimum"),
        ("RealModClass", "public class Simple"),
        ("SubClass", "public class Simple"),
    ] {
        let (code, out, err) = run_cli(&["--system=none", "--module-path", mp_str, cls]);
        assert_eq!(EXIT_OK, code, "cls={cls} err={err}");
        assert!(out.contains(expected));
    }

    // 4. `-bootclasspath`, `.class` suffix on classpath, inner class `pkg.Outer.Inner` -> `pkg/Outer$Inner`
    let cp_dir = dir.path().join("cp");
    fs::create_dir_all(cp_dir.join("pkg")).unwrap();
    fs::write(cp_dir.join("BootTarget.class"), min_bytes).unwrap();
    fs::write(cp_dir.join("pkg/Outer$Inner.class"), simple_bytes).unwrap();
    let cp_str = cp_dir.to_str().unwrap();

    let (code, out, err) = run_cli(&["--system=none", "-bootclasspath", cp_str, "BootTarget"]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(out.contains("public class Minimum"));

    let (code, out, err) = run_cli(&["--system=none", "-cp", cp_str, "BootTarget.class"]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(out.contains("public class Minimum"));

    let (code, _, _) = run_cli(&["--system=none", "-cp", cp_str, "MissingFile.class"]);
    assert_eq!(EXIT_ERROR, code);

    let (code, out, err) = run_cli(&["--system=none", "-cp", cp_str, "pkg.Outer.Inner"]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(out.contains("public class Simple"));

    // 5. URL edge cases: percent-encoded jar path with spaces, missing jar entry, malformed jar URL,
    // missing file: URL, corrupt jar file with --multi-release
    let spaced_jar = dir.path().join("my jar.jar");
    create_zip(&spaced_jar, &[("Demo.class", min_bytes)]).unwrap();
    let encoded_url = path_to_file_url(&spaced_jar).replace(' ', "%20");
    let jar_ok = format!("jar:{encoded_url}!/Demo.class");
    let (code, out, err) = run_cli(&["--system=none", &jar_ok]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(out.contains("public class Minimum"));

    let jar_miss = format!("jar:{encoded_url}!/Missing.class");
    let (code, _, _) = run_cli(&["--system=none", &jar_miss]);
    assert_eq!(EXIT_ERROR, code);

    let (code, _, _) = run_cli(&["--system=none", "jar:invalid-without-bang"]);
    assert_eq!(EXIT_ERROR, code);

    let (code, _, _) = run_cli(&["--system=none", "file:///definitely_missing_999.class"]);
    assert_eq!(EXIT_ERROR, code);

    // Corrupt non-zip file on `-cp` with `--multi-release=25`
    let bogus_jar = dir.path().join("bogus.jar");
    fs::write(&bogus_jar, b"not a zip").unwrap();
    let (code, _, _) = run_cli(&[
        "--system=none",
        "--multi-release=25",
        "-cp",
        bogus_jar.to_str().unwrap(),
        "NoClass",
    ]);
    assert_eq!(EXIT_ERROR, code);
}

fn build_empty_class_bytes(class_name: &str) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class(class_name)?;
    let super_class = cp.add_class("java/lang/Object")?;
    let cf = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC,
        this_class,
        super_class,
        ..ClassFile::default()
    };
    let mut bytes = Vec::new();
    cf.to_bytes(&mut bytes)?;
    Ok(bytes)
}

#[test]
fn cli_multi_release_runtime_resolves_system_jdk_version() {
    let dir = create_tempdir().unwrap();
    let base_bytes = include_bytes!("../../classes/Minimum.class");
    let v17_bytes = include_bytes!("../../classes/Simple.class");
    let v21_bytes = build_empty_class_bytes("V21Demo").unwrap();

    let jar_path = dir.path().join("mr-runtime.jar");
    create_zip(
        &jar_path,
        &[
            (
                "META-INF/MANIFEST.MF",
                b"Manifest-Version: 1.0\nMulti-Release: true\n",
            ),
            ("Demo.class", base_bytes),
            ("META-INF/versions/17/Demo.class", v17_bytes),
            ("META-INF/versions/21/Demo.class", &v21_bytes),
        ],
    )
    .unwrap();
    let jar_str = jar_path.to_str().unwrap();

    // Fake JDK 17 -> `--multi-release=runtime` selects version 17 (`Simple`), NOT version 21
    let jdk17 = dir.path().join("jdk17");
    fs::create_dir_all(&jdk17).unwrap();
    fs::write(jdk17.join("release"), "JAVA_VERSION=\"17.0.9\"\n").unwrap();
    let (code, out, err) = run_cli(&[
        &format!("--system={}", jdk17.display()),
        "-cp",
        jar_str,
        "--multi-release=runtime",
        "Demo",
    ]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(out.contains("public class Simple implements SimpleInterface {"));

    // Fake JDK 21 -> `--multi-release=runtime` selects version 21 (`V21Demo`)
    let jdk21 = dir.path().join("jdk21");
    fs::create_dir_all(&jdk21).unwrap();
    fs::write(jdk21.join("release"), "JAVA_VERSION=\"21.0.9\"\n").unwrap();
    let (code, out, err) = run_cli(&[
        &format!("--system={}", jdk21.display()),
        "-cp",
        jar_str,
        "--multi-release=runtime",
        "Demo",
    ]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(out.contains("public class V21Demo {"));

    // Fake JDK 8 -> `--multi-release=runtime` selects base (`Minimum`)
    let jdk8 = dir.path().join("jdk8");
    fs::create_dir_all(&jdk8).unwrap();
    fs::write(jdk8.join("release"), "JAVA_VERSION=\"1.8.0_402\"\n").unwrap();
    let (code, out, err) = run_cli(&[
        &format!("--system={}", jdk8.display()),
        "-cp",
        jar_str,
        "--multi-release=runtime",
        "Demo",
    ]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(out.contains("public class Minimum {"));

    // `--system=none` -> no JDK version available, falls back to 25 -> selects version 21 (`V21Demo`)
    let (code, out, err) = run_cli(&[
        "--system=none",
        "-cp",
        jar_str,
        "--multi-release=runtime",
        "Demo",
    ]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(out.contains("public class V21Demo {"));
}

#[test]
fn cli_module_path_automatic_module_manifest_and_filename() {
    let dir = create_tempdir().unwrap();
    let min_bytes = include_bytes!("../../classes/Minimum.class");
    let simple_bytes = include_bytes!("../../classes/Simple.class");

    let mp_dir = dir.path().join("auto_mods");
    fs::create_dir_all(&mp_dir).unwrap();

    // JAR with multi-line `Automatic-Module-Name` attribute
    let manifest_jar = mp_dir.join("some-artifact-3.2.1.jar");
    create_zip(
        &manifest_jar,
        &[
            (
                "META-INF/MANIFEST.MF",
                b"Manifest-Version: 1.0\r\nAutomatic-Module-Name: com.example.\r\n manifest.mod\r\n",
            ),
            ("ManifestClass.class", simple_bytes),
        ],
    )
    .unwrap();

    // Versioned JAR with JPMS-derived automatic module name (`my.cool.lib`)
    let derived_jar = mp_dir.join("my-cool_lib-1.2.3-SNAPSHOT.jar");
    create_zip(&derived_jar, &[("DerivedClass.class", min_bytes)]).unwrap();

    let mp_str = mp_dir.to_str().unwrap();

    let (code, out, err) = run_cli(&[
        "--system=none",
        "--module-path",
        mp_str,
        "-m",
        "com.example.manifest.mod",
        "ManifestClass",
    ]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(out.contains("public class Simple"));

    // Filename-derived name should NOT match when `Automatic-Module-Name` is present
    let (code, _, _) = run_cli(&[
        "--system=none",
        "--module-path",
        mp_str,
        "-m",
        "some.artifact",
        "ManifestClass",
    ]);
    assert_eq!(EXIT_ERROR, code);

    // Derived JPMS automatic module name matches versioned JAR
    let (code, out, err) = run_cli(&[
        "--system=none",
        "--module-path",
        mp_str,
        "-m",
        "my.cool.lib",
        "DerivedClass",
    ]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(out.contains("public class Minimum"));
}

fn path_to_file_url(path: &Path) -> String {
    let raw = path.display().to_string().replace('\\', "/");
    if raw.starts_with('/') {
        format!("file://{raw}")
    } else {
        format!("file:///{raw}")
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn cli_binary_executes_successfully() {
    let output = Command::new(env!("CARGO_BIN_EXE_javap"))
        .arg("-version")
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.trim().starts_with("25."));
}

#[cfg(not(target_family = "wasm"))]
fn find_local_jdk25_home() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        let base = PathBuf::from(home).join(".ristretto");
        let platform = match (std::env::consts::OS, std::env::consts::ARCH) {
            ("linux", "x86_64") => Some("linux-x64"),
            ("linux", "aarch64") => Some("linux-aarch64"),
            ("macos", "aarch64") => Some("macos-aarch64"),
            ("macos", "x86_64") => Some("macos-x64"),
            ("windows", "x86_64") => Some("windows-x64"),
            ("windows", "aarch64") => Some("windows-aarch64"),
            _ => None,
        };
        if let Some(platform) = platform {
            let root = base.join(platform).join("25");
            if cfg!(target_os = "macos") {
                candidates.push(root.join("Contents/Home"));
            }
            candidates.push(root);
        }
    }
    if let Some(java_home) = std::env::var_os("JAVA_HOME") {
        candidates.push(PathBuf::from(java_home));
    }

    let exe = if cfg!(windows) { "javap.exe" } else { "javap" };
    for candidate in candidates {
        let javap = candidate.join("bin").join(exe);
        if javap.is_file()
            && candidate.join("lib/modules").is_file()
            && let Ok(out) = Command::new(&javap).arg("-version").output()
            && out.status.success()
            && String::from_utf8_lossy(&out.stdout)
                .trim()
                .starts_with("25.")
        {
            return Some(candidate);
        }
    }
    None
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn differential_parity_with_openjdk_25_javap() {
    let Some(jdk25) = find_local_jdk25_home() else {
        // OpenJDK 25 is not pre-installed in every CI container; skip gracefully.
        return;
    };
    let jdk_javap = jdk25.join("bin/javap");
    let system_arg = format!("--system={}", jdk25.display());

    let classes = [
        "java.lang.Object",
        "java.lang.String",
        "java.lang.Class",
        "java.lang.Math",
        "java.lang.Record",
        "java.util.HashMap",
        "java.util.Collections",
        "java.util.Scanner",
        "java.time.ZonedDateTime",
        "java.lang.foreign.MemorySegment",
    ];
    let flag_sets: &[&[&str]] = &[&[], &["-p"], &["-c"], &["-v", "-p", "-constants"]];

    for class_name in classes {
        for flags in flag_sets {
            let jdk_output = Command::new(&jdk_javap)
                .args(*flags)
                .arg(class_name)
                .output()
                .unwrap();
            assert!(
                jdk_output.status.success(),
                "OpenJDK javap failed on {class_name}"
            );
            let expected = String::from_utf8(jdk_output.stdout).unwrap();

            let mut our_args: Vec<&str> = vec![&system_arg];
            our_args.extend_from_slice(flags);
            our_args.push(class_name);
            let (code, actual, err) = run_cli(&our_args);
            assert_eq!(EXIT_OK, code, "our javap failed on {class_name}: {err}");
            assert_eq!(
                expected, actual,
                "output mismatch against OpenJDK 25 javap for {class_name} with flags {flags:?}"
            );
        }
    }

    // Also verify non-verbose module-info disassembly parity on java.base.
    let jdk_mod = Command::new(&jdk_javap)
        .args(["--module", "java.base", "module-info"])
        .output()
        .unwrap();
    assert!(jdk_mod.status.success());
    let expected_mod = String::from_utf8(jdk_mod.stdout).unwrap();
    let (code, actual_mod, err) = run_cli(&[&system_arg, "--module", "java.base", "module-info"]);
    assert_eq!(EXIT_OK, code, "module-info failed: {err}");
    assert_eq!(expected_mod, actual_mod);

    // Verify local fixture classes match OpenJDK 25 javap byte-for-byte too.
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    for rel in ["../classes/Minimum.class", "../classes/Simple.class"] {
        let path = fs::canonicalize(manifest_dir.join(rel)).unwrap();
        let path_str = path.to_str().unwrap();
        let jdk_out = Command::new(&jdk_javap)
            .args(["-v", "-p", path_str])
            .output()
            .unwrap();
        assert!(jdk_out.status.success());
        let expected = String::from_utf8(jdk_out.stdout).unwrap();
        let (code, actual, err) = run_cli(&["-v", "-p", path_str]);
        assert_eq!(EXIT_OK, code, "fixture {rel} failed: {err}");
        assert_eq!(expected, actual, "fixture {rel} mismatch");
    }
}
