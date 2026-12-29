//! Integration tests for the `ristretto_jnativescan` `OpenJDK` 25 compatible CLI and differential
//! parity checks against local `OpenJDK` 25 `jnativescan` when installed.

use ristretto_classfile::attributes::{Attribute, Instruction};
use ristretto_classfile::{
    ClassAccessFlags, ClassFile, ConstantPool, JAVA_25, Method, MethodAccessFlags,
};
use ristretto_jnativescan::cli::{EXIT_ERROR, EXIT_OK, run};
use std::fs::{self, File};
use std::io::Write;
#[cfg(not(target_family = "wasm"))]
use std::path::{Path, PathBuf};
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

fn make_native_class(
    internal_name: &str,
    method_name: &str,
) -> ristretto_classfile::Result<Vec<u8>> {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class(internal_name)?;
    let super_class = cp.add_class("java/lang/Object")?;
    let name_index = cp.add_utf8(method_name)?;
    let descriptor_index = cp.add_utf8("()V")?;
    let cf = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        this_class,
        super_class,
        interfaces: Vec::new(),
        fields: Vec::new(),
        methods: vec![Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::NATIVE,
            name_index,
            descriptor_index,
            attributes: Vec::new(),
        }],
        attributes: Vec::new(),
        ..ClassFile::default()
    };
    let mut bytes = Vec::new();
    cf.to_bytes(&mut bytes)?;
    Ok(bytes)
}

fn make_system_load_class(
    internal_name: &str,
    method_name: &str,
) -> ristretto_classfile::Result<Vec<u8>> {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class(internal_name)?;
    let super_class = cp.add_class("java/lang/Object")?;
    let name_index = cp.add_utf8(method_name)?;
    let descriptor_index = cp.add_utf8("()V")?;
    let code_name = cp.add_utf8("Code")?;
    let system_class = cp.add_class("java/lang/System")?;
    let load_ref = cp.add_method_ref(system_class, "loadLibrary", "(Ljava/lang/String;)V")?;
    let cf = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        this_class,
        super_class,
        interfaces: Vec::new(),
        fields: Vec::new(),
        methods: vec![Method {
            access_flags: MethodAccessFlags::PUBLIC,
            name_index,
            descriptor_index,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 2,
                max_locals: 1,
                code: vec![
                    Instruction::Aconst_null,
                    Instruction::Invokestatic(load_ref),
                    Instruction::Return,
                ],
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        }],
        attributes: Vec::new(),
        ..ClassFile::default()
    };
    let mut bytes = Vec::new();
    cf.to_bytes(&mut bytes)?;
    Ok(bytes)
}

