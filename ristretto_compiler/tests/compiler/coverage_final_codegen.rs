//! Final-polish codegen coverage tests targeting `codegen/emit_body.rs`,
//! `codegen/emit_class.rs`, `codegen/code.rs`, `codegen/cp.rs`, and
//! `codegen/private_access.rs`.

use crate::harness::{make_compiler, openjdk_25_home, shared_classpath, shared_release_classpath};
use ristretto_compiler::{
    ColorMode, Compiler, CompilerOptions, DebugInfo, ErrorFormat, SourceUnit, SourceVersion,
    TargetVersion,
};
use std::fmt::Write;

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

fn compile_ok_with_opts(sources: &[(&str, &str)], mutate: impl FnOnce(&mut CompilerOptions)) {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let mut opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        error_format: ErrorFormat::Classic,
        color_mode: ColorMode::Never,
        ..CompilerOptions::default()
    };
    mutate(&mut opts);
    let cp = if let Some(rel) = opts.release {
        let Some(c) = shared_release_classpath(rel) else {
            return;
        };
        c
    } else {
        let Some(c) = shared_classpath() else {
            return;
        };
        c
    };
    let compiler = Compiler::with_classpath(opts, cp);
    let units: Vec<SourceUnit> = sources
        .iter()
        .map(|(p, s)| SourceUnit::new(*p, *s))
        .collect();
    if let Err(err) = compiler.compile_sources(&units) {
        panic!("expected compilation to succeed, got:\n{err}");
    }
}

#[test]
fn test_codegen_preview_primitive_and_pattern_switches() {
    let src = r#"
enum Color { RED, GREEN, BLUE }
record BoxedInt(int v) {}
record Pair(Object a, Object b) {}
@java.lang.annotation.Target(java.lang.annotation.ElementType.TYPE_USE)
@interface TA {}

class SwitchCoverage {
    int switchIntegerIntConstAndPattern(Integer n) {
        return switch (n) {
            case 1 -> 10;
            case 2 -> 20;
            case Integer i when i > 10 -> i;
            case Integer i -> -i;
        };
    }

    int switchStringWithPatternFallback(String s) {
        return switch (s) {
            case "alpha" -> 1;
            case String x when x.length() > 3 -> x.length();
            case @TA String x -> 0;
        };
    }

    int switchColonPromotedLocals(Object o) {
        int res = 0;
        switch (o) {
            case String s:
                int promoted = s.length();
                res = promoted;
                break;
            case Integer i:
                promoted = i;
                res = promoted;
                break;
            default:
                promoted = -1;
                res = promoted;
                break;
        }
        return res;
    }

    int switchColonPromotedLocalsEnumFallback(Color c) {
        int res = 0;
        switch (c) {
            case RED:
                int p = 1;
                res = p;
                break;
            case Color other when other == Color.GREEN:
                p = 2;
                res = p;
                break;
            case Color other:
                p = 3;
                res = p;
                break;
        }
        return res;
    }

    int switchEnumWithPattern(Color c) {
        return switch (c) {
            case RED -> 1;
            case Color other when other == Color.GREEN -> 2;
            case Color other -> 3;
        };
    }

    int switchQualifiedEnumAndNullable(Color c) {
        int a = switch (c) {
            case Color.RED -> 1;
            case Color.GREEN -> 2;
            case Color.BLUE -> 3;
        };
        int b = switch (c) {
            case null -> 0;
            case Color.RED -> 1;
            default -> 2;
        };
        return a + b;
    }

    int switchDeadBranchInArm(int x) {
        switch (x) {
            case 1:
                if (false) {
                    class DeadInArm {}
                }
                return 1;
            case 2:
                return 2;
            default:
                return 0;
        }
    }

    int instanceofPatterns(Object o) {
        int acc = 0;
        if ((o) instanceof @TA String s && o instanceof @TA CharSequence cs) {
            acc += s.length() + cs.length();
        }
        if (!(o instanceof @TA String notPromoted)) {
            return acc;
        }
        acc += notPromoted.length();
        if (getObj() instanceof Pair(String a, var b)) {
            acc += a.length() + b.hashCode();
        }
        if (getObj() instanceof BoxedInt(int _)) {
            acc += 1;
        }
        if (getObj() instanceof @TA String s2) {
            acc += s2.length();
        }
        return acc;
    }

    Object getObj() { return "hi"; }
}
"#;
    compile_ok_with_opts(&[("SwitchCoverage.java", src)], |opts| {
        opts.enable_preview = true;
        opts.debug_info = DebugInfo::all();
    });
}

