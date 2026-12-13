//! Compiler API, language and JVM regressions for the native backend.
use super::{file_options, run};
use crate::harness::{
    assert_both_reject, assert_compiles_ok, assert_compiles_with_version, openjdk_25_home,
    run_verified, run_verified_with_args, shared_classpath, shared_release_classpath, source_error,
};
use ristretto_compiler::{
    Compiler, CompilerOptions, SourceUnit, SourceVersion, TextSize, Workspace,
};
use std::{fs, path::Path};

#[test]
fn programmatic_release_controls_syntax_and_class_version() {
    let Some(cp) = shared_release_classpath(SourceVersion::Java11) else {
        return;
    };
    let opts = CompilerOptions {
        release: Some(SourceVersion::Java11),
        java_home: openjdk_25_home().cloned(),
        ..CompilerOptions::default()
    };
    for compiler in [
        Compiler::new(opts.clone()).expect("release compiler"),
        Compiler::with_classpath(opts, cp),
    ] {
        let out = compiler
            .compile_sources(&[SourceUnit::new("T.java", "class T {}")])
            .expect("Java 11");
        assert_eq!(&out.classes["T"][6..8], &55u16.to_be_bytes());
        let error = source_error(compiler.compile_sources(&[SourceUnit::new(
            "T.java",
            "class T { boolean test(Object x){return x instanceof String s;} }",
        )]));
        assert!(error.contains("instanceof"), "{error}");
    }
}

#[test]
fn inherited_protected_access_across_packages() {
    let Some(home) = openjdk_25_home() else {
        return;
    };
    let sources = [
        (
            "p/Base.java",
            "package p; public class Base { protected int n = 2; protected void add(int x) { n += x; } protected static int s = 1; }",
        ),
        (
            "Main.java",
            "class Main extends p.Base {
            class Inner { int f() { add(3); Main.this.n = n + s; return Main.this.n; } }
            public static void main(String[] a) { System.out.print(new Main().new Inner().f()); }
        }",
        ),
    ];
    for version in [SourceVersion::Java8, SourceVersion::Java25] {
        let classes = assert_compiles_with_version(&sources, version).expect("classes");
        assert_eq!(run_verified(home, &classes, "Main"), "6");
    }
}

#[test]
fn protected_access_uses_the_qualifying_subclass() {
    let sources = [
        (
            "p/Base.java",
            "package p; public class Base { protected int n = 2; protected void add(int x) { n += x; } }",
        ),
        (
            "Main.java",
            "class Main extends p.Base {
                class Inner extends p.Base {
                    void f() {
                        Main.this.add(2); Main.this.n++;
                        add(3); this.n++;
                        System.out.print(Main.this.n);
                        System.out.print(this.n);
                    }
                }
                public static void main(String[] args) { new Main().new Inner().f(); }
            }",
        ),
    ];
    if let Some(out) = crate::harness::compile_and_run_jvm(&sources, "Main") {
        assert_eq!(out, "56");
    }
}

#[test]
fn inherited_protected_binary_members() {
    run(
        "class Main extends java.util.ArrayList<String> {
        class Inner { int f(){ removeRange(0, 0); return modCount; } }
        public static void main(String[] a){ System.out.print(new Main().new Inner().f()); }
    }",
        "1",
    );
}

#[test]
fn protected_method_reference_preserves_virtual_dispatch() {
    let sources = [
        (
            "p/Base.java",
            "package p; public class Base { protected int get(){ return 1; } }",
        ),
        (
            "Main.java",
            "class Main extends p.Base {
            class Inner { java.util.function.IntSupplier ref() { return Main.this::get; } }
            public static void main(String[] args) {
                Main m = new Child();
                System.out.print(m.new Inner().ref().getAsInt());
            }
        }
        class Child extends Main { protected int get(){ return 2; } }",
        ),
    ];
    if let Some(out) = crate::harness::compile_and_run_jvm(&sources, "Main") {
        assert_eq!(out, "2");
    }
}

#[test]
fn protected_variable_arity_method_reference() {
    let sources = [
        (
            "p/Base.java",
            "package p; public class Base { protected int count(int... xs){ return xs.length; } }",
        ),
        (
            "Main.java",
            "class Main extends p.Base {
            class Inner { java.util.function.IntBinaryOperator ref() { return Main.this::count; } }
            public static void main(String[] args) {
                System.out.print(new Main().new Inner().ref().applyAsInt(4, 5));
            }
        }",
        ),
    ];
    if let Some(out) = crate::harness::compile_and_run_jvm(&sources, "Main") {
        assert_eq!(out, "2");
    }
}

#[test]
fn intersection_restores_verifier_type() {
    run(
        "interface I {} class A { int get(){return 7;} } class B extends A implements I {}
        class Main { public static void main(String[] args) {
            A a = new B(); System.out.print(((A & I) a).get());
            try { a = new A(); System.out.print(((A & I) a).get()); }
            catch (ClassCastException expected) { System.out.print(8); }
        }}",
        "78",
    );
}

