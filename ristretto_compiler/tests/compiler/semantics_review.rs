//! Regression cases for generic invocation, hierarchy resolution and type checking.
use crate::harness::{assert_both_reject, assert_compiles_ok, compile_and_run_jvm};

fn run(source: &str, expected: &str) {
    if let Some(output) = compile_and_run_jvm(&[("Main.java", source)], "Main") {
        assert_eq!(output, expected);
    }
}

#[test]
fn specificity_uses_declared_generic_parameters() {
    run(
        r#"
        class Main {
            static <T> String pick(T t) { return "generic"; }
            static String pick(CharSequence s) { return "sequence"; }
            public static void main(String[] args) { System.out.print(pick("x")); }
        }"#,
        "sequence",
    );
}

#[test]
fn specificity_uses_declared_varargs_elements() {
    run(
        r#"
        class Main {
            static <T> String pick(T... t) { return "generic"; }
            static String pick(CharSequence... s) { return "sequence"; }
            public static void main(String[] args) { System.out.print(pick("x")); }
        }"#,
        "sequence",
    );
}

#[test]
fn generic_conditional_preserves_null() {
    run(
        "
        class Main {
            static <T> T id(T x) { return x; }
            public static void main(String[] args) {
                Long l = null;
                Object o = args.length == 0 ? id(l) : 1.0;
                System.out.print(o);
            }
        }",
        "null",
    );
}

#[test]
fn generic_conditional_preserves_boxed_type() {
    run(
        "
        class Main {
            static <T> T id(T x) { return x; }
            public static void main(String[] args) {
                Object o = args.length == 0 ? id(1) : 2.0;
                System.out.print(o.getClass().getSimpleName());
            }
        }",
        "Integer",
    );
}

#[test]
fn qualified_super_inherited_default() {
    run(
        r#"
        interface I { default String x() { return "I"; } }
        class P implements I {}
        class Main extends P {
            class N { String f() { return Main.super.x(); } }
            public static void main(String[] args) { System.out.print(new Main().new N().f()); }
        }"#,
        "I",
    );
}

#[test]
fn qualified_super_accessor_avoids_source_method() {
    run(
        r#"
        class P { String get() { return "parent"; } }
        class Main extends P {
            static String access$super$P$get(Main m) { return "wrong"; }
            class I {
                String test() { return Main.super.get(); }
                java.util.function.Supplier<String> ref() { return Main.super::get; }
            }
            public static void main(String[] args) {
                I i = new Main().new I();
                System.out.print(i.test() + i.ref().get());
            }
        }"#,
        "parentparent",
    );
}

#[test]
fn conflicting_erased_bridge_targets() {
    assert_both_reject(
        "bridge clash",
        "Main.java",
        "
        interface X<T> { void f(T x); }
        interface Y<T> { void f(T y); }
        class Main implements X<String>, Y<Integer> {
            public void f(String x) {}
            public void f(Integer y) {}
        }",
    );
}

#[test]
fn method_type_variable_shadows_class_variable() {
    assert_both_reject(
        "shadowed variable",
        "Main.java",
        "class Main<T> { T val; <T> T get() { return val; } }",
    );
}

#[test]
fn cannot_construct_type_variable() {
    assert_both_reject(
        "new type variable",
        "Main.java",
        "class Main<T> { T create() { return new T(); } }",
    );
}

#[test]
fn diamond_shadows_class_variable_in_constructor() {
    assert_compiles_ok(&[(
        "Main.java",
        r#"
        class Box<T> { <T> Box(T a) {} }
        class Main { Box<Integer> b = new Box<>("Hello"); }"#,
    )]);
}

#[test]
fn diamond_keeps_anonymous_class_members() {
    run(
        "
        class Box<T> {}
        class Main {
            public static void main(String[] args) {
                var b = new Box<>() { int answer = 42; };
                System.out.print(b.answer);
            }
        }",
        "42",
    );
}

#[test]
fn explicit_method_type_argument_count() {
    assert_both_reject(
        "extra type arguments",
        "Main.java",
        "class Main { static <T> T foo(){return null;} Object x=Main.<String,Integer>foo(); }",
    );
}

#[test]
fn duplicate_type_parameter() {
    assert_both_reject(
        "duplicate type parameter",
        "Main.java",
        "class Main<T,T> {}",
    );
}

#[test]
fn cyclic_type_parameter() {
    assert_both_reject(
        "cyclic type parameter",
        "Main.java",
        "class Main<T extends T> {}",
    );
}

#[test]
fn secondary_bound_must_be_interface() {
    assert_both_reject(
        "secondary bound",
        "Main.java",
        "class Main<T extends String & Integer> {}",
    );
}

#[test]
fn intersection_is_one_inference_bound() {
    assert_compiles_ok(&[(
        "Main.java",
        "
        interface A { int f(); }
        interface B { int g(); }
        class Main {
            static <T> T id(T a) { return a; }
            void m(Object o) { var x = id((A & B)o); x.f(); x.g(); }
        }",
    )]);
}

#[test]
fn intersection_requires_one_functional_method() {
    assert_both_reject(
        "incompatible intersection",
        "Main.java",
        "
        interface A { void f(); }
        interface B { void g(); }
        class Main { B b = (A & B) () -> {}; }",
    );
}

#[test]
fn sealed_interface_cannot_be_lambda_target() {
    assert_both_reject(
        "sealed lambda",
        "Main.java",
        "
        sealed interface A permits B { void f(); }
        final class B implements A { public void f() {} }
        class Main { A a = () -> {}; }",
    );
}

#[test]
fn inherited_member_headers_reach_fixed_point() {
    assert_compiles_ok(&[(
        "Main.java",
        "
        class A { static class X { static class Y { static class Z {} } } }
        class B extends A {}
        class C extends B.X {}
        class D extends C.Y {}
        class Main extends D.Z {}",
    )]);
}

#[test]
fn method_shadowing_preserves_recursive_bounds_and_overrides() {
    run(
        r#"
        interface Base { <X extends Comparable<X>> X id(X x); }
        class Main<T> implements Base {
            public <T extends Comparable<T>> T id(T t) { return t; }
            public static void main(String[] args) {
                System.out.print(new Main<Integer>().id("ok"));
            }
        }"#,
        "ok",
    );
}

#[test]
fn matching_bridge_targets_share_one_method() {
    run(
        r#"
        interface A<T> { void f(T x); }
        interface B<T> { void f(T x); }
        class Main implements A<String>, B<String> {
            public void f(String x) { System.out.print(x); }
            public static void main(String[] args) {
                A<String> a = new Main();
                B<String> b = new Main();
                a.f("a");
                b.f("b");
            }
        }"#,
        "ab",
    );
}

#[test]
fn anonymous_diamond_keeps_inherited_type_arguments() {
    run(
        r#"
        class Box<T> {
            T value;
            Box(T value) { this.value = value; }
            T get() { return value; }
        }
        class Main {
            public static void main(String[] args) {
                var b = new Box<>("ok") { int n = 2; };
                String s = b.get();
                System.out.print(s + b.n);
            }
        }"#,
        "ok2",
    );
}

#[test]
fn conditional_distinguishes_method_and_class_type_parameters() {
    run(
        r#"
        class Main {
            static <T> T id(T t) { return t; }
            public static void main(String[] args) {
                Object a = args.length == 0 ? java.util.List.of(1).get(0) : 2.0;
                Object b = args.length == 0 ? Main.<Integer>id(1) : 2.0;
                System.out.print(a + "," + b);
            }
        }"#,
        "1.0,1",
    );
}

#[test]
fn bounded_overload_remains_more_specific_than_object() {
    run(
        r#"
        class Main {
            static <T extends CharSequence> String pick(T s) { return "generic"; }
            static String pick(Object o) { return "object"; }
            static String pick(String s) { return "string"; }
            public static void main(String[] args) {
                System.out.print(pick("") + pick(new StringBuilder()));
            }
        }"#,
        "stringgeneric",
    );
}

mod round_two {
    use super::{assert_both_reject, assert_compiles_ok, run};
    use crate::harness::{openjdk_25_home, shared_classpath};
    use ristretto_compiler::{Compiler, CompilerOptions, SourceUnit};
    use std::{fs, process::Command, sync::Arc};

    fn reject(source: &str) {
        assert_both_reject("semantic rejection", "Main.java", source);
    }

    #[test]
    fn visibility_bridge_respects_intermediate_final_override() {
        run(
            r#"class A { public String f(){return "a";} }
            class B extends A { public final String f(){return "b";} }
            public class Main extends B {
                public static void main(String[] a){System.out.print(new Main().f());}
            }"#,
            "b",
        );
    }