fn make_clean_class(internal_name: &str) -> ristretto_classfile::Result<Vec<u8>> {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class(internal_name)?;
    let super_class = cp.add_class("java/lang/Object")?;
    let cf = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        this_class,
        super_class,
        interfaces: Vec::new(),
        fields: Vec::new(),
        methods: Vec::new(),
        attributes: Vec::new(),
        ..ClassFile::default()
    };
    let mut bytes = Vec::new();
    cf.to_bytes(&mut bytes)?;
    Ok(bytes)
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "tests all CLI help, version, and validation error paths in one cohesive suite"
)]
fn cli_usage_help_version_and_option_validation() {
    // No arguments -> usage on stdout, exit 1
    let (code, out, err) = run_cli(&[]);
    assert_eq!(code, EXIT_ERROR);
    assert_eq!(out, "Use 'jnativescan --help' for help\n");
    assert_eq!(err, "");

    // Help flags -> exit 0
    for flag in ["-?", "-h", "--help"] {
        let (code, out, err) = run_cli(&[flag]);
        assert_eq!(code, EXIT_OK, "flag={flag}");
        assert!(out.contains("The jnativescan tool can be used"));
        assert!(out.contains("--print-native-access"));
        assert!(out.contains("--release <Version>"));
        assert_eq!(err, "");
    }

    // --help overrides --version
    let (code, out, err) = run_cli(&["--help", "--version"]);
    assert_eq!(code, EXIT_OK);
    assert!(out.contains("Option                  Description"));
    assert_eq!(err, "");

    // --help suppresses missing required --add-modules when --module-path is given
    let (code, out, err) = run_cli(&["--module-path", "/tmp", "--help"]);
    assert_eq!(code, EXIT_OK);
    assert!(out.contains("Option                  Description"));
    assert_eq!(err, "");

    // --version -> exit 0
    let (code, out, err) = run_cli(&["--version"]);
    assert_eq!(code, EXIT_OK);
    assert!(out.trim().starts_with("25."));
    assert_eq!(err, "");

    // Unknown options -> exit 1
    let (code, out, err) = run_cli(&["--bogus"]);
    assert_eq!(code, EXIT_ERROR);
    assert_eq!(out, "");
    assert_eq!(
        err,
        "ERROR: Parsing options failed: bogus is not a recognized option\n"
    );

    let (code, _out, err) = run_cli(&["-x"]);
    assert_eq!(code, EXIT_ERROR);
    assert_eq!(
        err,
        "ERROR: Parsing options failed: x is not a recognized option\n"
    );

    // Positional arguments -> exit 1
    let (code, _out, err) = run_cli(&["foo.jar"]);
    assert_eq!(code, EXIT_ERROR);
    assert_eq!(
        err,
        "ERROR: jnativescan does not accept positional arguments\n"
    );

    let (code, _out, err) = run_cli(&["--", "--help"]);
    assert_eq!(code, EXIT_ERROR);
    assert_eq!(
        err,
        "ERROR: jnativescan does not accept positional arguments\n"
    );

    // Missing option arguments -> exit 1
    for flag in [
        "--class-path",
        "--module-path",
        "--add-modules",
        "--release",
    ] {
        let (code, _out, err) = run_cli(&[flag]);
        assert_eq!(code, EXIT_ERROR, "flag={flag}");
        let bare = flag.trim_start_matches('-');
        assert_eq!(
            err,
            format!("ERROR: Parsing options failed: Option {bare} requires an argument\n")
        );
    }

    // --module-path without --add-modules -> exit 1
    let (code, _out, err) = run_cli(&["--module-path", "/tmp"]);
    assert_eq!(code, EXIT_ERROR);
    assert_eq!(
        err,
        "ERROR: Parsing options failed: Missing required option(s) [add-modules]\n"
    );

    // Duplicate --release -> exit 1
    let (code, _out, err) = run_cli(&["--release", "24", "--release", "25"]);
    assert_eq!(code, EXIT_ERROR);
    assert!(err.contains("Found multiple arguments for option release"));

    // Invalid --release syntax -> exit 1
    let (code, _out, err) = run_cli(&["--release", "abc"]);
    assert_eq!(code, EXIT_ERROR);
    assert_eq!(
        err,
        "ERROR: Invalid release: abc: Invalid version string: 'abc'\n"
    );

    // Unsupported --release -> exit 1
    let (code, _out, err) = run_cli(&["--release", "7"]);
    assert_eq!(code, EXIT_ERROR);
    assert_eq!(err, "ERROR: Release: 7 not supported\n");

    let (code, _out, err) = run_cli(&["--release", "26"]);
    assert_eq!(code, EXIT_ERROR);
    assert_eq!(err, "ERROR: Release: 26 not supported\n");

    // Empty scans -> exit 0
    let (code, out, err) = run_cli(&["--release", "25"]);
    assert_eq!(code, EXIT_OK);
    assert_eq!(out, "  <no restricted methods>\n");
    assert_eq!(err, "");

    let (code, out, err) = run_cli(&["--print-native-access"]);
    assert_eq!(code, EXIT_OK);
    assert_eq!(out, "\n");
    assert_eq!(err, "");

    // System module only -> exit 0, empty report
    let (code, out, err) = run_cli(&["--add-modules", "java.base"]);
    assert_eq!(code, EXIT_OK);
    assert_eq!(out, "  <no restricted methods>\n");
    assert_eq!(err, "");

    // Missing module -> exit 1
    let (code, _out, err) = run_cli(&["--add-modules", "does.not.exist"]);
    assert_eq!(code, EXIT_ERROR);
    assert!(err.contains("Module does.not.exist not found"));

    // Missing classpath path -> exit 1
    let (code, _out, err) = run_cli(&["--class-path", "/definitely/missing/foo.jar"]);
    assert_eq!(code, EXIT_ERROR);
    let expected_path = if cfg!(windows) {
        r"\definitely\missing\foo.jar"
    } else {
        "/definitely/missing/foo.jar"
    };
    assert_eq!(
        err,
        format!(
            "ERROR: Path does not appear to be a jar file, or directory containing classes: {expected_path}\n"
        )
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "exercises multi-release JARs, Class-Path manifests, automatic modules, and @argfiles"
)]
fn cli_jars_multi_release_manifest_classpath_automatic_modules_and_argfiles() {
    let dir = create_tempdir().unwrap();
    let root = dir.path();

    // Non-JAR file on classpath -> exit 1
    let txt_file = root.join("readme.txt");
    fs::write(&txt_file, "hello").unwrap();
    let (code, _out, err) = run_cli(&["--class-path", txt_file.to_str().unwrap()]);
    assert_eq!(code, EXIT_ERROR);
    assert!(err.contains("Path does not appear to be a jar file"));

    // Multi-release JAR with Class-Path manifest pointing to dep.jar (and cyclic back-reference)
    let dep_jar = root.join("dep.jar");
    let mr_jar = root.join("mr.jar");
    {
        let file = File::create(&dep_jar).unwrap();
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        zip.start_file("META-INF/MANIFEST.MF", opts).unwrap();
        zip.write_all(b"Manifest-Version: 1.0\nClass-Path: mr.jar\n")
            .unwrap();
        zip.start_file("pkg/Dep.class", opts).unwrap();
        zip.write_all(&make_native_class("pkg/Dep", "depNative").unwrap())
            .unwrap();
        zip.finish().unwrap();
    }
    {
        let file = File::create(&mr_jar).unwrap();
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        zip.start_file("META-INF/MANIFEST.MF", opts).unwrap();
        zip.write_all(b"Manifest-Version: 1.0\nMulti-Release: true\nClass-Path: dep.jar\n")
            .unwrap();
        zip.start_file("pkg/Helper.class", opts).unwrap();
        zip.write_all(&make_clean_class("pkg/Helper").unwrap())
            .unwrap();
        zip.start_file("META-INF/versions/24/pkg/Helper.class", opts)
            .unwrap();
        zip.write_all(&make_system_load_class("pkg/Helper", "init").unwrap())
            .unwrap();
        zip.finish().unwrap();
    }

    // Release 25: resolves v24 overlay + follows Class-Path: dep.jar without cycling infinitely
    let (code, out, err) = run_cli(&["--class-path", mr_jar.to_str().unwrap()]);
    assert_eq!(code, EXIT_OK);
    assert_eq!(err, "");
    assert!(out.contains("dep.jar (ALL-UNNAMED):"));
    assert!(out.contains("pkg.Dep::depNative()void is a native method declaration"));
    assert!(out.contains("mr.jar (ALL-UNNAMED):"));
    assert!(out.contains("java.lang.System::loadLibrary(String)void"));

    // Release 21: base Helper.class (clean), only dep.jar reported
    let (code, out, err) = run_cli(&["--class-path", mr_jar.to_str().unwrap(), "--release=21"]);
    assert_eq!(code, EXIT_OK);
    assert_eq!(err, "");
    assert!(out.contains("dep.jar (ALL-UNNAMED):"));
    assert!(!out.contains("mr.jar (ALL-UNNAMED):"));

    // Automatic module JAR with Automatic-Module-Name manifest
    let auto_jar = root.join("some-lib-1.2.jar");
    {
        let file = File::create(&auto_jar).unwrap();
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        zip.start_file("META-INF/MANIFEST.MF", opts).unwrap();
        zip.write_all(b"Manifest-Version: 1.0\nAutomatic-Module-Name: custom.auto\n")
            .unwrap();
        zip.start_file("pkg/Auto.class", opts).unwrap();
        zip.write_all(&make_native_class("pkg/Auto", "runNative").unwrap())
            .unwrap();
        zip.finish().unwrap();
    }
    let (code, out, err) = run_cli(&[
        "--module-path",
        auto_jar.to_str().unwrap(),
        "--add-modules",
        "custom.auto",
        "--print-native-access",
    ]);
    assert_eq!(code, EXIT_OK);
    assert_eq!(err, "");
    assert_eq!(out, "custom.auto\n");

    // Invalid automatic module JAR with top-level class (unnamed package) -> exit 1
    let bad_auto = root.join("bad-auto.jar");
    {
        let file = File::create(&bad_auto).unwrap();
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        zip.start_file("TopLevel.class", opts).unwrap();
        zip.write_all(&make_native_class("TopLevel", "bad").unwrap())
            .unwrap();
        zip.finish().unwrap();
    }
    let (code, _out, err) = run_cli(&[
        "--module-path",
        bad_auto.to_str().unwrap(),
        "--add-modules",
        "ALL-MODULE-PATH",
    ]);
    assert_eq!(code, EXIT_ERROR);
    assert!(err.contains("unnamed package not allowed in module"));

    // @argfile expansion
    let argfile = root.join("args.txt");
    let escaped = mr_jar.display().to_string().replace('\\', "\\\\");
    fs::write(
        &argfile,
        format!("# jnativescan options\n--class-path\n\"{escaped}\"\n--print-native-access\n"),
    )
    .unwrap();
    let at_arg = format!("@{}", argfile.display());
    let (code, out, err) = run_cli(&[&at_arg]);
    assert_eq!(code, EXIT_OK);
    assert_eq!(err, "");
    assert_eq!(out, "ALL-UNNAMED\n");

    // Missing @argfile -> exit 1
    let (code, _out, err) = run_cli(&["@/definitely/missing/argfile.txt"]);
    assert_eq!(code, EXIT_ERROR);
    assert!(err.starts_with("ERROR:"));
}

