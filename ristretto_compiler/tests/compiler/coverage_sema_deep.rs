//! Deep semantic-analysis coverage tests targeting `sema/check.rs`, `sema/enter.rs`,
//! `sema/env.rs`, `sema/hierarchy_check.rs`, `sema/flow.rs`, `sema/const_eval.rs`,
//! `sema/pipeline.rs`, and `sema/inspections.rs`.

use crate::harness::{make_compiler, openjdk_25_home, shared_classpath};
use ristretto_compiler::{
    ClassPathIndex, ColorMode, Compiler, CompilerOptions, Error, ErrorFormat, SourceUnit,
    SourceVersion, TargetVersion, Workspace,
};
use std::sync::Arc;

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

fn compile_ok_preview(sources: &[(&str, &str)], version: SourceVersion) {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let Some(cp) = shared_classpath() else {
        return;
    };
    let opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_version: version,
        target_version: TargetVersion(version),
        enable_preview: true,
        ..CompilerOptions::default()
    };
    let compiler = Compiler::with_classpath(opts, cp);
    let units: Vec<SourceUnit> = sources
        .iter()
        .map(|(p, s)| SourceUnit::new(*p, *s))
        .collect();
    if let Err(err) = compiler.compile_sources(&units) {
        panic!("expected preview compilation to succeed, got:\n{err}");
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

fn compile_err_preview(sources: &[(&str, &str)], version: SourceVersion) -> Option<String> {
    let jdk_home = openjdk_25_home()?;
    let cp = shared_classpath()?;
    let opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_version: version,
        target_version: TargetVersion(version),
        enable_preview: true,
        error_format: ErrorFormat::Annotated,
        color_mode: ColorMode::Never,
        ..CompilerOptions::default()
    };
    let compiler = Compiler::with_classpath(opts, cp);
    let units: Vec<SourceUnit> = sources
        .iter()
        .map(|(p, s)| SourceUnit::new(*p, *s))
        .collect();
    match compiler.compile_sources(&units) {
        Err(Error::CompilationFailed { rendered, .. }) => Some(rendered),
        Err(other) => panic!("unexpected non-compilation error: {other}"),
        Ok(_) => panic!("expected preview compilation to fail"),
    }
}

fn compile_with_lint(
    sources: &[(&str, &str)],
    lint_categories: &[&str],
) -> Option<Vec<ristretto_compiler::Diagnostic>> {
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
    for &cat in lint_categories {
        opts.lint.enabled.push(cat.to_string());
    }
    let compiler = Compiler::with_classpath(opts, cp);
    let units: Vec<SourceUnit> = sources
        .iter()
        .map(|(p, s)| SourceUnit::new(*p, *s))
        .collect();
    match compiler.compile_sources(&units) {
        Ok(out) => Some(out.diagnostics),
        Err(err) => panic!("expected lint compilation to succeed, got:\n{err}"),
    }
}

// =============================================================================
// 1. sema/check.rs: local generic types, primitive type args, ambiguous/missing
//    local-type-arg references, nested local classes (enter.rs find_pending_nested_path)
// =============================================================================

#[test]
fn local_generic_primitive_type_args_and_qualified_errors() {
    let src = "
import p1.*;
import p2.*;
import java.io.Serializable;

class Outer<T> {
    class Inner {}
    static class StaticInner {}
}

public class LocalTypeErrors {
    void m() {
        class Local<T> {
            class Nested {}
        }
        Local<int> a = null;
        Local<? extends int> b = null;
        Local<? super double> c = null;
        Local.Missing d = null;
        Local.Nested e = null;
        Local[] arr = null;
        Object inter = (Local & Serializable) null;
        Outer<Local>.Inner inner = null;
        Outer<Local>.StaticInner badStatic = null;
        Dup<Local> amb = null;
        NoSuchPkg.NoSuchType<Local> missing = null;
    }
}
";
    let p1 = "package p1; public class Dup<T> {}";
    let p2 = "package p2; public class Dup<T> {}";
    if let Some(rendered) = compile_err(
        &[
            ("p1/Dup.java", p1),
            ("p2/Dup.java", p2),
            ("LocalTypeErrors.java", src),
        ],
        SourceVersion::Java25,
    ) {
        assert!(rendered.contains("unexpected type"), "{rendered}");
        assert!(rendered.contains("ambiguous"), "{rendered}");
        assert!(
            rendered.contains("cannot select a static class from a parameterized type"),
            "{rendered}"
        );
    }
}

#[test]
fn pending_local_nested_class_hierarchy_and_conflicts() {
    // Hits enter.rs: find_pending_nested_path, resolve_type_ref_full local member paths,
    // ambiguous local nested class, missing local nested class, local nested matching enclosing name,
    // local interface containing nested enum/class implementing interfaces.
    let ok_src = "
public class LocalNestedOk {
    void test() {
        interface LocalIface {
            class ImplInIface implements Runnable {
                public void run() {}
            }
            enum EnumInIface implements Runnable {
                ONE;
                public void run() {}
            }
        }
        class BaseLocal {
            class Inherited {}
        }
        interface MixinLocal {
            class FromMixin {}
        }
        class SubLocal extends BaseLocal implements MixinLocal {}
        class GenericLocal<T> {
            class InnerBox {
                T item;
            }
        }
        SubLocal.Inherited a = null;
        SubLocal.FromMixin b = null;
        LocalIface.ImplInIface c = new LocalIface.ImplInIface();
        LocalIface.EnumInIface d = LocalIface.EnumInIface.ONE;
        c.run();
        d.run();
    }
}
";
    compile_ok(&[("LocalNestedOk.java", ok_src)], SourceVersion::Java25);

    let err_src = "
public class LocalNestedErr {
    void test() {
        interface I1 { class Shared {} }
        interface I2 { class Shared {} }
        class Both implements I1, I2 {
            I1.Shared s1;
            Both.Missing s2;
        }
        class OuterDup {
            class LocalNestedErr {}
        }
        Both.Shared amb = null;
        Both.Missing miss = null;
    }
}
";
    if let Some(rendered) = compile_err(&[("LocalNestedErr.java", err_src)], SourceVersion::Java25)
    {
        assert!(
            rendered.contains("ambiguous") || rendered.contains("already defined"),
            "{rendered}"
        );
    }
}

// =============================================================================
// 2. sema/check.rs: lint warnings (cast, serial, rawtypes, unchecked varargs,
//    deprecation field, @SuppressWarnings edge cases)
// =============================================================================

