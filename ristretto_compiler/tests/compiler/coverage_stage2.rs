//! Targeted coverage tests for character-set decoding, JNI header generation,
//! pre-nestmate private-member accessors, `-sourcepath` discovery, `--module-path`
//! indexing, multi-round `-proc:only`, and semantic/flow/overload edge cases.

use crate::harness::{openjdk_25_home, shared_classpath};
use ristretto_compiler::classpath::{ClassPathIndex, discover_default_java_home};
use ristretto_compiler::driver::AnnotationProcessorHost;
use ristretto_compiler::encoding::SourceEncoding;
use ristretto_compiler::{
    ColorMode, Compiler, CompilerOptions, DebugInfo, ErrorFormat, LintOptions, ProcMode,
    SourceUnit, SourceVersion, TargetVersion,
};
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

fn compile_with_opts(
    opts: CompilerOptions,
    sources: &[(&str, &str)],
) -> ristretto_compiler::Result<ristretto_compiler::CompileOutput> {
    let Some(cp) = shared_classpath() else {
        return Ok(ristretto_compiler::CompileOutput {
            classes: std::collections::BTreeMap::new(),
            diagnostics: Vec::new(),
            rendered_diagnostics: String::new(),
        });
    };
    let compiler = Compiler::with_classpath(opts, cp);
    let units: Vec<SourceUnit> = sources
        .iter()
        .map(|(p, s)| SourceUnit::new(*p, *s))
        .collect();
    compiler.compile_sources(&units)
}

#[test]
fn encoding_all_charsets_boms_and_error_paths() {
    // UTF-8 valid, BOM, invalid
    let utf8 = SourceEncoding::parse("UTF-8").expect("utf8");
    assert_eq!(utf8, SourceEncoding::parse("utf8").expect("utf8 alias"));
    assert_eq!(
        utf8.decode(b"\xEF\xBB\xBFhello").expect("utf8 bom"),
        "hello"
    );
    let err = utf8.decode(&[b'a', 0xFF]).expect_err("invalid utf8");
    assert_eq!(err.0, 1);
    assert!(err.1.contains("UTF-8"));

    // US-ASCII valid and invalid
    let ascii = SourceEncoding::parse("US-ASCII").expect("ascii");
    assert_eq!(
        ascii,
        SourceEncoding::parse("ISO646-US").expect("ascii alias")
    );
    assert_eq!(ascii.decode(b"class A {}").expect("ascii ok"), "class A {}");
    assert!(ascii.decode(b"ok\x80").is_err());

    // ISO-8859-1 aliases
    let latin1 = SourceEncoding::parse("latin1").expect("latin1");
    assert_eq!(latin1.decode(b"caf\xE9").expect("latin1 ok"), "caf\u{00E9}");

    // Windows-1252 valid mapped & unmapped 0x81
    let cp1252 = SourceEncoding::parse("Cp1252").expect("cp1252");
    assert_eq!(
        cp1252.decode(b"\x80\x99A").expect("cp1252 ok"),
        "\u{20AC}\u{2122}A"
    );
    let err1252 = cp1252.decode(&[b'x', 0x81]).expect_err("cp1252 unmapped");
    assert_eq!(err1252.0, 1);
    assert!(err1252.1.contains("windows-1252"));

    // UTF-16 BOM detection (BE BOM, LE BOM, unmarked BE default)
    let utf16 = SourceEncoding::parse("UTF-16").expect("utf16");
    assert_eq!(
        utf16
            .decode(&[0xFE, 0xFF, 0x00, b'B', 0x00, b'E'])
            .expect("utf16 be bom"),
        "BE"
    );
    assert_eq!(
        utf16
            .decode(&[0xFF, 0xFE, b'L', 0x00, b'E', 0x00])
            .expect("utf16 le bom"),
        "LE"
    );
    assert_eq!(
        utf16
            .decode(&[0x00, b'H', 0x00, b'i'])
            .expect("utf16 no bom"),
        "Hi"
    );

    // UTF-16BE / UTF-16LE trailing byte & unpaired surrogate errors
    let be = SourceEncoding::parse("UTF-16BE").expect("be");
    let le = SourceEncoding::parse("UTF-16LE").expect("le");
    assert_eq!(
        be.decode(&[0xFE, 0xFF, 0x00, b'Z']).expect("be with bom"),
        "Z"
    );
    assert_eq!(le.decode(&[b'Z', 0x00]).expect("le unmarked"), "Z");
    assert!(be.decode(&[0x00, b'A', 0x00]).is_err());
    assert!(le.decode(b"A").is_err());
    // Unpaired high surrogate 0xD800
    assert!(be.decode(&[0xD8, 0x00]).is_err());
    assert!(le.decode(&[0x00, 0xD8]).is_err());

    assert!(SourceEncoding::parse("INVALID-ENC-999").is_err());
}

