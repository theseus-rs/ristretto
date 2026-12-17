//! Accuracy, JVMS structural parity, generic soundness, control-flow, access control,
//! annotation/type-annotation, record, enum, switch, and module conformance tests.

use crate::harness::{
    assert_compiles_ok, assert_compiles_with_version, make_compiler, run_differential,
};
use ristretto_classfile::ClassFile;
use ristretto_classfile::attributes::{Attribute, TargetType};
use ristretto_compiler::{ColorMode, Error, ErrorFormat, SourceUnit, SourceVersion};

fn assert_compile_fails_containing(sources: &[(&str, &str)], expected_substrings: &[&str]) {
    let Some(compiler) = make_compiler(
        SourceVersion::Java25,
        None,
        ErrorFormat::Classic,
        ColorMode::Never,
    ) else {
        return;
    };
    let units: Vec<SourceUnit> = sources
        .iter()
        .map(|(p, s)| SourceUnit::new(*p, *s))
        .collect();
    match compiler.compile_sources(&units) {
        Err(Error::CompilationFailed { rendered, .. }) => {
            for needle in expected_substrings {
                assert!(
                    rendered.contains(needle),
                    "expected diagnostic containing {needle:?}, got:\n{rendered}"
                );
            }
        }
        Ok(_) => panic!(
            "expected compilation failure containing {expected_substrings:?}, but succeeded!"
        ),
        Err(other) => panic!("unexpected non-compilation error: {other}"),
    }
}

fn find_signature_attr(cf: &ClassFile<'_>) -> Option<String> {
    for attr in &cf.attributes {
        if let Attribute::Signature {
            signature_index, ..
        } = attr
        {
            return cf
                .constant_pool
                .try_get_utf8(*signature_index)
                .ok()
                .map(ristretto_classfile::JavaStr::to_rust_string);
        }
    }
    None
}

fn find_method_signature(cf: &ClassFile<'_>, name: &str) -> Option<String> {
    for m in &cf.methods {
        let mname = cf
            .constant_pool
            .try_get_utf8(m.name_index)
            .ok()
            .map(ristretto_classfile::JavaStr::to_rust_string)?;
        if mname == name {
            for attr in &m.attributes {
                if let Attribute::Signature {
                    signature_index, ..
                } = attr
                {
                    return cf
                        .constant_pool
                        .try_get_utf8(*signature_index)
                        .ok()
                        .map(ristretto_classfile::JavaStr::to_rust_string);
                }
            }
        }
    }
    None
}

#[test]
fn jvms_signature_interface_bound_and_throws_parity() {
    let src = r#"
import java.io.Serializable;
import java.lang.reflect.*;

public class SigParity<T extends Comparable<T> & Serializable> {
    public <E extends Exception> T run(T x) throws E {
        return x;
    }

    public static void main(String[] args) throws Exception {
        TypeVariable<?> tv = SigParity.class.getTypeParameters()[0];
        System.out.println("classTP=" + tv.getName() + ":" + tv.getBounds().length);
        Method m = SigParity.class.getMethod("run", Comparable.class);
        System.out.println("methodThrows=" + m.getGenericExceptionTypes()[0].getTypeName());
    }
}
"#;
    let Some(diff) = run_differential(
        &[("SigParity.java", src)],
        "SigParity",
        SourceVersion::Java25,
        &[],
        |_| {},
    ) else {
        return;
    };
    let ris_cf = diff.ristretto_cf("SigParity");
    let jdk_cf = diff.openjdk_cf("SigParity");
    assert_eq!(
        find_signature_attr(&ris_cf),
        find_signature_attr(&jdk_cf),
        "class Signature attribute must match OpenJDK (empty `:` before interface-only bound)"
    );
    assert_eq!(
        find_method_signature(&ris_cf, "run"),
        find_method_signature(&jdk_cf, "run"),
        "method Signature attribute must match OpenJDK (^ThrowsSignature)"
    );
}

#[test]
fn jvms_inner_classes_reflection_and_no_acc_super_parity() {
    let src = r#"
import java.util.*;

public class InnerParity {
    public static class PubStatic {}
    protected class ProtMember {}
    private class PrivMember {}

    public static void main(String[] args) {
        Map.Entry<String, Integer> entry = Map.entry("k", 1);
        class Local {}
        Runnable anon = new Runnable() {
            public void run() {}
        };
        Class<?>[] declared = InnerParity.class.getDeclaredClasses();
        Arrays.sort(declared, Comparator.comparing(Class::getName));
        for (Class<?> c : declared) {
            System.out.println(c.getSimpleName() + ":" + c.getModifiers() + ":" + c.getEnclosingClass().getSimpleName());
        }
        System.out.println(Local.class.getSimpleName() + ":" + Local.class.isLocalClass());
        System.out.println(anon.getClass().isAnonymousClass() + ":" + entry.getKey());
    }
}
"#;
    let Some(diff) = run_differential(
        &[("InnerParity.java", src)],
        "InnerParity",
        SourceVersion::Java25,
        &[],
        |_| {},
    ) else {
        return;
    };
    let ris_cf = diff.ristretto_cf("InnerParity");
    let mut saw_map_entry = false;
    for attr in &ris_cf.attributes {
        if let Attribute::InnerClasses { classes, .. } = attr {
            for ic in classes {
                assert_eq!(
                    ic.access_flags.bits() & 0x0020,
                    0,
                    "InnerClasses entry must never contain ACC_SUPER (0x0020)"
                );
                if let Ok(name) = ris_cf.constant_pool.try_get_class(ic.class_info_index)
                    && name.to_rust_string() == "java/util/Map$Entry"
                {
                    saw_map_entry = true;
                }
            }
        }
    }
    assert!(
        saw_map_entry,
        "InnerClasses attribute must include referenced external nested class java/util/Map$Entry"
    );
}

