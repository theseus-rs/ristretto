//! Switch coverage, scope, and checked exception flow.
use crate::harness::{assert_both_reject, assert_compiles_ok};

#[test]
fn recursive_record_requires_coverage_of_all_columns() {
    assert_both_reject(
        "partial recursive record",
        "Main.java",
        "record R(R next, Object x){} class Main {int f(R r) {return switch(r) {case R(var a, String s)->1;};}}",
    );
    assert_compiles_ok(&[(
        "Main.java",
        "record R(R next, Object x){} class Main {int f(R r) {return switch(r) {case R(var a, var s)->1;};}}",
    )]);
}

#[test]
fn wide_record_requires_coverage_of_last_column() {
    let args = (0..13)
        .map(|n| format!("int i{n}"))
        .collect::<Vec<_>>()
        .join(",");
    assert_both_reject(
        "partial wide record",
        "Main.java",
        &format!(
            "record R({args}, Object x){{}} class Main {{int f(R r) {{return switch(r) {{case R({args}, String s)->1;}};}}}}"
        ),
    );
}

#[test]
fn generic_sealed_switch_excludes_impossible_instantiations() {
    assert_compiles_ok(&[(
        "Main.java",
        "sealed interface I<T>{} final class A implements I<String>{} final class B implements I<Object>{} class Main {int f(I<Object> i) {return switch (i) {case B b->1;};}}",
    )]);
    assert_both_reject(
        "both implementations possible",
        "Main.java",
        "sealed interface I<T>{} final class A implements I<String>{} final class B implements I<Object>{} class Main {int f(I<?> i) {return switch (i) {case B b->1;};}}",
    );
}

#[test]
fn multiple_pattern_bindings_in_one_label_are_illegal() {
    assert_both_reject(
        "multiple bindings",
        "Main.java",
        "class Main {int f(Object o){return switch(o){case Integer i,String s->1;default->2;};}}",
    );
    assert_compiles_ok(&[(
        "Main.java",
        "class Main {int f(Object o){return switch(o){case Integer _,String _->1;default->2;};}}",
    )]);
}

#[test]
fn guard_references_require_effective_finality() {
    assert_both_reject(
        "guard reads mutated variable",
        "Main.java",
        "class Main {int f(Object x) {int i=0; i++; return switch (x){ case String s when i>0 -> 1; default -> 0;};}}",
    );
    assert_both_reject(
        "mutation after guard",
        "Main.java",
        "class Main {void f(Object x,int i) {switch (x){case String s when i>0 -> {} default -> {}} i++;}}",
    );
    assert_compiles_ok(&[(
        "Main.java",
        "class Main {int i; int f(Object x) {return switch(x){case String s when ++i>0 -> 1; default -> 0;};}}",
    )]);
}

#[test]
fn guard_cannot_modify_pattern_binding() {
    assert_both_reject(
        "guard mutates binding",
        "Main.java",
        r#"class Main {int f(Object x) {return switch(x){case String s when (s="a")!=null -> 1; default -> 0;};}}"#,
    );
}

#[test]
fn constructor_prologue_cannot_return() {
    let (errors, _) = assert_both_reject(
        "pre-super return",
        "Main.java",
        "class Main {Main(boolean b){ if(b) return;super(); }}",
    )
    .unwrap_or_default();
    assert!(!errors.contains("internal compiler error"), "{errors}");
}

const RUN: &str = "import java.io.*; interface F<E extends Exception>{void run() throws E;} class Main { static <E extends Exception> void run(F<E> f) throws E {f.run();} static void g() throws IOException{throw new IOException();}";

#[test]
fn lambda_inference_accounts_for_implicit_close() {
    assert_both_reject(
        "resource close escapes lambda",
        "Main.java",
        &format!(
            "{RUN} {}",
            "static class R implements AutoCloseable{public void close()throws IOException {throw new IOException();}} void go(){run(()->{try(R r=new R()){} });}}"
        ),
    );
}

#[test]
fn lambda_inference_uses_precise_rethrows() {
    assert_compiles_ok(&[(
        "Main.java",
        &format!(
            "{RUN} {}",
            "void go()throws IOException{run(()->{try{g();}catch(Exception e){throw e;}});}}"
        ),
    )]);
}

#[test]
fn lambda_inference_honors_abrupt_finally() {
    assert_compiles_ok(&[(
        "Main.java",
        &format!(
            "{RUN} {}",
            "void go(){run(()->{try{g();}finally{return;}});}}"
        ),
    )]);
}

#[test]
fn inherited_throws_prefer_more_specific_interface() {
    for parents in ["A,B", "B,A"] {
        assert_compiles_ok(&[(
            "Main.java",
            &format!(
                "interface A{{void f() throws Exception;}} interface B extends A{{void f();}} interface C extends {parents}{{}} class Main {{void g(C c){{c.f();}}}}"
            ),
        )]);
    }
}

#[test]
fn enum_constants_cannot_throw_checked_exceptions() {
    assert_both_reject(
        "enum constructor throws",
        "Main.java",
        "enum Main {A; Main() throws Exception{throw new Exception();} }",
    );
}

#[test]
fn local_is_in_scope_in_its_initializer() {
    assert_both_reject(
        "local shadows field",
        "Main.java",
        "class Main{static int x=42; void f(){int x=x;}}",
    );
    assert_compiles_ok(&[(
        "Main.java",
        "class Main{static int x=42; void f(){int x=Main.x;}}",
    )]);
}

mod expressions {
    use crate::harness::{assert_both_reject, compile_and_run_jvm};

    fn run(source: &str, expected: &str) {
        if let Some(actual) = compile_and_run_jvm(&[("Main.java", source)], "Main") {
            assert_eq!(expected, actual);
        }
    }

    #[test]
    fn block_lambda_infers_from_individually_boxed_returns() {
        run(
            "import java.util.function.Supplier;
            class Main {
                static <T> T call(Supplier<T> f) { return f.get(); }
                public static void main(String[] a) {
                    var o = call(() -> { if (a.length == 0) return 1; return 2L; });
                    System.out.print(o.getClass().getSimpleName());
                }
            }",
            "Integer",
        );
    }