#[test]
fn jni_header_generation_all_types_constants_overloads_and_mangling() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let src_dir = dir.path().join("src");
    let out_dir = dir.path().join("out");
    let hdr_dir = dir.path().join("headers");
    std::fs::create_dir_all(src_dir.join("pkg_a")).expect("mkdir");

    let native_src = src_dir.join("pkg_a/JniAll.java");
    std::fs::write(
        &native_src,
        "
package pkg_a;
import java.lang.annotation.Native;

public class JniAll<T extends RuntimeException> {
    public static final boolean C_TRUE = true;
    public static final boolean C_FALSE = false;
    public static final byte C_BYTE = 7;
    public static final short C_SHORT = 12;
    public static final char C_CHAR = 'A';
    public static final int C_INT = 99;
    public static final int C_INT_MIN = -2147483648;
    public static final long C_LONG = 123456789L;
    public static final long C_LONG_MIN = -9223372036854775808L;
    public static final float C_FLOAT = 1.5f;
    public static final double C_DOUBLE = 2.5;
    public static final String C_STR = \"ignored\";

    public static native void allPrims(
        boolean z, byte b, char c, short s, int i, long j, float f, double d
    );
    public native Object allArrays(
        boolean[] za, byte[] ba, char[] ca, short[] sa,
        int[] ia, long[] ja, float[] fa, double[] da,
        String[] stra, String s, Class<?> cls, Throwable t, RuntimeException re, T tv
    );
    public native int over_load(int x);
    public native String over_load(String s, int[] arr);
    public native void caf\\u00e9();
    public int nonNative() { return 1; }

    public static class ConstOnly {
        @Native
        public static final int TAG = 7;
    }

    public static class PlainSkipped {
        public static final int NOT_NATIVE = 9;
    }
}
",
    )
    .expect("write JniAll.java");

    let compiler = Compiler::new(CompilerOptions {
        java_home: Some(jdk_home.clone()),
        output_dir: Some(out_dir),
        header_output_dir: Some(hdr_dir.clone()),
        source_files: vec![native_src],
        ..CompilerOptions::default()
    })
    .expect("compiler");
    let _ = compiler.compile_files().expect("compile JniAll");

    let h_main = std::fs::read_to_string(hdr_dir.join("pkg_a_JniAll.h")).expect("read main header");
    assert!(h_main.contains("#define pkg_a_JniAll_C_TRUE 1L"));
    assert!(h_main.contains("#define pkg_a_JniAll_C_FALSE 0L"));
    assert!(h_main.contains("(-2147483647L - 1)"));
    assert!(h_main.contains("(-9223372036854775807LL - 1)"));
    assert!(h_main.contains("jbooleanArray"));
    assert!(h_main.contains("jdoubleArray"));
    assert!(h_main.contains("jobjectArray"));
    assert!(h_main.contains("jstring"));
    assert!(h_main.contains("jclass"));
    assert!(h_main.contains("jthrowable"));
    assert!(h_main.contains("Java_pkg_1a_JniAll_over_1load__I"));
    assert!(h_main.contains("Java_pkg_1a_JniAll_over_1load__Ljava_lang_String_2_3I"));
    assert!(h_main.contains("_000e9"));

    let h_const =
        std::fs::read_to_string(hdr_dir.join("pkg_a_JniAll_ConstOnly.h")).expect("const header");
    assert!(h_const.contains("#define pkg_a_JniAll_ConstOnly_TAG 7L"));
    assert!(!hdr_dir.join("pkg_a_JniAll_PlainSkipped.h").exists());
}

#[test]
fn pre_nestmate_private_accessors_complete_ast_and_method_refs() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let src = r#"
import java.io.Closeable;
import java.util.function.*;

public class PreNestAll {
    private static int sInt = 1;
    private static long sLong = 2L;
    private static float sFloat = 3.0f;
    private static double sDouble = 4.0;
    private static String sStr = "s";

    private int iInt = 5;
    private long iLong = 6L;
    private float iFloat = 7.0f;
    private double iDouble = 8.0;
    private String iStr = "i";

    private PreNestAll() {}
    private PreNestAll(int a, long b, float c, double d, String e) {
        this.iInt = a;
        this.iLong = b;
        this.iFloat = c;
        this.iDouble = d;
        this.iStr = e;
    }