    #[test]
    fn forward_bounds_erase_to_number() {
        run(
            r#"class Main<A extends B,B extends C,C extends Number> {
                public void f(A a){}
                public static void main(String[] a) throws Exception {
                    System.out.print(Main.class.getMethod("f",Number.class).getName());
                }
            }"#,
            "f",
        );
    }

    #[test]
    fn binary_inner_field_uses_enclosing_bound() {
        let (Some(jdk), Some(cp)) = (openjdk_25_home(), shared_classpath()) else {
            return;
        };
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path();
        fs::write(
            dir.join("Outer.java"),
            "public class Outer<T extends Number> {
            public class Inner { public T value; public Inner(T value){this.value=value;} }
        }",
        )
        .expect("library");
        assert!(
            Command::new(ristretto_test_util::jdk::tool_path(jdk, "javac"))
                .current_dir(dir)
                .arg("Outer.java")
                .status()
                .expect("javac")
                .success()
        );
        let opts = CompilerOptions {
            class_path: vec![dir.to_owned()],
            use_default_class_path: false,
            ..CompilerOptions::default()
        };
        let cp = cp.with_user_classpath(&opts).expect("index");
        let output = Compiler::with_classpath(opts, Arc::new(cp))
            .compile_sources(&[SourceUnit::new(
                "Main.java",
                "class Main { public static void main(String[] a){
                var i = new Outer<Integer>().new Inner(7); System.out.print(i.value);
            }}",
            )])
            .expect("client");
        fs::write(dir.join("Main.class"), &output.classes["Main"]).expect("write client");
        let out = Command::new(ristretto_test_util::jdk::tool_path(jdk, "java"))
            .args(["-XX:-UsePerfData", "-Xverify:all", "-cp"])
            .arg(dir)
            .arg("Main")
            .output()
            .expect("java");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(out.stdout, b"7");
    }

    #[test]
    fn private_nestmate_method_is_not_inherited() {
        run(
            r#"class Main {
                private static String f(Object i){return "Main";}
                static class Base {private String f(String i){return "Base";}}
                static class Sub extends Base {String g(){return f("");}}
                public static void main(String[] a){System.out.print(new Sub().g());}
            }"#,
            "Main",
        );
    }

    #[test]
    fn exported_child_inherits_unexported_base_api() {
        let (Some(jdk), Some(cp)) = (openjdk_25_home(), shared_classpath()) else {
            return;
        };
        let tmp = tempfile::tempdir().expect("tempdir");
        let src = tmp.path().join("src");
        let out_dir = tmp.path().join("out");
        let mut opts = CompilerOptions {
            module_source_path: vec![src.clone()],
            output_dir: Some(out_dir.clone()),
            use_default_class_path: false,
            ..CompilerOptions::default()
        };
        for (name, source) in [
            ("lib/module-info.java", "module lib { exports api; }"),
            (
                "lib/api/Child.java",
                "package api; public class Child extends internal.Base {}",
            ),
            (
                "lib/internal/Base.java",
                "package internal; public class Base { public int value(){return 7;} }",
            ),
            ("app/module-info.java", "module app { requires lib; }"),
            (
                "app/test/Main.java",
                "package test; public class Main { public static void main(String[] a){System.out.print(new api.Child().value());} }",
            ),
        ] {
            let path = src.join(name);
            fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            fs::write(&path, source).expect("source");
            opts.source_files.push(path);
        }
        let compiler = Compiler::with_classpath(opts, cp);
        compiler.compile_files().expect("inherited public method");
        let out = Command::new(ristretto_test_util::jdk::tool_path(jdk, "java"))
            .args(["-XX:-UsePerfData", "-Xverify:all", "--module-path"])
            .arg(out_dir)
            .args(["-m", "app/test.Main"])
            .output()
            .expect("java");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(out.stdout, b"7");
        fs::write(
            src.join("app/test/Main.java"),
            "package test; class Main { internal.Base hidden; }",
        )
        .expect("client");
        assert!(compiler.compile_files().is_err());
    }

    #[test]
    fn prologue_assigns_before_initializer() {
        run(
            "class Main { final int x; int y=x; Main(){x=3;super();}
             public static void main(String[] a){System.out.print(new Main().y);} }",
            "3",
        );
        reject("class Main { final int x; int y=x; Main(){super();x=3;} }");
        reject("class Main { final int x; {x=2;} Main(){x=3;super();} }");
    }

    #[test]
    fn inherited_throws_intersection_survives_override() {
        for parents in ["A,B,C", "B,A,C", "C,A,B"] {
            assert_compiles_ok(&[(
                "Main.java",
                &format!(
                    "import java.io.*;
                interface A{{void f() throws Exception;}} interface B{{void f();}}
                interface C extends A{{void f() throws IOException;}}
                interface D extends {parents}{{}} class Main{{void g(D d){{d.f();}}}}"
                ),
            )]);
        }
    }

    #[test]
    fn explicit_lambda_infers_wildcard_ground_target() {
        run(
            "import java.util.function.*; class Main {public static void main(String[] a){
            Predicate<? super Integer> p=(Number x)->x.intValue()>0;
            System.out.print(p.test(1));}}",
            "true",
        );
        reject("class Main {java.util.function.Predicate<? super Integer> p=(String s)->true;}");
    }

    #[test]
    fn varargs_reference_specificity_expands_parameters() {
        run(
            r#"import java.util.function.*; class Main {
            static String f(Object... args){return "O";}
            static String f(String s,String... rest){return "S";}
            public static void main(String[] a){
                Function<String,String> g=Main::f; System.out.print(g.apply(""));
            }}"#,
            "S",
        );
    }

    #[test]
    fn substituted_overloads_remain_distinct() {
        reject(
            r#"class Main<T>{void f(T t){} void f(String s){} void g(Main<String> m){m.f("");}}"#,
        );
    }

    #[test]
    fn incomparable_generic_overloads_are_ambiguous() {
        reject(
            r#"class Main { static <T> void f(T a,String b){} static void f(String a,Object b){}
            void g(){f("","");} }"#,
        );
    }

    #[test]
    fn abstract_redeclaration_of_object_method() {
        reject(
            "abstract class Base {public abstract String toString();} class Main extends Base {}",
        );
    }

    #[test]
    fn inherited_erasure_is_not_implementation() {
        reject(
            "abstract class Base<T>{public void f(T x){}} interface I{void f(Object x);}
            class Main extends Base<String> implements I{}",
        );
    }

    #[test]
    fn inherited_abstract_methods_clash_before_bridge_generation() {
        reject(
            "interface A<T>{void f(T t);} interface B<T>{void f(T t);}
            abstract class Main implements A<String>, B<Integer>{}",
        );
    }

    #[test]
    fn ambiguous_interface_fields() {
        reject(
            "interface A{int X=1;} interface B{int X=2;} class Main implements A,B{int m(){return X;}}",
        );
    }

    #[test]
    fn hidden_field_is_not_an_accessible_fallback() {
        reject(
            "class A{public int X=1;} class B extends A{private int X=2;} class Main{int m(B b){return b.X;}}",
        );
    }

    #[test]
    fn wildcard_does_not_erase_independent_bound() {
        reject("class X<A extends Comparable<String>, B>{} class Main{X<Integer,?> x;}");
    }

    #[test]
    fn repeated_bound_erasure() {
        reject("class Main<T extends Runnable & Runnable>{}");
    }

    #[test]
    fn type_variable_bound_must_stand_alone() {
        reject("class Main<T,U extends T & Runnable>{}");
    }

    #[test]
    fn wildcard_superclass() {
        reject("class X<A extends Number>{} class Main extends X<?> {}");
    }

    #[test]
    fn type_variable_superclass() {
        reject("class Main<E> extends E {}");
    }

    #[test]
    fn local_record_implements_abstract_record_methods() {
        run(
            "class Main {public static void main(String[] args) {
                record R(int x) {}
                R r = new R(3);
                System.out.print(r.equals(new R(3)) && r.hashCode() == 3 && r.toString().equals(\"R[x=3]\"));
            }}",
            "true",
        );
    }
}

mod round_three {
    use super::{assert_both_reject, assert_compiles_ok, compile_and_run_jvm, run};
    use crate::harness::{assert_both_reject_multi, openjdk_25_home, shared_classpath};
    use ristretto_compiler::{Compiler, CompilerOptions, SourceUnit, SourceVersion};
    use std::{fs, process::Command, sync::Arc};

    macro_rules! invalid {
        ($name:ident, $src:expr $(,)?) => {
            #[test]
            fn $name() {
                assert_both_reject(stringify!($name), "Main.java", $src);
            }
        };
    }

    #[test]
    fn bridge_preserves_inherited_overload() {
        run(
            r#"interface I<X>{void f(X x);}
            class B{public void f(String s){System.out.print("S");}
                    public void f(Object o){System.out.print("O");}}
            class Main extends B implements I<String>{
                public static void main(String[] a){ B b=new Main(); b.f(1); }
            }"#,
            "O",
        );
    }

    invalid!(
        bridge_clashes_with_final_method,
        "interface I<X>{void f(X x);} class B{public final void f(Object x){}}
        class Main extends B implements I<String>{public void f(String x){}}"
    );

    #[test]
    fn package_method_lost_at_intermediate_subclass() {
        let sources = [
            (
                "p/A.java",
                r#"package p; public class A{String f(){return "A";}}"#,
            ),
            (
                "q/B.java",
                r#"package q; public class B extends p.A{public String f(Object... a){return "B";}}"#,
            ),
            (
                "p/Main.java",
                "package p; class Main extends q.B{public static void main(String[] a){System.out.print(new Main().f());}}",
            ),
        ];
        if let Some(result) = compile_and_run_jvm(&sources, "p.Main") {
            assert_eq!(result, "B");
        }
    }

    #[test]
    fn package_field_lost_at_intermediate_subclass() {
        assert_both_reject_multi(
            "field inheritance",
            &[
                ("p/A.java", "package p; public class A{int x;}"),
                ("q/B.java", "package q; public class B extends p.A{}"),
                (
                    "p/Main.java",
                    "package p; class Main extends q.B{int g(){return x;}}",
                ),
            ],
            SourceVersion::Java25,
            None,
        );
    }

    fn abstract_package_method(body: &str) {
        assert_both_reject_multi(
            "abstract package method",
            &[
                (
                    "p/A.java",
                    "package p; public abstract class A{abstract int f(); public int g(){return f();}}",
                ),
                ("Main.java", &format!("class Main extends p.A{{{body}}}")),
            ],
            SourceVersion::Java25,
            None,
        );
    }

    #[test]
    fn abstract_package_method_missing() {
        abstract_package_method("");
    }

    #[test]
    fn abstract_package_method_unrelated_declaration() {
        abstract_package_method("public int f(){return 1;}");
    }

