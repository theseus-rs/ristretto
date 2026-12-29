//! Final-polish semantic checker coverage tests targeting `sema/check.rs`,
//! `sema/const_eval.rs`, and `sema/inspections.rs`.

use crate::harness::{make_compiler, openjdk_25_home, shared_classpath};
use ristretto_compiler::{
    ColorMode, Compiler, CompilerOptions, Diagnostic, Error, ErrorFormat, SourceUnit,
    SourceVersion, TargetVersion, Workspace,
};

fn compile_ok(sources: &[(&str, &str)], version: SourceVersion) {
    let Some(compiler) = make_compiler(version, None, ErrorFormat::Classic, ColorMode::Never)
    else {
        return;
    };
    let units: Vec<SourceUnit> = sources
        .iter()
        .map(|(p, s)| SourceUnit::new(*p, *s))
        .collect();
    if let Err(err) = compiler.compile_sources(&units) {
        panic!("expected compilation to succeed, got:\n{err}");
    }
}

fn compile_err(sources: &[(&str, &str)], version: SourceVersion) -> Option<String> {
    let compiler = make_compiler(version, None, ErrorFormat::Annotated, ColorMode::Never)?;
    let units: Vec<SourceUnit> = sources
        .iter()
        .map(|(p, s)| SourceUnit::new(*p, *s))
        .collect();
    match compiler.compile_sources(&units) {
        Err(Error::CompilationFailed { rendered, .. }) => Some(rendered),
        Err(other) => panic!("unexpected non-compilation error: {other}"),
        Ok(_) => panic!("expected compilation to fail"),
    }
}

fn compile_with_lint(sources: &[(&str, &str)], lints: &[&str]) -> Option<Vec<Diagnostic>> {
    let jdk_home = openjdk_25_home()?;
    let cp = shared_classpath()?;
    let mut opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        error_format: ErrorFormat::Annotated,
        color_mode: ColorMode::Never,
        ..CompilerOptions::default()
    };
    for &cat in lints {
        opts.lint.enabled.push(cat.to_string());
    }
    let compiler = Compiler::with_classpath(opts, cp);
    let units: Vec<SourceUnit> = sources
        .iter()
        .map(|(p, s)| SourceUnit::new(*p, *s))
        .collect();
    let out = compiler
        .compile_sources(&units)
        .expect("lint compilation should succeed");
    Some(out.diagnostics)
}

#[test]
fn test_sema_lint_warnings_and_annotation_checks() {
    let lint_src = r#"
import java.util.List;
import java.util.Map;

class LintCheck {
    @Deprecated
    int oldField = 1;

    @SafeVarargs
    final void safe(List<String>... xs) {}

    void unsafeVarargs(List<String>... xs) {}

    void useDeprecatedAndRaw(List<? extends Map> rawBound) {
        int v = oldField;
        String s = (String) "redundant";
        int _ = v + s.length() + rawBound.size();
    }
}
"#;
    if let Some(diags) = compile_with_lint(
        &[("LintCheck.java", lint_src)],
        &["all", "cast", "unchecked", "deprecation", "rawtypes"],
    ) {
        let joined: String = diags
            .iter()
            .map(|d| d.message.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            joined.contains("heap pollution"),
            "expected heap pollution warning, got:\n{joined}"
        );
        assert!(
            joined.contains("deprecated"),
            "expected deprecation warning, got:\n{joined}"
        );
        assert!(
            joined.contains("redundant cast"),
            "expected cast warning, got:\n{joined}"
        );
    }

    // Static receiver parameter error
    let static_recv = "class BadRecv { static void f(BadRecv this) {} }";
    if let Some(err) = compile_err(&[("BadRecv.java", static_recv)], SourceVersion::Java25) {
        assert!(err.contains("receiver parameter"), "got:\n{err}");
    }

    // Self-referencing var initializer error
    let self_var = "class SelfVar { void f() { var x = x; } }";
    if let Some(err) = compile_err(&[("SelfVar.java", self_var)], SourceVersion::Java25) {
        assert!(
            err.contains("cannot use 'x' on variable with initializer"),
            "got:\n{err}"
        );
    }

    // Diamond in constructor reference error
    let diamond_mref = "
import java.util.ArrayList;
import java.util.Collection;
import java.util.List;
import java.util.function.Supplier;
class DiamondMref {
    Supplier<List<String>> s = ArrayList<>::new;
}
";
    if let Some(err) = compile_err(&[("DiamondMref.java", diamond_mref)], SourceVersion::Java25) {
        assert!(err.contains("<>"), "got:\n{err}");
    }

    // Ambiguous method reference error
    let ambig_mref = "
import java.util.function.Function;
class AmbigHost {
    static int f(AmbigHost a) { return 1; }
    int f() { return 2; }
    Function<AmbigHost, Integer> fn = AmbigHost::f;
}
";
    if let Some(err) = compile_err(&[("AmbigHost.java", ambig_mref)], SourceVersion::Java25) {
        assert!(err.contains("ambiguous"), "got:\n{err}");
    }

    // Invalid annotation element type & cyclic annotation & nested @SuppressWarnings annotation
    let bad_ann = "
@interface BadEl { Object val(); int[][] mat(); }
@interface CycA { CycB b(); }
@interface CycB { CycA a(); }
@SuppressWarnings(@Deprecated)
class BadAnnUse {}
";
    let _ = compile_err(&[("BadAnnUse.java", bad_ann)], SourceVersion::Java25);
}