#[test]
fn lint_warnings_cast_serial_rawtypes_unchecked_deprecation() {
    let src = r#"
import java.io.Serializable;
import java.util.*;

@Deprecated
class DepHolder {
    @Deprecated
    static int OLD_VAL = 1;
}

public class LintSuite implements Serializable {
    private static int serialVersionUID = 42;
    @Deprecated
    int oldField = 7;

    interface RawSub extends List {}
    record RawRec(List items) implements Comparable {
        public int compareTo(Object o) { return 0; }
    }
    abstract static class RawAbstract {
        abstract List rawRet(List a, List... rest);
    }

    @SuppressWarnings({"unchecked", "rawtypes"})
    void suppressed() {}

    <T> void heapPollution(List<T>... items) {}

    String castAndDep(String s) {
        int x = oldField + DepHolder.OLD_VAL;
        return (String) s + x;
    }
}
"#;
    if let Some(diags) = compile_with_lint(
        &[("LintSuite.java", src)],
        &["cast", "serial", "rawtypes", "unchecked", "deprecation"],
    ) {
        assert!(!diags.is_empty(), "expected lint warnings");
    }
}

// =============================================================================
// 3. sema/check.rs: annotations (@Repeatable retention/targets, multidimensional
//    arrays, invalid return types, cycles, record component type-use scoping,
//    receiver parameter in static method, qualified unresolved annotation)
// =============================================================================

#[test]
fn annotation_edge_cases_and_receiver_errors() {
    let src = "
import java.lang.annotation.*;

@Retention(RetentionPolicy.SOURCE)
@Repeatable(BadRetContainer.class)
@interface BadRetAnn {}

@Retention(RetentionPolicy.RUNTIME)
@interface BadRetContainer {
    BadRetAnn[] value();
}

@Repeatable(BadTargetContainer1.class)
@interface DefaultTargetAnn {}

@Target(ElementType.TYPE_USE)
@interface BadTargetContainer1 {
    DefaultTargetAnn[] value();
}

@Target(ElementType.TYPE)
@Repeatable(BadTargetContainer2.class)
@interface RestrictedAnn {}

@interface BadTargetContainer2 {
    RestrictedAnn[] value();
}

@interface BadReturnTypes {
    int[][] twoD();
    Object obj();
}

@interface CycA { CycB b(); }
@interface CycB { CycA a(); }

@Target(ElementType.TYPE_USE)
@interface TypeUseOnly {}

@Target(ElementType.TYPE)
@interface TypeOnly {}

class OuterScope {
    static class Nested {}
}

public class AnnErrors {
    record BadRecComp(@TypeUseOnly OuterScope.Nested x) {}

    @no.such.PkgAnn
    void missingQualAnn() {
        java.util.function.Function<String, String> f = (@TypeOnly var s) -> s;
    }
}
";
    if let Some(rendered) = compile_err(&[("AnnErrors.java", src)], SourceVersion::Java25) {
        assert!(rendered.contains("scoping construct"), "{rendered}");
    }

    let static_recv = "public class StaticRecv { static void m(StaticRecv this) {} }";
    if let Some(rendered) = compile_err(&[("StaticRecv.java", static_recv)], SourceVersion::Java25)
    {
        assert!(rendered.contains("this"), "{rendered}");
    }
}

// =============================================================================
// 4. sema/check.rs: switch exhaustiveness (boolean, TypeVar, Intersection,
//    record pattern matrix, guarded arms, named-package sealed subtype formatting)
// =============================================================================

#[test]
fn switch_exhaustiveness_boolean_typevar_intersection_record_matrix() {
    let mod_info = "
module swmod {
    exports swpkg;
    exports otherpkg;
}
";
    let shape_src = "
package swpkg;
import otherpkg.ExtSub;
public sealed interface Shape permits Circle, Square, ExtSub, GenericSub {}
";
    let ok_src = "
package swpkg;

import otherpkg.ExtSub;
import java.io.Serializable;

final class Circle implements Shape, Serializable {}
final class Square implements Shape, Serializable {}
final class GenericSub<T> implements Shape, Serializable {}

record Pair<A, B>(A first, B second) {}
record Wrap<T extends Shape>(T item) {}

public class SwitchExhaustive {
    <T extends Shape> int onTypeVar(T s) {
        return switch (s) {
            case Circle c -> 1;
            case Square sq -> 2;
            case ExtSub e -> 3;
            case GenericSub<?> g -> 4;
        };
    }

    <T extends Shape & Serializable> int onIntersection(T s) {
        return switch (s) {
            case Circle c -> 1;
            case Square sq -> 2;
            case ExtSub e -> 3;
            case GenericSub<?> g -> 4;
        };
    }

    <T extends Shape> int onRecordTypeVar(Wrap<T> w) {
        return switch (w) {
            case Wrap(Circle c) when c != null -> 0;
            case Wrap(Circle c) -> 1;
            case Wrap(Square sq) -> 2;
            case Wrap(ExtSub e) -> 3;
            case Wrap(GenericSub<?> g) -> 4;
        };
    }

    <T extends Shape & Serializable> int onRecordIntersection(Pair<T, Shape> p) {
        return switch (p) {
            case Pair(Circle c, Shape s) -> 1;
            case Pair(Square sq, Shape s) -> 2;
            case Pair(ExtSub e, Shape s) -> 3;
            case Pair(GenericSub<?> g, Shape s) -> 4;
        };
    }

    int onRecordWildcardCover(Pair<Shape, Shape> p) {
        return switch (p) {
            case Pair(Object a, Shape b) -> 1;
        };
    }
}
";
    let ext_sub = "
package otherpkg;
import swpkg.Shape;
import java.io.Serializable;
public final class ExtSub implements Shape, Serializable {}
";
    compile_ok(
        &[
            ("module-info.java", mod_info),
            ("swpkg/Shape.java", shape_src),
            ("otherpkg/ExtSub.java", ext_sub),
            ("swpkg/SwitchExhaustive.java", ok_src),
        ],
        SourceVersion::Java25,
    );

    // Non-exhaustive switch cases: traditional colon syntax, boxed/primitive boolean,
    // sealed hierarchy in named package with enclosing, same-package, imported, other-package, generic subtypes.
    let err_mod_info = "module errmod { exports p1; exports p2; exports p3; exports p4; }";
    let base_src = "
package p1;
import p2.SingleImported;
import p3.Holder;
public sealed interface Base permits Base.Nested, SamePkg, SingleImported, Holder.Deep, p4.Unimported, GenSub {
    final class Nested implements Base {}
}
";
    let err_src = "
package p1;

import p2.SingleImported;
import p3.Holder;

final class SamePkg implements Base {}
final class GenSub<T, U> implements Base {}

public class SwitchNonExhaustive {
    enum Color { RED, GREEN }

    static final class LocalWrap {
        sealed interface InnerSealed permits Sub1, Sub2 {}
        static final class Sub1 implements InnerSealed {}
        static final class Sub2 implements InnerSealed {}

        int missNested(InnerSealed s) {
            return switch (s) {
                case Sub1 a -> 1;
            };
        }
    }

    int missColon(Color c) {
        return switch (c) {
            case RED: yield 1;
        };
    }

    int missBool(boolean b) {
        return switch (b) {
            case true -> 1;
        };
    }

    int missBoxedBool(Boolean b) {
        return switch (b) {
            case true -> 1;
        };
    }

    int missSealed(Base b) {
        return switch (b) {
            case SamePkg s -> 1;
        };
    }
}
";
    let p2 = "package p2; import p1.Base; public final class SingleImported implements Base {}";
    let p3 = "package p3; import p1.Base; public class Holder { public static final class Deep implements Base {} }";
    let p4 = "package p4; import p1.Base; public final class Unimported implements Base {}";
    if let Some(rendered) = compile_err_preview(
        &[
            ("module-info.java", err_mod_info),
            ("p1/Base.java", base_src),
            ("p2/SingleImported.java", p2),
            ("p3/Holder.java", p3),
            ("p4/Unimported.java", p4),
            ("p1/SwitchNonExhaustive.java", err_src),
        ],
        SourceVersion::Java25,
    ) {
        assert!(
            rendered.contains("cover all possible input values"),
            "{rendered}"
        );
    }
}

