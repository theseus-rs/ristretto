//! Targeted final coverage sprint tests pushing overall coverage past 96.01% by exercising
//! high-value uncovered blocks across `sema/check.rs`, `codegen/emit_body.rs`, `sema/enter.rs`,
//! `classpath/index.rs`, `codegen/emit_class.rs`, `sema/env.rs`, `sema/flow.rs`,
//! `sema/hierarchy_check.rs`, `sema/pipeline.rs`, `types/hierarchy.rs`, `workspace.rs`,
//! `driver.rs`, and `parser/engine.rs`.

use crate::harness::{make_compiler, openjdk_25_home, shared_classpath};
use ristretto_classfile::ClassFile;
use ristretto_classfile::attributes::Attribute;
use ristretto_compiler::lexer;
use ristretto_compiler::parser;
use ristretto_compiler::{
    ClassPathIndex, ColorMode, Compiler, CompilerOptions, DebugInfo, Diagnostic, DiagnosticBag,
    Error, ErrorFormat, FileId, NativeFileSystem, ProcMode, SourceFile, SourceUnit, SourceVersion,
    TargetVersion, TextRange, Workspace, render_diagnostics,
};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;
use tempfile::tempdir;
use zip::ZipWriter;
use zip::write::{FullFileOptions, SimpleFileOptions};

