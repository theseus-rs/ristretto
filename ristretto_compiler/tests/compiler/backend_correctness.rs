//! Regression coverage for lowering, semantic checks, and incremental dependency tracking.
use super::file_options;
use crate::harness::{
    assert_both_reject, assert_both_reject_multi, assert_compiles_ok, assert_compiles_with_version,
    openjdk_25_home, run_differential, run_verified_with_args, shared_classpath,
};
use ristretto_classfile::MethodAccessFlags;
use ristretto_classfile::attributes::{Attribute, Instruction};
use ristretto_compiler::{
    ClassPathIndex, Compiler, CompilerOptions, DiagnosticCode, Error, SourceVersion, Workspace,
};
use std::{fs, io::Write, path::Path, process::Command};

fn run(source: &str, expected: &str) -> Option<crate::harness::DifferentialResult> {
    let result = run_differential(
        &[("Main.java", source)],
        "Main",
        SourceVersion::Java25,
        &[],
        |_| {},
    )?;
    assert_eq!(result.ristretto_stdout, expected);
    Some(result)
}

#[test]
fn inherited_generic_return_implements_specialized_interface() {
    let Some(result) = run(
        r#"
        interface I { String f(); }
        class B<U> { U value; public U f() { return value; } }
        class A extends B<String> implements I {}
        class Main {
            public static void main(String[] args) {
                A a = new A();
                a.value = "ok";
                System.out.print(((I)a).f());
            }
        }"#,
        "ok",
    ) else {
        return;
    };
    let class = result.ristretto_cf("A");
    let bridge = class
        .methods
        .iter()
        .find(|method| {
            method
                .access_flags
                .contains(MethodAccessFlags::BRIDGE | MethodAccessFlags::SYNTHETIC)
        })
        .expect("inherited bridge");
    assert!(bridge.attributes.iter().any(|attr| matches!(attr, Attribute::Code { code, .. }
        if matches!(code.as_slice(), [
            Instruction::Aload_0, Instruction::Invokespecial(_), Instruction::Checkcast(_), Instruction::Areturn
        ]))));
    assert_both_reject(
        "incompatible inherited return",
        "Main.java",
        "interface I { String f(); }
        class B<U> { public U f() { return null; } }
        class Main extends B<Integer> implements I {}",
    );
}

#[test]
fn anonymous_diamond_bridge_selects_overload_by_inferred_type() {
    run(
        r#"
        interface F<U> { String apply(U u); String apply(Number n); }
        class Main {
            public static void main(String[] args) {
                F<String> f = new F<>() {
                    public String apply(Number n) { return "number"; }
                    public String apply(String s) { return s; }
                };
                System.out.print(f.apply("b") + f.apply(1));
            }
        }"#,
        "bnumber",
    );
    assert_both_reject(
        "missing override",
        "Main.java",
        r#"
        interface F<U> { String apply(U u); String apply(Number n); }
        class Main {
            F<String> f = new F<>() {
                public String apply(Number n) { return ""; }
            };
        }"#,
    );
    assert_both_reject(
        "unrelated overload in diamond body",
        "Main.java",
        "interface F<U> { void apply(U x); }
        class Main {
            F<String> f = new F<>() {
                public void apply(String s) {}
                public void apply(Number n) {}
            };
        }",
    );
}

#[test]
fn anonymous_diamond_specializes_abstract_superclass() {
    run(
        r#"abstract class F<T> { abstract T id(T x); }
        class Main {
            public static void main(String[] args) {
                F<String> f = new F<>() {
                    private String id(Number n) { return "wrong"; }
                    @Override String id(String s) { return s; }
                };
                System.out.print(f.id("ok") + ":" + f.getClass().getGenericSuperclass());
            }
        }"#,
        "ok:F<java.lang.String>",
    );
}

#[test]
fn qualified_this_in_subclass_uses_lexical_receiver() {
    run(
        "
        class Main {
            int n;
            Main(int n) { this.n = n; }
            class Inner extends Main {
                Inner() { super(1); }
                int read() { return Main.this.n * 10 + this.n; }
            }
            public static void main(String[] args) {
                System.out.print(new Main(5).new Inner().read());
            }
        }",
        "51",
    );
}