// =============================================================================
// 5. sema/check.rs: overload resolution, filter_matches_by_lambda_return_kind,
//    is_poly_compatible, exact_method_ref_signature, intersection methods,
//    canonicalize_method_tp_map, select_most_specific, diamond_constructor,
//    checked instanceof, non-denotable types
// =============================================================================

#[test]
fn overload_lambda_return_kind_and_poly_compatibility() {
    let src = r#"
import java.io.Serializable;
import java.util.*;
import java.util.concurrent.Callable;
import java.util.function.*;

public class PolyOverloads {
    static void runVoid() {}
    static String getStr() { return "hi"; }

    static void submit(Runnable r) {}
    static <T> T submit(Callable<T> c) { return null; }

    static void apply(Consumer<String> c) {}
    static <R> R apply(Function<String, R> f) { return null; }

    static void overloadedCond(String s) {}
    static void overloadedCond(Integer i) {}

    static void overloadedVarargs(String a, int... xs) {}
    static void overloadedVarargs(Integer a, String... xs) {}

    static <T extends Runnable> void acceptTv(T t) {}
    static <T extends Comparable<T>> void acceptTv(T t) {}

    static void takeTyped(BiConsumer<int[], String[]> c) {}
    static void takeTyped(Consumer<List<String>> c) {}

    static <T> void takeGenericConsumer(Consumer<List<T>> c) {}
    static <T> void takeGenericConsumer(Consumer<Set<T>> c, int dummy) {}

    static void takeRef(Function<String, Integer> f) {}
    static void takeRef(Consumer<String> c) {}

    static void takeSuperRef(Supplier<String> s) {}
    static void takeSuperRef(Runnable r, int x) {}

    static void takeCtorRef(Supplier<ArrayList<String>> s) {}
    static void takeCtorRef(IntFunction<ArrayList<String>> f) {}

    static String exactInstance(String s) { return s; }
    static String varargsTarget(String... xs) { return ""; }

    static void takeVarargsRef(Function<String, String> f) {}
    static void takeVarargsRef(BiFunction<String, String, String> f) {}

    class Outer {
        class Inner<T> {
            T v;
            Inner(T v) { this.v = v; }
        }
    }

    static void takeInner(Outer.Inner<String> x) {}
    static void takeInner(Outer.Inner<Integer> x, int y) {}

    static class Box<T> {
        T val;
        Box(T v) { this.val = v; }
        T selfVal() { return val; }
    }

    static class Dual<A, B extends List<A>> {
        <A> Dual(A a) {}
        Dual(A a, B b) {}
    }

    interface GenI1 {
        <X> X combine(X a);
        Object cov();
    }
    interface GenI2 {
        <Y> Y combine(Y b);
        String cov();
    }

    <T extends GenI1 & GenI2> String callIntersection(T t) {
        String s = t.combine("ok");
        return t.cov() + s;
    }

    <T extends Collection<String>> boolean checkedInstanceof(
        T tv,
        Collection<String>[] arr
    ) {
        boolean a = tv instanceof List<String>;
        boolean b = arr instanceof List<String>[];
        var inter = (Collection<String> & Serializable) tv;
        boolean c = inter instanceof List<String>;
        return a && b && c;
    }

    static void takeExactRef(Supplier<String> s) {}
    static void takeExactRef(Consumer<String> c) {}

    void exerciseAll(boolean flag, int k, Outer outer) {
        // filter_matches_by_lambda_return_kind: block value, block void, block throw,
        // 0-arg void call, 0-arg value call, 0-arg non-stmt expr, 1-arg stmt expr
        submit(() -> { return "val"; });
        submit(() -> { runVoid(); });
        submit(() -> { throw new RuntimeException(); });
        submit(() -> runVoid());
        submit(() -> getStr());
        submit(() -> "literal");
        apply((var x) -> { runVoid(); });

        // is_poly_compatible: conditional non-poly, switch expr, qualified diamond,
        // typed lambda with extra dims & varargs, type-var target, method refs
        overloadedCond(flag ? "a" : "b");
        overloadedCond(switch (k) { case 1 -> "x"; default -> "y"; });
        takeInner(outer.new Inner<>("hi"));
        acceptTv(() -> {});
        takeTyped((int a[], String... b) -> {});
        takeGenericConsumer((List<String> l) -> {});
        takeRef(String::length);
        takeExactRef(this::toString);
        takeSuperRef(super::toString);

        // Explicit lambda cast to intersection type
        Object interLam = (Serializable & Function<String, Integer>) (String s) -> s.length();

        // Anonymous diamond using `this`
        Box<String> anonDiamond = new Box<>("x") {
            @Override
            public String toString() { return this.selfVal(); }
        };

        // Conditional with poly branch and concrete branch
        List<String> c1 = flag ? Collections.emptyList() : new ArrayList<String>();
        List<String> c2 = flag ? new ArrayList<String>() : Collections.emptyList();

        // MethodHandle polymorphic signature
        try {
            java.lang.invoke.MethodHandle mh = null;
            if (mh != null) {
                mh.invokeExact();
                int r = (int) mh.invokeExact(1);
            }
        } catch (Throwable ignored) {}
    }
}
"#;
    compile_ok(&[("PolyOverloads.java", src)], SourceVersion::Java25);

    // Ambiguous poly-overload calls & cast-around-diamond fallback (all exercise check.rs!)
    let amb_src = r#"
import java.util.*;
import java.util.function.*;

public class PolyAmbiguous {
    static void runVoid() {}
    static String getStr() { return "hi"; }
    static void apply(Consumer<String> c) {}
    static <R> R apply(Function<String, R> f) { return null; }
    static <T extends Runnable> void acceptTv(T t) {}
    static <T extends Comparable<T>> void acceptTv(T t) {}
    static void takeCtorRef(Supplier<ArrayList<String>> s) {}
    static void takeCtorRef(IntFunction<ArrayList<String>> f) {}
    static String varargsTarget(String... xs) { return ""; }
    static void takeVarargsRef(Function<String, String> f) {}
    static void takeVarargsRef(BiFunction<String, String, String> f) {}

    void test() {
        apply(x -> getStr());
        acceptTv(PolyAmbiguous::runVoid);
        takeCtorRef(ArrayList::new);
        takeVarargsRef(PolyAmbiguous::varargsTarget);
        List<String> castedDiamond = (List<String>) new ArrayList<>();
    }
}
"#;
    if let Some(rendered) = compile_err(&[("PolyAmbiguous.java", amb_src)], SourceVersion::Java25) {
        assert!(rendered.contains("ambiguous"), "{rendered}");
    }
}

