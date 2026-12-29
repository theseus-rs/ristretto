//! Deep bytecode emission and codegen coverage tests targeting `codegen/emit_body.rs`,
//! `codegen/emit_class.rs`, `codegen/private_access.rs`, `codegen/code.rs`, `codegen/cp.rs`,
//! and `codegen/jni_header.rs`.

use crate::harness::{openjdk_25_home, shared_classpath};
use ristretto_compiler::{
    Compiler, CompilerOptions, DebugInfo, SourceUnit, SourceVersion, TargetVersion,
};
use std::collections::BTreeMap;
use std::fmt::Write as _;

fn compile_with_opts(
    sources: &[(&str, &str)],
    opts_fn: impl FnOnce(&mut CompilerOptions),
) -> Option<BTreeMap<String, Vec<u8>>> {
    let jdk_home = openjdk_25_home()?;
    let cp = shared_classpath()?;
    let mut opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        verify_bytecode: true,
        parameters: true,
        debug_info: DebugInfo::all(),
        ..CompilerOptions::default()
    };
    opts_fn(&mut opts);
    let compiler = Compiler::with_classpath(opts, cp);
    let units: Vec<SourceUnit> = sources
        .iter()
        .map(|(p, s)| SourceUnit::new(*p, *s))
        .collect();
    match compiler.compile_sources(&units) {
        Ok(out) => Some(out.classes),
        Err(err) => panic!("expected codegen compilation to succeed, got:\n{err}"),
    }
}

// =============================================================================
// 1. emit_body.rs: extra dims, dead branches (while/for/ternary/switch/lambdas),
//    enum constructor `this(...)` delegation, enhanced-for unnamed var & widening,
//    wide local slot `Iinc_w` (>255 slots), string concat `\u0001` chunking,
//    long/double compound assignments & post-inc/dec (Dup2_x1/Dup2_x2),
//    ternary in branch_if_true & branch_if_false, inner ctor method refs,
//    unnamed/var patterns, primitive array ctor refs
// =============================================================================