#[test]
fn qualified_super_reference_captures_enclosing_instance() {
    run(
        r#"
        import java.util.function.Supplier;
        class P { String value = "parent"; String get() { return value; } }
        class Main extends P {
            String get() { return "override"; }
            class Inner { Supplier<String> ref() { return Main.super::get; } }
            public static void main(String[] args) {
                Main m = new Main();
                m.value = "outer";
                System.out.print(m.new Inner().ref().get());
            }
        }"#,
        "outer",
    );
}

#[test]
fn qualified_super_call_and_reference_share_the_lexical_receiver() {
    run(
        r#"import java.util.function.Function;
        class P<T> { String prefix = "inner"; String join(T s) { return prefix + s; } }
        class Main extends P<String> {
            String join(String s) { return "override"; }
            class Inner extends Main {
                String call() { return Main.super.join("1"); }
                Function<String,String> ref() { return Main.super::join; }
            }
            public static void main(String[] args) {
                Main m = new Main();
                m.prefix = "outer";
                Inner i = m.new Inner();
                System.out.print(i.call() + i.ref().apply("2"));
            }
        }"#,
        "outer1outer2",
    );
}

#[test]
fn pattern_bindings_require_a_successful_match() {
    for body in [
        "switch(o) { case String s: s.trim(); case Integer i: return i; default: return 0; }",
        "return switch(o) { case String s: s.trim(); case Integer i: yield i; default: yield 0; };",
        "switch(o) { case null: case String s: return s.length(); default: return 0; }",
        "switch(o) { case String s: s.trim(); case Box(Integer n): return n; default: return 0; }",
        "switch(o) { case String s: case Integer _: return 1; default: return 0; }",
    ] {
        if let Some((classic, _)) = assert_both_reject(
            "fall-through",
            "Main.java",
            &format!("record Box(Integer n) {{}} class Main {{ int f(Object o) {{ {body} }} }}"),
        ) {
            assert!(classic.contains("fall-through"), "{classic}");
        }
    }
    assert_compiles_ok(&[(
        "Main.java",
        "class Main {
            int f(Object o) {
                switch(o) { case String s: return s.length(); case Integer i: return i; default: return 0; }
            }
            int g(Object o) {
                switch(o) { case String s: s.trim(); case Integer _: return 1; default: return 0; }
            }
        }",
    )]);
}

#[test]
fn boxed_numeric_conditional_keeps_narrow_type() {
    run(
        "
        class Main {
            public static void main(String[] args) {
                boolean flag = args.length == 0;
                Byte b = 5; Short s = 2; Character c = 'c';
                Object x = flag ? b : (byte)0;
                Object y = flag ? (short)1 : s;
                Object z = flag ? c : 'a';
                System.out.print((x instanceof Byte) && (y instanceof Short) && (z instanceof Character));
            }
        }",
        "true",
    );
    assert_compiles_ok(&[(
        "Main.java",
        "class Main { byte f(boolean b, Byte v) { return b ? v : (byte) 0; }}",
    )]);
}

#[test]
fn rethrow_of_narrower_catch_is_checked() {
    let src = "import java.io.*; class Main {
        void f() throws Exception {}
        void g() { try { f(); } catch(IOException e) { throw e; } catch(Exception e) {} }
    }";
    if let Some((classic, _)) = assert_both_reject("narrow catch", "Main.java", src) {
        assert!(
            classic.contains("unreported exception java.io.IOException"),
            "{classic}"
        );
    }
    assert_compiles_ok(&[("Main.java", &src.replace("g()", "g() throws IOException"))]);
}

#[test]
fn precise_rethrow_requires_effective_finality_in_whole_catch() {
    let src = "import java.io.*; class Main {
        void f(boolean b) throws IOException {
            try { throw new IOException(); }
            catch(Exception e) { if(b) throw e; e = new Exception(); }
        }
    }";
    assert_both_reject("later assignment", "Main.java", src);
    assert_compiles_ok(&[("Main.java", &src.replace("e = new Exception();", ""))]);
}

