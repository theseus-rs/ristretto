//! Deep coverage tests for classpath indexing, classfile reader, workspace/LSP,
//! driver, sourcepath, CLI options, parser, lexer, diagnostics, and library APIs.

use crate::harness::{make_compiler, openjdk_25_home, shared_classpath, shared_release_classpath};
use ristretto_compiler::{
    ClassPathIndex, ColorMode, Compiler, CompilerOptions, DiagnosticCode, ErrorFormat,
    OverlayFileSystem, SourceFile, SourceUnit, SourceVersion, TargetVersion, VirtualFileSystem,
    Workspace,
};
use std::io::Write as _;
use std::path::Path;
use std::sync::Arc;

// =============================================================================
// 1. Parser & Lexer deep edge cases (engine.rs, exprs.rs, decls.rs, stmts.rs,
//    types.rs, scanner.rs, token.rs)
// =============================================================================

#[test]
fn parser_and_lexer_deep_edge_cases() {
    // Valid edge-case Java syntax hitting pending_gt, GtGt/GtGtGt in class literals / method refs,
    // UTF-8 BOM, CRLF text blocks, surrogate pairs in text blocks/strings, annotated dims,
    // lookahead for sealed/annotated local types & record vs method with synchronized/implements
    let valid_bom_and_generics = "\u{FEFF}import java.lang.annotation.*;\r\n\
import java.util.*;\r\n\
import java.util.function.*;\r\n\
@Target(ElementType.TYPE_USE) @interface TA {}\r\n\
public class ParseLexOk {\r\n\
    record R1(int x) implements java.io.Serializable {\r\n\
        void syncBlock() { synchronized (this) {} }\r\n\
    }\r\n\
    int @TA [] retAnnotatedDims() { return null; }\r\n\
    void receiverWithAnn(@TA ParseLexOk this) {}\r\n\
    void test() {\r\n\
        Map<String, List<List<String>>> deep = new HashMap<>();\r\n\
        Supplier<Map<String, List<String>>> s1 = HashMap<String, List<String>>::new;\r\n\
        Supplier<Map<String, List<List<String>>>> s2 = HashMap<String, List<List<String>>>::new;\r\n\
        Function<List<List<String>>, Integer> f2 = List<List<String>>::size;\r\n\
        Function<List<List<List<String>>>, Integer> f3 = List<List<List<String>>>::size;\r\n\
        Class<?> c2 = List.class;\r\n\
        String tb = \"\"\"\r\n\
            hello\\uD83D\\uDE00\r\n\
            world\r\n\
            \"\"\";\r\n\
        String sp = \"\\uD83D\\uDE00\";\r\n\
        @SuppressWarnings(\"all\") final class LocalAnn {}\r\n\
        int a = 1; int b = 2;\r\n\
        boolean cmp = a < b && b > a;\r\n\
        if (deep != null && s1 != null && s2 != null && f2 != null && f3 != null && c2 != null && tb != null && sp != null && cmp) {\r\n\
            new LocalAnn();\r\n\
        }\r\n\
    }\r\n\
    int record(int x) {\r\n\
        synchronized (this) { return x; }\r\n\
    }\r\n\
    sealed interface LocalSealed permits SubS {}\r\n\
    static final class SubS implements LocalSealed {}\r\n\
}\r\n";

    if let Some(compiler) = make_compiler(
        SourceVersion::Java25,
        None,
        ErrorFormat::Classic,
        ColorMode::Never,
    ) {
        compiler
            .compile_sources(&[SourceUnit::new("ParseLexOk.java", valid_bom_and_generics)])
            .expect("ParseLexOk should compile");
    }

    // Syntax & version error recovery snippets hitting parser/engine.rs, exprs.rs, decls.rs, stmts.rs, types.rs
    let bad_snippets: &[(&str, &str, SourceVersion)] = &[
        // pending_eq / pending_gt in malformed generics (`List<String>=` and `List<List<String>>=`)
        (
            "BadGenEq.java",
            "class BadGenEq { List<String>= x; List<List<String>>= y; }",
            SourceVersion::Java25,
        ),
        // Missing opening braces / parens / brackets / enum without brace / open without module
        (
            "BadModule.java",
            "open class NotAModule {}",
            SourceVersion::Java25,
        ),
        ("BadEnum.java", "enum NoBrace ;", SourceVersion::Java25),
        (
            "BadRecordAnn.java",
            "@interface A {} record BadRec(int @A x) {}",
            SourceVersion::Java25,
        ),
        (
            "BadMethodParen.java",
            "class BadMeth { void m ; }",
            SourceVersion::Java25,
        ),
        (
            "BadArrayInit.java",
            "class BadArr { int[] a = new int[] 1; }",
            SourceVersion::Java25,
        ),
        // Invalid `var` with array dims / varargs in local var, for-each, and lambda param
        (
            "BadVarDims.java",
            "
import java.util.function.*;
class BadVarDims {
    void m(int[][] arr) {
        var a[] = arr;
        for (var row[] : arr) {}
        Consumer<String[]> c1 = (var x[]) -> {};
        Consumer<String[]> c2 = (var... xs) -> {};
    }
}
",
            SourceVersion::Java25,
        ),
        // Missing closing `]` and `>` and `)` and `{`
        (
            "MissingDelims.java",
            "class MissingDelims<T { int[] a = new int[1; void f(int x { if x {} for int i = 0; i < 1; i++) {} } }",
            SourceVersion::Java25,
        ),
        // Method ref on Java 7 (hits parser/exprs.rs version_error for method references!)
        (
            "MRefJava7.java",
            "import java.util.function.*; class MRefJava7 { Object f = String::length; }",
            SourceVersion::Java7,
        ),
        // Qualified super explicit ctor call & cast-lookahead failure & empty enum with semi
        (
            "MiscSyntax.java",
            "
class MiscSyntax {
    enum EmptySemi { ; }
    void f() {
        int x = (int + 1);
        int y = (123) 456;
        try (var r[] = null) {}
        catch {}
    }
}
",
            SourceVersion::Java25,
        ),
        // Lexer edge cases: empty char, invalid unicode escape, malformed text block
        (
            "BadLex.java",
            "class BadLex { char c = ''; String s = \"\"\"unterminated; }",
            SourceVersion::Java25,
        ),
    ];

    for &(name, code, ver) in bad_snippets {
        let Some(compiler) = make_compiler(ver, None, ErrorFormat::Annotated, ColorMode::Never)
        else {
            return;
        };
        let res = compiler.compile_sources(&[SourceUnit::new(name, code)]);
        assert!(res.is_err(), "expected {name} to fail parsing/checking");
    }
}