#[test]
fn test_sema_switch_records_patterns_and_instanceof() {
    // Nested record matrix exhaustiveness where one arm covers the inner record with type pattern
    let nested_rec_src = r#"
sealed interface Bit permits Zero, One {}
final class Zero implements Bit {}
final class One implements Bit {}
record Inner(Bit b) {}
record Outer(Inner i, Bit b) {}

class RecordMatrix {
    int eval(Outer o) {
        return switch (o) {
            case Outer(Inner(Zero z), Zero z2) -> 1;
            case Outer(Inner all, One o2) -> 2;
            case Outer(Inner(One o1), Zero z2) -> 3;
        };
    }

    int switchStmtsCompletion(int k) {
        switch (k) {
            case 1 -> System.out.println("one");
            case 2 -> throw new RuntimeException();
            default -> { int x = 1; int _ = x; }
        }
        return k;
    }

    record Box<T>(T val) {}
    class OuterG<A> {
        class InnerG<B> {}
    }

    <T extends Number> boolean checkedInstanceof(T t, Object o, OuterG<String>.InnerG<Integer> og) {
        boolean a = t instanceof Integer;
        boolean b = o instanceof Box<?>;
        boolean c = og instanceof OuterG<String>.InnerG<Integer>;
        boolean d = o instanceof String[];
        Box<String[]> bs = new Box<>(new String[0]);
        boolean e = bs instanceof Box<String[]>;
        return a && b && c && d && e;
    }
}
"#;
    compile_ok(
        &[("RecordMatrix.java", nested_rec_src)],
        SourceVersion::Java25,
    );

    // Non-exhaustive colon switch on enum, nested sealed subtype, wrong record pattern arity,
    // unknown selector type, and primitive boolean switch error
    let err_switches = "
enum Color { RED, GREEN, BLUE }
class SwErrors {
    sealed interface S permits A, B {}
    final class A implements S {}
    final class B implements S {}
    record Pair(int a, int b) {}

    int colonEnum(Color c) {
        return switch (c) {
            case RED: yield 1;
        };
    }

    int sealedNested(S s) {
        return switch (s) {
            case A a -> 1;
        };
    }

    int wrongArity(Object o) {
        return switch (o) {
            case Pair(int a) -> a;
            default -> 0;
        };
    }

    int unknownSel() {
        return switch (doesNotExist) {
            case String s -> 1;
        };
    }

    int boolSwitch(boolean b) {
        return switch (b) {
            case false -> 0;
        };
    }
}
";
    let _ = compile_err(&[("SwErrors.java", err_switches)], SourceVersion::Java25);
}

