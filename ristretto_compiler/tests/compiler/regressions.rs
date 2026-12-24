//! Execution, rejection and API regression tests.
#[path = "backend_correctness.rs"]
mod backend_correctness;
#[path = "compiler_correctness.rs"]
mod compiler_correctness;
#[path = "conformance.rs"]
mod conformance;
#[path = "javac_compatibility.rs"]
mod javac_compatibility;
#[path = "native_backend.rs"]
mod native_backend;
use crate::harness::{
    assert_both_reject, assert_both_reject_multi, assert_compiles_ok, compile_and_run_jvm,
    openjdk_25_home, run_differential, shared_classpath,
};
use ristretto_compiler::{
    Compiler, CompilerOptions, Error, Interner, SourceUnit, SourceVersion, Symbol, TextSize,
    Workspace,
};
use std::{fs, io::Write, path::Path, process::Command};

fn run(source: &str, expected: &str) {
    if let Some(out) = compile_and_run_jvm(&[("Main.java", source)], "Main") {
        assert_eq!(out.trim(), expected);
    }
}

fn main_body(body: &str, expected: &str) {
    run(
        &format!(
            "import java.util.*; class Main {{ public static void main(String[] args) throws Exception {{ {body} }} }}"
        ),
        expected,
    );
}

#[test]
fn accessible_inherited_method_owner() {
    main_body(
        r#"StringBuilder b = new StringBuilder("hello"); System.out.println(b.length());"#,
        "5",
    );
}

#[test]
fn declared_constant_type() {
    run(
        "class Main { static final long F = 1; public static void main(String[] a){ final long n = 1; Long b = n; System.out.println(n << 35); System.out.println(F << 35); System.out.println(b); }}",
        "34359738368\n34359738368\n1",
    );
}

#[test]
fn wildcard_writes() {
    for t in ["?", "? extends Number", "? super Integer"] {
        assert_both_reject(
            "capture",
            "Main.java",
            &format!("import java.util.*; class Main {{ void f(List<{t}> x) {{ x.add(1.0); }} }}"),
        );
    }
    assert_compiles_ok(&[(
        "Main.java",
        "import java.util.*; class Main { void f(List<? super Integer> x, List<?> y) { x.add(1); y.add(null); } }",
    )]);
}

#[test]
fn labeled_continue() {
    main_body(
        "outer: for (int x : new int[]{1,2,3}) { if (x == 2) continue outer; System.out.print(x); } int i=0; loop: do { i++; if(i==1) continue loop; System.out.print(i); } while(i<2);",
        "132",
    );
}

#[test]
fn iterable_widening() {
    main_body("for(long n : List.of(1,2)) System.out.print(n);", "12");
}

#[test]
fn method_reference_returns() {
    assert_both_reject(
        "return type",
        "Main.java",
        "import java.util.function.*; class Main { Function<String,String> f=String::length; }",
    );
    main_body(
        r#"java.util.function.ToLongFunction<String> f=String::length; System.out.print(f.applyAsLong("hi"));"#,
        "2",
    );
}

#[test]
fn module_exports() {
    for (import, ty) in [
        ("import jdk.internal.misc.*;", "Unsafe"),
        ("import jdk.internal.misc.Unsafe;", "Unsafe"),
        ("", "jdk.internal.misc.Unsafe"),
    ] {
        assert_both_reject(
            "exports",
            "Main.java",
            &format!("{import} class Main {{ Object o={ty}.class; }}"),
        );
    }
}

#[test]
fn method_bodies() {
    for src in [
        "class Main { int f(); }",
        "abstract class Main { abstract int f(){return 1;} }",
        "class Main { native void f(){} }",
        "interface Main { static void f(); }",
    ] {
        assert_both_reject("method body", "Main.java", src);
    }
}

#[test]
fn annotation_constant() {
    run(
        "import java.lang.annotation.*; @Retention(RetentionPolicy.RUNTIME) @interface Foo { int value(); } @Foo(Integer.MAX_VALUE) class Main { public static void main(String[] args){System.out.print(Main.class.getAnnotation(Foo.class).value());} }",
        "2147483647",
    );
    assert_both_reject(
        "annotation argument",
        "Main.java",
        "@interface Foo { int value(); } @Foo(Main.i) class Main { static int i=1; }",
    );
}

#[test]
fn binary_compatible_enum_reordering() {
    let Some(home) = openjdk_25_home() else {
        return;
    };
    let mut classes=assert_compiles_ok(&[("E.java","enum E { A,B }"),("Main.java","class Main { public static void main(String[] args){ switch(E.A){ case A: System.out.print(1); break; case B: System.out.print(2); } } }")]).expect("compile client");
    classes.extend(assert_compiles_ok(&[("E.java", "enum E { B,A }")]).expect("recompile enum"));
    let dir = tempfile::tempdir().expect("dir");
    for (name, bytes) in classes {
        fs::write(dir.path().join(format!("{name}.class")), bytes).expect("class");
    }
    let out = Command::new(ristretto_test_util::jdk::tool_path(home, "java"))
        .current_dir(dir.path())
        .args(["-XX:-UsePerfData", "-Xverify:all", "-cp", ".", "Main"])
        .output()
        .expect("java");
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"1");
}

#[test]
fn static_assertions() {
    run(
        "class Main { static { assert true; Runnable f=()->{assert true;}; f.run(); } public static void main(String[] args){System.out.print(1);} }",
        "1",
    );
}

#[test]
fn illegal_switch_labels() {
    for label in ["i", r#""a""#] {
        assert_both_reject(
            "case",
            "Main.java",
            &format!("class Main {{ void f(int i) {{ switch(1) {{ case {label}: break; }} }} }}"),
        );
    }
}

#[test]
fn release_switch_labels() {
    for label in ["String s", "null"] {
        assert_both_reject_multi(
            "release",
            &[(
                "Main.java",
                &format!(
                    "class Main {{ void f(Object o) {{ switch(o) {{ case {label} -> {{}} default -> {{}} }} }} }}"
                ),
            )],
            SourceVersion::Java17,
            Some(SourceVersion::Java17),
        );
    }
}

#[test]
fn unlabeled_break() {
    main_body(
        "for(int i=0;i<2;i++){ label:{ if(i==0) break; } System.out.print(i); }",
        "",
    );
}