#[test]
fn codegen_emit_body_control_flow_patterns_and_assignments() {
    let src = r#"
import java.util.*;
import java.util.function.*;

public class EmitBodyDeep {
    long instLong = 10L;
    double instDouble = 2.5;
    static long staticLong = 20L;
    static double staticDouble = 3.5;

    enum DelegatingEnum {
        A,
        B(42);
        final int v;
        DelegatingEnum() { this(7); }
        DelegatingEnum(int v) { this.v = v; }
    }

    class Inner {
        int v;
        Inner(int v) { this.v = v; }
    }

    record Box<T>(T value) {}
    record Pair(String a, int b) {}

    void extraDimsAndUnnamedFor(int[][] matrix, int[] ints, String[] strs) {
        int localArr[] = { 1, 2 };
        for (int row[] : matrix) {
            if (row == null) break;
        }
        for (var x : ints) {
            if (x < 0) continue;
        }
        for (long _ : ints) {
            // widening conversion into unnamed enhanced-for variable
        }
        for (Object _ : strs) {
            // reference widening into unnamed enhanced-for variable
        }
        int sum = localArr[0];
        if (sum > 0) return;
    }

    void deadBranchesAndTernaryBranches(boolean c, boolean a, boolean b) {
        if (false) {
            class DeadIfLocal {}
            Runnable r = () -> { class DeadInLam {} };
            Runnable r2 = () -> System.out.println();
            Supplier<Object> r3 = Object::new;
            Object q = this.new Inner(1);
            int sw = switch (1) { default -> 0; };
            switch (1) { case 1: break; }
            assert true : "dead assert";
        }
        // Constant and non-constant boolean ternaries in both branch_if_false and branch_if_true
        if (true ? a : b) {
            int x = 1;
        }
        if (false ? a : b) {
            int x = 2;
        }
        if (c ? a : b) {
            int x = 3;
        }
        if (!(true ? a : b)) {
            int x = 4;
        }
        if (!(false ? a : b)) {
            int x = 5;
        }
        if (!(c ? a : b)) {
            int x = 6;
        }
        while (c ? a : b) {
            break;
        }
        // Conditional where branches produce pattern bindings
        Object o = "hi";
        boolean pb = (o instanceof String s) ? (s.length() > 0) : false;
        boolean pb2 = !(o instanceof String s2) ? false : (s2.length() > 0);
        if (pb && pb2) return;
    }

    long longAndDoubleCompoundAndIncDec(long[] la, double[] da) {
        long localL = 1L;
        double localD = 1.0;
        long r1 = this.instLong++;
        long r2 = ++this.instLong;
        double r3 = this.instDouble--;
        double r4 = --this.instDouble;
        long r5 = (this.instLong) += 5L;
        double r6 = (this.instDouble) += 1.5;
        long r7 = staticLong++;
        long r8 = ++staticLong;
        double r9 = staticDouble += 2.0;
        long r10 = la[0]++;
        long r11 = ++la[0];
        double r12 = da[0] += 3.0;
        long r13 = la[0] += 4L;
        long r14 = (localL)++;
        localD += 2.0;
        return r1 + r2 + (long) r3 + (long) r4 + r5 + (long) r6 + r7 + r8 + (long) r9
            + r10 + r11 + (long) r12 + r13 + r14 + (long) localD;
    }

    String stringTagCompound(String s) {
        s += "\u0001";
        s += "\u0002";
        s += (Object) null;
        return s;
    }

    void patternsAndMethodRefs(Object o, Pair p) {
        if (o instanceof Pair(String s, _)) {
            s.length();
        }
        if (o instanceof Pair(var a, var b)) {
            int n = a.length() + b;
            if (n > 0) {}
        }
        if (p instanceof Pair(_, int _)) {}
        if (o instanceof Box(String s)) {
            s.length();
        }
        // Switch with String/Int constants mixed with type patterns (TypeSwitchCase::StringConst & IntConst)
        String strSel = "alpha";
        int swStr = switch (strSel) {
            case "alpha" -> 1;
            case "beta" -> 2;
            case String s -> s.length();
        };
        Integer boxInt = 5;
        int swInt = switch (boxInt) {
            case 1 -> 10;
            case 2 -> 20;
            case Integer iv -> iv;
        };
        // Empty string switch (still requires null check!)
        String emptySel = "x";
        switch (emptySel) {}
        // Fallthrough switch promoting a local variable
        switch (emptySel) {
            case "a":
                int promoted = 1;
                if (promoted > 0) break;
            case "b":
                break;
        }
        // Inner class constructor reference & primitive array constructor references
        IntFunction<Inner> innerRef = Inner::new;
        Inner inObj = innerRef.apply(swStr + swInt);
        IntFunction<boolean[]> ba = boolean[]::new;
        IntFunction<char[]> ca = char[]::new;
        IntFunction<float[]> fa = float[]::new;
        IntFunction<double[]> da = double[]::new;
        IntFunction<byte[]> bya = byte[]::new;
        IntFunction<short[]> sa = short[]::new;
        IntFunction<long[]> la = long[]::new;
        if (inObj != null && ba.apply(1).length + ca.apply(1).length + fa.apply(1).length
            + da.apply(1).length + bya.apply(1).length + sa.apply(1).length + la.apply(1).length > 0) {
            return;
        }
    }

    <T extends Integer> int unboxGeneric(T t) {
        int x = t;
        return x;
    }

    void lambdasCapturingInLoopsAndNested(int cap, EmitBodyDeep outer) {
        Runnable r = () -> {
            int i = 0;
            while (i < cap) {
                i++;
            }
            for (int j = 0; j < cap; j++) {
                Inner in = outer.new Inner(j);
                Function<Integer, Integer> f1 = a -> a + cap;
                BiFunction<Integer, Integer, Integer> f2 = (a, b) -> a + b + cap;
                BiFunction<Integer, Integer, Integer> f3 = (Integer a, Integer b) -> a + b + cap;
                Function<String, Integer> mr = String::length;
                Supplier<String> supMr = super::toString;
                if (in.v + f1.apply(1) + f2.apply(1, 2) + f3.apply(1, 2) + mr.apply("a") + supMr.get().length() < 0) {
                    break;
                }
            }
        };
        r.run();
    }
}
"#;
    let classes = compile_with_opts(&[("EmitBodyDeep.java", src)], |_| {});
    assert!(classes.is_none_or(|c| c.contains_key("EmitBodyDeep")));
}