fn compile_ok(sources: &[(&str, &str)], version: SourceVersion) -> Option<Vec<(String, Vec<u8>)>> {
    let compiler = make_compiler(version, None, ErrorFormat::Classic, ColorMode::Never)?;
    let units: Vec<SourceUnit> = sources
        .iter()
        .map(|(p, s)| SourceUnit::new(*p, *s))
        .collect();
    match compiler.compile_sources(&units) {
        Ok(out) => Some(out.classes.into_iter().collect()),
        Err(err) => panic!("expected compilation to succeed, got:\n{err}"),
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
        debug_info: DebugInfo::all(),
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

fn write_zip(path: &Path, entries: &[(&str, &[u8])]) -> io::Result<()> {
    let file = File::create(path)?;
    let mut writer = ZipWriter::new(file);
    let options = SimpleFileOptions::default();
    for (name, bytes) in entries {
        writer
            .start_file(*name, options)
            .map_err(io::Error::other)?;
        writer.write_all(bytes)?;
    }
    writer.finish().map_err(io::Error::other)?;
    Ok(())
}

fn strip_inner_classes_attr(bytes: &[u8]) -> Vec<u8> {
    let mut cf = ClassFile::from_bytes(bytes).expect("parse classfile");
    cf.attributes
        .retain(|attr| !matches!(attr, Attribute::InnerClasses { .. }));
    let mut out = Vec::new();
    cf.to_bytes(&mut out).expect("serialize classfile");
    out
}

#[test]
fn test_96pct_sema_check_errors_lints_and_suppressed_suggestions() {
    // 1. Self-referential `var` captured inside anonymous class in its own initializer (check.rs:7206-7218)
    let self_ref_var = "
class SelfRefVar {
    void m() {
        var x = new Object() {
            Object self() { return x; }
        };
    }
}
";
    if let Some(rendered) = compile_err(&[("SelfRefVar.java", self_ref_var)], SourceVersion::Java25)
    {
        assert!(
            rendered.contains("cannot infer type for local variable x"),
            "got:\n{rendered}"
        );
    }

    // 2. Diamond in constructor reference (parser error + Workspace sema check.rs:12116-12126)
    let diamond_mref = "
import java.util.ArrayList;
import java.util.List;
import java.util.function.Supplier;
class DiamondMref {
    void m() {
        Supplier<List<String>> s = ArrayList<>::new;
    }
}
";
    if let Some(rendered) =
        compile_err(&[("DiamondMref.java", diamond_mref)], SourceVersion::Java25)
    {
        assert!(
            rendered.contains("<>") || rendered.contains("type argument expected"),
            "got:\n{rendered}"
        );
    }

    // 3. Receiver parameter in static method (parser error + Workspace sema check.rs:3142-3149)
    let static_recv = "
class StaticRecv {
    static void m(StaticRecv this) {}
}
";
    if let Some(rendered) = compile_err(&[("StaticRecv.java", static_recv)], SourceVersion::Java25)
    {
        assert!(
            rendered.contains("receiver parameter") || rendered.contains("cannot be referenced"),
            "got:\n{rendered}"
        );
    }

    // 4. Enclosing class `@Deprecated` field read from inner class + parameterized varargs constructor (check.rs:2183-2189, 7265-7273)
    let lint_src = "
import java.util.List;
class OuterDepLint {
    @Deprecated
    int oldOuterField = 42;

    OuterDepLint(List<String>... items) {
        if (items.length == 0) {
            oldOuterField = 1;
        }
    }

    class InnerReader {
        int readOuter() {
            return oldOuterField;
        }
    }
}
";
    if let Some(diags) = compile_with_lint(
        &[("OuterDepLint.java", lint_src)],
        &["all", "deprecation", "unchecked"],
    ) {
        let joined: String = diags
            .iter()
            .map(|d| d.message.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            joined.contains("oldOuterField") && joined.contains("deprecated"),
            "expected enclosing field deprecation warning, got:\n{joined}"
        );
        assert!(
            joined.contains("heap pollution"),
            "expected constructor varargs heap pollution warning, got:\n{joined}"
        );
    }

    // 5. Java 1.4 ternary with boolean vs int (check.rs:6729-6732)
    let java14_ternary = "
class J14Ternary {
    void m(boolean c) {
        int x = c ? true : 1;
    }
}
";
    if let Some(rendered) = compile_err(
        &[("J14Ternary.java", java14_ternary)],
        SourceVersion::Java1_4,
    ) {
        assert_ne!(rendered, "");
    }

    // 6. Speculative overload checking with `suppress_suggestions > 0`:
    //    `new UnknownType()`, `unknownQual.new Inner()`, `new @UnknownAnn Object()`
    //    (check.rs:972-977, 3284-3289, 7454-7459)
    let suppressed_overload = "
class SpecOverload {
    void f(Object o) {}
    void f(String s) {}
    void f(int i) {}

    void test() {
        f(new UnknownCtorType());
        f(unknownQualVar.new UnknownInner());
        f(new @UnknownTypeAnno Object());
    }
}
";
    if let Some(rendered) = compile_err(
        &[("SpecOverload.java", suppressed_overload)],
        SourceVersion::Java25,
    ) {
        assert!(
            rendered.contains("cannot resolve") || rendered.contains("cannot find symbol"),
            "got:\n{rendered}"
        );
    }

    // 7. Generic varargs method mismatch exercising varargs formal inference in diagnostics (check.rs:14023-14031)
    let varargs_err = r#"
class GenericVarargsErr {
    static <T extends Number> void take(T... xs) {}
    static <T extends Number> void take2(int a, T... xs) {}

    void bad() {
        take("a", "b");
        take(new String[] { "a" });
        take2(1, "x", "y");
        take2(1, new String[] { "x" });
    }
}
"#;
    if let Some(rendered) = compile_err(
        &[("GenericVarargsErr.java", varargs_err)],
        SourceVersion::Java25,
    ) {
        assert_ne!(rendered, "");
    }

    // 8. Workspace semantic recovery on syntax error `<error>` method call name (check.rs:7859-7865)
    //    and `ArrayList<>::new` constructor reference diamond (check.rs:12116-12126)
    if let (Some(jdk_home), Some(cp)) = (openjdk_25_home(), shared_classpath()) {
        let opts = CompilerOptions {
            java_home: Some(jdk_home.clone()),
            source_version: SourceVersion::Java25,
            target_version: TargetVersion(SourceVersion::Java25),
            ..CompilerOptions::default()
        };
        let mut ws = Workspace::with_classpath(opts, cp);
        ws.set_file(
            "ErrCall.java",
            "class ErrCall { void f(Object o) { o.(1, 2); } }",
        );
        ws.set_file("DiamondMref.java", diamond_mref);
        ws.set_file("StaticRecv.java", static_recv);
        let analysis = ws.analysis();
        assert_ne!(analysis.all_diagnostics(), []);
    }
}

#[test]
fn test_96pct_sema_check_generics_overloads_diamond_and_patterns() {
    // 1. All-abstract maximally specific methods tie-breaking (check.rs:15634-15645)
    let all_abstract = r#"
import java.util.List;
interface AbsA { CharSequence pick(String s); }
interface AbsB { String pick(String s); }
interface AbsC extends AbsA, AbsB {}

interface AbsRaw1 { List<String> rawPick(); }
interface AbsRaw2 { List rawPick(); }

class AbsWinner {
    static <T extends AbsA & AbsB> String useInter(T t) {
        return t.pick("x");
    }
    static String useSub(AbsC c) {
        return c.pick("y");
    }
    static <T extends AbsRaw1 & AbsRaw2> Object useRaw(T t) {
        return t.rawPick();
    }
}
"#;
    let _ = compile_ok(&[("AbsWinner.java", all_abstract)], SourceVersion::Java25);

    // 2. Diamond constructor inside explicit cast retrying with expected=None (check.rs:11472-11479)
    //    plus generic inner class diamond (check.rs:11426-11430, 15745-15752)
    //    plus poly ternary with concrete then-branch and poly else-branch (check.rs:6811-6816)
    let diamond_and_poly = r#"
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.function.Function;

class DiamondAndPoly<A> {
    static class Box<T> {
        T val;
        Box(T val) { this.val = val; }
    }
    class Inner<U> {
        A a;
        U u;
        Inner(U u) { this.u = u; }
        <V> Inner(U u, V v) { this.u = u; }
    }

    @SuppressWarnings("unchecked")
    void test(boolean flag, List<String> concrete) {
        // Explicit cast forces diamond retry without expected type when cast target conflicts with arg
        Object c1 = (Box<Object>) (Object) new Box<>("hi");
        Box<Integer> c2 = (Box<Integer>) (Box<?>) new Box<>("hi");
        List<String> polyTern = flag ? concrete : Collections.emptyList();
        Inner<Integer> in1 = this.new Inner<>(1);
        Inner<Integer> in2 = this.new Inner<>(1, "extra");
        if (c1 == null && c2 == null && polyTern == null && in1 == null && in2 == null) {}
    }

    // Wildcard overload specificity (check.rs:15814-15832) & lower-bounded type_has_owner_var (16093-16095)
    static int spec(java.util.Collection<?> xs) { return 1; }
    static int spec(List<? extends Number> xs) { return 2; }
    static int spec2(java.util.Collection<? super Integer> xs) { return 3; }
    static int spec2(List<? super Number> xs) { return 4; }
    static <T> T polyWrap(T a, Function<T, T> fn) { return fn.apply(a); }
    static <T> void varargsPoly(T... xs) {}

    void testOverloads(List<Integer> ints, List<Number> nums, List<Object> objs) {
        int r1 = spec(ints);
        int r2 = spec(objs);
        int r3 = spec2(objs);
        int r4 = spec2(nums);
        String s = polyWrap("ok", x -> x.toUpperCase());
        varargsPoly("a", "b", "c");
        varargsPoly(new String[] { "a" });
        if (r1 + r2 + r3 + r4 == 0 && s.isEmpty()) {}
    }

    // Nested generic pattern arguments with array element unwrapping (check.rs:15868-15890)
    static class OuterGen<X> {
        class InnerGen<Y> {}
    }
    static boolean patCheck(Object o, OuterGen<String>.InnerGen<Integer[]> typed) {
        boolean a = typed instanceof OuterGen<String>.InnerGen<Integer[]>;
        boolean b = o instanceof OuterGen<?>.InnerGen<?>;
        return a && b;
    }

    // Generic class with forward/recursive type var bounds and instanceof (check.rs:14981-14989, 15933-15940)
    static class RecBound<A extends B, B extends Number & Comparable<B>> {
        boolean check(A val, B bval) {
            return (val instanceof Integer) || (bval instanceof Integer);
        }
    }

    // Generic varargs with poly/lambda args & unconstrained outer/inner type vars
    // (check.rs:9008-9011, 9142-9147, 15147-15156)
    @SafeVarargs
    static <T> void varargsLambda(Function<T, T>... fns) {}
    static <X, Y> void takeOuterInner(OuterGen<X>.InnerGen<Y> x, Function<Y, Y> fn) {}
    void testVarargsAndOuterInner(OuterGen<String>.InnerGen<Integer> oi) {
        varargsLambda(x -> x, y -> y);
        takeOuterInner(oi, n -> n + 1);
    }
}
"#;
    let _ = compile_ok(
        &[("DiamondAndPoly.java", diamond_and_poly)],
        SourceVersion::Java25,
    );

    // 3. Explicit cast directly wrapping incompatible diamond constructor (check.rs:11472-11479)
    let cast_diamond_retry = r#"
class CastDiamondRetry {
    static class Holder<T> {
        T x;
        Holder(T x) { this.x = x; }
    }
    void m() {
        Holder<Integer> h = (Holder<Integer>) new Holder<>("abc");
        if (h == null) {}
    }
}
"#;
    let _ = compile_err(
        &[("CastDiamondRetry.java", cast_diamond_retry)],
        SourceVersion::Java25,
    );

    // 4. Poly lambda/call rollback during overload resolution & lambda vs Object/TypeVar (check.rs:9793-9799, 9823-9827, 11008-11010)
    let poly_rollback = r#"
import java.util.List;
import java.util.function.Function;
class PolyRollback {
    static <T, R> R apply(List<T> items, Function<T, R> f) {
        return f.apply(items.get(0));
    }
    static void over(Object o) {}
    static void over(Runnable r) {}
    static <T> void overTv(T x, int a) {}
    static void overTv(String s, String b) {}

    static <X> void test(List<String> xs) {
        String s = apply(xs, a -> a.trim());
        over(() -> {});
        overTv("hi", 1);
        if (s.isEmpty()) {}
    }
}
"#;
    let _ = compile_ok(
        &[("PolyRollback.java", poly_rollback)],
        SourceVersion::Java25,
    );
}

#[test]
fn test_96pct_codegen_emit_body_switches_patterns_captures_and_java6() {
    // 1. Sequential pattern switch on String (emit_body.rs:1935-1943), primitive pattern switches
    //    (emit_body.rs:1963-1969, 3089-3095), primitive instanceof named & unnamed (3005-3011),
    //    exhaustive boolean & enum switch expressions (2072-2075, 2092-2094, 2255-2259, 2315-2317),
    //    record deconstruction with unnamed typed pattern (3257-3259), dead `for` loop with local class (979-984),
    //    annotated pattern binding survival vs non-survival (890-894), unboxing from Object/generic + boxing cast (6433-6436, 6586-6588),
    //    early-ctor local captures (6860-6867), qualified anonymous inner class (sema/pipeline.rs:417-424).
    let body_src = r#"
import java.lang.annotation.ElementType;
import java.lang.annotation.Target;

@Target(ElementType.TYPE_USE)
@interface TU {}

class EmitBodyTargets {
    enum Color { RED, GREEN, BLUE }
    record Box(Object content) {}

    static int switchStringPattern(String s) {
        return switch (s) {
            case "alpha" -> 1;
            case "beta" -> 2;
            case String other when other.length() > 3 -> other.length();
            default -> 0;
        };
    }

    static int switchEnumExhaustive(Color c) {
        int a = switch (c) {
            case RED -> 1;
            case GREEN -> 2;
            case BLUE -> 3;
        };
        int b = switch (c) {
            case null -> 0;
            case RED -> 10;
            case GREEN -> 20;
            case BLUE -> 30;
        };
        return a + b;
    }

    static int recordUnnamedPattern(Box box) {
        int acc = 0;
        if (box instanceof Box(String _)) {
            acc += 2;
        }
        return acc;
    }

    static void deadForAndAnnotatedSurvive(Object a, Object b) {
        int _ = 99;
        if (!(a instanceof @TU String s) || (b instanceof @TU Integer ignored)) {
            return;
        }
        int len = s.length();
        if (len < 0) {
            return;
        }
    }

    static <T extends Integer> int boxingAndUnboxing(T genVal, java.util.List<Integer> list) {
        Object boxedInt = (Object) 42;
        Number boxedDbl = (Number) 3.5;
        int u1 = (Integer) boxedInt;
        int u2 = genVal;
        int u3 = list.get(0);
        return u1 + u2 + u3 + boxedDbl.intValue();
    }

    static class Parent {
        final int v;
        Parent(int v) { this.v = v; }
    }

    class MemberInner {
        int tag;
        MemberInner(int tag) { this.tag = tag; }
    }

    int earlyCaptureAndQualifiedAnon(int seed) {
        final int cap = seed + 1;
        class LocalSub extends Parent {
            final int extra;
            LocalSub() {
                this(cap);
            }
            LocalSub(int a) {
                super(a + cap);
                this.extra = cap;
            }
        }
        class LocalExtInner extends MemberInner {
            LocalExtInner() { super(cap); }
            int readCap() { return tag + cap; }
        }
        MemberInner anon = this.new MemberInner(cap) {
            int bump() { return tag + cap; }
        };
        return new LocalSub().extra + new LocalExtInner().readCap() + anon.tag;
    }
}
"#;
    // Compile with enable_preview + DebugInfo::all() to hit primitive patterns/switches & unnamed local LVT
    if let (Some(jdk_home), Some(cp)) = (openjdk_25_home(), shared_classpath()) {
        let opts = CompilerOptions {
            java_home: Some(jdk_home.clone()),
            source_version: SourceVersion::Java25,
            target_version: TargetVersion(SourceVersion::Java25),
            enable_preview: true,
            debug_info: DebugInfo::all(),
            error_format: ErrorFormat::Annotated,
            color_mode: ColorMode::Never,
            ..CompilerOptions::default()
        };
        let compiler = Compiler::with_classpath(opts, cp);
        let out = compiler
            .compile_sources(&[SourceUnit::new("EmitBodyTargets.java", body_src)])
            .expect("preview emit_body fixture should compile");
        assert!(out.classes.contains_key("EmitBodyTargets"));
    }

    // 2. TargetVersion::Java6 null-check emitter using Object.getClass() instead of Objects.requireNonNull
    //    (emit_body.rs:3415-3417, 3435-3438)
    let java6_src = "
class Java6NullCheck {
    enum E { A, B }
    class Inner {
        int v;
        Inner(int v) { this.v = v; }
    }
    int test(E e, Java6NullCheck other) {
        Inner i = other.new Inner(7);
        switch (e) {
            case A: return i.v + 1;
            case B: return i.v + 2;
            default: return 0;
        }
    }
}
";
    if let (Some(jdk_home), Some(cp)) = (openjdk_25_home(), shared_classpath()) {
        let opts = CompilerOptions {
            java_home: Some(jdk_home.clone()),
            source_version: SourceVersion::Java6,
            target_version: TargetVersion(SourceVersion::Java6),
            error_format: ErrorFormat::Classic,
            color_mode: ColorMode::Never,
            ..CompilerOptions::default()
        };
        let compiler = Compiler::with_classpath(opts, cp);
        let out = compiler
            .compile_sources(&[SourceUnit::new("Java6NullCheck.java", java6_src)])
            .expect("Java 6 target should compile");
        assert!(out.classes.contains_key("Java6NullCheck"));
    }

    // 3. TargetVersion::Java8 pre-NestHost private unbound method reference (codegen/private_access.rs:134-137)
    let java8_mref_src = r#"
import java.util.function.Function;
class Java8PrivMref {
    private int secret(String s) { return s.length(); }
    private int secretNoArg() { return 42; }
    class Inner {
        int call(Java8PrivMref outer) {
            Function<Java8PrivMref, Integer> f = Java8PrivMref::secretNoArg;
            return f.apply(outer) + outer.secret("x");
        }
    }
}
"#;
    if let (Some(jdk_home), Some(cp)) = (openjdk_25_home(), shared_classpath()) {
        let opts = CompilerOptions {
            java_home: Some(jdk_home.clone()),
            source_version: SourceVersion::Java8,
            target_version: TargetVersion(SourceVersion::Java8),
            error_format: ErrorFormat::Classic,
            color_mode: ColorMode::Never,
            ..CompilerOptions::default()
        };
        let compiler = Compiler::with_classpath(opts, cp);
        let out = compiler
            .compile_sources(&[SourceUnit::new("Java8PrivMref.java", java8_mref_src)])
            .expect("Java 8 private unbound method ref should compile");
        assert!(out.classes.contains_key("Java8PrivMref"));
    }
}

#[test]
fn test_96pct_codegen_emit_class_assert_scan_primitive_ann_and_cp() {
    // 1. Assert scanner traversing ForInit::Exprs, try-finally, labeled stmt, explicit super/qualified super
    //    BEFORE encountering any `assert` so nothing short-circuits early (emit_class.rs:3145-3148, 3177-3186)
    // 2. Annotation with primitive & void `Class<?>` literals (emit_class.rs:5250-5259)
    // 3. String literal reusing existing UTF-8 constant pool entry (codegen/cp.rs:286-289)
    let src = r#"
import java.lang.annotation.Retention;
import java.lang.annotation.RetentionPolicy;

@Retention(RetentionPolicy.RUNTIME)
@interface PrimClassAnn {
    Class<?> value();
    Class<?> other() default void.class;
}

@PrimClassAnn(value = int.class, other = void.class)
class AssertScanAndAnns {
    static class Base {
        Base(int x) {}
    }

    class InnerBase {
        InnerBase(int x) {}
    }

    static class SubOfBase extends Base {
        SubOfBase(int x) {
            super(x);
            int i;
            for (i = 0; i < 1; i++) {}
            try {
                i++;
            } finally {
                assert i > 0;
            }
        }
    }

    static class SubOfInner extends InnerBase {
        SubOfInner(AssertScanAndAnns outer, int x) {
            outer.super(x);
            lbl:
            assert x >= 0;
        }
    }

    @PrimClassAnn(value = double.class, other = boolean.class)
    String reuseUtf8Name() {
        // Reuses UTF-8 entry of method name "reuseUtf8Name" as a String constant
        return "reuseUtf8Name";
    }
}
"#;
    let classes = compile_ok(&[("AssertScanAndAnns.java", src)], SourceVersion::Java25);
    if let Some(classes) = classes {
        assert!(classes.iter().any(|(n, _)| n == "AssertScanAndAnns"));
    }
}

#[test]
fn test_96pct_sema_enter_pending_local_nested_and_binary_nested() {
    // 1. Pending local class nested path resolution: direct nested, super-class nested, super-interface nested
    //    (enter.rs:3223-3254 — 27 contiguous lines!)
    let pending_ok = "
class PendingNestedOk {
    interface IfaceWithNested {
        class IfaceInner {}
    }
    static class SuperWithNested {
        static class SuperInner {}
    }

    void method() {
        class LocalRoot extends SuperWithNested implements IfaceWithNested {
            class DirectInner {}
            class ExtDirect extends LocalRoot.DirectInner {}
            class ExtSuper extends LocalRoot.SuperInner {}
            class ExtIface extends LocalRoot.IfaceInner {}
        }
        class LocalChild extends LocalRoot {
            class ExtChildDirect extends LocalChild.DirectInner {}
            class ExtChildSuper extends LocalChild.SuperInner {}
            class ExtChildIface extends LocalChild.IfaceInner {}
        }
        new LocalChild();
    }
}
";
    let _ = compile_ok(
        &[("PendingNestedOk.java", pending_ok)],
        SourceVersion::Java25,
    );

    // 2. Pending local class nested path NOT found (enter.rs:3254) + ambiguous nested type via local class (enter.rs:3423-3438 — 16 lines!)
    let pending_err = "
class PendingNestedErr {
    interface IA { class Shared {} }
    interface IB { class Shared {} }

    void m() {
        class LocalNoSuch {
            class Bad extends LocalNoSuch.DoesNotExist {}
        }
        class LocalAmb implements IA, IB {
            void use(LocalAmb.Shared dup) {}
        }
        class LocalSubAmb extends LocalAmb {
            class BadSub extends LocalSubAmb.Shared {}
        }
    }
}
";
    if let Some(rendered) = compile_err(
        &[("PendingNestedErr.java", pending_err)],
        SourceVersion::Java25,
    ) {
        assert_ne!(rendered, "");
    }

    // 3. Synthetic binary `.class` files stripped of `InnerClasses` attribute on classpath!
    //    Exercises `enter.rs:5193-5196, 5203, 5213, 5282-5290, 5348`!
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let Some(fixture_classes) = compile_ok(
        &[
            (
                "binpkg/BinIface.java",
                "package binpkg; public interface BinIface { class Sub {} }",
            ),
            (
                "binpkg/BinIface2.java",
                "package binpkg; public interface BinIface2 { class Sub {} }",
            ),
            (
                "binpkg/BinBase.java",
                "package binpkg; public class BinBase { public static class Only {} private static class Hidden {} }",
            ),
        ],
        SourceVersion::Java25,
    ) else {
        return;
    };
    let dir = tempdir().expect("tempdir");
    let cp_dir = dir.path().join("bin_cp");
    for (name, bytes) in &fixture_classes {
        let stripped = strip_inner_classes_attr(bytes);
        let dst = cp_dir.join(format!("{}.class", name.replace('.', "/")));
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }
        fs::write(&dst, stripped).expect("write class");
    }

    let opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        class_path: vec![cp_dir],
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        error_format: ErrorFormat::Annotated,
        color_mode: ColorMode::Never,
        ..CompilerOptions::default()
    };
    let cp = Arc::new(ClassPathIndex::from_options(&opts).expect("cp with binary classes"));
    let compiler = Compiler::with_classpath(opts, cp);

    // Valid references hitting direct `$Sub` on root interface (5193-5196) & inherited `$Only` on class (5282-5289)
    let use_ok = "
import binpkg.BinBase;
import binpkg.BinIface;
class UseBinOk extends BinBase implements BinIface {
    BinIface.Sub s1;
    Only o1;
    Sub s2;
}
";
    let out = compiler
        .compile_sources(&[SourceUnit::new("UseBinOk.java", use_ok)])
        .expect("binary nested without InnerClasses should resolve");
    assert!(out.classes.contains_key("UseBinOk"));

    // Ambiguous inherited binary nested `$Sub` from `BinIface` and `BinIface2` (5283-5287) + inaccessible `$Hidden` (5348)
    let use_amb = "
import binpkg.BinBase;
import binpkg.BinIface;
import binpkg.BinIface2;
class UseBinAmb extends BinBase implements BinIface, BinIface2 {
    Sub ambiguous;
    Hidden secret;
}
";
    let err = compiler
        .compile_sources(&[SourceUnit::new("UseBinAmb.java", use_amb)])
        .expect_err("ambiguous & hidden binary nested types should fail");
    assert!(err.to_string().contains("ambiguous"));

    // 4. Local class inside nested generic classes (enter.rs:6111-6114)
    let nested_gen_local = "
class OuterEncl<A> {
    class MidEncl<B> {
        void make() {
            class DeepLocal {
                A fa;
                B fb;
            }
            new DeepLocal();
        }
    }
}
";
    let _ = compile_ok(
        &[("OuterEncl.java", nested_gen_local)],
        SourceVersion::Java25,
    );
}