#[test]
fn record_null_component() {
    run(
        "record R(String s){} class Main {public static void main(String[] args){ Object r=new R(null); if (r instanceof R(var x)) System.out.print(x==null); }}",
        "true",
    );
}

#[test]
fn record_accessor_exception() {
    run(
        "record R(String s){ public String s(){throw new IllegalStateException();} } class Main {public static void main(String[] args){ Object r=new R(null); try { if (r instanceof R(var x)) System.out.print(x); } catch (MatchException e) {System.out.print(e.getCause() instanceof IllegalStateException);} }}",
        "true",
    );
}

#[test]
fn null_enclosing_instance() {
    run(
        "class Main { class Inner { Inner(int i){} } public static void main(String[] args){ Main m=null; int i=0; try{m.new Inner(++i);}catch(NullPointerException e){System.out.print(i);} try{m.new Inner(++i){};}catch(NullPointerException e){System.out.print(i);} }}",
        "00",
    );
}

#[test]
fn varargs_reference() {
    run(
        r#"import java.util.function.*; class Main {static String join(String... a){return a[0];} public static void main(String[] args){Function<String,String> f=Main::join; System.out.print(f.apply("ok"));}}"#,
        "ok",
    );
}

#[test]
fn inner_reference() {
    run(
        "import java.util.function.*; class Main { class Inner {} void test(){Supplier<Inner> f=Inner::new; System.out.print(f.get()!=null);} public static void main(String[] a){new Main().test();}}",
        "true",
    );
}

#[test]
fn super_reference() {
    run(
        r#"import java.util.function.*; class Base {String get(){return "base";}} interface I {default String name(){return "I";}} class Main extends Base implements I {String get(){return "main";} void test(){ Supplier<String> f=super::get; Supplier<String> g=I.super::name; System.out.print(f.get()+g.get());} public static void main(String[] a){new Main().test();}}"#,
        "baseI",
    );
}

#[test]
fn serializable_lambda() {
    run(
        "import java.io.*; interface Task extends Runnable,Serializable {} class Main {public static void main(String[] args) throws Exception {int n=args.length+7; Task t=()->System.out.print(n); ByteArrayOutputStream b=new ByteArrayOutputStream(); new ObjectOutputStream(b).writeObject(t); Task u=(Task)new ObjectInputStream(new ByteArrayInputStream(b.toByteArray())).readObject(); u.run();}}",
        "7",
    );
}

#[test]
fn enclosing_parameter_metadata() {
    run_differential(
        &[(
            "Main.java",
            "class Main { class Inner {Inner(int x){} } public static void main(String[] args){for(java.lang.reflect.Parameter p:Inner.class.getDeclaredConstructors()[0].getParameters()) System.out.println(p.getName()+p.isImplicit()+p.isSynthetic());}}",
        )],
        "Main",
        SourceVersion::Java25,
        &["-parameters"],
        |o| o.parameters = true,
    );
}

#[test]
fn canonical_record_names() {
    run(
        "record Pair(int x,int y){} record Other(int z){Other{}} class Main {public static void main(String[] a){System.out.print(Pair.class.getDeclaredConstructors()[0].getParameters()[0].getName()); System.out.print(Other.class.getDeclaredConstructors()[0].getParameters()[0].getName());}}",
        "xz",
    );
}

#[test]
fn parameter_annotations() {
    run(
        "import java.lang.annotation.*; @Retention(RetentionPolicy.RUNTIME) @interface Foo {} class Main {public static void main(@Foo String[] a){System.out.print(Main.class.getDeclaredMethods()[0].getParameterAnnotations()[0].length);}}",
        "1",
    );
}

#[test]
fn unresolved_annotation() {
    assert_both_reject("unknown", "Main.java", "@Unknown class Main {}");
}

#[test]
fn unmatched_override() {
    assert_both_reject(
        "override",
        "Main.java",
        "class Main { @Override public void fake(){} }",
    );
}

#[test]
fn narrow_then_box() {
    main_body(
        "Byte b=1; Short s=2; Character c=65; System.out.print(b+s+c);",
        "68",
    );
}

#[test]
fn lone_surrogates() {
    main_body(
        r#"System.out.println((int)'\uD800'); System.out.print((int)"\uDC00".charAt(0));"#,
        "55296\n56320",
    );
}