#[test]
fn constructor_return_runs_enclosing_finally_blocks() {
    run(
        "class Main {
            final int i, j;
            Main() {
                try { try { return; } finally { i = 5; } }
                finally { j = 7; }
            }
            public static void main(String[] args) { Main m = new Main(); System.out.print(m.i + m.j); }
        }",
        "12",
    );
    assert_both_reject(
        "conditional assignment",
        "Main.java",
        "class Main { final int i; Main(boolean b) { try { return; } finally { if(b) i = 5; } }}",
    );
    assert_compiles_ok(&[(
        "Main.java",
        "class Main { final int i; Main() { try { return; } finally { throw new Error(); } }}",
    )]);
}

#[test]
fn exhaustive_record_deconstruction_allows_default() {
    run(
        "record X(int i) {} record R(X x) {}
        class Main {
            static int f(R r) { return switch(r) { case R(X(int i)) -> i; default -> -1; }; }
            public static void main(String[] args) { System.out.print(f(new R(null))); }
        }",
        "-1",
    );
    assert_compiles_ok(&[(
        "Main.java",
        "record X(int i) {} record R(X x) {}
        class Main { int f(R r) { return switch(r) { case R(X(int i)) -> i; }; }}",
    )]);
}

#[test]
fn nested_record_pattern_allows_a_fallback_for_null_components() {
    for fallback in ["R rest", "R(var x)"] {
        assert_compiles_ok(&[(
            "Main.java",
            &format!(
                "record X(int i) {{}} record R(X x) {{}}
            class Main {{ int f(R r) {{ return switch(r) {{
                case R(X(int i)) -> i; case {fallback} -> -1;
            }}; }} }}"
            ),
        )]);
    }
    assert_both_reject(
        "duplicate deconstruction",
        "Main.java",
        "record X(int i) {} record R(X x) {}
        class Main { int f(R r) { return switch(r) {
            case R(X(int i)) -> i; case R(X(int j)) -> j;
        }; }}",
    );
}

#[test]
fn constant_true_guard_counts_for_coverage_and_default_conflict() {
    let src =
        "class Main { int f(Object o) { return switch(o) { case Object x when 1 == 1 -> 1; }; }}";
    assert_compiles_ok(&[("Main.java", src)]);
    assert_both_reject(
        "total pattern",
        "Main.java",
        &src.replace("1;", "1; default -> 0;"),
    );
    assert_both_reject(
        "nonconstant guard",
        "Main.java",
        &src.replace("1 == 1", "x != null"),
    );
}

#[test]
fn castability_checks_disjoint_type_variable_bounds() {
    for expr in [
        "(String)x",
        "x instanceof String",
        "x == s",
        "s == x",
        "(U)s",
    ] {
        assert_both_reject(
            "disjoint bounds",
            "Main.java",
            &format!(
                "class Main {{ <U extends Number> Object f(U x, String s) {{ return {expr}; }} }}"
            ),
        );
    }
    assert_both_reject(
        "disjoint secondary bound",
        "Main.java",
        "class Main { <U extends Number & Runnable> Integer f(U x) { return (Integer)x; }}",
    );
    assert_compiles_ok(&[(
        "Main.java",
        "class Main { <U extends Number> Integer f(U x) { return (Integer)x; }}",
    )]);
}

#[test]
fn instanceof_source_level_restrictions() {
    for (source, old, new) in [
        (
            "class Main { boolean f(String s) { return s instanceof String t; }}",
            SourceVersion::Java17,
            SourceVersion::Java21,
        ),
        (
            "import java.util.*; class Main { boolean f(List<String> s) { return s instanceof ArrayList<String>; }}",
            SourceVersion::Java8,
            SourceVersion::Java16,
        ),
    ] {
        let sources = [("Main.java", source)];
        if let Some((_, annotated)) =
            assert_both_reject_multi("instanceof", &sources, old, Some(old))
        {
            assert!(annotated.contains("error[J0003]"), "{annotated}");
        }
        assert_compiles_with_version(&sources, new);
    }
}

