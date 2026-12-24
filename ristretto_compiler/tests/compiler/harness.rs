//! Shared test harness for the single-binary `ristretto_compiler` integration test suite.
//!
//! Caches the `OpenJDK` 25 `ClassPathIndex` (and per-`--release` `ct.sym` indices) across all tests
//! via `OnceLock` so hundreds of full end-to-end compilation tests run in seconds.

use ristretto_classfile::ClassFile;
use ristretto_compiler::{
    ClassPathIndex, ColorMode, Compiler, CompilerOptions, Error, ErrorFormat, SourceUnit,
    SourceVersion, TargetVersion,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};

/// Locate `OpenJDK` 25 home once per test binary invocation.
/// Panics under `CI=1` / `RISTRETTO_REQUIRE_JDK=1` if JDK 25 is missing so CI never silently skips.
pub fn openjdk_25_home() -> Option<&'static PathBuf> {
    static JDK: OnceLock<Option<PathBuf>> = OnceLock::new();
    JDK.get_or_init(|| {
        ristretto_test_util::jdk::require_openjdk_25_home(&["javac", "java"], &["lib/modules"])
    })
    .as_ref()
}

/// Shared JDK 25 `ClassPathIndex` cached across all tests in the binary.
pub fn shared_classpath() -> Option<Arc<ClassPathIndex>> {
    static CP: OnceLock<Option<Arc<ClassPathIndex>>> = OnceLock::new();
    CP.get_or_init(|| {
        let jdk_home = openjdk_25_home()?;
        let opts = CompilerOptions {
            java_home: Some(jdk_home.clone()),
            source_version: SourceVersion::Java25,
            target_version: TargetVersion(SourceVersion::Java25),
            use_default_class_path: false,
            ..CompilerOptions::default()
        };
        Some(Arc::new(
            ClassPathIndex::from_options(&opts).expect("init shared JDK 25 classpath"),
        ))
    })
    .clone()
}

/// Shared `ct.sym` `ClassPathIndex` for a specific `--release` version.
pub fn shared_release_classpath(release: SourceVersion) -> Option<Arc<ClassPathIndex>> {
    static MAP: OnceLock<Mutex<BTreeMap<SourceVersion, Arc<ClassPathIndex>>>> = OnceLock::new();
    let jdk_home = openjdk_25_home()?;
    let map = MAP.get_or_init(|| Mutex::new(BTreeMap::new()));
    let mut guard = map.lock().expect("release classpath lock");
    if let Some(cp) = guard.get(&release) {
        return Some(Arc::clone(cp));
    }
    let opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        release: Some(release),
        source_version: release,
        target_version: release.default_target(),
        use_default_class_path: false,
        ..CompilerOptions::default()
    };
    let cp = Arc::new(ClassPathIndex::from_options(&opts).expect("init release ct.sym classpath"));
    guard.insert(release, Arc::clone(&cp));
    Some(cp)
}

/// Build a [`Compiler`] reusing the cached JDK 25 (or `--release` `ct.sym`) classpath index.
pub fn make_compiler(
    version: SourceVersion,
    release: Option<SourceVersion>,
    format: ErrorFormat,
    color: ColorMode,
) -> Option<Compiler> {
    let jdk_home = openjdk_25_home()?;
    let cp = if let Some(rel) = release {
        shared_release_classpath(rel)?
    } else {
        shared_classpath()?
    };
    let opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        release,
        source_version: version,
        target_version: TargetVersion(version),
        error_format: format,
        color_mode: color,
        ..CompilerOptions::default()
    };
    Some(Compiler::with_classpath(opts, cp))
}

pub fn source_error(
    result: ristretto_compiler::Result<ristretto_compiler::CompileOutput>,
) -> String {
    match result {
        Err(Error::CompilationFailed {
            error_count,
            rendered,
        }) if error_count > 0 => rendered,
        Err(err) => panic!("expected a source diagnostic, got {err}"),
        Ok(_) => panic!("expected compilation to fail"),
    }
}