#[test]
fn unicode_backslash() {
    main_body(r#"System.out.print("\u005c\u006e".length());"#, "1");
}

#[test]
fn scoped_symbols() {
    let interner = Interner::new();
    let foo = interner.intern("Foo");
    assert_ne!(foo, Symbol::OBJECT);
    assert_eq!(foo.to_string(), "Foo");
}

#[test]
fn workspace_type_references() {
    let Some(cp) = shared_classpath() else { return };
    let mut ws = Workspace::with_classpath(CompilerOptions::default(), cp);
    ws.set_file("A.java", "class A {static int n;}");
    let source = "class B { A field; void f(A a){int i=A.n;} }";
    ws.set_file("B.java", source);
    let analysis = ws.analysis();
    let file = analysis.file_id(Path::new("B.java")).expect("id");
    for (index, _) in source.match_indices('A') {
        assert_eq!(
            analysis
                .references(file, TextSize::try_from(index).expect("offset"))
                .len(),
            4
        );
    }
}

#[test]
fn memory_no_headers() {
    let Some(cp) = shared_classpath() else { return };
    let dir = tempfile::tempdir().expect("dir");
    let headers = dir.path().join("headers");
    let opts = CompilerOptions {
        header_output_dir: Some(headers.clone()),
        ..CompilerOptions::default()
    };
    Compiler::with_classpath(opts, cp)
        .compile_sources(&[SourceUnit::new(
            "Main.java",
            "class Main {native int foo();}",
        )])
        .expect("compile");
    assert!(!headers.exists());
}

#[test]
fn diagnostic_limits() {
    let Some(cp) = shared_classpath() else { return };
    let source = "class Main { Missing a; Undefined b; }";
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("Main.java");
    fs::write(&path, source).expect("source");
    let opts = CompilerOptions {
        max_errors: 1,
        source_files: vec![path],
        ..CompilerOptions::default()
    };
    let c = Compiler::with_classpath(opts, cp);
    for err in [
        c.compile_sources(&[SourceUnit::new("Main.java", source)])
            .expect_err("failure"),
        c.compile_files_fast_exit().expect_err("failure"),
    ] {
        let Error::CompilationFailed {
            error_count,
            rendered,
        } = err
        else {
            panic!("{err}")
        };
        assert_eq!(error_count, 2);
        assert_eq!(rendered.matches("error:").count(), 1, "{rendered}");
    }
}

fn file_options(dir: &Path) -> CompilerOptions {
    CompilerOptions {
        java_home: openjdk_25_home().cloned(),
        class_path: vec![dir.to_owned()],
        output_dir: Some(dir.to_owned()),
        source_files: vec![dir.join("Use.java")],
        ..CompilerOptions::default()
    }
}

#[test]
fn implicit_source_on_classpath() {
    if openjdk_25_home().is_none() {
        return;
    }
    let tmp = tempfile::tempdir().expect("dir");
    let dir = tmp.path();
    fs::write(dir.join("Use.java"), "class Use { Dep d; }").expect("use");
    fs::write(dir.join("Dep.java"), "class Dep {}").expect("dep");
    Compiler::new(file_options(dir))
        .expect("compiler")
        .compile_files()
        .expect("compile");
    assert!(dir.join("Dep.class").exists());
}

#[test]
fn newer_source() {
    let Some(classes) = assert_compiles_ok(&[("Dep.java", "class Dep {}")]) else {
        return;
    };
    let tmp = tempfile::tempdir().expect("dir");
    let dir = tmp.path();
    fs::write(dir.join("Dep.class"), &classes["Dep"]).expect("binary");
    fs::File::options()
        .write(true)
        .open(dir.join("Dep.class"))
        .expect("class")
        .set_modified(std::time::UNIX_EPOCH)
        .expect("time");
    fs::write(dir.join("Use.java"), "class Use { Dep d; }").expect("use");
    fs::write(dir.join("Dep.java"), "class Dep {int n;}").expect("dep");
    let opts = CompilerOptions {
        source_path: vec![dir.to_owned()],
        ..file_options(dir)
    };
    let out = Compiler::new(opts)
        .expect("compiler")
        .compile_files()
        .expect("compile");
    assert!(out.classes.contains_key("Dep"));
}

#[test]
fn module_graph() {
    let Some(home) = openjdk_25_home() else {
        return;
    };
    let opts = CompilerOptions {
        java_home: Some(home.clone()),
        limit_modules: vec!["java.base".into()],
        ..CompilerOptions::default()
    };
    let c = Compiler::new(opts).expect("compiler");
    assert!(
        c.compile_sources(&[SourceUnit::new(
            "Main.java",
            "class Main {java.sql.Connection c;}"
        )])
        .is_err()
    );
    let opts = CompilerOptions {
        java_home: Some(home.clone()),
        add_modules: vec!["nonexistent".into()],
        ..CompilerOptions::default()
    };
    assert!(
        Compiler::new(opts)
            .and_then(|c| c.compile_sources(&[SourceUnit::new("Main.java", "class Main {}")]))
            .is_err()
    );
}

#[test]
fn multi_release_archive() {
    let Some(root) = assert_compiles_ok(&[("Lib.java", "public class Lib {}")]) else {
        return;
    };
    let newer = assert_compiles_ok(&[("Lib.java", "public class Lib { public static int x; }")])
        .expect("versioned class");
    let tmp = tempfile::tempdir().expect("dir");
    let jar = tmp.path().join("lib.jar");
    let mut zip = zip::ZipWriter::new(fs::File::create(&jar).expect("file"));
    for (entry, bytes) in [
        (
            "META-INF/MANIFEST.MF",
            b"Manifest-Version: 1.0\r\nMulti-Release: true\r\n\r\n".as_slice(),
        ),
        ("Lib.class", &root["Lib"]),
        ("META-INF/versions/17/Lib.class", &newer["Lib"]),
    ] {
        zip.start_file(entry, zip::write::SimpleFileOptions::default())
            .expect("entry");
        zip.write_all(bytes).expect("write");
    }
    zip.finish().expect("jar");
    let opts = CompilerOptions {
        class_path: vec![jar],
        ..file_options(tmp.path())
    };
    let old = Compiler::new(CompilerOptions {
        release: Some(SourceVersion::Java11),
        ..opts.clone()
    })
    .expect("Java 11 compiler");
    let error = crate::harness::source_error(
        old.compile_sources(&[SourceUnit::new("Main.java", "class Main { int i=Lib.x; }")]),
    );
    assert!(error.contains("cannot find symbol"), "{error}");
    Compiler::new(opts)
        .expect("compiler")
        .compile_sources(&[SourceUnit::new("Main.java", "class Main { int i=Lib.x; }")])
        .expect("versioned class");
}

#[test]
fn warning_limits() {
    let Some(cp) = shared_classpath() else { return };
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("Main.java");
    let source = "import java.util.*; class Main { void f(){List<String> a=new ArrayList(); List<String> b=new ArrayList();} }";
    fs::write(&path, source).expect("source");
    let mut opts =
        CompilerOptions::parse_javac_args(&["-Xlint:unchecked", "-Xmaxwarns", "1"]).expect("args");
    opts.source_files.push(path);
    let c = Compiler::with_classpath(opts, cp);
    let out = c
        .compile_sources(&[SourceUnit::new("Main.java", source)])
        .expect("compile");
    assert_eq!(out.diagnostics.len(), 2);
    for text in [
        out.rendered_diagnostics,
        c.compile_files_fast_exit().expect("compile files"),
    ] {
        assert_eq!(text.matches("warning:").count(), 1, "{text}");
    }
}

#[test]
fn explicit_export_and_readability() {
    let Some(home) = openjdk_25_home() else {
        return;
    };
    let mut opts = CompilerOptions::parse_javac_args(&[
        "--add-exports",
        "java.base/jdk.internal.misc=ALL-UNNAMED",
    ])
    .expect("args");
    opts.java_home = Some(home.clone());
    let c = Compiler::new(opts).expect("compiler");
    c.compile_sources(&[SourceUnit::new(
        "Main.java",
        "import jdk.internal.misc.Unsafe; class Main {Unsafe f;}",
    )])
    .expect("export override");
    let main = SourceUnit::new(
        "p/Main.java",
        "package p; class Main {java.sql.Connection c;}",
    );
    let Some(cp) = shared_classpath() else { return };
    let c = Compiler::with_classpath(CompilerOptions::default(), cp);
    c.compile_sources(&[
        SourceUnit::new("module-info.java", "module demo { requires java.sql; }"),
        main.clone(),
    ])
    .expect("readable");
    assert!(
        c.compile_sources(&[SourceUnit::new("module-info.java", "module demo {}"), main])
            .is_err()
    );
}

#[test]
fn varargs_reference_modes() {
    run(
        r#"import java.util.function.*;
        class Main {
            static int sum(int base,int... ns){ for(int n:ns) base+=n; return base; }
            int count(String... values){ return values.length; }
            public static void main(String[] args) {
                IntBinaryOperator a=Main::sum;
                Function<String,Integer> b=new Main()::count;
                BiFunction<Main,String,Integer> c=Main::count;
                Function<String[],Integer> d=new Main()::count;
                Supplier<Integer> e=new Main()::count;
                System.out.print(a.applyAsInt(3,4));
                System.out.print(b.apply("x"));
                System.out.print(c.apply(new Main(),"y"));
                System.out.print(d.apply(new String[]{"x","y"}));
                System.out.print(e.get());
            }
        }"#,
        "71120",
    );
}

#[test]
fn retained_parameter_annotations() {
    use ristretto_classfile::attributes::Attribute;
    let Some(classes) = assert_compiles_ok(&[(
        "Main.java",
        "
        import java.lang.annotation.*;
        @Retention(RetentionPolicy.RUNTIME) @interface Live {}
        @interface Stored {}
        class Main {
            Main(int x, @Stored @Live String y){}
            void f(int x, @Stored @Live String y){}
        }
    ",
    )]) else {
        return;
    };
    let cf = ristretto_classfile::ClassFile::from_bytes(classes["Main"].as_slice()).expect("class");
    for method in &cf.methods {
        let mut kinds = 0;
        for attr in &method.attributes {
            let params = match attr {
                Attribute::RuntimeVisibleParameterAnnotations {
                    parameter_annotations,
                    ..
                } => {
                    kinds |= 1;
                    parameter_annotations
                }
                Attribute::RuntimeInvisibleParameterAnnotations {
                    parameter_annotations,
                    ..
                } => {
                    kinds |= 2;
                    parameter_annotations
                }
                _ => continue,
            };
            assert_eq!(params.len(), 2);
            assert_eq!(params[0].annotations.len(), 0);
            assert_eq!(params[1].annotations.len(), 1);
        }
        assert_eq!(kinds, 3);
    }
}

#[test]
fn surrogate_constants_and_escaped_backslashes() {
    run(
        r#"class Main {
        static final String S = "a"+'\uD800'+"b";
        public static void main(String[] a) {
            System.out.println((int)S.charAt(1));
            System.out.println("\\uD800".length());
            System.out.println((int)"\uD83D\uDE00".charAt(1));
        }
    }"#,
        "55296\n6\n56832",
    );
}