    private static int pStaticInt(int a, long b, float c, double d, String e) {
        return a + (int) b + (int) c + (int) d + e.length();
    }
    private static long pStaticLong(long a, long b) { return a + b; }
    private static float pStaticFloat(float a, float b) { return a + b; }
    private static double pStaticDouble(double a, double b) { return a + b; }
    private static String pStaticStr(String a) { return a; }
    private static void pStaticVoid(int x) {}

    private int pInstInt(int a, long b, float c, double d, String e) {
        return iInt + a + (int) b + (int) c + (int) d + e.length();
    }
    private String pInstStr(String x) { return iStr + x; }

    interface PrivIface {
        private static int ifacePrivStatic(int x) { return x + 1; }
        private int ifacePrivInst(int x) { return x + 2; }
        default int callFromInner(int x) {
            IntUnaryOperator sref = PrivIface::ifacePrivStatic;
            IntUnaryOperator iref = this::ifacePrivInst;
            BiFunction<PrivIface, Integer, Integer> uref = PrivIface::ifacePrivInst;
            Runnable r = new Runnable() {
                @Override
                public void run() {
                    int a = ifacePrivStatic(x);
                    int b = ifacePrivInst(a);
                    IntUnaryOperator f1 = PrivIface::ifacePrivStatic;
                    IntUnaryOperator f2 = PrivIface.this::ifacePrivInst;
                    BiFunction<PrivIface, Integer, Integer> f3 = PrivIface::ifacePrivInst;
                    int c = f1.applyAsInt(b) + f2.applyAsInt(b) + f3.apply(PrivIface.this, b);
                    if (c < 0) throw new RuntimeException();
                }
            };
            r.run();
            return sref.applyAsInt(x) + iref.applyAsInt(x) + uref.apply(this, x);
        }
    }

    static class SubImplicit extends PreNestAll {
        SubImplicit() {}
    }

    static class SubExplicit extends PreNestAll {
        SubExplicit(int x) {
            super(x, 2L, 3.0f, 4.0, "ok");
        }
    }

    class Inner {
        int exerciseAll(int n, Closeable res) throws Exception {
            // Private field gets, sets, compound assigns, inc/dec
            sInt = sInt + 1;
            sInt += 2;
            sInt++;
            ++sInt;
            sLong += 1L;
            sFloat += 1.0f;
            sDouble += 1.0;
            sStr = sStr + "!";

            iInt = iInt + 1;
            iInt += 2;
            iInt--;
            --iInt;
            iLong += 1L;
            iFloat += 1.0f;
            iDouble += 1.0;
            iStr = iStr + "?";

            // Private methods & constructors
            int total = pStaticInt(1, 2L, 3.0f, 4.0, "a");
            total += (int) pStaticLong(1L, 2L);
            total += (int) pStaticFloat(1.0f, 2.0f);
            total += (int) pStaticDouble(1.0, 2.0);
            total += pStaticStr("x").length();
            pStaticVoid(total);
            total += pInstInt(1, 2L, 3.0f, 4.0, "b");
            total += pInstStr("y").length();

            PreNestAll made0 = new PreNestAll();
            PreNestAll made5 = new PreNestAll(1, 2L, 3.0f, 4.0, "z");
            total += made0.iInt + made5.iInt;

            // Private method references (static, bound, unbound, constructor factory)
            Function<String, String> refStatic = PreNestAll::pStaticStr;
            Function<String, String> refBound = PreNestAll.this::pInstStr;
            BiFunction<PreNestAll, String, String> refUnbound = PreNestAll::pInstStr;
            Supplier<PreNestAll> refCtor = PreNestAll::new;
            total += refStatic.apply("a").length()
                + refBound.apply("b").length()
                + refUnbound.apply(refCtor.get(), "c").length();

            // Control-flow statements exercising walk_stmt & walk_switch & walk_expr
            if (n > 0) {
                total += sInt;
            } else {
                total += iInt;
            }
            int w = 0;
            while (w < 1) { w++; total += sInt; }
            do { w--; total += iInt; } while (w > 0);
            for (int k = sInt; k < sInt + 1; k += 1) { total += k; }
            int f2 = 0;
            for (f2 = iInt; f2 < iInt; f2++) { total += f2; }
            for (int elem : new int[] { sInt, iInt }) { total += elem; }

            lbl:
            switch (n) {
                case 1:
                    total += sInt;
                    break lbl;
                default:
                    total += iInt;
                    break;
            }

            synchronized (this) {
                total += sInt;
            }
            try (Closeable c1 = res; res) {
                total += sInt;
                if (n == -99) throw new IllegalStateException(sStr);
            } catch (IllegalStateException ex) {
                total += iInt;
            } finally {
                total += sInt;
            }
            assert sInt >= 0 : iStr;

            // Local class + anonymous class + lambdas
            class LocalAccess {
                int get() { return sInt + iInt + pStaticInt(1, 2L, 3.0f, 4.0, sStr); }
            }
            IntSupplier lamExpr = () -> sInt + iInt;
            IntSupplier lamBlock = () -> { return (int) ((long) (sInt > 0 ? sInt : iInt)); };
            Object obj = made0;
            if (obj instanceof PreNestAll) {
                total += ((PreNestAll) obj).iInt;
            }
            total += new LocalAccess().get() + lamExpr.getAsInt() + lamBlock.getAsInt();
            return total;
        }
    }
}
"#;

    let out = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            source_version: SourceVersion::Java9,
            target_version: TargetVersion(SourceVersion::Java9),
            verify_bytecode: true,
            debug_info: DebugInfo::all(),
            ..CompilerOptions::default()
        },
        &[("PreNestAll.java", src)],
    )
    .expect("compile Java 9 pre-nestmate accessors");
    assert!(out.classes.contains_key("PreNestAll"));
    assert!(out.classes.contains_key("PreNestAll$Inner"));
    assert!(out.classes.contains_key("PreNestAll$$AccessTag"));
}