#[test]
fn test_codegen_legacy_switches_and_switchmap_collision() {
    let legacy_src = "
enum E { A, B }
class LegacySwitch {
    int testEnum(E e) {
        switch (e) {
            case A: return 1;
            case B: return 2;
            default: return 0;
        }
    }
    int testBoxedInt(Integer x) {
        switch (x) {
            case 1: return 10;
            default: return 0;
        }
    }
}
";
    compile_ok_with_opts(&[("LegacySwitch.java", legacy_src)], |opts| {
        opts.source_version = SourceVersion::Java6;
        opts.target_version = TargetVersion(SourceVersion::Java6);
    });

    // SwitchMap class name collision (`$SwitchMap` already defined) + Object default-only switch
    let collision_src = "
enum Kind { X, Y }
class SwitchHolder {
    static class $SwitchMap {}
    int test(Kind k, Object o) {
        int a = switch (k) {
            case X -> 1;
            case Y -> 2;
        };
        switch (o) {
            default: break;
        }
        return a;
    }
}
";
    compile_ok(
        &[("SwitchHolder.java", collision_src)],
        SourceVersion::Java25,
    );
}

#[test]
fn test_codegen_locals_loops_try_assigns_and_strings() {
    let src = r#"
import java.util.List;

@java.lang.annotation.Target(java.lang.annotation.ElementType.TYPE_USE)
@interface TA {}

class AutoRes implements AutoCloseable {
    public void close() {}
}

class BodyFeatures {
    long lf;
    double df;
    static long slf;
    static double sdf;
    int @TA [] extraField[];

    int localsAndLoops(int[][] mat, List<int[]> list) {
        int _ = compute();
        int a[] = new int[2];
        int sum = a.length;
        for (var row : mat) {
            sum += row.length;
        }
        for (int row[] : mat) {
            sum += row.length;
        }
        for (int row[] : list) {
            sum += row.length;
        }
        AutoRes res = new AutoRes();
        try (res) {
            sum += 1;
        }
        try {
            if (sum > 0) return sum;
        } finally {
            sum += 2;
        }
        try {
            sum += 3;
        } catch (RuntimeException e) {
            throw e;
        } finally {
            sum += 4;
        }
        return sum;
    }

    int compute() { return 42; }

    long wideAssignments(long[] la, double[] da) {
        long r = 0;
        r += (this.lf = 10L);
        r += (this.lf += 5L);
        r += this.lf++;
        r += ++this.lf;
        r += (slf = 20L);
        r += (slf += 3L);
        r += slf++;
        r += ++slf;
        r += (la[0] = 7L);
        r += (la[0] += 2L);
        r += la[0]++;
        r += ++la[0];
        double dr = 0.0;
        dr += (this.df = 1.5);
        dr += (this.df += 0.5);
        dr += this.df++;
        dr += ++this.df;
        dr += (sdf = 2.5);
        dr += (sdf += 1.5);
        dr += (da[0] = 3.5);
        dr += (da[0] += 0.5);
        return r + (long) dr;
    }

    String stringConcatEdges(String s, Object o) {
        String a = s + "\u0001" + o + "\u0002" + null;
        a += "\u0001";
        a += "\u0002";
        a += null;
        Object obj = "prefix";
        obj += "suffix";
        obj += "mid" + o;
        String constFold = "hello" + " " + "world";
        return a + obj + constFold;
    }

    <T extends Integer> int conversionsAndCasts(T t, Object o) {
        int u1 = t;
        int u2 = (int) o;
        Object b1 = (Object) 42;
        Comparable<?> b2 = (Comparable<?>) 3.14;
        String n1 = (String) null;
        int[][] m = new int[2][3];
        return u1 + u2 + b1.hashCode() + b2.hashCode() + (n1 == null ? 0 : 1) + m.length;
    }

    void deadBranches(int[] arr, int k) {
        if (false) {
            int deadVar = 1;
            for (int x : arr) {
                deadVar += x;
            }
            assert k > 0 : "dead assert " + k;
            switch (k) {
                case 1:
                    class DeadInSwitch {}
                    break;
                default:
                    break;
            }
            Runnable r = switch (k) {
                default -> new Runnable() {
                    public void run() {}
                };
            };
            r.run();
        }
    }
}
"#;
    compile_ok_with_opts(&[("BodyFeatures.java", src)], |opts| {
        opts.debug_info = DebugInfo::all();
    });

    // Also compile string compound concat on Java 8 (StringBuilder path) and large >64KB const string
    let mut big_chunks = String::from("class BigStr {\n");
    for i in 0..8 {
        let _ = writeln!(
            big_chunks,
            "    static final String P{i} = \"{}\";",
            "a".repeat(9000)
        );
    }
    big_chunks.push_str("    static String build() { return P0+P1+P2+P3+P4+P5+P6+P7; }\n");
    big_chunks.push_str(
        "    static String concat8(String s, Object o) { s += o; s += null; return s + o; }\n",
    );
    big_chunks.push_str("}\n");
    compile_ok_with_opts(&[("BigStr.java", &big_chunks)], |opts| {
        opts.source_version = SourceVersion::Java8;
        opts.target_version = TargetVersion(SourceVersion::Java8);
    });
}