#[test]
fn check_expr_and_method_ref_errors() {
    let src = "
import static java.lang.Math.*;
import java.util.*;
import java.util.function.*;

public class CheckErrors {
    int myField = 1;

    static class AmbCtor {
        AmbCtor(String s) {}
        AmbCtor(Integer i) {}
    }

    static void ambRef(String s) {}
    static void ambRef(Integer i) {}

    void test(boolean flag, int[] arr, int prim) {
        // Self-referential var initializer
        var selfRef = selfRef;

        // Invalid field access on array and primitive
        int a1 = arr.notLength;
        int a2 = prim.nope;

        // Ambiguous constructor call
        new AmbCtor(null);

        // Ambiguous method ref
        Consumer<Object> badAmbRef = CheckErrors::ambRef;

        // Unresolved method call with method ref arg & same-named field & static wildcard import
        myField();
        missingMethod(String::length);

        // Qualified new on primitive and array
        Object q1 = prim.new Object();
        Object q2 = arr.new Object();

        // Instantiating interface without body
        Runnable r = new Runnable();

        // Boolean vs numeric primitive conditional
        Object cond = flag ? true : 1;

        // Non-denotable anonymous diamond (intersection / null)
        List<?> nd1 = new ArrayList<>(null) {};
    }
}
";
    if let Some(rendered) = compile_err(&[("CheckErrors.java", src)], SourceVersion::Java25) {
        assert!(
            rendered.contains("cannot infer type for local variable"),
            "{rendered}"
        );
        assert!(
            rendered.contains("arrays only expose the `.length` field"),
            "{rendered}"
        );
    }

    let diamond_ref = "
import java.util.*;
import java.util.function.*;
public class DiamondRef {
    Supplier<ArrayList<String>> bad = ArrayList<>::new;
}
";
    if let Some(rendered) = compile_err(&[("DiamondRef.java", diamond_ref)], SourceVersion::Java25)
    {
        assert!(rendered.contains("<>"), "{rendered}");
    }
}

// =============================================================================
// 6. sema/enter.rs & sema/env.rs & sema/pipeline.rs: multi-module compilation,
//    module exports/requires/transitive, unnamed-package imports, duplicate enum,
//    import module java.base fallback, unresolved multi-package JDK suggestions
// =============================================================================

#[test]
#[expect(
    clippy::similar_names,
    reason = "distinct multi-module fixture sources (mod_a, mod_b, mod_c, mod_d)"
)]
fn multi_module_access_exports_bridges_and_workspace_type_uses() {
    let mod_a_info = "
module mod.a {
    exports pkg.a;
    exports pkg.a.qual to mod.c;
}
";
    let mod_a_pub = "
package pkg.a;
public class BaseA<T> {
    public T get() { return null; }
}
";
    let mod_a_sub = "
package pkg.a;
public class SubA extends BaseA<String> {
    @Override
    public String get() { return new String(); }
    public Object anonBridge() {
        return new BaseA<>() {
            @Override
            public String get() { return null; }
        };
    }
}
";
    let mod_a_qual = "
package pkg.a.qual;
public class Secret {}
";
    let mod_a_internal = "
package pkg.a.internal;
public class Hidden {}
";
    let mod_b_info = "
module mod.b {
    requires mod.a;
    requires java.desktop;
}
";
    let mod_b_ok = "
package pkg.b;
import pkg.a.SubA;
import javax.xml.parsers.DocumentBuilder;
public class ClientOk {
    SubA s = new SubA();
    DocumentBuilder db;
}
";
    let mod_c_info = "
module mod.c {
    requires mod.a;
}
";
    let mod_c_ok = "
package pkg.c;
import pkg.a.qual.Secret;
public class AllowedClient {
    Secret sec = new Secret();
}
";

    let ok_sources = [
        ("mod.a/module-info.java", mod_a_info),
        ("mod.a/pkg/a/BaseA.java", mod_a_pub),
        ("mod.a/pkg/a/SubA.java", mod_a_sub),
        ("mod.a/pkg/a/qual/Secret.java", mod_a_qual),
        ("mod.a/pkg/a/internal/Hidden.java", mod_a_internal),
        ("mod.b/module-info.java", mod_b_info),
        ("mod.b/pkg/b/ClientOk.java", mod_b_ok),
        ("mod.c/module-info.java", mod_c_info),
        ("mod.c/pkg/c/AllowedClient.java", mod_c_ok),
    ];
    compile_ok(&ok_sources, SourceVersion::Java25);

    // Also run through Workspace to hit `track_type_uses` multi-module merging in sema/pipeline.rs!
    if let (Some(jdk_home), Some(cp)) = (openjdk_25_home(), shared_classpath()) {
        let opts = CompilerOptions {
            java_home: Some(jdk_home.clone()),
            source_version: SourceVersion::Java25,
            target_version: TargetVersion(SourceVersion::Java25),
            ..CompilerOptions::default()
        };
        let mut ws = Workspace::with_classpath(opts, cp);
        for &(path, text) in &ok_sources {
            ws.set_file(path, text);
        }
        let analysis = ws.analysis();
        assert!(
            analysis
                .all_diagnostics()
                .iter()
                .all(|d| d.severity != ristretto_compiler::Severity::Error),
            "unexpected multi-module workspace errors: {:?}",
            analysis.all_diagnostics()
        );
    }

    // Negative multi-module access checks:
    // 1. mod.d does not require mod.a -> ModuleNotRead
    // 2. mod.b reads mod.a, tries to use pkg.a.qual.Secret (qualified export only to mod.c) -> PackageNotExported
    // 3. mod.b tries to use pkg.a.internal.Hidden (unexported) -> PackageNotExported
    // 4. mod.b tries to use unnamed-module class -> UnnamedModule
    let mod_d_info = "module mod.d {}";
    let mod_d_bad = "
package pkg.d;
import pkg.a.BaseA;
public class NoReq { BaseA<String> x; }
";
    let mod_b_bad = "
package pkg.b;
import pkg.a.qual.Secret;
import pkg.a.internal.Hidden;
import unnamed.Unmod;
public class BadClients {
    Secret s;
    Hidden h;
    Unmod u;
}
";
    let unnamed_cls = "package unnamed; public class Unmod {}";
    let err_sources = [
        ("mod.a/module-info.java", mod_a_info),
        ("mod.a/pkg/a/BaseA.java", mod_a_pub),
        ("mod.a/pkg/a/qual/Secret.java", mod_a_qual),
        ("mod.a/pkg/a/internal/Hidden.java", mod_a_internal),
        ("mod.b/module-info.java", mod_b_info),
        ("mod.b/pkg/b/BadClients.java", mod_b_bad),
        ("mod.d/module-info.java", mod_d_info),
        ("mod.d/pkg/d/NoReq.java", mod_d_bad),
        ("unnamed/Unmod.java", unnamed_cls),
    ];
    if let Some(rendered) = compile_err(&err_sources, SourceVersion::Java25) {
        assert!(
            rendered.contains("not accessible") || rendered.contains("does not read"),
            "{rendered}"
        );
    }
}