    #[test]
    fn standalone_conditional_keeps_both_arms() {
        run(
            r#"import java.util.*; class Main {
                static void f(String s){System.out.print("S");}
                static void f(Object s){System.out.print("O");}
                public static void main(String[] a){
                    var xs=a.length>0?List.of():List.of("hi");
                    var ys=a.length>0?Collections.emptyList():Collections.singletonList("hi");
                    var z=a.length==0?Optional.of("hi"):Optional.empty();
                    f(xs.get(0)); f(ys.get(0)); f(z.orElseThrow());
                }}"#,
            "OOO",
        );
    }

    invalid!(
        standalone_conditional_does_not_invent_string,
        r#"import java.util.*;class Main{void g(boolean b){var xs=b?List.of():List.of("hi"); String s=xs.get(0);}}"#
    );

    #[test]
    fn same_named_overload_type_parameters() {
        run(
            r#"class Main {
                static <X extends Number> String f(X x){return "N";}
                static <X> String f(X x){return "X";}
                public static void main(String[] a){System.out.print(f(1));}
            }"#,
            "N",
        );
    }

    #[test]
    fn more_specific_generic_supertype() {
        run(
            r#"import java.util.*; class Main {
                static <X> String f(List<X> x){return "L";}
                static <Y> String f(Collection<Y> x){return "C";}
                static <X> String g(Iterable<X> x){return "I";}
                static String g(List<String> x){return "S";}
                public static void main(String[] a){
                    List<String> x=List.of("hi");System.out.print(f(x)+f(List.of(""))+g(x));
                }}"#,
            "LLS",
        );
    }

    invalid!(
        intersection_conflicting_arguments,
        "interface I<X>{} interface A extends I<String>{} interface B extends I<Integer>{} class Main<X extends A & B>{}"
    );
    invalid!(
        intersection_conflicting_returns,
        "interface A{String f();} interface B{Integer f();} class Main<X extends A & B>{}"
    );
    invalid!(
        intersection_conflicting_defaults,
        "interface A{default int f(){return 1;}} interface B{default int f(){return 2;}} class Main<X extends A & B>{}"
    );
    invalid!(
        dependent_extends_bound,
        "class X<A,B extends Comparable<A>>{} class Main{X<? extends Number,String> x;}"
    );
    invalid!(
        dependent_super_bound,
        "class X<A,B extends Comparable<A>>{} class Main{X<? super Number,String> x;}"
    );
    invalid!(
        conflicting_type_imports,
        "import java.util.Date; import java.sql.Date; class Main{Date x;}"
    );
    invalid!(
        import_conflicts_with_top_level,
        "import java.util.List;class List{} class Main{}"
    );
    invalid!(
        ambiguous_inherited_type,
        "interface A{class X{}} interface B{class X{}} class Main implements A,B{X x;}"
    );
    invalid!(
        ambiguous_qualified_inherited_type,
        "interface A{class X{}} interface B{class X{}} class Main implements A,B{Main.X x;}"
    );

    #[test]
    fn fully_qualified_inherited_type() {
        assert_compiles_ok(&[
            (
                "p/B.java",
                "package p; public class B{public static class N{}}",
            ),
            ("p/A.java", "package p; public class A extends B{}"),
            ("Main.java", "import p.A; class Main{p.A.N n; A.N m;}"),
        ]);
    }

    #[test]
    fn inherited_type_in_hidden_base() {
        assert_compiles_ok(&[
            (
                "p/A.java",
                "package p; class Base{public static class Nested{}} public class A extends Base{}",
            ),
            ("Main.java", "import p.A; class Main{A.Nested n;}"),
        ]);
    }

    invalid!(
        abstract_super_invocation,
        "abstract class B{abstract int f();} class Main extends B{int f(){return super.f();}}"
    );
    invalid!(
        abstract_super_reference,
        "abstract class B{abstract int f();} class Main extends B{int f(){java.util.function.IntSupplier s=super::f;return s.getAsInt();}}"
    );
    invalid!(
        abstract_interface_super,
        "interface I{int f();} class Main implements I{public int f(){return I.super.f();}}"
    );
    invalid!(
        redundant_superinterface,
        "interface I{default int f(){return 1;}} interface J extends I{default int f(){return 2;}} class Main implements I,J{public int f(){return I.super.f();}}"
    );
    invalid!(
        redundant_interface_via_superclass,
        "interface I{default int f(){return 1;}} class B implements I{public int f(){return 2;}} class Main extends B implements I{public int f(){return I.super.f();}}"
    );
    invalid!(
        missing_super_enclosing_instance,
        "class O{class I{}} class Main extends O.I{Main(){super();}}"
    );
    invalid!(
        wrong_super_enclosing_instance,
        "class O{class I{}} class Main extends O.I{Main(String s){s.super();}}"
    );
    invalid!(
        qualified_static_super,
        "class O{static class I{}} class Main extends O.I{Main(O o){o.super();}}"
    );
    invalid!(
        qualified_object_super,
        "class Main{Main(){new Object().super();}}"
    );
    invalid!(
        explicit_super_type_argument,
        "class B{<X>B(X x){}} class Main extends B{Main(){<String>super(42);}}"
    );
    invalid!(
        explicit_this_type_argument,
        "class Main{<X>Main(X x){} Main(){<String>this(42);}}"
    );
    invalid!(
        explicit_super_throws_argument,
        "class B{<E extends Exception>B()throws E{}} class Main extends B{Main(){<java.io.IOException>super();}}"
    );
    invalid!(
        canonical_explicit_super,
        "record Main(int x){Main(int x){super();this.x=x;}}"
    );
    invalid!(enum_explicit_super, r#"enum Main{A;Main(){super("x",1);}}"#);
    invalid!(
        enum_static_field,
        "enum Main{A;Main(){System.out.print(x);} static int x=42;}"
    );
    invalid!(
        enum_qualified_static_field,
        "enum Main{A;Main(){System.out.print(Main.x);} static int x=42;}"
    );
    invalid!(
        enum_initializer_static_field,
        "enum Main{A; int y=Main.x; static int x=42;}"
    );

    #[test]
    fn legal_neighbors() {
        assert_compiles_ok(&[("Main.java", "import java.util.List;import java.util.List;
            class X<A,B extends Comparable<A>>{} class Main{X<?,String> x; X<? extends Number,Integer> y;}
            interface I{class N{}} interface A extends I{} interface B extends I{} class C implements A,B{N n;}
            class O{class Inner{}} class D extends O.Inner{D(O o){o.super();}}
            enum E{A; E(){System.out.print(K);} static final int K=42;}")]);
    }

    fn binary_raw_method(owner: &str, body: &str, valid: bool) {
        let (Some(jdk), Some(cp)) = (openjdk_25_home(), shared_classpath()) else {
            return;
        };
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path();
        fs::write(dir.join("O.java"),"public class O<X extends Number>{public class Inner{public X m(){return null;} public void f(X x){}}}").expect("outer");
        fs::write(dir.join("B.java"),"public class B<X extends Y,Y extends Number>{public X m(){return null;} public void f(X x){}}").expect("forward");
        assert!(
            Command::new(ristretto_test_util::jdk::tool_path(jdk, "javac"))
                .current_dir(dir)
                .args(["O.java", "B.java"])
                .status()
                .expect("javac")
                .success()
        );
        let opts = CompilerOptions {
            class_path: vec![dir.to_owned()],
            use_default_class_path: false,
            ..CompilerOptions::default()
        };
        let cp = cp.with_user_classpath(&opts).expect("index");
        let result =
            Compiler::with_classpath(opts, Arc::new(cp)).compile_sources(&[SourceUnit::new(
                "Main.java",
                format!("class Main{{void g({owner} i){{{body}}}}}"),
            )]);
        if valid {
            result.expect("Number return");
        } else {
            assert!(
                matches!(
                    result,
                    Err(ristretto_compiler::Error::CompilationFailed { .. })
                ),
                "bad argument accepted"
            );
        }
    }

    #[test]
    fn binary_inner_raw_return() {
        binary_raw_method("O.Inner", "Number n=i.m();", true);
    }
    #[test]
    fn binary_inner_raw_argument() {
        binary_raw_method("O.Inner", r#"i.f("bad");"#, false);
    }
    #[test]
    fn binary_forward_raw_return() {
        binary_raw_method("B", "Number n=i.m();", true);
    }
    #[test]
    fn binary_forward_raw_argument() {
        binary_raw_method("B", r#"i.f("bad");"#, false);
    }

    invalid!(
        intersection_unrelated_abstract_and_default,
        "class Main {
            interface AbsI { int k(int x); }
            interface DefI { default int k(int x) { return x; } }
            static <T extends AbsI & DefI> int tieUniqueNonAbstract(T x) { return x.k(1); }
        }"
    );

    #[test]
    fn invocation_conditional_checks_the_concrete_arm() {
        run(
            r#"class Main {
                static <T> T emptyVal(){return null;}
                static String one(){return "one";}
                static String pick(String x){return "S";}
                static String pick(Integer x){return "I";}
                public static void main(String[] a){
                    System.out.print(pick(a.length==0 ? emptyVal() : one()));
                }
            }"#,
            "S",
        );
    }
}

mod round_four {
    use crate::harness::{assert_both_reject_multi, assert_compiles_ok, compile_and_run_jvm};
    use ristretto_compiler::SourceVersion;

    macro_rules! case {
        ($name:ident, $source:literal $(, $file:literal => $other:literal)*; reject) => {
            #[test]
            fn $name() {
                assert_both_reject_multi(
                    stringify!($name),
                    &[("T.java", $source), $(($file, $other)),*],
                    SourceVersion::Java25,
                    None,
                );
            }
        };
        ($name:ident, $source:literal $(, $file:literal => $other:literal)*; $expected:literal) => {
            #[test]
            fn $name() {
                let sources = &[("T.java", $source), $(($file, $other)),*];
                if let Some(output) = compile_and_run_jvm(sources, "T") {
                    assert_eq!(output, $expected);
                }
            }
        };
        ($name:ident, $source:literal; compile) => {
            #[test]
            fn $name() {
                assert_compiles_ok(&[("T.java", $source)]);
            }
        };
    }

    case!(
        qualified_anonymous_covariant_bridge,
        r#"class O{class I{public CharSequence f(){return "base";}}}
          class T{
              public static void main(String[] a){
                  O o=new O();O.I i=o.new I(){@Override public String f(){return "sub";}};
                  System.out.print(i.f());}}"#; "sub"
    );

    case!(
        qualified_anonymous_generic_bridge,
        r#"class O{abstract class I<X>{abstract X f();}}
          class T{
              public static void main(String[] a){
                  O o=new O();O.I<String> i=o.new I<String>(){public String f(){return "yes";}};
                  System.out.print(i.f());}}"#; "yes"
    );

    case!(
        qualified_anonymous_missing_implementation,
        "class O{abstract class I{abstract String f();}}
          class T{
              public static void main(String[] a){
                  O o=new O();O.I i=o.new I(){};
                  System.out.print(i.f());}}"; reject
    );

    case!(
        qualified_anonymous_final_superclass,
        r#"class O{final class I{String f(){return "a";}}}
          class T{
              public static void main(String[] a){
                  O o=new O();O.I i=o.new I(){};
                  System.out.print(i.f());}}"#; reject
    );

    case!(
        qualified_anonymous_generic_signature,
        "class O{class I<X>{X x;}}
          class T{
              public static void main(String[] a){
                  O o=new O();O.I<String> i=o.new I<String>(){};
                  System.out.print(i.getClass().getGenericSuperclass().getTypeName());}}"; "O$I<java.lang.String>"
    );

    case!(
        qualified_anonymous_final_override,
        r#"class O{class I{public final String f(){return "base";}}}
          class T{
              public static void main(String[] a){
                  O o=new O();O.I i=o.new I(){public String f(){return "sub";}};
                  System.out.print(i.f());}}"#; reject
    );

    case!(
        protected_diamond_selects_public_varargs,
        r#"class T extends p.Base<String>{
              public static void main(String[] a){
                  p.Base<String>b=new p.Base<>();
                  System.out.print("ok");}}"#,
        "p/Base.java" => "package p; public class Base<X>{protected Base(){}public Base(Object... x){}}"; "ok"
    );

    case!(
        protected_diamond_allocation,
        "class T extends p.Base<String>{
              public static void main(String[] a){
                  p.Base<String>b=new p.Base<>();
                  System.out.print(b);}}",
        "p/Base.java" => "package p; public class Base<X>{protected Base(){}}"; reject
    );

    case!(
        protected_constructor_reference,
        "class T extends p.Base{
              public static void main(String[] a){
                  java.util.function.Supplier<p.Base> s=p.Base::new;
                  System.out.print(s.get());}}",
        "p/Base.java" => "package p; public class Base{protected Base(){}}"; reject
    );

    case!(
        reference_chooses_more_specific_secondary_bound,
        r#"interface A{default String f(Object o){return "obj";}}
          interface B{default String f(String s){return "str";}}
          class T implements A,B{static<X extends A&B>String g(X x){java.util.function.Function<String,String> f=x::f;return f.apply("");}
              public static void main(String[] a){
                  System.out.print(g(new T()));}}"#; "str"
    );

    case!(
        reference_finds_secondary_bound,
        "interface A{}
          interface B{int f();}
          class T implements A,B {public int f(){return 3;}static<X extends A&B>int g(X x){java.util.function.IntSupplier s=x::f;return s.getAsInt();}
              public static void main(String[] a){
                  System.out.print(g(new T()));}}"; "3"
    );

    case!(
        reference_uses_covariant_bound,
        r#"interface A{Object f();}
          interface B{String f();}
          class T implements A,B {public String f(){return "ok";} static<X extends A&B>String g(X x){java.util.function.Supplier<String> s=x::f;return s.get();}
              public static void main(String[] a){
                  System.out.print(g(new T()));}}"#; "ok"
    );

    case!(
        reference_intersects_bound_exceptions,
        "import java.io.*;
          interface A {void f() throws IOException;}
          interface B {void f();}
          class T {<X extends A&B> void go(X x){Runnable r=x::f;}}"; compile
    );

    case!(
        explicit_reference_selects_non_generic_overload,
        r#"class T{static <E> String f(E e){return "generic";} static String f(String s){return "specific";}
              public static void main(String[] a){
                  java.util.function.Function<String,String> g=T::<String>f;
                  System.out.print(g.apply("x"));}}"#; "specific"
    );

    case!(
        explicit_reference_to_non_generic_method,
        "class T{static int f(){return 42;} java.util.function.IntSupplier i=T::<String>f;}"; compile
    );

    case!(
        incompatible_erased_defaults,
        r#"interface A<X>{default String f(X s){return "a";}}
          interface B<Y>{default String f(Y s){return "b";}}
          class T implements A<String>,B<Integer>{
              public static void main(String[] a){
                  A<String> i=new T();
                  System.out.print(i.f("s"));}}"#; reject
    );

    case!(
        incompatible_erased_default_and_abstract,
        r#"interface A<X>{default String f(X s){return "a";}}
          interface B<Y>{String f(Y s);}
          abstract class T implements A<String>,B<Integer>{}"#; reject
    );

    case!(
        superclass_static_conflicts_with_default,
        r#"interface I{default String f(){return "I";}}
          class A{public static String f(){return "A";}}
          class T extends A implements I{
              public static void main(String[] a){
                  I i=new T();
                  System.out.println(i.f());}}"#; reject
    );

    case!(
        common_covariant_witness_last,
        r#"interface A{CharSequence f();}
          interface B{java.io.Serializable f();}
          interface C{String f();}
          interface F extends A,B,C{}
          class T{
              public static void main(String[] a){
                  F f=()->"hello";
                  System.out.print(f.f());}}"#; "hello"
    );

    case!(
        common_covariant_witness_first,
        r#"interface A{CharSequence f();}
          interface B{java.io.Serializable f();}
          interface C{String f();}
          interface F extends C,A,B{}
          class T{
              public static void main(String[] a){
                  F f=()->"hello";
                  System.out.print(f.f());}}"#; "hello"
    );

    case!(
        incompatible_returns_hidden_by_object,
        "interface A{Object f();}
          interface B{String f();}
          interface C{Integer f();}
          interface T extends A,B,C{}"; reject
    );

    case!(
        intersection_cast_clashing_sam_parameters,
        "import java.util.*;
          class T{interface A{void f(List<String> x);}
          interface B{void f(List<Integer> x);} 
              public static void main(String[] a){
                   Object t=(A & B) x->System.out.println(x.get(0).length()); ((B)t).f(List.of(5));}}"; reject
    );

    case!(
        intersection_cast_incompatible_generic_parents,
        "interface A<E>{}
          interface B extends A<Integer>{}
          interface C extends A<String>{}
          class T{Object f(Object o){return (B&C)o;}}"; reject
    );

    case!(
        intersection_cast_duplicate_bound,
        "class T{
              public static void main(String[] a){
                  Object x=(Runnable & Runnable) ()->{};
                  System.out.println(x instanceof Runnable);}}"; reject
    );

    case!(
        instanceof_unconstrained_repeated_argument,
        "interface E<X>{}
          final class A<X,Y> implements E<X>{Y data; A(Y y){data=y;}}
          class T{
              public static void main(String[] a){
                  E<String> e=new A<String,Integer>(42);if(e instanceof A<String,String> v)System.out.print(v.data.length());}}"; reject
    );

    case!(
        switch_unconstrained_repeated_argument,
        "interface E<X>{}
          record A<X,Y>(Y data) implements E<X>{}
          class T{
              public static void main(String[] a){
                  E<String> e=new A<String,Integer>(42);switch(e){case A<String,String> v->System.out.print(v.data().length()); default->{}}}}"; reject
    );

    case!(
        instanceof_nested_projection,
        "interface E<X>{}
          final class A<X> implements E<java.util.List<X>>{}
          class T{boolean f(E<java.util.List<String>> e){return e instanceof A<String>;}}"; compile
    );

    case!(
        switch_nested_projection,
        "sealed interface E<X>{}
          final class A<X> implements E<java.util.List<X>>{}
          final class B implements E<java.util.List<String>>{}
          class T{int f(E<java.util.List<String>> e){return switch(e){case B b->42;case A<String>a->2;};}}"; compile
    );

    case!(
        instanceof_bounded_wildcard,
        "import java.util.*;
          class T{boolean f(Collection<String> e){return e instanceof ArrayList<? extends CharSequence>;}}"; compile
    );

    case!(
        qualified_diamond_constructor_owner_parameter,
        r#"class C<X>{class I<Y>{X x;I(X x,Y y){this.x=x;}}}
          class T{void f(C<String> c){C<String>.I<Integer> i=c.new I<>("hi",1);String s=i.x;}}"#; compile
    );

    case!(
        qualified_diamond_infers_owner,
        "class C<X>{class I<Y>{X x;I(Y y){}}}
          class T{void f(C<String> c){var i=c.new I<>(1);String s=i.x;}}"; compile
    );

    case!(
        qualified_diamond_wrong_owner,
        "class C<X>{class I<Y>{X x;I(Y y){}}}
          class T{
              public static void main(String[] a){
                  C<String> c=new C<>();C<Integer>.I<Integer> i=c.new I<>(1);
                  System.out.print(i.x);}}"; reject
    );

    case!(
        local_class_preserves_outer_arguments,
        "class C<X>{class I<Y>{X x;}}
          class T{String get(C<String>.I<Long> p){class Helper{} C<String>.I<Long> q=p;return q.x;}}"; compile
    );

    case!(
        local_class_incompatible_outer_arguments,
        "class C<X>{class I<Y>{X x;}}
          class T{void get(C<Integer>.I<Long> p){class Helper{} C<String>.I<Long> q=p;}}"; reject
    );

    case!(
        local_class_unresolved_outer_argument,
        "class C<X>{class I<Y>{X x;}}
          class T{void get(C<Integer>.I<Long> p){class Helper{} C<Missing>.I<Long> q=p;}}"; reject
    );

    case!(
        lambda_covered_exception_does_not_constrain_variable,
        "import java.io.*;
          class T { interface F<E extends Exception> {void run() throws E,IOException;} static <E extends Exception> void run(F<E> f)throws E{try{f.run();}catch(IOException e){}} void go(){run(()->{throw new IOException();});} }"; compile
    );

    case!(
        reference_covered_exception_does_not_constrain_variable,
        "import java.io.*;
          class T { interface F<E extends Exception> {void run() throws IOException,E;} static <E extends Exception> void run(F<E> f)throws E{try{f.run();}catch(IOException e){}} static void io() throws IOException{} void go(){run(T::io);} }"; compile
    );

    case!(
        lambda_only_uncovered_exceptions_constrain_variable,
        "import java.io.*;
          class T { interface F<E extends Exception> {void run() throws IOException,E;} static <E extends Exception> void run(F<E> f)throws E{try{f.run();}catch(IOException e){}} void go(boolean b)throws ReflectiveOperationException{run(()->{if(b)throw new IOException();throw new ReflectiveOperationException();});} }"; compile
    );

    case!(
        bound_call_intersects_exceptions,
        "import java.io.*;
          interface A {void f() throws IOException;}
          interface B {void f();}
          class T {<X extends A&B> void go(X x){x.f();}}"; compile
    );

    case!(
        bound_call_intersects_exceptions_reverse,
        "import java.io.*;
          interface A {void f() throws IOException;}
          interface B {void f();}
          class T {<X extends B&A> void go(X x){x.f();}}"; compile
    );

    case!(
        field_from_secondary_bound,
        "interface A{}
          interface B{int N=3;}
          class T implements A,B {static<X extends A&B>int g(X x){return x.N;}
              public static void main(String[] a){
                  System.out.print(g(new T()));}}"; "3"
    );

    case!(
        ambiguous_bound_fields,
        "interface A{int N=2;}
          interface B{int N=3;}
          class T implements A,B {static<X extends A&B>int g(X x){return x.N;}
              public static void main(String[] a){
                  System.out.print(g(new T()));}}"; reject
    );

    case!(
        bound_get_class_reference,
        "class T{ java.util.function.Supplier<Class<? extends T>> s=this::getClass;}"; compile
    );

    case!(
        unbound_get_class_reference,
        "class T{ java.util.function.Function<String,Class<? extends String>> s=String::getClass;}"; compile
    );

    case!(
        stream_map_array_clone_reference,
        "class T{java.util.function.Function<int[],int[]> f=int[]::clone; java.util.stream.Stream<int[]> g(java.util.stream.Stream<int[]> s){return s.map(int[]::clone);}}"; compile
    );

    case!(
        sealed_switch_excludes_inconsistent_substitution,
        "sealed interface E<X,Y>{}
          final class A<X> implements E<X,X>{}
          final class B implements E<Integer,String>{}
          class T{int f(E<Integer,String> e){return switch(e){case B b->42;};}}"; compile
    );

    case!(
        primitive_cast_to_type_variable,
        "class T {static <A>A f(){return (A) 3;}public static void main(String[] args){String s=f();
                  System.out.println(s);}}"; reject
    );

    case!(
        dependent_unbounded_capture,
        "class G<X,Y extends X>{}
          class T {G<?, String> g;}"; reject
    );

    case!(
        dependent_extends_capture,
        "class T{ static class C<X,Y extends X>{} C<? extends Number,Integer> i; }"; reject
    );

    case!(
        dependent_wildcard_conflict,
        "import java.util.*;
          class G<X,Y extends List<X>>{}
          class T{G<? extends Number, ? extends List<String>> g;}"; reject
    );

    case!(
        dependent_projected_wildcard_conflict,
        "import java.util.*;
          class G<X,Y extends List<X>>{}
          class T{G<? extends Number, ? extends ArrayList<String>> g;}"; reject
    );

    case!(
        dependent_narrower_wildcard_capture,
        "class G<X, Y extends X> {}
           class T { G<? extends Number, ? extends Integer> bad; }"; reject
    );

    case!(
        dependent_super_capture_without_lower_bound,
        "class G<X, Y extends X> {}
           class T { G<? extends Number, ? super Integer> bad; }"; reject
    );

    case!(
        dependent_compatible_captures,
        "class G<X, Y extends X> {}
           class T {
               G<? super Number, Integer> a;
               G<? super Number, ? extends Integer> b;
               G<? extends Number, ? extends Number> c;
               G<? extends Number, ? extends CharSequence> d;
           }"; compile
    );

    case!(
        qualified_anonymous_owner_and_member_bridge,
        r#"class O<X> { abstract class I<Y> { abstract X f(Y y); } }
           class T {
               public static void main(String[] args) {
                   O<String> o = new O<>();
                   O<String>.I<Integer> i = o.new I<Integer>() {
                       @Override String f(Integer y) { return "ok"; }
                   };
                   System.out.print(i.f(1));
               }
           }"#; "ok"
    );

    case!(
        qualified_anonymous_diamond_bridge,
        r#"class O { abstract class I<X> { abstract X f(); } }
           class T {
               public static void main(String[] args) {
                   O o = new O();
                   O.I<String> i = o.new I<>() { public String f() { return "yes"; } };
                   System.out.print(i.f());
               }
           }"#; "yes"
    );

    case!(
        qualified_diamond_owner_throws,
        "import java.io.*;
           class C<X extends Exception> { class I<Y> { I(Y y) throws X {} } }
           class T { void f(C<IOException> c) throws IOException { var i = c.new I<>(1); } }"; compile
    );

    case!(
        unbound_reference_to_secondary_bound,
        "interface A {}
           interface B { int f(); }
           class T implements A, B {
               public int f() { return 5; }
               static <X extends A & B> int g(X x) {
                   java.util.function.ToIntFunction<X> s = X::f;
                   return s.applyAsInt(x);
               }
               public static void main(String[] a) { System.out.print(g(new T())); }
           }"; "5"
    );

    case!(
        instanceof_wildcard_cannot_fix_exact_type,
        "import java.util.*;
           class T { boolean f(Collection<?> e) { return e instanceof ArrayList<String>; } }"; reject
    );

    case!(
        r4_early_qualified_lambda_write,
        "class T { int x; T() { Runnable r = () -> { T.this.x = 2; }; super(); } }"; reject
    );

    case!(
        r4_early_deep_local_read,
        "class T { int x; T() { class L { class M { int get() { return x; } } } super(); } }"; reject
    );

    case!(
        r4_early_anonymous_method,
        "class T { int x = 2; T() { Object o = new Object() { int f() { return x; } }; super(); } }"; reject
    );

    case!(
        r4_early_direct_qualified_write,
        "class T {
            int x;
            T() { T.this.x = 2; super(); }
            public static void main(String[] args) { System.out.print(new T().x); }
        }"; "2"
    );

    case!(
        r4_early_local_own_instance_and_capture,
        "class T {
            T(int n) {
                class L { int x = n; int f() { return this.x; } }
                super();
                System.out.print(new L().f());
            }
            public static void main(String[] a) { new T(4); }
        }"; "4"
    );

    case!(
        r4_early_other_receiver,
        "class T { int x = 9; T(T t) { Runnable r = () -> { t.x = 2; }; super(); } }"; compile
    );

    case!(
        r4_inherited_other_receiver_compound_write,
        "class A { protected final int x = 1; }
         class T extends A { void f(T other) { other.x += 3; } }"; reject
    );

    case!(
        r4_inherited_mutable_write_and_final_resource,
        "class A { final java.io.InputStream in = null; int v; }
         class T extends A { void f() throws Exception { v++; try (in) {} } }"; compile
    );
}