#[test]
fn platform_overrides_conflict_with_release_in_either_order() {
    for args in [
        &["--release", "7", "-bootclasspath", "rt.jar"][..],
        &["-bootclasspath", "", "--release=8"],
        &["--release=8", "--boot-class-path=rt.jar"],
        &["--system", "none", "--release", "17"],
        &["--release=17", "--system=none"],
        &["--release=8", "-extdirs", "ext"],
        &["-endorseddirs", "endorsed", "--release=8"],
    ] {
        assert!(
            matches!(CompilerOptions::parse_javac_args(args),
            Err(Error::InvalidOption(msg)) if msg.contains("--release")),
            "{args:?}"
        );
    }
    let opts = CompilerOptions {
        release: Some(SourceVersion::Java8),
        boot_class_path: vec!["rt.jar".into()],
        ..CompilerOptions::default()
    };
    assert!(
        matches!(ClassPathIndex::from_options(&opts), Err(Error::InvalidOption(msg)) if msg.contains("--release"))
    );
    if let Some(home) = openjdk_25_home() {
        let opts = CompilerOptions {
            java_home: Some(home.clone()),
            ..CompilerOptions::default()
        };
        CompilerOptions::parse_javac_args_with_defaults(opts, &["--release=17"])
            .expect("configured host JDK");
        let system = format!("--system={}", home.display());
        assert!(
            matches!(CompilerOptions::parse_javac_args(&["--release=17", &system]),
            Err(Error::InvalidOption(msg)) if msg.contains("--release"))
        );
    }
}

#[test]
fn implicit_archive_without_output_directory() {
    if openjdk_25_home().is_none() {
        return;
    }
    // Run in a private working directory without changing the other tests' current directory.
    if let Some(mode) = std::env::var_os("RISTRETTO_TEST_ARCHIVE_OUTPUT") {
        let opts = CompilerOptions {
            source_path: vec!["lib.jar".into()],
            output_dir: None,
            ..file_options(Path::new("src"))
        };
        let compiler = Compiler::with_classpath(opts, shared_classpath().expect("classpath"));
        if mode == "stream" {
            compiler.compile_files_fast_exit().expect("stream");
        } else {
            compiler.compile_files().expect("compile");
        }
        return;
    }
    for mode in ["stream", "buffered"] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path();
        fs::create_dir_all(dir.join("src")).expect("src");
        fs::write(dir.join("src/Use.java"), "class Use { p.Foo foo; }").expect("source");
        let mut zip = zip::ZipWriter::new(fs::File::create(dir.join("lib.jar")).expect("jar"));
        zip.start_file("p/Foo.java", zip::write::SimpleFileOptions::default())
            .expect("entry");
        zip.write_all(b"package p; public class Foo {}")
            .expect("source");
        zip.finish().expect("close");
        let out = Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "--exact",
                "regressions::backend_correctness::implicit_archive_without_output_directory",
            ])
            .env("RISTRETTO_TEST_ARCHIVE_OUTPUT", mode)
            .current_dir(dir)
            .output()
            .expect("child test");
        assert!(out.status.success(), "{mode}: {out:?}");
        assert!(dir.join("Foo.class").is_file());
        assert!(dir.join("src/Use.class").is_file());
    }
}

#[test]
fn implicitly_final_constant_change_invalidates_reader() {
    let Some(cp) = shared_classpath() else { return };
    for kind in ["interface", "@interface"] {
        let mut ws = Workspace::with_classpath(CompilerOptions::default(), cp.clone());
        ws.set_file("Reader.java", "class Reader { byte b = I.N; }");
        for n in [100, 200, 100] {
            ws.set_file("I.java", format!("{kind} I {{ int N = {n}; }}"));
            let analysis = ws.analysis();
            let id = analysis.file_id(Path::new("Reader.java")).expect("reader");
            assert_eq!(
                analysis.diagnostics(id).len(),
                usize::from(n == 200),
                "{kind} {n}"
            );
            if n == 200 {
                assert_eq!(
                    analysis.diagnostics(id)[0].code,
                    DiagnosticCode::INCOMPATIBLE_TYPES
                );
                assert_eq!(
                    analysis.diagnostics(id)[0].code.family(),
                    DiagnosticCode::TYPE_MISMATCH
                );
            }
        }
    }
}