/// Compile `sources` in BOTH `ErrorFormat::Classic` and `ErrorFormat::Annotated` (`ColorMode::Never`)
/// and assert that compilation fails with exact full multi-line string equality on BOTH formats.
pub fn assert_multi_file_error_with_options(
    sources: &[(&str, &str)],
    version: SourceVersion,
    release: Option<SourceVersion>,
    expected_classic: &str,
    expected_annotated: &str,
) {
    let Some(classic_compiler) =
        make_compiler(version, release, ErrorFormat::Classic, ColorMode::Never)
    else {
        return;
    };
    let Some(annotated_compiler) =
        make_compiler(version, release, ErrorFormat::Annotated, ColorMode::Never)
    else {
        return;
    };
    let units: Vec<SourceUnit> = sources
        .iter()
        .map(|(p, s)| SourceUnit::new(*p, *s))
        .collect();

    let (classic_count, classic_rendered) = match classic_compiler.compile_sources(&units) {
        Err(Error::CompilationFailed {
            error_count,
            rendered,
        }) => (error_count, rendered),
        Ok(_) => panic!(
            "expected compilation failure (classic format) for {:?}, but compilation succeeded!",
            sources.iter().map(|(p, _)| *p).collect::<Vec<_>>()
        ),
        Err(other) => panic!("unexpected non-compilation error (classic format): {other}"),
    };

    let (annotated_count, annotated_rendered) = match annotated_compiler.compile_sources(&units) {
        Err(Error::CompilationFailed {
            error_count,
            rendered,
        }) => (error_count, rendered),
        Ok(_) => panic!(
            "expected compilation failure (annotated format) for {:?}, but compilation succeeded!",
            sources.iter().map(|(p, _)| *p).collect::<Vec<_>>()
        ),
        Err(other) => panic!("unexpected non-compilation error (annotated format): {other}"),
    };

    assert_eq!(
        classic_count, annotated_count,
        "classic and annotated error counts diverged"
    );
    assert!(classic_count >= 1, "expected at least one error diagnostic");
    assert_eq!(
        classic_rendered, expected_classic,
        "exact classic multi-line diagnostic mismatch!\n--- ACTUAL ---\n{classic_rendered}--- EXPECTED ---\n{expected_classic}"
    );
    assert_eq!(
        annotated_rendered, expected_annotated,
        "exact annotated multi-line diagnostic mismatch!\n--- ACTUAL ---\n{annotated_rendered}--- EXPECTED ---\n{expected_annotated}"
    );
}

/// Assert that compiling a single Java 25 source file fails with the exact multi-line `javac` AND
/// `annotated` diagnostic strings.
pub fn assert_error_exact(
    filename: &str,
    source: &str,
    expected_classic: &str,
    expected_annotated: &str,
) {
    assert_multi_file_error_with_options(
        &[(filename, source)],
        SourceVersion::Java25,
        None,
        expected_classic,
        expected_annotated,
    );
}

/// Assert that compiling a single source file under `-source <version>` fails with the exact
/// multi-line `classic` AND `annotated` diagnostic strings.
pub fn assert_error_version_exact(
    filename: &str,
    source: &str,
    version: SourceVersion,
    expected_classic: &str,
    expected_annotated: &str,
) {
    assert_multi_file_error_with_options(
        &[(filename, source)],
        version,
        None,
        expected_classic,
        expected_annotated,
    );
}

/// Assert that compiling a single source file under `--release <release>` fails with the exact
/// multi-line `classic` AND `annotated` diagnostic strings.
pub fn assert_error_release_exact(
    filename: &str,
    source: &str,
    release: SourceVersion,
    expected_classic: &str,
    expected_annotated: &str,
) {
    assert_multi_file_error_with_options(
        &[(filename, source)],
        release,
        Some(release),
        expected_classic,
        expected_annotated,
    );
}