#[test]
fn enter_imports_duplicate_enum_constant_ambiguity_and_suggestions() {
    let default_cls = "public class DefaultPkg { public static final int K = 1; }";
    let p1 = "package p1; public class Shared { public static class Nest {} }";
    let p2 = "package p2; public class Shared { public static class Nest {} }";
    let pkg_a = "
package pkga;
class PkgOuter {
    public static class PubInPkg {}
    protected static class ProtInPkg {}
}
public class PubBase {
    static class PkgNested {}
    protected static class ProtNested {}
}
";
    let test_src = "
package testpkg;
import DefaultPkg;
import static DefaultPkg.K;
import static p1.Shared.Nest;
import p2.Shared.Nest;
import p1.*;
import p2.*;

interface C1 { int VAL = 1; class Sub {} }
interface C2 { int VAL = 2; class Sub {} }

public class EnterEdgeErrors extends pkga.PubBase implements C1, C2 {
    static final int AMB_CONST = VAL;
    Sub ambNested;
    Shared tier5Amb;
    Element manyJdkMatches;
    Document moreJdkMatches;
    enum DupEnum { A, B, A }

    void badAccess() {
        pkga.PkgOuter.PubInPkg x = null;
        final int cycA = cycB;
        final int cycB = cycA;
    }
}
";
    if let Some(rendered) = compile_err(
        &[
            ("DefaultPkg.java", default_cls),
            ("p1/Shared.java", p1),
            ("p2/Shared.java", p2),
            ("pkga/PubBase.java", pkg_a),
            ("testpkg/EnterEdgeErrors.java", test_src),
        ],
        SourceVersion::Java25,
    ) {
        assert!(rendered.contains("already defined in enum"), "{rendered}");
        assert!(rendered.contains("unnamed (default) package"), "{rendered}");
    }

    // Empty-classpath `import module java.base;` and compact source file fallback (enter.rs L511-536)
    let empty_cp = Arc::new(ClassPathIndex::empty());
    let opts = CompilerOptions {
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        use_default_class_path: false,
        ..CompilerOptions::default()
    };
    let compiler = Compiler::with_classpath(opts, empty_cp);
    let _ = compiler.compile_sources(&[
        SourceUnit::new("ModImp.java", "import module java.base; class ModImp {}"),
        SourceUnit::new("Compact.java", "void main() {}"),
    ]);
}

// =============================================================================
// 7. sema/hierarchy_check.rs & sema/env.rs: sealed cross-package/module permits,
//    erasure name clash, 10+ missing abstract methods, enum quickfix, format_stub_type,
//    functional interface re-abstraction / toString / hashCode
// =============================================================================

#[test]
fn hierarchy_check_errors_and_stub_formatting() {
    let p1 = "
package p1;
public sealed class SealedA permits p2.WrongPkgSub {}
";
    let p2 = "
package p2;
import p1.SealedA;
public final class WrongPkgSub extends SealedA {}
";
    let clash_and_missing = "
package p1;
import java.util.*;

class ClashBase {
    public void clash(List<String> xs) {}
}
interface ClashIface {
    void clash(List<Integer> xs);
}
class ClashSub extends ClashBase implements ClashIface {}

abstract class ManyAbstract {
    protected abstract String[] m1(List<String> a, List<? extends Number> b, List<? super Integer> c, List<?> d);
    abstract void m2();
    abstract void m3();
    abstract void m4();
    abstract void m5();
    abstract void m6();
    abstract void m7();
    abstract void m8();
    abstract void m9();
    abstract void m10();
}
class MissingAllTen extends ManyAbstract {}

abstract class NineAbstract {
    abstract void a1();
    abstract void a2();
    abstract void a3();
    abstract void a4();
    abstract void a5();
    abstract void a6();
    abstract void a7();
    abstract void a8();
    abstract void a9();
}
class MissingNine extends NineAbstract {}

interface SingleAbs {
    void doWork();
}
enum EnumMissingImpl implements SingleAbs {
    FIRST, SECOND
}

@FunctionalInterface
interface BadReabstract extends Runnable {
    String toString();
    int hashCode();
    default void run() {}
}

interface SubAbsA { Object f(); }
interface SubAbsB { String f(); }
@FunctionalInterface
interface CovariantSam extends SubAbsA, SubAbsB {}

interface IncompatA { int g(); }
interface IncompatB { String g(); }
@FunctionalInterface
interface BadIncompatSam extends IncompatA, IncompatB {}
";
    if let Some(rendered) = compile_err(
        &[
            ("p1/SealedA.java", p1),
            ("p2/WrongPkgSub.java", p2),
            ("p1/ClashAndMissing.java", clash_and_missing),
        ],
        SourceVersion::Java25,
    ) {
        assert!(rendered.contains("same package"), "{rendered}");
        assert!(rendered.contains("name clash"), "{rendered}");
        assert!(
            rendered.contains("additional unimplemented abstract"),
            "{rendered}"
        );
    }
}

// =============================================================================
// 8. sema/flow.rs: VarSet::Large (>64 vars), flexible constructor prologue
//    double-assignment, local/anon class blank finals & implicit super throws,
//    switch rule unreachable statement, guard capture mutation
// =============================================================================