#[test]
fn dirty_intermediate_does_not_stop_invalidation() {
    let Some(cp) = shared_classpath() else { return };
    let mut ws = Workspace::with_classpath(CompilerOptions::default(), cp);
    ws.set_file("A.java", "class A { int foo() { return 1; } }");
    ws.set_file("B.java", "class B extends A { int bar() { return 1; } }");
    ws.set_file("C.java", "class C { int f() { return new B().foo(); } }");
    let original = ws.analysis();
    assert!(
        original.all_diagnostics().is_empty(),
        "initial client should be valid"
    );
    ws.set_file("A.java", "class A { String foo() { return null; } }");
    ws.set_file("B.java", "class B extends A { int bar() { return 2; } }");
    let id = original.file_id(Path::new("C.java")).expect("client");
    assert!(
        ws.analysis()
            .diagnostics(id)
            .iter()
            .any(|d| d.message.contains("String cannot be converted to int"))
    );
    assert!(
        original.diagnostics(id).is_empty(),
        "prior snapshot should stay valid"
    );
}

#[test]
fn catch_alternatives_must_be_exception_classes() {
    for ty in ["E", "E | Error"] {
        assert_both_reject(
            "catch type variable",
            "Main.java",
            &format!(
                "class Main {{ <E extends Exception> void f(E e) {{ try {{ throw e; }} catch ({ty} ex) {{}} }} }}"
            ),
        );
    }
}

#[test]
fn catch_annotation_uses_parameter_target() {
    let src = "import java.lang.annotation.*;
        @Target(ElementType.PARAMETER) @interface A {}
        class Main { void f() { try {} catch (@A Exception e) {} }}";
    assert_compiles_ok(&[("Main.java", src)]);
    assert_both_reject(
        "catch annotation",
        "Main.java",
        &src.replace("PARAMETER", "LOCAL_VARIABLE"),
    );
}