/// Assert that compiling multiple Java 25 source files fails with the exact multi-line `javac` AND
/// `annotated` diagnostic strings.
pub fn assert_multi_file_error_exact(
    sources: &[(&str, &str)],
    expected_classic: &str,
    expected_annotated: &str,
) {
    assert_multi_file_error_with_options(
        sources,
        SourceVersion::Java25,
        None,
        expected_classic,
        expected_annotated,
    );
}

/// Compile `sources` under `version`, verify 100% of emitted classfiles via `ClassFile::verify()`,
/// and return the emitted class map.
pub fn assert_compiles_with_version(
    sources: &[(&str, &str)],
    version: SourceVersion,
) -> Option<BTreeMap<String, Vec<u8>>> {
    let compiler = make_compiler(version, None, ErrorFormat::Annotated, ColorMode::Never)?;
    let units: Vec<SourceUnit> = sources
        .iter()
        .map(|(p, s)| SourceUnit::new(*p, *s))
        .collect();
    let output = compiler
        .compile_sources(&units)
        .unwrap_or_else(|e| panic!("expected successful compilation, failed with:\n{e}"));
    assert!(output.is_ok(), "unexpected error diagnostics");
    for (binary_name, bytes) in &output.classes {
        let cf = ClassFile::from_bytes(bytes.as_slice())
            .unwrap_or_else(|e| panic!("failed to parse emitted {binary_name}: {e}"));
        cf.verify()
            .unwrap_or_else(|e| panic!("ClassFile::verify failed on {binary_name}: {e}"));
    }
    Some(output.classes)
}

/// Compile Java 25 `sources` and verify all emitted classfiles.
pub fn assert_compiles_ok(sources: &[(&str, &str)]) -> Option<BTreeMap<String, Vec<u8>>> {
    assert_compiles_with_version(sources, SourceVersion::Java25)
}

/// Compile `sources` with `ristretto_compiler`, verify all emitted `.class` files, execute
/// `main_class` under host `java -Xverify:all`, and return stdout.
pub fn compile_and_run_jvm(sources: &[(&str, &str)], main_class: &str) -> Option<String> {
    let jdk_home = openjdk_25_home()?;
    let classes = assert_compiles_ok(sources)?;
    Some(run_verified(jdk_home, &classes, main_class))
}

pub fn run_verified(
    jdk_home: &Path,
    classes: &BTreeMap<String, Vec<u8>>,
    main_class: &str,
) -> String {
    run_verified_with_args(jdk_home, classes, main_class, &[])
}

/// Build a host `java` command with `-XX:-UsePerfData` so concurrent test processes do not
/// contend on `/tmp/hsperfdata_*` and emit `HotSpot` `[warning][perf,memops]` lines to stdout.
pub fn java_command(jdk_home: &Path) -> Command {
    let mut cmd = Command::new(ristretto_test_util::jdk::tool_path(jdk_home, "java"));
    cmd.arg("-XX:-UsePerfData");
    cmd
}

pub fn run_verified_with_args(
    jdk_home: &Path,
    classes: &BTreeMap<String, Vec<u8>>,
    main_class: &str,
    args: &[&str],
) -> String {
    let tmp = tempfile::tempdir().expect("tempdir");
    for (binary_name, bytes) in classes {
        let rel = format!("{}.class", binary_name.replace('.', "/"));
        let dst = tmp.path().join(rel);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&dst, bytes).expect("write class");
    }
    let out = java_command(jdk_home)
        .arg("-Xverify:all")
        .args(args)
        .arg("-cp")
        .arg(tmp.path())
        .arg(main_class)
        .output()
        .expect("run java");
    assert!(
        out.status.success(),
        "java -Xverify:all failed for {main_class}:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n")
}

/// Result of a Layer 1 differential compilation & execution run against host `OpenJDK` 25.
pub struct DifferentialResult {
    pub ristretto_classes: BTreeMap<String, Vec<u8>>,
    pub openjdk_classes: BTreeMap<String, Vec<u8>>,
    pub ristretto_stdout: String,
    #[expect(dead_code, reason = "kept for diagnostic parity assertions")]
    pub openjdk_stdout: String,
}