#[test]
fn qualified_source_exports_are_per_module() {
    let Some(cp) = shared_classpath() else { return };
    let c = Compiler::with_classpath(CompilerOptions::default(), cp);
    let mut units = vec![
        SourceUnit::new(
            "lib/module-info.java",
            "module lib { exports api to client; }",
        ),
        SourceUnit::new("lib/api/Api.java", "package api; public class Api {}"),
        SourceUnit::new("client/module-info.java", "module client { requires lib; }"),
        SourceUnit::new(
            "client/client/Use.java",
            "package client; public class Use { api.Api a; }",
        ),
    ];
    c.compile_sources(&units).expect("exported to client");
    units.push(SourceUnit::new(
        "other/module-info.java",
        "module other { requires lib; }",
    ));
    units.push(SourceUnit::new(
        "other/other/Other.java",
        "package other; public class Other { api.Api a; }",
    ));
    assert!(c.compile_sources(&units).is_err());
}

#[test]
fn inherited_method_reference_owner() {
    main_body(
        r#"StringBuilder b=new StringBuilder("hello");
        java.util.function.IntSupplier bound=b::length;
        java.util.function.ToIntFunction<StringBuilder> unbound=StringBuilder::length;
        System.out.print(bound.getAsInt()+unbound.applyAsInt(b));"#,
        "10",
    );
}

#[test]
fn illegal_method_modifiers() {
    for source in [
        "class Main { abstract int f(); }",
        "abstract class Main { static abstract void f(); }",
        "interface Main { static native void f(); }",
        "class Main { default int f(){return 0;} }",
    ] {
        assert_both_reject("modifiers", "Main.java", source);
    }
}

#[test]
fn enum_case_requires_enum_constant() {
    assert_both_reject(
        "enum case",
        "Main.java",
        "enum E { A; static E other=A; } class Main {void f(E e){switch(e){case other: break;}}}",
    );
}

#[test]
fn type_use_import_and_local() {
    let Some(cp) = shared_classpath() else { return };
    let mut ws = Workspace::with_classpath(CompilerOptions::default(), cp);
    ws.set_file("p/A.java", "package p; public class A {}");
    let source = "import p.A; class B { A f(){ A a=new A(); return a; } }";
    ws.set_file("B.java", source);
    let analysis = ws.analysis();
    let file = analysis.file_id(Path::new("B.java")).expect("id");
    for (offset, _) in source.match_indices('A') {
        assert_eq!(
            analysis
                .references(file, TextSize::try_from(offset).expect("offset"))
                .len(),
            5
        );
    }
}

#[test]
fn captured_read_unboxes_upper_bound() {
    main_body(
        "List<? extends Integer> xs=List.of(7); long n=xs.get(0); System.out.print(n);",
        "7",
    );
}

#[test]
fn override_object_and_record_accessors() {
    assert_compiles_ok(&[(
        "Main.java",
        "interface Main { @Override int hashCode(); } record R(int n){ @Override public int n(){return n;} }",
    )]);
}