#[test]
fn sourcepath_exhaustive_ast_discovery_options_and_fast_exit() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let sp = dir.path().join("sp");
    let out_dir = dir.path().join("out");
    let hdr_dir = dir.path().join("hdr");
    std::fs::create_dir_all(sp.join("dep/sub")).expect("mkdir dep/sub");
    std::fs::create_dir_all(sp.join("wild")).expect("mkdir wild");

    // Helper types on -sourcepath referenced through every AST node kind
    std::fs::write(
        sp.join("dep/Base.java"),
        "package dep; public sealed class Base permits dep.Sub { public static int K = 1; }\n",
    )
    .expect("write Base");
    std::fs::write(
        sp.join("dep/Sub.java"),
        "package dep; public final class Sub extends Base {}\n",
    )
    .expect("write Sub");
    std::fs::write(
        sp.join("dep/Iface.java"),
        "package dep; public interface Iface { int v(); }\n",
    )
    .expect("write Iface");
    std::fs::write(
        sp.join("dep/Util.java"),
        "package dep; public class Util { public static final int VAL = 42; public static int id(int x) { return x; } }\n",
    )
    .expect("write Util");
    std::fs::write(
        sp.join("dep/Rec.java"),
        "package dep; public record Rec(int a, String b) {}\n",
    )
    .expect("write Rec");
    std::fs::write(
        sp.join("dep/MyEnum.java"),
        "package dep; public enum MyEnum implements Iface { ONE(1) { public int v() { return 1; } }; MyEnum(int x) {} public int v() { return 0; } }\n",
    )
    .expect("write MyEnum");
    std::fs::write(
        sp.join("dep/MyAnn.java"),
        "package dep; public @interface MyAnn { String value() default \"\"; }\n",
    )
    .expect("write MyAnn");
    std::fs::write(
        sp.join("dep/sub/Deep.java"),
        "package dep.sub; public class Deep { public static final int D = 9; }\n",
    )
    .expect("write Deep");
    std::fs::write(
        sp.join("wild/WildType.java"),
        "package wild; public class WildType { public int w = 3; }\n",
    )
    .expect("write WildType");
    std::fs::write(
        sp.join("RootHelper.java"),
        "public class RootHelper { public static int R = 7; }\n",
    )
    .expect("write RootHelper");

    // Main source file referencing all sourcepath types across declarations, statements, expressions, patterns
    let main_file = dir.path().join("App.java");
    std::fs::write(
        &main_file,
        "
import dep.Base;
import dep.Rec;
import dep.MyEnum;
import dep.MyAnn;
import static dep.Util.VAL;
import static dep.Util.*;
import wild.*;

@MyAnn(\"top\")
public class App<T extends Base & java.io.Serializable> {
    WildType wt = new WildType();
    Rec[] arr = new Rec[] { new Rec(VAL, \"x\") };

    public static native int nat(int x);

    public int run(Object obj, java.util.List<? extends Base> list, java.io.Closeable cl) throws Exception {
        int sum = id(dep.sub.Deep.D) + RootHelper.R + MyEnum.ONE.v() + wt.w + arr.length;
        if (obj instanceof Rec(int a, String b)) {
            sum += a + b.length();
        } else if (obj instanceof WildType) {
            sum += ((WildType) obj).w;
        }
        int i = 0;
        while (i < 1) { i++; }
        do { i--; } while (i > 0);
        for (int k = 0; k < 1; k++) { sum += k; }
        int j = 0;
        for (j = 0; j < 1; j++) { sum += j; }
        for (Base b : list) { sum += b.hashCode(); }
        synchronized (this) { sum += 1; }
        try (java.io.Closeable c = cl; cl) {
            sum += (obj != null ? 1 : 0);
        } catch (IllegalArgumentException | IllegalStateException e) {
            sum += 2;
        } finally {
            sum += 3;
        }
        sum += switch (obj) {
            case Rec(int x, String s) when x > 0 -> x + s.length();
            case null -> 0;
            default -> { yield 1; }
        };
        assert sum >= 0 : dep.Sub.class.getName();
        lbl: {
            if (sum < 0) break lbl;
        }
        java.util.function.Supplier<Rec> s1 = () -> new Rec(1, \"a\");
        java.util.function.IntSupplier s2 = () -> { return arr[0].a(); };
        return sum + s1.get().a() + s2.getAsInt();
    }
}
",
    )
    .expect("write App.java");

    // 1. Compile with -implicit:none + -Xprefer:source + -h via fast_exit
    let compiler = Compiler::new(CompilerOptions {
        java_home: Some(jdk_home.clone()),
        output_dir: Some(out_dir.clone()),
        header_output_dir: Some(hdr_dir.clone()),
        source_path: vec![sp],
        implicit_class_generation: false,
        prefer_source: true,
        source_files: vec![main_file],
        ..CompilerOptions::default()
    })
    .expect("compiler");
    let _ = compiler
        .compile_files_fast_exit()
        .expect("compile_files_fast_exit with sourcepath");
    assert!(out_dir.join("App.class").is_file());
    // `-implicit:none` suppresses writing implicitly-loaded sourcepath `.class` files
    assert!(!out_dir.join("dep/Base.class").exists());
    assert!(hdr_dir.join("App.h").is_file());

    // 2. Sourcepath file with invalid UTF-8 encoding triggers sourcepath decode error path
    let bad_sp = dir.path().join("bad_sp");
    std::fs::create_dir_all(&bad_sp).expect("mkdir bad_sp");
    std::fs::write(
        bad_sp.join("BadEnc.java"),
        b"public class BadEnc { // \xFF }\n",
    )
    .expect("write BadEnc");
    let use_bad = dir.path().join("UseBad.java");
    std::fs::write(&use_bad, "public class UseBad { BadEnc x; }\n").expect("write UseBad");
    let bad_comp = Compiler::new(CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_path: vec![bad_sp],
        source_files: vec![use_bad],
        ..CompilerOptions::default()
    })
    .expect("bad_comp");
    assert!(bad_comp.compile_files().is_err());

    // 3. Direct source file with invalid UTF-8 triggers driver read_lex_and_parse_paths decode error
    let direct_bad = dir.path().join("DirectBad.java");
    std::fs::write(&direct_bad, b"public class DirectBad { // \xFF }\n").expect("write DirectBad");
    let direct_comp = Compiler::new(CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_files: vec![direct_bad],
        ..CompilerOptions::default()
    })
    .expect("direct_comp");
    assert!(direct_comp.compile_files().is_err());
}

#[test]
fn classpath_module_path_jars_jmods_and_discovery() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");

    // Compile a named module (`mod.a`) into `mp/mod_a_dir` and also pack it into `mp/mod-a.jar`
    let mod_a_dir = dir.path().join("mp/mod_a_dir");
    let mod_a_src = dir.path().join("mod_a_src");
    std::fs::create_dir_all(mod_a_src.join("moda")).expect("mkdir moda");
    std::fs::write(
        mod_a_src.join("module-info.java"),
        "module mod.a { exports moda; }\n",
    )
    .expect("write mod.a module-info");
    std::fs::write(
        mod_a_src.join("moda/Api.java"),
        "package moda; public class Api { public static int v() { return 1; } }\n",
    )
    .expect("write Api");
    let _ = Compiler::new(CompilerOptions {
        java_home: Some(jdk_home.clone()),
        output_dir: Some(mod_a_dir.clone()),
        source_files: vec![
            mod_a_src.join("module-info.java"),
            mod_a_src.join("moda/Api.java"),
        ],
        ..CompilerOptions::default()
    })
    .expect("build mod.a")
    .compile_files()
    .expect("compile mod.a");

    // Pack a JAR with module-info.class and an automatic-module JAR (`auto-util-1.2.jar`) without module-info
    let mod_jar = dir.path().join("mp/named-mod.jar");
    {
        let f = std::fs::File::create(&mod_jar).expect("create named-mod.jar");
        let mut z = zip::ZipWriter::new(f);
        let zopts = zip::write::SimpleFileOptions::default();
        z.start_file("module-info.class", zopts)
            .expect("start mod-info");
        z.write_all(&std::fs::read(mod_a_dir.join("module-info.class")).expect("read mod-info"))
            .expect("write mod-info");
        z.start_file("moda/Api.class", zopts).expect("start Api");
        z.write_all(&std::fs::read(mod_a_dir.join("moda/Api.class")).expect("read Api"))
            .expect("write Api");
        z.finish().expect("finish named-mod.jar");
    }
    let auto_jar = dir.path().join("mp/auto-util-1.2.jar");
    {
        let f = std::fs::File::create(&auto_jar).expect("create auto-util.jar");
        let mut z = zip::ZipWriter::new(f);
        let zopts = zip::write::SimpleFileOptions::default();
        z.start_file("moda/Api.class", zopts).expect("start Api");
        z.write_all(&std::fs::read(mod_a_dir.join("moda/Api.class")).expect("read Api"))
            .expect("write Api");
        z.finish().expect("finish auto-util.jar");
    }

    let mut mp_entries = vec![dir.path().join("mp"), mod_a_dir, mod_jar, auto_jar];
    let sql_jmod = jdk_home.join("jmods/java.sql.jmod");
    if sql_jmod.is_file() {
        mp_entries.push(sql_jmod);
    }

    let cp_idx = ClassPathIndex::from_options(&CompilerOptions {
        java_home: Some(jdk_home.clone()),
        module_path: mp_entries,
        ..CompilerOptions::default()
    })
    .expect("ClassPathIndex from module_path");
    assert!(cp_idx.has_package("java/lang"));
    assert!(cp_idx.has_package("java/util"));
    assert!(cp_idx.has_package("moda"));
    assert!(!cp_idx.has_package("no/such/pkg"));
    assert!(cp_idx.load_module_info("mod.a").is_some());
    assert!(cp_idx.has_class("moda/Api"));

    // Exercise default JDK discovery
    let _ = discover_default_java_home();
}