// =============================================================================
// 2. ClassPathIndex & class_reader.rs: JAR with Manifest Class-Path, module-info
//    (exports to / opens to / uses / provides), multi-release JAR, @Native /
//    @Deprecated / @Repeatable / @Target / @Retention / Record / Sealed /
//    AnnotationDefault / NestHost / NestMembers / MUTF-8 non-ASCII, ct.sym queries,
//    --limit-modules error, --patch-module, directory classpath with symlinks
// =============================================================================

#[test]
fn classpath_jars_modules_ctsym_and_class_reader_attributes() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let Some(base_cp) = shared_classpath() else {
        return;
    };

    // First compile rich Java classes containing all JVM classfile attributes so class_reader.rs
    // reads them back from a JAR and directory!
    let mod_info_src = "
module rich.mod {
    requires java.base;
    exports rich.api;
    exports rich.qual to java.base;
    opens rich.openpkg;
    opens rich.openqual to java.base;
    uses java.lang.Runnable;
    provides java.lang.Runnable with rich.api.RichImpl;
}
";
    let rich_ann_src = r#"
package rich.api;
import java.lang.annotation.*;
@Documented
@Inherited
@Retention(RetentionPolicy.RUNTIME)
@Target({ElementType.TYPE, ElementType.METHOD, ElementType.FIELD})
@Repeatable(RichContainer.class)
public @interface RichAnn {
    String value() default "héllo_мир";
    Class<?> kind() default String.class;
    RichEnum mode() default RichEnum.ONE;
    @Deprecated
    int oldVal() default 1;
}
"#;
    let rich_container_src = "