#[test]
fn flow_large_varset_and_local_class_finals() {
    // Generate a method with 72 final local variables assigned across branches to exercise VarSet::Large!
    let mut src = String::from("public class LargeFlow {\n    int run(boolean c) {\n");
    for i in 0..72 {
        use std::fmt::Write as _;
        let _ = writeln!(src, "        final int v{i};");
    }
    src.push_str("        if (c) {\n");
    for i in 0..72 {
        use std::fmt::Write as _;
        let _ = writeln!(src, "            v{i} = {i};");
    }
    src.push_str("        } else {\n");
    for i in 0..72 {
        use std::fmt::Write as _;
        let _ = writeln!(src, "            v{i} = {};", i + 1);
    }
    src.push_str("        }\n        int sum = 0;\n");
    for i in 0..72 {
        use std::fmt::Write as _;
        let _ = writeln!(src, "        sum += v{i};");
    }
    src.push_str("        return sum;\n    }\n}\n");
    compile_ok(&[("LargeFlow.java", &src)], SourceVersion::Java25);

    // Local/anonymous class with blank finals, instance initializers, explicit this/super,
    // prologue double-assign, implicit super throws, switch unreachable, guard capture mutation
    let err_src = r#"
import java.io.IOException;

class ThrowingBase {
    ThrowingBase() throws IOException {}
}

class PrologueDup {
    final int x;
    { x = 1; }
    PrologueDup() {
        x = 2;
        super();
    }
}

public class FlowEdgeErrors {
    void localClasses() {
        class LocalWithFinals extends ThrowingBase {
            static final int SF;
            static { SF = 1; }
            final int f1;
            final int f2;
            { f1 = 10; }
            @SuppressWarnings("all")
            LocalWithFinals() {
                f2 = 20;
            }
            LocalWithFinals(int a) {
                this();
            }
        }
        Object anon = new ThrowingBase() {
            final int af;
            { af = 1; }
        };
    }

    int switchUnreachable(int x) {
        return switch (x) {
            case 1 -> {
                yield 1;
                int dead = 2;
            }
            default -> 0;
        };
    }

    int guardMutate(Object o) {
        int lim = 1;
        int r = switch (o) {
            case String s when s.length() > lim -> 1;
            default -> 0;
        };
        lim = 2;
        return r;
    }

    void overrideCantAddThrows() {
        Runnable r = new Runnable() {
            public void run() {
                throw new IOException();
            }
        };
    }
}
"#;
    if let Some(rendered) = compile_err(&[("FlowEdgeErrors.java", err_src)], SourceVersion::Java25)
    {
        assert!(rendered.contains("unreachable statement"), "{rendered}");
        assert!(
            rendered.contains("might already have been assigned"),
            "{rendered}"
        );
    }
}

// =============================================================================
// 9. sema/const_eval.rs: abrupt constant expressions, negative zero, hex float
//    rounding, overflow literals
// =============================================================================

#[test]
fn const_eval_abrupt_expressions_and_float_edge_cases() {
    let ok_src = r#"
public class ConstEvalEdge {
    // Abrupt constant expressions (division by zero in static final initializers)
    static final int DIV0 = 1 / 0;
    static final long LDIV0 = 1L / 0L;
    static final int NEG_ABRUPT = -(1 / 0);
    static final int PLUS_ABRUPT = +(byte)(1 / 0);
    static final int BITNOT_I = ~(1 / 0);
    static final long BITNOT_L = ~(1L / 0L);
    static final boolean LOGNOT = !((1 / 0) == 0);
    static final boolean STR_EQ = ("" + (1 / 0)) == "a";
    static final boolean BOOL_AND = ((1 / 0) == 0) && true;
    static final int SHL_I = (1 / 0) << 1;
    static final long SHL_L = (1L / 0L) >> 1;
    static final int BIT_AND = (1 / 0) & 3;
    static final double FLOAT_PROMO = (1 / 0) + 1.0;
    static final int COND_ABRUPT = ((1 / 0) == 0) ? 1 : 2;
    static final String CAST_STR = (String) ("" + (1 / 0));
    static final boolean CAST_BOOL = (boolean) ((1 / 0) == 0);
    static final long CAST_LONG = (long) (1 / 0);
    static final String NEG_ZERO_D = "" + (-0.0) + (0.0);
    static final String NEG_ZERO_F = "" + (-0.0f) + (0.0f);
    // Hex float subnormal-to-normal rounding edge cases
    static final float SUB_TO_NORM_F = 0x0.ffffff8p-126f;
    static final float TINY_ROUND_F = 0x1.8p-150f;
    static final double UPPER_HEX_D = 0X1.fffffffffffffp1023;
    static final float OVERFLOW_SIG_F = 0x1.ffffffp0f;
}
"#;
    compile_ok(&[("ConstEvalEdge.java", ok_src)], SourceVersion::Java25);

    let err_src = "
public class ConstOverflowErr {
    int a = -2147483649;
    long b = -9223372036854775809L;
    long c = 017777777777777777777777L;
    float d = 0x1p-151f;
}
";
    if let Some(rendered) =
        compile_err(&[("ConstOverflowErr.java", err_src)], SourceVersion::Java25)
    {
        assert!(rendered.contains("integer number too large"), "{rendered}");
    }
}

// =============================================================================
// 10. sema/inspections.rs: CRLF quickfix, null refinement in else-diverges/loops/
//     assert/instanceof, resource transfer via return, const bool, qualified new
// =============================================================================

#[test]
fn inspections_nullness_resources_crlf_and_const_conditions() {
    let src = "import java.util.List;\r\n\
import java.io.*;\r\n\
@interface NonNull {}\r\n\
public class InspectDeep {\r\n\
    static final boolean ALWAYS_FALSE = false;\r\n\
    int fieldVal;\r\n\
    class Inner {}\r\n\
    String unknown() { return null; }\r\n\
    @SuppressWarnings({\"unused\"})\r\n\
    InputStream transferResource() throws IOException {\r\n\
        InputStream in = new ByteArrayInputStream(new byte[0]);\r\n\
        return in;\r\n\
    }\r\n\
    void controlFlow(String s, Object o, InspectDeep other) {\r\n\
        class LocalT {}\r\n\
        @NonNull String nn = unknown();\r\n\
        if (s != null) {\r\n\
            s.length();\r\n\
        } else {\r\n\
            return;\r\n\
        }\r\n\
        while (s != null) {\r\n\
            s = null;\r\n\
        }\r\n\
        for (int i = 0; i < 1; i++) {\r\n\
            if (o instanceof String) {\r\n\
                o.toString();\r\n\
            }\r\n\
        }\r\n\
        assert s != null : \"must not be null\";\r\n\
        Inner inner = other.new Inner();\r\n\
        if (ALWAYS_FALSE) {\r\n\
            System.out.println(inner);\r\n\
        }\r\n\
        if (this.fieldVal == this.fieldVal) {\r\n\
            System.out.println(nn);\r\n\
        }\r\n\
    }\r\n\
}\r\n";

    if let (Some(jdk_home), Some(cp)) = (openjdk_25_home(), shared_classpath()) {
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
        let mut ws = Workspace::with_classpath(opts, cp);
        ws.set_file("InspectDeep.java", src);
        let analysis = ws.analysis();
        assert!(
            !analysis.all_diagnostics().is_empty(),
            "expected inspection diagnostics"
        );
    }
}