impl DifferentialResult {
    pub fn ristretto_cf(&self, name: &str) -> ClassFile<'_> {
        ClassFile::from_bytes(self.ristretto_classes[name].as_slice())
            .expect("parse ristretto class")
    }

    pub fn openjdk_cf(&self, name: &str) -> ClassFile<'_> {
        ClassFile::from_bytes(self.openjdk_classes[name].as_slice()).expect("parse openjdk class")
    }
}

/// Compile `sources` with both `ristretto_compiler` and host `OpenJDK` 25 `javac`, verify all
/// classfiles, and (when `main_class` is non-empty) execute both under `java -Xverify:all` and
/// assert identical stdout.
pub fn run_differential(
    sources: &[(&str, &str)],
    main_class: &str,
    version: SourceVersion,
    extra_javac_args: &[&str],
    configure_opts: impl FnOnce(&mut CompilerOptions),
) -> Option<DifferentialResult> {
    let jdk_home = openjdk_25_home()?;

    let mut opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_version: version,
        target_version: TargetVersion(version),
        error_format: ErrorFormat::Annotated,
        color_mode: ColorMode::Never,
        ..CompilerOptions::default()
    };
    configure_opts(&mut opts);

    let cp = if let Some(rel) = opts.release {
        shared_release_classpath(rel)?
    } else if opts.class_path.is_empty() && opts.module_path.is_empty() {
        shared_classpath()?
    } else {
        Arc::new(ClassPathIndex::from_options(&opts).expect("custom classpath"))
    };
    let compiler = Compiler::with_classpath(opts, cp);

    let units: Vec<SourceUnit> = sources
        .iter()
        .map(|(p, s)| SourceUnit::new(*p, *s))
        .collect();

    let output = compiler
        .compile_sources(&units)
        .unwrap_or_else(|e| panic!("ristretto_compiler failed for {main_class}:\n{e}"));

    let tmp_ristretto = tempfile::tempdir().expect("tempdir ristretto");
    let mut ristretto_classes = BTreeMap::new();
    for (binary_name, bytes) in &output.classes {
        let cf = ClassFile::from_bytes(bytes.as_slice())
            .unwrap_or_else(|e| panic!("failed to parse emitted {binary_name}: {e}"));
        cf.verify()
            .unwrap_or_else(|e| panic!("ClassFile::verify failed on {binary_name}: {e}"));
        let rel = format!("{}.class", binary_name.replace('.', "/"));
        let dst = tmp_ristretto.path().join(rel);
        if let Some(p) = dst.parent() {
            std::fs::create_dir_all(p).expect("mkdir");
        }
        std::fs::write(&dst, bytes).expect("write class");
        ristretto_classes.insert(binary_name.clone(), bytes.clone());
    }

    let tmp_src = tempfile::tempdir().expect("tempdir src");
    let tmp_jdk = tempfile::tempdir().expect("tempdir jdk");
    let mut src_paths = Vec::new();
    for (p, s) in sources {
        let dst = tmp_src.path().join(p);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&dst, s).expect("write src");
        src_paths.push(dst);
    }
    let javac_bin = ristretto_test_util::jdk::tool_path(jdk_home, "javac");
    let jc = Command::new(&javac_bin)
        .args(extra_javac_args)
        .arg("-d")
        .arg(tmp_jdk.path())
        .args(&src_paths)
        .output()
        .expect("run host javac");
    assert!(
        jc.status.success(),
        "OpenJDK javac oracle failed for {main_class}:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&jc.stdout),
        String::from_utf8_lossy(&jc.stderr),
    );

    let mut openjdk_classes = BTreeMap::new();
    collect_class_files(tmp_jdk.path(), tmp_jdk.path(), &mut openjdk_classes);

    let (ristretto_stdout, openjdk_stdout) = if main_class.is_empty() {
        (String::new(), String::new())
    } else {
        let ristretto_out = java_command(jdk_home)
            .arg("-Xverify:all")
            .arg("-cp")
            .arg(tmp_ristretto.path())
            .arg(main_class)
            .output()
            .expect("run java on ristretto output");
        assert!(
            ristretto_out.status.success(),
            "java -Xverify:all failed on ristretto output for {main_class}!\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&ristretto_out.stdout),
            String::from_utf8_lossy(&ristretto_out.stderr),
        );

        let openjdk_out = java_command(jdk_home)
            .arg("-Xverify:all")
            .arg("-cp")
            .arg(tmp_jdk.path())
            .arg(main_class)
            .output()
            .expect("run java on jdk output");
        assert!(
            openjdk_out.status.success(),
            "java -Xverify:all failed on openjdk output for {main_class}!\nstderr: {}",
            String::from_utf8_lossy(&openjdk_out.stderr),
        );
        (
            String::from_utf8_lossy(&ristretto_out.stdout).replace("\r\n", "\n"),
            String::from_utf8_lossy(&openjdk_out.stdout).replace("\r\n", "\n"),
        )
    };

    assert_eq!(
        ristretto_stdout, openjdk_stdout,
        "runtime stdout diverged from OpenJDK javac for {main_class}"
    );

    Some(DifferentialResult {
        ristretto_classes,
        openjdk_classes,
        ristretto_stdout,
        openjdk_stdout,
    })
}