#[test]
fn codegen_wide_iinc_and_chunked_tag_concat_and_peephole() {
    // 1. >255 local slots -> triggers Instruction::Iinc_w in both for-each and local++
    let mut wide_src = String::from("public class WideSlots {\n    int run(int[] arr) {\n");
    for i in 0..135 {
        let _ = writeln!(wide_src, "        long pad{i} = {i}L;");
    }
    wide_src.push_str("        int hi = 0;\n");
    wide_src.push_str("        hi++;\n");
    wide_src.push_str("        hi += 2;\n");
    wide_src.push_str("        for (int v : arr) { hi += v; }\n");
    wide_src.push_str("        return hi + (int) pad0 + (int) pad134;\n    }\n");

    // 2. >198 `\u0001` tag constants in one string concatenation -> triggers bsm_consts flush_chunk!
    wide_src.push_str("    String hugeTagConcat(String dyn) {\n        return dyn");
    for _ in 0..205 {
        wide_src.push_str(" + \"\\u0001\"");
    }
    wide_src.push_str(";\n    }\n");

    // 3. Peephole optimizer patterns (compiled with debug_info = none so store+load+ret triggers!)
    wide_src.push_str(
        "
    int peepInt(int x) {
        int t = (x + 0) * 1;
        return t;
    }
    long peepLong(long x) {
        long t = ((x + 0L) * 1L) / 1L;
        return t;
    }
    void peepPop() {
        long a = 100L;
        int b = 42;
        if (a > b) {}
    }
",
    );
    wide_src.push_str("}\n");

    // Compile with DebugInfo::none() to hit code.rs peephole optimization branches!
    let classes = compile_with_opts(&[("WideSlots.java", &wide_src)], |opts| {
        opts.debug_info = DebugInfo::none();
    });
    assert!(classes.is_none_or(|c| c.contains_key("WideSlots")));
}

// =============================================================================
// 2. emit_class.rs & cp.rs: enum $SwitchMap in compact file and Java 17 target,
//    IncompatibleClassChangeError, Java 8 StringBuilder concat, package-info
//    @Deprecated, interface assert ($assertionsDisabled PUBLIC), direct_assert
//    across all stmt/expr forms, open module / requires static / qualified exports
//    & opens, all primitive annotation element values, >255 CP LDC pre-seeding
// =============================================================================