struct FailingWriter;

impl Write for FailingWriter {
    fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("simulated write error"))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn cli_reports_error_on_stdout_write_failure() {
    let args = vec!["--version".to_string()];
    let mut stderr = Vec::new();
    let code = run(&args, &mut FailingWriter, &mut stderr);
    assert_eq!(code, EXIT_ERROR);
    assert!(String::from_utf8_lossy(&stderr).contains("simulated write error"));
}

#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::expect_used,
    reason = "integration test helper fails immediately if a subprocess binary cannot spawn"
)]
fn run_bin(binary: &Path, args: &[&str], cwd: Option<&Path>) -> (i32, String, String) {
    let mut cmd = Command::new(binary);
    cmd.args(args);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let output = cmd.output().expect("failed to execute binary");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n"),
        String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n"),
    )
}

#[cfg(not(target_family = "wasm"))]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "compiles Java 25 fixtures and verifies full differential parity against OpenJDK 25 jnativescan"
)]
fn differential_parity_against_openjdk25_jnativescan() {
    let Some(jdk_jnativescan) = ristretto_test_util::jdk::find_openjdk_25_tool("jnativescan")
    else {
        return;
    };
    let Some(jdk_bin) =
        ristretto_test_util::jdk::find_openjdk_25_bin(&["jnativescan", "javac", "jar"])
    else {
        return;
    };
    let jdk_javac = ristretto_test_util::jdk::tool_in_bin(&jdk_bin, "javac");
    let jdk_jar = ristretto_test_util::jdk::tool_in_bin(&jdk_bin, "jar");
    let our_bin = PathBuf::from(env!("CARGO_BIN_EXE_jnativescan"));

    let assert_exact_parity = |label: &str, args: &[&str], cwd: Option<&Path>| {
        let (jdk_code, jdk_out, jdk_err) = run_bin(&jdk_jnativescan, args, cwd);
        let (our_code, our_out, our_err) = run_bin(&our_bin, args, cwd);
        assert_eq!(
            our_code, jdk_code,
            "[{label}] exit code mismatch (ours={our_code}, jdk={jdk_code})\nours stderr:\n{our_err}\njdk stderr:\n{jdk_err}"
        );
        assert_eq!(
            our_out, jdk_out,
            "[{label}] stdout mismatch\n--- OURS ---\n{our_out}--- JDK ---\n{jdk_out}"
        );
        assert_eq!(
            our_err, jdk_err,
            "[{label}] stderr mismatch\n--- OURS ---\n{our_err}--- JDK ---\n{jdk_err}"
        );
    };

    // 1. No args, help flags, and version
    assert_exact_parity("no args", &[], None);
    assert_exact_parity("-?", &["-?"], None);
    assert_exact_parity("-h", &["-h"], None);
    assert_exact_parity("--help", &["--help"], None);
    assert_exact_parity("--help --version", &["--help", "--version"], None);
    {
        let (jdk_code, jdk_out, jdk_err) = run_bin(&jdk_jnativescan, &["--version"], None);
        let (our_code, our_out, our_err) = run_bin(&our_bin, &["--version"], None);
        assert_eq!(our_code, jdk_code);
        assert_eq!(our_err, jdk_err);
        assert!(ristretto_test_util::jdk::is_major_25_version_output(
            &jdk_out
        ));
        assert!(ristretto_test_util::jdk::is_major_25_version_output(
            &our_out
        ));
    }

    // 2. Option validation error parity
    assert_exact_parity("unknown long option", &["--bogus"], None);
    assert_exact_parity("unknown short option", &["-x"], None);
    assert_exact_parity("positional arg", &["foo.jar"], None);
    assert_exact_parity("missing --class-path arg", &["--class-path"], None);
    assert_exact_parity("mp without add-modules", &["--module-path", "/tmp"], None);
    assert_exact_parity("invalid release", &["--release", "abc"], None);
    assert_exact_parity("invalid release trailing zero", &["--release", "8.0"], None);
    assert_exact_parity("unsupported release 7", &["--release", "7"], None);
    assert_exact_parity("unsupported release 26", &["--release", "26"], None);
    assert_exact_parity(
        "empty print-native-access",
        &["--print-native-access"],
        None,
    );
    assert_exact_parity("system module only", &["--add-modules", "java.base"], None);
    assert_exact_parity(
        "nonexistent classpath",
        &["--class-path", "/nonexistent/no-such.jar"],
        None,
    );

    let tmp = create_tempdir().unwrap();
    let root = tmp.path();

    // 3. Compile comprehensive classpath fixtures (default package, named package, inner class,
    //    <init>, <clinit>, arrays, primitives, all 14 restricted methods, lambda vs method ref)
    let cp_src = root.join("cp_src");
    let cp_out = root.join("cp_out");
    fs::create_dir_all(cp_src.join("com/example")).unwrap();
    fs::create_dir_all(&cp_out).unwrap();

    fs::write(
        cp_src.join("RootNative.java"),
        r#"
public class RootNative {
    static {
        System.loadLibrary("rootlib");
    }
    public RootNative() {
        System.load("/tmp/libfoo.so");
    }
    public native int[] compute(String s, int[][] grid, long x);
    public void nothing() {}
}
"#,
    )
    .unwrap();

    fs::write(
        cp_src.join("com/example/AllCases.java"),
        r#"
package com.example;
import java.lang.foreign.*;
import java.lang.invoke.MethodHandle;
import java.nio.file.Path;
import java.util.function.Consumer;

public class AllCases {
    public native void nativeVoid();
    public native String nativeWithArgs(int a, double[] b, Object[][] c);

    public void callAllRestricted(MemorySegment seg, AddressLayout layout, Linker linker,
                                  FunctionDescriptor fd, Arena arena, MethodHandle mh,
                                  ModuleLayer.Controller ctrl, Module mod) {
        System.load("/lib/a.so");
        System.loadLibrary("a");
        System.loadLibrary("a");
        Runtime.getRuntime().load("/lib/b.so");
        Runtime.getRuntime().loadLibrary("b");
        ctrl.enableNativeAccess(mod);
        layout.withTargetLayout(ValueLayout.JAVA_INT);
        linker.downcallHandle(seg, fd);
        linker.downcallHandle(fd);
        linker.upcallStub(mh, fd, arena);
        seg.reinterpret(16);
        seg.reinterpret(arena, s -> {});
        seg.reinterpret(16, arena, s -> {});
        SymbolLookup.libraryLookup("foo", arena);
        SymbolLookup.libraryLookup(Path.of("foo"), arena);
    }

    public void lambdaAndMethodRef() {
        Consumer<String> lam = s -> System.loadLibrary(s);
        Consumer<String> mref = System::loadLibrary;
        lam.accept("x");
        mref.accept("y");
    }

    public static class Inner {
        public native void innerNative();
        public void innerCall() {
            System.loadLibrary("inner");
        }
    }
}
"#,
    )
    .unwrap();

    let javac_status = Command::new(&jdk_javac)
        .args([
            "-d",
            cp_out.to_str().unwrap(),
            cp_src.join("RootNative.java").to_str().unwrap(),
            cp_src.join("com/example/AllCases.java").to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(javac_status.success());

    let cp_str = cp_out.to_str().unwrap();
    assert_exact_parity("cp default (25)", &["--class-path", cp_str], None);
    assert_exact_parity(
        "cp --print-native-access",
        &["--class-path", cp_str, "--print-native-access"],
        None,
    );
    assert_exact_parity(
        "cp --release 25.0.3",
        &["--class-path", cp_str, "--release", "25.0.3"],
        None,
    );
    assert_exact_parity(
        "cp --release 24",
        &["--class-path", cp_str, "--release", "24"],
        None,
    );
    assert_exact_parity(
        "cp --release 23",
        &["--class-path", cp_str, "--release", "23"],
        None,
    );
    assert_exact_parity(
        "cp --release 22",
        &["--class-path", cp_str, "--release", "22"],
        None,
    );
    assert_exact_parity(
        "cp --release 21",
        &["--class-path", cp_str, "--release", "21"],
        None,
    );
    assert_exact_parity(
        "cp --release 8",
        &["--class-path", cp_str, "--release", "8"],
        None,
    );

    // 4. Clean (non-native) directory
    let clean_out = root.join("clean_out");
    fs::create_dir_all(&clean_out).unwrap();
    let clean_java = root.join("Clean.java");
    fs::write(
        &clean_java,
        "public class Clean { public int add(int a, int b) { return a + b; } }\n",
    )
    .unwrap();
    assert!(
        Command::new(&jdk_javac)
            .args([
                "-d",
                clean_out.to_str().unwrap(),
                clean_java.to_str().unwrap()
            ])
            .status()
            .unwrap()
            .success()
    );
    assert_exact_parity(
        "clean dir",
        &["--class-path", clean_out.to_str().unwrap()],
        None,
    );
    assert_exact_parity(
        "clean dir --print-native-access",
        &[
            "--class-path",
            clean_out.to_str().unwrap(),
            "--print-native-access",
        ],
        None,
    );

    // 5. Multi-release JAR + Class-Path manifest attribute
    let mr_base = root.join("mr_base");
    let mr_v24 = root.join("mr_v24");
    let dep_out = root.join("dep_out");
    fs::create_dir_all(&mr_base).unwrap();
    fs::create_dir_all(&mr_v24).unwrap();
    fs::create_dir_all(&dep_out).unwrap();

    let helper_java = root.join("Helper.java");
    fs::write(
        &helper_java,
        "public class Helper { public void run() {} }\n",
    )
    .unwrap();
    assert!(
        Command::new(&jdk_javac)
            .args([
                "--release",
                "17",
                "-d",
                mr_base.to_str().unwrap(),
                helper_java.to_str().unwrap()
            ])
            .status()
            .unwrap()
            .success()
    );

    fs::write(
        &helper_java,
        "public class Helper { public void run() { System.loadLibrary(\"mr24\"); } }\n",
    )
    .unwrap();
    assert!(
        Command::new(&jdk_javac)
            .args([
                "--release",
                "24",
                "-d",
                mr_v24.to_str().unwrap(),
                helper_java.to_str().unwrap()
            ])
            .status()
            .unwrap()
            .success()
    );

    let dep_java = root.join("DepNative.java");
    fs::write(
        &dep_java,
        "public class DepNative { public native void dep(); }\n",
    )
    .unwrap();
    assert!(
        Command::new(&jdk_javac)
            .args(["-d", dep_out.to_str().unwrap(), dep_java.to_str().unwrap()])
            .status()
            .unwrap()
            .success()
    );

    let dep_jar = root.join("dep.jar");
    assert!(
        Command::new(&jdk_jar)
            .args([
                "--create",
                "--file",
                dep_jar.to_str().unwrap(),
                "-C",
                dep_out.to_str().unwrap(),
                "."
            ])
            .status()
            .unwrap()
            .success()
    );

    let mr_manifest = root.join("MR_MANIFEST.MF");
    fs::write(
        &mr_manifest,
        "Manifest-Version: 1.0\nMulti-Release: true\nClass-Path: dep.jar\n",
    )
    .unwrap();
    let mr_jar = root.join("mr.jar");
    assert!(
        Command::new(&jdk_jar)
            .args([
                "--create",
                "--file",
                mr_jar.to_str().unwrap(),
                "--manifest",
                mr_manifest.to_str().unwrap(),
                "-C",
                mr_base.to_str().unwrap(),
                ".",
                "--release",
                "24",
                "-C",
                mr_v24.to_str().unwrap(),
                ".",
            ])
            .status()
            .unwrap()
            .success()
    );

    assert_exact_parity(
        "mr.jar default (25)",
        &["--class-path", mr_jar.to_str().unwrap()],
        None,
    );
    assert_exact_parity(
        "mr.jar --release 21",
        &["--class-path", mr_jar.to_str().unwrap(), "--release", "21"],
        None,
    );

    // 6. Modular JARs (transitive requires) + automatic module + Automatic-Module-Name + exploded module
    let mods = root.join("mods");
    let alpha_src = root.join("mod_a_src");
    let beta_src = root.join("mod_b_src");
    let auto_src = root.join("auto_src");
    let custom_auto_src = root.join("custom_auto_src");
    let alpha_out = root.join("mod_a_out");
    let beta_out = root.join("mod_b_out");
    let auto_out = root.join("auto_out");
    let custom_auto_out = root.join("custom_auto_out");
    for d in [
        &mods,
        &alpha_src.join("pkg/a"),
        &beta_src.join("pkg/b"),
        &auto_src.join("pkg/auto"),
        &custom_auto_src.join("pkg/cauto"),
        &alpha_out,
        &beta_out,
        &auto_out,
        &custom_auto_out,
    ] {
        fs::create_dir_all(d).unwrap();
    }

    fs::write(
        beta_src.join("module-info.java"),
        "module com.modb { exports pkg.b; }\n",
    )
    .unwrap();
    fs::write(
        beta_src.join("pkg/b/ModB.java"),
        "package pkg.b; public class ModB { public native void bNative(); }\n",
    )
    .unwrap();
    assert!(
        Command::new(&jdk_javac)
            .args([
                "-d",
                beta_out.to_str().unwrap(),
                beta_src.join("module-info.java").to_str().unwrap(),
                beta_src.join("pkg/b/ModB.java").to_str().unwrap(),
            ])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new(&jdk_jar)
            .args([
                "--create",
                "--file",
                mods.join("modb.jar").to_str().unwrap(),
                "-C",
                beta_out.to_str().unwrap(),
                ".",
            ])
            .status()
            .unwrap()
            .success()
    );

    fs::write(
        alpha_src.join("module-info.java"),
        "module com.moda { requires com.modb; }\n",
    )
    .unwrap();
    fs::write(
        alpha_src.join("pkg/a/ModA.java"),
        "package pkg.a; public class ModA { public void call() { System.loadLibrary(\"a\"); new pkg.b.ModB().bNative(); } }\n",
    )
    .unwrap();
    assert!(
        Command::new(&jdk_javac)
            .args([
                "--module-path",
                mods.to_str().unwrap(),
                "-d",
                alpha_out.to_str().unwrap(),
                alpha_src.join("module-info.java").to_str().unwrap(),
                alpha_src.join("pkg/a/ModA.java").to_str().unwrap(),
            ])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new(&jdk_jar)
            .args([
                "--create",
                "--file",
                mods.join("moda.jar").to_str().unwrap(),
                "-C",
                alpha_out.to_str().unwrap(),
                ".",
            ])
            .status()
            .unwrap()
            .success()
    );

    fs::write(
        auto_src.join("pkg/auto/AutoNative.java"),
        "package pkg.auto; public class AutoNative { public native void autoOp(); }\n",
    )
    .unwrap();
    assert!(
        Command::new(&jdk_javac)
            .args([
                "-d",
                auto_out.to_str().unwrap(),
                auto_src.join("pkg/auto/AutoNative.java").to_str().unwrap(),
            ])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new(&jdk_jar)
            .args([
                "--create",
                "--file",
                mods.join("auto-dep-1.2.jar").to_str().unwrap(),
                "-C",
                auto_out.to_str().unwrap(),
                ".",
            ])
            .status()
            .unwrap()
            .success()
    );

    fs::write(
        custom_auto_src.join("pkg/cauto/CustomAuto.java"),
        "package pkg.cauto; public class CustomAuto { public native void cautoOp(); }\n",
    )
    .unwrap();
    assert!(
        Command::new(&jdk_javac)
            .args([
                "-d",
                custom_auto_out.to_str().unwrap(),
                custom_auto_src
                    .join("pkg/cauto/CustomAuto.java")
                    .to_str()
                    .unwrap(),
            ])
            .status()
            .unwrap()
            .success()
    );
    let am_mf = root.join("AM_MANIFEST.MF");
    fs::write(
        &am_mf,
        "Manifest-Version: 1.0\nAutomatic-Module-Name: custom.auto.mod\n",
    )
    .unwrap();
    let custom_auto_jar = root.join("aaa-custom-1.0.jar");
    assert!(
        Command::new(&jdk_jar)
            .args([
                "--create",
                "--file",
                custom_auto_jar.to_str().unwrap(),
                "--manifest",
                am_mf.to_str().unwrap(),
                "-C",
                custom_auto_out.to_str().unwrap(),
                ".",
            ])
            .status()
            .unwrap()
            .success()
    );

    let mods_str = mods.to_str().unwrap();
    assert_exact_parity(
        "mp transitive com.moda",
        &["--module-path", mods_str, "--add-modules", "com.moda"],
        None,
    );
    assert_exact_parity(
        "mp transitive com.moda --print-native-access",
        &[
            "--module-path",
            mods_str,
            "--add-modules",
            "com.moda",
            "--print-native-access",
        ],
        None,
    );
    assert_exact_parity(
        "mp ALL-MODULE-PATH",
        &[
            "--module-path",
            mods_str,
            "--add-modules",
            "ALL-MODULE-PATH",
        ],
        None,
    );
    assert_exact_parity(
        "mp ALL-MODULE-PATH --print-native-access",
        &[
            "--module-path",
            mods_str,
            "--add-modules",
            "ALL-MODULE-PATH",
            "--print-native-access",
        ],
        None,
    );
    assert_exact_parity(
        "exploded module dir",
        &[
            "--module-path",
            beta_out.to_str().unwrap(),
            "--add-modules",
            "com.modb",
        ],
        None,
    );
    assert_exact_parity(
        "Automatic-Module-Name jar + cp path ordering",
        &[
            "--class-path",
            cp_str,
            "--module-path",
            custom_auto_jar.to_str().unwrap(),
            "--add-modules",
            "custom.auto.mod",
            "--print-native-access",
        ],
        None,
    );
    assert_exact_parity(
        "relative cp + relative mp",
        &[
            "--class-path",
            "cp_out",
            "--module-path",
            "aaa-custom-1.0.jar",
            "--add-modules",
            "custom.auto.mod",
        ],
        Some(root),
    );

    // 7. @argfile + --option=value parity
    let argfile = root.join("parity.args");
    let escaped_cp = cp_str.replace('\\', "\\\\");
    let escaped_mods = mods_str.replace('\\', "\\\\");
    fs::write(
        &argfile,
        format!(
            "--class-path=\"{escaped_cp}\"\n--module-path=\"{escaped_mods}\"\n--add-modules=com.moda,auto.dep\n--release=25\n"
        ),
    )
    .unwrap();
    let at_arg = format!("@{}", argfile.display());
    assert_exact_parity("@argfile + =value syntax", &[&at_arg], None);
}

#[test]
fn cli_covers_help_write_failure_empty_segments_and_relative_manifest_classpath() {
    // --help write error -> EXIT_ERROR
    let args = vec!["--help".to_string()];
    let mut stderr = Vec::new();
    let code = run(&args, &mut FailingWriter, &mut stderr);
    assert_eq!(code, EXIT_ERROR);
    assert!(String::from_utf8_lossy(&stderr).contains("simulated write error"));

    // Empty segments in --class-path and --add-modules, single `-`, and `--bogus=val`
    let empty_cp = if cfg!(windows) { ";;" } else { "::" };
    let (code, out, err) = run_cli(&["--class-path", empty_cp, "--add-modules", ",java.base,"]);
    assert_eq!(code, EXIT_OK);
    assert_eq!(out, "  <no restricted methods>\n");
    assert_eq!(err, "");

    let (code, _, err) = run_cli(&["-"]);
    assert_eq!(code, EXIT_ERROR);
    assert!(err.contains("positional arguments"));

    let (code, _, err) = run_cli(&["--bogus=val"]);
    assert_eq!(code, EXIT_ERROR);
    assert!(err.contains("bogus is not a recognized option"));

    // Relative JAR with empty parent() and Class-Path manifest entry
    #[cfg(not(target_family = "wasm"))]
    {
        let dir = create_tempdir().unwrap();
        let dep_jar = dir.path().join("dep.jar");
        {
            let file = File::create(&dep_jar).unwrap();
            let mut zip = ZipWriter::new(file);
            let opts = SimpleFileOptions::default();
            zip.start_file("pkg/Dep.class", opts).unwrap();
            zip.write_all(&make_native_class("pkg/Dep", "depNative").unwrap())
                .unwrap();
            zip.finish().unwrap();
        }
        let app_jar = dir.path().join("app.jar");
        {
            let file = File::create(&app_jar).unwrap();
            let mut zip = ZipWriter::new(file);
            let opts = SimpleFileOptions::default();
            zip.start_file("META-INF/MANIFEST.MF", opts).unwrap();
            zip.write_all(b"Manifest-Version: 1.0\nClass-Path: dep.jar\n")
                .unwrap();
            zip.start_file("pkg/App.class", opts).unwrap();
            zip.write_all(&make_clean_class("pkg/App").unwrap())
                .unwrap();
            zip.finish().unwrap();
        }
        let our_bin = PathBuf::from(env!("CARGO_BIN_EXE_jnativescan"));
        let (status, out, err) = run_bin(&our_bin, &["--class-path", "app.jar"], Some(dir.path()));
        assert_eq!(status, 0, "{err}");
        assert!(out.contains("dep.jar (ALL-UNNAMED):"));
    }
}