#[test]
fn synthetic_field_names_do_not_alias_user_fields() {
    let Some(home) = openjdk_25_home() else {
        return;
    };
    let classes = assert_compiles_ok(&[("Main.java", r#"
        class Main {
            static boolean $assertionsDisabled = true, $assertionsDisabled$;
            int n = 7;
            class Inner {
                Main this$0, this$0$;
                int get() { return this$0 == null ? Main.this.n : 0; }
            }
            public static void main(String[] args) {
                int i = 0;
                assert ++i == 1;
                System.out.print($assertionsDisabled + ":" + i + ":" + new Main().new Inner().get());
            }
        }"#)]).expect("compile");
    for (flag, expected) in [("-ea", "true:1:7"), ("-da", "true:0:7")] {
        assert_eq!(
            run_verified_with_args(home, &classes, "Main", &[flag]),
            expected
        );
    }
}

#[test]
fn captured_variable_field_avoids_source_declarations() {
    // OpenJDK 25 reports a conflict with its own val$x field, so verify our output directly.
    super::run(
        "class Main {
            public static void main(String[] args) {
                int x = args.length + 3;
                class Local { int val$x = 7; int get() { return 10 * val$x + x; } }
                System.out.print(new Local().get());
            }
        }",
        "73",
    );
}

#[test]
fn member_type_does_not_shadow_sourcepath_superclass() {
    let Some(cp) = shared_classpath() else { return };
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    fs::write(dir.join("Base.java"), "class Base {}").expect("base");
    fs::write(
        dir.join("Use.java"),
        "class Use extends Base { class Base {} }",
    )
    .expect("source");
    let opts = CompilerOptions {
        source_path: vec![dir.to_owned()],
        class_path: vec![],
        ..file_options(dir)
    };
    let out = Compiler::with_classpath(opts, cp)
        .compile_files()
        .expect("compile");
    for name in ["Base", "Use", "Use$Base"] {
        assert!(out.classes.contains_key(name));
    }
}

#[test]
fn m15a_pattern_variable_lvt_and_type_annotation_ranges() {
    use ristretto_classfile::attributes::TargetType;
    use ristretto_compiler::{DebugInfo, SourceUnit};

    let Some(cp) = shared_classpath() else {
        return;
    };
    let src = r#"
        import java.lang.annotation.*;
        @Target(ElementType.TYPE_USE)
        @Retention(RetentionPolicy.RUNTIME)
        @interface A {}
        class Main {
            static int survivingThen(Object o) {
                int len = 0;
                if (o instanceof @A String s) {
                    len = s.length();
                } else {
                    return -1;
                }
                return len + s.length();
            }
            static int survivingElse(Object o) {
                int len = 0;
                if (!(o instanceof @A String s)) {
                    return -1;
                } else {
                    len = s.length();
                }
                return len + s.length();
            }
            static int exprPatterns(Object o, Object p) {
                int a = (o instanceof @A String s) ? s.length() : 0;
                int b = (p instanceof @A String s) ? s.length() : 0;
                boolean c = o instanceof @A String s && s.length() > 0;
                boolean d = p instanceof @A String s && s.length() > 0;
                return a + b + (c ? 1 : 0) + (d ? 1 : 0);
            }
            public static void main(String[] args) {
                System.out.print(survivingThen("hi") + ":" + survivingElse("abc") + ":" + exprPatterns("hi", "abc"));
            }
        }
    "#;
    let Some(res) = run_differential(
        &[("Main.java", src)],
        "Main",
        SourceVersion::Java25,
        &[],
        |o| {
            o.debug_info = DebugInfo::all();
        },
    ) else {
        return;
    };
    assert_eq!(res.ristretto_stdout, "4:6:7");

    let opts = CompilerOptions {
        debug_info: DebugInfo::all(),
        ..CompilerOptions::default()
    };
    let out = Compiler::with_classpath(opts, cp)
        .compile_sources(&[SourceUnit::new("Main.java", src)])
        .expect("compile");
    let cf =
        ristretto_classfile::ClassFile::from_bytes(out.classes["Main"].as_slice()).expect("cf");

    for method in &cf.methods {
        let mname = cf
            .constant_pool
            .try_get_utf8(method.name_index)
            .expect("name")
            .to_rust_string();
        for attr in &method.attributes {
            if let Attribute::Code { attributes, .. } = attr {
                for ca in attributes {
                    if let Attribute::LocalVariableTable { variables, .. } = ca {
                        assert_no_overlapping_lvt(variables, &mname);
                    }
                    if matches!(mname.as_str(), "survivingThen" | "survivingElse")
                        && let Attribute::RuntimeVisibleTypeAnnotations {
                            type_annotations, ..
                        } = ca
                    {
                        let targets: Vec<_> = type_annotations
                            .iter()
                            .filter_map(|ta| match &ta.target_type {
                                TargetType::LocalVar {
                                    target_type: 0x40,
                                    local_variable_targets,
                                } => Some(local_variable_targets.as_slice()),
                                _ => None,
                            })
                            .collect();
                        assert_eq!(
                            targets.len(),
                            1,
                            "expected 1 local type annotation in {mname}"
                        );
                        let lvt_end = attributes.iter().find_map(|x| match x {
                            Attribute::LocalVariableTable { variables, .. } => variables
                                .iter()
                                .find(|v| {
                                    cf.constant_pool
                                        .try_get_utf8(v.name_index)
                                        .is_ok_and(|n| n == "s")
                                })
                                .map(|v| v.start_pc + v.length),
                            _ => None,
                        });
                        if let Some(end_pc) = lvt_end {
                            let ann = &targets[0][0];
                            assert_eq!(
                                ann.start_pc + ann.length,
                                end_pc,
                                "0x40 range in {mname} must extend to end of surviving scope"
                            );
                        }
                    }
                }
            }
        }
    }
}

fn assert_no_overlapping_lvt(
    variables: &[ristretto_classfile::attributes::LocalVariableTable],
    ctx: &str,
) {
    for (i, a) in variables.iter().enumerate() {
        for b in variables.iter().skip(i + 1) {
            if a.index == b.index {
                let a_end = a.start_pc + a.length;
                let b_end = b.start_pc + b.length;
                assert!(
                    a_end <= b.start_pc || b_end <= a.start_pc,
                    "overlapping LVT entries on slot {} in {ctx}: {a:?} vs {b:?}",
                    a.index
                );
            }
        }
    }
}

#[test]
fn m15b_capture_ctor_lvt_no_duplicates_or_enclosing() {
    use ristretto_compiler::{DebugInfo, SourceUnit};

    let Some(cp) = shared_classpath() else {
        return;
    };
    let src = "
        class Main {
            int n = 5;
            class Inner {
                Inner(int arg) {
                    int cap = arg + 1;
                    class L {
                        int f() { return cap + Main.this.n; }
                    }
                    Runnable r = () -> System.out.print(cap + Main.this.n);
                    super();
                    new L().f();
                    r.run();
                }
            }
        }
    ";
    let opts = CompilerOptions {
        debug_info: DebugInfo::all(),
        ..CompilerOptions::default()
    };
    let out = Compiler::with_classpath(opts, cp)
        .compile_sources(&[SourceUnit::new("Main.java", src)])
        .expect("compile");
    for (cname, bytes) in &out.classes {
        let cf = ristretto_classfile::ClassFile::from_bytes(bytes.as_slice()).expect("cf");
        for method in &cf.methods {
            for attr in &method.attributes {
                if let Attribute::Code { attributes, .. } = attr {
                    for ca in attributes {
                        if let Attribute::LocalVariableTable { variables, .. } = ca {
                            for v in variables {
                                let name = cf
                                    .constant_pool
                                    .try_get_utf8(v.name_index)
                                    .expect("name")
                                    .to_rust_string();
                                assert_ne!(
                                    name, "<enclosing>",
                                    "invalid <enclosing> LVT name in {cname}"
                                );
                                assert!(
                                    !name.starts_with("val$"),
                                    "synthetic capture alias {name} leaked into LVT in {cname}"
                                );
                            }
                            assert_no_overlapping_lvt(variables, cname);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn m15c_lambda_captures_fold_constant_dead_branches() {
    let src = "
        import java.io.Serializable;
        interface IntFn extends Serializable { int get(); }
        class Main {
            static IntFn make(int dead, int live) {
                return () -> {
                    int r = false ? dead : 1;
                    r += true ? 0 : dead;
                    if (false) {
                        r += dead;
                    }
                    do {
                        r += live;
                    } while (false);
                    return r;
                };
            }
            public static void main(String[] args) {
                System.out.print(make(99, 41).get());
            }
        }
    ";
    let Some(res) = run(src, "42") else {
        return;
    };
    let cf = res.ristretto_cf("Main");
    let lam = cf
        .methods
        .iter()
        .find(|m| {
            cf.constant_pool
                .try_get_utf8(m.name_index)
                .is_ok_and(|n| n.to_rust_string().starts_with("lambda$"))
        })
        .expect("lambda method");
    let desc = cf
        .constant_pool
        .try_get_utf8(lam.descriptor_index)
        .expect("desc")
        .to_rust_string();
    assert_eq!(
        desc, "(I)I",
        "dead-branch local must not be captured; expected single capture `(I)I`, got {desc}"
    );
}

#[test]
fn m15d_multicatch_parameter_uses_lub_type() {
    use ristretto_compiler::{DebugInfo, SourceUnit};

    let src = r#"
        class BaseEx extends Exception {
            String tag() { return "base"; }
        }
        class Sub1 extends BaseEx {}
        class Sub2 extends BaseEx {}
        class Main {
            static String runCase(boolean first) {
                try {
                    if (first) throw new Sub1();
                    throw new Sub2();
                } catch (Sub1 | Sub2 e) {
                    java.util.function.Supplier<String> s = () -> e.tag();
                    return s.get();
                }
            }
            public static void main(String[] args) {
                System.out.print(runCase(true) + ":" + runCase(false));
            }
        }
    "#;
    let Some(_) = run(src, "base:base") else {
        return;
    };
    let Some(cp) = shared_classpath() else {
        return;
    };
    let opts = CompilerOptions {
        debug_info: DebugInfo::all(),
        ..CompilerOptions::default()
    };
    let out = Compiler::with_classpath(opts, cp)
        .compile_sources(&[SourceUnit::new("Main.java", src)])
        .expect("compile");
    let cf =
        ristretto_classfile::ClassFile::from_bytes(out.classes["Main"].as_slice()).expect("cf");
    let run_case = cf
        .methods
        .iter()
        .find(|m| {
            cf.constant_pool
                .try_get_utf8(m.name_index)
                .is_ok_and(|n| n == "runCase")
        })
        .expect("runCase");
    let mut e_desc = None;
    for attr in &run_case.attributes {
        if let Attribute::Code { attributes, .. } = attr {
            for ca in attributes {
                if let Attribute::LocalVariableTable { variables, .. } = ca {
                    for v in variables {
                        if cf
                            .constant_pool
                            .try_get_utf8(v.name_index)
                            .is_ok_and(|n| n == "e")
                        {
                            e_desc = cf
                                .constant_pool
                                .try_get_utf8(v.descriptor_index)
                                .ok()
                                .map(ristretto_classfile::JavaStr::to_rust_string);
                        }
                    }
                }
            }
        }
    }
    assert_eq!(e_desc.as_deref(), Some("LBaseEx;"));
}

#[test]
fn m15e_deep_string_concat_chain_no_stack_overflow() {
    let mut expr = String::from("s");
    for _ in 0..400 {
        expr.push_str(" + \"a\"");
    }
    let src = format!(
        "class Main {{
            static String build(String s) {{ return {expr}; }}
            public static void main(String[] args) {{
                System.out.print(build(\"x\").length());
            }}
        }}"
    );
    run(&src, "401");
}

#[test]
fn l1_bsm_and_local_slot_overflow_returns_error() {
    use ristretto_classfile::Method;
    use ristretto_compiler::DebugInfo;
    use ristretto_compiler::codegen::code::CodeBuilder;
    use ristretto_compiler::codegen::cp::ConstantPoolBuilder;

    let mut cp = ConstantPoolBuilder::new();
    for i in 0..u16::MAX {
        let idx = cp
            .add_bootstrap_method(1, vec![i])
            .expect("within 65535 BSM limit");
        assert_eq!(idx, i);
    }
    assert!(
        cp.add_bootstrap_method(1, vec![u16::MAX]).is_err(),
        "65536th bootstrap method must return error instead of saturating"
    );

    let mut code = CodeBuilder::new(u16::MAX);
    let _ = code.alloc_local(1);
    code.emit(Instruction::Return);
    let mut cp2 = ConstantPoolBuilder::new();
    let method = Method {
        access_flags: MethodAccessFlags::STATIC,
        name_index: cp2.utf8("f").expect("name"),
        descriptor_index: cp2.utf8("()V").expect("desc"),
        attributes: Vec::new(),
    };
    assert!(
        code.finish(&mut cp2, &method, DebugInfo::none()).is_err(),
        "local slot overflow past 65535 must return error"
    );
}

#[test]
fn l2_protected_outer_super_method_no_duplicate_accessor() {
    let sources = [
        (
            "p/Base.java",
            "package p; public class Base { protected int m() { return 42; } }",
        ),
        (
            "q/Outer.java",
            "package q;
            public class Outer extends p.Base {
                @Override protected int m() { return 0; }
                class Inner {
                    int call() { return Outer.super.m(); }
                }
                public static void main(String[] args) {
                    System.out.print(new Outer().new Inner().call());
                }
            }",
        ),
    ];
    let Some(res) = run_differential(&sources, "q.Outer", SourceVersion::Java25, &[], |_| {})
    else {
        return;
    };
    assert_eq!(res.ristretto_stdout, "42");
    let cf = res.ristretto_cf("q.Outer");
    let accessors: Vec<_> = cf
        .methods
        .iter()
        .filter_map(|m| {
            let name = cf
                .constant_pool
                .try_get_utf8(m.name_index)
                .ok()?
                .to_rust_string();
            m.access_flags
                .contains(MethodAccessFlags::SYNTHETIC)
                .then_some(name)
        })
        .collect();
    assert_eq!(
        accessors.len(),
        1,
        "expected exactly one synthetic super accessor on q/Outer, got {accessors:?}"
    );
}

#[test]
fn l3_unpaired_surrogate_strings_deduplicated() {
    use ristretto_classfile::Constant;
    let src = r#"
        class Main {
            static String a() { return "\uD800"; }
            static String b() { return "\uD800"; }
            static String c() { return "\uD800"; }
            public static void main(String[] args) {
                System.out.print((a() == b()) + ":" + (b() == c()) + ":" + (int) a().charAt(0));
            }
        }
    "#;
    let Some(res) = run(src, "true:true:55296") else {
        return;
    };
    let cf = res.ristretto_cf("Main");
    let surrogate_utf8_count = cf
        .constant_pool
        .iter()
        .filter(|c| matches!(c, Constant::Utf8(s) if s.as_bytes() == [0xed, 0xa0, 0x80]))
        .count();
    assert_eq!(
        surrogate_utf8_count, 1,
        "repeated unpaired-surrogate string literal should share one CONSTANT_Utf8 entry"
    );
}