#[test]
fn test_96pct_sema_modules_env_and_pipeline_type_uses() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let dir = tempdir().expect("tempdir");
    let msp = dir.path().join("mods");

    // Module m.provider: exports `p` unconditionally, `q` qualified to `m.friend`, `hidden` unexported.
    fs::create_dir_all(msp.join("m.provider/p")).expect("mkdir");
    fs::create_dir_all(msp.join("m.provider/q")).expect("mkdir");
    fs::create_dir_all(msp.join("m.provider/hidden")).expect("mkdir");
    fs::write(
        msp.join("m.provider/module-info.java"),
        "module m.provider { exports p; exports q to m.friend; }",
    )
    .expect("write");
    fs::write(
        msp.join("m.provider/hidden/Secret.java"),
        "package hidden; public class Secret { public void poke() {} }",
    )
    .expect("write");
    fs::write(
        msp.join("m.provider/p/Api.java"),
        "package p; public class Api { public static hidden.Secret get() { return new hidden.Secret(); } }",
    )
    .expect("write");
    fs::write(
        msp.join("m.provider/q/Qual.java"),
        "package q; public class Qual {}",
    )
    .expect("write");

    // Module m.friend: allowed by qualified export of `q`
    fs::create_dir_all(msp.join("m.friend/f")).expect("mkdir");
    fs::write(
        msp.join("m.friend/module-info.java"),
        "module m.friend { requires m.provider; }",
    )
    .expect("write");
    fs::write(
        msp.join("m.friend/f/Friend.java"),
        "package f; import q.Qual; public class Friend { Qual q; }",
    )
    .expect("write");

    // Module m.trans: `requires java.sql;` uses transitive binary dep `java.logging` & `java.xml` (env.rs:3056-3060)
    fs::create_dir_all(msp.join("m.trans/t")).expect("mkdir");
    fs::write(
        msp.join("m.trans/module-info.java"),
        "module m.trans { requires java.sql; }",
    )
    .expect("write");
    fs::write(
        msp.join("m.trans/t/TransUser.java"),
        "package t; import java.util.logging.Logger; public class TransUser { Logger log; }",
    )
    .expect("write");

    // 1. Valid multi-module compile + Workspace with `track_type_uses = true` (sema/pipeline.rs:565-572, 669-678; env.rs:3056-3060)
    let ok_files = vec![
        msp.join("m.provider/module-info.java"),
        msp.join("m.provider/hidden/Secret.java"),
        msp.join("m.provider/p/Api.java"),
        msp.join("m.provider/q/Qual.java"),
        msp.join("m.friend/module-info.java"),
        msp.join("m.friend/f/Friend.java"),
        msp.join("m.trans/module-info.java"),
        msp.join("m.trans/t/TransUser.java"),
    ];
    let ok_opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        module_source_path: vec![msp.clone()],
        output_dir: Some(dir.path().join("mod_out")),
        source_files: ok_files.clone(),
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        error_format: ErrorFormat::Annotated,
        color_mode: ColorMode::Never,
        ..CompilerOptions::default()
    };
    let cp = shared_classpath().expect("shared cp");
    let compiler = Compiler::with_classpath(ok_opts.clone(), cp.clone());
    let out = compiler
        .compile_files()
        .expect("valid multi-module compile should succeed");
    assert!(out.is_ok());

    // Workspace multi-module analysis sets `track_type_uses = true` -> hits sema/pipeline.rs:565-572, 669-678!
    let mut ws = Workspace::with_classpath(ok_opts, cp.clone());
    for f in &ok_files {
        ws.set_file(f.clone(), fs::read_to_string(f).expect("read"));
    }
    let analysis = ws.analysis();
    assert!(
        analysis.all_diagnostics().is_empty(),
        "unexpected diagnostics: {:?}",
        analysis.all_diagnostics()
    );

    // 2. Module access error suite:
    //    - `m.noreq` does NOT `requires m.provider` -> `ModuleNotRead` on type & package import (env.rs:2351-2358, 2457-2464, 2638)
    //    - `m.bad` `requires m.provider` -> accesses qualified-only `q.Qual` (`PackageNotExported`: env.rs:2473-2476, 2551-2552, 2587-2591, 2678)
    //    - `m.bad` calls `p.Api.get().poke()` on unexported `hidden.Secret` (check.rs:8559-8569, env.rs:2724-2728)
    fs::create_dir_all(msp.join("m.noreq/nr")).expect("mkdir");
    fs::write(msp.join("m.noreq/module-info.java"), "module m.noreq {}").expect("write");
    fs::write(
        msp.join("m.noreq/nr/NoReq.java"),
        "package nr; import p.*; public class NoReq { Api a; }",
    )
    .expect("write");

    fs::create_dir_all(msp.join("m.bad/b")).expect("mkdir");
    fs::write(
        msp.join("m.bad/module-info.java"),
        "module m.bad { requires m.provider; }",
    )
    .expect("write");
    fs::write(
        msp.join("m.bad/b/BadAccess.java"),
        "package b; import p.Api; import q.Qual; public class BadAccess { Qual q; void run() { Api.get().poke(); } }",
    )
    .expect("write");

    // Split package between two source modules where the other module exports the package (enter.rs:270-273)
    fs::create_dir_all(msp.join("m.split/p")).expect("mkdir");
    fs::write(
        msp.join("m.split/module-info.java"),
        "module m.split { requires m.provider; }",
    )
    .expect("write");
    fs::write(
        msp.join("m.split/p/Conflict.java"),
        "package p; public class Conflict {}",
    )
    .expect("write");

    let mut bad_files = ok_files;
    bad_files.push(msp.join("m.noreq/module-info.java"));
    bad_files.push(msp.join("m.noreq/nr/NoReq.java"));
    bad_files.push(msp.join("m.bad/module-info.java"));
    bad_files.push(msp.join("m.bad/b/BadAccess.java"));
    bad_files.push(msp.join("m.split/module-info.java"));
    bad_files.push(msp.join("m.split/p/Conflict.java"));

    let bad_opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        module_source_path: vec![msp],
        output_dir: Some(dir.path().join("mod_bad_out")),
        source_files: bad_files,
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        error_format: ErrorFormat::Annotated,
        color_mode: ColorMode::Never,
        ..CompilerOptions::default()
    };
    let bad_compiler = Compiler::with_classpath(bad_opts, cp);
    let err = bad_compiler
        .compile_files()
        .expect_err("module access violations should fail");
    let msg = err.to_string();
    assert!(msg.contains("not accessible") || msg.contains("not visible"));

    // 3. Functional interface with incompatible return types (env.rs:2940-2945) & protected nested class inaccessibility (env.rs:2710)
    let fi_and_vis = "