#[test]
fn test_codegen_early_ctor_captures_nested_and_method_refs() {
    let src = "
import java.util.function.Function;
import java.util.function.Supplier;

interface Defaulted {
    default int greet() { return 7; }
}

class DefaultedBase implements Defaulted {}

class DefaultedSub extends DefaultedBase {
    class InnerSuper {
        int call() {
            return DefaultedSub.super.greet();
        }
    }
}

class Outer3 implements Defaulted {
    int base = 1;

    class Middle {
        class Inner {
            int readOuter() {
                return Outer3.this.base + Outer3.this.callDefault();
            }
        }
        Inner makeInner() {
            return new Inner();
        }
    }

    int callDefault() {
        return Defaulted.super.greet();
    }

    class EarlyInner {
        EarlyInner(int x) {
            class LocalInPrologue {
                final int v;
                LocalInPrologue() {
                    Supplier<Integer> s = () -> Outer3.this.base + x;
                    super();
                    this.v = s.get();
                }
            }
            int tmp = new LocalInPrologue().v;
            super();
            base += tmp;
        }
    }

    void localCapturesInPrologue(int cap) {
        class BaseLocal {
            int a;
            BaseLocal(int a) { this.a = a + cap; }
        }
        class SubLocal extends BaseLocal {
            SubLocal() {
                Supplier<Integer> s = () -> cap;
                super(s.get());
            }
        }
        new SubLocal();
    }

    static class StaticNested {
        StaticNested(int v) {}
    }

    Outer3 getSelf() { return this; }

    void methodRefsAndQualifiers() {
        Supplier<Middle> f1 = Middle::new;
        Runnable r1 = ((String) null)::length;
        Runnable r2 = this::computeNonVoid;
        Function<Integer, String[][]> arrCtor = String[][]::new;
        int len = ((getSelf())).base;
        Middle m = getSelf().new Middle();
        f1.get();
        r1.run();
        r2.run();
        arrCtor.apply(2);
        m.makeInner().readOuter();
        int _ = len;
    }

    int computeNonVoid() { return 1; }

    void lambdaCaptureEdgeWalks(int c1, int c2) {
        Runnable r = () -> {
            if (false) {
                int dead = c1;
                int _ = dead;
            }
            for (int i = c1; i < c2; i++) {
                int _ = i;
            }
            Supplier<String> mref = String::new;
            mref.get();
            Middle m = getSelf().new Middle();
            class SubMid extends Middle.Inner {
                SubMid() {
                    m.super();
                }
            }
            new SubMid();
        };
        r.run();
    }
}
";
    compile_ok(&[("Outer3.java", src)], SourceVersion::Java25);
}