/// Assert that host `OpenJDK` 25 `javac` rejects `source` AND `ristretto_compiler` rejects it with
/// the exact multi-line `classic` and `annotated` diagnostic strings.
pub fn assert_both_reject_exact(
    name: &str,
    filename: &str,
    source: &str,
    version: SourceVersion,
    release: Option<SourceVersion>,
    expected_classic: &str,
    expected_annotated: &str,
) {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };

    let tmp_src = tempfile::tempdir().expect("tempdir src");
    let tmp_out = tempfile::tempdir().expect("tempdir out");
    let src_path = tmp_src.path().join(filename);
    if let Some(parent) = src_path.parent() {
        std::fs::create_dir_all(parent).expect("mkdir");
    }
    std::fs::write(&src_path, source).expect("write src");

    let javac_bin = ristretto_test_util::jdk::tool_path(jdk_home, "javac");
    let mut cmd = Command::new(&javac_bin);
    if let Some(rel) = release {
        cmd.arg("--release").arg(rel.to_string());
    } else if version != SourceVersion::Java25 {
        cmd.arg("-source")
            .arg(version.to_string())
            .arg("-target")
            .arg(version.to_string());
    }
    cmd.arg("-d").arg(tmp_out.path()).arg(&src_path);
    let jc = cmd.output().expect("run javac");
    assert!(
        !jc.status.success(),
        "[{name}] OpenJDK javac unexpectedly accepted invalid test source!"
    );

    assert_multi_file_error_with_options(
        &[(filename, source)],
        version,
        release,
        expected_classic,
        expected_annotated,
    );
}