#[derive(Debug)]
struct TwoRoundHost {
    calls: AtomicUsize,
}

impl AnnotationProcessorHost for TwoRoundHost {
    fn process_round(
        &self,
        _units: &[ristretto_compiler::ast::CompilationUnit],
        _options: &CompilerOptions,
    ) -> ristretto_compiler::Result<Vec<SourceUnit>> {
        let round = self.calls.fetch_add(1, Ordering::SeqCst);
        if round == 0 {
            Ok(vec![SourceUnit::new(
                "Generated.java",
                "public class Generated { public static int G = 1; }\n",
            )])
        } else {
            Ok(Vec::new())
        }
    }
}

#[test]
fn driver_proc_only_multi_round_paths_sources_and_fast_exit() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let src_file = dir.path().join("Seed.java");
    std::fs::write(&src_file, "public class Seed {}\n").expect("write Seed");

    // 1. compile_sources with -proc:only multi-round
    let host1 = Arc::new(TwoRoundHost {
        calls: AtomicUsize::new(0),
    });
    let comp1 = Compiler::new(CompilerOptions {
        java_home: Some(jdk_home.clone()),
        proc_mode: ProcMode::Only,
        ..CompilerOptions::default()
    })
    .expect("comp1")
    .with_annotation_host(host1.clone());
    let out1 = comp1
        .compile_sources(&[SourceUnit::new("Seed.java", "public class Seed {}\n")])
        .expect("proc:only compile_sources");
    assert!(out1.classes.is_empty());
    assert_eq!(host1.calls.load(Ordering::SeqCst), 2);

    // 2. compile_paths with -proc:only multi-round
    let host2 = Arc::new(TwoRoundHost {
        calls: AtomicUsize::new(0),
    });
    let comp2 = Compiler::new(CompilerOptions {
        java_home: Some(jdk_home.clone()),
        proc_mode: ProcMode::Only,
        source_files: vec![src_file.clone()],
        ..CompilerOptions::default()
    })
    .expect("comp2")
    .with_annotation_host(host2.clone());
    let out2 = comp2.compile_files().expect("proc:only compile_files");
    assert!(out2.classes.is_empty());
    assert_eq!(host2.calls.load(Ordering::SeqCst), 2);

    // 3. compile_files_fast_exit with -proc:only multi-round
    let host3 = Arc::new(TwoRoundHost {
        calls: AtomicUsize::new(0),
    });
    let comp3 = Compiler::new(CompilerOptions {
        java_home: Some(jdk_home.clone()),
        proc_mode: ProcMode::Only,
        source_files: vec![src_file],
        ..CompilerOptions::default()
    })
    .expect("comp3")
    .with_annotation_host(host3.clone());
    let _ = comp3
        .compile_files_fast_exit()
        .expect("proc:only compile_files_fast_exit");
    assert_eq!(host3.calls.load(Ordering::SeqCst), 2);
}