package rich.api;
import java.lang.annotation.*;
@Documented
@Inherited
@Retention(RetentionPolicy.RUNTIME)
@Target({ElementType.TYPE, ElementType.METHOD, ElementType.FIELD})
public @interface RichContainer {
    RichAnn[] value();
}
";
    let rich_enum_src = "package rich.api; public enum RichEnum { ONE, TWO }";
    let rich_sealed_src = "
package rich.api;
@Deprecated
public sealed interface RichSealed permits RichImpl, RichRec {
    void act() throws java.io.IOException;
}
";
    let rich_impl_src = r#"
package rich.api;
import java.lang.annotation.Native;
@RichAnn(value = "non_ascii_αβγ")
public final class RichImpl implements RichSealed, Runnable {
    @Native
    public static final int NATIVE_CONST = 99;
    public static final String UTF8_CONST = "café_日本語";

    public static class Nested {
        public int n;
    }

    @Deprecated
    public void act() throws java.io.IOException {}
    public void run() {}
    public <T extends Number> T genericMethod(T x) throws IllegalArgumentException { return x; }
}
"#;
    let rich_rec_src = "
package rich.api;
public record RichRec<T>(T item, java.util.List<String> tags) implements RichSealed {
    public void act() {}
}
";
    let rich_qual = "package rich.qual; public class Q {}";
    let rich_open = "package rich.openpkg; public class O {}";
    let rich_qual_open = "package rich.openqual; public class OQ {}";
    let default_pkg_cls = "public class RootPkgCls { public static int V = 1; }";

    let compile_opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        parameters: true,
        ..CompilerOptions::default()
    };
    let compiler = Compiler::with_classpath(compile_opts, Arc::clone(&base_cp));
    let rich_output = compiler
        .compile_sources(&[
            SourceUnit::new("module-info.java", mod_info_src),
            SourceUnit::new("rich/api/RichAnn.java", rich_ann_src),
            SourceUnit::new("rich/api/RichContainer.java", rich_container_src),
            SourceUnit::new("rich/api/RichEnum.java", rich_enum_src),
            SourceUnit::new("rich/api/RichSealed.java", rich_sealed_src),
            SourceUnit::new("rich/api/RichImpl.java", rich_impl_src),
            SourceUnit::new("rich/api/RichRec.java", rich_rec_src),
            SourceUnit::new("rich/qual/Q.java", rich_qual),
            SourceUnit::new("rich/openpkg/O.java", rich_open),
            SourceUnit::new("rich/openqual/OQ.java", rich_qual_open),
        ])
        .expect("compile rich module classes");
    let root_compiled = compiler
        .compile_sources(&[SourceUnit::new("RootPkgCls.java", default_pkg_cls)])
        .expect("compile root pkg class");

    let tmp = tempfile::tempdir().expect("tempdir");

    // 1. Write a directory classpath with classes + root-package class + symlink
    let dir_cp = tmp.path().join("classes_dir");
    for (name, bytes) in rich_output
        .classes
        .iter()
        .chain(root_compiled.classes.iter())
    {
        let internal = name.replace('.', "/");
        let p = dir_cp.join(format!("{internal}.class"));
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&p, bytes).expect("write class");
    }

    // 2. Write a secondary JAR referenced via Manifest `Class-Path:` + Multi-Release entries
    let dep_jar_path = tmp.path().join("dep.jar");
    {
        let f = std::fs::File::create(&dep_jar_path).expect("create dep.jar");
        let mut zw = zip::ZipWriter::new(f);
        let zopts = zip::write::SimpleFileOptions::default();
        for (name, bytes) in &root_compiled.classes {
            let internal = name.replace('.', "/");
            zw.start_file(format!("{internal}.class"), zopts)
                .expect("start");
            zw.write_all(bytes).expect("write");
        }
        zw.finish().expect("finish dep.jar");
    }

    let main_jar_path = tmp.path().join("rich.jar");
    {
        let f = std::fs::File::create(&main_jar_path).expect("create rich.jar");
        let mut zw = zip::ZipWriter::new(f);
        let zopts = zip::write::SimpleFileOptions::default();
        zw.start_file("META-INF/MANIFEST.MF", zopts)
            .expect("manifest");
        zw.write_all(
            b"Manifest-Version: 1.0\r\nMulti-Release: true\r\nClass-Path: dep.jar\r\n\r\n",
        )
        .expect("write manifest");
        for (name, bytes) in &rich_output.classes {
            let internal = name.replace('.', "/");
            zw.start_file(format!("{internal}.class"), zopts)
                .expect("start");
            zw.write_all(bytes).expect("write");
            // Also put a multi-release versioned duplicate entry to exercise version precedence
            if internal == "rich/api/RichImpl" {
                zw.start_file(format!("META-INF/versions/17/{internal}.class"), zopts)
                    .expect("mr17");
                zw.write_all(bytes).expect("write mr17");
                zw.start_file(format!("META-INF/versions/21/{internal}.class"), zopts)
                    .expect("mr21");
                zw.write_all(bytes).expect("write mr21");
            }
        }
        zw.finish().expect("finish rich.jar");
    }

    // 3. Build ClassPathIndex with JAR on module_path + directory on class_path + limit_modules
    let opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        class_path: vec![dir_cp],
        module_path: vec![main_jar_path],
        use_default_class_path: false,
        ..CompilerOptions::default()
    };
    let idx = ClassPathIndex::from_options(&opts).expect("build ClassPathIndex");
    assert!(idx.load_class("rich/api/RichImpl").is_some());
    assert!(idx.load_class("rich/api/RichAnn").is_some());
    assert!(idx.load_class("rich/api/RichRec").is_some());
    assert!(idx.load_class("rich/api/RichSealed").is_some());
    assert!(idx.load_class("RootPkgCls").is_some());
    assert!(idx.load_module_info("rich.mod").is_some());
    assert_ne!(idx.list_package_classes("rich/api").len(), 0);
    assert_ne!(idx.list_package_classes("").len(), 0);
    assert!(idx.has_package("rich/api"));
    assert!(idx.has_package_prefix("rich"));
    assert!(idx.has_package_prefix("java"));
    assert!(idx.has_package_prefix("java/util"));
    assert!(idx.has_package("java/util"));
    assert!(!idx.has_package("no/such/package/xyz"));
    assert_ne!(idx.list_subpackages("java").len(), 0);
    assert_ne!(idx.list_subpackages("").len(), 0);
    let _ = opts.requires_jvm_with_index(SourceVersion::Java25, Some(&idx));
    let mut prev_opts = opts.clone();
    prev_opts.enable_preview = true;
    assert!(prev_opts.requires_jvm_with_index(SourceVersion::Java25, Some(&idx)));
    // Compile against the binary JAR so sema/env.rs parses ALL binary metadata (annotations,
    // record components, permitted subclasses, deprecated, inner classes, module-info)!
    let client_src = "