    #[test]
    fn switch_argument_uses_object_target() {
        run(
            "class Main {
                static void f(Object o) { System.out.print(o.getClass().getSimpleName()); }
                public static void main(String[] a) {
                    f(switch(a.length) { case 0 -> 1; default -> 2.0; });
                }
            }",
            "Integer",
        );
    }

    #[test]
    fn reference_conditional_argument_uses_object_target() {
        run(
            "class Main {
                static <T> T id(T t) { return t; }
                static void f(Object o) { System.out.print(o.getClass().getSimpleName()); }
                public static void main(String[] a) { f(a.length == 0 ? id(1) : 2.0); }
            }",
            "Integer",
        );
    }

    #[test]
    fn numeric_switch_operand_keeps_conditional_standalone() {
        run(
            "class Main {
                public static void main(String[] a) {
                    Object o = a.length == 0 ? switch(a.length) { default -> 1; } : 2.0;
                    System.out.print(o.getClass().getSimpleName());
                }
            }",
            "Double",
        );
    }

    #[test]
    fn guard_binding_shadows_field_in_both_kinds_of_switch() {
        run(
            r#"class Main {
                static String s = "field";
                static void show(Object x) {
                    switch (x) {
                        case Object o when o instanceof String s -> System.out.print(s);
                        default -> {}
                    }
                    System.out.print(switch (x) {
                        case Object o when o instanceof String s -> s.length();
                        default -> 0;
                    });
                }
                public static void main(String[] a) { show("abc"); }
            }"#,
            "abc3",
        );
    }

    #[test]
    fn pattern_survives_abrupt_alternative() {
        run(
            r#"class Main {
                static String s = "field";
                static String attempt(Object o) {
                    if (!(o instanceof String s)) { try { return "-"; } finally {} }
                    return s;
                }
                static String loop(Object o) {
                    if (!(o instanceof String s)) while (true) {}
                    return s;
                }
                static String dispatch(Object o) {
                    if (!(o instanceof String s)) { switch (o) { default: return "-"; } }
                    return s;
                }
                static String reachable(Object o) {
                    if (!(o instanceof String s)) while (true) { if (o != null) break; }
                    return s;
                }
                public static void main(String[] a) {
                    System.out.print(attempt("a") + loop("b") + dispatch("c") + reachable("d"));
                }
            }"#,
            "abcfield",
        );
    }

    #[test]
    fn switch_statement_inside_expression_can_yield() {
        run(
            "class Main {
                static int f(int x) {
                    return switch (x) {
                        case 1 -> { switch (x) { case 1: yield 42; } yield 0; }
                        default -> 1;
                    };
                }
                public static void main(String[] a) { System.out.print(f(1)); }
            }",
            "42",
        );
    }

    #[test]
    fn nested_switch_cannot_return_out_of_switch_expression() {
        assert_both_reject(
            "nested return",
            "Main.java",
            "class Main { int f(int x) { return switch (x) {
                case 1 -> { switch (x) { case 1: return 42; } yield 0; }
                default -> 1;
            }; } }",
        );
    }

    #[test]
    fn default_dominates_subsequent_pattern() {
        assert_both_reject(
            "default dominates",
            "Main.java",
            "class Main { int f(Object o) { return switch (o) {
                default -> 1; case String s -> 2;
            }; } }",
        );
    }

    #[test]
    fn switch_statement_rule_discards_polymorphic_result() {
        run(
            r#"import java.lang.invoke.*;
            class Main {
                public static void main(String[] a) throws Throwable {
                    MethodHandle m = MethodHandles.empty(MethodType.methodType(void.class));
                    switch (a.length) { default -> m.invokeExact(); }
                    System.out.print("ok");
                }
            }"#,
            "ok",
        );
    }

    #[test]
    fn resource_initializer_sees_its_own_name() {
        assert_both_reject(
            "resource self-reference",
            "Main.java",
            "class Main implements AutoCloseable {
                public void close() {} Main r; void f() { try (Main r = r) {} }
            }",
        );
    }

    #[test]
    fn resource_cannot_infer_null_type() {
        assert_both_reject(
            "null resource",
            "Main.java",
            "class Main { void f() throws Exception { try (var r = null) {} } }",
        );
    }

    #[test]
    fn switch_results_constrain_a_generic_argument() {
        run(
            "class Main {
                static <T> T id(T x) { return x; }
                public static void main(String[] a) {
                    var n = id(switch (a.length) { case 0 -> 42; default -> 0; });
                    System.out.print(n.intValue());
                }
            }",
            "42",
        );
    }

    #[test]
    fn reference_conditional_still_targets_nested_switch() {
        run(
            r#"class Main {
                public static void main(String[] a) {
                    Object o = a.length == 0 ? switch (a.length) {
                        case 0 -> 1;
                        default -> 2.0;
                    } : "other";
                    System.out.print(o.getClass().getSimpleName());
                }
            }"#,
            "Integer",
        );
    }

    #[test]
    fn mixed_results_constrain_generic_reference_argument() {
        run(
            "class Main {
                static <T> T id(T x) { return x; }
                public static void main(String[] a) {
                    var x = id(a.length == 0 ? id(1) : 2.0);
                    System.out.print(x.intValue());
                    System.out.print(x.getClass().getSimpleName());
                }
            }",
            "1Integer",
        );
    }

    #[test]
    fn cannot_return_from_initializer() {
        assert_both_reject(
            "initializer return",
            "Main.java",
            "class Main { static { if (System.nanoTime() > 0) return; } }",
        );
    }
}

mod record_and_switch_flow {
    use crate::harness::{
        assert_both_reject, assert_compiles_ok, compile_and_run_jvm, shared_classpath,
    };
    use ristretto_compiler::{Compiler, CompilerOptions, Error};
    use std::fs;
    use std::path::Path;

    macro_rules! reject {
        ($name:ident, $source:literal) => {
            #[test]
            fn $name() {
                assert_both_reject(stringify!($name), "Main.java", $source);
            }
        };
    }