// =============================================================================
// 11. Wave 2 deep sema/check.rs, enter.rs, hierarchy_check.rs coverage:
//     exact_method_ref_signature, is_poly_compatible edge cases, wildcard
//     capture compatibility, sequential poly-arg inference, generic throws
//     method ref, collect_pattern_arguments, module-inaccessible method call,
//     multi-pass forward nested inheritance, subclass nested imports,
//     cross-module sealed permits, JLS override type checks
// =============================================================================

#[test]
fn wave2_exact_method_ref_poly_inference_and_wildcard_capture() {
    let ok_src = r#"
import java.util.*;
import java.util.function.*;

public class Wave2Poly {
    static class Box<T> {
        T val;
        Box(T v) { this.val = v; }
        String getStr() { return String.valueOf(val); }
    }

    static class Outer<A> {
        class Inner<B> {}
    }

    // Distinct functional interfaces so overloads have distinct erasures!
    interface FObj { Object apply(String s); }
    interface FCs { CharSequence apply(String s); }
    interface SObj { Object get(); }
    interface SStr { String get(); }
    interface CList<T> { void accept(List<T> l); }
    interface CSet<T> { void accept(Set<T> s); }

    // Overloads for exact_method_ref_signature & functional_more_specific
    static int pickExact(FObj f) { return 1; }
    static int pickExact(FCs f) { return 2; }

    static int pickSupplier(SObj s) { return 1; }
    static int pickSupplier(SStr s) { return 2; }

    // Overloads for is_poly_compatible: typed lambda erasure mismatch, void vs value block lambda,
    // TypeVar receiver method ref, varargs method ref
    static <T> int byColl(CList<T> c) { return 1; }
    static <T> int byColl(CSet<T> c) { return 2; }

    static int blockRet(Function<String, Integer> f) { return 1; }
    static int blockRet(Consumer<String> c) { return 2; }

    static int varargsMRef(Function<String, String> f) { return 1; }
    static int varargsMRef(Function<Integer, Integer> f, int dummy) { return 2; }

    static <T> String genericVarargs(T... items) { return ""; }

    static <E extends Exception> void genericThrows() throws E {}

    // Sequential poly-arg inference
    static <T, U> U pipe(Supplier<T> s, Function<T, U> f) {
        return f.apply(s.get());
    }

    // Wildcard capture compatibility
    static <T extends Number> T firstNum(List<T> list) { return list.get(0); }
    static <T> void addSuper(List<? super T> dst, T item) { dst.add(item); }

    <T extends CharSequence> void exercise(
        T tv,
        List<? extends Integer> extInt,
        List<? super Number> supNum,
        Object anyObj
    ) {
        // exact_method_ref_signature on Type::method and expr::method
        int a1 = pickExact(String::trim);
        int a2 = pickSupplier("abc"::trim);

        // is_poly_compatible: typed lambda erasure mismatch & block lambda void vs value
        int b1 = byColl((Set<String> s) -> {});
        int b2 = blockRet(s -> { return; });
        int b3 = blockRet(s -> { int x = s.length(); if (x > 0) {} });
        int b4 = varargsMRef(Wave2Poly::genericVarargs);

        // Method ref with wildcard capture argument & generic throws -> RuntimeException
        Function<Box<?>, String> capRef = Box::getStr;
        Runnable runThrows = Wave2Poly::genericThrows;

        // Sequential poly-arg inference
        int len = pipe(() -> "hello", s -> s.length());
        int len2 = pipe(() -> "world", String::length);

        // Wildcard capture compatibility
        Number n = firstNum(extInt);
        addSuper(supNum, Integer.valueOf(1));

        // collect_pattern_arguments with owner and array
        boolean p1 = anyObj instanceof Outer<?>.Inner<?>;
        boolean p2 = anyObj instanceof Box<?>;
        boolean p3 = (tv instanceof String);
        Object rawBox = new Box<String[]>("a".split(","));
        boolean p4 = rawBox instanceof Box<?>;

        // TypeVar compound += on String-bounded TypeVar
        <S extends String> void unused();
        if (a1 + a2 + b1 + b2 + b3 + b4 + len + len2 > 0
            && capRef != null && runThrows != null && n != null && (p1 || p2 || p3 || p4)) {}
    }

    <S extends String> void compoundTypeVarString(S s) {
        String r = s;
        r += "!";
        if (r.isEmpty()) {}
    }
}
"#;
    // Remove invalid local method syntax `<S extends String> void unused();`
    let ok_clean = ok_src.replace("<S extends String> void unused();", "");
    compile_ok(&[("Wave2Poly.java", &ok_clean)], SourceVersion::Java25);

    // Negative overload / method ref / TypeVar-receiver / bound-violation cases
    let err_src = "
import java.util.*;
import java.util.function.*;

public class Wave2PolyErr {
    static <T extends Number> void numOnly(T x) {}
    static <T> void genVarargs(T a, T... rest) {}

    static void overloadedTv(Function<String, Integer> f) {}
    static void overloadedTv(BiFunction<String, Integer, Integer> f) {}

    interface SObj { Object get(); }
    interface SStr { String get(); }
    static int pickSupplier(SObj s) { return 1; }
    static int pickSupplier(SStr s) { return 2; }

    <T extends String> void badCalls() {
        Consumer<String> badBound = Wave2PolyErr::numOnly;
        genVarargs(1, 2, 3);
        genVarargs();
        overloadedTv(T::length);
        pickSupplier(super::toString);
        pickSupplier(String::new);
    }
}
";
    if let Some(rendered) = compile_err(&[("Wave2PolyErr.java", err_src)], SourceVersion::Java25) {
        assert!(rendered.contains("error"), "{rendered}");
    }
}