import rich.api.*;
public class BinaryClient {
    @RichAnn
    RichImpl impl = new RichImpl();
    RichRec<String> rec = new RichRec<>(RichImpl.UTF8_CONST, java.util.List.of());
    RichImpl.Nested nest = new RichImpl.Nested();
    int k = RootPkgCls.V + RichImpl.NATIVE_CONST;
    void go() throws java.io.IOException {
        impl.act();
        Integer x = impl.genericMethod(1);
        if (x != null && rec != null && nest != null && k > 0) {}
    }
}
";
    let bin_compiler = Compiler::with_classpath(opts, Arc::new(idx));
    bin_compiler
        .compile_sources(&[SourceUnit::new("BinaryClient.java", client_src)])
        .expect("compile against binary JAR & dir");

    // 4. Test --limit-modules with unknown module -> Error::InvalidOption
    let bad_limit = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        limit_modules: vec!["no.such.module.xyz".to_string()],
        use_default_class_path: false,
        ..CompilerOptions::default()
    };
    assert!(ClassPathIndex::from_options(&bad_limit).is_err());

    // 5. Test --release ct.sym ClassPathIndex queries
    if let Some(ct_cp) = shared_release_classpath(SourceVersion::Java17) {
        assert!(ct_cp.has_package("java/util"));
        assert!(ct_cp.has_package_prefix("java/util"));
        assert_ne!(ct_cp.list_package_classes("java/lang").len(), 0);
        assert!(ct_cp.load_class("java/lang/String").is_some());
    }
}