#[test]
fn sema_record_matrix_overloads_lint_lambda_throws_imports_and_flow() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };

    // 1. Exhaustive record-pattern matrix (sealed components + nested record + unnamed wildcard)
    let matrix_src = "
public class MatrixSwitch {
    sealed interface S permits A, B {}
    record A(int x) implements S {}
    record B(String s) implements S {}
    record Pair(S first, S second) {}
    record Outer(Pair p, S third) {}

    static int evalPair(Pair p) {
        return switch (p) {
            case Pair(A a, A b) -> a.x() + b.x();
            case Pair(A a, B b) -> a.x() + b.s().length();
            case Pair(B a, S _) -> a.s().length();
        };
    }

    static int evalOuter(Outer o) {
        return switch (o) {
            case Outer(Pair(A a, S _), A c) -> a.x() + c.x();
            case Outer(Pair(A a, S _), B c) -> a.x() + c.s().length();
            case Outer(Pair(B a, S _), S _) -> a.s().length();
        };
    }
}
";
    let out = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            verify_bytecode: true,
            ..CompilerOptions::default()
        },
        &[("MatrixSwitch.java", matrix_src)],
    )
    .expect("compile MatrixSwitch");
    assert!(out.classes.contains_key("MatrixSwitch"));

    // 2. Multiple-inheritance overload tie-breaking, intersecting throws, TWR intersection/typevar,
    //    lambda checked-exception body walker, labeled breaks, and -Xlint:all warnings
    let rich_src = r#"