mod review_fixes {
    use crate::harness::{
        assert_both_reject, assert_both_reject_multi, assert_compiles_ok, compile_and_run_jvm,
        openjdk_25_home, shared_classpath,
    };
    use ristretto_compiler::{Compiler, CompilerOptions, SourceUnit, SourceVersion};
    use std::{fs, process::Command, sync::Arc};

    fn assert_ristretto_rejects(sources: &[(&str, &str)], label: &str) {
        let Some(compiler) = crate::harness::make_compiler(
            SourceVersion::Java25,
            None,
            ristretto_compiler::ErrorFormat::Classic,
            ristretto_compiler::ColorMode::Never,
        ) else {
            return;
        };
        let units: Vec<SourceUnit> = sources
            .iter()
            .map(|(p, s)| SourceUnit::new(*p, *s))
            .collect();
        assert!(
            compiler.compile_sources(&units).is_err(),
            "[{label}] expected ristretto_compiler to reject invalid source"
        );
    }

    fn run(source: &str, expected: &str) {
        if let Some(output) = compile_and_run_jvm(&[("Main.java", source)], "Main") {
            assert_eq!(output, expected);
        }
    }

    fn run_multi(sources: &[(&str, &str)], main_class: &str, expected: &str) {
        if let Some(output) = compile_and_run_jvm(sources, main_class) {
            assert_eq!(output, expected);
        }
    }

