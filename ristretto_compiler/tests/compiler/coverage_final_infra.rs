//! Final-polish infrastructure coverage tests targeting `workspace.rs`, `driver.rs`,
//! `parser/engine.rs`, `parser/exprs.rs`, `parser/decls.rs`, `parser/stmts.rs`,
//! `sourcepath.rs`, `options.rs`, `lexer/scanner.rs`, `lexer/token.rs`, and `diagnostic.rs`.

use crate::harness::{openjdk_25_home, shared_classpath};
use ristretto_compiler::ast::CompilationUnit;
use ristretto_compiler::driver::AnnotationProcessorHost;
use ristretto_compiler::lexer::{
    self, decode_char_literal, decode_string_literal, decode_text_block,
};
use ristretto_compiler::parser;
use ristretto_compiler::{
    AddExport, ClassPathIndex, ColorMode, Compiler, CompilerOptions, DiagnosticBag, ErrorFormat,
    FileId, ProcMode, SourceFile, SourceUnit, SourceVersion, TargetVersion, TextRange, TextSize,
    Workspace, render_diagnostics,
};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::tempdir;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

#[test]
fn test_workspace_incremental_hover_defs_refs_tokens_and_code_actions() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let Some(cp) = shared_classpath() else {
        return;
    };
    let opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        error_format: ErrorFormat::Annotated,
        color_mode: ColorMode::Never,
        ..CompilerOptions::default()
    };

    let mut ws = Workspace::with_classpath(opts, cp);

    // 1. load_file with invalid UTF-8 bytes exercises Error::io InvalidData path
    let dir = tempdir().expect("tempdir");
    let bad_utf8 = dir.path().join("BadUtf8.java");
    fs::write(&bad_utf8, [0xFFu8, 0xFE, 0x80]).expect("write bad utf8");
    assert!(ws.load_file(&bad_utf8).is_err());

    // 2. Rich types exercising hover on every ClassKind (class, interface, enum, @interface, record),
    // header hashing (var, Intersection, Union, permits, Error), semantic tokens, references, definitions
    let file_a = "package demo;
import java.io.IOException;
import java.io.Serializable;

public sealed class BaseCls permits SubRec {
    public int[] arr = new int[1];
    public int compute() {
        var local = 1;
        for (int i = 0; i < arr.length; i++) {
            local += i;
        }
        try {
            if (local < 0) throw new IOException();
        } catch (IOException | IllegalArgumentException e) {
            Object inter = (Runnable & Serializable) () -> {};
            local += inter.hashCode();
        }
        return local;
    }
}
interface MyIface {}
enum MyEnum { ONE }
@interface MyAnno {}
final class SubRec extends BaseCls {}
record MyRec(int x) {}
";
    let file_b = "package demo;
public class Caller {
    BaseCls b;
    MyIface i;
    MyEnum e;
    MyAnno a;
    MyRec r;