#[test]
fn test_sema_overloads_poly_inference_diamond_and_mrefs() {
    let src = r#"
import java.io.Serializable;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.VarHandle;
import java.util.ArrayList;
import java.util.Collection;
import java.util.List;
import java.util.function.Consumer;
import java.util.function.Function;
import java.util.function.Supplier;

interface I1 { Object get(); }
interface I2 { String get(); }
interface I3 extends I1, I2 {}

interface IA { Object m(); }
abstract class CA { public String m() { return ""; } }
class SubCA extends CA implements IA {}

class Dep<T, U extends List<T>> {
    <T> Dep(T first, U second) {}
    Dep(T only, U second, int tag) {}
}

class Box<T> {
    T v;
    Box(T v) { this.v = v; }
    <U> Box(T v, U u) { this.v = v; }
}

class OuterGen<T> {
    class Inner {
        T get() { return null; }
    }
    static <X> void acceptInner(OuterGen<X>.Inner in, Function<X, String> fn) {}
}

interface WildVar {
    void apply(List<?> a, int x, int y);
}

interface VarLam {
    int apply(String... xs);
}

interface StrToStr { String apply(String s); }
interface StrToObj { Object apply(String s); }

class BaseExact {
    String exactMethod(String s) { return s; }
    <Z> int genericMethod(Z z) { return 0; }
    int varargsMethod(String... xs) { return xs.length; }
}

class OverloadDeep extends BaseExact {
    // Inherited abstract return covariance + concrete vs abstract
    String testInheritedSpecificity(I3 i3, SubCA sub) {
        String a = i3.get();
        String b = sub.m();
        return a + b;
    }

    // VarHandle signature-polymorphic void and boolean return types
    void testVarHandle(VarHandle vh, Object owner) {
        vh.set(owner, 1);
        boolean ok = vh.compareAndSet(owner, 1, 2);
        if (ok) {}
    }

    // Varargs generic method with lambdas in phase 2
    @SafeVarargs
    static <T> T applyAll(T init, Function<T, T>... fns) {
        T cur = init;
        for (Function<T, T> fn : fns) {
            cur = fn.apply(cur);
        }
        return cur;
    }

    // Ternary poly compatibility across overloads
    static void pick(String s) {}
    static void pick(Integer i) {}
    static void pick(Supplier<String> s) {}
    static void pick(Runnable r) {}

    // Lambda void vs value return filtering
    static void runOrSupply(Runnable r) {}
    static void runOrSupply(Supplier<String> s) {}
    static void doNothing() {}

    // Method reference exact signature & wildcard capture
    static <T> void takeOne(List<T> list) {}
    static <T> void takeVar(List<T> list, int... rest) {}

    static void exactOverload(StrToStr f) {}
    static void exactOverload(StrToObj f) {}

    // Wildcard specificity (distinct erasures)
    static int spec(Collection<? extends Number> a) { return 1; }
    static int spec(List<Integer> a) { return 2; }
    static int spec(Iterable<?> a) { return 3; }

    // TypeVar += String
    <T> T appendStr(T x) {
        x += "suffix";
        return x;
    }

    static <X> int acceptFn(Function<X, String> f, X x) { return f.apply(x).length(); }
    static <T extends BaseExact> int mapTv(T item) {
        return acceptFn(T::toString, item);
    }

    void runAll(boolean flag, List<Integer> ints) {
        String res = applyAll("a", s -> s + "1", s -> s + "2");
        pick(flag ? "hello" : "world");
        pick(flag ? () -> "a" : () -> "b");
        pick(flag ? (Supplier<String>) () -> "x" : () -> "y");
        runOrSupply(() -> doNothing());
        runOrSupply(() -> "value");

        // Ternary boolean vs int and poly else vs concrete then
        Object mixed = flag ? true : 1;
        List<String> ls = flag ? List.of("a") : List.of();

        // Method references with wildcard capture (single & varargs)
        Consumer<List<?>> c1 = OverloadDeep::takeOne;
        WildVar wv = OverloadDeep::takeVar;
        c1.accept(ints);
        wv.apply(ints, 1, 2);

        // Exact method reference disambiguation (`StrToStr` more specific than `StrToObj`)
        exactOverload(this::exactMethod);
        exactOverload(String::trim);
        int _ = mapTv(new BaseExact());

        // Intersection cast with explicit lambda target & varargs explicit lambda
        Object inter = (Serializable & Function<String, Integer>) (String s) -> s.length();
        VarLam vl = (String... xs) -> xs.length;
        int _ = vl.apply("a", "b") + res.length() + mixed.hashCode() + ls.size() + inter.hashCode();

        // Diamond with dependent class type param bounds & colliding ctor type param & cast fallback
        List<String> sl = new ArrayList<>();
        Dep<String, List<String>> d1 = new Dep<>(123, sl);
        Dep<String, List<String>> d2 = new Dep<>("k", sl, 1);
        Object castBox = (Object) new Box<>("hi");
        Box<String> twoArg = new Box<>("a", 1);
        Object rawCast = (Serializable) (Object) new Box<>("z");
        int _ = d1.hashCode() + d2.hashCode() + castBox.hashCode() + twoArg.hashCode() + rawCast.hashCode();

        // Wildcard specificity
        int _ = spec(ints);

        // Generic outer.inner with lambda
        OuterGen<String>.Inner in = new OuterGen<String>().new Inner();
        OuterGen.acceptInner(in, x -> x.trim());

        // Local class array, raw, and intersection cast
        class LocalBox<E> {}
        LocalBox[] rawArr = new LocalBox[1];
        LocalBox<String>[] arr = null;
        Object o = rawArr;
        if (o instanceof LocalBox) {}
        Object _ = (LocalBox & Serializable) null;
        int _ = rawArr.length + (arr == null ? 0 : arr.length);
    }
}
"#;
    compile_ok(&[("OverloadDeep.java", src)], SourceVersion::Java25);
}