#[test]
fn codegen_emit_class_asserts_modules_annotations_and_cp_preseeding() {
    let ext_enum = "package epkg; public enum Color { RED, GREEN, BLUE }";
    let pkg_info = "@Deprecated\npackage epkg;\n";

    // Target Java 17 to hit IncompatibleClassChangeError for exhaustive enum switch + $SwitchMap
    let sw17 = "
package epkg;
public class EnumSw17 {
    int f(Color c) {
        return switch (c) {
            case RED -> 1;
            case GREEN -> 2;
            case BLUE -> 3;
        };
    }
}
";
    let classes17 = compile_with_opts(
        &[
            ("epkg/package-info.java", pkg_info),
            ("epkg/Color.java", ext_enum),
            ("epkg/EnumSw17.java", sw17),
        ],
        |opts| {
            opts.source_version = SourceVersion::Java17;
            opts.target_version = TargetVersion(SourceVersion::Java17);
        },
    );
    assert!(classes17.is_none_or(|c| c.contains_key("epkg.package-info")));

    // Compact source file switching on an external enum (hits emit_class.rs L153-154!)
    let compact_sw = "
import epkg.Color;
void main() {
    Color c = Color.RED;
    switch (c) {
        case RED -> {}
        case GREEN -> {}
        case BLUE -> {}
    }
}
";
    let _ = compile_with_opts(
        &[
            ("epkg/Color.java", ext_enum),
            ("CompactSw.java", compact_sw),
        ],
        |_| {},
    );

    // Direct assert scanning across ALL statement/expression shapes + interface default assert
    // + all primitive annotation element types + TYPE_USE on record component + Interface.super.m()
    let all_asserts_and_anns = r#"
import java.lang.annotation.*;

@Retention(RetentionPolicy.RUNTIME)
@interface AllPrimsAnn {
    byte b();
    char c();
    short s();
    int i();
    long j();
    float f();
    double d();
    boolean z();
    String str();
}

@Target(ElementType.TYPE_USE)
@Retention(RetentionPolicy.RUNTIME)
@interface TypeUseAnn {}

interface IfaceWithAssert {
    default int ping() {
        assert true;
        return 1;
    }
}

@AllPrimsAnn(b = 1, c = 'a', s = 2, i = 3, j = 4L, f = 1.5f, d = 2.5, z = true, str = "ok")
public class AssertsAndMeta implements IfaceWithAssert {
    record RecWithTypeUse(@TypeUseAnn String name) {}

    class Inner {
        int callSuperIface() {
            return AssertsAndMeta.this.ping();
        }
    }
    int callIfaceDefault() {
        Runnable r = () -> {
            int v = IfaceWithAssert.super.ping();
            if (v > 0) {}
        };
        r.run();
        return IfaceWithAssert.super.ping();
    }

    static class Parent {
        Parent(int x) {}
    }

    static class Child extends Parent {
        Child(AssertsAndMeta outer, int x) {
            super(x + 1);
            assert x >= 0;
        }
    }

    void manyContexts(final int p, int[] arr, Object lock) throws Exception {
        int k = 0;
        for (k = 1; k < 2; k++) {
            assert k > 0;
        }
        for (int v : arr) {
            assert v >= 0;
        }
        synchronized (lock) {
            assert lock != null;
        }
        AutoCloseable ac = () -> {};
        try (AutoCloseable r1 = () -> {}; ac) {
            assert r1 != null;
        } finally {
            assert true;
        }
        lbl: {
            assert p >= 0;
            break lbl;
        }
        int sw = switch (p) {
            case 1 -> { assert true; yield 1; }
            case 2 -> 2;
            default -> throw new RuntimeException();
        };
        Object qn = this.new Inner();
        if (qn != null && sw > 0) return;
    }
}
"#;
    let classes25 = compile_with_opts(&[("AssertsAndMeta.java", all_asserts_and_anns)], |_| {});
    assert!(classes25.is_none_or(|c| c.contains_key("AssertsAndMeta")));

    // Open module with requires static & qualified exports + regular module with qualified opens
    let open_mod = "
open module demo.openmod {
    requires static java.sql;
    exports demo.api to java.base;
}
";
    let reg_mod = "
module demo.regmod {
    opens demo.impl to java.base;
}
";
    let api_cls = "package demo.api; public class Api {}";
    let impl_cls = "package demo.impl; public class Impl {}";
    let mod_classes = compile_with_opts(
        &[
            ("module-info.java", open_mod),
            ("demo/api/Api.java", api_cls),
        ],
        |_| {},
    );
    assert!(mod_classes.is_none_or(|c| c.contains_key("module-info")));
    let reg_classes = compile_with_opts(
        &[
            ("module-info.java", reg_mod),
            ("demo/impl/Impl.java", impl_cls),
        ],
        |_| {},
    );
    assert!(reg_classes.is_none_or(|c| c.contains_key("module-info")));

    // >260 distinct constants (strings, large ints, floats, plus duplicate UTF8s) to trigger
    // emit_class.rs LDC pre-seeding AND cp.rs preseed_ldc_constants (including existing UTF8 reuse)!
    let mut big_cp = String::from("public class BigCpPreseed {\n    int f0 = 0;\n");
    for i in 0..160 {
        let _ = writeln!(big_cp, "    static final String S{i} = \"str_val_{i}\";");
    }
    big_cp.push_str("    Object run(int k) {\n        String s = \"BigCpPreseed\";\n        int acc = 0;\n        float fl = 0.0f;\n");
    for i in 0..110 {
        let big_int = 100_000 + i;
        let _ = writeln!(
            big_cp,
            "        acc += {big_int} + \"s_{i}\".length() + \"BigCpPreseed\".length();"
        );
        let _ = writeln!(big_cp, "        fl += {i}.25f;");
    }
    big_cp.push_str("        return s + acc + fl + (true ? \"t\" : \"f\") + (false ? \"a\" : \"b\");\n    }\n}\n");
    let big_classes = compile_with_opts(&[("BigCpPreseed.java", &big_cp)], |_| {});
    assert!(big_classes.is_none_or(|c| c.contains_key("BigCpPreseed")));
}