    #[test]
    fn c1_self_referential_inner_owner_terminates_fast() {
        assert_compiles_ok(&[(
            "Main.java",
            "
            class Outer<T extends Outer<T>.Inner> {
                class Inner {}
                class Sub extends Inner {}
            }
            class Simple<A extends Inner, B extends A> {
                class Inner {}
            }
            class Main {
                Outer<?> o;
                Simple<?, ?> s;
            }",
        )]);
    }

    #[test]
    fn h10_binary_protected_and_jpms_nested_member_path_rejected() {
        // Binary protected nested class cannot be accessed via qualified path across packages.
        if let (Some(jdk), Some(cp)) = (openjdk_25_home(), shared_classpath())
            && let Ok(tmp) = tempfile::tempdir()
        {
            let dir = tmp.path();
            let p_dir = dir.join("p");
            let _ = fs::create_dir_all(&p_dir);
            let _ = fs::write(
                p_dir.join("Outer.java"),
                "package p; public class Outer { protected static class Secret {} }",
            );
            let ok = Command::new(ristretto_test_util::jdk::tool_path(jdk, "javac"))
                .current_dir(dir)
                .arg("p/Outer.java")
                .status()
                .is_ok_and(|s| s.success());
            if ok {
                let opts = CompilerOptions {
                    class_path: vec![dir.to_owned()],
                    use_default_class_path: false,
                    ..CompilerOptions::default()
                };
                if let Ok(cp) = cp.with_user_classpath(&opts) {
                    let res = Compiler::with_classpath(opts, Arc::new(cp)).compile_sources(&[
                        SourceUnit::new("q/Use.java", "package q; class Use { p.Outer.Secret s; }"),
                    ]);
                    assert!(
                        res.is_err(),
                        "inaccessible binary protected nested class must be rejected"
                    );
                }
            }
        }

        // JPMS non-exported nested type via qualified member path must be rejected.
        if let Some(cp) = shared_classpath()
            && let Ok(tmp) = tempfile::tempdir()
        {
            let src = tmp.path().join("src");
            let mut opts = CompilerOptions {
                module_source_path: vec![src.clone()],
                use_default_class_path: false,
                ..CompilerOptions::default()
            };
            for (name, content) in [
                ("lib/module-info.java", "module lib { exports api; }"),
                ("lib/api/Pub.java", "package api; public class Pub {}"),
                (
                    "lib/secret/Holder.java",
                    "package secret; public class Holder { public static class Inner {} }",
                ),
                ("app/module-info.java", "module app { requires lib; }"),
                (
                    "app/use/Main.java",
                    "package use; public class Main { secret.Holder.Inner x; }",
                ),
            ] {
                let p = src.join(name);
                if let Some(parent) = p.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let _ = fs::write(&p, content);
                opts.source_files.push(p);
            }
            let res = Compiler::with_classpath(opts, cp).compile_files();
            assert!(
                res.is_err(),
                "unexported JPMS nested class must be rejected"
            );
        }
    }