#[test]
fn jls_13_1_public_visibility_bridge_cross_package() {
    let base_src = r#"
package p1;
class HiddenBase {
    public String greet(String who) { return "hi:" + who; }
    public final int fixed() { return 7; }
}
"#;
    let sub_src = "
package p1;
public class PublicSub extends HiddenBase {}
";
    let caller_src = r#"
package p2;
import p1.PublicSub;
public class Caller {
    public static void main(String[] args) throws Exception {
        PublicSub s = new PublicSub();
        System.out.println(s.greet("world") + ":" + s.fixed());
        var m = PublicSub.class.getMethod("greet", String.class);
        System.out.println(m.invoke(s, "reflect"));
    }
}
"#;
    let Some(diff) = run_differential(
        &[
            ("p1/HiddenBase.java", base_src),
            ("p1/PublicSub.java", sub_src),
            ("p2/Caller.java", caller_src),
        ],
        "p2.Caller",
        SourceVersion::Java25,
        &[],
        |_| {},
    ) else {
        return;
    };
    let sub_cf = diff.ristretto_cf("p1.PublicSub");
    let has_bridge = sub_cf.methods.iter().any(|m| {
        sub_cf
            .constant_pool
            .try_get_utf8(m.name_index)
            .is_ok_and(|n| n.to_rust_string() == "greet")
            && m.access_flags
                .contains(ristretto_classfile::MethodAccessFlags::BRIDGE)
            && m.access_flags
                .contains(ristretto_classfile::MethodAccessFlags::SYNTHETIC)
    });
    assert!(
        has_bridge,
        "PublicSub must synthesize a public visibility bridge for HiddenBase.greet"
    );
}

#[test]
fn jvms_module_info_packages_annotations_and_duplicate_checks() {
    let mod_src = "
@Deprecated
module demo.mod {
    exports demo.api;
}
";
    let api_src = "
package demo.api;
public class Api {}
";
    let internal_src = "
package demo.internal;
public class Secret {}
";
    let Some(classes) = assert_compiles_ok(&[
        ("module-info.java", mod_src),
        ("demo/api/Api.java", api_src),
        ("demo/internal/Secret.java", internal_src),
    ]) else {
        return;
    };
    let cf = ClassFile::from_bytes(classes["module-info"].as_slice()).expect("parse module-info");
    let has_source = cf
        .attributes
        .iter()
        .any(|a| matches!(a, Attribute::SourceFile { .. }));
    let has_vis_ann = cf
        .attributes
        .iter()
        .any(|a| matches!(a, Attribute::RuntimeVisibleAnnotations { .. }));
    let mod_pkgs: Vec<String> = cf
        .attributes
        .iter()
        .find_map(|a| {
            if let Attribute::ModulePackages {
                package_indexes, ..
            } = a
            {
                Some(
                    package_indexes
                        .iter()
                        .filter_map(|&idx| cf.constant_pool.try_get_package(idx).ok())
                        .map(ristretto_classfile::JavaStr::to_rust_string)
                        .collect(),
                )
            } else {
                None
            }
        })
        .expect("ModulePackages attribute must be emitted");
    assert!(has_source, "module-info must emit SourceFile");
    assert!(
        has_vis_ann,
        "module-info must emit RuntimeVisibleAnnotations for @Deprecated"
    );
    assert_eq!(mod_pkgs, vec!["demo/api", "demo/internal"]);

    // Negative: duplicate `uses`, duplicate `provides` service, duplicate provider in `with`, missing `opens`.
    assert_compile_fails_containing(
        &[
            (
                "module-info.java",
                "
module bad.mod {
    opens bad.missing;
    uses bad.svc.Svc;
    uses bad.svc.Svc;
    provides bad.svc.Svc with bad.svc.Impl, bad.svc.Impl;
}
",
            ),
            (
                "bad/svc/Svc.java",
                "package bad.svc; public interface Svc {}",
            ),
            (
                "bad/svc/Impl.java",
                "package bad.svc; public class Impl implements Svc {}",
            ),
        ],
        &[
            "package is empty or does not exist: bad.missing",
            "duplicate uses: bad.svc.Svc",
            "duplicate provides: bad.svc.Impl",
        ],
    );
}