// =============================================================================
// 3. codegen/private_access.rs: Java 8 legacy_private synthetic accessors for
//    fields (incl. parenthesized LHS & compound), methods with all slot types
//    (int/long/float/double/Object in slots 0..4+), private inner ctor with
//    captures, private method ref Outer::priv, enum body accessing outer private,
//    and Java 8 StringBuilder multi-chunk concat
// =============================================================================

#[test]
fn codegen_java8_legacy_private_accessors_and_stringbuilder() {
    let src = r#"
import java.util.function.*;

public class LegacyPriv {
    private int pInt = 1;
    private long pLong = 2L;
    private float pFloat = 3.0f;
    private double pDouble = 4.0;
    private String pStr = "a";

    private int privManyArgs(int a, long b, float c, double d, String e, int f, long g, float h, double i, Object j) {
        return a + (int) b + (int) c + (int) d + e.length() + f + (int) g + (int) h + (int) i + (j == null ? 0 : 1);
    }

    private static String privStatic(String s) {
        return s;
    }

    private int privInstance(String s) {
        return s.length() + pInt;
    }

    // Collide with default $$AccessTag name so private_access.rs hits the suffix loop!
    static class LegacyPriv$$AccessTag {}

    class PrivInner {
        private PrivInner(int x) {
            pInt += x;
        }
    }

    enum InnerEnum {
        ONE {
            int probe() {
                return new LegacyPriv().pInt;
            }
        };
        abstract int probe();
    }

    class Accessor {
        int accessAll(LegacyPriv outer, int cap) {
            (outer.pInt) = 10;
            (outer.pInt)++;
            (outer.pLong) += 5L;
            outer.pFloat += 1.0f;
            outer.pDouble += 2.0;
            outer.pStr += "b";
            int r = outer.privManyArgs(1, 2L, 3.0f, 4.0, "x", 5, 6L, 7.0f, 8.0, outer);
            Function<String, String> sf = LegacyPriv::privStatic;
            BiFunction<LegacyPriv, String, Integer> inf = LegacyPriv::privInstance;
            PrivInner pi = outer.new PrivInner(cap);
            class LocalPriv {
                private LocalPriv() {
                    int y = cap;
                    if (y > 0) {}
                }
            }
            LocalPriv lp = new LocalPriv();
            return r + sf.apply("z").length() + inf.apply(outer, "z")
                + (pi != null && lp != null ? 1 : 0) + InnerEnum.ONE.probe();
        }
    }

    String java8LongConcat(String dyn) {
        return dyn + "abc" + 123 + 4.5 + true + (Object) null;
    }
}
"#;
    let classes = compile_with_opts(&[("LegacyPriv.java", src)], |opts| {
        opts.source_version = SourceVersion::Java8;
        opts.target_version = TargetVersion(SourceVersion::Java8);
    });
    assert!(classes.is_none_or(|c| c.contains_key("LegacyPriv")));
}