    void callMissing() {
        boolean vb = missingBool();
        byte vby = missingByte();
        short vsh = missingShort();
        int vi = missingInt();
        long vl = missingLong();
        float vf = missingFloat();
        double vd = missingDouble();
        char vc = missingChar();
        String vs = missingStr();
        Object nested = new Object() {
            int f() { return b.arr.length; }
        };
        if (vb && vby == 0 && vsh == 0 && vi == 0 && vl == 0L && vf == 0.0f && vd == 0.0 && vc == 0 && vs == null && nested == null) {}
    }
}
";
    ws.set_file("demo/BaseCls.java", file_a);
    ws.set_file("demo/Caller.java", file_b);

    let analysis = ws.analysis();
    let fid_a = analysis
        .file_id(Path::new("demo/BaseCls.java"))
        .expect("fid_a");
    let fid_b = analysis
        .file_id(Path::new("demo/Caller.java"))
        .expect("fid_b");

    // Hover on every ClassKind declaration and reference
    for needle in [
        "BaseCls b;",
        "MyIface i;",
        "MyEnum e;",
        "MyAnno a;",
        "MyRec r;",
    ] {
        let off = file_b.find(needle).expect(needle);
        let pos = TextSize::try_from(off + 1).expect("offset");
        let _ = analysis.hover_at(fid_b, pos);
        let _ = analysis.definition_at(fid_b, pos);
    }

    // Definition on package segment and array `.length`
    let pkg_off = file_b.find("demo;").expect("pkg");
    let _ = analysis.definition_at(fid_b, TextSize::try_from(pkg_off + 1).expect("pos"));
    let len_off = file_b.find("length;").expect("length");
    let _ = analysis.definition_at(fid_b, TextSize::try_from(len_off + 1).expect("pos"));

    // References, document symbols, semantic tokens (valid + invalid FileId)
    let base_decl = file_a.find("BaseCls permits").expect("BaseCls");
    let refs = analysis.references(fid_a, TextSize::try_from(base_decl + 1).expect("pos"));
    assert!(!refs.is_empty(), "expected references to BaseCls");
    assert!(
        !analysis.document_symbols(fid_a).is_empty(),
        "expected document symbols"
    );
    assert!(
        !analysis.semantic_tokens(fid_a).is_empty(),
        "expected semantic tokens"
    );
    let bogus = FileId(9999);
    assert!(
        analysis.document_symbols(bogus).is_empty(),
        "expected no symbols for unknown file"
    );
    assert!(
        analysis.semantic_tokens(bogus).is_empty(),
        "expected no semantic tokens for unknown file"
    );
    assert!(
        analysis
            .completions_at(bogus, TextSize::from(0u32))
            .is_empty(),
        "expected no completions for unknown file"
    );

    // Generative code actions for every primitive return type (boolean/byte/short/int/long/float/double/char/String)
    let full_range = TextRange::new(
        TextSize::from(0u32),
        TextSize::try_from(file_b.len()).expect("len"),
    );
    let actions = analysis.code_actions_in_range(fid_b, full_range);
    assert!(!actions.is_empty(), "expected generative quick-fix actions");

    // Incremental body-only edit (same header hash -> fast path!)
    let file_a_body_edit = file_a.replace("var local = 1;", "var local = 2;");
    ws.set_file("demo/BaseCls.java", file_a_body_edit);
    let analysis2 = ws.analysis();
    assert!(
        analysis2.diagnostics(fid_a).is_empty(),
        "expected no diagnostics after body edit"
    );

    // Incremental edit introducing a parse error TypeDecl::Error in one file while keeping the other cached
    ws.set_file("demo/Broken.java", "package demo; class { int x = ; }");
    let analysis3 = ws.analysis();
    let fid_broken = analysis3
        .file_id(Path::new("demo/Broken.java"))
        .expect("broken");
    let _ = analysis3.document_symbols(fid_broken);
    let _ = analysis3.semantic_tokens(fid_broken);
    let _ = analysis3.completions_at(fid_broken, TextSize::from(10u32));
}

#[derive(Debug)]
struct NoopHost;

impl AnnotationProcessorHost for NoopHost {
    fn process_round(
        &self,
        _units: &[CompilationUnit],
        _options: &CompilerOptions,
    ) -> ristretto_compiler::Result<Vec<SourceUnit>> {
        Ok(Vec::new())
    }
}

#[derive(Debug)]
struct DuplicateRecreatingHost {
    dup_path: PathBuf,
}

impl AnnotationProcessorHost for DuplicateRecreatingHost {
    fn process_round(
        &self,
        _units: &[CompilationUnit],
        _options: &CompilerOptions,
    ) -> ristretto_compiler::Result<Vec<SourceUnit>> {
        Ok(vec![SourceUnit::new(self.dup_path.clone(), "class Dup {}")])
    }
}