import java.io.*;
import java.util.*;

@SuppressWarnings("all")
public class SemaRich<T extends AutoCloseable & Closeable> {
    interface I1 { Object m(String s); }
    interface I2 { String m(String s); }
    interface IBoth extends I1, I2 {}

    interface D1 { default String d(int x) { return "d"; } }
    static class BaseD { public String d(int x) { return "c"; } }
    static class SubD extends BaseD implements D1 {}

    interface ThrowsA { void run() throws IOException; }
    interface ThrowsB { void run() throws FileNotFoundException; }
    interface ThrowsBoth extends ThrowsA, ThrowsB {}

    static class GenThrows<E extends Exception> {
        <F extends Exception> void go(E e, F f) throws E, F {}
    }

    static void callBoth(IBoth b, SubD sd, GenThrows<IOException> gt) throws Exception {
        String s = b.m("hi");
        String d = sd.d(1);
        gt.go(new IOException(), new FileNotFoundException());
        ThrowsBoth tb = () -> {
            if (s.isEmpty()) throw new FileNotFoundException();
        };
        tb.run();
        if (d == null) throw new IOException();
    }

    // Lambda checked-exception body walker across all statement & expression variants
    static void lambdaThrowsWalker(int n, Object lock, Closeable res) throws IOException {
        ThrowsA block = () -> {
            int acc = 0;
            synchronized (lock) { acc += 1; }
            if (n == 1) {
                throw new IOException("if");
            } else if (n == 2) {
                acc += 2;
            }
            while (acc < 0) { acc++; }
            do { acc++; } while (acc < 0);
            for (int i = 0; i < 1; i++) { acc += i; }
            int j = 0;
            for (j = 0; j < 1; j++) { acc += j; }
            for (int v : new int[] { 1, 2 }) { acc += v; }
            lbl: { if (acc < 0) break lbl; }
            try (Closeable c = res; res) {
                if (n == 3) throw new FileNotFoundException();
            } catch (FileNotFoundException e) {
                acc += 3;
            } finally {
                acc += 4;
            }
            switch (n) {
                case 10 -> throw new IOException("sw-throw");
                case 11 -> { acc += 5; }
                case 12 -> acc = acc + 6;
                default -> {}
            }
            switch (n) {
                case 1: acc += 1; break;
                default: break;
            }
            assert acc >= 0 : "ok";
        };
        block.run();
    }

    // Try-with-resources with TypeVar & Intersection close() throws + labeled breaks
    void twrAndBreaks(T resource, int k, Object lock) throws IOException {
        try (T r = resource) {
            outer:
            while (true) {
                synchronized (lock) {
                    try {
                        switch (k) {
                            case 1: break outer;
                            case 2: { break outer; }
                            default: break;
                        }
                    } catch (RuntimeException e) {
                        break outer;
                    } finally {
                        if (k == 99) break outer;
                    }
                }
                break;
            }
        }
    }