// =============================================================================
// 4. codegen/jni_header.rs: emit_jni_headers wrapper, negative-zero/negative
//    double/float constants, intersection/generic native param types
// =============================================================================

#[test]
fn codegen_jni_header_generation() {
    let src = "
package jnipkg;

import java.io.Serializable;

public class NativeDemo {
    public static final float NEG_F = -1.0f;
    public static final double NEG_D = -1.0;
    public static final double NEG_ZERO = -0.0;
    public static final int K = 42;
    public native <T extends Number & Serializable> void nativeGeneric(T x, int[] arr, String s);
}
";
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let Some(cp) = shared_classpath() else {
        return;
    };
    let tmp = tempfile::tempdir().expect("create tempdir");
    let src_file = tmp.path().join("NativeDemo.java");
    std::fs::write(&src_file, src).expect("write NativeDemo.java");
    let opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        source_files: vec![src_file],
        output_dir: Some(tmp.path().to_path_buf()),
        header_output_dir: Some(tmp.path().to_path_buf()),
        ..CompilerOptions::default()
    };
    let compiler = Compiler::with_classpath(opts, cp);
    let out = compiler
        .compile_files()
        .expect("compile NativeDemo with header_output_dir");
    assert!(out.classes.contains_key("jnipkg.NativeDemo"));
    let header_path = tmp.path().join("jnipkg_NativeDemo.h");
    assert!(
        header_path.exists(),
        "expected JNI header at {header_path:?}"
    );
    let header_text = std::fs::read_to_string(&header_path).expect("read header");
    assert!(header_text.contains("Java_jnipkg_NativeDemo_nativeGeneric"));
}

// =============================================================================
// 5. Wave 2 codegen: sequential switch fallback (guarded String/Int), Java 8
//    string switch null check, Java 17 sealed switch IncompatibleClassChangeError,
//    generic enum switch checkcast, JEP 513 flexible ctor in inner & local class
//    (EARLY_OUTER & capture before super), serializable lambdas (emit_lambda_deserializer),
//    inner extending inner (sc_enc_opt), synthetic java.lang.Object
// =============================================================================