#[test]
fn test_driver_proc_modes_parallel_output_verbose_and_errors() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let Some(cp) = shared_classpath() else {
        return;
    };
    let dir = tempdir().expect("tempdir");

    // 1. Empty boot_class_path on Java 8 -> Fatal Error: Unable to find package java.lang
    let empty_boot = dir.path().join("empty_boot");
    fs::create_dir_all(&empty_boot).expect("mkdir");
    let empty_opts = CompilerOptions {
        boot_class_path: vec![empty_boot],
        source_version: SourceVersion::Java8,
        target_version: TargetVersion(SourceVersion::Java8),
        ..CompilerOptions::default()
    };
    let empty_cp = ClassPathIndex::from_options(&empty_opts).expect("empty boot cp");
    let empty_compiler = Compiler::with_classpath(empty_opts, Arc::new(empty_cp));
    let empty_res = empty_compiler.compile_sources(&[SourceUnit::new("A.java", "class A {}")]);
    assert!(empty_res.is_err());

    // 2. ProcMode::None and ProcMode::Only
    let proc_only_opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        proc_mode: ProcMode::Only,
        verbose: true,
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        ..CompilerOptions::default()
    };
    let proc_only_compiler = Compiler::with_classpath(proc_only_opts, cp.clone())
        .with_annotation_host(Arc::new(NoopHost));
    let out_only = proc_only_compiler
        .compile_sources(&[SourceUnit::new("Only.java", "class Only {}")])
        .expect("proc:only should succeed with empty classes");
    assert!(out_only.is_ok());
    assert!(out_only.classes.is_empty());

    // 3. AnnotationProcessorHost recreating an existing file -> InvalidOption("processor recreated ...")
    let dup_opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        proc_mode: ProcMode::Full,
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        ..CompilerOptions::default()
    };
    let dup_compiler = Compiler::with_classpath(dup_opts, cp.clone()).with_annotation_host(
        Arc::new(DuplicateRecreatingHost {
            dup_path: PathBuf::from("Dup.java"),
        }),
    );
    let dup_err = dup_compiler
        .compile_sources(&[SourceUnit::new("Dup.java", "class Dup {}")])
        .expect_err("recreating source should fail");
    assert!(dup_err.to_string().contains("processor recreated"));

    // 4. Parallel output directory creation (> 16 distinct package dirs) via write_classes_to_dir & compile_files
    let src_root = dir.path().join("src");
    let out_root = dir.path().join("out");
    let mut files = Vec::new();
    for i in 0..20 {
        let pdir = src_root.join(format!("p{i}/sub"));
        fs::create_dir_all(&pdir).expect("mkdir");
        let fpath = pdir.join(format!("C{i}.java"));
        fs::write(&fpath, format!("package p{i}.sub; public class C{i} {{}}")).expect("write");
        files.push(fpath);
    }
    let write_opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_files: files,
        output_dir: Some(out_root.clone()),
        proc_mode: ProcMode::None,
        verbose: true,
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        ..CompilerOptions::default()
    };
    let writer_compiler = Compiler::with_classpath(write_opts, cp.clone());
    let out = writer_compiler
        .compile_files()
        .expect("parallel dir write should succeed");
    assert!(out.is_ok());
    assert!(out_root.join("p19/sub/C19.class").is_file());

    // 5. Write beside sources (output_dir: None) with normalized lexical parent paths
    let beside_dir = dir.path().join("beside/sub");
    fs::create_dir_all(&beside_dir).expect("mkdir");
    let beside_file = beside_dir.join("../sub/Beside.java");
    fs::write(beside_dir.join("Beside.java"), "class Beside {}").expect("write");
    let beside_opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_files: vec![beside_file],
        output_dir: None,
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        ..CompilerOptions::default()
    };
    let beside_compiler = Compiler::with_classpath(beside_opts, cp.clone());
    let _ = beside_compiler
        .compile_files()
        .expect("write beside sources should succeed");
    assert!(beside_dir.join("Beside.class").is_file());

    // 6. Multi-module output_modules error when a source has no module
    let msp = dir.path().join("msp");
    fs::create_dir_all(msp.join("m1/p")).expect("mkdir");
    fs::write(msp.join("m1/module-info.java"), "module m1 { exports p; }").expect("write");
    fs::write(msp.join("m1/p/A.java"), "package p; public class A {}").expect("write");
    let stray = dir.path().join("Stray.java");
    fs::write(&stray, "class Stray {}").expect("write");
    let msp_opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_files: vec![msp.join("m1/p/A.java"), stray],
        module_source_path: vec![msp.clone()],
        output_dir: Some(dir.path().join("mout")),
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        ..CompilerOptions::default()
    };
    let msp_compiler = Compiler::with_classpath(msp_opts, cp);
    let msp_err = msp_compiler.compile_files();
    assert!(msp_err.is_err());
}