#[test]
fn ieee754_hex_float_exact_rounding_parity() {
    let src = "
public class HexFloatParity {
    static final double A = 0x0.1p4;
    static final double B = 0x0.1p1027;
    static final double C = 0x100000p-1090;
    static final double SUB = 0x0.0000000000001p-1022;
    static final float F1 = 0x1.000001p0f;
    static final float F2 = 0x1.0000010000001p0f;
    static final float F3 = 0x1.000002p0f;
    static final float F4 = 0x1.000003p0f;

    public static void main(String[] args) {
        System.out.println(Double.doubleToRawLongBits(A));
        System.out.println(Double.doubleToRawLongBits(B));
        System.out.println(Double.doubleToRawLongBits(C));
        System.out.println(Double.doubleToRawLongBits(SUB));
        System.out.println(Float.floatToRawIntBits(F1));
        System.out.println(Float.floatToRawIntBits(F2));
        System.out.println(Float.floatToRawIntBits(F3));
        System.out.println(Float.floatToRawIntBits(F4));
    }
}
";
    let _ = run_differential(
        &[("HexFloatParity.java", src)],
        "HexFloatParity",
        SourceVersion::Java25,
        &[],
        |_| {},
    );
}

#[test]
fn generics_wildcard_invariance_raw_nesting_and_disjoint_casts() {
    // List<?> is NOT assignable to List<Object>; ArrayList<? extends Number> is NOT List<Number>.
    assert_compile_fails_containing(
        &[(
            "WildInvariance.java",
            "
import java.util.*;
class WildInvariance {
    void f(List<?> w, ArrayList<? extends Number> an) {
        List<Object> lo = w;
        List<Number> ln = an;
    }
}
",
        )],
        &["incompatible types"],
    );

    // Nested raw type argument List<List> is NOT assignable to List<List<String>>.
    assert_compile_fails_containing(
        &[(
            "NestedRaw.java",
            "
import java.util.*;
class NestedRaw {
    void f(List<List> rawNested) {
        List<List<String>> typed = rawNested;
    }
}
",
        )],
        &["incompatible types"],
    );

    // Provably distinct parameterized cast and disjoint sealed cast are rejected.
    assert_compile_fails_containing(
        &[(
            "BadCasts.java",
            "
import java.util.*;
sealed interface Shape permits Circle, Square {}
final class Circle implements Shape {}
final class Square implements Shape {}
class BadCasts {
    void f(List<Integer> ints, Square sq) {
        List<String> strs = (List<String>) ints;
        Circle c = (Circle) sq;
    }
}
",
        )],
        &["cannot be converted to"],
    );

    // Capture conversion, upward projection for `var`, and JLS §18.3 inference + GLB work cleanly.
    let ok_src = r#"
import java.util.*;
public class CaptureInference {
    static <T> T pick(T a, T b) { return a; }
    static <T> T first(List<T> xs) { return xs.get(0); }

    public static void main(String[] args) {
        List<? extends Number> nums = List.of(10, 20);
        var n = first(nums);
        Comparable<?> cmp = pick("a", 1);
        System.out.println(n.intValue() + ":" + cmp.getClass().getSimpleName());
    }
}
"#;
    let _ = run_differential(
        &[("CaptureInference.java", ok_src)],
        "CaptureInference",
        SourceVersion::Java25,
        &[],
        |_| {},
    );
}

#[test]
fn flow_try_finally_abrupt_transfers_loops_and_local_class_finals() {
    // Abrupt break through finally initializes blank final; throwing finally discards break DA.
    let ok_src = r#"
public class FlowParity {
    public static void main(String[] args) {
        final int x;
        block: {
            try {
                break block;
            } finally {
                x = 42;
            }
        }
        int y;
        loop: while (true) {
            try {
                break loop;
            } finally {
                y = 99;
            }
        }
        class Local {
            final int v;
            Local(int n) { this.v = n; }
        }
        record LocalRec(int k) {
            LocalRec {
                if (k < 0) k = 0;
            }
        }
        System.out.println(x + ":" + y + ":" + new Local(3).v + ":" + new LocalRec(-5).k());
    }
}
"#;
    let _ = run_differential(
        &[("FlowParity.java", ok_src)],
        "FlowParity",
        SourceVersion::Java25,
        &[],
        |_| {},
    );

    // Non-unconditional pattern in switch does NOT initialize blank final.
    assert_compile_fails_containing(
        &[(
            "NonUncondSwitch.java",
            "
class NonUncondSwitch {
    int f(Object o) {
        int x;
        switch (o) {
            case String s: x = 1; break;
        }
        return x;
    }
}
",
        )],
        &["might not have been initialized"],
    );

    // Unreachable statement inside classic switch arm.
    assert_compile_fails_containing(
        &[(
            "SwitchUnreach.java",
            "
class SwitchUnreach {
    void f(int x) {
        switch (x) {
            case 1:
                return;
                int dead = 2;
        }
    }
}
",
        )],
        &["unreachable statement"],
    );

    // Local class blank final uninitialized in constructor.
    assert_compile_fails_containing(
        &[(
            "LocalBlankFinal.java",
            "
class LocalBlankFinal {
    void f() {
        class L {
            final int missing;
            L() {}
        }
    }
}
",
        )],
        &["variable missing might not have been initialized"],
    );
}