    // Unchecked casts & raw conversions under -Xlint:all
    @SuppressWarnings("unchecked")
    <U> List<String> lintCases(Object o, List rawList) {
        List<String> a = (List<String>) o;
        U u = (U) o;
        List<String>[] arr = (List<String>[]) o;
        List<?> wild = (List<?>) o;
        List<String> fromRaw = rawList;
        return a != null && u != null && arr != null && wild != null ? fromRaw : a;
    }
}
"#;
    let out_rich = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            lint: LintOptions {
                all: true,
                ..LintOptions::default()
            },
            verify_bytecode: true,
            ..CompilerOptions::default()
        },
        &[("SemaRich.java", rich_src)],
    )
    .expect("compile SemaRich");
    assert!(out_rich.classes.contains_key("SemaRich"));

    // 3. Unchecked lint warnings without @SuppressWarnings (hits is_unchecked_cast_target & is_unchecked_raw_conversion)
    let lint_warn_src = "
import java.util.*;
public class LintWarns<U> {
    void check(Object o) {
        List<String> a = (List<String>) o;
        U u = (U) o;
        List<String>[] arr = (List<String>[]) o;
        List<?> wild = (List<?>) o;
        List<String> b = new ArrayList();
        if (a == null && u == null && arr == null && wild == null && b == null) {}
    }
}
";
    let out_warn = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            lint: LintOptions {
                all: true,
                ..LintOptions::default()
            },
            ..CompilerOptions::default()
        },
        &[("LintWarns.java", lint_warn_src)],
    )
    .expect("compile LintWarns");
    assert_ne!(
        out_warn.diagnostics,
        [] as [ristretto_compiler::Diagnostic; 0]
    );

    // 4. Negative checks: ambiguous method ref, primitive wildcard bounds, import errors,
    //    default ctor unreported exception & blank final uninitialized
    let neg_mref = "
import java.util.function.Function;
public class AmbRef {
    interface I1 {}
    interface I2 {}
    static class Sub implements I1, I2 {}
    static int f(I1 a) { return 1; }
    static int f(I2 b) { return 2; }
    Function<Sub, Integer> ref = AmbRef::f;
}
";
    assert!(
        compile_with_opts(
            CompilerOptions {
                java_home: Some(jdk_home.clone()),
                error_format: ErrorFormat::Classic,
                color_mode: ColorMode::Never,
                ..CompilerOptions::default()
            },
            &[("AmbRef.java", neg_mref)],
        )
        .is_err()
    );

    let neg_wild_and_imports = "
import pkg.Sub.NoSuchNested;
import java.util.NoSuchClass;
import no.such.pkg.Thing;
import no.such.pkg.*;
import static java.util.NoSuchClass.X;
import static no.such.pkg.Thing.Y;

public class BadImportsAndWilds {
    java.util.List<? extends int> a;
    java.util.List<? super int> b;
}
";
    let helper_pkg = "package pkg; public class Base { public static class InheritedNested { public static final int VAL = 1; } }\n";
    let helper_sub = "package pkg; public class Sub extends Base {}\n";
    assert!(
        compile_with_opts(
            CompilerOptions {
                java_home: Some(jdk_home.clone()),
                ..CompilerOptions::default()
            },
            &[
                ("pkg/Base.java", helper_pkg),
                ("pkg/Sub.java", helper_sub),
                ("BadImportsAndWilds.java", neg_wild_and_imports),
            ],
        )
        .is_err()
    );

    // Positive inherited nested type import & static import of inherited nested type
    let ok_inh_import = "
import pkg.Sub.InheritedNested;
import static pkg.Sub.InheritedNested.VAL;
public class OkInhImport {
    int test() {
        InheritedNested n = new InheritedNested();
        return n != null ? VAL : 0;
    }
}
";
    let out_inh = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            ..CompilerOptions::default()
        },
        &[
            ("pkg/Base.java", helper_pkg),
            ("pkg/Sub.java", helper_sub),
            ("OkInhImport.java", ok_inh_import),
        ],
    )
    .expect("compile OkInhImport");
    assert!(out_inh.classes.contains_key("OkInhImport"));

    // Default constructor unreported exception + blank final uninitialized
    let neg_default_ctor = "
import java.io.IOException;
public class DefCtorErr {
    static class Sup { Sup() throws IOException {} }
    static class Sub extends Sup {
        final int uninit;
    }
}
";
    let err_def = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            ..CompilerOptions::default()
        },
        &[("DefCtorErr.java", neg_default_ctor)],
    )
    .expect_err("default ctor errors expected");
    let rendered = err_def.to_string();
    assert!(rendered.contains("unreported exception"));
    assert!(rendered.contains("might not have been initialized"));

    let _ = PathBuf::from("unused");
}