#[test]
fn test_sema_error_recovery_overload_diagnostics_and_const_eval() {
    // 1. Parser recovery `<error>` method call & ident, single-static import method suggestion,
    // failed generic varargs overload explanation, and speculative rollback with unresolved type/ident
    let err_src = r#"
import static java.lang.Math.max;

class OverloadDiagErr {
    static final int SFIN;
    static {
        OverloadDiagErr.SFIN = 42;
    }
    interface A { int apply(String s); }
    interface B { int apply(int x); }
    static <Z> int genM(Z z) { return 0; }
    static int varM(String... xs) { return xs.length; }
    static void ambigFn(A a) {}
    static void ambigFn(B b) {}

    static <T> void gv(int a, T... rest) {}
    static void gv(String a, String b) {}

    static void polyPick(java.util.function.Function<String, Integer> f) {}
    static void polyPick(java.util.function.Function<Integer, String> f) {}

    void broken(Object o) {
        int m = maxx(1, 2);
        ambigFn(OverloadDiagErr::genM);
        ambigFn(OverloadDiagErr::varM);
        gv("bad", 1, 2);
        gv(unknownVar, 1, 2);
        polyPick(x -> { UnknownType y = null; @UnknownAnn int z = unknownId; return z; });
        o.(1);
        int x = 1 + ;
    }
}
"#;
    let _ = compile_err(&[("OverloadDiagErr.java", err_src)], SourceVersion::Java25);

    // 2. const_eval edge cases: invalid primitive->boolean casts, negative int/long overflow,
    // uppercase hex float, non-constant ternary conditions, float arithmetic, scientific double
    let const_ok = r#"
class ConstEvalOk {
    static final float HF1 = 0X1.0p0f;
    static final double HD1 = 0X0.0p0;
    static final float FSUM = 1.5f + 2.25f;
    static final String SCI = "" + 10000000.0 + 0.0001;
    static final int LSHIFT = (int) (1L >>> 2);
    static final int ISHIFT = 16 >>> 2;
    int nonConst(boolean flag, int v) {
        int a = flag ? 1 : v;
        int b = true ? v : 1;
        int c = true ? 1 : (1 / 0);
        return a + b + c;
    }
}
"#;
    compile_ok(&[("ConstEvalOk.java", const_ok)], SourceVersion::Java25);

    let const_err = "
class ConstEvalErr {
    static final boolean B1 = (boolean) 1.0f;
    static final boolean B2 = (boolean) 1.0;
    static final boolean B3 = (boolean) 1;
    static final int I1 = -2147483649;
    static final long L1 = -9223372036854775809L;
    static final long L2 = 999999999999999999999999L;
    static final int BAD_COND = 1 ? 2 : 3;
}
";
    let _ = compile_err(&[("ConstEvalErr.java", const_err)], SourceVersion::Java25);
}

#[test]
fn test_sema_inspections_and_workspace_local_type_uses() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let Some(cp) = shared_classpath() else {
        return;
    };
    let mut opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        error_format: ErrorFormat::Annotated,
        color_mode: ColorMode::Never,
        ..CompilerOptions::default()
    };
    for cat in ["unused", "null", "constant-condition", "resource-leak"] {
        opts.lint.enabled.push(cat.to_string());
    }
    let src = r#"
import java.io.ByteArrayInputStream;
import java.io.InputStream;

@interface NotNull {}

class InspectHost {
    String field;

    class Inner {
        Inner(int x) {}
    }

    class SubInner extends Inner {
        SubInner(InspectHost host) {
            host.super(1);
        }
    }

    int inspectAll(@NotNull String nonNullParam, String maybeNull, Object obj) throws Exception {
        class LocalType {
            int val() { return 1; }
        }
        LocalType lt = new LocalType();

        assert maybeNull != null : "must not be null";
        int a = maybeNull.length();

        String s = null;
        if (s != null) {
            a += s.length();
        }
        s = "now_non_null";
        a += s.length();

        String loopVar = maybeNull;
        while (loopVar != null) {
            a += loopVar.length();
            loopVar = null;
        }
        for (int i = 0; loopVar != null; i++) {
            a += i;
        }

        if (obj instanceof String str) {
            a += str.length();
        }
        if (obj instanceof Object) {
            a += 1;
        }

        InspectHost h = new InspectHost();
        if (h.field == null) {
            h.field = "set";
        }
        if (h.field != null) {
            a += h.field.length();
        }

        InputStream leaked = new ByteArrayInputStream(new byte[1]);
        a += leaked.read();

        return a + nonNullParam.length() + lt.val();
    }
}
"#;
    let mut ws = Workspace::with_classpath(opts, cp);
    ws.set_file("InspectHost.java", src);
    let analysis = ws.analysis();
    assert!(
        !analysis.all_diagnostics().is_empty(),
        "expected inspection diagnostics"
    );
}
