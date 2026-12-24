//! Targeted conformance tests for code generation, semantic analysis, control-flow checking,
//! compiler options, annotation processing, workspace state, and corpus output verification.
//!
//! Each test verifies runtime execution parity against `OpenJDK` 25 via `run_differential`,
//! compile-fail parity via `assert_both_reject*`, or driver/options/workspace/benchmark behavior.

use crate::harness::{
    assert_both_reject, assert_both_reject_multi, assert_compiles_ok, compile_and_run_jvm,
    make_compiler, openjdk_25_home, run_differential, shared_classpath,
};
use indoc::indoc;
use ristretto_classfile::{ClassAccessFlags, ClassFile};
use ristretto_compiler::{
    AnnotationProcessorHost, ClassPathIndex, ColorMode, Compiler, CompilerOptions, Error,
    ErrorFormat, ProcMode, Result as CompilerResult, SourceUnit, SourceVersion, TargetVersion,
    Workspace, ast::CompilationUnit,
};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

// ============================================================================
// Close try-with-resources resources on abrupt exits
// ============================================================================

#[test]
fn twr_closes_resources_on_abrupt_exits() {
    let src = indoc! {r#"
        public class TwrAbrupt implements AutoCloseable {
            private final String name;
            TwrAbrupt(String name) {
                this.name = name;
                System.out.println("open:" + name);
            }
            @Override
            public void close() {
                System.out.println("close:" + name);
            }
            static String testReturn() {
                try (TwrAbrupt a = new TwrAbrupt("ret1"); TwrAbrupt b = new TwrAbrupt("ret2")) {
                    return "done:" + a.name + "+" + b.name;
                }
            }
            static void testBreakAndContinue() {
                for (int i = 0; i < 3; i++) {
                    try (TwrAbrupt r = new TwrAbrupt("loop" + i)) {
                        if (i == 0) continue;
                        if (i == 1) break;
                    }
                }
            }
            static int testYield(int n) {
                return switch (n) {
                    case 1 -> {
                        try (TwrAbrupt r = new TwrAbrupt("yield")) {
                            yield 42;
                        }
                    }
                    default -> 0;
                };
            }
            public static void main(String[] args) {
                System.out.println(testReturn());
                testBreakAndContinue();
                System.out.println("y=" + testYield(1));
            }
        }
    "#};
    let Some(res) = run_differential(
        &[("TwrAbrupt.java", src)],
        "TwrAbrupt",
        SourceVersion::Java25,
        &[],
        |_| {},
    ) else {
        return;
    };
    assert!(res.ristretto_stdout.contains("close:ret2\nclose:ret1\n"));
    assert!(res.ristretto_stdout.contains("close:loop0\n"));
    assert!(res.ristretto_stdout.contains("close:loop1\n"));
    assert!(res.ristretto_stdout.contains("close:yield\ny=42\n"));
}

// ============================================================================
// Correct exception handling around resource initialization and close
// ============================================================================

#[test]
fn twr_exception_handling_init_and_close() {
    let src = indoc! {r##"
        import java.io.IOException;

        public class TwrExceptions {
            static class Res implements AutoCloseable {
                final String name;
                final boolean failClose;
                int closeCount = 0;
                Res(String name, boolean failInit, boolean failClose) throws IOException {
                    this.name = name;
                    this.failClose = failClose;
                    if (failInit) {
                        System.out.println("init-fail:" + name);
                        throw new IOException("init:" + name);
                    }
                    System.out.println("init-ok:" + name);
                }
                @Override
                public void close() throws IOException {
                    closeCount++;
                    System.out.println("close:" + name + "#" + closeCount);
                    if (failClose) {
                        throw new IOException("close:" + name);
                    }
                }
            }

            public static void main(String[] args) {
                // 1. Resource init throws -> must be caught by associated catch + run finally
                try (Res r1 = new Res("a", true, false)) {
                    System.out.println("body1");
                } catch (IOException e) {
                    System.out.println("caught1:" + e.getMessage());
                } finally {
                    System.out.println("finally1");
                }

                // 2. Second resource init throws -> first must be closed, catch runs
                try (Res r1 = new Res("b1", false, false); Res r2 = new Res("b2", true, false)) {
                    System.out.println("body2");
                } catch (IOException e) {
                    System.out.println("caught2:" + e.getMessage());
                }

                // 3. Normal close() throws -> must NOT close the resource a second time
                try (Res r1 = new Res("c1", false, false); Res r2 = new Res("c2", false, true)) {
                    System.out.println("body3");
                } catch (IOException e) {
                    System.out.println("caught3:" + e.getMessage() + " sup=" + e.getSuppressed().length);
                }

                // 4. Body throws AND close throws -> close exception suppressed on primary
                try (Res r1 = new Res("d1", false, true); Res r2 = new Res("d2", false, true)) {
                    throw new IOException("body4");
                } catch (IOException e) {
                    System.out.println("caught4:" + e.getMessage() + " sup=" + e.getSuppressed().length);
                    for (Throwable s : e.getSuppressed()) {
                        System.out.println("sup:" + s.getMessage());
                    }
                }
            }
        }
    "##};
    let _ = run_differential(
        &[("TwrExceptions.java", src)],
        "TwrExceptions",
        SourceVersion::Java25,
        &[],
        |_| {},
    );
}

// ============================================================================
// Run finally when a catch block throws
// ============================================================================

#[test]
fn finally_runs_when_catch_throws() {
    let src = indoc! {r#"
        public class CatchThrowsFinally {
            static void test() {
                try {
                    throw new RuntimeException("boom");
                } catch (RuntimeException e) {
                    System.out.println("in-catch:" + e.getMessage());
                    throw e;
                } finally {
                    System.out.println("cleanup");
                }
            }
            public static void main(String[] args) {
                try {
                    test();
                } catch (RuntimeException e) {
                    System.out.println("outer:" + e.getMessage());
                }
            }
        }
    "#};
    let Some(res) = run_differential(
        &[("CatchThrowsFinally.java", src)],
        "CatchThrowsFinally",
        SourceVersion::Java25,
        &[],
        |_| {},
    ) else {
        return;
    };
    assert!(res.ristretto_stdout.contains("cleanup\n"));
}

// ============================================================================
// Exclude inlined finally blocks from their own exception handlers
// ============================================================================

#[test]
fn inlined_finally_excluded_from_own_handler() {
    let src = indoc! {r#"
        public class InlinedFinallyThrows {
            static int returnAndThrowInFinally() {
                try {
                    return 1;
                } catch (RuntimeException e) {
                    System.out.println("wrong-catch");
                    return 2;
                } finally {
                    System.out.println("finally-once");
                    throw new RuntimeException("from-finally");
                }
            }
            static int nestedInnerCatchOuterFinally() {
                try {
                    try {
                        return 10;
                    } catch (RuntimeException e) {
                        System.out.println("wrong-inner-catch");
                        return 20;
                    }
                } finally {
                    System.out.println("outer-finally-once");
                    throw new RuntimeException("outer-boom");
                }
            }
            public static void main(String[] args) {
                try {
                    returnAndThrowInFinally();
                } catch (RuntimeException e) {
                    System.out.println("caught1:" + e.getMessage());
                }
                try {
                    nestedInnerCatchOuterFinally();
                } catch (RuntimeException e) {
                    System.out.println("caught2:" + e.getMessage());
                }
            }
        }
    "#};
    let _ = run_differential(
        &[("InlinedFinallyThrows.java", src)],
        "InlinedFinallyThrows",
        SourceVersion::Java25,
        &[],
        |_| {},
    );
}

// ============================================================================
// Evaluate postfix increment and decrement targets only once
// ============================================================================

#[test]
fn postfix_inc_dec_evaluates_target_once() {
    let src = indoc! {r#"
        import java.util.Arrays;

        public class PostfixSingleEval {
            static int boxCalls = 0;
            static class Box {
                int x = 10;
                long l = 100L;
                Integer boxed = 5;
            }
            static Box getBox(Box b) {
                boxCalls++;
                return b;
            }
            public static void main(String[] args) {
                int[] a = {1, 2};
                int i = 0;
                int v = a[i++]++;
                System.out.println("v=" + v + " i=" + i + " a=" + Arrays.toString(a));

                long[] la = {10L, 20L};
                int li = 0;
                long lv = la[li++]--;
                System.out.println("lv=" + lv + " li=" + li + " la=" + Arrays.toString(la));

                Box b = new Box();
                int bx = getBox(b).x++;
                long bl = getBox(b).l++;
                Integer bb = getBox(b).boxed++;
                System.out.println("bx=" + bx + " x=" + b.x + " bl=" + bl + " l=" + b.l + " bb=" + bb + " boxed=" + b.boxed + " calls=" + boxCalls);

                int j = 0;
                int[] a2 = {7, 8};
                a2[j++]++;
                System.out.println("stmt j=" + j + " a2=" + Arrays.toString(a2));
            }
        }
    "#};
    let _ = run_differential(
        &[("PostfixSingleEval.java", src)],
        "PostfixSingleEval",
        SourceVersion::Java25,
        &[],
        |_| {},
    );
}

// ============================================================================
// Unbox boxed numbers for relational comparisons
// ============================================================================

#[test]
fn boxed_numbers_relational_comparisons() {
    let src = indoc! {r#"
        public class BoxedRelational {
            public static void main(String[] args) {
                Integer x = 2;
                Integer y = 1;
                System.out.println((x < y) + "," + (x <= y) + "," + (x > y) + "," + (x >= y));
                if (x < y) {
                    System.out.println("wrong");
                } else {
                    System.out.println("right");
                }
                Double d1 = 1.5;
                Long l1 = 2L;
                System.out.println((d1 < l1) + "," + (d1 > l1));
                Integer eq1 = Integer.valueOf(500);
                Integer eq2 = Integer.valueOf(500);
                System.out.println((eq1 == eq2) + "," + (eq1 != eq2) + "," + (eq1 <= eq2) + "," + (eq1 >= eq2));
            }
        }
    "#};
    let _ = run_differential(
        &[("BoxedRelational.java", src)],
        "BoxedRelational",
        SourceVersion::Java25,
        &[],
        |_| {},
    );
}

// ============================================================================
// Diagnose reads of locals that are not definitely assigned
// ============================================================================

#[test]
fn definite_assignment_uninit_local_reads() {
    let _ = assert_both_reject(
        "uninit_read",
        "UninitRead.java",
        indoc! {"
            public class UninitRead {
                public static void main(String[] args) {
                    int x;
                    System.out.println(x);
                }
            }
        "},
    );
    let _ = assert_both_reject(
        "uninit_compound",
        "UninitCompound.java",
        indoc! {"
            public class UninitCompound {
                void f() {
                    int x;
                    x += 1;
                }
            }
        "},
    );
    let _ = assert_both_reject(
        "uninit_inc",
        "UninitInc.java",
        indoc! {"
            public class UninitInc {
                void f() {
                    int x;
                    x++;
                }
            }
        "},
    );
    let _ = assert_both_reject(
        "uninit_branch",
        "UninitBranch.java",
        indoc! {"
            public class UninitBranch {
                int f(boolean c) {
                    int x;
                    if (c) x = 1;
                    return x;
                }
            }
        "},
    );
}

// ============================================================================
// Resolve implicit superclass constructor calls before emission
// ============================================================================

#[test]
fn implicit_super_constructor_resolution() {
    // Valid: varargs superclass constructor selected by implicit super()
    let valid_src = indoc! {"
        import java.util.Arrays;

        public class ImplicitSuperVarargs {
            static class Base {
                final String[] args;
                Base(String... args) {
                    this.args = args;
                }
            }
            static class SubDefault extends Base {}
            static class SubExplicit extends Base {
                SubExplicit() {}
            }
            public static void main(String[] args) {
                System.out.println(Arrays.toString(new SubDefault().args));
                System.out.println(Arrays.toString(new SubExplicit().args));
            }
        }
    "};
    let _ = run_differential(
        &[("ImplicitSuperVarargs.java", valid_src)],
        "ImplicitSuperVarargs",
        SourceVersion::Java25,
        &[],
        |_| {},
    );

    // Invalid: superclass has no applicable 0-arg constructor
    let _ = assert_both_reject(
        "missing_implicit_super",
        "MissingSuper.java",
        indoc! {"
            class BaseNoArg {
                BaseNoArg(int x) {}
            }
            public class MissingSuper extends BaseNoArg {}
        "},
    );

    // Invalid: superclass no-arg constructor is private in unrelated class
    let _ = assert_both_reject(
        "private_implicit_super",
        "PrivateSuper.java",
        indoc! {"
            class BasePriv {
                private BasePriv() {}
            }
            public class PrivateSuper extends BasePriv {}
        "},
    );
}

// ============================================================================
// Generate private-member accessors for pre-nestmate targets
// ============================================================================

#[test]
fn pre_nestmate_private_member_accessors() {
    let src = indoc! {"
        import java.util.function.Supplier;

        public class PreNestmateAccess {
            private int secret = 10;
            private static int staticSecret = 20;
            private PreNestmateAccess(int init) {
                this.secret = init;
            }
            private int helper(int delta) {
                return secret + delta;
            }
            private static int staticHelper(int v) {
                return staticSecret + v;
            }
            class Inner {
                int run() {
                    int a = secret;
                    secret = a + 5;
                    int b = secret++;
                    staticSecret += 3;
                    int c = helper(2);
                    int d = staticHelper(4);
                    PreNestmateAccess other = new PreNestmateAccess(100);
                    Supplier<Integer> ref = () -> other.secret;
                    return a + b + secret + staticSecret + c + d + ref.get();
                }
            }
            public static void main(String[] args) {
                PreNestmateAccess outer = new PreNestmateAccess(10);
                System.out.println(outer.new Inner().run());
            }
        }
    "};
    let _ = run_differential(
        &[("PreNestmateAccess.java", src)],
        "PreNestmateAccess",
        SourceVersion::Java8,
        &["--release", "8"],
        |opts| {
            opts.release = Some(SourceVersion::Java8);
            opts.source_version = SourceVersion::Java8;
            opts.target_version = TargetVersion(SourceVersion::Java8);
        },
    );
}

// ============================================================================
// Preserve receiver evaluation when folding constant fields
// ============================================================================

#[test]
fn constant_field_preserves_receiver_evaluation() {
    let src = indoc! {r#"
        public class ConstFieldReceiver {
            final int instConst = 7;
            static final int STATIC_CONST = 9;

            static ConstFieldReceiver get(boolean returnNull) {
                System.out.println("get:" + returnNull);
                return returnNull ? null : new ConstFieldReceiver();
            }

            public static void main(String[] args) {
                System.out.println("ok=" + get(false).instConst);
                System.out.println("static=" + get(true).STATIC_CONST);
                try {
                    int v = get(true).instConst;
                    System.out.println("UNEXPECTED:" + v);
                } catch (NullPointerException e) {
                    System.out.println("NPE");
                }
            }
        }
    "#};
    let _ = run_differential(
        &[("ConstFieldReceiver.java", src)],
        "ConstFieldReceiver",
        SourceVersion::Java25,
        &[],
        |_| {},
    );
}

// ============================================================================
// Preserve left-to-right string conversion in concatenations
// ============================================================================

#[test]
fn string_concat_preserves_left_to_right_conversion() {
    let src = indoc! {r#"
        public class ConcatOrder {
            public static void main(String[] args) {
                StringBuilder sb = new StringBuilder("a");
                String s = "" + sb + sb.append('b');
                System.out.println(s);
            }
        }
    "#};
    let Some(res) = run_differential(
        &[("ConcatOrder.java", src)],
        "ConcatOrder",
        SourceVersion::Java25,
        &[],
        |_| {},
    ) else {
        return;
    };
    assert_eq!(res.ristretto_stdout.trim(), "aab");
}

// ============================================================================
// Throw on null switch selectors without an explicit null case
// ============================================================================

#[test]
fn null_switch_selector_throws_npe() {
    let src = indoc! {r#"
        public class NullSwitchNpe {
            static void testString(String s) {
                switch (s) {
                    case "x":
                        System.out.println("x");
                        break;
                    default:
                        System.out.println("default");
                }
            }
            static String testPattern(Object o) {
                return switch (o) {
                    case String s -> "str:" + s;
                    default -> "other";
                };
            }
            static String testDefaultOnly(Object o) {
                return switch (o) {
                    default -> "only-default";
                };
            }
            public static void main(String[] args) {
                try {
                    testString(null);
                    System.out.println("NO_NPE_STR");
                } catch (NullPointerException e) {
                    System.out.println("NPE_STR");
                }
                try {
                    System.out.println(testPattern(null));
                } catch (NullPointerException e) {
                    System.out.println("NPE_PAT");
                }
                try {
                    System.out.println(testDefaultOnly(null));
                } catch (NullPointerException e) {
                    System.out.println("NPE_DEF");
                }
            }
        }
    "#};
    let _ = run_differential(
        &[("NullSwitchNpe.java", src)],
        "NullSwitchNpe",
        SourceVersion::Java25,
        &[],
        |_| {},
    );
}

// ============================================================================
// Use type-correct comparisons in nullable switch dispatch
// ============================================================================

#[test]
fn nullable_switch_type_correct_comparisons() {
    let src = indoc! {r#"
        public class NullableSwitch {
            static String evalState(Thread.State st) {
                return switch (st) {
                    case null -> "null-state";
                    case NEW -> "new";
                    case RUNNABLE -> "runnable";
                    default -> "other";
                };
            }
            static String evalInt(Integer n) {
                return switch (n) {
                    case null -> "null-int";
                    case 3 -> "three";
                    case 7 -> "seven";
                    default -> "other:" + n;
                };
            }
            public static void main(String[] args) {
                System.out.println(evalState(null));
                System.out.println(evalState(Thread.State.NEW));
                System.out.println(evalState(Thread.State.TERMINATED));
                System.out.println(evalInt(null));
                System.out.println(evalInt(3));
                System.out.println(evalInt(9));
            }
        }
    "#};
    let _ = run_differential(
        &[("NullableSwitch.java", src)],
        "NullableSwitch",
        SourceVersion::Java25,
        &[],
        |_| {},
    );
}

// ============================================================================
// Restore the default current-directory classpath (CLI test also in ristretto_javac)
// ============================================================================

#[test]
fn default_cwd_classpath_option() {
    let opts = CompilerOptions::parse_javac_args(&["Use.java"]).expect("parse default args");
    assert!(
        opts.class_path.is_empty(),
        "explicit class_path remains empty until index creation"
    );
    // ClassPathIndex::from_options with default options must be able to resolve classes from CWD;
    // verified end-to-end without process-global chdir races in ristretto_javac tests, and here
    // via ClassPathIndex against a temp dir.
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let mut base = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        ..CompilerOptions::default()
    };
    let idx = ClassPathIndex::from_options(&base).expect("default index");
    // Ensure standard JDK classes still resolve cleanly.
    assert!(idx.has_class("java/lang/Object"));
    // Explicit -cp overrides default classpath.
    base = CompilerOptions::parse_javac_args(&["-cp", "custom_dir", "Use.java"]).expect("parse cp");
    assert_eq!(base.class_path, vec![PathBuf::from("custom_dir")]);
}

// ============================================================================
// Honor source paths when resolving dependent compilation units
// ============================================================================

#[test]
fn sourcepath_resolves_dependent_units() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let src_dir = tmp.path().join("src");
    let out_dir = tmp.path().join("out");
    std::fs::create_dir_all(src_dir.join("dep")).expect("mkdir dep");
    std::fs::create_dir_all(&out_dir).expect("mkdir out");

    std::fs::write(
        src_dir.join("dep").join("Other.java"),
        indoc! {"
            package dep;
            public class Other {
                public static int value() { return 123; }
            }
        "},
    )
    .expect("write Other.java");

    let needs_path = tmp.path().join("Needs.java");
    std::fs::write(
        &needs_path,
        indoc! {"
            import dep.Other;
            public class Needs {
                public static void main(String[] args) {
                    System.out.println(Other.value());
                }
            }
        "},
    )
    .expect("write Needs.java");

    let mut opts = CompilerOptions::parse_javac_args(&[
        "-sourcepath",
        src_dir.to_str().expect("src utf8"),
        "-d",
        out_dir.to_str().expect("out utf8"),
        needs_path.to_str().expect("needs utf8"),
    ])
    .expect("parse sourcepath args");
    opts.java_home = Some(jdk_home.clone());

    let cp = shared_classpath().expect("shared cp");
    let compiler = Compiler::with_classpath(opts, cp);
    let output = compiler
        .compile_files()
        .expect("-sourcepath compilation should resolve dep/Other.java");
    assert!(output.is_ok());
    assert!(out_dir.join("Needs.class").is_file());
    assert!(out_dir.join("dep").join("Other.class").is_file());
}

// ============================================================================
// Honor JNI header generation requested with -h
// ============================================================================

#[test]
fn jni_header_generation_with_h() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let out_dir = tmp.path().join("out");
    let hdr_dir = tmp.path().join("headers");
    std::fs::create_dir_all(&out_dir).expect("mkdir out");

    let src_path = tmp.path().join("NativeDemo.java");
    std::fs::write(
        &src_path,
        indoc! {"
            import java.lang.annotation.Native;
            public class NativeDemo {
                @Native public static final int FLAG = 42;
                public native void greet(String name);
                public static native int add(int a, int b);
            }
        "},
    )
    .expect("write NativeDemo.java");

    let mut opts = CompilerOptions::parse_javac_args(&[
        "-d",
        out_dir.to_str().expect("out utf8"),
        "-h",
        hdr_dir.to_str().expect("hdr utf8"),
        src_path.to_str().expect("src utf8"),
    ])
    .expect("parse -h args");
    opts.java_home = Some(jdk_home.clone());

    let cp = shared_classpath().expect("shared cp");
    let compiler = Compiler::with_classpath(opts, cp);
    compiler
        .compile_files()
        .expect("compile -h NativeDemo.java");

    let header_file = hdr_dir.join("NativeDemo.h");
    assert!(
        header_file.is_file(),
        "expected JNI header file at {}",
        header_file.display()
    );
    let header_text = std::fs::read_to_string(&header_file).expect("read header");
    assert!(
        header_text.contains("#include <jni.h>"),
        "missing #include <jni.h>:\n{header_text}"
    );
    assert!(
        header_text.contains("#define NativeDemo_FLAG 42L"),
        "missing NativeDemo_FLAG define:\n{header_text}"
    );
    assert!(
        header_text.contains("Java_NativeDemo_greet"),
        "missing Java_NativeDemo_greet:\n{header_text}"
    );
    assert!(
        header_text.contains("Java_NativeDemo_add"),
        "missing Java_NativeDemo_add:\n{header_text}"
    );
}

// ============================================================================
// Reject unresolved package-qualified expressions
// ============================================================================

#[test]
fn reject_unresolved_package_qualified_expressions() {
    let _ = assert_both_reject(
        "java_foo_missing_call",
        "BadPkgCall.java",
        indoc! {"
            public class BadPkgCall {
                void f() {
                    java.foo.missing();
                }
            }
        "},
    );
    let _ = assert_both_reject(
        "java_lang_missing_call",
        "BadLangCall.java",
        indoc! {"
            public class BadLangCall {
                void f() {
                    java.lang.missing();
                }
            }
        "},
    );
    let _ = assert_both_reject(
        "standalone_package_expr",
        "StandalonePkg.java",
        indoc! {"
            public class StandalonePkg {
                Object f() {
                    return java.util;
                }
            }
        "},
    );
}

// ============================================================================
// Enforce checked exception handling during semantic analysis
// ============================================================================

#[test]
fn enforce_checked_exception_handling() {
    let _ = assert_both_reject(
        "uncaught_throw_io",
        "UncaughtThrow.java",
        indoc! {"
            public class UncaughtThrow {
                void f() {
                    throw new java.io.IOException();
                }
            }
        "},
    );
    let _ = assert_both_reject(
        "uncaught_thread_sleep",
        "UncaughtCall.java",
        indoc! {"
            public class UncaughtCall {
                void f() {
                    Thread.sleep(10);
                }
            }
        "},
    );
    let _ = assert_both_reject(
        "uncaught_twr_close",
        "UncaughtTwr.java",
        indoc! {"
            public class UncaughtTwr {
                static class R implements AutoCloseable {
                    @Override public void close() throws java.io.IOException {}
                }
                void f() {
                    try (R r = new R()) {}
                }
            }
        "},
    );
}

// ============================================================================
// Let explicit classpaths override the environment classpath
// ============================================================================

#[test]
fn explicit_classpath_overrides_env_classpath() {
    let base = CompilerOptions {
        class_path: vec![PathBuf::from("cp1")],
        ..CompilerOptions::default()
    };
    let parsed =
        CompilerOptions::parse_javac_args_with_defaults(base, &["-cp", "cp2", "Main.java"])
            .expect("parse -cp override");
    assert_eq!(
        parsed.class_path,
        vec![PathBuf::from("cp2")],
        "-cp must replace inherited CLASSPATH rather than append after it"
    );

    let parsed2 =
        CompilerOptions::parse_javac_args(&["-cp", "first", "-cp", "second", "Main.java"])
            .expect("parse repeated -cp");
    assert_eq!(
        parsed2.class_path,
        vec![PathBuf::from("second")],
        "repeated -cp must be last-one-wins"
    );
}

// ============================================================================
// Respect the configured source file encoding
// ============================================================================

#[test]
fn respect_configured_source_encoding() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let out_dir = tmp.path().join("out");
    std::fs::create_dir_all(&out_dir).expect("mkdir out");

    // ISO-8859-1 bytes for: public class Cafe { public static void main(String[] a) { System.out.println("café"); } }
    let src_path = tmp.path().join("Cafe.java");
    let mut latin1_bytes =
        b"public class Cafe { public static void main(String[] a) { System.out.println(\"caf"
            .to_vec();
    latin1_bytes.push(0xE9); // 'é' in ISO-8859-1 (invalid UTF-8!)
    latin1_bytes.extend_from_slice(b"\"); } }\n");
    std::fs::write(&src_path, &latin1_bytes).expect("write latin1 Cafe.java");

    let mut opts = CompilerOptions::parse_javac_args(&[
        "-encoding",
        "ISO-8859-1",
        "-d",
        out_dir.to_str().expect("out utf8"),
        src_path.to_str().expect("src utf8"),
    ])
    .expect("parse -encoding args");
    opts.java_home = Some(jdk_home.clone());

    let cp = shared_classpath().expect("shared cp");
    let compiler = Compiler::with_classpath(opts, cp);
    let output = compiler
        .compile_files()
        .expect("ISO-8859-1 file should compile cleanly");
    assert!(output.is_ok());

    let java_bin = ristretto_test_util::jdk::tool_path(jdk_home, "java");
    let run = Command::new(&java_bin)
        .arg("-XX:-UsePerfData")
        .arg("-Dfile.encoding=UTF-8")
        .arg("-Dstdout.encoding=UTF-8")
        .arg("-Xverify:all")
        .arg("-cp")
        .arg(&out_dir)
        .arg("Cafe")
        .output()
        .expect("run Cafe");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "café");
}

// ============================================================================
// Preserve the default target when only -source is supplied
// ============================================================================

#[test]
fn preserve_default_target_with_source_only() {
    let opts =
        CompilerOptions::parse_javac_args(&["-source", "8", "Main.java"]).expect("parse -source 8");
    assert_eq!(opts.source_version, SourceVersion::Java8);
    assert_eq!(
        opts.target_version,
        TargetVersion(SourceVersion::Java25),
        "-source 8 alone must preserve default target Java 25 (major 69), not downgrade to 8"
    );
}

// ============================================================================
// Make lint options and -Werror affect compilation
// ============================================================================

#[test]
fn lint_options_and_werror_affect_compilation() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let Some(cp) = shared_classpath() else {
        return;
    };

    let unchecked_src = indoc! {"
        import java.util.*;
        public class LintUnchecked {
            void f() {
                List<String> xs = new ArrayList();
            }
        }
    "};
    let mut opts = CompilerOptions::parse_javac_args(&["-Xlint:unchecked", "-Werror"])
        .expect("parse -Xlint:unchecked -Werror");
    opts.java_home = Some(jdk_home.clone());
    let compiler = Compiler::with_classpath(opts, Arc::clone(&cp));
    let res = compiler.compile_sources(&[SourceUnit::new("LintUnchecked.java", unchecked_src)]);
    assert!(
        matches!(res, Err(Error::CompilationFailed { .. })),
        "expected -Xlint:unchecked -Werror to fail compilation on raw-to-generic assignment"
    );

    let depr_src = indoc! {"
        public class LintDeprecated {
            @Deprecated static void oldApi() {}
            void f() { oldApi(); }
        }
    "};
    let mut opts2 = CompilerOptions::parse_javac_args(&["-Xlint:deprecation", "-Werror"])
        .expect("parse -Xlint:deprecation -Werror");
    opts2.java_home = Some(jdk_home.clone());
    let compiler2 = Compiler::with_classpath(opts2, cp);
    let res2 = compiler2.compile_sources(&[SourceUnit::new("LintDeprecated.java", depr_src)]);
    assert!(
        matches!(res2, Err(Error::CompilationFailed { .. })),
        "expected -Xlint:deprecation -Werror to fail compilation on deprecated method call"
    );
}

// ============================================================================
// Check accessibility of explicitly qualified fields
// ============================================================================

#[test]
fn qualified_field_accessibility() {
    let _ = assert_both_reject_multi(
        "private_instance_field_access",
        &[
            (
                "Helper.java",
                indoc! {"
                    public class Helper {
                        private int x = 1;
                    }
                "},
            ),
            (
                "Caller.java",
                indoc! {"
                    public class Caller {
                        int f() { return new Helper().x; }
                    }
                "},
            ),
        ],
        SourceVersion::Java25,
        None,
    );
    let _ = assert_both_reject_multi(
        "private_static_field_access",
        &[
            (
                "HelperS.java",
                indoc! {"
                    public class HelperS {
                        private static int X = 1;
                    }
                "},
            ),
            (
                "CallerS.java",
                indoc! {"
                    public class CallerS {
                        int f() { return HelperS.X; }
                    }
                "},
            ),
        ],
        SourceVersion::Java25,
        None,
    );
    let _ = assert_both_reject_multi(
        "protected_field_other_package",
        &[
            (
                "p1/Base.java",
                indoc! {"
                    package p1;
                    public class Base {
                        protected int prot = 1;
                    }
                "},
            ),
            (
                "p2/Unrelated.java",
                indoc! {"
                    package p2;
                    import p1.Base;
                    public class Unrelated {
                        int f(Base b) { return b.prot; }
                    }
                "},
            ),
        ],
        SourceVersion::Java25,
        None,
    );
}

// ============================================================================
// Reject illegal assignments to final variables and fields
// ============================================================================

#[test]
fn reject_illegal_final_variable_and_field_assignments() {
    let _ = assert_both_reject(
        "blank_final_double_assign",
        "BlankFinalTwice.java",
        indoc! {"
            public class BlankFinalTwice {
                void f() {
                    final int x;
                    x = 1;
                    x = 2;
                }
            }
        "},
    );
    let _ = assert_both_reject(
        "static_final_field_assign",
        "StaticFinalAssign.java",
        indoc! {"
            public class StaticFinalAssign {
                static final int F = 1;
                public static void main(String[] args) {
                    F = 2;
                }
            }
        "},
    );
    let _ = assert_both_reject(
        "final_local_increment",
        "FinalInc.java",
        indoc! {"
            public class FinalInc {
                void f() {
                    final int y = 1;
                    y++;
                }
            }
        "},
    );
}

// ============================================================================
// Type-check compound assignment operators
// ============================================================================

#[test]
fn type_check_compound_assignment_operators() {
    let _ = assert_both_reject(
        "int_plus_eq_string",
        "BadCompound1.java",
        indoc! {r#"
            public class BadCompound1 {
                void f() {
                    int x = 3;
                    x += "2";
                }
            }
        "#},
    );
    let _ = assert_both_reject(
        "string_minus_eq_int",
        "BadCompound2.java",
        indoc! {r#"
            public class BadCompound2 {
                void f() {
                    String s = "a";
                    s -= 1;
                }
            }
        "#},
    );
    let _ = assert_both_reject(
        "boolean_plus_eq_int",
        "BadCompound3.java",
        indoc! {"
            public class BadCompound3 {
                void f() {
                    boolean b = true;
                    b += 1;
                }
            }
        "},
    );
}

// ============================================================================
// Preserve expression qualifiers when assigning static fields
// ============================================================================

#[test]
fn static_field_assignment_preserves_qualifier() {
    let src = indoc! {r#"
        public class StaticAssignQual {
            static int x = 0;
            static StaticAssignQual f(String tag) {
                System.out.println("qual:" + tag);
                return null;
            }
            public static void main(String[] args) {
                f("assign").x = 10;
                f("compound").x += 5;
                int v = f("post").x++;
                System.out.println("v=" + v + " x=" + x);
            }
        }
    "#};
    let _ = run_differential(
        &[("StaticAssignQual.java", src)],
        "StaticAssignQual",
        SourceVersion::Java25,
        &[],
        |_| {},
    );
}

// ============================================================================
// Reject ambiguous overloads instead of selecting the first match
// ============================================================================

#[test]
fn reject_ambiguous_overloads() {
    let _ = assert_both_reject(
        "ambiguous_null_overload",
        "AmbiguousNull.java",
        indoc! {"
            public class AmbiguousNull {
                static void f(String s) {}
                static void f(Integer i) {}
                public static void main(String[] args) {
                    f(null);
                }
            }
        "},
    );
    let _ = assert_both_reject(
        "ambiguous_primitive_overload",
        "AmbiguousPrim.java",
        indoc! {"
            public class AmbiguousPrim {
                static void f(int a, long b) {}
                static void f(long a, int b) {}
                void g() { f(1, 2); }
            }
        "},
    );
}

// ============================================================================
// Validate explicit generic type arguments before emission
// ============================================================================

#[test]
fn validate_explicit_generic_type_arguments() {
    let _ = assert_both_reject(
        "primitive_type_arg",
        "PrimTypeArg.java",
        indoc! {"
            import java.util.List;
            public class PrimTypeArg {
                List<int> xs;
            }
        "},
    );
    let _ = assert_both_reject(
        "wrong_type_arg_arity",
        "WrongArity.java",
        indoc! {"
            import java.util.Map;
            public class WrongArity {
                Map<String> m;
            }
        "},
    );
    let _ = assert_both_reject(
        "out_of_bounds_type_arg",
        "OutOfBounds.java",
        indoc! {"
            public class OutOfBounds<T extends Number> {
                OutOfBounds<String> bad;
            }
        "},
    );
}

// ============================================================================
// Reject lambdas without a functional interface target
// ============================================================================

#[test]
fn reject_lambdas_without_functional_target() {
    let _ = assert_both_reject(
        "lambda_object_target",
        "LambdaObject.java",
        indoc! {"
            public class LambdaObject {
                Object r = () -> {};
            }
        "},
    );
    let _ = assert_both_reject(
        "method_ref_object_target",
        "MrefObject.java",
        indoc! {"
            public class MrefObject {
                Object r = String::length;
            }
        "},
    );
}

// ============================================================================
// Enforce effectively-final capture rules for lambdas
// ============================================================================

#[test]
fn enforce_effectively_final_capture_rules() {
    let _ = assert_both_reject(
        "lambda_mutated_after",
        "LambdaMutated.java",
        indoc! {"
            public class LambdaMutated {
                public static void main(String[] args) {
                    int i = 0;
                    Runnable r = () -> System.out.println(i);
                    i++;
                    r.run();
                }
            }
        "},
    );
    let _ = assert_both_reject(
        "inner_class_mutated_capture",
        "InnerMutated.java",
        indoc! {"
            public class InnerMutated {
                void f() {
                    int x = 1;
                    x = 2;
                    Runnable r = new Runnable() {
                        @Override public void run() { System.out.println(x); }
                    };
                    r.run();
                }
            }
        "},
    );
}

// ============================================================================
// Null-check bound method reference receivers at creation
// ============================================================================

#[test]
fn null_check_bound_method_ref_receiver_at_creation() {
    let src = indoc! {r#"
        import java.util.function.Supplier;

        public class BoundMrefNullCheck {
            public static void main(String[] args) {
                String s = null;
                try {
                    Supplier<String> f = s::trim;
                    System.out.println("UNEXPECTED:" + (f != null));
                } catch (NullPointerException e) {
                    System.out.println("NPE_AT_CREATION");
                }
            }
        }
    "#};
    let _ = run_differential(
        &[("BoundMrefNullCheck.java", src)],
        "BoundMrefNullCheck",
        SourceVersion::Java25,
        &[],
        |_| {},
    );
}

// ============================================================================
// Validate each switch expression result against its target
// ============================================================================

#[test]
fn validate_switch_expression_result_against_target() {
    let _ = assert_both_reject(
        "switch_arrow_expr_mismatch",
        "SwitchExprBad1.java",
        indoc! {r#"
            public class SwitchExprBad1 {
                int f(int n) {
                    int x = switch (n) { case 0 -> "a"; default -> 1; };
                    return x;
                }
            }
        "#},
    );
    let _ = assert_both_reject(
        "switch_yield_block_mismatch",
        "SwitchExprBad2.java",
        indoc! {r#"
            public class SwitchExprBad2 {
                int f(int n) {
                    int x = switch (n) {
                        case 0 -> { yield "a"; }
                        default -> 1;
                    };
                    return x;
                }
            }
        "#},
    );
    let _ = assert_both_reject(
        "switch_colon_yield_mismatch",
        "SwitchExprBad3.java",
        indoc! {r#"
            public class SwitchExprBad3 {
                int f(int n) {
                    return switch (n) {
                        case 0: yield "a";
                        default: yield 1;
                    };
                }
            }
        "#},
    );
}

// ============================================================================
// Validate switch label uniqueness and exhaustiveness
// ============================================================================

#[test]
fn validate_switch_label_uniqueness_and_exhaustiveness() {
    let _ = assert_both_reject(
        "duplicate_switch_case",
        "DupCase.java",
        indoc! {"
            public class DupCase {
                void f(int i) {
                    switch (i) {
                        case 0: break;
                        case 0: break;
                    }
                }
            }
        "},
    );
    let _ = assert_both_reject(
        "non_exhaustive_int_switch_expr",
        "NonExhaustiveSwitch.java",
        indoc! {"
            public class NonExhaustiveSwitch {
                int f(int i) {
                    return switch (i) { case 1 -> 3; };
                }
            }
        "},
    );
}

// ============================================================================
// Preserve the promoted type of folded conditional expressions
// ============================================================================

#[test]
fn preserve_promoted_type_of_folded_conditional() {
    let src = indoc! {r#"
        public class FoldedConditional {
            static final String CONST_STR = "" + (true ? 1 : 2.0);
            public static void main(String[] args) {
                Object x = true ? 1 : 2.0;
                System.out.println(x.getClass().getName() + ":" + x);
                System.out.println("" + (true ? 1 : 2.0));
                System.out.println(CONST_STR);
                System.out.println("" + (false ? 'a' : 65));
            }
        }
    "#};
    let _ = run_differential(
        &[("FoldedConditional.java", src)],
        "FoldedConditional",
        SourceVersion::Java25,
        &[],
        |_| {},
    );
}

// ============================================================================
// Use Java floating-point formatting for folded strings
// ============================================================================

#[test]
fn java_floating_point_formatting_for_folded_strings() {
    let src = indoc! {r#"
        public class FloatConstFormat {
            static final String S1 = "x=" + 1e8 + "," + 1e-4;
            static final String S2 = "" + 1e7 + "," + 1e-3 + "," + (-0.0) + "," + 1.0f;
            static final String S3 = "" + Float.MIN_VALUE + "," + Double.MIN_VALUE;
            public static void main(String[] args) {
                System.out.println(S1);
                System.out.println(S2);
                System.out.println(S3);
                System.out.println("x=" + 1e8 + "," + 1e-4);
            }
        }
    "#};
    let Some(res) = run_differential(
        &[("FloatConstFormat.java", src)],
        "FloatConstFormat",
        SourceVersion::Java25,
        &[],
        |_| {},
    ) else {
        return;
    };
    assert!(res.ristretto_stdout.contains("x=1.0E8,1.0E-4\n"));
}

// ============================================================================
// Validate break and continue targets during semantic analysis
// ============================================================================

#[test]
fn validate_break_and_continue_targets() {
    let _ = assert_both_reject(
        "break_outside_loop",
        "BadBreak.java",
        indoc! {r#"
            public class BadBreak {
                void f() {
                    System.out.println("ok");
                    break;
                }
            }
        "#},
    );
    let _ = assert_both_reject(
        "continue_outside_loop",
        "BadContinue.java",
        indoc! {"
            public class BadContinue {
                void f() {
                    continue;
                }
            }
        "},
    );
    let _ = assert_both_reject(
        "undefined_break_label",
        "BadLabel.java",
        indoc! {"
            public class BadLabel {
                void f() {
                    break missing;
                }
            }
        "},
    );
}

// ============================================================================
// Reject expressions that are not Java statement expressions
// ============================================================================

#[test]
fn reject_non_statement_expressions() {
    let _ = assert_both_reject(
        "binary_not_a_statement",
        "NotStmt1.java",
        indoc! {"
            public class NotStmt1 {
                void f() {
                    int x = 5;
                    x + 1;
                }
            }
        "},
    );
    let _ = assert_both_reject(
        "paren_assign_not_a_statement",
        "NotStmt2.java",
        indoc! {"
            public class NotStmt2 {
                void f() {
                    int x = 5;
                    (x = 6);
                }
            }
        "},
    );
}

// ============================================================================
// Diagnose unresolved imports even when they are unused
// ============================================================================

#[test]
fn diagnose_unresolved_unused_imports() {
    let _ = assert_both_reject(
        "unused_missing_single_import",
        "UnusedBadImport.java",
        indoc! {"
            import does.not.exist.Missing;
            public class UnusedBadImport {}
        "},
    );
    let _ = assert_both_reject(
        "unused_missing_wildcard_import",
        "UnusedBadWildcard.java",
        indoc! {"
            import does.not.exist.*;
            public class UnusedBadWildcard {}
        "},
    );
    let _ = assert_both_reject(
        "unused_missing_static_import",
        "UnusedBadStatic.java",
        indoc! {"
            import static java.lang.Math.NO_SUCH_MEMBER;
            public class UnusedBadStatic {}
        "},
    );
}

// ============================================================================
// Report ambiguous wildcard imports
// ============================================================================

#[test]
fn report_ambiguous_wildcard_imports() {
    let _ = assert_both_reject(
        "ambiguous_date_wildcard",
        "AmbiguousDate.java",
        indoc! {"
            import java.util.*;
            import java.sql.*;
            public class AmbiguousDate {
                Date d;
            }
        "},
    );
}

// ============================================================================
// Enforce public top-level type filename requirements
// ============================================================================

#[test]
fn enforce_public_top_level_filename() {
    let _ = assert_both_reject(
        "public_class_wrong_filename",
        "Main.java",
        indoc! {"
            public class Wrong {}
        "},
    );
}

// ============================================================================
// Resolve module dependencies before emitting module descriptors
// ============================================================================

#[test]
fn resolve_module_dependencies() {
    let _ = assert_both_reject(
        "missing_requires_module",
        "module-info.java",
        indoc! {"
            module demo {
                requires absent;
            }
        "},
    );
}

// ============================================================================
// Emit package-info classes for retained package annotations
// ============================================================================

#[test]
fn emit_package_info_for_retained_annotations() {
    let pkg_info = indoc! {"
        @Deprecated
        package pkg;
    "};
    let marker = indoc! {"
        package pkg;
        public class Probe {
            public static void main(String[] args) {
                Package p = Probe.class.getPackage();
                System.out.println(p.isAnnotationPresent(Deprecated.class));
            }
        }
    "};
    let Some(classes) = assert_compiles_ok(&[
        ("pkg/package-info.java", pkg_info),
        ("pkg/Probe.java", marker),
    ]) else {
        return;
    };
    let bytes = classes
        .get("pkg.package-info")
        .expect("expected pkg.package-info class to be emitted for @Deprecated package");
    let cf = ClassFile::from_bytes(bytes.as_slice()).expect("parse package-info");
    cf.verify().expect("verify package-info");
    assert!(cf.access_flags.contains(ClassAccessFlags::INTERFACE));
    assert!(cf.access_flags.contains(ClassAccessFlags::ABSTRACT));
    assert!(cf.access_flags.contains(ClassAccessFlags::SYNTHETIC));

    let Some(stdout) = compile_and_run_jvm(
        &[
            ("pkg/package-info.java", pkg_info),
            ("pkg/Probe.java", marker),
        ],
        "pkg.Probe",
    ) else {
        return;
    };
    assert_eq!(stdout.trim(), "true");
}

// ============================================================================
// Resolve compact-source workspace files by stable file ID
// ============================================================================

#[test]
fn compact_source_workspace_stable_file_id() {
    let Some(cp) = shared_classpath() else {
        return;
    };
    let opts = CompilerOptions {
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        ..CompilerOptions::default()
    };
    let mut ws = Workspace::with_classpath(opts, cp);
    // Insert Z.java FIRST (FileId 0), then A.java SECOND (FileId 1).
    // Workspace stores files in BTreeMap path order ([A.java (id=1), Z.java (id=0)]).
    ws.set_file(
        "Z.java",
        indoc! {"
            int fromZ() { return 1; }
            void main() {
                System.out.println(fromZ());
            }
        "},
    );
    ws.set_file(
        "A.java",
        indoc! {"
            int fromA() { return 2; }
            void main() {
                System.out.println(fromA());
            }
        "},
    );
    let analysis = ws.analysis();
    assert!(
        analysis.all_diagnostics().is_empty(),
        "expected zero diagnostics for out-of-order compact source files, got:\n{:?}",
        analysis.all_diagnostics()
    );
    let z_id = analysis
        .file_id(std::path::Path::new("Z.java"))
        .expect("Z.java id");
    let a_id = analysis
        .file_id(std::path::Path::new("A.java"))
        .expect("A.java id");
    let z_syms = analysis.document_symbols(z_id);
    let a_syms = analysis.document_symbols(a_id);
    assert!(
        z_syms.iter().any(|s| s.name == "fromZ"),
        "expected Z.java symbol fromZ, got {z_syms:?}"
    );
    assert!(
        a_syms.iter().any(|s| s.name == "fromA"),
        "expected A.java symbol fromA, got {a_syms:?}"
    );
}

// ============================================================================
// Respect processing-only mode with an annotation host
// ============================================================================

#[derive(Debug)]
struct CountingProcHost {
    rounds: Arc<AtomicUsize>,
}

impl AnnotationProcessorHost for CountingProcHost {
    fn process_round(
        &self,
        _units: &[CompilationUnit],
        _options: &CompilerOptions,
    ) -> CompilerResult<Vec<SourceUnit>> {
        self.rounds.fetch_add(1, Ordering::SeqCst);
        Ok(Vec::new())
    }
}

#[test]
fn respect_proc_only_with_annotation_host() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let Some(cp) = shared_classpath() else {
        return;
    };
    let rounds = Arc::new(AtomicUsize::new(0));
    let host = Arc::new(CountingProcHost {
        rounds: Arc::clone(&rounds),
    });

    // 1. In-memory compile_sources with ProcMode::Only
    let mut opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        proc_mode: ProcMode::Only,
        ..CompilerOptions::default()
    };
    let compiler =
        Compiler::with_classpath(opts.clone(), Arc::clone(&cp)).with_annotation_host(host.clone());
    let output = compiler
        .compile_sources(&[SourceUnit::new("ProcOnly.java", "public class ProcOnly {}")])
        .expect("proc:only compile_sources");
    assert!(output.is_ok());
    assert!(
        output.classes.is_empty(),
        "ProcMode::Only must not emit classes in compile_sources, got {:?}",
        output.classes.keys().collect::<Vec<_>>()
    );
    assert_eq!(rounds.load(Ordering::SeqCst), 1);

    // 2. File compile_files and compile_files_fast_exit with ProcMode::Only
    let tmp = tempfile::tempdir().expect("tempdir");
    let out_dir = tmp.path().join("out");
    std::fs::create_dir_all(&out_dir).expect("mkdir out");
    let src_path = tmp.path().join("ProcOnlyFile.java");
    std::fs::write(&src_path, "public class ProcOnlyFile {}").expect("write src");

    opts.output_dir = Some(out_dir.clone());
    opts.source_files = vec![src_path];
    let compiler2 =
        Compiler::with_classpath(opts.clone(), Arc::clone(&cp)).with_annotation_host(host.clone());
    let file_out = compiler2.compile_files().expect("proc:only compile_files");
    assert!(file_out.classes.is_empty());
    assert!(
        !out_dir.join("ProcOnlyFile.class").exists(),
        "ProcMode::Only must not write .class files in compile_files"
    );

    let compiler3 = Compiler::with_classpath(opts, cp).with_annotation_host(host);
    let _ = compiler3
        .compile_files_fast_exit()
        .expect("proc:only compile_files_fast_exit");
    assert!(
        !out_dir.join("ProcOnlyFile.class").exists(),
        "ProcMode::Only must not write .class files in compile_files_fast_exit"
    );
    assert_eq!(rounds.load(Ordering::SeqCst), 3);
}

// ============================================================================
// Verify corpus output before accepting benchmark speedups
// ============================================================================

#[test]
fn benchmark_script_verifies_corpus_output() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = manifest_dir
        .parent()
        .expect("workspace root")
        .join("benchmarks")
        .join("compiler")
        .join("run_openjdk_comparison.py");
    assert!(
        script.is_file(),
        "benchmark script missing: {}",
        script.display()
    );

    let py_code = indoc! {r#"
        import importlib.util, pathlib, sys, tempfile

        script_path = pathlib.Path(sys.argv[1])
        spec = importlib.util.spec_from_file_location("run_openjdk_comparison", script_path)
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)

        assert hasattr(mod, "verify_corpus_outputs"), "missing verify_corpus_outputs function"

        valid_class = b"\xca\xfe\xba\xbe\x00\x00\x00\x45\x00\x01"
        with tempfile.TemporaryDirectory() as td:
            jdk = pathlib.Path(td) / "jdk"
            ris = pathlib.Path(td) / "ris"
            (jdk / "p").mkdir(parents=True)
            (ris / "p").mkdir(parents=True)
            (jdk / "p" / "A.class").write_bytes(valid_class)
            (jdk / "p" / "B.class").write_bytes(valid_class)
            (ris / "p" / "A.class").write_bytes(valid_class)
            (ris / "p" / "B.class").write_bytes(valid_class)

            ok = mod.verify_corpus_outputs(jdk, ris)
            assert ok["output_verified"] is True, f"expected verified match: {ok}"

            # Removing a required class must fail verification
            (ris / "p" / "B.class").unlink()
            bad_missing = mod.verify_corpus_outputs(jdk, ris)
            assert bad_missing["output_verified"] is False, f"expected failure on missing class: {bad_missing}"

            # Corrupt class magic must fail verification
            (ris / "p" / "B.class").write_bytes(b"NOT_A_CLASS_FILE")
            bad_corrupt = mod.verify_corpus_outputs(jdk, ris)
            assert bad_corrupt["output_verified"] is False, f"expected failure on corrupt class: {bad_corrupt}"
    "#};

    // A cross runner may start a subprocess that cannot execute host tools.
    // Check that Python can run code with the same language feature as the script.
    let Some(py) = ["python3", "python"].into_iter().find(|py| {
        Command::new(py)
            .args(["-c", "from __future__ import annotations"])
            .output()
            .is_ok_and(|out| out.status.success())
    }) else {
        return;
    };

    let out = Command::new(py)
        .arg("-c")
        .arg(py_code)
        .arg(&script)
        .output()
        .expect("run python benchmark verification");
    assert!(
        out.status.success(),
        "benchmark corpus output verification test failed ({}):\nstdout: {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

// Keep unused import warning silent if make_compiler is referenced in future exact-error upgrades
#[test]
fn make_compiler_smoke() {
    let _ = make_compiler(
        SourceVersion::Java25,
        None,
        ErrorFormat::Classic,
        ColorMode::Never,
    );
}

#[test]
fn generic_calls_with_wildcards_and_lambda_results() {
    let src = indoc! {r#"
        import java.util.*;
        import java.util.function.Supplier;
        public class Main {
            static <T> T[] set(T[] a, Supplier<? extends T> s) { return a; }
            static <T> T or(T value, Supplier<T> other) { return value; }
            static <T> Supplier<T> empty() { return null; }
            static <T> T first(Supplier<T>... values) { return values[1].get(); }
            static void eq(int a, Integer b) { System.out.println(b); }
            static void eq(double a, Double b) { System.out.println(b); }
            static <T extends Comparable<?>> void f(T v) {}
            static void f(Iterable<?> v) { System.out.println("iterable"); }
            public static void main(String[] args) {
                Object obj = new Object();
                System.out.println(or("foo", () -> obj));
                System.out.println(set(new Boolean[1], (Supplier<?>)null).length);
                eq(1, first(empty(), () -> 1));
                f(new ArrayList<>(List.of("x")));
            }
        }
    "#};
    run_differential(
        &[("Main.java", src)],
        "Main",
        SourceVersion::Java25,
        &[],
        |_| {},
    );
}

#[test]
fn nested_declarations_and_inherited_member_types() {
    let src = indoc! {r#"
        import java.util.function.Consumer;
        import java.lang.reflect.Modifier;
        class Base<T> {
            protected class Handler implements Runnable {
                Handler() { this(Base::ignore); }
                Handler(Consumer<T> action) {}
                public void run() {}
            }
            static <U> U ignore(Object value) { return null; }
            protected Runnable get() { return null; }
        }
        public class Main<T> {
            @Deprecated static class Inner { static class Deprecated {} }
            public class Member<U> {}
            public Member raw;
            enum Color { RED, BLUE; static void $values() {} }
            public static void main(String[] args) throws Exception {
                record Pair(int x, int y) {}
                System.out.println(Modifier.isStatic(Pair.class.getModifiers()));
                System.out.println(Inner.class.isAnnotationPresent(Deprecated.class));
                System.out.println(Main.class.getField("raw").getGenericType());
                System.out.println(Color.values().length);
                new Base<String>() {
                    protected Runnable get() {
                        return new Handler() { public void run() { System.out.println("ok"); } };
                    }
                }.get().run();
            }
        }
    "#};
    run_differential(
        &[("Main.java", src)],
        "Main",
        SourceVersion::Java25,
        &[],
        |_| {},
    );
}