    reject!(
        compact_field_before_implicit_assignment,
        "record R(int x){R{System.out.print(this.x);}}"
    );
    reject!(
        compact_field_in_lambda,
        "record R(int x){R{java.util.function.IntSupplier f=()->this.x;}}"
    );
    reject!(
        local_compact_field_read,
        "class Main {void f(){record R(int x){R{int y=this.x;}}}}"
    );
    reject!(
        local_canonical_missing_assignment,
        "class Main {void f(){record R(int x){R(int x){}} System.out.print(new R(4).x());}}"
    );
    reject!(
        local_canonical_double_assignment,
        "class Main {void f(){record R(int x){R(int x){this.x=x;this.x=2;}}}}"
    );
    reject!(
        local_delegating_record_reassignment,
        "class Main {void f(){record R(int x){R(int x){this.x=x;} R(){this(1);this.x=2;}}}}"
    );
    reject!(
        local_delegating_class_reassignment,
        "class Main {void f(){class X {final int x; X(int v){x=v;} X(){this(1); x=2;}}}}"
    );
    reject!(
        local_default_constructor_checked_super,
        "class Main {static class B{B() throws java.io.IOException{throw new java.io.IOException();}}
        public static void main(String[] a){class X extends B{} new X();}}"
    );
    reject!(
        local_default_constructor_local_super,
        "class Main {void f(){class Y {Y() throws java.io.IOException{}} class Z extends Y{}}}"
    );
    reject!(
        local_enum_constructor_exception,
        "class Main {void f(){enum E {A; E() throws java.io.IOException {throw new java.io.IOException();}} System.out.print(E.A);}}"
    );
    reject!(
        or_redefines_true_binding,
        "class Main {void f(Object o){System.out.println(o instanceof String s || o instanceof Integer s);}}"
    );
    reject!(
        and_redefines_false_binding,
        "class Main {void f(Object o){if(!(o instanceof String s) && !(o instanceof Integer s)) System.out.println(4);}}"
    );
    reject!(
        or_redefines_nested_record_binding,
        "record R(int x){} class Main {boolean f(Object o){return (o instanceof R(int x) && x>0) || o instanceof String x;}}"
    );
    reject!(
        default_dominates_null,
        "class Main {int f(Object o){return switch(o){default->1;case null->2;};}}"
    );
    reject!(
        combined_null_default_dominates_constant,
        "class Main {int f(Integer i){return switch(i){case null,default->1;case 1->2;};}}"
    );
    reject!(
        dominated_pattern_in_same_arm,
        "class Main {int f(Object c){return switch(c){case Object _,String _ -> 1;};}}"
    );
    reject!(
        constant_case_cannot_have_guard,
        "class Main {int f(int i){return switch(i){case 0 when i>0 ->1; default ->2;};}}"
    );

    #[test]
    fn valid_binding_and_switch_orders() {
        assert_compiles_ok(&[(
            "Main.java",
            "class Main {
                boolean f(Object o){return o instanceof String s || !(o instanceof Integer s);}
                boolean g(Object o){return !(o instanceof String s) && o instanceof Integer s;}
                boolean h(Object o){return o instanceof String _ || o instanceof Integer _;}
                int order(Object c){return switch(c){case String _,Object _ -> 1;};}
                int fallback(int n){return switch(n){default->2;case 1->1;};}
            }",
        )]);
    }

    #[test]
    fn compact_parameter_is_assigned() {
        assert_compiles_ok(&[(
            "Main.java",
            "record Main(int x){ Main {if(x<0)x=-x;} void f(){record R(int x){R{x++;}}} }",
        )]);
    }

    #[test]
    fn delegated_local_field_is_assigned() {
        let src = "class Main {public static void main(String[] a){
            class X {final int x; X(int v){x=v;} X(){this(1); System.out.print(x);}} new X();}}";
        if let Some(actual) = compile_and_run_jvm(&[("Main.java", src)], "Main") {
            assert_eq!("1", actual);
        }
    }

    fn check_binding(statement: &str) {
        let src = format!(
            r#"class Main {{static String s="field";public static void main(String[]a){{
            Object o="test";if(!(o instanceof String s)) {statement} System.out.print(s);}}}}"#
        );
        if let Some(actual) = compile_and_run_jvm(&[("Main.java", &src)], "Main") {
            assert_eq!("test", actual);
        }
    }

    #[test]
    fn abrupt_do_body_preserves_pattern() {
        check_binding("do{return;}while(false);");
    }

    #[test]
    fn abrupt_finally_cancels_break() {
        check_binding("while(true){try{break;}finally{return;}}");
    }

    #[test]
    fn boolean_switch_yield_in_try_runs() {
        let src = "class Main{static int f(int i){final int x;
            if(switch(i){case 1:try{yield (x=1)>0;}finally{} default:yield false;})return x;
            return 0;} public static void main(String[]a){System.out.print(f(1)+f(2));}}";
        if let Some(actual) = compile_and_run_jvm(&[("Main.java", src)], "Main") {
            assert_eq!("1", actual);
        }
    }

    #[test]
    fn negated_boolean_switch_restores_operands_and_runs_finally_once() {
        let src = "class Main{static int count; static int f(int i){int x;
            return 8+(!(switch(i){case 1->{try{yield (x=i)>0;}finally{count++;}}
                default->false;})?0:x);}
            public static void main(String[]a){System.out.print(f(1)+f(2)+count);}}";
        if let Some(actual) = compile_and_run_jvm(&[("Main.java", src)], "Main") {
            assert_eq!("18", actual);
        }
    }

    #[test]
    fn boolean_switch_tracks_unassigned_final_on_false() {
        let src = r#"class Main{static int f(String s){final int x;
            if(!switch(s){case "a"->{x=1;yield true;} default->false;}) x=2;
            return x;}
            public static void main(String[]a){System.out.print(f("a")+f("b"));}}"#;
        if let Some(actual) = compile_and_run_jvm(&[("Main.java", src)], "Main") {
            assert_eq!("3", actual);
        }
    }

    #[test]
    fn completing_loops_do_not_expose_pattern() {
        let src = r#"class Main {static String s="field";public static void main(String[]a){
            Object o="test";
            if(!(o instanceof String s)) do{continue;}while(false);
            System.out.print(s);
            if(!(o instanceof String s)) label: do{continue label;}while(false);
            System.out.print(s);
            if(!(o instanceof String s)) while(true){try{return;}finally{break;}}
            System.out.print(s);
            if(!(o instanceof String s)) while(true){if(a.length==0)break; try{break;}finally{return;}}
            System.out.print(s);}}"#;
        if let Some(actual) = compile_and_run_jvm(&[("Main.java", src)], "Main") {
            assert_eq!("fieldfieldfieldfield", actual);
        }
    }

    #[test]
    fn boolean_switch_tracks_assignment_on_true() {
        assert_compiles_ok(&[(
            "Main.java",
            "class Main{int f(int i){int x; if(switch(i){case 1->(x=1)>0;default->false;})return x;return 0;}}",
        )]);
    }

    #[test]
    fn boolean_switch_tracks_assignment_on_false_yield() {
        assert_compiles_ok(&[(
            "Main.java",
            "class Main{int f(int i){int x; if(switch(i){case 1->{yield (x=1)>0;}default->true;})return 0;return x;}}",
        )]);
    }

    reject!(
        boolean_switch_requires_all_true_paths,
        "class Main{int f(int i){int x; if(switch(i){case 1->(x=1)>0;default->true;})return x;return 0;}}"
    );

    fn headers(dir: &Path, sources: &[(&str, &str)], modular: bool) -> Option<Compiler> {
        let cp = shared_classpath()?;
        let mut options = CompilerOptions {
            output_dir: Some(dir.join("out")),
            header_output_dir: Some(dir.join("headers")),
            implicit_class_generation: false,
            use_default_class_path: false,
            ..CompilerOptions::default()
        };
        if modular {
            options.module_source_path.push(dir.join("src"));
        } else {
            options.source_path.push(dir.join("src"));
        }
        for (name, source) in sources {
            let path = dir.join("src").join(name);
            fs::create_dir_all(path.parent().unwrap_or(dir)).expect("mkdir");
            fs::write(&path, source).expect("write source");
            options.source_files.push(path);
        }
        Some(Compiler::with_classpath(options, cp))
    }

    fn implicit_header(fast: bool) {
        let dir = tempfile::tempdir().expect("tempdir");
        let Some(c) = headers(
            dir.path(),
            &[("A.java", "class A {B b; native int own();}")],
            false,
        ) else {
            return;
        };
        fs::write(
            dir.path().join("src/B.java"),
            "class B {native void test();}",
        )
        .expect("B");
        let h = dir.path().join("headers");
        fs::create_dir_all(&h).expect("mkdir");
        fs::write(h.join("B.h"), "keep").expect("existing header");
        if fast {
            c.compile_files_fast_exit().expect("fast");
        } else {
            c.compile_files().expect("normal");
        }
        assert!(h.join("A.h").is_file());
        assert!(!dir.path().join("out/B.class").exists());
        assert_eq!("keep", fs::read_to_string(h.join("B.h")).expect("B.h"));
    }

    #[test]
    fn implicit_none_preserves_dependency_header() {
        implicit_header(false);
    }

    #[test]
    fn implicit_none_preserves_dependency_header_fast() {
        implicit_header(true);
    }

    #[test]
    fn implicit_none_omits_packaged_dependency_without_explicit_headers() {
        let dir = tempfile::tempdir().expect("tempdir");
        let Some(c) = headers(dir.path(), &[("B.java", "class B {p.A a;}")], false) else {
            return;
        };
        fs::create_dir_all(dir.path().join("src/p")).expect("mkdir");
        fs::write(
            dir.path().join("src/p/A.java"),
            "package p; public class A {native void f();}",
        )
        .expect("A");
        c.compile_files().expect("compile");
        assert!(dir.path().join("out/B.class").is_file());
        assert!(!dir.path().join("out/p/A.class").exists());
        assert!(!dir.path().join("headers/p_A.h").exists());
    }

    #[test]
    fn header_includes_superclass_constants_in_order() {
        let dir = tempfile::tempdir().expect("tempdir");
        let Some(c) = headers(dir.path(), &[("C.java",
            "interface I{int IC=10;} class P implements I{public static final int MAGIC=42; public static final int X=1;}
             class M extends P{} class C extends M{public static final int X=5; native int f();}")], false) else {return};
        c.compile_files().expect("compile");
        let header = fs::read_to_string(dir.path().join("headers/C.h")).expect("C.h");
        assert!(header.contains("#define C_MAGIC 42L"), "{header}");
        let base = header.find("#define C_X 1L").expect("base");
        let derived = header.find("#define C_X 5L").expect("derived");
        assert!(base < derived);
        assert!(!header.contains("C_IC"));
    }

    fn collision(sources: &[(&str, &str)], modular: bool, file: &str) {
        let dir = tempfile::tempdir().expect("tempdir");
        let Some(c) = headers(dir.path(), sources, modular) else {
            return;
        };
        let h = dir.path().join("headers");
        fs::create_dir_all(&h).expect("mkdir");
        fs::write(h.join(file), "keep").expect("existing header");
        let Err(Error::CompilationFailed { rendered, .. }) = c.compile_files() else {
            panic!("expected native header file collision for {file}");
        };
        assert!(
            rendered.contains("native header file collision") && rendered.contains(file),
            "{rendered}"
        );
        assert_eq!("keep", fs::read_to_string(h.join(file)).expect("header"));
    }

    #[test]
    fn nested_class_header_collision() {
        collision(
            &[(
                "p/A.java",
                "package p; class A_B {native void f();} class A{static class B{native void g();}}",
            )],
            false,
            "p_A_B.h",
        );
    }

    #[test]
    fn module_header_collision() {
        collision(
            &[
                ("alpha/module-info.java", "module alpha {exports p;}"),
                (
                    "alpha/p/X.java",
                    "package p;public class X{native int alpha();}",
                ),
                ("beta/module-info.java", "module beta {exports p;}"),
                (
                    "beta/p/X.java",
                    "package p;public class X{native int beta();}",
                ),
            ],
            true,
            "p_X.h",
        );
    }
}

mod sema_review_fixes {
    use crate::harness::{
        assert_both_reject, assert_both_reject_multi, assert_compiles_ok, compile_and_run_jvm,
        make_compiler, shared_classpath,
    };
    use ristretto_compiler::{
        ColorMode, Compiler, CompilerOptions, ErrorFormat, SourceUnit, SourceVersion, TargetVersion,
    };

    fn assert_ristretto_rejects(name: &str, source: &str) {
        let Some(compiler) = make_compiler(
            SourceVersion::Java25,
            None,
            ErrorFormat::Annotated,
            ColorMode::Never,
        ) else {
            return;
        };
        let res = compiler.compile_sources(&[SourceUnit::new("Main.java", source)]);
        assert!(
            res.is_err(),
            "[{name}] expected ristretto_compiler to reject invalid source, but it compiled cleanly"
        );
    }

    #[test]
    fn c2_flexible_ctor_prologue_vs_instance_initializer() {
        assert_both_reject(
            "double assign across prologue and throwing instance init",
            "Main.java",
            "class DoubleAssign {
                final int a;
                { if (Boolean.getBoolean(\"x\")) { a = 2; throw new RuntimeException(); } }
                DoubleAssign() { a = 1; super(); }
            }",
        );
        assert_compiles_ok(&[(
            "Main.java",
            "class ValidPrologue {
                final int a;
                { a = 2; }
                ValidPrologue(boolean flag) {
                    if (flag) { a = 1; throw new RuntimeException(); }
                    super();
                }
            }",
        )]);
        assert_both_reject(
            "one ctor assigns in prologue before instance init assigns",
            "Main.java",
            "class TwoCtors {
                final int a;
                { a = 2; }
                TwoCtors() { a = 1; super(); }
                TwoCtors(int x) { super(); }
            }",
        );
        assert_both_reject(
            "qualified super evaluates qualifier expression before instance init",
            "Main.java",
            "class Outer { class Inner {} }
            class Sub extends Outer.Inner {
                final int x;
                { x = 1; }
                Sub(Outer o) { ((x = 2) > 0 ? o : o).super(); }
            }",
        );
    }

    #[test]
    fn c6_varset_top_remove_and_initialized_var_ef() {
        assert_both_reject(
            "uninitialized local read in unreachable code",
            "Main.java",
            "class Main {
                int f() {
                    if (true) return 1;
                    int uninit;
                    return uninit;
                }
            }",
        );
        assert_both_reject(
            "double blank final assign inside if (false)",
            "Main.java",
            "class Main {
                void f() {
                    if (false) {
                        final int x;
                        x = 1;
                        x = 2;
                    }
                }
            }",
        );
        assert_both_reject(
            "local declared and reassigned inside if (false) is not effectively final",
            "Main.java",
            "class Main {
                void f() {
                    if (false) {
                        int x;
                        x = 1;
                        x = 2;
                        Runnable r = () -> System.out.println(x);
                    }
                }
            }",
        );
        assert_both_reject(
            "initialized local declared and reassigned inside if (false) is not effectively final",
            "Main.java",
            "class Main {
                void f() {
                    if (false) {
                        int x = 1;
                        x = 2;
                        Runnable r = () -> System.out.println(x);
                    }
                }
            }",
        );
        assert_ristretto_rejects(
            "initialized local mutated inside if (false) violates JLS 4.12.4",
            "class Main {
                void f() {
                    int x = 1;
                    if (false) { x = 2; }
                    Runnable r = () -> System.out.println(x);
                }
            }",
        );
        assert_ristretto_rejects(
            "parameter mutated after return violates JLS 4.12.4",
            "class Main {
                Runnable f(int p) {
                    Runnable r = () -> System.out.println(p);
                    if (true) return r;
                    p = 2;
                    return r;
                }
            }",
        );
    }

    #[test]
    fn h1_most_specific_generic_invariance_and_varargs() {
        assert_both_reject(
            "List<String> is not more specific than List<Object>",
            "Main.java",
            "import java.util.*;
            class Main {
                static void m(List<Object> a, String b) {}
                static void m(List<String> a, Object b) {}
                void test(List l) { m(l, \"\"); }
            }",
        );
        assert_both_reject(
            "generic varargs and Object, Object... are ambiguous",
            "Main.java",
            "class Main {
                static <T> void g(T... xs) {}
                static void g(Object a, Object... xs) {}
                void test() { g(\"a\", \"b\"); }
            }",
        );
        assert_both_reject(
            "implicit lambda is not pertinent to applicability for generic overload",
            "Main.java",
            "import java.util.function.*;
            class Main {
                static <T> int m(Function<T, Integer> f, T x) { return f.apply(x); }
                static <U> int m(ToIntFunction<U> f, U x) { return f.applyAsInt(x); }
                int test() { return m(s -> s.length(), \"hi\"); }
            }",
        );
        assert_compiles_ok(&[(
            "Main.java",
            "import java.util.function.*;
            class Main {
                static <T> int m(Function<T, Integer> f, T x) { return f.apply(x); }
                static <U> int m(ToIntFunction<U> f, U x) { return f.applyAsInt(x); }
                int test() { return m((String s) -> s.length(), \"hi\"); }
            }",
        )]);
    }

    #[test]
    fn h2_invocation_switch_scope_and_fast_path() {
        assert_compiles_ok(&[(
            "Main.java",
            "class Main {
                static void take(int x) {}
                void test(int a, int y) {
                    take(switch (a) {
                        default -> {
                            byte b = switch (y) { default -> 1; };
                            yield b;
                        }
                    });
                }
            }",
        )]);
        assert_both_reject(
            "incompatible switch arm in single candidate call",
            "Main.java",
            "class Main {
                static void take(int x) {}
                void test(int a) {
                    take(switch (a) { default -> \"bad\"; });
                }
            }",
        );
        assert_compiles_ok(&[(
            "Main.java",
            "import java.util.*;
            class Main {
                List<String> test(int a, List raw) {
                    return switch (a) { default -> raw; };
                }
            }",
        )]);
    }

    #[test]
    fn h3_diamond_constructor_and_qualified_ctor_ref_owner() {
        assert_compiles_ok(&[(
            "Main.java",
            "import java.util.function.*;
            class Outer<T> {
                T outerVal;
                class Inner<U> {
                    U innerVal;
                    Inner(U u) { this.innerVal = u; }
                    T outer() { return outerVal; }
                }
                Inner<Integer> make() {
                    Inner<Integer> in = new Inner<>(42);
                    T t = in.outer();
                    return in;
                }
            }",
        )]);
        assert_compiles_ok(&[(
            "Main.java",
            "import java.util.function.*;
            class Outer<T> {
                class Inner {
                    T get() { return null; }
                }
                static class Sub extends Outer<String> {
                    String makeRef() {
                        Supplier<Outer<String>.Inner> sup = Outer<String>.Inner::new;
                        return sup.get().get();
                    }
                }
            }",
        )]);
    }

    #[test]
    fn h4_anon_diamond_field_access_not_clobbered_by_raw_super() {
        assert_compiles_ok(&[(
            "Main.java",
            "class Box<T> {
                T value;
                Box(T value) { this.value = value; }
            }
            class Main {
                int f() {
                    return (new Box<>(\"hi\") {}).value.length();
                }
                String g() {
                    return (new Box<>(\"hello\") {
                        @Override
                        public String toString() { return value.toUpperCase(); }
                    }).toString();
                }
            }",
        )]);
    }

    #[test]
    fn h5_symbolic_field_owner_in_enum_switch_and_annotation() {
        assert_both_reject(
            "enum constant body cannot reference enum static field via this.X",
            "Main.java",
            "enum E {
                A { int y = this.X; };
                static int X = 1;
            }",
        );
        assert_both_reject(
            "enum constant argument cannot forward reference enum static field",
            "Main.java",
            "enum E {
                A(X);
                static int X = 1;
                E(int v) {}
            }",
        );
        assert_compiles_ok(&[(
            "Main.java",
            "@interface Ann { int value(); }
            interface Base { int C = 7; }
            class Sub implements Base {}
            @Ann(Sub.C)
            class Main {
                int f(int x) {
                    return switch (x) { case Sub.C -> 1; default -> 0; };
                }
            }",
        )]);
    }

    #[test]
    fn h6_h7_var_self_ref_and_unnamed_twr_close() {
        assert_both_reject(
            "var self-reference in initializer",
            "Main.java",
            "class Main { void f() { var x = (x = 1); } }",
        );
        assert_both_reject(
            "var self-reference in try-with-resources",
            "Main.java",
            "class Main {
                void f() throws Exception {
                    try (AutoCloseable r = null) {}
                    try (var x = (x = (AutoCloseable) null)) {}
                }
            }",
        );
        assert_both_reject(
            "unnamed TWR variable still throws close checked exception",
            "Main.java",
            "import java.io.*;
            class R implements AutoCloseable {
                public void close() throws IOException {}
            }
            class Main {
                void f() {
                    try (R _ = new R()) {}
                }
            }",
        );
        assert_compiles_ok(&[(
            "Main.java",
            "import java.lang.annotation.*;
            @Target(ElementType.TYPE_USE) @interface TA {}
            class Main {
                void f() {
                    int a = 1, b @TA [] = new int[0];
                    int n = a + b.length;
                }
            }",
        )]);
    }

    #[test]
    fn h8_h9_labeled_break_pattern_scoping_and_primitive_type_args() {
        assert_compiles_ok(&[(
            "Main.java",
            "class Main {
                int f(Object o) {
                    outer: {
                        while (!(o instanceof String s)) {
                            break outer;
                        }
                        return s.length();
                    }
                    return 0;
                }
            }",
        )]);
        assert_both_reject(
            "labeled break out of loop stops pattern variable from being in scope after loop",
            "Main.java",
            "class Main {
                int f(Object o) {
                    a: b: while (!(o instanceof String s)) {
                        break a;
                    }
                    return s.length();
                }
            }",
        );
        assert_both_reject(
            "primitive explicit type argument on constructor",
            "Main.java",
            "class Foo { <T> Foo(T x) {} }
            class Main { void f() { new <int>Foo(1); } }",
        );
        assert_both_reject(
            "primitive explicit type argument on method reference",
            "Main.java",
            "import java.util.function.*;
            class Foo { static <T> T id(T x) { return x; } }
            class Main { void f() { Function<Integer, Integer> g = Foo::<int>id; } }",
        );
    }

    #[test]
    fn h13_guard_blank_final_and_ef_capture() {
        assert_both_reject(
            "double blank final assign in when guard inside constructor",
            "Main.java",
            "class Main {
                final int x;
                Main(Object o) {
                    x = 1;
                    switch (o) {
                        case String s when (x = 2) > 0 -> {}
                        default -> {}
                    }
                }
            }",
        );
        assert_both_reject(
            "guard pattern variable mutated in arm cannot be captured by lambda",
            "Main.java",
            "class Main {
                void f(Object o) {
                    switch (o) {
                        case String s when s.length() > 0 -> {
                            Runnable r = () -> System.out.println(s);
                            s = \"changed\";
                        }
                        default -> {}
                    }
                }
            }",
        );
    }

    #[test]
    fn h18_h19_poly_inference_capture_and_bounds() {
        assert_both_reject(
            "wildcard capture prevents heap pollution with lambda",
            "Main.java",
            "import java.util.*;
            import java.util.function.*;
            class Main {
                static <T> void addFrom(List<T> dst, Supplier<T> src) { dst.add(src.get()); }
                void f(List<?> unknownList) { addFrom(unknownList, () -> \"boom\"); }
            }",
        );
        assert_both_reject(
            "upper bound error is preserved after lambda recheck",
            "Main.java",
            "import java.util.function.*;
            class Main {
                static <T extends Number> void check(Supplier<T> s) {}
                void f() { check(() -> \"not-a-number\"); }
            }",
        );
        assert_compiles_ok(&[(
            "Main.java",
            "import java.util.*;
            class Box<T> {
                <U extends List<T>> U wrap(U u) { return u; }
                ArrayList<T> test(ArrayList<T> xs) { return wrap(xs); }
            }",
        )]);
    }

    #[test]
    fn h21_access_control_intersection_method_ref_and_static_import() {
        assert_both_reject_multi(
            "protected method reference across packages rejected",
            &[
                (
                    "a/Base.java",
                    "package a; public class Base { protected void prot() {} }",
                ),
                (
                    "b/Sub.java",
                    "package b; import a.Base; import java.util.function.*;
                    public class Sub extends Base {
                        void f() { Consumer<Base> c = Base::prot; }
                    }",
                ),
            ],
            SourceVersion::Java25,
            None,
        );
        let out = compile_and_run_jvm(
            &[
                (
                    "p/HiddenBase.java",
                    "package p; class HiddenBase { public static String hi() { return \"ok\"; } }",
                ),
                (
                    "p/PublicSub.java",
                    "package p; public class PublicSub extends HiddenBase {}",
                ),
                (
                    "q/Main.java",
                    "package q; import static p.PublicSub.hi;
                    public class Main { public static void main(String[] args) { System.out.println(hi()); } }",
                ),
            ],
            "q.Main",
        );
        if let Some(stdout) = out {
            assert_eq!(stdout.trim(), "ok");
        }
    }

    #[test]
    fn h22_lambda_overload_resolution() {
        assert_compiles_ok(&[(
            "Main.java",
            "import java.io.*;
            class Main {
                interface VoidOp { void run() throws IOException; }
                interface ValOp { String get() throws IOException; }
                static int takeVoid(VoidOp op) { return 1; }
                static int takeVal(ValOp op) { return 2; }
                int test() {
                    int a = takeVoid(() -> { throw new IOException(); });
                    int b = takeVal(() -> { throw new IOException(); });
                    return a + b;
                }
            }",
        )]);
        assert_compiles_ok(&[(
            "Main.java",
            "import java.util.function.*;
            class Main {
                interface StrSup { String get(); }
                interface IntSup { int get(); }
                static int pick(StrSup s) { return 1; }
                static int pick(IntSup s) { return 2; }
                static void consume(String s) {}
                static int m(Consumer<String> c) { return 1; }
                static int m(Function<String, Integer> f) { return 2; }
                int test() {
                    return pick(() -> \"hello\") + m((String s) -> consume(s));
                }
            }",
        )]);
    }

    #[test]
    fn h23_method_ref_soundness() {
        assert_both_reject(
            "primitive method reference receiver",
            "Main.java",
            "import java.util.function.*;
            class Main { void f(int x) { Supplier<String> s = x::toString; } }",
        );
        assert_both_reject(
            "null method reference receiver",
            "Main.java",
            "import java.util.function.*;
            class Main { void f() { Supplier<String> s = null::toString; } }",
        );
        assert_both_reject(
            "super::staticMethod rejected",
            "Main.java",
            "class Base { static void sm() {} }
            class Sub extends Base { void f() { Runnable r = super::sm; } }",
        );
        assert_both_reject(
            "unbound method ref on type variable requires subtype check",
            "Main.java",
            "import java.util.function.*;
            class Main<T extends CharSequence> {
                Function<Object, Integer> f() { return T::length; }
            }",
        );
        assert_both_reject(
            "raw constructor ref with explicit method type args rejected",
            "Main.java",
            "import java.util.*;
            import java.util.function.*;
            class Main { Supplier<ArrayList> f() { return ArrayList::<String>new; } }",
        );
        assert_both_reject(
            "wildcard constructor ref rejected",
            "Main.java",
            "import java.util.*;
            import java.util.function.*;
            class Main { Supplier<ArrayList<?>> f() { return ArrayList<?>::new; } }",
        );
        assert_both_reject(
            "diamond constructor ref rejected",
            "Main.java",
            "import java.util.*;
            import java.util.function.*;
            class Main { Supplier<ArrayList<String>> f() { return ArrayList<>::new; } }",
        );
    }

    #[test]
    fn h24_qualified_new_no_lexical_fallback_and_anon_diamond_own_method() {
        assert_both_reject(
            "qualified new does not fall back to lexical class",
            "Main.java",
            "class Top {}
            class Host {}
            class Main { void f(Host h) { h.new Top(); } }",
        );
        assert_compiles_ok(&[(
            "Main.java",
            "class Box<T> {
                void show(T x) {}
            }
            class Main {
                void f() {
                    new Box<String>() {
                        void show(int n) {}
                        void run() { show(1); show(\"a\"); }
                    }.run();
                }
            }",
        )]);
        assert_compiles_ok(&[(
            "Main.java",
            "class Box<T> {
                void show(T x) {}
            }
            class Main {
                void f() {
                    new Box<>() {
                        private void show(int n) {}
                        @Override
                        void show(Object x) { show(1); }
                    }.show(\"a\");
                }
            }",
        )]);
    }

    #[test]
    fn h25_enum_scope_pattern_redecl_and_outer_interface_super() {
        assert_both_reject(
            "local enum constant cannot capture enclosing local",
            "Main.java",
            "class Main {
                void f(int x) {
                    enum E {
                        A(x);
                        E(int v) {}
                    }
                }
            }",
        );
        assert_both_reject(
            "instanceof pattern variable cannot redeclare local",
            "Main.java",
            "class Main {
                void f(Object o) {
                    String s = \"a\";
                    boolean b = o instanceof String s;
                }
            }",
        );
        assert_both_reject(
            "Interface.super.m() only allowed on immediate enclosing type",
            "Main.java",
            "interface I { default void m() {} }
            class Outer implements I {
                class Inner {
                    void f() { I.super.m(); }
                }
            }",
        );
    }

    #[test]
    fn h28_enum_blank_final_and_unreachable_loop_clauses() {
        assert_both_reject(
            "uninitialized blank final in enum without explicit ctor",
            "Main.java",
            "enum E { A; final int x; }",
        );
        assert_both_reject(
            "unreachable do-while condition still checked for checked exceptions",
            "Main.java",
            "import java.io.*;
            class Main {
                static boolean boom() throws IOException { return false; }
                void f() { do { break; } while (boom()); }
            }",
        );
        assert_both_reject(
            "unreachable for-update still checked for checked exceptions",
            "Main.java",
            "import java.io.*;
            class Main {
                static void boom() throws IOException {}
                void f() { for (int i = 0; i < 1; boom()) { break; } }
            }",
        );
    }

    #[test]
    fn mediums_switch_dominance_null_and_try_finally() {
        assert_compiles_ok(&[(
            "Main.java",
            "class Main {
                int f(int s) {
                    final int x;
                    boolean b = switch (s) {
                        default -> {
                            try { yield false; } finally { x = 1; }
                        }
                    };
                    return b ? 0 : x;
                }
            }",
        )]);
        assert_ristretto_rejects(
            "switch on null literal rejected per JLS 14.11",
            "class Main { void f() { switch (null) { default -> {} } } }",
        );
        assert_both_reject(
            "synchronized on null literal rejected",
            "Main.java",
            "class Main { void f() { synchronized (null) {} } }",
        );
        assert_both_reject(
            "mixing constant and unnamed pattern in same case rejected",
            "Main.java",
            "class Main { void f(Object o) { switch (o) { case \"a\", String _ -> {} default -> {} } } }",
        );
        assert_ristretto_rejects(
            "Byte pattern dominates primitive constant case on Byte selector per JLS 14.11.1",
            "class Main {
                int f(Byte b) {
                    return switch (b) {
                        case Byte x -> 1;
                        case 1 -> 2;
                    };
                }
            }",
        );
        assert_both_reject(
            "Number pattern dominates primitive constant case on Byte selector",
            "Main.java",
            "class Main {
                int f(Byte b) {
                    return switch (b) {
                        case Number x -> 1;
                        case 1 -> 2;
                    };
                }
            }",
        );
        assert_both_reject(
            "generic record pattern dominance over inferred record pattern",
            "Main.java",
            "record Box<T>(T v) {}
            class Main {
                int f(Box<String> b) {
                    return switch (b) {
                        case Box<String>(String s) -> 1;
                        case Box(String s) -> 2;
                    };
                }
            }",
        );
        assert_both_reject(
            "expression-qualified enum case label rejected",
            "Main.java",
            "enum E { A, B }
            class Main {
                static E getE() { return E.A; }
                int f(E e) { return switch (e) { case getE().B -> 1; default -> 0; }; }
            }",
        );
    }

    #[test]
    fn mediums_modifiers_receivers_annotations_and_local_types() {
        assert_both_reject(
            "multiple access modifiers on method rejected",
            "Main.java",
            "class Main { public private void f() {} }",
        );
        assert_both_reject(
            "sealed modifier on method rejected",
            "Main.java",
            "class Main { sealed void h() {} }",
        );
        assert_both_reject(
            "receiver parameter on static method rejected",
            "Main.java",
            "class Main { static void m(Main this) {} }",
        );
        assert_both_reject(
            "TYPE_USE-only annotation on var local rejected",
            "Main.java",
            "import java.lang.annotation.*;
            @Target(ElementType.TYPE_USE) @interface TU {}
            class Main { void f() { @TU var x = 1; } }",
        );
        assert_both_reject(
            "local class extending enclosing inner class in early ctor context rejected",
            "Main.java",
            "class Outer {
                class Inner {}
                Outer() {
                    class Sub extends Inner {}
                    super();
                }
            }",
        );
        assert_compiles_ok(&[(
            "Main.java",
            "import java.io.Serializable;
            class Main {
                Serializable cond(boolean c) { return c ? true : 1; }
                void localInterfaceSuper() {
                    interface LI { default int f() { return 1; } }
                    class C implements LI {
                        public int f() { return LI.super.f(); }
                    }
                    new C().f();
                }
                void localGenericOuter() {
                    class L {}
                    class Outer<T> { class Inner {} }
                    Outer<L>.Inner x = null;
                }
            }",
        )]);
        assert_compiles_ok(&[(
            "Main.java",
            "class Outer<T> {
                void m() {
                    class Local {
                        Local(Outer<T> Outer.this) {}
                        void f(Local this) {}
                    }
                    new Local();
                }
            }",
        )]);
    }

    #[test]
    fn lows_boxing_blank_final_unchecked_cast_and_suppress_warnings() {
        assert_ristretto_rejects(
            "widening plus boxing of byte constant to Short rejected per JLS 5.2",
            "class Main { void f() { final byte b = 1; Short s = b; } }",
        );
        assert_both_reject(
            "widening plus boxing of byte constant to Integer rejected",
            "Main.java",
            "class Main { void f() { final byte b = 1; Integer i = b; } }",
        );
        assert_both_reject(
            "ClassName.X assignment to static blank final rejected",
            "Main.java",
            "class Main { static final int X; static { Main.X = 1; } }",
        );
        assert_ristretto_rejects(
            "parenthesized (this).x assignment to blank final rejected per JLS 16",
            "class Main { final int x; Main() { (this).x = 1; } }",
        );
        assert_compiles_ok(&[(
            "Main.java",
            "record R(int x) {
                @SuppressWarnings(\"unchecked\")
                R {
                    java.util.List raw = new java.util.ArrayList();
                    java.util.List<String> s = raw;
                }
            }",
        )]);
        assert_both_reject(
            "enum constant argument lambda must capture effectively final local",
            "Main.java",
            "enum E {
                A(() -> {
                    int x = 1;
                    x = 2;
                    Runnable r = () -> System.out.println(x);
                });
                E(Runnable r) {}
            }",
        );

        let Some(cp) = shared_classpath() else {
            return;
        };
        let mut opts = CompilerOptions {
            source_version: SourceVersion::Java25,
            target_version: TargetVersion(SourceVersion::Java25),
            error_format: ErrorFormat::Annotated,
            color_mode: ColorMode::Never,
            warnings_as_errors: true,
            ..CompilerOptions::default()
        };
        opts.lint.all = true;
        let compiler = Compiler::with_classpath(opts, cp);
        let src = SourceUnit::new(
            "Main.java",
            "import java.util.*;
            @SuppressWarnings(\"fallthrough\")
            class Main {
                static {
                    int k = 1;
                    switch (k) {
                        case 1: k = 2;
                        case 2: break;
                    }
                }
                {
                    int k = 1;
                    switch (k) {
                        case 1: k = 2;
                        case 2: break;
                    }
                }
                ArrayList<String> castOk(List<String> xs) {
                    return (ArrayList<String>) xs;
                }
            }",
        );
        let res = compiler.compile_sources(&[src]);
        assert!(
            res.is_ok(),
            "checked narrowing cast and suppressed initializer fallthrough should not emit warnings: {res:?}"
        );
    }
}