    #[test]
    fn h11_declared_bridge_clashing_with_inherited_overload_rejected() {
        assert_both_reject(
            "declared method bridge clashes with inherited overload",
            "Main.java",
            "interface I<X> { void f(X x); }
             class B { public void f(Object o) {} }
             class Main extends B implements I<String> { public void f(String s) {} }",
        );
    }

    #[test]
    fn h12_inaccessible_package_private_abstract_method_uses_nearer_projection() {
        // p.B extends p.A<String> and declares f(Integer), NOT overriding p.A.f(String).
        // q.C extends p.B must be rejected as not implementing abstract p.A.f(String)!
        assert_both_reject_multi(
            "nearer package subclass overload does not implement abstract generic method",
            &[
                (
                    "p/A.java",
                    "package p; public abstract class A<T> { abstract void f(T x); }",
                ),
                (
                    "p/B.java",
                    "package p; public abstract class B extends A<String> { void f(Integer x) {} }",
                ),
                ("q/C.java", "package q; public class C extends p.B {}"),
            ],
            SourceVersion::Java25,
            None,
        );
        // When p.B DOES implement f(String), q.C compiles cleanly!
        assert_compiles_ok(&[
            (
                "p/A.java",
                "package p; public abstract class A<T> { abstract void f(T x); }",
            ),
            (
                "p/B.java",
                "package p; public abstract class B extends A<String> { @Override void f(String x) {} }",
            ),
            ("q/C.java", "package q; public class C extends p.B {}"),
        ]);
    }

    #[test]
    fn h15_h16_h17_h18_type_system_end_to_end() {
        // H15: shared capture identity preserved through project_supertype (`Same<?>` -> `BiBox<CAP#1, CAP#1>`).
        // H16: lub with TypeVar intersection bound and `? super` lcta.
        // H17: ClassType.owner inference (`Outer<T>.Inner`).
        // H18: method type-parameter shadowing class type parameter and bounds tagged before receiver subst.
        run(
            r#"import java.util.*;
            class BiBox<A, B> {
                final A a; final B b;
                BiBox(A a, B b) { this.a = a; this.b = b; }
            }
            class Same<T> extends BiBox<T, T> {
                Same(T v) { super(v, v); }
            }
            class Outer<T> {
                final T val;
                Outer(T v) { this.val = v; }
                class Inner { T get() { return val; } }
            }
            class Box<T> {
                <U extends T> U keep(U u) { return u; }
                <T extends Number> T shadow(T x) { return x; }
            }
            class Main {
                static <X> String pairSame(BiBox<X, X> box) {
                    return box.a + ":" + box.b;
                }
                static <T> T fromInner(Outer<T>.Inner in) {
                    return in.get();
                }
                static <T extends Object & List<String>> int lubInter(boolean f, T t, List<Integer> li) {
                    List<?> both = f ? t : li;
                    return both.size();
                }
                static int lubSuper(boolean f, List<? super Integer> a, List<? super Number> b) {
                    var merged = f ? a : b;
                    merged.add(7);
                    return merged.size();
                }
                public static void main(String[] args) {
                    Same<?> s = new Same<>("ok");
                    Outer<String>.Inner in = new Outer<>("hi").new Inner();
                    Box<CharSequence> b = new Box<>();
                    List<Object> sink = new ArrayList<>();
                    System.out.print(
                        pairSame(s) + "|"
                        + fromInner(in) + "|"
                        + b.keep("cs") + "|"
                        + b.shadow(42) + "|"
                        + lubInter(false, new ArrayList<String>(), List.of(1, 2)) + "|"
                        + lubSuper(false, new ArrayList<Number>(), sink)
                    );
                }
            }"#,
            "ok:ok|hi|cs|42|2|1",
        );
    }

    #[test]
    fn h20_functional_interface_object_intersection_equals_and_bridges() {
        // (Object & Runnable), non-Object generic equals(T extends CharSequence) as SAM,
        // and bridge synthesis for distinct erased SAM descriptors.
        run(
            r#"@FunctionalInterface
            interface Eq<T extends CharSequence> {
                boolean equals(T x);
            }
            interface Gen<T> {
                String apply(T x);
            }
            interface Spec extends Gen<String> {
                @Override
                String apply(String x);
            }
            class Main {
                public static void main(String[] args) {
                    Object r = (Object & Runnable) () -> System.out.print("R:");
                    ((Runnable) r).run();
                    Eq<String> eq = s -> s.equals("ok");
                    Spec sp = s -> s + "!";
                    Gen<String> g = sp;
                    System.out.print(eq.equals("ok") + ":" + g.apply("hi") + ":" + sp.apply("yo"));
                }
            }"#,
            "R:true:hi!:yo!",
        );
        // Generic `boolean equals(T x)` is NOT Object.equals(Object), so adding `void run()` makes 2 SAMs!
        assert_both_reject(
            "generic equals(T) plus run() is not functional interface",
            "Main.java",
            "@FunctionalInterface
             interface Bad<T extends CharSequence> {
                 boolean equals(T x);
                 void run();
             }",
        );
        // Plain `boolean equals(Object x)` IS an Object public method, so 0 SAMs!
        assert_both_reject(
            "Object.equals(Object) alone is not a functional interface",
            "Main.java",
            "@FunctionalInterface
             interface NotSam {
                 boolean equals(Object x);
             }",
        );
    }