#[test]
#[expect(
    clippy::similar_names,
    reason = "distinct multi-module fixture sources (mod_a, mod_b)"
)]
fn wave2_enter_multipass_subclass_imports_and_module_inaccessible_call() {
    // 1. Multi-pass forward nested inheritance + importing nested type via subclass
    //    (hits validate_imports rewrite L5122-5158 and type_depends_on_changed / types_exact_eq!)
    let super_src = "
package imp;
import java.util.*;
public class BaseOwner {
    public static class InheritedNested<X, Y> {}
    public static final int INH_CONST = 42;
}
";
    let sub_src = "
package imp;
import java.io.Serializable;
import java.util.*;
public class SubOwner extends BaseOwner {
    public static class Deep<T extends BaseOwner & Serializable> {
        public BaseOwner.InheritedNested<? extends BaseOwner, ? super BaseOwner>[] arr;
    }
}
";
    let client_src = "
package client;
import imp.SubOwner.InheritedNested;
import imp.SubOwner.*;
import static imp.SubOwner.INH_CONST;

public class SubImportClient {
    InheritedNested<String, Integer> field;
    int k = INH_CONST;
}
";
    compile_ok(
        &[
            ("client/SubImportClient.java", client_src),
            ("imp/SubOwner.java", sub_src),
            ("imp/BaseOwner.java", super_src),
        ],
        SourceVersion::Java25,
    );

    // 2. Module B calls a method on an UNEXPORTED class returned by a public API of Module A
    //    (hits check.rs diagnose_inaccessible_call L8558-8569!)
    //    AND cross-module sealed permits error (hits hierarchy_check.rs L818-827!)
    let mod_a_info = "module m.prov { exports prov.api; }";
    let mod_a_hidden = "
package prov.hidden;
public class HiddenThing {
    public void secretOp() {}
}
";
    let mod_a_api = "
package prov.api;
import prov.hidden.HiddenThing;
public class Factory {
    public static HiddenThing make() { return new HiddenThing(); }
}
";
    let mod_b_info = "module m.cons { requires m.prov; exports cons.api; }";
    let mod_b_client = "
package cons.api;
import prov.api.Factory;
public class Caller {
    void boom() {
        Factory.make().secretOp();
    }
}
";
    if let Some(rendered) = compile_err(
        &[
            ("m.prov/module-info.java", mod_a_info),
            ("m.prov/prov/hidden/HiddenThing.java", mod_a_hidden),
            ("m.prov/prov/api/Factory.java", mod_a_api),
            ("m.cons/module-info.java", mod_b_info),
            ("m.cons/cons/api/Caller.java", mod_b_client),
        ],
        SourceVersion::Java25,
    ) {
        assert!(
            rendered.contains("not accessible")
                || rendered.contains("not visible")
                || rendered.contains("cannot find symbol"),
            "{rendered}"
        );
    }

    // 3. Cross-module sealed permits error + JLS override signature checks (arrays, wildcards, owners)
    let sm_a = "module sm.a { exports sa; }";
    let sm_b = "module sm.b { requires sm.a; exports sb; }";
    let sealed_a = "package sa; public sealed class ModSealed permits sb.OtherModSub {}";
    let sub_b =
        "package sb; import sa.ModSealed; public final class OtherModSub extends ModSealed {}";
    if let Some(rendered) = compile_err(
        &[
            ("sm.a/module-info.java", sm_a),
            ("sm.a/sa/ModSealed.java", sealed_a),
            ("sm.b/module-info.java", sm_b),
            ("sm.b/sb/OtherModSub.java", sub_b),
        ],
        SourceVersion::Java25,
    ) {
        assert!(rendered.contains("same module"), "{rendered}");
    }

    // 4. Package-private superclass exposing public method + override with arrays/wildcards/owners
    let ov_src = "
package ovpkg;
import java.io.Serializable;
import java.util.*;

public class PubGrand {
    public void pubOp() {}
}
class PkgMid extends PubGrand {}
public class PubLeaf extends PkgMid {
    static class Out<T> { class In {} }
    <X extends Number & Serializable> void genArr(
        String[] a,
        List<? extends X> b,
        List<? super X> c,
        Out<X>.In d
    ) {}
}
class PubLeafSub extends PubLeaf {
    @Override
    <Y extends Number & Serializable> void genArr(
        String[] a,
        List<? extends Y> b,
        List<? super Y> c,
        Out<Y>.In d
    ) {}
}
";
    compile_ok(
        &[(
            "ovpkg/PubGrand.java",
            ov_src.split("public class PubLeaf").next().expect("head"),
        )],
        SourceVersion::Java25,
    );
    let ov_clean = ov_src
        .replace("public class PubGrand", "class PubGrand")
        .replace("public class PubLeaf", "class PubLeaf");
    compile_ok(&[("ovpkg/OvTest.java", &ov_clean)], SourceVersion::Java25);
}

#[test]
fn wave3_flow_try_finally_resources_and_check_record_varargs_edges() {
    let ok_src = "
import java.io.*;
import java.util.function.*;

public class Wave3Ok {
    static final int SF;
    static { SF = 99; }

    record CompactTry(int a) {
        CompactTry {
            try {
                if (a < 0) a = 0;
            } finally {
                int z = a;
                if (z < 0) {}
            }
        }
    }

    static <T> int polyVarargs(int k, Function<T, String>... fns) {
        return k + fns.length;
    }

    int tryFinallyContinueAndYield(int n) {
        int sum = 0;
        for (int i = 0; i < n; i++) {
            final int x;
            try {
                if (i == 0) {
                    x = 1;
                    continue;
                }
                x = 2;
            } finally {
                sum += 1;
            }
            sum += x;
        }
        int sw = switch (n) {
            case 1 -> {
                final int y;
                try {
                    y = 10;
                    yield y;
                } finally {
                    sum += 2;
                }
            }
            default -> 0;
        };
        return sum + sw + SF + polyVarargs(1, (String s) -> s);
    }

    <R extends AutoCloseable & Closeable> void intersectionResource(R r) throws Exception {
        try (R res = r) {
            if (res == null) return;
        }
    }
}
";
    compile_ok(&[("Wave3Ok.java", ok_src)], SourceVersion::Java25);

    let err_src = "
import java.io.*;

public class Wave3Err {
    static final int SF = 1;

    static class ClosingThrows implements AutoCloseable {
        public void close() throws IOException {}
    }

    void badFlow() {
        SF = 2;
        try (ClosingThrows r = new ClosingThrows()) {}
        try {
            if (true) throw new IOException();
        } catch (IOException | RuntimeException e) {
        } catch (FileNotFoundException dup) {
        }
        while (false) {
            int dead = 1;
        }
        for (int i = 0; false; i++) {
            int dead2 = 2;
        }
        int x = unknownArr[0];
    }
}
";
    if let Some(rendered) = compile_err(&[("Wave3Err.java", err_src)], SourceVersion::Java25) {
        assert!(rendered.contains("unreachable statement"), "{rendered}");
    }
}