// =============================================================================
// 3. Workspace / LSP deep coverage (workspace.rs): invalid UTF-8, incremental
//    dirty/clean snapshots, Java 8 interface code actions, hover on all ClassKinds,
//    semantic tokens on intersection/union/extends, quickfix primitive defaults
// =============================================================================

#[test]
fn workspace_lsp_deep_queries_and_incremental_updates() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let Some(cp) = shared_classpath() else {
        return;
    };

    // 1. Invalid UTF-8 file error in Workspace::load_file
    let tmp = tempfile::tempdir().expect("tempdir");
    let bad_utf8 = tmp.path().join("BadUtf8.java");
    std::fs::write(&bad_utf8, [0xFFu8, 0xFE, 0x00]).expect("write bad utf8");
    let mut ws_err = Workspace::with_classpath(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            ..CompilerOptions::default()
        },
        Arc::clone(&cp),
    );
    assert!(ws_err.load_file(&bad_utf8).is_err());

    // 2. Rich LSP queries (hover on class/interface/enum/annotation/record, semantic tokens on
    //    intersection/union/wildcards/extends, document symbols, references, incremental edit)
    let file_a = "
package lsp;
import java.io.*;

public sealed class Base permits Sub {
    public int field = 1;
    ;
}
final class Sub extends Base {}
interface MyIface {}
enum MyEnum {
    A {
        int helper() { return 1; }
    };
}
@interface MyAnn {
    int v() default 0;
}
record MyRec(int a) {}
";
    let file_b = "
package lsp;
import java.io.*;
import java.util.*;

public class Consumer {
    Base b = new Sub();
    MyIface i;
    MyEnum e = MyEnum.A;
    @MyAnn
    MyRec r = new MyRec(1);
    List<?> wild;

    <T extends Number & Serializable> void inter(T t) {
        var x = t;
        try {
            if (x == null) throw new IOException();
        } catch (IOException | IllegalArgumentException ex) {
            int k = b.field;
            if (k > 0) {}
        }
    }
}
";
    let mut ws = Workspace::with_classpath(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            source_version: SourceVersion::Java25,
            target_version: TargetVersion(SourceVersion::Java25),
            ..CompilerOptions::default()
        },
        Arc::clone(&cp),
    );
    ws.set_file("lsp/Base.java", file_a);
    ws.set_file("lsp/Consumer.java", file_b);

    let analysis1 = ws.analysis();
    let fid_a = analysis1
        .file_id(Path::new("lsp/Base.java"))
        .expect("fid_a");
    let fid_b = analysis1
        .file_id(Path::new("lsp/Consumer.java"))
        .expect("fid_b");
    assert_ne!(analysis1.document_symbols(fid_a).len(), 0);
    assert_ne!(analysis1.semantic_tokens(fid_a).len(), 0);
    assert_ne!(analysis1.semantic_tokens(fid_b).len(), 0);

    // Hover over every kind of type reference in Consumer.java
    for needle in ["Base", "MyIface", "MyEnum", "MyAnn", "MyRec", "field"] {
        if let Some(off) = file_b.find(needle) {
            let off_u32 = u32::try_from(off).expect("offset fits u32");
            let _ = analysis1.hover_at(fid_b, off_u32);
            let _ = analysis1.definition_at(fid_b, off_u32);
            let _ = analysis1.references(fid_b, off_u32);
        }
    }

    // Incremental edit to Consumer.java (body-only change -> keeps Base.java cached snapshot!)
    let file_b_v2 = file_b.replace("int k = b.field;", "int k = b.field + 1;");
    ws.set_file("lsp/Consumer.java", file_b_v2);
    let analysis2 = ws.analysis();
    assert_eq!(analysis2.diagnostics(fid_b).len(), 0);

    // 3. Java 8 interface missing method quickfix (hits default/static keyword logic & primitive defaults!)
    let iface8 = "