/// Assert that host `OpenJDK` 25 `javac` rejects `sources` AND `ristretto_compiler` rejects them
/// (verifying both `classic` and `annotated` error formats produce the same non-zero error count).
pub fn assert_both_reject_multi(
    name: &str,
    sources: &[(&str, &str)],
    version: SourceVersion,
    release: Option<SourceVersion>,
) -> Option<(String, String)> {
    let jdk_home = openjdk_25_home()?;

    let tmp_src = tempfile::tempdir().expect("tempdir src");
    let tmp_out = tempfile::tempdir().expect("tempdir out");
    let mut src_paths = Vec::with_capacity(sources.len());
    for (filename, source) in sources {
        let src_path = tmp_src.path().join(filename);
        if let Some(parent) = src_path.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&src_path, source).expect("write src");
        src_paths.push(src_path);
    }

    let javac_bin = ristretto_test_util::jdk::tool_path(jdk_home, "javac");
    let mut cmd = Command::new(&javac_bin);
    if let Some(rel) = release {
        cmd.arg("--release").arg(rel.to_string());
    } else if version != SourceVersion::Java25 {
        cmd.arg("-source")
            .arg(version.to_string())
            .arg("-target")
            .arg(version.to_string());
    }
    cmd.arg("-d").arg(tmp_out.path()).args(&src_paths);
    let jc = cmd.output().expect("run javac");
    assert!(
        !jc.status.success(),
        "[{name}] OpenJDK javac unexpectedly accepted invalid test source!"
    );

    let classic_compiler = make_compiler(version, release, ErrorFormat::Classic, ColorMode::Never)?;
    let annotated_compiler =
        make_compiler(version, release, ErrorFormat::Annotated, ColorMode::Never)?;
    let units: Vec<SourceUnit> = sources
        .iter()
        .map(|(p, s)| SourceUnit::new(*p, *s))
        .collect();

    let (jc_cnt, jc_out) = match classic_compiler.compile_sources(&units) {
        Err(Error::CompilationFailed {
            error_count,
            rendered,
        }) => (error_count, rendered),
        Ok(_) => panic!(
            "[{name}] ristretto_compiler unexpectedly accepted invalid source (OpenJDK rejected it)!"
        ),
        Err(other) => panic!("[{name}] unexpected non-compilation error: {other}"),
    };
    let (rc_cnt, rc_out) = match annotated_compiler.compile_sources(&units) {
        Err(Error::CompilationFailed {
            error_count,
            rendered,
        }) => (error_count, rendered),
        Ok(_) => panic!("[{name}] ristretto_compiler (annotated format) unexpectedly accepted!"),
        Err(other) => {
            panic!("[{name}] unexpected non-compilation error (annotated format): {other}")
        }
    };
    assert_eq!(
        jc_cnt, rc_cnt,
        "[{name}] classic and annotated error counts diverged"
    );
    assert!(jc_cnt >= 1, "[{name}] expected at least one error");
    Some((jc_out, rc_out))
}

/// Convenience wrapper for single-file Java 25 `assert_both_reject_multi`.
pub fn assert_both_reject(name: &str, filename: &str, source: &str) -> Option<(String, String)> {
    assert_both_reject_multi(name, &[(filename, source)], SourceVersion::Java25, None)
}

fn collect_class_files(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
    for entry in std::fs::read_dir(dir).expect("read_dir").flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_class_files(root, &path, out);
        } else if path.extension().is_some_and(|ext| ext == "class") {
            let rel = path.strip_prefix(root).expect("strip_prefix");
            let mut key = rel.to_string_lossy().replace('\\', "/");
            if let Some(stripped) = key.strip_suffix(".class") {
                key = stripped.replace('/', ".");
            }
            let bytes = std::fs::read(&path).expect("read class");
            let _ = ClassFile::from_bytes(bytes.as_slice()).expect("parse openjdk class");
            out.insert(key, bytes);
        }
    }
}

/// Single test case submitted to [`run_javac_oracle_batch`] (executed in ONE `HotSpot` JVM).
pub struct JavacOracleCase {
    pub id: String,
    pub flags: Vec<String>,
    pub files: Vec<(String, String)>,
    pub expect_accept: bool,
}

fn write_be_u32(stream: &mut impl std::io::Write, len: usize) {
    stream
        .write_all(&u32::try_from(len).expect("len fits u32").to_be_bytes())
        .expect("write u32");
}

fn write_be_bytes(stream: &mut impl std::io::Write, bytes: &[u8]) {
    write_be_u32(stream, bytes.len());
    stream.write_all(bytes).expect("write bytes");
}