#[test]
fn abstract_covariant_override_dispatches_through_parent() {
    run(
        r#"interface A { Object get(); } interface B extends A { String get(); }
        class Main { public static void main(String[] args) {
            B b = () -> "ok"; A a = b; System.out.print(a.get()); System.out.print(b.get());
        }}"#,
        "okok",
    );
}

#[test]
fn pre_default_method_target_has_no_concrete_interface_bridge() {
    let Some(home) = openjdk_25_home() else {
        return;
    };
    let classes = assert_compiles_with_version(&[("Main.java", "class Main {
        interface A { Object get(); } interface B extends A { String get(); }
        public static void main(String[] args) { System.out.print(B.class.getDeclaredMethods().length); }
    }")], SourceVersion::Java7).expect("classes");
    assert_eq!(run_verified(home, &classes, "Main"), "1");
}

#[test]
fn inherited_covariant_sam_bridges_both_orders() {
    for parents in ["A, B", "B, A"] {
        run(
            &r#"interface A { Object get(); } interface B { String get(); }
            interface C extends PARENTS {}
            class Main { public static void main(String[] args) {
                C c = () -> "abc"; A a = c; B b = c;
                System.out.print(a.get()); System.out.print(b.get().length());
            }}"#
            .replace("PARENTS", parents),
            "abc3",
        );
    }
}

#[test]
fn inherited_sam_method_reference_with_markers() {
    run(
        r#"interface A { Object get(); } interface B { String get(); }
        interface C extends A, B {} interface Marker {}
        class Main {
            static String s(){return "ok";}
            public static void main(String[] args){
                C c = (C & Marker & java.io.Serializable) Main::s;
                A a = c; B b = c;
                System.out.print(a.get()); System.out.print(b.get());
                System.out.print(c instanceof Marker);
                System.out.print(c instanceof java.io.Serializable);
            }
        }"#,
        "okoktruetrue",
    );
}

#[test]
fn binary_method_return_discovers_source_dependency() {
    let dep = "package p; public class B { public int f(){ return 42; } }";
    let Some(classes) = assert_compiles_ok(&[
        (
            "p/A.java",
            "package p; public class A { public static B make(){ return new B(); } public static B field; public static Unused unrelated; }",
        ),
        ("p/B.java", dep),
        ("p/Unused.java", "package p; class Unused {}"),
    ]) else {
        return;
    };
    let tmp = tempfile::tempdir().expect("dir");
    let dir = tmp.path();
    fs::create_dir_all(dir.join("p")).expect("binary package");
    fs::create_dir_all(dir.join("src/p")).expect("source package");
    fs::write(dir.join("p/A.class"), &classes["p.A"]).expect("binary");
    fs::write(dir.join("src/p/B.java"), dep).expect("dependency");
    fs::write(dir.join("src/p/Unused.java"), "broken").expect("unrelated source");
    fs::write(
        dir.join("Use.java"),
        "class Use { int f(){ return p.A.make().f(); } }",
    )
    .expect("source");
    let opts = CompilerOptions {
        source_path: vec![dir.join("src")],
        ..file_options(dir)
    };
    let out = Compiler::new(opts.clone())
        .expect("compiler")
        .compile_files()
        .expect("compile");
    assert!(out.classes.contains_key("p.B") && dir.join("p/B.class").exists());
    assert!(!out.classes.contains_key("p.A"));
    fs::remove_file(dir.join("p/B.class")).expect("remove implicit class");
    fs::write(
        dir.join("Use.java"),
        "class Use { int f(){ return p.A.field.f(); } }",
    )
    .expect("field source");
    Compiler::new(CompilerOptions {
        implicit_class_generation: false,
        ..opts
    })
    .expect("compiler")
    .compile_files()
    .expect("resolve field type with -implicit:none");
    assert!(!dir.join("p/B.class").exists());
}

#[test]
fn blank_final_qualified_read() {
    assert_both_reject(
        "uninitialized",
        "T.java",
        "class T { final int a; T(){ this.a = this.a + 1; } }",
    );
    assert_compiles_ok(&[(
        "T.java",
        "class T { final int a; T(T other){ this.a = other.a; int b = this.a; } }",
    )]);
}

#[test]
fn blank_final_lambda_read() {
    for read in ["a", "this.a"] {
        assert_both_reject(
            "uninitialized lambda",
            "T.java",
            &format!(
                "class T {{ final int a; T(){{ Runnable r = () -> System.out.println({read}); r.run(); a = 1; }} }}"
            ),
        );
    }
    assert_compiles_ok(&[(
        "T.java",
        "class T { final int a; T(){ a = 1; Runnable r = () -> System.out.println(this.a); } }",
    )]);
}

#[test]
fn equal_expanded_varargs_are_ambiguous() {
    assert_both_reject(
        "ambiguous varargs",
        "T.java",
        "class T { void f(int i, int... j){} void f(int... i){} void g(){f(1);} }",
    );
}

#[test]
fn functional_return_specificity() {
    run(
        "import java.util.function.*;
        class Main {
            static int f(ToIntFunction<String> g){return 1;}
            static int f(Function<String,Integer> g){return 2;}
            static Integer boxed(String s){return s.length();}
            public static void main(String[] args){
                System.out.print(f(String::length));
                System.out.print(f((String s) -> s.length()));
                System.out.print(f(Main::boxed));
                System.out.print(f((String s) -> { return boxed(s); }));
            }
        }",
        "1122",
    );
    assert_both_reject(
        "implicit lambda",
        "T.java",
        "import java.util.function.*; class T { void f(ToIntFunction<String> g){} void f(Function<String,Integer> g){} void g(){f(s -> s.length());} }",
    );
}

#[test]
fn resources_require_variable_access() {
    for expr in [
        "new ByteArrayInputStream(new byte[2])",
        "get()",
        "(r)",
        "arr[0]",
    ] {
        assert_both_reject(
            "resource",
            "T.java",
            &format!(
                "import java.io.*; class T {{ InputStream get(){{return null;}} void f(InputStream r, InputStream[] arr) throws Exception {{try ({expr}) {{}}}} }}"
            ),
        );
    }
    assert_compiles_ok(&[(
        "T.java",
        "import java.io.*; class T { final InputStream s = null; void f(InputStream r) throws Exception { try (r; this.s) {} } }",
    )]);
}

#[test]
fn cast_lint_respects_target_typing() {
    let Some(cp) = shared_classpath() else { return };
    let opts = CompilerOptions::parse_javac_args(&["-Xlint:cast", "-Werror"]).expect("options");
    let compiler = Compiler::with_classpath(opts, cp);
    compiler
        .compile_sources(&[SourceUnit::new(
            "T.java",
            "class T {
        void f(java.lang.invoke.MethodHandle h) throws Throwable {
            var r = (Runnable) () -> {};
            var m = (Runnable) r::run;
            int i = (int) h.invokeExact(1);
        }
    }",
        )])
        .expect("target-typing casts");
    let error = source_error(compiler.compile_sources(&[SourceUnit::new(
        "T.java",
        "class T { int f(int n){return (int)n;} }",
    )]));
    assert!(error.contains("redundant cast"), "{error}");
}

#[test]
fn local_and_anonymous_names_do_not_replace_declared_classes() {
    run(
        "class Main { public static void main(String[] args){
        class A { int f(){return 1;} }
        System.out.print(new A().f() + new Main$1A().f());
        Base b = new Base(){ int f(){return 2;} };
        System.out.print(b.f() + new Main$1().f());
    }}
    class Base { int f(){return 0;} }
    class Main$1A { int f(){return 5;} }
    class Main$1 { int f(){return 7;} }",
        "69",
    );
}