#[test]
fn access_protected_cross_package_receiver_enforcement() {
    let base = "
package p1;
public class Base {
    protected int secret = 1;
    protected int touch() { return secret; }
}
";
    // Cross-package subclass accessing protected member through a Base reference (illegal per JLS §6.6.2).
    let bad_sub = "
package p2;
import p1.Base;
public class BadSub extends Base {
    int bad(Base other) {
        return other.touch();
    }
}
";
    assert_compile_fails_containing(
        &[("p1/Base.java", base), ("p2/BadSub.java", bad_sub)],
        &["has protected access"],
    );

    // Cross-package subclass accessing protected member through `this` or `GoodSub` reference is valid.
    let good_sub = "
package p2;
import p1.Base;
public class GoodSub extends Base {
    int ok(GoodSub other) { return this.touch() + other.touch(); }
    public static void main(String[] args) {
        GoodSub g = new GoodSub();
        System.out.println(g.ok(g));
    }
}
";
    let _ = run_differential(
        &[("p1/Base.java", base), ("p2/GoodSub.java", good_sub)],
        "p2.GoodSub",
        SourceVersion::Java25,
        &[],
        |_| {},
    );
}

#[test]
fn lambdas_method_refs_switches_records_and_enums_checks() {
    // Generic SAM cannot be implemented by a lambda expression.
    assert_compile_fails_containing(
        &[(
            "GenericSam.java",
            "
interface Gen { <T> T id(T x); }
class GenericSam {
    Gen g = x -> x;
}
",
        )],
        &["target method id is generic"],
    );

    // Explicit lambda parameter type mismatch.
    assert_compile_fails_containing(
        &[(
            "BadLambdaParam.java",
            "
import java.util.function.Function;
class BadLambdaParam {
    Function<String, Integer> f = (Integer s) -> 1;
}
",
        )],
        &["incompatible parameter types in lambda expression"],
    );

    // Switch pattern dominating constant + invalid `case null` combination.
    assert_compile_fails_containing(
        &[(
            "SwitchDom.java",
            r#"
class SwitchDom {
    int f(Object o) {
        return switch (o) {
            case String s -> 1;
            case "hello" -> 2;
            default -> 0;
        };
    }
}
"#,
        )],
        &["dominated by a preceding case label"],
    );
    assert_compile_fails_containing(
        &[(
            "BadNullCombo.java",
            r#"
class BadNullCombo {
    int f(String s) {
        return switch (s) {
            case null, "a" -> 1;
            default -> 2;
        };
    }
}
"#,
        )],
        &["invalid case label combination"],
    );

    // Strict record & enum diagnostics.
    assert_compile_fails_containing(
        &[(
            "BadRecord.java",
            "
record BadRecord(int x, int x, String toString) {
    { }
    native void nope();
    BadRecord {
        this.x = 1;
        return;
    }
}
",
        )],
        &[
            "duplicate record component x",
            "illegal record component name toString",
            "instance initializers not allowed in records",
            "modifier native not allowed here",
            "cannot assign a value to final variable x",
            "compact constructor must not have return statements",
        ],
    );
    assert_compile_fails_containing(
        &[(
            "BadEnum.java",
            "
enum BadEnum {
    A, A;
    public BadEnum() {}
    abstract int go();
}
",
        )],
        &[
            "variable A is already defined in enum BadEnum",
            "modifier public not allowed here",
            "does not override abstract method",
        ],
    );

    // Explicit method-ref type arguments + parameterized sealed exhaustiveness run cleanly.
    let ok_src = r#"
import java.util.function.UnaryOperator;
sealed interface Box<T> permits Full, Empty {}
record Full<T>(T value) implements Box<T> {}
record Empty<T>() implements Box<T> {}

public class FeatureParity {
    static <T> T id(T x) { return x; }

    static String describe(Box<String> b) {
        return switch (b) {
            case Full<String>(var s) -> "full:" + s;
            case Empty<String>() -> "empty";
        };
    }

    public static void main(String[] args) {
        UnaryOperator<String> op = FeatureParity::<String>id;
        System.out.println(op.apply("ok") + "|" + describe(new Full<>("hi")) + "|" + describe(new Empty<>()));
    }
}
"#;
    let _ = run_differential(
        &[("FeatureParity.java", ok_src)],
        "FeatureParity",
        SourceVersion::Java25,
        &[],
        |_| {},
    );
}