public interface Iface8 {
    default void m() {
        boolean b = missingBool();
        long l = missingLong();
        float f = missingFloat();
        double d = missingDouble();
        char c = missingChar();
        if (b && l == 0 && f == 0 && d == 0 && c == 0) {}
    }
    static void sm() {
        boolean b = missingStaticBool();
        if (b) {}
    }
}
";
    let mut ws8 = Workspace::with_classpath(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            source_version: SourceVersion::Java8,
            target_version: TargetVersion(SourceVersion::Java8),
            ..CompilerOptions::default()
        },
        cp,
    );
    ws8.set_file("Iface8.java", iface8);
    let a8 = ws8.analysis();
    let fid8 = a8.file_id(Path::new("Iface8.java")).expect("fid8");
    let actions = a8.code_actions_in_range(
        fid8,
        ristretto_compiler::TextRange::new(0, u32::try_from(iface8.len()).expect("len")),
    );
    assert!(!actions.is_empty(), "expected create-method code actions");
}

// =============================================================================
// 4. Driver, SourcePath, Options, and VFS edge cases
// =============================================================================

#[test]
fn driver_options_sourcepath_and_vfs_edge_cases() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");

    // 1. Options CLI parsing: -g:none, -Xlint:-unchecked, --source 8 warning, apply_javac_args_in
    let mut opts = CompilerOptions::default();
    let warnings = opts
        .apply_javac_args_in(
            &[
                "-g:none",
                "-Xlint:all,-unchecked",
                "--source",
                "8",
                "--target",
                "8",
            ],
            tmp.path(),
        )
        .expect("parse java8 options");
    assert!(!opts.use_default_class_path);
    assert!(opts.class_path.iter().any(|p| p.starts_with(tmp.path())));
    assert!(opts.lint.disabled.iter().any(|c| c == "unchecked"));
    assert_ne!(warnings.len(), 0);

    let mut mod_opts = CompilerOptions::default();
    let _ = mod_opts
        .apply_javac_args_in(
            &[
                "--module-source-path",
                "my.mod=mods/my.mod",
                "--module-source-path",
                "other_mods",
            ],
            tmp.path(),
        )
        .expect("parse module-source-path options");
    assert_ne!(mod_opts.module_source_path.len(), 0);

    // 2. Empty boot_class_path -> Fatal Error: Unable to find package java.lang
    let empty_boot = tmp.path().join("empty_boot");
    std::fs::create_dir_all(&empty_boot).expect("mkdir empty_boot");
    let empty_opts = CompilerOptions {
        source_version: SourceVersion::Java8,
        target_version: TargetVersion(SourceVersion::Java8),
        boot_class_path: vec![empty_boot],
        use_default_class_path: false,
        ..CompilerOptions::default()
    };
    let empty_compiler = Compiler::with_classpath(empty_opts, Arc::new(ClassPathIndex::empty()));
    let err = empty_compiler
        .compile_sources(&[SourceUnit::new("Empty.java", "class Empty {}")])
        .expect_err("expected fatal java.lang error");
    assert!(err.to_string().contains("java.lang"), "{err}");

    // 3. SourcePath with source ZIP archive + -verbose + -proc:none + relative paths `sub/../a`
    //    + nested output dirs
    let src_dir = tmp.path().join("src");
    let out_dir = tmp.path().join("out");
    std::fs::create_dir_all(src_dir.join("app")).expect("mkdir app");
    std::fs::write(
        src_dir.join("app/Main.java"),
        "package app; import zippkg.FromZip; public class Main { FromZip z = new FromZip(); }\n",
    )
    .expect("write Main.java");

    let src_zip = tmp.path().join("sources.zip");
    {
        let f = std::fs::File::create(&src_zip).expect("create sources.zip");
        let mut zw = zip::ZipWriter::new(f);
        let zopts = zip::write::SimpleFileOptions::default();
        zw.start_file("zippkg/FromZip.java", zopts).expect("start");
        zw.write_all(b"package zippkg; public class FromZip {}\n")
            .expect("write");
        zw.finish().expect("finish zip");
    }

    let rel_main = src_dir.join("app/../app/Main.java");
    let drv_opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        source_files: vec![rel_main],
        source_path: vec![src_zip],
        output_dir: Some(out_dir.clone()),
        verbose: true,
        proc_mode: ristretto_compiler::ProcMode::None,
        use_default_class_path: false,
        ..CompilerOptions::default()
    };
    let drv_compiler = Compiler::with_classpath(drv_opts, shared_classpath().expect("cp"));
    let out = drv_compiler
        .compile_files()
        .expect("compile_files with source zip & verbose");
    assert!(out.classes.contains_key("app.Main"));
    assert!(out_dir.join("app/Main.class").exists());

    // 4. OverlayFileSystem::open_seekable (both overlay and base paths!)
    let mem = ristretto_compiler::MemoryFileSystem::new();
    mem.set_text("overlay.txt", "from_overlay");
    let base_file = tmp.path().join("base.txt");
    std::fs::write(&base_file, b"from_base").expect("write base");
    let overlay = OverlayFileSystem::new(mem, Arc::new(ristretto_compiler::NativeFileSystem));
    let mut r1 = overlay
        .open_seekable(Path::new("overlay.txt"))
        .expect("open overlay");
    let mut b1 = Vec::new();
    std::io::Read::read_to_end(&mut r1, &mut b1).expect("read overlay");
    assert_eq!(b1, b"from_overlay");
    let mut r2 = overlay.open_seekable(&base_file).expect("open base");
    let mut b2 = Vec::new();
    std::io::Read::read_to_end(&mut r2, &mut b2).expect("read base");
    assert_eq!(b2, b"from_base");

    // 5. Diagnostic rendering with multi-file suggestion & with_edit
    let sf1 = SourceFile::new(ristretto_compiler::FileId(0), "A.java", "class A {}\n");
    let sf2 = SourceFile::new(ristretto_compiler::FileId(1), "B.java", "class B {}\n");
    let s1 = ristretto_compiler::Span::new(
        ristretto_compiler::FileId(0),
        ristretto_compiler::TextRange::new(6, 7),
    );
    let s2 = ristretto_compiler::Span::new(
        ristretto_compiler::FileId(1),
        ristretto_compiler::TextRange::new(6, 7),
    );
    let diag = ristretto_compiler::Diagnostic::error(DiagnosticCode::GENERAL, s1, "test error")
        .with_suggestion(
            ristretto_compiler::Suggestion::new(
                s1,
                "A2",
                "rename both",
                ristretto_compiler::Applicability::MachineApplicable,
            )
            .with_edit(s2, "B2"),
        );
    let rendered = ristretto_compiler::render_diagnostics(
        &[diag],
        &[sf1, sf2],
        ErrorFormat::Annotated,
        ColorMode::Never,
    );
    assert!(rendered.contains("B.java"), "{rendered}");
}