/// Verify many positive/negative compilation cases against host `OpenJDK` `javac` in ONE JVM
/// process using `JavacOracle.java` (`javax.tools.ToolProvider.getSystemJavaCompiler()`).
pub fn run_javac_oracle_batch(jdk_home: &Path, cases: &[JavacOracleCase]) {
    use std::io::{BufWriter, Write};
    let tmp = tempfile::tempdir().expect("tempdir oracle batch");
    let batch = tmp.path().join("oracle.bin");
    let mut stream = BufWriter::new(std::fs::File::create(&batch).expect("create oracle batch"));
    write_be_u32(&mut stream, cases.len());
    for case in cases {
        write_be_bytes(&mut stream, case.id.as_bytes());
        write_be_u32(&mut stream, case.flags.len());
        for flag in &case.flags {
            write_be_bytes(&mut stream, flag.as_bytes());
        }
        write_be_u32(&mut stream, case.files.len());
        for (path, src) in &case.files {
            write_be_bytes(&mut stream, path.as_bytes());
            write_be_bytes(&mut stream, src.as_bytes());
        }
        stream
            .write_all(&[u8::from(case.expect_accept)])
            .expect("write expect_accept");
    }
    stream.flush().expect("flush oracle batch");
    drop(stream);

    let helper = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/compiler/JavacOracle.java");
    let out = java_command(jdk_home)
        .arg("-Xmx512m")
        .arg(&helper)
        .arg(&batch)
        .output()
        .expect("run JavacOracle.java");
    assert!(
        out.status.success(),
        "JavacOracle.java failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Verify many independent compiled class sets in ONE `HotSpot` `java -Xverify:all` process using
/// `Verify.java` (each case gets its own isolated defining `ClassLoader`).
pub fn verify_classes_hotspot_batch(
    jdk_home: &Path,
    extra_cp: Option<&Path>,
    cases: &[(&str, &BTreeMap<String, Vec<u8>>)],
) {
    use std::io::{BufWriter, Write};
    let tmp = tempfile::tempdir().expect("tempdir verify batch");
    let batch = tmp.path().join("verify.bin");
    let mut stream = BufWriter::new(std::fs::File::create(&batch).expect("create verify batch"));
    write_be_u32(&mut stream, cases.len());
    for (id, classes) in cases {
        write_be_bytes(&mut stream, id.as_bytes());
        write_be_bytes(&mut stream, b"");
        write_be_bytes(&mut stream, b"");
        write_be_u32(&mut stream, classes.len());
        for (name, bytes) in *classes {
            write_be_bytes(&mut stream, name.as_bytes());
            write_be_bytes(&mut stream, bytes);
        }
    }
    stream.flush().expect("flush verify batch");
    drop(stream);

    let helper = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/compiler/Verify.java");
    let mut cmd = java_command(jdk_home);
    cmd.args(["-Xverify:all", "-Xmx512m"]);
    if let Some(cp) = extra_cp {
        cmd.arg("-cp").arg(cp);
    }
    let out = cmd
        .arg(&helper)
        .arg(&batch)
        .output()
        .expect("run Verify.java");
    assert!(
        out.status.success(),
        "HotSpot Verify.java failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Verify all emitted `.class` files of a JDK module (e.g., `java.xml`) in ONE `HotSpot` JVM using
/// `--patch-module <module_name>=<dir> -Xverify:all` and `VerifyModule.java`.
pub fn verify_module_classes_hotspot(
    jdk_home: &Path,
    module_name: &str,
    classes: &BTreeMap<String, Vec<u8>>,
) -> String {
    let tmp = tempfile::tempdir().expect("tempdir patch module");
    let mod_dir = tmp.path().join("classes");
    let mut names = String::new();
    for (binary_name, bytes) in classes {
        let rel = format!("{}.class", binary_name.replace('.', "/"));
        let dst = mod_dir.join(rel);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&dst, bytes).expect("write module class");
        names.push_str(binary_name);
        names.push('\n');
    }
    let list_file = tmp.path().join("classes.txt");
    std::fs::write(&list_file, &names).expect("write class list");

    let helper = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/compiler/VerifyModule.java");
    let out = java_command(jdk_home)
        .arg("-Xverify:all")
        .arg("-Xmx512m")
        .arg(format!(
            "--patch-module={module_name}={}",
            mod_dir.display()
        ))
        .arg(format!("--add-modules={module_name}"))
        .arg(&helper)
        .arg(module_name)
        .arg(&list_file)
        .output()
        .expect("run VerifyModule.java");
    assert!(
        out.status.success(),
        "HotSpot --patch-module {module_name} -Xverify:all failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}