#[test]
fn test_codegen_assert_scan_serializable_lambdas_records_and_package_info() {
    // 1. package-info without annotations (no class emitted) and with @Deprecated
    compile_ok(
        &[("p1/package-info.java", "package p1;\n")],
        SourceVersion::Java25,
    );
    compile_ok(
        &[("p2/package-info.java", "@Deprecated\npackage p2;\n")],
        SourceVersion::Java25,
    );

    // 2. Class with NO assert statements so emit_class's assert-scanner traverses every stmt/expr kind
    let no_assert_src = "
import java.io.Serializable;
import java.util.List;

@java.lang.annotation.Target({
    java.lang.annotation.ElementType.TYPE_USE,
    java.lang.annotation.ElementType.FIELD,
    java.lang.annotation.ElementType.RECORD_COMPONENT,
    java.lang.annotation.ElementType.METHOD
})
@interface TA {}

record AnnotatedRec(@TA String label, @TA int count) {}

interface SerFn extends Serializable {
    int apply(int x);
}

interface SerRun extends Serializable {
    void run();
}

interface IfaceTarget {
    void ping();
}

class NoAssertWalk {
    class Holder {
        Holder(int x) {}
    }

    class SubHolder extends Holder {
        SubHolder(NoAssertWalk outer, int v) {
            outer.super(v);
        }
    }

    int traverseAll(List<String> list, Object o, AutoCloseable r1, int n) throws Exception {
        int acc = 0;
        for (acc = 0; acc < n; acc++) {
            acc += 1;
        }
        for (String s : list) {
            acc += s.length();
        }
        synchronized (o) {
            acc += 1;
        }
        try (AutoCloseable r2 = r1; r1) {
            acc += r2.hashCode();
        } catch (Exception e) {
            acc -= 1;
        } finally {
            acc += 2;
        }
        lbl: {
            if (acc < 0) break lbl;
        }
        Holder h = this.new Holder(acc);
        int sw = switch (o) {
            case String s when s.length() > 0 -> s.length();
            case Integer i -> {
                yield i + 1;
            }
            case Double d -> throw new RuntimeException();
            default -> 0;
        };
        return acc + sw + h.hashCode();
    }

    void serializableLambdas(int capInt, double capDbl, IfaceTarget target) {
        SerFn f1 = x -> x + capInt + (int) capDbl;
        SerFn f2 = x -> x * 2 + capInt;
        SerRun r1 = target::ping;
        f1.apply(1);
        f2.apply(2);
        r1.run();
    }
}
";
    compile_ok(
        &[("NoAssertWalk.java", no_assert_src)],
        SourceVersion::Java25,
    );
}

#[test]
fn test_codegen_ldc_preinterning_and_cp_mutf8_paths() {
    // Generate > 260 distinct LDC constants (strings, non-ASCII UTF-16, existing UTF-8 match,
    // large ints, floats) to exercise emit_class LDC collector and cp.rs preintern_ldc_constants.
    let mut src = String::from(
        "class ManyConsts {\n\
         class Base { Base(int a) {} }\n\
         class Sub extends Base {\n\
             Sub(ManyConsts m) { m.super(1); }\n\
         }\n\
         void fill(String x) {\n\
             String s = \"ManyConsts\";\n\
             String sDup = \"ManyConsts\";\n\
             String nonAscii1 = \"caf\\u00e9\\u0000\\ud83d\\ude00\";\n\
             String nonAscii2 = \"caf\\u00e9\\u0000\\ud83d\\ude00\";\n\
             String concat = (\"pre\" + x);\n\
             for (int i = 0; i < 1; i++) { s = \"loop\" + i; }\n\
             while (s.isEmpty()) { s = \"w\"; }\n\
             int iv = 0;\n\
             float fv = 0.0f;\n",
    );
    for i in 0..160 {
        let _ = writeln!(src, "             s = \"str_const_{i}\";");
        let _ = writeln!(src, "             iv += {};", 100_000 + i);
        let _ = writeln!(src, "             fv += {}.25f;", 3 + i);
    }
    src.push_str("             if (iv == 0 && fv == 0.0f && sDup.isEmpty() && nonAscii1.isEmpty() && nonAscii2.isEmpty() && concat.isEmpty()) {}\n         }\n}\n");
    compile_ok(&[("ManyConsts.java", &src)], SourceVersion::Java25);
}