    #[test]
    fn h26_a_private_nested_type_accessible_in_own_header() {
        assert_compiles_ok(&[(
            "Main.java",
            "public class Main implements Comparable<Main.Key> {
                private static class Key {}
                @Override public int compareTo(Key other) { return 0; }
            }",
        )]);
    }

    #[test]
    fn h26_b_local_generic_types_and_type_var_shadowing() {
        run(
            r#"class Main {
                public static void main(String[] args) {
                    class Box<T> {
                        final T v;
                        Box(T v) { this.v = v; }
                        class Inner { T get() { return v; } }
                    }
                    class Sub extends Box<String> {
                        Sub(String s) { super(s); }
                    }
                    Box<String> anon = new Box<String>("a") {};
                    Box<String>.Inner in = new Sub("b").new Inner();
                    System.out.print(anon.v + in.get());
                }
            }"#,
            "ab",
        );
        // Type variable `T` shadows enclosing class `T`: `T<String>` and `T.Nested` must be rejected.
        assert_both_reject(
            "parameterizing shadowed type variable T",
            "Main.java",
            "class T<X> { static class Nested {} }
             class Main<T> {
                 T<String> bad1;
             }",
        );
        assert_both_reject(
            "selecting member from shadowed type variable T",
            "Main.java",
            "class T { static class Nested {} }
             class Main<T> {
                 T.Nested bad2;
             }",
        );
    }

    #[test]
    fn h26_c_local_enum_implements_constants_and_diagnostics() {
        run(
            r#"class Main {
                public static void main(String[] args) {
                    enum E implements Runnable {
                        A(1) { public void run() { System.out.print("A" + n); } },
                        B(2) { public void run() { System.out.print("B" + n); } };
                        final int n;
                        E(int n) { this.n = n; }
                    }
                    E.A.run();
                    E.B.run();
                }
            }"#,
            "A1B2",
        );
        // Local enum with bodyless constant failing to implement abstract method must be rejected.
        assert_both_reject(
            "local enum with bodyless constant missing abstract method",
            "Main.java",
            "class Main {
                void f() {
                    enum E {
                        A,
                        B { int g() { return 1; } };
                        abstract int g();
                    }
                }
            }",
        );
        // Local class member with unresolved type must emit diagnostic (not swallowed).
        assert_both_reject(
            "local class member unresolved type reported",
            "Main.java",
            "class Main {
                void f() {
                    class L { NoSuchType x; }
                }
            }",
        );
    }

    #[test]
    fn h26_d_inherited_imports_and_on_demand_class_imports() {
        run_multi(
            &[
                (
                    "p/Base.java",
                    r#"package p;
                    public class Base {
                        public static class Inherited {
                            public static class Deep {
                                public static String tag() { return "D"; }
                            }
                        }
                    }"#,
                ),
                ("p/Sub.java", "package p; public class Sub extends Base {}"),
                (
                    "q/Main.java",
                    r#"package q;
                    import java.util.AbstractMap.*;
                    import p.Sub.Inherited;
                    import p.Sub.Inherited.*;
                    import static p.Sub.Inherited.Deep.*;
                    public class Main {
                        public static void main(String[] args) {
                            SimpleEntry<String, Integer> e = new SimpleEntry<>("k", 1);
                            Inherited inh = new Inherited();
                            Deep d = new Deep();
                            System.out.print(e.getKey() + tag() + (inh != null) + (d != null));
                        }
                    }"#,
                ),
            ],
            "q.Main",
            "kDtruetrue",
        );
    }

    #[test]
    fn h26_e_static_context_clears_enclosing_type_vars() {
        assert_both_reject(
            "local class in static method extending enclosing type variable",
            "Main.java",
            "class Main<T> { static void m() { class L extends T {} } }",
        );
        assert_both_reject(
            "enum constant argument referencing enclosing type variable",
            "Main.java",
            "class Main<T> { enum E { A(new Object() { T f; }); E(Object o) {} } }",
        );
    }

    #[test]
    fn h26_f_unnamed_package_imports_rejected_from_named_package() {
        assert_both_reject_multi(
            "single-type import from unnamed package",
            &[
                ("Bar.java", "public class Bar {}"),
                (
                    "p/Main.java",
                    "package p; import Bar; class Main { Bar b; }",
                ),
            ],
            SourceVersion::Java25,
            None,
        );
        assert_both_reject_multi(
            "on-demand class import from unnamed package",
            &[
                (
                    "Bar.java",
                    "public class Bar { public static class Inner {} }",
                ),
                (
                    "p/Main.java",
                    "package p; import Bar.*; class Main { Inner i; }",
                ),
            ],
            SourceVersion::Java25,
            None,
        );
        assert_both_reject_multi(
            "static on-demand import from unnamed package",
            &[
                ("Bar.java", "public class Bar { public static int X = 1; }"),
                (
                    "p/Main.java",
                    "package p; import static Bar.*; class Main { int y = X; }",
                ),
            ],
            SourceVersion::Java25,
            None,
        );
    }

    #[test]
    fn h27_a_b_c_d_e_f_override_erasure_throws_and_sealed_rules() {
        // H27a: raw-erasure clash between inherited superclass method and superinterface method.
        assert_both_reject(
            "raw-erasure clash between Base<String>.m(T) and I.m(Object)",
            "Main.java",
            "class Base<T> { public void m(T x) {} }
             interface I { void m(Object x); }
             class Main extends Base<String> implements I {}",
        );

        // H27b: JLS §8.4.8.4 abstract superclass + abstract interface with incompatible throws allowed.
        assert_compiles_ok(&[(
            "Main.java",
            "import java.io.*; import java.sql.*;
             abstract class A { abstract Object f() throws IOException; }
             interface I { String f() throws SQLException; }
             abstract class Sub extends A implements I {}",
        )]);

        // H27c: private static hiding and private interface clashes checked.
        assert_both_reject(
            "private static method cannot hide instance method",
            "Main.java",
            "class A { public void f() {} }
             class B extends A { private static void f() {} }",
        );
        assert_both_reject(
            "private interface method cannot clash with inherited public abstract method",
            "Main.java",
            "interface I { void f(); }
             interface J extends I { private void f() {} }",
        );

        // H27d: raw supertype preserves static generic method and erases instance generic method type params.
        run(
            r#"class Base<T> {
                static <U> U idStatic(U u) { return u; }
                <U> U idInst(U u) { return u; }
            }
            class Main extends Base {
                @Override Object idInst(Object o) { return o; }
                public static void main(String[] args) {
                    String s = idStatic("ok");
                    System.out.print(s + new Main().idInst("!"));
                }
            }"#,
            "ok!",
        );

        // H27e: method throws override rejects IOException overriding throws E (strict JLS §8.4.8.3),
        // rejects wider Exception overriding throws E extends IOException, and accepts adapted method tv.
        assert_ristretto_rejects(
            &[(
                "Main.java",
                "import java.io.*;
                 class A { <E extends Exception> void f() throws E {} }
                 class B extends A { @Override <E extends Exception> void f() throws IOException {} }",
            )],
            "throws IOException cannot override throws E",
        );
        assert_both_reject(
            "throws Exception cannot override throws E extends IOException",
            "Main.java",
            "import java.io.*;
             class A { <E extends IOException> void f() throws E {} }
             class B extends A { @Override <E extends IOException> void f() throws Exception {} }",
        );
        assert_compiles_ok(&[(
            "Main.java",
            "class A { <E extends Exception, F extends E> void f() throws E {} }
             class B extends A { @Override <X extends Exception, Y extends X> void f() throws Y {} }",
        )]);

        // H27f: local and anonymous classes cannot extend/implement sealed types.
        assert_both_reject(
            "local class implementing sealed interface rejected",
            "Main.java",
            "sealed interface S {}
             final class Perm implements S {}
             class Main { void f() { final class L implements S {} } }",
        );
        assert_both_reject(
            "anonymous class implementing sealed interface rejected",
            "Main.java",
            "sealed interface S {}
             final class Perm implements S {}
             class Main { void f() { S s = new S() {}; } }",
        );
    }

    #[test]
    fn item12_short_circuit_constant_expressions() {
        run(
            r#"class Main {
                static final boolean A = false && (1 / 0 == 0);
                static final boolean B = true || (1 / 0 == 0);
                static final int C = true ? 1 : (1 / 0);
                static final int D = false ? (1 / 0) : 2;
                static int pick(int x) {
                    return switch (x) {
                        case C -> 10;
                        case D -> 20;
                        default -> 0;
                    };
                }
                public static void main(String[] args) {
                    System.out.print(A + ":" + B + ":" + pick(1) + ":" + pick(2));
                }
            }"#,
            "false:true:10:20",
        );
        // Taken division-by-zero branch is NOT a constant expression.
        assert_both_reject(
            "taken div-by-zero is not a constant expression",
            "Main.java",
            "class Main {
                static final int BAD = true ? (1 / 0) : 1;
                int f(int x) {
                    switch (x) {
                        case BAD: return 1;
                        default: return 0;
                    }
                }
            }",
        );
    }

    #[test]
    fn item13_15_16_unbox_intersection_collect_methods_and_binary_record() {
        // Item 13: unboxing intersection type & equivalent nested wildcard casts.
        // Item 15: depth-2 abstract superclass `Object m()` does not overwrite depth-1 interface `String m()`.
        run(
            r#"import java.io.*; import java.util.*;
            abstract class Grand { public abstract Object m(); }
            interface Narrow { String m(); }
            abstract class Mid extends Grand implements Narrow {}
            class Impl extends Mid { @Override public String m() { return "narrow"; } }
            class Main {
                static <T extends Integer & Serializable> int addOne(T x) { return x + 1; }
                static List<List<? extends Object>> castWild(List<List<?>> xs) {
                    return (List<List<? extends Object>>) (Object) xs;
                }
                public static void main(String[] args) {
                    Mid mid = new Impl();
                    String s = mid.m();
                    System.out.print(addOne(41) + ":" + s + ":" + (castWild(List.of()) != null));
                }
            }"#,
            "42:narrow:true",
        );

        // Item 16: binary generic record component type preserves generic signature.
        if let (Some(jdk), Some(cp)) = (openjdk_25_home(), shared_classpath())
            && let Ok(tmp) = tempfile::tempdir()
        {
            let dir = tmp.path();
            let _ = fs::write(
                dir.join("Pair.java"),
                "public record Pair<T>(T first, T second) {}",
            );
            let ok = Command::new(ristretto_test_util::jdk::tool_path(jdk, "javac"))
                .current_dir(dir)
                .arg("Pair.java")
                .status()
                .is_ok_and(|s| s.success());
            if ok {
                let opts = CompilerOptions {
                    class_path: vec![dir.to_owned()],
                    use_default_class_path: false,
                    ..CompilerOptions::default()
                };
                if let Ok(cp) = cp.with_user_classpath(&opts) {
                    let out = Compiler::with_classpath(opts, Arc::new(cp)).compile_sources(&[
                        SourceUnit::new(
                            "Use.java",
                            "class Use {
                                static int check(Pair<String> p) {
                                    return switch (p) {
                                        case Pair<String>(String a, String b) -> a.length() + b.length();
                                    };
                                }
                            }",
                        ),
                    ]);
                    assert!(
                        out.is_ok(),
                        "binary generic record components must preserve generic type: {out:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn item18_a_imports_and_nested_inheritance() {
        // Canonical same-type duplicate import allowed (`p.Base.Inner` == `p.Sub.Inner`).
        assert_compiles_ok(&[
            (
                "p/Base.java",
                "package p; public class Base { public static class Inner {} }",
            ),
            ("p/Sub.java", "package p; public class Sub extends Base {}"),
            (
                "q/Use.java",
                "package q; import p.Base.Inner; import p.Sub.Inner; class Use { Inner i; }",
            ),
        ]);

        // Static import of non-static inner class rejected.
        assert_both_reject_multi(
            "static import of non-static inner class",
            &[
                (
                    "p/O.java",
                    "package p; public class O { public class Inner {} }",
                ),
                (
                    "q/Use.java",
                    "package q; import static p.O.Inner; class Use {}",
                ),
            ],
            SourceVersion::Java25,
            None,
        );

        // Single-static type import conflicting with single-type import rejected.
        assert_both_reject_multi(
            "single-static type import conflicts with single-type import",
            &[
                (
                    "p/A.java",
                    "package p; public class A { public static class X {} }",
                ),
                (
                    "p/B.java",
                    "package p; public class B { public static class X {} }",
                ),
                (
                    "q/Use.java",
                    "package q; import static p.A.X; import p.B.X; class Use {}",
                ),
            ],
            SourceVersion::Java25,
            None,
        );

        // Private nested type not inherited even within same nest.
        assert_both_reject(
            "private nested type not inherited in same nest",
            "Main.java",
            "class Outer { static class A { private static class P {} } static class B extends A {} B.P x; }",
        );

        // Package-private nested type lost across intervening package.
        assert_both_reject_multi(
            "package-private nested type lost across intervening package",
            &[
                (
                    "p/A.java",
                    "package p; public class A { static class N {} }",
                ),
                ("q/B.java", "package q; public class B extends p.A {}"),
                ("p/C.java", "package p; class C extends q.B { N field; }"),
            ],
            SourceVersion::Java25,
            None,
        );
    }

    #[test]
    fn item18_b_bounds_meta_annotations_constants_and_cycles() {
        // Box<? extends List<Integer>> rejected for Box<T extends ArrayList<String>>.
        assert_both_reject(
            "wildcard bound not erased when checking parameterized upper bound",
            "Main.java",
            "import java.util.*;
             class Box<T extends ArrayList<String>> {}
             class Main { Box<? extends List<Integer>> b; }",
        );

        // User-defined `@FunctionalInterface` in same package does not trigger java.lang check.
        assert_compiles_ok(&[(
            "p/Main.java",
            "package p;
             @interface FunctionalInterface {}
             @FunctionalInterface
             interface NotSam { void a(); void b(); }",
        )]);

        // Compact constructor parameter shadows static final constant field.
        assert_both_reject(
            "compact constructor parameter shadows constant field",
            "Main.java",
            "class Main {
                static final int X = 1;
                record R(int X) {
                    R {
                        int k = 0;
                        switch (k) {
                            case X: break;
                        }
                    }
                }
            }",
        );

        // Enclosing-type inheritance cycle and nested member same-name declaration rejected.
        assert_both_reject(
            "enclosing-type inheritance cycle Outer extends Outer.Inner",
            "Main.java",
            "class Outer extends Outer.Inner { static class Inner {} }",
        );
        assert_both_reject(
            "nested member same-name declaration A -> B -> A",
            "Main.java",
            "class A { class B { class A {} } }",
        );
    }

    #[test]
    fn item19_bounds_class_modifiers_outer_wildcard_and_jls_iface_equiv() {
        // Non-class/interface/typevar bounds in intersection cast rejected.
        assert_both_reject(
            "array type in intersection cast rejected",
            "Main.java",
            "import java.io.*;
             class Main { Object f(Object o) { return (String[] & Serializable) o; } }",
        );

        // Illegal class modifiers rejected.
        assert_both_reject("final interface", "Main.java", "final interface I {}");
        assert_both_reject("abstract enum", "Main.java", "abstract enum E { A }");
        assert_both_reject(
            "abstract record",
            "Main.java",
            "abstract record R(int x) {}",
        );
        assert_both_reject(
            "final non-sealed class",
            "Main.java",
            "sealed class A permits B {} final non-sealed class B extends A {}",
        );
        assert_both_reject(
            "multiple access modifiers on class",
            "Main.java",
            "class Outer { public private class Inner {} }",
        );

        // Direct supertype outer-segment wildcard rejected (strict JLS §8.1.4).
        assert_ristretto_rejects(
            &[(
                "Main.java",
                "class Outer<T> { class Inner {} }
                 class Sub extends Outer<?>.Inner { Sub(Outer<?> o) { o.super(); } }",
            )],
            "direct supertype outer-segment wildcard Outer<?>.Inner",
        );
        assert_both_reject(
            "direct supertype inner wildcard Outer<String>.Inner<?>",
            "Main.java",
            "class Outer<T> { class Inner<U> {} }
             class Sub extends Outer<String>.Inner<?> { Sub(Outer<String> o) { o.super(); } }",
        );

        // Inherited interface I<List<?>> vs I<List<? extends Object>> accepted via JLS equivalence.
        assert_compiles_ok(&[(
            "Main.java",
            "import java.util.*;
             interface I<T> {}
             interface A extends I<List<?>> {}
             interface B extends I<List<? extends Object>> {}
             interface C extends A, B {}",
        )]);
    }
}

#[test]
fn jdk25_wildcard_projection_during_inference() {
    run(
        "import java.util.*;
        class Main {
            static int size(List<?> values) {
                return new ArrayList<>(values).size() + List.copyOf(values).size();
            }
            public static void main(String[] args) { System.out.print(size(List.of(1, 2))); }
        }",
        "4",
    );
    assert_both_reject(
        "different captures cannot be unified",
        "Main.java",
        "import java.util.*; class Main {
            static <T> void same(Collection<T> a, Collection<T> b) {}
            void test(List<?> a, List<?> b) { same(a, b); }
        }",
    );
}

