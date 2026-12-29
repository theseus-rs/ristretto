//! Integration tests for the `ristretto_serialver` `OpenJDK` 25 compatible CLI and differential
//! parity checks against local `OpenJDK` 25 `serialver` when installed.

use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, JAVA_21};
use ristretto_serialver::cli::{EXIT_ERROR, EXIT_OK, run, run_with_system_home};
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

fn run_cli_no_jdk(args: &[&str]) -> (u8, String, String) {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = run_with_system_home(&owned, None, &mut stdout, &mut stderr);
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

fn sample_serializable_bytes(internal_name: &str) -> ristretto_classfile::Result<Vec<u8>> {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class(internal_name)?;
    let super_class = cp.add_class("java/lang/Object")?;
    let serializable = cp.add_class("java/io/Serializable")?;
    let cf = ClassFile {
        version: JAVA_21,
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: cp,
        this_class,
        super_class,
        interfaces: vec![serializable],
        ..Default::default()
    };
    let mut bytes = Vec::new();
    cf.to_bytes(&mut bytes)?;
    Ok(bytes)
}

fn sample_plain_bytes(internal_name: &str) -> ristretto_classfile::Result<Vec<u8>> {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class(internal_name)?;
    let super_class = cp.add_class("java/lang/Object")?;
    let cf = ClassFile {
        version: JAVA_21,
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: cp,
        this_class,
        super_class,
        ..Default::default()
    };
    let mut bytes = Vec::new();
    cf.to_bytes(&mut bytes)?;
    Ok(bytes)
}

#[test]
fn cli_usage_flags_and_error_messages_match_openjdk_25() {
    // No arguments -> usage on stderr, exit 1
    let (code, out, err) = run_cli_no_jdk(&[]);
    assert_eq!(code, EXIT_ERROR);
    assert_eq!(out, "");
    assert_eq!(
        err,
        "use: serialver [-classpath classpath] [classname...]\n"
    );

    // Invalid flags (including -help, -show, -cp, -version) -> Invalid flag + usage on stderr
    for flag in [
        "-help",
        "--help",
        "-h",
        "-?",
        "-version",
        "--version",
        "-show",
        "-cp",
        "-unknown",
    ] {
        let (code, out, err) = run_cli_no_jdk(&[flag]);
        assert_eq!(code, EXIT_ERROR, "flag {flag}");
        assert_eq!(out, "");
        assert_eq!(
            err,
            format!("Invalid flag {flag}.\nuse: serialver [-classpath classpath] [classname...]\n")
        );
    }

    // Missing -classpath argument
    for args in [&["-classpath"][..], &["-classpath", "-foo", "A"][..]] {
        let (code, out, err) = run_cli_no_jdk(args);
        assert_eq!(code, EXIT_ERROR, "args {args:?}");
        assert_eq!(out, "");
        assert_eq!(
            err,
            "Missing argument for -classpath option\nuse: serialver [-classpath classpath] [classname...]\n"
        );
    }

    // -classpath with no classnames -> usage on stderr, exit 1
    let (code, out, err) = run_cli_no_jdk(&["-classpath", "/tmp"]);
    assert_eq!(code, EXIT_ERROR);
    assert_eq!(out, "");
    assert_eq!(
        err,
        "use: serialver [-classpath classpath] [classname...]\n"
    );

    // Bare `-J` -> launcher error on stderr, exit 1
    let (code, out, err) = run_cli_no_jdk(&["-J", "com.example.A"]);
    assert_eq!(code, EXIT_ERROR);
    assert_eq!(out, "");
    assert_eq!(
        err,
        "Error: The -J option should not be followed by a space.\n"
    );

    // Only `-J-Xmx64m` with no classnames -> usage on stderr, exit 1
    let (code, out, err) = run_cli_no_jdk(&["-J-Xmx64m"]);
    assert_eq!(code, EXIT_ERROR);
    assert_eq!(out, "");
    assert_eq!(
        err,
        "use: serialver [-classpath classpath] [classname...]\n"
    );
}

#[test]
fn cli_directory_jar_wildcard_and_multi_release_classpath() {
    let dir = create_tempdir().unwrap();
    let root = dir.path();

    // 1. Directory classpath with serializable + non-serializable + nested class
    let classes_dir = root.join("classes");
    fs::create_dir_all(classes_dir.join("demo")).unwrap();
    let ser_bytes = sample_serializable_bytes("demo/Widget").unwrap();
    let nested_bytes = sample_serializable_bytes("demo/Outer$Inner").unwrap();
    let plain_bytes = sample_plain_bytes("demo/Plain").unwrap();
    fs::write(classes_dir.join("demo/Widget.class"), &ser_bytes).unwrap();
    fs::write(classes_dir.join("demo/Outer$Inner.class"), &nested_bytes).unwrap();
    fs::write(classes_dir.join("demo/Plain.class"), &plain_bytes).unwrap();

    let cp = classes_dir.to_str().unwrap();
    let expected_widget = ristretto_serialver::serial_version_uid_from_bytes(&ser_bytes).unwrap();
    let expected_inner = ristretto_serialver::serial_version_uid_from_bytes(&nested_bytes).unwrap();

    // Multiple classes: valid + dot-nested + -J passthrough
    let (code, out, err) = run_cli_no_jdk(&[
        "-J-Xmx128m",
        "-classpath",
        cp,
        "demo.Widget",
        "demo.Outer.Inner",
        "-J-Dfoo=bar",
    ]);
    assert_eq!(code, EXIT_OK);
    assert_eq!(err, "");
    assert_eq!(
        out,
        format!(
            "demo.Widget:    private static final long serialVersionUID = {expected_widget}L;\n\
             demo.Outer.Inner:    private static final long serialVersionUID = {expected_inner}L;\n"
        )
    );

    // Mixed valid, non-serializable, and missing classes
    let (code, out, err) = run_cli_no_jdk(&[
        "-classpath",
        cp,
        "demo.Widget",
        "demo.Plain",
        "demo.Missing",
        "demo.Outer$Inner",
    ]);
    assert_eq!(code, EXIT_ERROR);
    assert_eq!(
        out,
        format!(
            "demo.Widget:    private static final long serialVersionUID = {expected_widget}L;\n\
             demo.Outer$Inner:    private static final long serialVersionUID = {expected_inner}L;\n"
        )
    );
    assert_eq!(
        err,
        "Class demo.Plain is not Serializable.\nClass demo.Missing not found.\n"
    );

    // 2. JAR + wildcard classpath
    let jars_dir = root.join("jars");
    fs::create_dir_all(&jars_dir).unwrap();
    let jar_path = jars_dir.join("app.jar");
    {
        let file = File::create(&jar_path).unwrap();
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        zip.start_file("demo/Widget.class", opts).unwrap();
        zip.write_all(&ser_bytes).unwrap();
        zip.finish().unwrap();
    }

    let (code, out, err) =
        run_cli_no_jdk(&["-classpath", jar_path.to_str().unwrap(), "demo.Widget"]);
    assert_eq!(code, EXIT_OK);
    assert_eq!(err, "");
    assert_eq!(
        out,
        format!(
            "demo.Widget:    private static final long serialVersionUID = {expected_widget}L;\n"
        )
    );

    let wildcard_cp = format!("{}/*", jars_dir.display());
    let (code, out, err) = run_cli_no_jdk(&["-classpath", &wildcard_cp, "demo.Widget"]);
    assert_eq!(code, EXIT_OK);
    assert_eq!(err, "");
    assert_eq!(
        out,
        format!(
            "demo.Widget:    private static final long serialVersionUID = {expected_widget}L;\n"
        )
    );

    // 3. Multi-Release JAR prefers versioned entry (v21) over base
    let mr_jar = root.join("mr.jar");
    {
        let file = File::create(&mr_jar).unwrap();
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        zip.start_file("META-INF/MANIFEST.MF", opts).unwrap();
        zip.write_all(b"Manifest-Version: 1.0\nMulti-Release: true\n")
            .unwrap();
        // Base is NOT serializable; v21 IS serializable!
        zip.start_file("demo/MrClass.class", opts).unwrap();
        zip.write_all(&sample_plain_bytes("demo/MrClass").unwrap())
            .unwrap();
        zip.start_file("META-INF/versions/21/demo/MrClass.class", opts)
            .unwrap();
        zip.write_all(&sample_serializable_bytes("demo/MrClass").unwrap())
            .unwrap();
        zip.finish().unwrap();
    }
    let (code, out, err) =
        run_cli_no_jdk(&["-classpath", mr_jar.to_str().unwrap(), "demo.MrClass"]);
    assert_eq!(code, EXIT_OK);
    assert_eq!(err, "");
    assert!(out.starts_with("demo.MrClass:    private static final long serialVersionUID = "));

    // 4. Multiple `-classpath` flags: last wins
    let (code, out, err) = run_cli_no_jdk(&[
        "-classpath",
        "/nonexistent/path",
        "-classpath",
        jar_path.to_str().unwrap(),
        "demo.Widget",
    ]);
    assert_eq!(code, EXIT_OK);
    assert_eq!(err, "");
    assert!(out.contains("demo.Widget:"));

    // 5. Java 8 `jre/lib/rt.jar` system home fallback
    let fake_jdk8 = root.join("jdk8");
    fs::create_dir_all(fake_jdk8.join("jre/lib")).unwrap();
    let rt_jar = fake_jdk8.join("jre/lib/rt.jar");
    {
        let file = File::create(&rt_jar).unwrap();
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        zip.start_file("java/lang/FakeJdkSer.class", opts).unwrap();
        zip.write_all(&sample_serializable_bytes("java/lang/FakeJdkSer").unwrap())
            .unwrap();
        zip.finish().unwrap();
    }
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = run_with_system_home(
        &["java.lang.FakeJdkSer".to_string()],
        Some(&fake_jdk8),
        &mut stdout,
        &mut stderr,
    );
    assert_eq!(code, EXIT_OK);
    assert!(String::from_utf8_lossy(&stderr).is_empty());
    assert!(
        String::from_utf8_lossy(&stdout)
            .starts_with("java.lang.FakeJdkSer:    private static final long serialVersionUID = ")
    );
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
fn cli_reports_error_on_stdout_write_failure() {
    let args = vec!["[I".to_string()];
    let mut stderr = Vec::new();
    let code = run(&args, &mut FailingWriter, &mut stderr);
    assert_eq!(code, EXIT_ERROR);
    assert!(String::from_utf8_lossy(&stderr).contains("simulated write failure"));
}

#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::expect_used,
    reason = "integration test helper fails immediately if a subprocess binary cannot spawn"
)]
fn run_bin(binary: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> (i32, String, String) {
    let mut cmd = Command::new(binary);
    cmd.args(args);
    for &(k, v) in extra_env {
        cmd.env(k, v);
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
    reason = "compiles comprehensive Java 25 serialization fixtures and verifies exact parity against OpenJDK 25 serialver"
)]
fn differential_parity_against_openjdk25_serialver() {
    let Some(jdk_home) = ristretto_test_util::jdk::find_openjdk_25_home(
        &["serialver", "javac", "jar"],
        &["lib/modules"],
    ) else {
        return;
    };
    let jdk_bin = jdk_home.join("bin");
    let jdk_serialver = ristretto_test_util::jdk::tool_in_bin(&jdk_bin, "serialver");
    let jdk_javac = ristretto_test_util::jdk::tool_in_bin(&jdk_bin, "javac");
    let jdk_jar = ristretto_test_util::jdk::tool_in_bin(&jdk_bin, "jar");
    let our_serialver = PathBuf::from(env!("CARGO_BIN_EXE_serialver"));

    let jdk_home_str = jdk_home.to_str().unwrap();
    let java_env = [("JAVA_HOME", jdk_home_str)];

    let tmp = create_tempdir().unwrap();
    let root = tmp.path();
    let src_dir = root.join("src/pkg");
    let classes_dir = root.join("classes");
    fs::create_dir_all(&src_dir).unwrap();
    fs::create_dir_all(&classes_dir).unwrap();

    // Comprehensive Java 25 source exercising every §4.6 edge case
    let edge_java = src_dir.join("EdgeCases.java");
    fs::write(
        &edge_java,
        r#"package pkg;

import java.io.Externalizable;
import java.io.IOException;
import java.io.ObjectInput;
import java.io.ObjectOutput;
import java.io.Serializable;

public class EdgeCases {
    public static class PubStatic implements Serializable {}
    protected static class ProtStatic implements Serializable {}
    private static class PrivStatic implements Serializable {}
    static class PkgStatic implements Serializable {}
    public class NonStaticInner implements Serializable {}

    public interface EmptyIface extends Serializable {}
    public interface OneMethodIface extends Serializable { void m(); }
    public interface OnlyPrivateMethodIface extends Serializable { private void p() {} }
    public interface OnlyClinitIface extends Serializable { Object X = new Object(); }
    protected interface ProtIface extends Serializable {}
    private interface PrivIface extends Serializable {}
    public interface SubIface extends EmptyIface {}
    public static class ViaSuperIface implements SubIface {}

    public enum PlainEnum { A, B }
    public enum BodyEnum {
        A { @Override public String toString() { return "a"; } },
        B
    }
    public enum ExplicitUidEnum {
        X;
        private static final long serialVersionUID = 42L;
    }

    public record SerRecord(int x, String y) implements Serializable {}
    public record SerRecordExplicit(int x) implements Serializable {
        private static final long serialVersionUID = 99L;
    }
    public record NonSerRecord(int x) {}

    public static class ExplicitPriv implements Serializable {
        private static final long serialVersionUID = 42L;
    }
    public static class ExplicitPub implements Serializable {
        public static final long serialVersionUID = -1L;
    }
    public static class ExplicitProt implements Serializable {
        protected static final long serialVersionUID = 0L;
    }
    public static class ExplicitPkg implements Serializable {
        static final long serialVersionUID = 1234567890123456789L;
    }
    public static class ExplicitInt implements Serializable {
        private static final int serialVersionUID = 42;
    }
    public static class ExplicitShort implements Serializable {
        private static final short serialVersionUID = 7;
    }
    public static class ExplicitByte implements Serializable {
        private static final byte serialVersionUID = 3;
    }
    public static class ExplicitChar implements Serializable {
        private static final char serialVersionUID = 'A';
    }
    public static class ExplicitDouble implements Serializable {
        private static final double serialVersionUID = 1.0;
    }
    public static class ExplicitNonFinal implements Serializable {
        private static long serialVersionUID = 42L;
    }
    public static class ExplicitNonStatic implements Serializable {
        private final long serialVersionUID = 42L;
    }
    public static class ExplicitClinit implements Serializable {
        private static final long serialVersionUID = compute();
        private static long compute() { return 777L; }
    }
    public static class ExplicitClinitBoxed implements Serializable {
        private static final long serialVersionUID = Long.valueOf(888L);
    }
    public static class SubOfExplicit extends ExplicitPriv {}

    public static class ExtImpl implements Externalizable {
        public ExtImpl() {}
        public void writeExternal(ObjectOutput out) throws IOException {}
        public void readExternal(ObjectInput in) throws IOException {}
    }

    public static abstract class AbsSer implements Serializable {
        public int pubField;
        protected volatile long protVolField;
        private int privInstField;
        private static int privStatField;
        private transient int privTransField;
        public static int pubStatField;
        public transient int pubTransField;
        static { pubStatField = 1; }
        public AbsSer() {}
        protected AbsSer(int a) {}
        private AbsSer(String s) {}
        public abstract void absMethod();
        public synchronized void syncMethod() {}
        public native void natMethod();
        private void privMethod() {}
    }

    public static class GenericBase<T> implements Serializable {
        public T get(T x) { return x; }
    }
    public static class GenericSub extends GenericBase<String> {
        @Override
        public String get(String x) { return x; }
    }

    public static class UnicodeMembers implements Serializable {
        public int café;
        public String 日本語(int α) { return null; }
        public static Object makeAnon() {
            return new Serializable() {
                int k = 1;
            };
        }
        public static void makeLocal() {
            class LocalSer implements Serializable {
                int m = 2;
            }
            new LocalSer();
        }
    }
}

class PkgPrivateTop implements Serializable {
    int a;
}
"#,
    )
    .unwrap();

    let (rc, _, err) = run_bin(
        &jdk_javac,
        &[
            "-encoding",
            "UTF-8",
            "-d",
            classes_dir.to_str().unwrap(),
            edge_java.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(rc, 0, "javac EdgeCases failed: {err}");

    // Compile a `strictfp` class with `--release 16` so `ACC_STRICT` is actually emitted in bytecode
    let strict_java = src_dir.join("StrictClass.java");
    fs::write(
        &strict_java,
        "package pkg;
import java.io.Serializable;
public strictfp class StrictClass implements Serializable {
    public strictfp double calc(double x) { return x * 2.0; }
}
",
    )
    .unwrap();
    let (rc, _, err) = run_bin(
        &jdk_javac,
        &[
            "--release",
            "16",
            "-d",
            classes_dir.to_str().unwrap(),
            strict_java.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(rc, 0, "javac StrictClass failed: {err}");

    // Package classes into a JAR as well to test JAR and wildcard classpaths
    let jars_dir = root.join("jars");
    fs::create_dir_all(&jars_dir).unwrap();
    let edge_jar = jars_dir.join("edges.jar");
    let (rc, _, err) = run_bin(
        &jdk_jar,
        &[
            "cf",
            edge_jar.to_str().unwrap(),
            "-C",
            classes_dir.to_str().unwrap(),
            ".",
        ],
        &[],
    );
    assert_eq!(rc, 0, "jar failed: {err}");

    let cp_dir = classes_dir.to_str().unwrap();
    let cp_jar = edge_jar.to_str().unwrap();
    let cp_wildcard = format!("{}/*", jars_dir.display());
    let dim_255 = format!("{}I", "[".repeat(255));
    let dim_256 = format!("{}I", "[".repeat(256));

    // Standard JDK classes + array descriptors + CLI errors + custom classes
    let cases: Vec<(&str, Vec<&str>)> = vec![
        // Standard JDK classes (both explicit and computed SUIDs)
        ("java.lang.String", vec!["java.lang.String"]),
        ("java.util.ArrayList", vec!["java.util.ArrayList"]),
        ("java.util.HashMap", vec!["java.util.HashMap"]),
        ("java.io.IOException", vec!["java.io.IOException"]),
        ("java.lang.Object", vec!["java.lang.Object"]),
        ("java.io.Serializable", vec!["java.io.Serializable"]),
        ("java.io.Externalizable", vec!["java.io.Externalizable"]),
        ("java.lang.Enum", vec!["java.lang.Enum"]),
        ("java.lang.Record", vec!["java.lang.Record"]),
        ("java.lang.Thread$State", vec!["java.lang.Thread$State"]),
        ("java.lang.Thread.State", vec!["java.lang.Thread.State"]),
        ("java.lang.Integer", vec!["java.lang.Integer"]),
        ("java.math.BigDecimal", vec!["java.math.BigDecimal"]),
        ("java.util.UUID", vec!["java.util.UUID"]),
        ("java.net.URI", vec!["java.net.URI"]),
        ("java.time.Instant", vec!["java.time.Instant"]),
        ("java.lang.Throwable", vec!["java.lang.Throwable"]),
        ("javax.swing.JButton", vec!["javax.swing.JButton"]),
        (
            "javax.swing.event.ChangeEvent",
            vec!["javax.swing.event.ChangeEvent"],
        ),
        (
            "java.util.logging.LogRecord",
            vec!["java.util.logging.LogRecord"],
        ),
        (
            "javax.xml.namespace.QName",
            vec!["javax.xml.namespace.QName"],
        ),
        ("java.rmi.RemoteException", vec!["java.rmi.RemoteException"]),
        (
            "java.lang.management.ManagementPermission",
            vec!["java.lang.management.ManagementPermission"],
        ),
        (
            "java.sql.Date with -J--add-modules",
            vec!["-J--add-modules=java.sql", "java.sql.Date"],
        ),
        // Arrays & primitives
        ("[I", vec!["[I"]),
        ("[[I", vec!["[[I"]),
        ("[Z", vec!["[Z"]),
        ("[B", vec!["[B"]),
        ("[C", vec!["[C"]),
        ("[S", vec!["[S"]),
        ("[J", vec!["[J"]),
        ("[F", vec!["[F"]),
        ("[D", vec!["[D"]),
        ("[Ljava.lang.String;", vec!["[Ljava.lang.String;"]),
        ("[[Ljava.lang.String;", vec!["[[Ljava.lang.String;"]),
        ("[Ljava.lang.Object;", vec!["[Ljava.lang.Object;"]),
        ("[V", vec!["[V"]),
        (
            "[Ljava.lang.DoesNotExist;",
            vec!["[Ljava.lang.DoesNotExist;"],
        ),
        ("255 dims", vec![&dim_255]),
        ("256 dims", vec![&dim_256]),
        ("primitive int", vec!["int"]),
        ("slash name", vec!["java/lang/String"]),
        ("empty name", vec![""]),
        ("dot name", vec!["."]),
        // CLI flags & error handling
        ("no args", vec![]),
        ("-help", vec!["-help"]),
        ("--help", vec!["--help"]),
        ("-show", vec!["-show"]),
        ("-cp", vec!["-cp", cp_dir, "java.lang.String"]),
        ("-foo", vec!["-foo"]),
        ("-classpath missing", vec!["-classpath"]),
        (
            "-classpath flag",
            vec!["-classpath", "-foo", "java.lang.String"],
        ),
        ("-classpath no classes", vec!["-classpath", cp_dir]),
        ("-J bare", vec!["-J", "java.lang.String"]),
        ("-J passthrough", vec!["-J-Xmx128m", "java.lang.String"]),
        ("trailing -J", vec!["java.lang.String", "-J-Xmx128m"]),
        ("trailing flag as class", vec!["java.lang.String", "-foo"]),
        (
            "mixed batch",
            vec![
                "java.lang.String",
                "java.lang.Object",
                "java.lang.DoesNotExist",
                "java.util.ArrayList",
            ],
        ),
        // Custom classes (directory classpath)
        (
            "PubStatic",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$PubStatic"],
        ),
        (
            "ProtStatic",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$ProtStatic"],
        ),
        (
            "PrivStatic",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$PrivStatic"],
        ),
        (
            "PkgStatic",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$PkgStatic"],
        ),
        (
            "NonStaticInner",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$NonStaticInner"],
        ),
        (
            "PubStatic dot",
            vec!["-classpath", cp_dir, "pkg.EdgeCases.PubStatic"],
        ),
        (
            "EmptyIface",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$EmptyIface"],
        ),
        (
            "OneMethodIface",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$OneMethodIface"],
        ),
        (
            "OnlyPrivateMethodIface",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$OnlyPrivateMethodIface"],
        ),
        (
            "OnlyClinitIface",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$OnlyClinitIface"],
        ),
        (
            "ProtIface",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$ProtIface"],
        ),
        (
            "PrivIface",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$PrivIface"],
        ),
        (
            "ViaSuperIface",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$ViaSuperIface"],
        ),
        (
            "PlainEnum",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$PlainEnum"],
        ),
        (
            "BodyEnum",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$BodyEnum"],
        ),
        (
            "BodyEnum$1",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$BodyEnum$1"],
        ),
        (
            "ExplicitUidEnum",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$ExplicitUidEnum"],
        ),
        (
            "SerRecord",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$SerRecord"],
        ),
        (
            "SerRecordExplicit",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$SerRecordExplicit"],
        ),
        (
            "NonSerRecord",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$NonSerRecord"],
        ),
        (
            "ExplicitPriv",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$ExplicitPriv"],
        ),
        (
            "ExplicitPub",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$ExplicitPub"],
        ),
        (
            "ExplicitProt",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$ExplicitProt"],
        ),
        (
            "ExplicitPkg",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$ExplicitPkg"],
        ),
        (
            "ExplicitInt",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$ExplicitInt"],
        ),
        (
            "ExplicitShort",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$ExplicitShort"],
        ),
        (
            "ExplicitByte",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$ExplicitByte"],
        ),
        (
            "ExplicitChar",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$ExplicitChar"],
        ),
        (
            "ExplicitDouble",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$ExplicitDouble"],
        ),
        (
            "ExplicitNonFinal",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$ExplicitNonFinal"],
        ),
        (
            "ExplicitNonStatic",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$ExplicitNonStatic"],
        ),
        (
            "ExplicitClinit",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$ExplicitClinit"],
        ),
        (
            "ExplicitClinitBoxed",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$ExplicitClinitBoxed"],
        ),
        (
            "SubOfExplicit",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$SubOfExplicit"],
        ),
        (
            "ExtImpl",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$ExtImpl"],
        ),
        ("AbsSer", vec!["-classpath", cp_dir, "pkg.EdgeCases$AbsSer"]),
        (
            "GenericBase",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$GenericBase"],
        ),
        (
            "GenericSub",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$GenericSub"],
        ),
        (
            "UnicodeMembers",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$UnicodeMembers"],
        ),
        (
            "UnicodeMembers$1",
            vec!["-classpath", cp_dir, "pkg.EdgeCases$UnicodeMembers$1"],
        ),
        (
            "UnicodeMembers$1LocalSer",
            vec![
                "-classpath",
                cp_dir,
                "pkg.EdgeCases$UnicodeMembers$1LocalSer",
            ],
        ),
        ("StrictClass", vec!["-classpath", cp_dir, "pkg.StrictClass"]),
        (
            "PkgPrivateTop",
            vec!["-classpath", cp_dir, "pkg.PkgPrivateTop"],
        ),
        (
            "[Lpkg.PkgPrivateTop;",
            vec!["-classpath", cp_dir, "[Lpkg.PkgPrivateTop;"],
        ),
        (
            "[Lpkg.EdgeCases$PubStatic;",
            vec!["-classpath", cp_dir, "[Lpkg.EdgeCases$PubStatic;"],
        ),
        (
            "[Lpkg.EdgeCases.PubStatic;",
            vec!["-classpath", cp_dir, "[Lpkg.EdgeCases.PubStatic;"],
        ),
        (
            "[Lpkg.EdgeCases$ProtStatic;",
            vec!["-classpath", cp_dir, "[Lpkg.EdgeCases$ProtStatic;"],
        ),
        (
            "[Lpkg.EdgeCases$PrivStatic;",
            vec!["-classpath", cp_dir, "[Lpkg.EdgeCases$PrivStatic;"],
        ),
        // JAR and wildcard classpaths
        (
            "JAR lookup",
            vec!["-classpath", cp_jar, "pkg.EdgeCases$AbsSer"],
        ),
        (
            "wildcard JAR lookup",
            vec!["-classpath", &cp_wildcard, "pkg.StrictClass"],
        ),
    ];

    for (label, args) in &cases {
        let (jdk_code, jdk_out, jdk_err) = run_bin(&jdk_serialver, args, &[]);
        let (our_code, our_out, our_err) = run_bin(&our_serialver, args, &java_env);
        assert_eq!(
            jdk_code, our_code,
            "exit code mismatch for `{label}` (jdk_err={jdk_err:?}, our_err={our_err:?})"
        );
        assert_eq!(
            jdk_out, our_out,
            "stdout mismatch for `{label}`:\n--- JDK ---\n{jdk_out}\n--- OURS ---\n{our_out}"
        );
        assert_eq!(
            jdk_err, our_err,
            "stderr mismatch for `{label}`:\n--- JDK ---\n{jdk_err}\n--- OURS ---\n{our_err}"
        );
    }

    // Also verify `CLASSPATH` environment variable parity
    let (jdk_code, jdk_out, jdk_err) = run_bin(
        &jdk_serialver,
        &["pkg.EdgeCases$AbsSer"],
        &[("CLASSPATH", cp_dir)],
    );
    let (our_code, our_out, our_err) = run_bin(
        &our_serialver,
        &["pkg.EdgeCases$AbsSer"],
        &[("JAVA_HOME", jdk_home_str), ("CLASSPATH", cp_dir)],
    );
    assert_eq!(jdk_code, our_code);
    assert_eq!(jdk_out, our_out);
    assert_eq!(jdk_err, our_err);
}

#[test]
fn cli_reports_other_errors_and_jar_miss_fallthrough() {
    let dir = create_tempdir().unwrap();
    let root = dir.path();

    // 1. Corrupt .class file -> Error::ClassFile catch-all branch in cli.rs
    let classes_dir = root.join("classes");
    fs::create_dir_all(classes_dir.join("demo")).unwrap();
    fs::write(classes_dir.join("demo/Corrupt.class"), b"not a valid class").unwrap();

    // 2. Class extending a missing superclass -> Error::MissingSupertype catch-all branch in cli.rs
    let mut orphan_pool = ConstantPool::default();
    let orphan_this = orphan_pool.add_class("demo/Orphan").unwrap();
    let orphan_super = orphan_pool.add_class("demo/MissingBase").unwrap();
    let orphan_class = ClassFile {
        version: JAVA_21,
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: orphan_pool,
        this_class: orphan_this,
        super_class: orphan_super,
        ..Default::default()
    };
    let mut orphan_bytes = Vec::new();
    orphan_class.to_bytes(&mut orphan_bytes).unwrap();
    fs::write(classes_dir.join("demo/Orphan.class"), &orphan_bytes).unwrap();

    let ser_bytes = sample_serializable_bytes("demo/Found").unwrap();
    fs::write(classes_dir.join("demo/Found.class"), &ser_bytes).unwrap();

    // 3. JAR that does NOT contain `demo/Found.class`, followed by `classes_dir` that DOES
    let empty_jar = root.join("other.jar");
    {
        let file = File::create(&empty_jar).unwrap();
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        zip.start_file("demo/Other.class", opts).unwrap();
        zip.write_all(&sample_plain_bytes("demo/Other").unwrap())
            .unwrap();
        zip.finish().unwrap();
    }

    let sep = if cfg!(windows) { ";" } else { ":" };
    let cp = format!("{}{sep}{}", empty_jar.display(), classes_dir.display());
    let (code, out, err) = run_cli_no_jdk(&[
        "-classpath",
        &cp,
        "demo.Found",
        "demo.Corrupt",
        "demo.Orphan",
    ]);
    assert_eq!(code, EXIT_ERROR);
    assert!(out.contains("demo.Found:    private static final long serialVersionUID = "));
    assert!(err.contains("class file error:"));
    assert!(err.contains("not found while resolving hierarchy"));
}

#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::expect_used,
    reason = "integration test helper fails immediately if the binary cannot spawn"
)]
fn run_serialver_with_env(
    args: &[&str],
    remove_env: &[&str],
    set_env: &[(&str, &str)],
) -> (i32, String, String) {
    let our_serialver = PathBuf::from(env!("CARGO_BIN_EXE_serialver"));
    let mut cmd = Command::new(our_serialver);
    cmd.args(args);
    for key in remove_env {
        cmd.env_remove(key);
    }
    for &(k, v) in set_env {
        cmd.env(k, v);
    }
    let output = cmd.output().expect("failed to execute serialver");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n"),
        String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n"),
    )
}

#[cfg(not(target_family = "wasm"))]
fn write_fake_rt_jar(
    rt_jar_path: &Path,
    internal_name: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(parent) = rt_jar_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = File::create(rt_jar_path)?;
    let mut zip = ZipWriter::new(file);
    let opts = SimpleFileOptions::default();
    let entry_name = format!("{internal_name}.class");
    zip.start_file(&entry_name, opts)?;
    zip.write_all(&sample_serializable_bytes(internal_name)?)?;
    zip.finish()?;
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn cli_jdk_auto_discovery_env_and_ristretto_cache_fallbacks() {
    let tmp = create_tempdir().unwrap();
    let root = tmp.path();

    // 1. Invalid JAVA_HOME falls through to RISTRETTO_JDK_25_HOME (using macOS Contents/Home/lib/rt.jar)
    let jdk25_bundle = root.join("jdk25_bundle");
    write_fake_rt_jar(
        &jdk25_bundle.join("Contents/Home/lib/rt.jar"),
        "java/lang/FromJdk25Env",
    )
    .unwrap();
    let (code, out, err) = run_serialver_with_env(
        &["java.lang.FromJdk25Env"],
        &["CLASSPATH"],
        &[
            ("JAVA_HOME", root.join("not_a_jdk").to_str().unwrap()),
            ("RISTRETTO_JDK_25_HOME", jdk25_bundle.to_str().unwrap()),
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.starts_with("java.lang.FromJdk25Env:    "));

    // 2. No JAVA_HOME, no RISTRETTO_JDK_25_HOME, HOME has no `.ristretto` directory
    let empty_home = root.join("empty_home");
    fs::create_dir_all(&empty_home).unwrap();
    let (code, out, err) = run_serialver_with_env(
        &["[I"],
        &["JAVA_HOME", "RISTRETTO_JDK_25_HOME", "CLASSPATH"],
        &[("HOME", empty_home.to_str().unwrap())],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.starts_with("[I:    "));

    // 3. Cached JDK in `.ristretto/<host_platform>/25/lib/rt.jar` wins over `21`
    let host_home = root.join("host_home");
    let host_plat = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "x86_64") => "macos-x64",
        ("macos", _) => "macos-aarch64",
        ("windows", "x86") => "windows-x86",
        ("windows", _) => "windows-x64",
        (_, "aarch64") if cfg!(target_env = "musl") => "alpine-linux-aarch64",
        (_, _) if cfg!(target_env = "musl") => "alpine-linux-x64",
        (_, "aarch64") => "linux-aarch64",
        _ => "linux-x64",
    };
    let host_plat_dir = host_home.join(".ristretto").join(host_plat);
    write_fake_rt_jar(&host_plat_dir.join("21/lib/rt.jar"), "java/lang/FromOld").unwrap();
    write_fake_rt_jar(
        &host_plat_dir.join("25/lib/rt.jar"),
        "java/lang/FromHostCache",
    )
    .unwrap();
    let (code, out, err) = run_serialver_with_env(
        &["java.lang.FromHostCache"],
        &["JAVA_HOME", "RISTRETTO_JDK_25_HOME", "CLASSPATH"],
        &[("HOME", host_home.to_str().unwrap())],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.starts_with("java.lang.FromHostCache:    "));

    // 4. Fallback scanning across non-host platform directories under `.ristretto`
    let fallback_home = root.join("fallback_home");
    let ristretto_dir = fallback_home.join(".ristretto");
    fs::create_dir_all(ristretto_dir.join("empty_plat")).unwrap();
    fs::write(ristretto_dir.join("stray_file.txt"), b"ignored").unwrap();
    write_fake_rt_jar(
        &ristretto_dir.join("plat-a/21/lib/rt.jar"),
        "java/lang/FromPlatA",
    )
    .unwrap();
    write_fake_rt_jar(
        &ristretto_dir.join("plat-b/25.0.2/lib/rt.jar"),
        "java/lang/FromBestFallback",
    )
    .unwrap();
    write_fake_rt_jar(
        &ristretto_dir.join("plat-c/17/lib/rt.jar"),
        "java/lang/FromPlatC",
    )
    .unwrap();
    let (code, out, err) = run_serialver_with_env(
        &["java.lang.FromBestFallback"],
        &["JAVA_HOME", "RISTRETTO_JDK_25_HOME", "CLASSPATH"],
        &[("HOME", fallback_home.to_str().unwrap())],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.starts_with("java.lang.FromBestFallback:    "));
}