interface FiA { int m(); }
interface FiB { String m(); }
@FunctionalInterface
interface FiBad extends FiA, FiB {}
";
    let _ = compile_err(&[("FiBad.java", fi_and_vis)], SourceVersion::Java25);

    let prot_a = "package pa; public class OuterProt { protected static class ProtNested {} }";
    let prot_b = "package pb; class OutsideUse { pa.OuterProt.ProtNested x; }";
    let _ = compile_err(
        &[
            ("pa/OuterProt.java", prot_a),
            ("pb/OutsideUse.java", prot_b),
        ],
        SourceVersion::Java25,
    );

    // 4. Shadowed inner generic type with wildcards (env.rs:3792-3796, 3831-3835)
    let shadow_wild = "
class ShadowOuter<T> {
    class ShadowInner<T> {
        T get() { return null; }
        ShadowOuter<String> outerRef() { return null; }
    }
    static Object use(ShadowOuter<? extends Number>.ShadowInner<? super Integer> x) {
        return x.get();
    }
}
";
    let _ = compile_ok(&[("ShadowOuter.java", shadow_wild)], SourceVersion::Java25);
}

#[test]
fn test_96pct_flow_hierarchy_and_types() {
    // 1. Java 25 flexible constructor body assigning final field in BOTH prologue and instance initializer
    //    (flow.rs:1371-1382 — 12 lines!)
    let flex_flow = "
class FlexFinalDouble {
    final int x;
    {
        x = 2;
    }
    FlexFinalDouble() {
        x = 1;
        super();
    }
}
";
    if let Some(rendered) = compile_err(
        &[("FlexFinalDouble.java", flex_flow)],
        SourceVersion::Java25,
    ) {
        assert!(
            rendered.contains("might already have been assigned"),
            "got:\n{rendered}"
        );
    }

    // 2. Name clash between two inherited abstract methods with same erasure (hierarchy_check.rs:1863-1880 — 17 lines!)
    let clash_src = "
import java.util.List;
interface ClashA { void m(List<String> x); }
interface ClashB { void m(List<Integer> x); }
interface ClashIface extends ClashA, ClashB {}
abstract class ClashCls implements ClashA, ClashB {}
";
    if let Some(rendered) = compile_err(&[("ClashCls.java", clash_src)], SourceVersion::Java25) {
        assert!(rendered.contains("name clash"), "got:\n{rendered}");
    }

    // 3. `same_type_jls_equiv` on wildcards (?, ? extends, ? super) and intersections + LUB of `? super`
    //    (types/hierarchy.rs:1062-1068, 1101-1114, 1463-1466 — 22 lines!)
    let hierarchy_src = "
import java.io.Serializable;
import java.util.List;

interface WildBase {
    void f(List<? extends Number> a, List<? super Integer> b, List<?> c);
    <T extends Number & Comparable<T>> void g(List<T> xs);
}
class WildSub implements WildBase {
    @Override
    public void f(List<? extends Number> a, List<? super Integer> b, List<?> c) {}
    @Override
    public <U extends Number & Comparable<U>> void g(List<U> xs) {}

    static List<? super Integer> lubLower(boolean flag, List<? super Number> a, List<? super Integer> b) {
        return flag ? a : b;
    }
    static Object lubLowerRev(boolean flag, List<? super Integer> a, List<? super Number> b) {
        return flag ? a : b;
    }
    static <X extends Runnable & Serializable> void interOk(X x) {}
}
";
    let _ = compile_ok(&[("WildSub.java", hierarchy_src)], SourceVersion::Java25);
}