#[test]
fn test_parser_engine_exprs_decls_stmts_lexer_and_diagnostics() {
    let parse_one = |src: &str, version: SourceVersion| -> (DiagnosticBag, String) {
        let fid = FileId(0);
        let mut diags = DiagnosticBag::new();
        let stream = lexer::lex(fid, src, version, &mut diags);
        // Exercise TokenStream::text_at / text / decoded_range_at
        for idx in 0..stream.tokens.len().min(6) {
            let _ = stream.text_at(idx, src);
            let _ = stream.text(stream.tokens[idx], src);
        }
        let _cu = parser::parse(fid, src, &stream, version, &mut diags);
        let rendered = render_diagnostics(
            diags.items(),
            &[SourceFile::new(fid, "Test.java", src)],
            ErrorFormat::Annotated,
            ColorMode::Never,
        );
        (diags, rendered)
    };

    // 1. Sealed modifier scanning past `@Ann((...))` and duplicate `sealed`,
    // record disambiguation (`record(...)` method with `synchronized (this)` & `try`, and `record R implements I`),
    // nested `>>` / `>>>` method references, qualified `super()` with type args, pattern with `final`,
    // annotated array dims, annotated receiver param, C-style extra dims on local var
    let valid_tricky = r#"
@SuppressWarnings(("all"))
sealed @Deprecated public class SealedAnn permits SubSealed {}
final class SubSealed extends SealedAnn {}

class RecordDisambig {
    void record(int a, int b) {
        synchronized (this) {
            return;
        }
    }
    void record2(int a) {
        try { } finally { }
    }
    int @Deprecated [] extraRetDims(@Deprecated RecordDisambig this) [] {
        int singleExtra[] = new int @Deprecated [1];
        return new int[][] { singleExtra };
    }
    void refsAndSwitch(Object o) {
        java.util.function.Function<java.util.List<java.util.List<String>>, Integer> f2 = java.util.List<java.util.List<String>>::size;
        java.util.function.Function<java.util.List<java.util.List<java.util.List<String>>>, Integer> f3 = java.util.List<java.util.List<java.util.List<String>>>::size;
        int k = switch (o) {
            case final String s -> s.length();
            default -> 0;
        };
        if (f2 == null && f3 == null && k == 0) {}
    }
}
record RecImpl(int a) implements Runnable { public void run() {} }
"#;
    let (diags, rendered) = parse_one(valid_tricky, SourceVersion::Java25);
    assert!(!diags.has_errors(), "unexpected parse errors:\n{rendered}");

    // 2. Pending `>` / `=` splitting (`>>=`, `>>>=`, `>=`), missing closing delimiters (`]`, `>`, `)`),
    // invalid token before `)`, missing `{` on class, `open bogus {}` in module-info,
    // trailing commas in enum/record/params/pattern, missing `(` on method, missing `{` on array init,
    // Java 7 method reference version error, `(int) ;` failed cast lookahead, qualified super with type args
    let error_samples = [
        (
            "class G1 { Map<String, List<Integer>>= null; }",
            SourceVersion::Java25,
        ),
        (
            "class G2 { Map<String, List<Map<String, Integer>>>= null; }",
            SourceVersion::Java25,
        ),
        ("class G3 { List<String>= null; }", SourceVersion::Java25),
        (
            "class Delims { void f(int[] a) { int x = a[1; List<String y; f(@); } }",
            SourceVersion::Java25,
        ),
        ("class MissingBrace int x;", SourceVersion::Java25),
        ("open notmodule foo {}", SourceVersion::Java25),
        (
            "enum E { A, ; } record R(int a, ) {} class P { void m(int a, ) {} void n {} }",
            SourceVersion::Java25,
        ),
        (
            "class ArrErr { int[] a = new int[] 1; void f() { int x = (int) ; } }",
            SourceVersion::Java25,
        ),
        (
            "class J7 { Object r = String::length; }",
            SourceVersion::Java7,
        ),
        (
            "class PatErr { void f(Object o) { if (o instanceof R(int a, )) {} } }",
            SourceVersion::Java25,
        ),
        (
            "class SupCall { class In { In(SupCall s) { s.<String>super(); } } }",
            SourceVersion::Java25,
        ),
        (
            "class AnnErr { @Ann(a = 1, ) int x; }",
            SourceVersion::Java25,
        ),
    ];
    for (src, ver) in error_samples {
        let _ = parse_one(src, ver);
    }

    // 3. Lexer unicode escapes, decoded_text TokenStream::text_at, CRLF/CR text blocks with unpaired surrogates
    let unicode_src = "class \\u0055ni {\n    String s = \"\\u0041\\uD800\\u0042\";\n    String tb = \"\"\"\r\n        hello\\uD800\r\n        \\u0043\r\n        \"\"\";\n    String crTb = \"\"\"\r    line1\r    line2\r    \"\"\";\n    String emptyTb = \"\"\"\n    \"\"\";\n}\n";
    let _ = parse_one(unicode_src, SourceVersion::Java25);

    // Direct lexer decode helpers for error/edge paths
    assert!(decode_string_literal("\"\\uD800\"", SourceVersion::Java25).is_err());
    assert!(decode_text_block("\"\"\"\n\\uD800\n\"\"\"", SourceVersion::Java25).is_err());
    assert!(decode_char_literal("''", SourceVersion::Java25).is_err());
    assert!(decode_char_literal("a", SourceVersion::Java25).is_ok());

    // 4. Diagnostic rendering: unresolved method WITH receiver type, suggestion edit on tabbed line,
    // Damerau-Levenshtein band edges with long method name
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let Some(cp) = shared_classpath() else {
        return;
    };
    let opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        error_format: ErrorFormat::Annotated,
        color_mode: ColorMode::Never,
        ..CompilerOptions::default()
    };
    let compiler = Compiler::with_classpath(opts, cp);
    let tab_src = "class DiagTab {\n\tvoid veryLongMethodNameAlphaBeta() {}\n\tvoid test(String s) {\n\t\ts.nonExistentMethod(1);\n\t\tveryLongMethodNameAlphaBetx();\n\t}\n}\n";
    let err = compiler
        .compile_sources(&[SourceUnit::new("DiagTab.java", tab_src)])
        .expect_err("expected unresolved method error");
    let rendered = err.to_string();
    assert!(
        rendered.contains("cannot resolve method"),
        "got:\n{rendered}"
    );
}