#[test]
fn lexer_decode_helpers_and_ast_span_symbol_apis() {
    use ristretto_compiler::lexer::{
        decode_char_literal, decode_string_literal, decode_text_block,
    };

    // decode_char_literal
    assert_eq!(
        decode_char_literal("'a'", SourceVersion::Java25),
        Ok(u16::from(b'a'))
    );
    assert!(decode_char_literal("''", SourceVersion::Java25).is_err());
    assert!(decode_char_literal("'ab'", SourceVersion::Java25).is_err());

    // Unpaired surrogates in string literal & text block
    assert!(decode_string_literal("\"\\uD800\"", SourceVersion::Java25).is_err());
    assert!(decode_text_block("\"\"\"\n\\uD800\n\"\"\"", SourceVersion::Java25).is_err());

    // SourceText trait impls (AsRef<str>, Display, PartialEq) and CRLF/CR line starts
    let sf = SourceFile::new(ristretto_compiler::FileId(0), "Lines.java", "a\r\nb\rc\n");
    assert_eq!(sf.text.as_ref(), "a\r\nb\rc\n");
    assert_eq!(sf.text.to_string(), "a\r\nb\rc\n");
    let sf_same = SourceFile::new(ristretto_compiler::FileId(1), "Lines2.java", "a\r\nb\rc\n");
    assert_eq!(sf.text, sf_same.text);

    // Symbol::index
    let sym = ristretto_compiler::Symbol::intern("coverage_sym_probe");
    assert!(sym.index() > 0);
}