#[test]
fn test_96pct_workspace_driver_parser_and_classpath() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let Some(cp) = shared_classpath() else {
        return;
    };
    let dir = tempdir().expect("tempdir");

    // 1. Workspace backed by `NativeFileSystem` loading invalid UTF-8 bytes (workspace.rs:403-410 — 8 lines!)
    let bad_utf8 = dir.path().join("BadUtf8.java");
    fs::write(&bad_utf8, [0xFFu8, 0xFE, 0x80]).expect("write");
    let native_opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        ..CompilerOptions::default()
    };
    let mut native_ws = Workspace::new(native_opts, Arc::new(NativeFileSystem)).expect("native ws");
    let utf8_err = native_ws
        .load_file(&bad_utf8)
        .expect_err("invalid utf-8 must fail");
    assert!(utf8_err.to_string().contains("UTF-8"));

    // 2. Workspace incremental signature invalidation with wildcards, arrays, intersections (enter.rs:1271-1285),
    //    `code_actions_in_range` for unresolved VARIABLES of every primitive type (workspace.rs:2938-2943),
    //    hover on every ClassKind (workspace.rs:1282-1286), and offset inside qualified `new Inner(arg)` (workspace.rs:3137-3142)
    let ws_opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        error_format: ErrorFormat::Annotated,
        color_mode: ColorMode::Never,
        ..CompilerOptions::default()
    };
    let mut ws = Workspace::with_classpath(ws_opts, cp.clone());
    ws.set_file("Changed.java", "public class Changed { public int f; }");
    let dep_src = "