#[test]
fn annotations_target_repeatable_and_type_use_reflection_parity() {
    // @Target enforcement, cyclic @interface, bad @Repeatable container, and container coexistence.
    assert_compile_fails_containing(
        &[(
            "BadAnns.java",
            "
import java.lang.annotation.*;
@Target(ElementType.METHOD)
@interface OnlyMethod {}

@interface CycleA { CycleB b(); }
@interface CycleB { CycleA a(); }

@interface BadContainer { int value(); }
@Repeatable(BadContainer.class)
@interface BadRep {}

@OnlyMethod
class BadAnns {}
",
        )],
        &[
            "annotation interface not applicable to this kind of declaration",
            "cyclic annotation element type",
            "invalid @Repeatable container",
        ],
    );

    // RuntimeVisibleTypeAnnotations on field, method return/param, and class supertype match OpenJDK reflection!
    let type_ann_src = r#"
import java.lang.annotation.*;
import java.lang.reflect.*;
import java.util.*;

@Retention(RetentionPolicy.RUNTIME)
@Target(ElementType.TYPE_USE)
@interface TA { String value(); }

public class TypeAnnParity extends @TA("super") ArrayList<@TA("superArg") String> {
    public @TA("field") List<@TA("elem") String> items;

    public @TA("ret") String greet(@TA("param") String name) {
        return name;
    }

    public static void main(String[] args) throws Exception {
        Field f = TypeAnnParity.class.getField("items");
        System.out.println("fieldDecl=" + f.getAnnotations().length);
        System.out.println("fieldTA=" + f.getAnnotatedType().getAnnotation(TA.class).value());
        AnnotatedParameterizedType apt = (AnnotatedParameterizedType) f.getAnnotatedType();
        System.out.println("elemTA=" + apt.getAnnotatedActualTypeArguments()[0].getAnnotation(TA.class).value());

        Method m = TypeAnnParity.class.getMethod("greet", String.class);
        System.out.println("retTA=" + m.getAnnotatedReturnType().getAnnotation(TA.class).value());
        System.out.println("paramTA=" + m.getAnnotatedParameterTypes()[0].getAnnotation(TA.class).value());

        AnnotatedType sup = TypeAnnParity.class.getAnnotatedSuperclass();
        System.out.println("superTA=" + sup.getAnnotation(TA.class).value());
    }
}
"#;
    let Some(diff) = run_differential(
        &[("TypeAnnParity.java", type_ann_src)],
        "TypeAnnParity",
        SourceVersion::Java25,
        &[],
        |_| {},
    ) else {
        return;
    };
    let cf = diff.ristretto_cf("TypeAnnParity");
    let has_super_ta = cf.attributes.iter().any(|a| {
        matches!(
            a,
            Attribute::RuntimeVisibleTypeAnnotations { type_annotations, .. }
                if type_annotations.iter().any(|ta| matches!(
                    ta.target_type,
                    TargetType::SuperType { supertype_index: 0xFFFF, .. }
                ))
        )
    });
    assert!(
        has_super_ta,
        "ClassFile must emit RuntimeVisibleTypeAnnotations for annotated superclass"
    );
}

#[test]
fn java8_release_compiles_cleanly_for_type_annotations_and_switches() {
    let src = r#"
import java.lang.annotation.*;
@Retention(RetentionPolicy.RUNTIME)
@Target(ElementType.TYPE_USE)
@interface NonNull {}

public class Java8Check {
    @NonNull String s = "ok";
    enum E { A, B, C }
    int pick(E e) {
        switch (e) {
            case A: return 1;
            case B: return 2;
            default: return 3;
        }
    }
}
"#;
    let _ = assert_compiles_with_version(&[("Java8Check.java", src)], SourceVersion::Java8);
}