#[test]
fn test_codegen_legacy_private_accessors_and_protected_mref() {
    // Java 8 target exercises legacy synthetic access$ methods, typed loads at slots 2 & 3,
    // access tag collision, and cross-package protected method reference.
    let base_src = "
package p1;
public class Base {
    protected int prot(int x) { return x + 1; }
}
";
    let sub_src = "
package p2;
import java.util.function.BiFunction;
import p1.Base;

public class Sub extends Base {
    static class $AccessTag {}

    private int privWide(long a, double b, float c, Object d) {
        return (int) (a + (long) b + (long) c) + d.hashCode();
    }

    private class PrivCtor {
        private PrivCtor(int v) {}
    }

    class Inner {
        int call() {
            PrivCtor pc = new PrivCtor(1);
            return privWide(1L, 2.0, 3.0f, pc);
        }
    }

    void useProtectedRef() {
        BiFunction<Sub, Integer, Integer> fn = Sub::prot;
        fn.apply(this, 10);
    }

    void localWithPrivCtor(int cap) {
        class Local {
            private Local() { int _unused = cap; }
        }
        new Local();
    }
}
";
    compile_ok_with_opts(
        &[("p1/Base.java", base_src), ("p2/Sub.java", sub_src)],
        |opts| {
            opts.source_version = SourceVersion::Java8;
            opts.target_version = TargetVersion(SourceVersion::Java8);
        },
    );
}

#[test]
fn test_codegen_wide_branches_peepholes_and_spilling() {
    // Wide Goto_w (> 32767 bytes), straight-line peepholes, switch threading, and try-finally operand spill
    let mut src = String::from(
        "class CodeBuilderStress {\n\
         int bigJump(boolean flag, int x) {\n\
             int acc = x;\n\
             if (flag) {\n",
    );
    // ~5,500 repeated `acc += 1000;` statements -> > 33,000 bytes inside the `then` block
    // forces a wide `goto_w` jump around the `else` block and wide conditional jump!
    for i in 0..5600 {
        let _ = writeln!(src, "                 acc += {};", 1000 + (i % 7));
    }
    src.push_str(
        "             } else {\n\
                 acc -= 1;\n\
             }\n\
             return acc;\n\
         }\n\
         int straightLine(int a, int b) {\n\
             int x = a + b;\n\
             x = x;\n\
             int y = 1;\n\
             y = 2;\n\
             return x + y;\n\
         }\n\
         long spillInSwitchExpr(int k, long base) {\n\
             return base + switch (k) {\n\
                 case 1 -> {\n\
                     try { yield base + 1L; } finally { base += 2L; }\n\
                 }\n\
                 case 2 -> {\n\
                     try { yield base + 3L; } finally { base += 4L; }\n\
                 }\n\
                 default -> 0L;\n\
             };\n\
         }\n\
         int branchInversion(boolean a, boolean b, int k) {\n\
             int r = 0;\n\
             loop:\n\
             while (a) {\n\
                 if (b) { break loop; }\n\
                 switch (k) {\n\
                     case 100: r = 1; break;\n\
                     case 500: r = 2; break;\n\
                     default: r = 3; break;\n\
                 }\n\
                 a = false;\n\
             }\n\
             return r;\n\
         }\n\
         }\n",
    );
    compile_ok(&[("CodeBuilderStress.java", &src)], SourceVersion::Java25);
}