#[test]
fn enum_constant_bodies_respect_reserved_names() {
    run(
        "enum E { A, B { int f(){return 2;} }; int f(){return 1;} }
        class E$1 { int g(){return 3;} }
        class Main { public static void main(String[] args) {
            System.out.print(E.B.f() + new E$1().g());
        }}",
        "5",
    );
}

#[test]
fn workspace_visits_local_and_anonymous_members() {
    let Some(cp) = shared_classpath() else { return };
    let mut ws = Workspace::with_classpath(CompilerOptions::default(), cp);
    let src = "class T { int value; void f(){ class A { int f(){ return value; } } Object o = new Object(){ int x = value; }; } }";
    ws.set_file("T.java", src);
    let analysis = ws.analysis();
    let file = analysis.file_id(Path::new("T.java")).expect("id");
    let mut offsets = src
        .match_indices("value")
        .map(|(i, _)| TextSize::try_from(i).expect("offset"));
    let decl = offsets.next().expect("declaration");
    let def = analysis.definition_at(file, decl).expect("field");
    assert_eq!(analysis.references(file, decl).len(), 3);
    for offset in offsets {
        assert_eq!(analysis.definition_at(file, offset), Some(def));
        assert_eq!(
            analysis.type_at(file, offset).expect("type").to_string(),
            "int"
        );
    }
}

#[test]
fn legacy_assertion_class_literal() {
    let Some(home) = openjdk_25_home() else {
        return;
    };
    let classes = assert_compiles_with_version(
        &[(
            "Main.java",
            "class Main {
        public static void main(String[] args) { assert true; System.out.print(1); }
    }",
        )],
        SourceVersion::Java1_4,
    )
    .expect("classes");
    assert_eq!(
        run_verified_with_args(home, &classes, "Main", &["-ea"]),
        "1"
    );
}

#[test]
fn nested_assertions_follow_top_level_status() {
    let Some(home) = openjdk_25_home() else {
        return;
    };
    let classes = assert_compiles_ok(&[("Main.java", "class Main {
        static class Inner { static void f(){ assert false; } }
        public static void main(String[] args) {
            try { Inner.f(); System.out.print(0); } catch (AssertionError e) { System.out.print(1); }
        }
    }")]).expect("classes");
    assert_eq!(
        run_verified_with_args(home, &classes, "Main", &["-ea:Main"]),
        "1"
    );
    assert_eq!(
        run_verified_with_args(home, &classes, "Main", &["-ea:Main$Inner"]),
        "0"
    );
}