#[test]
fn module_limit_excludes_binary_lookup() {
    let Some(home) = openjdk_25_home() else {
        return;
    };
    let mut options =
        CompilerOptions::parse_javac_args(&["--limit-modules=java.base"]).expect("arguments");
    options.java_home = Some(home.clone());
    let c = Compiler::new(options).expect("compiler");
    assert!(c.classpath().has_class("java/lang/Object"));
    assert!(!c.classpath().has_class("java/sql/Connection"));
    assert!(c.classpath().load_class("java/sql/Connection").is_none());
}

mod review {
    use super::*;
    use parking_lot::Mutex;
    use ristretto_compiler::{AnnotationProcessorHost, FileId, ProcMode, ast::CompilationUnit};
    use std::sync::Arc;

    fn reject(src: &str) {
        assert_both_reject("invalid source", "Main.java", src);
    }

    #[test]
    fn single_inferred_bound() {
        reject(r#"class Main {static <V extends Number> void f(V v){} void g(){f("x");}}"#);
    }
    #[test]
    fn inherited_bridge() {
        run(
            r#"import java.util.function.*; class A{public String get(){return "hi";}} class Main extends A implements Supplier<String>{public static void main(String[] args){Supplier<String> s=new Main();System.out.print(s.get());}}"#,
            "hi",
        );
    }
    #[test]
    fn resolved_field_writes() {
        run(
            "class Main{static int x; int y; {y=3;y+=4;y++;} Main(int y){} static void f(){try{int x=1;return;}finally{x=2;x+=3;x++;}}public static void main(String[] a){f();System.out.print(x+new Main(0).y);}}",
            "14",
        );
    }
    #[test]
    fn field_lambda_capture() {
        run(
            "import java.util.function.*;class Main{int x=7;IntSupplier y=()->x;Main(int x){}public static void main(String[] args){System.out.print(new Main(1).y.getAsInt());}}",
            "7",
        );
    }
    #[test]
    fn folded_concat() {
        run(
            r#"class A{static final int K=1;static{System.out.print("bad");}}class Main{public static void main(String[] args){System.out.print("xx"+A.K+args.length);}}"#,
            "xx10",
        );
    }
    #[test]
    fn accessible_field_owner() {
        if let Some(out) = compile_and_run_jvm(
            &[
                (
                    "p/B.java",
                    "package p; class A{public int f=1; public static int g=2;}public class B extends A{}",
                ),
                (
                    "Main.java",
                    "class Main{public static void main(String[] a){p.B b=new p.B();b.f++;p.B.g+=3;System.out.print(b.f+p.B.g);}}",
                ),
            ],
            "Main",
        ) {
            assert_eq!(out, "7");
        }
    }
    #[test]
    fn direct_interface_super() {
        run(
            "interface I{default int a(){return 1;}}interface J extends I{}class Main implements J{int b(){return J.super.a();}public static void main(String[] args){System.out.print(new Main().b());}}",
            "1",
        );
    }
    #[test]
    fn polymorphic_cast() {
        run(
            "import java.lang.invoke.*;class Main{public static void main(String[] args)throws Throwable{MethodHandle h=MethodHandles.identity(int.class);int x=(int)h.invokeExact(42);System.out.print(x);}}",
            "42",
        );
    }
    #[test]
    fn object_switch_target() {
        main_body(
            "Object o=switch(args.length){case 0->1;default->2.5;};System.out.print(o.getClass().getName());",
            "java.lang.Integer",
        );
    }
    #[test]
    fn intersection_runtime() {
        main_body(
            r#"Object o="s";try{Object a=(CharSequence & Runnable)o;}catch(ClassCastException e){System.out.print(1);}"#,
            "1",
        );
    }
    #[test]
    fn invalid_instanceof() {
        for e in [
            "42 instanceof String",
            "x instanceof Missing m",
            "x instanceof Missing",
            r#""abc" instanceof Integer"#,
        ] {
            reject(&format!("class Main{{boolean f(Object x){{return {e};}}}}"));
        }
    }
    #[test]
    fn type_as_value() {
        for e in ["String", "java.lang.String"] {
            reject(&format!("class Main{{ Object o={e}; }}"));
        }
    }
    #[test]
    fn early_construction() {
        for e in [
            "go();",
            "int i=x;",
            "this.go();",
            "x++;",
            "Runnable r=()->go();",
            "this.y=3;",
        ] {
            reject(&format!(
                "class Main{{int x; int y=2;void go(){{}} Main(){{{e}super();}}}}"
            ));
        }
        assert_compiles_ok(&[(
            "Main.java",
            "class Main{final int x;Main(int n){this.x=n;super();}}",
        )]);
    }
    #[test]
    fn module_services() {
        let Some(classes) = assert_compiles_ok(&[
            (
                "module-info.java",
                "import p.A; module demo {exports p; uses A.S; provides A.S with A.Impl;}",
            ),
            (
                "p/A.java",
                "package p; public class A{public interface S{}public static class Impl implements S{public Impl(){}}}",
            ),
        ]) else {
            return;
        };
        let dir = tempfile::tempdir().expect("module output");
        for (name, data) in &classes {
            let file = dir.path().join(format!("{}.class", name.replace('.', "/")));
            fs::create_dir_all(file.parent().expect("module root")).expect("module directory");
            fs::write(file, data).expect("module class");
        }
        let java = ristretto_test_util::jdk::tool_path(openjdk_25_home().expect("JDK"), "java");
        let output = Command::new(java)
            .arg("-XX:-UsePerfData")
            .arg("--module-path")
            .arg(dir.path())
            .args(["--describe-module", "demo"])
            .output()
            .expect("load module");
        assert!(output.status.success(), "{output:?}");
        let description = String::from_utf8_lossy(&output.stdout);
        assert!(
            description.contains("uses p.A$S")
                && description.contains("provides p.A$S with p.A$Impl"),
            "{description}"
        );
        let bytes = &classes["module-info"];
        for s in ["p/A$S", "p/A$Impl"] {
            assert!(bytes.windows(s.len()).any(|w| w == s.as_bytes()));
        }
    }
    #[test]
    fn invalid_module_service() {
        assert_both_reject("uses", "module-info.java", "module demo {uses Missing;}");
    }
    #[test]
    fn parameterized_override() {
        reject(
            "import java.util.*;interface I{List<String> f();}class Main implements I{public List<Integer> f(){return null;}}",
        );
    }
    #[test]
    fn handler_stack() {
        main_body(
            "int j=12+switch(args.length){case 0->{try{yield 1;}catch(RuntimeException e){yield -1;}}default->0;};System.out.print(j);",
            "13",
        );
    }
    #[test]
    fn handler_stack_caught() {
        main_body(
            "System.out.print(5L+switch(args.length){case 0->{try{yield 1/args.length;}catch(RuntimeException e){yield -1;}}default->0;});",
            "4",
        );
    }
    #[test]
    fn intersection_lambda() {
        main_body(
            "Runnable r=(Runnable & Cloneable)()->{};System.out.print(r instanceof Cloneable);",
            "true",
        );
    }
    #[test]
    fn repeated_annotations() {
        run(
            "import java.lang.annotation.*;@Retention(RetentionPolicy.RUNTIME) @Repeatable(As.class) @interface A{int value();}@Retention(RetentionPolicy.RUNTIME) @interface As{A[] value();}@A(1) @A(2) class Main{public static void main(String[] args){System.out.print(Main.class.getAnnotationsByType(A.class)[1].value());}}",
            "2",
        );
    }
    #[test]
    fn duplicate_annotations() {
        reject("@interface A{} @A @A class Main{}");
    }
    #[test]
    fn record_annotations() {
        run(
            r#"import java.lang.annotation.*;@Retention(RetentionPolicy.RUNTIME) @interface A{} @Target(ElementType.RECORD_COMPONENT) @Retention(RetentionPolicy.RUNTIME) @interface B{} record R(@A @B int x){} class Main{public static void main(String[] args)throws Exception{System.out.print(R.class.getRecordComponents()[0].isAnnotationPresent(A.class));System.out.print(R.class.getRecordComponents()[0].isAnnotationPresent(B.class));System.out.print(R.class.getDeclaredField("x").isAnnotationPresent(A.class));System.out.print(R.class.getDeclaredField("x").isAnnotationPresent(B.class));System.out.print(R.class.getDeclaredMethod("x").isAnnotationPresent(A.class));System.out.print(R.class.getDeclaredConstructors()[0].getParameters()[0].isAnnotationPresent(A.class));}}"#,
            "truetruetruefalsetruetrue",
        );
    }
    #[test]
    fn constructor_placement() {
        for src in [
            "class Main{Main(){super();super();}}",
            "class Main{void f(){super();}}",
            "class Main{Main(){if(true)super();}}",
        ] {
            reject(src);
        }
        assert_both_reject_multi(
            "early",
            &[("Main.java", "class Main{Main(){int x=1;super();}}")],
            SourceVersion::Java21,
            Some(SourceVersion::Java21),
        );
    }
    #[test]
    fn delegation_cycle() {
        for c in ["Main(){this();}", "Main(){this(1);}Main(int n){this();}"] {
            reject(&format!("class Main{{{c}}}"));
        }
    }
    #[test]
    fn static_this_super() {
        for e in ["Main.this", "super.toString()"] {
            reject(&format!("class Main{{static Object f(){{return {e};}}}}"));
        }
        reject("class Main{static class X{Object f(){return Main.this;}}}");
    }
    #[test]
    fn void_concat() {
        reject(r#"class Main{void f(){}String s=""+f();}"#);
    }
    #[test]
    fn nonarray_braces() {
        reject("class Main{int i={1,2};}");
    }
    #[test]
    fn nonreifiable_array() {
        reject("class Main{Object o=new java.util.ArrayList<String>[4];}");
        reject("class Main{<U>Object f(){return new U[1];}}");
        assert_compiles_ok(&[(
            "Main.java",
            "class Main{Object o=new java.util.List<?>[2];}",
        )]);
    }
    #[test]
    fn missing_yield() {
        for labels in [
            "case 1 -> {} default -> 2;",
            "case 1: yield 2;default: breakHere();",
        ] {
            reject(&format!(
                "class Main{{void breakHere(){{}}int f(int i){{return switch(i){{{labels}}};}}}}"
            ));
        }
    }
    #[test]
    fn dominated_pattern() {
        for pat in ["CharSequence", "String"] {
            reject(&format!(
                "class Main{{void f(Object o){{switch(o){{case {pat} c -> {{}}case String s -> {{}}default -> {{}}}}}}}}"
            ));
        }
        assert_compiles_ok(&[(
            "Main.java",
            "class Main{void f(Object o){switch(o){case CharSequence c when c.length()>1 -> {} case String s -> {} default -> {}}}}",
        )]);
    }
    #[test]
    fn switch_overload() {
        main_body(
            "System.out.println(switch(args.length){case 0->{yield 1;}default->2;});",
            "1",
        );
    }
    #[test]
    fn default_conflict() {
        reject(
            "interface A{default int f(){return 1;}}interface B{default int f(){return 2;}}class Main implements A,B{}",
        );
        assert_compiles_ok(&[(
            "Main.java",
            "interface A{default int f(){return 1;}}interface B extends A{default int f(){return 2;}}class Main implements A,B{}",
        )]);
    }
    #[test]
    fn override_exception() {
        reject("interface I{void f();}class Main implements I{public void f() throws Exception{}}");
    }
    #[test]
    fn throws_nonthrowable() {
        for s in [
            "void f() throws String{}",
            "Main() throws String{}",
            "abstract <E> void f() throws E;",
        ] {
            reject(&format!("abstract class Main{{{s}}}"));
        }
    }
    #[test]
    fn illegal_catches() {
        for c in [
            "catch(Exception e){}catch(RuntimeException e){}",
            "catch(java.io.IOException e){}",
            "catch(IllegalArgumentException|RuntimeException e){}",
        ] {
            reject(&format!("class Main{{void f(){{try{{}}{c}}}}}"));
        }
    }
    #[test]
    fn abrupt_finally() {
        run(
            "class Main{static int f(){try{throw new java.io.IOException();}finally{return 3;}}public static void main(String[] a){System.out.print(f());}}",
            "3",
        );
    }
    #[test]
    fn long_branches() {
        main_body(
            &format!(
                "int x=0;if(args.length==0){{{}}}System.out.print(x);",
                "x++;".repeat(11000)
            ),
            "11000",
        );
    }
    #[test]
    fn constant_string_equality() {
        assert_compiles_ok(&[(
            "Main.java",
            r#"@interface A{boolean value();}@A("a"=="a" && "b"!="a")class Main{}"#,
        )]);
    }
    #[test]
    fn conditional_narrowing() {
        reject("class Main{boolean b;byte x=b?1:2;}");
        assert_compiles_ok(&[("Main.java", "class Main{byte x=true?1:2;}")]);
    }
    #[test]
    fn initializer_metadata() {
        run(
            "class Main{Object x=new Object(){};public static void main(String[] args){System.out.print(new Main().x.getClass().getEnclosingConstructor()==null);}}",
            "true",
        );
    }

    #[test]
    fn unrelated_source() {
        if openjdk_25_home().is_none() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::write(
            dir.join("Use.java"),
            "class Use {int f(int x){return x;} int g(String y){return y.length();}}",
        )
        .unwrap();
        for name in ["x", "y"] {
            fs::write(dir.join(format!("{name}.java")), "invalid").unwrap();
        }
        Compiler::new(file_options(dir))
            .unwrap()
            .compile_files()
            .unwrap();
    }
    #[test]
    fn annotation_nested_sources() {
        if openjdk_25_home().is_none() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::create_dir_all(dir.join("p")).unwrap();
        fs::write(
            dir.join("Use.java"),
            "package p; @Marker class Use{Outer.Inner i;}",
        )
        .unwrap();
        fs::write(dir.join("p/Marker.java"), "package p; @interface Marker{}").unwrap();
        fs::write(
            dir.join("p/Outer.java"),
            "package p; class Outer{static class Inner{}}",
        )
        .unwrap();
        Compiler::new(file_options(dir))
            .unwrap()
            .compile_files()
            .unwrap();
        assert!(dir.join("p/Marker.class").is_file() && dir.join("p/Outer$Inner.class").is_file());
    }
    #[test]
    fn patch_module() {
        if openjdk_25_home().is_none() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let patch = dir.join("patch");
        fs::create_dir_all(patch.join("java/lang")).unwrap();
        fs::write(
            patch.join("java/lang/Extra.java"),
            "package java.lang;public class Extra{}",
        )
        .unwrap();
        fs::write(dir.join("Use.java"), "class Use{java.lang.Extra e;}").unwrap();
        let mut opts = file_options(dir);
        opts.patch_modules.insert("java.base".into(), vec![patch]);
        Compiler::new(opts).unwrap().compile_files().unwrap();
    }
    #[test]
    fn system_image() {
        for value in ["none", "no-such-jdk-image"] {
            let result = CompilerOptions::parse_javac_args(&["--system", value])
                .and_then(Compiler::new)
                .and_then(|c| {
                    c.compile_sources(&[SourceUnit::new("Main.java", "class Main{String s;}")])
                });
            assert!(result.is_err(), "{value}");
        }
    }
    #[test]
    fn jni_floats() {
        if openjdk_25_home().is_none() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::write(
            dir.join("Use.java"),
            "class Use{static final float F=1.0f;static final double D=2.0; static final double INF=1.0/0.0; static final float NAN=0.0f/0.0f; native void f();}",
        )
        .unwrap();
        let mut opts = file_options(dir);
        opts.header_output_dir = Some(dir.to_owned());
        Compiler::new(opts).unwrap().compile_files().unwrap();
        let h = fs::read_to_string(dir.join("Use.h")).unwrap();
        assert!(
            h.contains("Use_F 1.0f")
                && h.contains("Use_D 2.0")
                && h.contains("Use_INF (1.0/0.0)")
                && h.contains("Use_NAN (0.0f/0.0f)"),
            "{h}"
        );
    }
    #[derive(Debug, Default)]
    struct Rounds {
        ids: Mutex<Vec<FileId>>,
        workers: Mutex<Vec<usize>>,
    }
    impl AnnotationProcessorHost for Rounds {
        fn process_round(
            &self,
            units: &[CompilationUnit],
            _: &CompilerOptions,
        ) -> ristretto_compiler::Result<Vec<SourceUnit>> {
            let mut ids = self.ids.lock();
            ids.extend(units.iter().map(|u| u.file_id));
            self.workers.lock().push(rayon::current_num_threads());
            Ok(match ids.len() {
                1 => vec![SourceUnit::new("B.java", "class B{C c;}")],
                2 => vec![SourceUnit::new("C.java", "class C{}")],
                _ => vec![],
            })
        }
    }
    #[test]
    fn full_rounds() {
        for files in [false, true] {
            let Some(cp) = shared_classpath() else {
                return;
            };
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            let host = Arc::new(Rounds::default());
            let c =
                Compiler::with_classpath(file_options(dir), cp).with_annotation_host(host.clone());
            let out = if files {
                fs::write(dir.join("Use.java"), "class Use{B b;}").unwrap();
                c.compile_files()
            } else {
                c.compile_sources(&[SourceUnit::new("Use.java", "class Use{B b;}")])
            }
            .unwrap();
            assert!(out.classes.contains_key("C"));
            assert_eq!(*host.ids.lock(), [FileId(0), FileId(1), FileId(2)]);
        }
    }
    #[test]
    fn round_ids() {
        let Some(cp) = shared_classpath() else {
            return;
        };
        let host = Arc::new(Rounds::default());
        let opts = CompilerOptions {
            proc_mode: ProcMode::Only,
            ..CompilerOptions::default()
        };
        Compiler::with_classpath(opts, cp)
            .with_annotation_host(host.clone())
            .compile_sources(&[SourceUnit::new("A.java", "class A{}")])
            .unwrap();
        assert_eq!(*host.ids.lock(), [FileId(0), FileId(1), FileId(2)]);
    }
    #[test]
    fn configured_pool() {
        let Some(cp) = shared_classpath() else {
            return;
        };
        for threads in [1, 2] {
            let host = Arc::new(Rounds::default());
            let opts = CompilerOptions {
                threads,
                proc_mode: ProcMode::Only,
                ..CompilerOptions::default()
            };
            Compiler::with_classpath(opts, cp.clone())
                .with_annotation_host(host.clone())
                .compile_sources(&[SourceUnit::new("A.java", "class A{}")])
                .unwrap();
            assert_eq!(*host.workers.lock(), [threads; 3]);
        }
    }

    #[test]
    fn single_bound_rejects_object_and_wrong_type_arguments() {
        reject("class Main{<V extends Number> void f(V v){} void g(Object o){f(o);}}");
        reject("class Main{<V extends Comparable<String>> void f(V v){} void g(Integer n){f(n);}}");
        assert_compiles_ok(&[(
            "Main.java",
            "class Main{<V extends Comparable<V>> void f(V v){} void g(Integer n){f(n);}}",
        )]);
    }

    #[test]
    fn guarded_dominance_and_pattern_validation() {
        reject(
            "class Main{void f(Object o){switch(o){case CharSequence c when true -> {} case String s -> {} default -> {}}}}",
        );
        reject(
            "class Main{boolean f(Object o){return o instanceof String x && x instanceof Missing m;}}",
        );
    }

    #[test]
    fn backward_branch_and_switch_padding() {
        main_body(
            &format!(
                "int x=0;do{{switch(args.length){{case 0:x++;break;case 2:x+=2;break;default:break;}}{}}}while(x<11002);System.out.print(x);",
                "x++;".repeat(11000)
            ),
            "22002",
        );
    }

    #[test]
    fn handler_under_constructor_and_arguments() {
        run(
            r#"class Main{
            Main(double d, long l, float f, String s, int x){System.out.print(d+l+f+s+x);}
            public static void main(String[] a){
                new Main(1.5, 2L, 3.5f, ":", switch(a.length){
                    case 0 -> {try{yield 1/a.length;}catch(ArithmeticException e){yield 42;}}
                    default -> 0;});
            }}"#,
            "7.0:42",
        );
    }

    #[test]
    fn valid_early_field_assignment_executes() {
        run(
            "class Main{final int x; Main(int n){this.x=n;super();}public static void main(String[] a){System.out.print(new Main(42).x);}}",
            "42",
        );
    }

    #[test]
    fn catch_and_finally_propagation() {
        reject(
            "class Main{void f(){try{throw new java.io.IOException();}finally{System.out.print(1);}}}",
        );
        assert_compiles_ok(&[(
            "Main.java",
            "class Main{int f(){try{throw new IllegalArgumentException();}catch(RuntimeException e){throw new java.io.IOException();}finally{return 2;}}}",
        )]);
    }

    #[test]
    fn checked_exception_type_substitution() {
        reject(
            "interface I<E extends Exception>{void f()throws E;} class Main implements I<java.io.IOException>{public void f()throws Exception{}}",
        );
        assert_compiles_ok(&[(
            "Main.java",
            "interface I<E extends Exception>{void f()throws E;} class Main implements I<java.io.IOException>{public void f()throws java.io.FileNotFoundException{}}",
        )]);
    }

    #[test]
    fn patched_binary_ownership() {
        let Some(classes) =
            assert_compiles_ok(&[("p/Extra.java", "package p; public class Extra {}")])
        else {
            return;
        };
        let tmp = tempfile::tempdir().expect("patch");
        let dir = tmp.path();
        fs::create_dir_all(dir.join("p")).expect("package");
        fs::write(dir.join("p/Extra.class"), &classes["p.Extra"]).expect("patch class");
        let mut opts = CompilerOptions {
            java_home: openjdk_25_home().cloned(),
            ..CompilerOptions::default()
        };
        opts.patch_modules
            .insert("java.base".into(), vec![dir.to_owned()]);
        let cp = ristretto_compiler::ClassPathIndex::from_options(&opts).expect("classpath");
        let extra = cp.load_class("p/Extra").expect("patched binary");
        assert_eq!(extra.module_name.as_deref(), Some("java.base"));
    }

    #[derive(Debug)]
    struct BrokenGenerator;
    impl AnnotationProcessorHost for BrokenGenerator {
        fn process_round(
            &self,
            _: &[CompilationUnit],
            _: &CompilerOptions,
        ) -> ristretto_compiler::Result<Vec<SourceUnit>> {
            Ok(vec![SourceUnit::new(
                "Generated.java",
                "class Generated { int n = ; }",
            )])
        }
    }
    #[test]
    fn generated_file_diagnostics() {
        let Some(cp) = shared_classpath() else {
            return;
        };
        for proc_mode in [ProcMode::Only, ProcMode::Default] {
            let c = Compiler::with_classpath(
                CompilerOptions {
                    proc_mode,
                    ..CompilerOptions::default()
                },
                cp.clone(),
            )
            .with_annotation_host(Arc::new(BrokenGenerator));
            let Err(Error::CompilationFailed { rendered, .. }) =
                c.compile_sources(&[SourceUnit::new("Original.java", "class Original {}")])
            else {
                panic!("expected syntax error");
            };
            assert!(
                rendered.contains("Generated.java") && !rendered.contains("Original.java"),
                "{rendered}"
            );
        }
    }

    #[test]
    fn explicit_object_lambda_switch() {
        main_body(
            "java.util.function.Supplier<Object> s=()->switch(args.length){case 0->1;default->2.5;};System.out.print(s.get().getClass().getName());",
            "java.lang.Integer",
        );
    }

    #[test]
    fn direct_interface_super_reference() {
        run(
            "interface I{default int get(){return 42;}}interface J extends I{}class Main implements J{int read(){java.util.function.IntSupplier s=J.super::get;return s.getAsInt();}public static void main(String[] a){System.out.print(new Main().read());}}",
            "42",
        );
    }

    #[test]
    fn safe_parameterized_instanceof() {
        assert_compiles_ok(&[(
            "Main.java",
            "import java.util.*; class Main{boolean f(List<String> xs){return xs instanceof ArrayList<String>;}}",
        )]);
        reject(
            "import java.util.*;class Main{boolean f(Object x){return x instanceof List<String>;}}",
        );
    }

    #[test]
    fn dominance_with_constant_guard() {
        reject(
            "class Main{static final boolean ALWAYS=true; void f(Object x){switch(x){case CharSequence s when ALWAYS ->{}case String s ->{}default ->{}}}}",
        );
    }

    #[test]
    fn unavailable_qualified_receiver() {
        reject("class Main{Object f(){return Missing.this;}}");
    }

    #[test]
    fn inherited_incompatible_return() {
        reject(
            "import java.util.*;interface I{List<String> f();}class A{public List<Integer> f(){return null;}}class Main extends A implements I{}",
        );
    }
}

#[path = "codegen_review.rs"]
mod codegen_review;