#[test]
fn generics_inference_bounds_wildcards_and_owner_subtyping() {
    // Positive differential tests: capture isolation, shadowed inner type params,
    // inter-var bound propagation, wildcard equality, anonymous interface diamond, raw inner class.
    let pos_src = r#"
import java.util.*;
import java.util.function.*;

public class GenericSoundnessPos<K, V> {
    class Entry<K, V> {
        final K k;
        final V v;
        Entry<K, V> next;
        Entry(K k, V v, Entry<K, V> next) {
            this.k = k;
            this.v = v;
            this.next = next;
        }
    }

    class RawMember {
        int tag() { return 7; }
    }

    static <A, B extends List<A>> A head(B xs) {
        return xs.get(0);
    }

    static <T> boolean sameFirst(List<? extends T> a, List<? extends T> b) {
        return Objects.equals(a.get(0), b.get(0));
    }

    public static void main(String[] args) {
        GenericSoundnessPos<String, Integer> outer = new GenericSoundnessPos<>();
        GenericSoundnessPos<String, Integer>.Entry<Integer, String> e1 = outer.new Entry<>(1, "a", null);
        GenericSoundnessPos<String, Integer>.Entry<Integer, String> e2 = outer.new Entry<>(2, "b", e1);
        GenericSoundnessPos.RawMember rm = outer.new RawMember();
        Function<String, Integer> fn = new Function<>() {
            @Override
            public Integer apply(String s) {
                return s.length();
            }
        };
        String h = head(List.of("hello", "world"));
        boolean sf = sameFirst(List.of("x"), List.of("x"));
        System.out.println(e2.k + ":" + e2.next.v + ":" + rm.tag() + ":" + fn.apply(h) + ":" + sf);
    }
}
"#;
    let _ = run_differential(
        &[("GenericSoundnessPos.java", pos_src)],
        "GenericSoundnessPos",
        SourceVersion::Java25,
        &[],
        |_| {},
    );

    // 1. Enclosing generic owner mismatch must be rejected.
    assert_compile_fails_containing(
        &[(
            "OwnerMismatch.java",
            "
class Outer<T> {
    class Inner {}
    void test(Outer<String>.Inner a) {
        Outer<Integer>.Inner b = a;
    }
}
",
        )],
        &["incompatible types"],
    );

    // 2. Shared generic superinterface disjoint cast must be rejected.
    assert_compile_fails_containing(
        &[(
            "SharedSuperDisjoint.java",
            "
interface BoxI<T> {}
class StrImpl implements BoxI<String> {}
class IntImpl implements BoxI<Integer> {}
class SharedSuperDisjoint {
    IntImpl bad(StrImpl s) {
        return (IntImpl) s;
    }
}
",
        )],
        &["incompatible types"],
    );

    // 3. Return-only type-param bound violations (target-inferred and explicit) + poly-arg bound violation.
    assert_compile_fails_containing(
        &[(
            "BoundViolations.java",
            "
import java.util.function.Supplier;
class BoundViolations {
    static <T extends Number> T make() { return null; }
    static <T extends Number> T apply(Supplier<T> s) { return s.get(); }
    void bad() {
        String a = make();
        Object b = BoundViolations.<String>make();
        Object c = apply(() -> \"not-a-number\");
    }
}
",
        )],
        &["does not conform to upper bound"],
    );

    // 4. Diamond with explicit constructor type args and non-denotable anonymous diamond.
    assert_compile_fails_containing(
        &[(
            "BadDiamonds.java",
            "
import java.util.List;
class Box<T> {
    <U> Box(T x) {}
}
class BadDiamonds {
    void test(List<?> wild) {
        Box<String> a = new <Integer>Box<>(\"hi\");
        var b = new Box<>(wild.get(0)) {};
    }
}
",
        )],
        &[
            "cannot use '<>' with explicit type arguments for constructor",
            "non-denotable",
        ],
    );

    // 5. Static-context type-variable leaks (static nested class and local class in static method).
    assert_compile_fails_containing(
        &[(
            "StaticTvLeak.java",
            "
class StaticTvLeak<T> {
    static class Nested {
        T field;
    }
    static void m() {
        class Local {
            T field;
        }
    }
}
",
        )],
        &["cannot find symbol"],
    );

    // 6. Parameterized and TypeVar `.class` literals must be rejected.
    assert_compile_fails_containing(
        &[(
            "BadClassLiterals.java",
            "
import java.util.List;
class BadClassLiterals<T> {
    void f() {
        Class<?> a = List<String>.class;
        Class<?> b = List<String>[].class;
        Class<?> c = T.class;
        Class<?> d = T[].class;
    }
}
",
        )],
        &[
            "cannot select from parameterized type",
            "cannot select from a type variable",
        ],
    );
}

#[test]
fn method_refs_and_poly_pertinence_parity() {
    // Positive differential test: typed lambda, exact method ref, and conditional branch disambiguation.
    let pos_src = r#"
import java.util.function.*;

public class PolyPertinencePos {
    interface StrSink { void accept(String s); }
    interface IntSink { void accept(Integer i); }
    static String pickLambda(StrSink c) { c.accept("ok"); return "str"; }
    static String pickLambda(IntSink c) { c.accept(1); return "int"; }

    static String pickVoid(Runnable r) { r.run(); return "run"; }
    static String pickVoid(Supplier<String> s) { return s.get(); }

    static String pickRet(ToIntFunction<String> f) { return "len:" + f.applyAsInt("abc"); }
    static String pickRet(UnaryOperator<String> f) { return "str:" + f.apply("abc"); }

    static <T> T emptyVal() { return null; }
    static String pickCond(String s) { return "S:" + s; }
    static String pickCond(Integer i) { return "I:" + i; }

    static void noop() {}

    public static void main(String[] args) {
        System.out.println(pickLambda((String s) -> {}));
        System.out.println(pickLambda((Integer i) -> {}));
        System.out.println(pickVoid(PolyPertinencePos::noop));
        System.out.println(pickRet(String::length));
        System.out.println(pickCond(args.length == 0 ? "hi" : emptyVal()));
    }
}
"#;
    let _ = run_differential(
        &[("PolyPertinencePos.java", pos_src)],
        "PolyPertinencePos",
        SourceVersion::Java25,
        &[],
        |_| {},
    );

    // Negative checks: non-reifiable array ctor ref, abstract/interface/enum/TypeVar ctor refs,
    // inaccessible private method ref, and static vs unbound-instance cross-phase ambiguity.
    assert_compile_fails_containing(
        &[
            (
                "SecretHolder.java",
                "
class SecretHolder {
    private static String secret() { return \"shh\"; }
}
",
            ),
            (
                "BadMethodRefs.java",
                "
import java.util.List;
import java.util.function.*;
abstract class Abs {}
enum Kind { A }
class BadMethodRefs<T> {
    void f() {
        IntFunction<List<String>[]> a = List<String>[]::new;
        IntFunction<T[]> b = T[]::new;
        Supplier<Abs> c = Abs::new;
        Supplier<Runnable> d = Runnable::new;
        Supplier<Kind> e = Kind::new;
        Supplier<T> g = T::new;
        Supplier<String> h = SecretHolder::secret;
        Function<Integer, String> amb = Integer::toString;
    }
}
",
            ),
        ],
        &[
            "generic array creation",
            "is abstract; cannot be instantiated",
            "enum types may not be instantiated",
            "cannot be instantiated directly",
            "reference to toString is ambiguous",
        ],
    );
}

#[test]
fn flow_analysis_blank_finals_do_while_and_exhaustive_switch_da() {
    // Positive differential test: exhaustive sealed switch DA, abrupt do-while, @SuppressWarnings in flow.
    let pos_src = r#"
public class FlowSoundnessPos {
    sealed interface Shape permits Circle, Rect {}
    record Circle(int r) implements Shape {}
    record Rect(int w, int h) implements Shape {}

    static int area(Shape s) {
        final int out;
        switch (s) {
            case Circle c -> out = c.r() * c.r();
            case Rect r -> out = r.w() * r.h();
        }
        return out;
    }

    static int abruptDoWhile(boolean flag) {
        do {
            return 99;
        } while (flag);
    }

    @SuppressWarnings("finally")
    static int suppressedFinally() {
        try {
            return 1;
        } finally {
            return 2;
        }
    }

    public static void main(String[] args) {
        System.out.println(area(new Circle(3)) + "," + area(new Rect(4, 5)));
        System.out.println(abruptDoWhile(false) + "," + suppressedFinally());
    }
}
"#;
    let _ = run_differential(
        &[("FlowSoundnessPos.java", pos_src)],
        "FlowSoundnessPos",
        SourceVersion::Java25,
        &[],
        |_| {},
    );

    // Negative: early return in constructor leaving blank final unassigned, simple-name read before assign,
    // nested class unassigned static final & abrupt static initializer.
    assert_compile_fails_containing(
        &[(
            "BadFlowFinals.java",
            "
class BadFlowFinals {
    final int x;
    final int y;
    BadFlowFinals(boolean early) {
        int badRead = x;
        if (early) return;
        x = 1;
        y = badRead;
    }
    void localTest() {
        class LocalUninit {
            static final int UNINIT;
        }
        class LocalAbrupt {
            static {
                throw new RuntimeException();
            }
        }
    }
}
",
        )],
        &[
            "variable x might not have been initialized",
            "variable y might not have been initialized",
            "variable UNINIT might not have been initialized",
            "initializer must be able to complete normally",
        ],
    );
}

#[test]
fn hierarchy_sealed_static_hiding_records_annotations_modules_and_lints() {
    // Positive differential test: multi-level sealed generic record exhaustiveness,
    // covariant non-generic override of generic method, valid @SafeVarargs.
    let pos_src = r#"
import java.util.List;

public class HierarchyPos {
    sealed interface S<T> permits Mid {}
    sealed interface Mid<T> extends S<T> permits Box {}
    record Box<T>(T val) implements Mid<T> {}
    record Pair<A, B>(A first, B second) {}

    static int unwrap(Pair<S<String>, S<Integer>> p) {
        return switch (p) {
            case Pair(Box(String s), Box(Integer i)) -> s.length() + i;
        };
    }

    static class GenBase {
        <T> Object get() { return "base"; }
    }
    static class CovSub extends GenBase {
        @Override
        String get() { return "sub"; }
    }

    @SafeVarargs
    static <T> int countStatic(T... xs) { return xs.length; }

    @SafeVarargs
    final <T> int countFinal(T... xs) { return xs.length; }

    @SafeVarargs
    private <T> int countPrivate(T... xs) { return xs.length; }

    @SafeVarargs
    HierarchyPos(List<String>... lists) {}

    public static void main(String[] args) {
        HierarchyPos h = new HierarchyPos(List.of("a"));
        System.out.println(unwrap(new Pair<>(new Box<>("hi"), new Box<>(5))));
        System.out.println(new CovSub().get());
        System.out.println(countStatic("a", "b") + "," + h.countFinal(1) + "," + h.countPrivate(2, 3, 4));
    }
}
"#;
    let _ = run_differential(
        &[("HierarchyPos.java", pos_src)],
        "HierarchyPos",
        SourceVersion::Java25,
        &[],
        |_| {},
    );

    // Negative: sealed rules (non-sealed without sealed super, permits on non-sealed,
    // empty sealed, duplicate permits).
    assert_compile_fails_containing(
        &[(
            "BadSealed.java",
            "
non-sealed class BadNonSealed {}
class BadPermits permits SubA {}
final class SubA extends BadPermits {}
sealed class EmptySealed {}
sealed class DupPermits permits DupSub, DupSub {}
final class DupSub extends DupPermits {}
",
        )],
        &[
            "does not have any sealed supertypes",
            "must be declared sealed",
            "sealed class must have subclasses",
            "repeated permitted subtype",
        ],
    );

    // Negative: static hiding (final, visibility, return type) + abstract interface return conflict.
    assert_compile_fails_containing(
        &[(
            "BadHidingAndAbstract.java",
            "
class BaseH {
    public static final void fin() {}
    public static void pub() {}
    public static int ret() { return 1; }
}
class SubH extends BaseH {
    public static void fin() {}
    static void pub() {}
    public static String ret() { return \"x\"; }
}
interface I1 { int m(); }
interface I2 { String m(); }
interface IBoth extends I1, I2 {}
",
        )],
        &[
            "cannot hide fin in BaseH: overridden method is final",
            "attempting to assign weaker access privileges",
            "is not compatible with int",
            "unrelated return types",
        ],
    );

    // Negative: annotation element overriding Object/Annotation + @Repeatable meta-annotations + @SafeVarargs.
    assert_compile_fails_containing(
        &[(
            "BadAnnAndVarargs.java",
            "
import java.lang.annotation.*;

@interface BadElem {
    String toString();
    Class<?> annotationType();
}

@Retention(RetentionPolicy.RUNTIME)
@Target(ElementType.METHOD)
@Documented
@Inherited
@Repeatable(BadContainer.class)
@interface RepAnn {}

@Retention(RetentionPolicy.CLASS)
@Target({ElementType.METHOD, ElementType.FIELD})
@interface BadContainer {
    RepAnn[] value();
}

class BadVarargs {
    @SafeVarargs
    static void notVarargs(int x) {}

    @SafeVarargs
    <T> void nonFinalInstance(T... xs) {}

    @SafeVarargs
    BadVarargs(int x) {}
}
",
        )],
        &[
            "cannot override method in java.lang.Object or java.lang.annotation.Annotation",
            "retention of containing annotation",
            "target of container annotation",
            "is not @Documented",
            "is not @Inherited",
            "is not a varargs method",
            "is not final",
            "is not a varargs constructor",
        ],
    );

    // JPMS: a service may be an interface, but the service definition cannot be an enum.
    let _ = assert_compiles_ok(&[
        ("module-info.java", "module svc.user { uses p.MyService; }"),
        (
            "p/MyService.java",
            "package p; public interface MyService {}",
        ),
    ]);
    assert_compile_fails_containing(
        &[
            (
                "module-info.java",
                "module svc.user { uses p.MyServiceEnum; }",
            ),
            (
                "p/MyServiceEnum.java",
                "package p; public enum MyServiceEnum { A }",
            ),
        ],
        &["the service definition is an enum"],
    );
    // Split package across two read modules is rejected.
    assert_compile_fails_containing(
        &[
            ("ma/module-info.java", "module ma { exports shared; }"),
            ("ma/shared/A.java", "package shared; public class A {}"),
            ("mb/module-info.java", "module mb { exports shared; }"),
            ("mb/shared/B.java", "package shared; public class B {}"),
            (
                "mc/module-info.java",
                "module mc { requires ma; requires mb; }",
            ),
            ("mc/app/Main.java", "package app; public class Main {}"),
        ],
        &["reads package shared from both"],
    );

    // Lint checks: `-Xlint:rawtypes,serial,unchecked` + `@SuppressWarnings`.
    let Some(jdk_home) = crate::harness::openjdk_25_home() else {
        return;
    };
    let lint_src = r#"
import java.io.Serializable;
import java.util.*;

class MissingSerial implements Serializable {}

@SuppressWarnings("serial")
class SuppressedSerial implements Serializable {}

enum SerialEnum implements Serializable { A }

class LintSamples {
    List rawField;

    <T> void unsafeVarargs(T... xs) {}

    void use() {
        List xs = new ArrayList();
        xs.add("hi");
        int n = xs.size();
        Class<?> c = List.class;
        boolean b = xs instanceof List;
        List<String> ok = new ArrayList<>();
        unsafeVarargs(List.of("a"));
        List<String> safe = List.of("a", "b");
        if (n + safe.size() + ok.size() > 0 && c != null && b) {}
    }
}
"#;
    let compiler = ristretto_compiler::Compiler::new(ristretto_compiler::CompilerOptions {
        java_home: Some(jdk_home.clone()),
        lint: ristretto_compiler::LintOptions {
            enabled: ["rawtypes", "serial", "unchecked"]
                .into_iter()
                .map(str::to_string)
                .collect(),
            ..ristretto_compiler::LintOptions::default()
        },
        ..ristretto_compiler::CompilerOptions::default()
    })
    .expect("create compiler with lint options");
    let out = compiler
        .compile_sources(&[SourceUnit::new("LintSamples.java", lint_src)])
        .expect("lint sample should compile with warnings");
    let warnings: Vec<String> = out
        .diagnostics
        .iter()
        .map(|d| format!("[{:?}] {}", d.code, d.message))
        .collect();
    let joined = warnings.join("\n");
    assert!(
        joined.contains("found raw type: java.util.List"),
        "expected rawtypes warning on raw List, got:\n{joined}"
    );
    assert!(
        joined.contains("found raw type: java.util.ArrayList"),
        "expected rawtypes warning on raw new ArrayList(), got:\n{joined}"
    );
    assert!(
        joined.contains("serializable class MissingSerial has no definition of serialVersionUID"),
        "expected serial warning on MissingSerial, got:\n{joined}"
    );
    assert!(
        !joined.contains("SuppressedSerial") && !joined.contains("SerialEnum"),
        "SuppressedSerial and SerialEnum must not emit serial warnings:\n{joined}"
    );
    assert!(
        joined.contains("unchecked call to add"),
        "expected unchecked raw-receiver call warning on xs.add, got:\n{joined}"
    );
    assert!(
        !joined.contains("unchecked call to size"),
        "xs.size() must not emit unchecked warning:\n{joined}"
    );
    assert!(
        joined.contains("Possible heap pollution from parameterized vararg type"),
        "expected heap pollution warning on non-@SafeVarargs varargs decl, got:\n{joined}"
    );
    assert!(
        joined.contains("unchecked generic array creation for varargs parameter"),
        "expected unchecked generic array creation warning at varargs call site, got:\n{joined}"
    );
}