import java.util.List;
public class DepHolder {
    List<? extends Changed> upperList;
    List<? super Changed> lowerList;
    Changed[] arr;
    <T extends Changed & Runnable> void interMethod(T t) {}
}
";
    ws.set_file("DepHolder.java", dep_src);
    let qf_src = "
class UnresolvedVarQuickFix {
    class Inner { Inner(int x) {} }
    interface KIf {}
    enum KEn { A }
    @interface KAn {}
    record KRe(int x) {}
    void m(UnresolvedVarQuickFix other) {
        boolean vb = uBool;
        int vi = uInt;
        long vl = uLong;
        float vf = uFloat;
        double vd = uDouble;
        char vc = uChar;
        String vs = uStr;
        Inner inObj = other.new Inner(uArg);
        KIf a = null; KEn b = KEn.A; KAn c = null; KRe d = new KRe(1);
        if (vb && vi == 0 && vl == 0L && vf == 0.0f && vd == 0.0 && vc == 0 && vs == null && inObj == null && a == null && b == null && c == null && d == null) {}
    }
}
";
    ws.set_file("UnresolvedVarQuickFix.java", qf_src);
    let snap1 = ws.analysis();
    let qf_id = snap1
        .file_id(Path::new("UnresolvedVarQuickFix.java"))
        .expect("qf id");
    let full = TextRange::new(0, u32::try_from(qf_src.len()).expect("len"));
    let actions = snap1.code_actions_in_range(qf_id, full);
    assert!(
        actions
            .iter()
            .any(|a| a.title.contains("Create local variable")),
        "expected Create local variable quickfixes, got: {actions:?}"
    );
    for needle in [
        "KIf a",
        "KEn b",
        "KAn c",
        "KRe d",
        "UnresolvedVarQuickFix other",
    ] {
        let off = u32::try_from(qf_src.find(needle).expect("needle")).expect("u32");
        let _ = snap1.hover_at(qf_id, off);
        let _ = snap1.completions_at(qf_id, off);
    }

    // Mutate Changed.java header to trigger `type_depends_on_changed` across wildcards/arrays/intersections!
    ws.set_file(
        "Changed.java",
        "public class Changed { public long f; public void extra() {} }",
    );
    let snap2 = ws.analysis();
    assert!(snap2.file_id(Path::new("DepHolder.java")).is_some());

    // 3. `driver.rs`:
    //    - `compile_files_fast_exit()` with 18 distinct leaf packages -> parallel `precreate_output_dirs` (driver.rs:1104-1108)
    //    - `compile_files()` on syntax error file -> `finish_compile` early return (driver.rs:964-971)
    //    - `compile_files()` with `..` lexical path normalization (driver.rs:1438-1443)
    let fast_src = dir.path().join("fast_src");
    let fast_out = dir.path().join("fast_out");
    let mut fast_files = Vec::new();
    for i in 0..18 {
        let pdir = fast_src.join(format!("pkg{i:02}"));
        fs::create_dir_all(&pdir).expect("mkdir");
        let fp = pdir.join(format!("T{i:02}.java"));
        fs::write(&fp, format!("package pkg{i:02}; public class T{i:02} {{}}")).expect("write");
        fast_files.push(fp);
    }
    let fast_opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_files: fast_files,
        output_dir: Some(fast_out.clone()),
        proc_mode: ProcMode::None,
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        ..CompilerOptions::default()
    };
    let fast_compiler = Compiler::with_classpath(fast_opts, cp.clone());
    let _ = fast_compiler
        .compile_files_fast_exit()
        .expect("fast_exit parallel dir creation should succeed");
    assert!(fast_out.join("pkg17/T17.class").is_file());

    let bad_syn = dir.path().join("sub/BadSyntax.java");
    fs::create_dir_all(dir.path().join("sub")).expect("mkdir");
    fs::write(&bad_syn, "class BadSyntax { int x = ; }").expect("write");
    let bad_syn_opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_files: vec![dir.path().join("sub/../sub/BadSyntax.java")],
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        ..CompilerOptions::default()
    };
    let bad_syn_compiler = Compiler::with_classpath(bad_syn_opts, cp);
    assert!(bad_syn_compiler.compile_files().is_err());

    // Empty boot_class_path on JDK <= 17 -> Fatal Error (driver.rs:786-789)
    if let Some(jdk17) =
        ristretto_test_util::jdk::find_openjdk_home(17, &["java"], &["lib/modules"])
    {
        let empty_boot = dir.path().join("empty_boot_17");
        fs::create_dir_all(&empty_boot).expect("mkdir");
        let bcp_opts = CompilerOptions {
            java_home: Some(jdk17),
            boot_class_path: vec![empty_boot],
            source_version: SourceVersion::Java8,
            target_version: TargetVersion(SourceVersion::Java8),
            ..CompilerOptions::default()
        };
        let bcp_cp = Arc::new(ClassPathIndex::from_options(&bcp_opts).expect("bcp cp"));
        let bcp_compiler = Compiler::with_classpath(bcp_opts, bcp_cp);
        let bcp_err = bcp_compiler
            .compile_sources(&[SourceUnit::new("B.java", "class B {}")])
            .expect_err("empty bootclasspath on JDK 17 must fail");
        assert!(bcp_err.to_string().contains("java.lang"));
    }

    // 4. `parser/engine.rs` + `parser/decls.rs` + `parser/exprs.rs`:
    //    - `>>=` nested generic split (`pending_gt` + `pending_eq`) (engine.rs:174-177, 192-201)
    //    - `@Ann(1, (2))` lookahead with nested parens (engine.rs:1001-1009)
    //    - stray tokens before `{` in class header (engine.rs:599-602)
    //    - `synchronized (this) {}` inside lambda/block lookahead (engine.rs:1378-1383)
    //    - `open foo {}` missing `module` keyword (decls.rs:40-43)
    //    - `new int[] ;` missing `{` in array init (exprs.rs:41-44)
    let parse_samples = [
        "class G1 { java.util.List<java.util.List<String>>= null; }",
        "class G2 { java.util.List<java.util.List<java.util.List<String>>>= null; }",
        "@Ann(1, (2 + (3))) public class TopAnn { int x; }",
        "@Ann(1, (2)) void compactMethod() {}",
        "class StrayHeader foo bar { int x; }",
        "class SyncLookahead { void m() { Runnable r = () -> { synchronized (this) {} }; } }",
        "open notamodule {}",
        "class BadArrInit { int[] a = new int[] ; }",
    ];
    for (idx, src) in parse_samples.iter().enumerate() {
        let fid = FileId(u32::try_from(idx).expect("idx"));
        let mut diags = DiagnosticBag::new();
        let stream = lexer::lex(fid, src, SourceVersion::Java25, &mut diags);
        let _cu = parser::parse(fid, src, &stream, SourceVersion::Java25, &mut diags);
        let _rendered = render_diagnostics(
            diags.items(),
            &[SourceFile::new(fid, format!("P{idx}.java"), *src)],
            ErrorFormat::Annotated,
            ColorMode::Never,
        );
    }

    // 5. `classpath/index.rs`:
    //    - Modular directory on `--module-path` + modular JAR with duplicate `exports` + plugin provider
    //    - ZIP entries with central-directory ExtendedTimestamp (0x5455) and NTFS (0x000a) extra fields
    let mod_parent = dir.path().join("mod_root");
    let mod_dir = mod_parent.join("exploded.mod");
    fs::create_dir_all(mod_dir.join("mpkg")).expect("mkdir");
    if let Some(mod_classes) = compile_ok(
        &[
            (
                "module-info.java",
                "module exploded.mod { requires jdk.compiler; exports mpkg; provides com.sun.source.util.Plugin with mpkg.MyPlugin; }",
            ),
            (
                "mpkg/MyPlugin.java",
                "package mpkg; public class MyPlugin implements com.sun.source.util.Plugin { public String getName() { return \"p\"; } public void init(com.sun.source.util.JavacTask t, String... a) {} }",
            ),
        ],
        SourceVersion::Java25,
    ) {
        for (name, bytes) in &mod_classes {
            let p = mod_dir.join(format!("{}.class", name.replace('.', "/")));
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).expect("mkdir");
            }
            fs::write(&p, bytes).expect("write");
        }

        // Build a modular JAR containing MyPlugin + module-info.class providing Plugin
        let plugin_jar = dir.path().join("plugin_mod.jar");
        let jar_entries: Vec<(String, &[u8])> = mod_classes
            .iter()
            .map(|(n, b)| (format!("{}.class", n.replace('.', "/")), b.as_slice()))
            .collect();
        let jar_refs: Vec<(&str, &[u8])> =
            jar_entries.iter().map(|(n, b)| (n.as_str(), *b)).collect();
        write_zip(&plugin_jar, &jar_refs).expect("write plugin jar");

        // Exercise `requires_jvm_plugins_or_processors` scanning `processor_module_path` (index.rs:2615-2618)
        let plugin_opts = CompilerOptions {
            java_home: Some(jdk_home.clone()),
            processor_module_path: vec![plugin_jar.clone()],
            ..CompilerOptions::default()
        };
        assert!(plugin_opts.requires_jvm_plugins_or_processors());

        // Exercise exploded module dir queries (index.rs:1341-1348) and modular jar queries (index.rs:1497-1502)
        for mp_entry in [mod_parent, plugin_jar] {
            let mod_cp_opts = CompilerOptions {
                java_home: Some(jdk_home.clone()),
                module_path: vec![mp_entry],
                source_version: SourceVersion::Java25,
                target_version: TargetVersion(SourceVersion::Java25),
                ..CompilerOptions::default()
            };
            let mod_cp = Arc::new(ClassPathIndex::from_options(&mod_cp_opts).expect("mod cp"));
            let _ = mod_cp.module_exported_packages("exploded.mod");
            let mod_compiler = Compiler::with_classpath(mod_cp_opts, mod_cp);
            let mod_out = mod_compiler
                .compile_sources(&[
                    SourceUnit::new(
                        "module-info.java",
                        "module mod.client { requires exploded.mod; }",
                    ),
                    SourceUnit::new(
                        "client/UseMod.java",
                        "package client; import mpkg.*; public class UseMod { MyPlugin p; }",
                    ),
                ])
                .expect("client requiring exploded.mod should compile");
            assert!(mod_out.is_ok());
        }
    }

    // Build a synthetic `module-info.class` with duplicate `exports` for the same package
    // (one qualified to `m.a`, one qualified to `m.b`, and one unqualified) -> hits index.rs:1229-1235!
    if let Some(mod_only) = compile_ok(
        &[
            (
                "module-info.java",
                "module dup.exp { exports dup.pkg to m.a; }",
            ),
            (
                "dup/pkg/DupCls.java",
                "package dup.pkg; public class DupCls {}",
            ),
        ],
        SourceVersion::Java25,
    ) && let Some((_, mi_bytes)) = mod_only.iter().find(|(n, _)| n == "module-info")
        && let Some((_, cls_bytes)) = mod_only
            .iter()
            .find(|(n, _)| n == "dup.pkg.DupCls" || n == "dup/pkg/DupCls")
    {
        let mut cf = ClassFile::from_bytes(mi_bytes).expect("parse module-info");
        let pkg_idx = cf.constant_pool.add_package("dup/pkg").expect("pkg");
        let mb_idx = cf.constant_pool.add_module("m.b").expect("mb");
        for attr in &mut cf.attributes {
            if let Attribute::Module { module, .. } = attr {
                module
                    .exports
                    .push(ristretto_classfile::attributes::Exports {
                        index: pkg_idx,
                        flags: ristretto_classfile::attributes::ExportsFlags::empty(),
                        to_index: vec![mb_idx],
                    });
                module
                    .exports
                    .push(ristretto_classfile::attributes::Exports {
                        index: pkg_idx,
                        flags: ristretto_classfile::attributes::ExportsFlags::empty(),
                        to_index: vec![],
                    });
            }
        }
        let mut patched = Vec::new();
        cf.to_bytes(&mut patched).expect("serialize module-info");
        let dup_jar = dir.path().join("dup_exp.jar");
        write_zip(
            &dup_jar,
            &[
                ("module-info.class", &patched),
                ("dup/pkg/DupCls.class", cls_bytes),
            ],
        )
        .expect("write dup jar");
        let dup_opts = CompilerOptions {
            java_home: Some(jdk_home.clone()),
            module_path: vec![dup_jar],
            source_version: SourceVersion::Java25,
            target_version: TargetVersion(SourceVersion::Java25),
            ..CompilerOptions::default()
        };
        let dup_cp = Arc::new(ClassPathIndex::from_options(&dup_opts).expect("dup cp"));
        let dup_compiler = Compiler::with_classpath(dup_opts, dup_cp);
        let dup_out = dup_compiler
            .compile_sources(&[
                SourceUnit::new("module-info.java", "module m.c { requires dup.exp; }"),
                SourceUnit::new(
                    "mc/UseDup.java",
                    "package mc; import dup.pkg.DupCls; public class UseDup { DupCls d; }",
                ),
            ])
            .expect("merged unqualified export should allow access from m.c");
        assert!(dup_out.is_ok());
    }

    // Build a JAR with central-directory ExtendedTimestamp (0x5455) & NTFS (0x000a) extra fields
    // plus matching source files on `-sourcepath` to exercise `entry_modified` (index.rs:1629-1641)!
    if let Some(ts_classes) = compile_ok(
        &[
            ("ts/A.java", "package ts; public class A {}"),
            ("ts/B.java", "package ts; public class B {}"),
        ],
        SourceVersion::Java25,
    ) {
        let ts_jar = dir.path().join("timestamps.jar");
        let file = File::create(&ts_jar).expect("create ts jar");
        let mut writer = ZipWriter::new(file);
        for (idx, (name, bytes)) in ts_classes.iter().enumerate() {
            let mut options = FullFileOptions::default();
            if idx % 2 == 0 {
                let ext: [u8; 5] = [1, 0x10, 0x20, 0x30, 0x60];
                options.add_extra_field(0x5455, ext, true).expect("ext ts");
            } else {
                let ticks: u64 = 116_444_736_000_000_000 + 17_000_000_000_000_000;
                let mut ntfs = Vec::with_capacity(32);
                ntfs.extend_from_slice(&0u32.to_le_bytes());
                ntfs.extend_from_slice(&0x0001u16.to_le_bytes());
                ntfs.extend_from_slice(&24u16.to_le_bytes());
                ntfs.extend_from_slice(&ticks.to_le_bytes());
                ntfs.extend_from_slice(&ticks.to_le_bytes());
                ntfs.extend_from_slice(&ticks.to_le_bytes());
                options
                    .add_extra_field(0x000a, &ntfs, true)
                    .expect("ntfs ts");
            }
            writer
                .start_file(format!("{}.class", name.replace('.', "/")), options)
                .expect("start");
            writer.write_all(bytes).expect("write");
        }
        writer.finish().expect("finish");

        let sp_dir = dir.path().join("ts_sp");
        fs::create_dir_all(sp_dir.join("ts")).expect("mkdir");
        fs::write(sp_dir.join("ts/A.java"), "package ts; public class A {}").expect("write");
        fs::write(sp_dir.join("ts/B.java"), "package ts; public class B {}").expect("write");

        let ts_opts = CompilerOptions {
            java_home: Some(jdk_home.clone()),
            class_path: vec![ts_jar],
            source_path: vec![sp_dir],
            source_version: SourceVersion::Java25,
            target_version: TargetVersion(SourceVersion::Java25),
            ..CompilerOptions::default()
        };
        let ts_cp = Arc::new(ClassPathIndex::from_options(&ts_opts).expect("ts cp"));
        let ts_compiler = Compiler::with_classpath(ts_opts, ts_cp);
        let ts_out = ts_compiler
            .compile_sources(&[SourceUnit::new(
                "UseTs.java",
                "class UseTs { ts.A a; ts.B b; }",
            )])
            .expect("sourcepath + jar timestamp comparison should compile");
        assert!(ts_out.is_ok());
    }
}