#[test]
fn wave2_codegen_switches_flexible_ctors_serializable_lambdas_and_object() {
    let src = r#"
import java.io.Serializable;
import java.util.function.*;

public class Wave2Codegen {
    int outerVal = 42;

    static class SuperBase {
        final int v;
        SuperBase(int v) { this.v = v; }
    }

    // Flexible constructor body (JEP 513) in inner class referencing outer before super()
    class EarlyInner extends SuperBase {
        EarlyInner() {
            int tmp = Wave2Codegen.this.outerVal;
            super(tmp + 1);
        }
    }

    // Inner class extending another inner class (sc_enc_opt in emit_implicit_super_call)
    class BaseInner {}
    class SubInner extends BaseInner {}

    void earlyLocalCapture(int cap) {
        class EarlyLocal extends SuperBase {
            EarlyLocal() {
                int x = cap + 1;
                super(x);
            }
        }
        EarlyLocal el = new EarlyLocal();
        if (el.v > 0) {}
    }

    // Sequential emit_switch fallback via pattern/guard mixed with constant String & Integer labels
    int guardedSwitches(String s, Integer bi, Object o, boolean flag) {
        int r1 = switch (s) {
            case "a" -> 1;
            case "b" -> 2;
            case String st when flag -> st.length();
            case null, default -> 3;
        };
        int r2 = switch (bi) {
            case 1 -> 10;
            case 2 -> 20;
            case Integer iv when flag -> iv;
            case null, default -> 30;
        };
        int r3 = switch (o) {
            case String st when st.isEmpty() -> 1;
            case Object _ -> 2;
        };
        return r1 + r2 + r3;
    }

    // Serializable lambdas exercising emit_lambda_deserializer with primitive & reference args
    Object serializableLambdas(int cap) {
        Runnable r = (Serializable & Runnable) () -> { int x = cap; if (x > 0) {} };
        IntUnaryOperator u = (Serializable & IntUnaryOperator) x -> x + cap;
        Function<String, Integer> f = (Serializable & Function<String, Integer>) s -> s.length();
        return new Object[] { r, u, f };
    }
}
"#;
    let classes = compile_with_opts(&[("Wave2Codegen.java", src)], |_| {});
    assert!(classes.is_none_or(|c| c.contains_key("Wave2Codegen")));

    // Java 8 String switch (hits getClass() null check in emit_body.rs L3414-3439!)
    let sw8 = r#"
public class Java8StrSwitch {
    int f(String s) {
        switch (s) {
            case "alpha": return 1;
            case "beta": return 2;
            default: return 0;
        }
    }
}
"#;
    let c8 = compile_with_opts(&[("Java8StrSwitch.java", sw8)], |opts| {
        opts.source_version = SourceVersion::Java8;
        opts.target_version = TargetVersion(SourceVersion::Java8);
    });
    assert!(c8.is_none_or(|c| c.contains_key("Java8StrSwitch")));

    // Java 17 exhaustive sealed switch expression (hits IncompatibleClassChangeError!)
    let sealed17 = "
public class SealedSw17 {
    sealed interface S permits A, B {}
    static final class A implements S {}
    static final class B implements S {}
    int f(S s) {
        return switch (s) {
            case A a -> 1;
            case B b -> 2;
        };
    }
}
";
    let _ = compile_with_opts(&[("SealedSw17.java", sealed17)], |opts| {
        opts.source_version = SourceVersion::Java21;
        opts.target_version = TargetVersion(SourceVersion::Java21);
    });

    // Synthetic java.lang.Object compilation on empty classpath (hits enter.rs L1667 & emit_class.rs L451, L2395!)
    let obj_src = "package java.lang; public class Object { public Object() {} }";
    let obj_opts = CompilerOptions {
        no_system: true,
        source_version: SourceVersion::Java8,
        target_version: TargetVersion(SourceVersion::Java8),
        use_default_class_path: false,
        verify_bytecode: false,
        ..CompilerOptions::default()
    };
    let obj_compiler = Compiler::with_classpath(
        obj_opts,
        std::sync::Arc::new(ristretto_compiler::ClassPathIndex::empty()),
    );
    let c_obj = obj_compiler
        .compile_sources(&[SourceUnit::new("java/lang/Object.java", obj_src)])
        .expect("compile synthetic java.lang.Object");
    assert!(c_obj.classes.contains_key("java.lang.Object"));

    // >240 string switch cases + pattern forces sequential emit_switch (hits L2572 & L1934-1944!)
    let mut big_sw = String::from(
        "public class BigTypeSwitch {\n    int f(String s) {\n        return switch (s) {\n",
    );
    for i in 0..245 {
        let _ = writeln!(big_sw, "            case \"k{i}\" -> {i};");
    }
    big_sw.push_str("            case String other -> other.length();\n        };\n    }\n");
    big_sw.push_str(
        "
    sealed interface Tag permits E {}
    enum E implements Tag { A, B }
    int genericEnumSwitch(Tag t) {
        return switch (t) {
            case E.A -> 1;
            case E.B -> 2;
        };
    }
}
",
    );
    let c_big = compile_with_opts(&[("BigTypeSwitch.java", &big_sw)], |_| {});
    assert!(c_big.is_none_or(|c| c.contains_key("BigTypeSwitch")));
}