#[test]
fn test_options_and_sourcepath_archive_and_legacy_paths() {
    let dir = tempdir().expect("tempdir");

    // 1. Options: -g:none, -Xlint:-deprecation, -Xlint:path with missing paths, @argfile with quotes/escapes,
    // resolve_paths with relative paths, --release/source 6 version warnings, legacy jre/lib/ext
    let argfile = dir.path().join("args.txt");
    fs::write(
        &argfile,
        "-g:none -Xlint:path,-deprecation -sourcepath missing_sp -cp \"missing\\ cp\" \"Main.java\"   \n",
    )
    .expect("write argfile");
    let arg_ref = format!("@{}", argfile.display());
    let mut parsed = CompilerOptions::default();
    let _ = parsed
        .apply_javac_args_in(&[arg_ref.as_str()], dir.path())
        .expect("parse argfile");
    assert!(parsed.lint.disabled.iter().any(|s| s == "deprecation"));
    if let (Some(jdk_home), Some(cp)) = (openjdk_25_home(), shared_classpath()) {
        let mut path_opts = parsed.clone();
        path_opts.java_home = Some(jdk_home.clone());
        path_opts.class_path.push(dir.path().join("no_such.jar"));
        path_opts
            .boot_class_path
            .push(dir.path().join("no_boot.jar"));
        let path_compiler = Compiler::with_classpath(path_opts, cp);
        let _ =
            path_compiler.compile_sources(&[SourceUnit::new("PathLint.java", "class PathLint {}")]);
    }

    // Legacy JDK layout (`jre/lib/rt.jar` + `jre/lib/ext/ext.jar`) + version_warnings for Java 6/8
    let fake_jdk = dir.path().join("jdk8");
    fs::create_dir_all(fake_jdk.join("jre/lib/ext")).expect("mkdir");
    let write_empty_jar = |p: &Path| {
        let f = File::create(p).expect("jar");
        let zw = ZipWriter::new(f);
        zw.finish().expect("finish");
    };
    write_empty_jar(&fake_jdk.join("jre/lib/rt.jar"));
    write_empty_jar(&fake_jdk.join("jre/lib/ext/extra.jar"));
    let mut legacy_opts = CompilerOptions {
        java_home: Some(fake_jdk),
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        ..CompilerOptions::default()
    };
    let legacy_warns = legacy_opts
        .apply_javac_args(&["-source", "8", "-target", "8"])
        .expect("apply legacy source/target");
    assert!(
        !legacy_warns.is_empty(),
        "expected legacy source/target warnings"
    );
    let _ = ClassPathIndex::from_options(&legacy_opts);

    // 2. Sourcepath with zip source archive, --add-exports, wildcard imports, annotated field types, dotted chain
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let Some(cp) = shared_classpath() else {
        return;
    };
    let sp_zip = dir.path().join("sources.zip");
    {
        let f = File::create(&sp_zip).expect("create sp_zip");
        let mut zw = ZipWriter::new(f);
        let opt = SimpleFileOptions::default();
        zw.start_file("sp/Dep.java", opt).expect("start");
        zw.write_all(b"package sp; public class Dep { public static class Nest { public static final int K = 5; } }")
            .expect("write");
        zw.start_file("sp/Helper.java", opt).expect("start");
        zw.write_all(b"package sp; public class Helper { public static int h() { return 1; } }")
            .expect("write");
        zw.finish().expect("finish");
    }
    let sp_dir = dir.path().join("spdir");
    fs::create_dir_all(sp_dir.join("sp2")).expect("mkdir");
    fs::write(
        sp_dir.join("sp2/Extra.java"),
        "package sp2; public class Extra { public static int v() { return 2; } }",
    )
    .expect("write");

    let sp_opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_path: vec![sp_zip, sp_dir],
        add_exports: vec![AddExport {
            source_module: "java.base".into(),
            package: "java.lang".into(),
            target_module: "ALL-UNNAMED".into(),
        }],
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        ..CompilerOptions::default()
    };
    let sp_compiler = Compiler::with_classpath(sp_opts, cp);
    let main_src = "
import sp.*;
import static sp.Helper.h;
import sp2.*;

@java.lang.annotation.Target(java.lang.annotation.ElementType.TYPE_USE)
@interface TA {}

class MainSp {
    int @TA [] annotatedField;
    int run() {
        return sp.Dep.Nest.K + h() + Extra.v();
    }
}
";
    sp_compiler
        .compile_sources(&[SourceUnit::new("MainSp.java", main_src)])
        .expect("sourcepath compilation should succeed");
}