#[test]
fn jdk25_type_import_requires_canonical_member() {
    assert_compiles_ok(&[
        (
            "p/Base.java",
            "package p; public interface Base { enum Kind { X } }",
        ),
        (
            "p/Sub.java",
            "package p; public class Sub implements Base {}",
        ),
        (
            "p/Other.java",
            "package p; public class Other { public enum Kind { Y } }",
        ),
        (
            "Main.java",
            "import p.Sub.*; import static p.Other.*; class Main { Kind k = Kind.Y; }",
        ),
        (
            "Test.java",
            "import static p.Sub.*; class Test { Kind k = Kind.X; }",
        ),
    ]);
}

#[test]
fn jdk25_local_and_anonymous_recursive_bounds() {
    assert_compiles_ok(&[(
        "Main.java",
        "interface Sink<T, S extends Sink<T, S>> {}
         interface Mapper<S extends Sink<String, S>> {}
         class Main {
             <T> void f() { class Local implements Sink<T, Local> {} }
             void g() {
                 class Local implements Sink<String, Local> {}
                 Mapper<Local> mapper = new Mapper<>() {};
             }
         }",
    )]);
    assert_both_reject(
        "local self reference must satisfy the actual bound",
        "Main.java",
        "interface Sink<T, S extends Sink<String, S>> {}
         class Main { void f() { class Local implements Sink<Integer, Local> {} } }",
    );
}

#[test]
fn jdk25_inherited_generic_methods() {
    assert_compiles_ok(&[(
        "Main.java",
        "import java.util.function.Function;
         interface MapOp<T> { <R> Pipeline<R> map(Function<? super T, ? extends R> f); }
         class Pipeline<T> implements MapOp<T> {
             public <R> Pipeline<R> map(Function<? super T, ? extends R> f) {
                 return new Pipeline<>() {};
             }
         }
         class Parent<T> implements Comparable<T> {
             public int compareTo(Object other) { return 0; }
         }
         class Main extends Parent<String> {}",
    )]);
    assert_both_reject(
        "unrelated superclass overload does not implement specialized interface",
        "Main.java",
        "class Parent { public int compareTo(Object o) { return 0; } }
         class Main extends Parent implements Comparable<String> {}",
    );
}

#[test]
fn jdk25_target_typed_return_and_inner_pattern() {
    assert_compiles_ok(&[(
        "Main.java",
        "class Main<T> {
            interface Base<U> {}
            class Inner<U> implements Base<U> {}
            boolean matches(Base<T> b) { return b instanceof Inner<?> i; }
            <U extends Number> U get() { return null; }
            void take(Integer i) {}
            void test() { take(get()); }
        }",
    )]);
    assert_both_reject(
        "inner pattern with unknown enclosing type",
        "Main.java",
        "class Main<T> {
            interface Base<U> {}
            class Inner<U> implements Base<U> {}
            boolean matches(Base<String> b) { return b instanceof Inner<?> i; }
        }",
    );
}

#[test]
fn jdk25_lambda_return_inference() {
    assert_compiles_ok(&[(
        "Main.java",
        "import java.util.*;
         import java.util.function.Function;
         interface Attribute<A extends Attribute<A>> {}
         interface Tag extends Attribute<Tag> {}
         interface Result<T> {
             Optional<T> value();
             static <T> Result<T> from(Optional<T> t) { return null; }
         }
         class Main {
             static <T> Result<T> find(Function<String, Result<T>> f) { return null; }
             Optional<String> s = find(m -> Result.from(m.isEmpty()
                     ? Optional.empty() : Optional.of(m))).value();
             List<Attribute<?>> copy(List<Attribute<?>> a) {
                 return a.stream().map(x -> switch (x) {
                     case Tag t -> t;
                     default -> x;
                 }).toList();
             }
         }",
    )]);
}

#[test]
fn jdk25_capture_after_definite_assignment() {
    run(
        r#"class Main {
            static Runnable make(int i) {
                final String s;
                if (false) s = "dead"; else s = "ok";
                switch (i) {
                    case 1: int n = 1; return () -> System.out.print(s + n);
                    default: n = 2; return null;
                }
            }
            public static void main(String[] args) { make(1).run(); }
        }"#,
        "ok1",
    );
}
