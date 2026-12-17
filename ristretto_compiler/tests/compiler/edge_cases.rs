//! Exhaustive clean-room positive and boundary edge-case tests across Java 1.4–25.
//!
//! Covers numeric boundaries, Unicode escapes, text block stripping, constant narrowing,
//! F-bounded generics, wildcards, nested/inner/anonymous/local captures, `Outer.super.m()`,
//! JEP 513 flexible constructor bodies, JLS §6.3.1.5 pattern variable scoping, exhaustive
//! pattern switches with guards, unnamed `_` variables/patterns, records, sealed hierarchies,
//! annotations, compact source files, multi-file packages, and JVM `-Xverify:all` execution.

use crate::harness::{assert_compiles_ok, assert_compiles_with_version, compile_and_run_jvm};
use indoc::indoc;
use ristretto_compiler::SourceVersion;

#[test]
fn edge_numeric_literals_boundaries_and_constant_narrowing() {
    let src = r#"public class NumEdge {
    static final int MIN_I = -2147483648;
    static final int MAX_I = 2_147_483_647;
    static final int HEX_SIGN = 0x8000_0000;
    static final int BIN_SIGN = 0b1000_0000_0000_0000_0000_0000_0000_0000;
    static final int OCT_SIGN = 020000000000;
    static final long MIN_L = -9223372036854775808L;
    static final long MAX_L = 9_223_372_036_854_775_807L;
    static final long HEX_L = 0x8000_0000_0000_0000L;
    static final double HEX_D = 0x1.8p3;
    static final float HEX_F = 0x1.fp-1f;
    static final byte B_MIN = -128;
    static final byte B_MAX = 127;
    static final short S_MIN = -32768;
    static final short S_MAX = 32767;
    static final char C_MAX = 65535;

    public static void main(String[] args) {
        byte b = 100 + 27;
        short s = 30000 + 2767;
        char c = 'A' + 1;
        System.out.println(MIN_I == Integer.MIN_VALUE);
        System.out.println(MAX_I == Integer.MAX_VALUE);
        System.out.println(HEX_SIGN == Integer.MIN_VALUE);
        System.out.println(BIN_SIGN == Integer.MIN_VALUE);
        System.out.println(OCT_SIGN == Integer.MIN_VALUE);
        System.out.println(MIN_L == Long.MIN_VALUE);
        System.out.println(MAX_L == Long.MAX_VALUE);
        System.out.println(HEX_L == Long.MIN_VALUE);
        System.out.println(HEX_D + "," + HEX_F);
        System.out.println(B_MIN + "," + B_MAX + "," + S_MIN + "," + S_MAX + "," + (int) C_MAX);
        System.out.println(b + "," + s + "," + c);
    }
}
"#;
    let Some(out) = compile_and_run_jvm(&[("NumEdge.java", src)], "NumEdge") else {
        return;
    };
    assert_eq!(
        out,
        indoc! {"
            true
            true
            true
            true
            true
            true
            true
            true
            12.0,0.96875
            -128,127,-32768,32767,65535
            127,32767,B
        "}
    );
}

#[test]
fn edge_unicode_escapes_text_blocks_and_octal_escapes() {
    let src = indoc! {r#"
        public class StrEdge {
            public static void main(String[] args) {
                int \u0076al = 7;
                String oct = "\0\7\77\377";
                String tb = """
                        alpha\
                        beta
                          gamma\s
                        """;
                String emptyTb = """
                        """;
                System.out.println(val + ":" + oct.length() + ":" + (int) oct.charAt(3));
                System.out.println(tb.replace("\n", "|"));
                System.out.println("empty=" + emptyTb.length());
            }
        }
    "#};
    let Some(out) = compile_and_run_jvm(&[("StrEdge.java", src)], "StrEdge") else {
        return;
    };
    assert_eq!(out, "7:4:255\nalphabeta|  gamma |\nempty=0\n");
}

#[test]
fn edge_jls_pattern_instanceof_scoping_and_negation() {
    let src = r#"public class PatternScopeEdge {
    static String describe(Object o) {
        if (!(o instanceof String s)) {
            return "not-string";
        }
        return "str:" + s.length();
    }

    static String andOr(Object a, Object b) {
        if (a instanceof String sa && b instanceof Integer ib) {
            return sa + "=" + ib;
        }
        if (!(a instanceof Integer ia) || ia < 0) {
            return "neg-or-other";
        }
        return "pos:" + ia;
    }

    public static void main(String[] args) {
        System.out.println(describe("hello"));
        System.out.println(describe(123));
        System.out.println(andOr("k", 5));
        System.out.println(andOr(9, "z"));
        System.out.println(andOr(-3, "z"));
    }
}
"#;
    let Some(out) = compile_and_run_jvm(&[("PatternScopeEdge.java", src)], "PatternScopeEdge")
    else {
        return;
    };
    assert_eq!(out, "str:5\nnot-string\nk=5\npos:9\nneg-or-other\n");
}

#[test]
fn edge_outer_super_qualified_calls_and_deep_captures() {
    let src = r#"import java.util.function.Supplier;

public class OuterSuperEdge {
    static class Base {
        String tag() { return "Base"; }
    }

    static class Mid extends Base {
        @Override
        String tag() { return "Mid"; }

        class Inner {
            String callOuterSuper() {
                return Mid.super.tag() + "/" + Mid.this.tag();
            }

            Supplier<String> nestedLambda(int baseVal) {
                int local = baseVal * 2;
                class Local {
                    String compute(String prefix) {
                        Supplier<String> s = () -> prefix + ":" + local + ":" + Mid.super.tag();
                        return s.get();
                    }
                }
                return () -> new Local().compute("ok");
            }
        }
    }

    public static void main(String[] args) {
        Mid m = new Mid();
        Mid.Inner inner = m.new Inner();
        System.out.println(inner.callOuterSuper());
        System.out.println(inner.nestedLambda(21).get());
    }
}
"#;
    let Some(out) = compile_and_run_jvm(&[("OuterSuperEdge.java", src)], "OuterSuperEdge") else {
        return;
    };
    assert_eq!(out, "Base/Mid\nok:42:Base\n");
}

#[test]
fn edge_f_bounded_generics_wildcards_bridges_and_overload_bounds() {
    let src = r#"import java.util.ArrayList;
import java.util.List;

public class GenericsEdge {
    abstract static class Self<T extends Self<T>> {
        abstract T self();
        abstract int score();
        int doubled() { return self().score() * 2; }
    }

    static final class Item extends Self<Item> {
        private final int s;
        Item(int s) { this.s = s; }
        @Override
        Item self() { return this; }
        @Override
        int score() { return s; }
    }

    static double sumWildcard(List<? extends Number> nums) {
        double total = 0;
        for (Number n : nums) {
            total += n.doubleValue();
        }
        return total;
    }

    static void addInts(List<? super Integer> dst, int a, int b) {
        dst.add(a);
        dst.add(b);
    }

    public static void main(String[] args) {
        Self<Item> poly = new Item(11);
        System.out.println("fbound=" + poly.doubled() + "," + poly.self().score());

        List<Number> bucket = new ArrayList<>();
        addInts(bucket, 10, 20);
        System.out.println("wild=" + sumWildcard(bucket));
    }
}
"#;
    let Some(out) = compile_and_run_jvm(&[("GenericsEdge.java", src)], "GenericsEdge") else {
        return;
    };
    assert_eq!(out, "fbound=22,11\nwild=30.0\n");
}

#[test]
fn edge_jep513_flexible_constructors_and_early_anon_class() {
    let src = r#"import java.util.function.IntSupplier;

public class FlexCtorEdge {
    static class Base {
        final int value;
        Base(int value) { this.value = value; }
        Base(IntSupplier supplier) { this.value = supplier.getAsInt(); }
    }

    static class Sub extends Base {
        final String label;
        Sub(int raw) {
            if (raw < 0) {
                raw = -raw;
            }
            int scaled = raw * 3;
            super(new IntSupplier() {
                @Override
                public int getAsInt() { return scaled + 1; }
            });
            this.label = "v=" + value;
        }
    }

    public static void main(String[] args) {
        Sub s = new Sub(-7);
        System.out.println(s.label);
    }
}
"#;
    let Some(out) = compile_and_run_jvm(&[("FlexCtorEdge.java", src)], "FlexCtorEdge") else {
        return;
    };
    assert_eq!(out, "v=22\n");
}

#[test]
fn edge_exhaustive_sealed_switch_nested_record_patterns_and_unnamed() {
    let src = r#"public class SealedSwitchEdge {
    sealed interface Tree permits Leaf, Branch {}
    record Leaf(int value) implements Tree {}
    record Branch(Tree left, Tree right) implements Tree {}

    static int sum(Tree t) {
        return switch (t) {
            case Leaf(int v) when v < 0 -> 0;
            case Leaf(int v) -> v;
            case Branch(Leaf(int a), Leaf(int b)) -> a + b;
            case Branch(var l, var r) -> sum(l) + sum(r);
        };
    }

    static int countLeaves(Tree t) {
        return switch (t) {
            case Leaf(_) -> 1;
            case Branch(Tree l, Tree r) -> countLeaves(l) + countLeaves(r);
        };
    }

    public static void main(String[] args) {
        Tree t = new Branch(new Branch(new Leaf(-5), new Leaf(10)), new Leaf(15));
        int _ = sum(t);
        System.out.println("sum=" + sum(t) + ",leaves=" + countLeaves(t));
    }
}
"#;
    let Some(out) = compile_and_run_jvm(&[("SealedSwitchEdge.java", src)], "SealedSwitchEdge")
    else {
        return;
    };
    // Inner `Branch(Leaf(-5), Leaf(10))` matches `Branch(Leaf(a), Leaf(b))` -> `-5 + 10 = 5`,
    // then `5 + 15 = 20`.
    assert_eq!(out, "sum=20,leaves=3\n");
}

#[test]
fn edge_legacy_keywords_as_identifiers_on_historical_versions() {
    // In Java 1.3, `assert` and `enum` are valid identifiers; in Java 8, `_` is a valid identifier.
    let src13 = "public class Legacy13 {\n    int assert = 1;\n    int enum = 2;\n}\n";
    let _ = assert_compiles_with_version(&[("Legacy13.java", src13)], SourceVersion::Java1_3);

    let src8 = "public class Legacy8 {\n    int _ = 42;\n    int get() { return _; }\n}\n";
    let _ = assert_compiles_with_version(&[("Legacy8.java", src8)], SourceVersion::Java8);
}

#[test]
fn edge_multi_file_cross_package_visibility_and_static_imports() {
    let a = "package pkg.a;

public class Constants {
    public static final int MAGIC = 42;
    public static int add(int x, int y) { return x + y; }
}
";
    let b = "package pkg.b;

import static pkg.a.Constants.MAGIC;
import static pkg.a.Constants.add;

public class Runner {
    public static void main(String[] args) {
        System.out.println(add(MAGIC, 8));
    }
}
";
    let Some(out) = compile_and_run_jvm(
        &[("pkg/a/Constants.java", a), ("pkg/b/Runner.java", b)],
        "pkg.b.Runner",
    ) else {
        return;
    };
    assert_eq!(out, "50\n");
}

#[test]
fn edge_ieee754_floats_nan_infinity_and_saturation_casts() {
    let src = r#"public class FloatEdge {
    public static void main(String[] args) {
        double nan = 0.0 / 0.0;
        double posInf = 1.0 / 0.0;
        double negInf = -1.0 / 0.0;
        double negZero = -0.0;
        System.out.println((nan == nan) + "," + (nan != nan) + "," + (negZero == 0.0));
        System.out.println(Double.isNaN(nan) + "," + Double.isInfinite(posInf) + "," + Double.isInfinite(negInf));
        System.out.println(((int) nan) + "," + ((int) posInf) + "," + ((int) negInf));
        System.out.println(((long) nan) + "," + ((long) posInf) + "," + ((long) negInf));
    }
}
"#;
    let Some(out) = compile_and_run_jvm(&[("FloatEdge.java", src)], "FloatEdge") else {
        return;
    };
    assert_eq!(
        out,
        indoc! {"
            false,true,true
            true,true,true
            0,2147483647,-2147483648
            0,9223372036854775807,-9223372036854775808
        "}
    );
}

#[test]
fn edge_string_switch_hash_collisions_and_null_concat() {
    // "Aa" and "BB" both have String.hashCode() == 2112 — tests collision disambiguation!
    let src = r#"public class SwitchCollisionEdge {
    static String classify(String s) {
        switch (s) {
            case "Aa": return "first";
            case "BB": return "second";
            case "FB": return "third";
            case "Ea": return "fourth";
            default: return "other";
        }
    }

    public static void main(String[] args) {
        System.out.println(classify("Aa") + "," + classify("BB") + "," + classify("FB") + "," + classify("Ea") + "," + classify("zz"));
        String nil = null;
        System.out.println("val=" + nil + ",char=" + ('a' + 1) + ",str=" + ("" + 'a' + 1));
    }
}
"#;
    let Some(out) =
        compile_and_run_jvm(&[("SwitchCollisionEdge.java", src)], "SwitchCollisionEdge")
    else {
        return;
    };
    assert_eq!(
        out,
        "first,second,third,fourth,other\nval=null,char=98,str=a1\n"
    );
}

#[test]
fn edge_autoboxing_compound_assign_eval_order_and_short_circuit() {
    let src = r#"public class EvalOrderEdge {
    static int calls = 0;

    static int idx() {
        calls++;
        return 1;
    }

    static boolean sideEffect(boolean ret) {
        calls += 100;
        return ret;
    }

    public static void main(String[] args) {
        int[] arr = {10, 20, 30};
        // Compound assignment must evaluate LHS array/index subexpressions ONCE (JLS §15.26.2).
        arr[idx()] += 5;
        boolean sc1 = false && sideEffect(true);
        boolean sc2 = true || sideEffect(false);
        Integer boxed = 10;
        boxed++;
        boxed += 4;
        int a = 3;
        int lr = a + (a = 5);
        System.out.println("arr1=" + arr[1] + ",calls=" + calls + ",sc=" + sc1 + "," + sc2);
        System.out.println("boxed=" + boxed + ",lr=" + lr + ",a=" + a);
    }
}
"#;
    let Some(out) = compile_and_run_jvm(&[("EvalOrderEdge.java", src)], "EvalOrderEdge") else {
        return;
    };
    assert_eq!(out, "arr1=25,calls=1,sc=false,true\nboxed=15,lr=8,a=5\n");
}

#[test]
fn edge_init_order_jagged_arrays_synchronized_and_explicit_type_args() {
    let src = r#"import java.util.Collections;
import java.util.List;

public class InitAndArrayEdge {
    static final StringBuilder LOG = new StringBuilder();

    static class Parent {
        static { LOG.append("P-static;"); }
        { LOG.append("P-inst;"); }
        Parent() { LOG.append("P-ctor;"); }
    }

    static class Child extends Parent {
        static { LOG.append("C-static;"); }
        { LOG.append("C-inst;"); }
        Child() { LOG.append("C-ctor;"); }
    }

    static synchronized int syncReturn(Object lock, int x) {
        synchronized (lock) {
            if (x > 0) return x * 2;
        }
        return -1;
    }

    public static void main(String[] args) {
        new Child();
        int[][] jagged = { {1, 2}, {3, 4, 5} };
        int[][] copy = jagged.clone();
        List<String> empty = Collections.<String>emptyList();
        System.out.println(LOG.toString());
        System.out.println("jagged=" + copy.length + "," + copy[1].length + "," + copy[1][2] + ",empty=" + empty.size());
        System.out.println("sync=" + syncReturn(new Object(), 21));
    }
}
"#;
    let Some(out) = compile_and_run_jvm(&[("InitAndArrayEdge.java", src)], "InitAndArrayEdge")
    else {
        return;
    };
    assert_eq!(
        out,
        "P-static;C-static;P-inst;P-ctor;C-inst;C-ctor;\njagged=2,3,5,empty=0\nsync=42\n"
    );
}

#[test]
fn edge_unicode_escape_multiple_u_and_even_backslashes() {
    // JLS §3.3: `\uuuu0041` is valid ('A'); `\\u0041` has an even number of backslashes so it is NOT a Unicode escape!
    let src = indoc! {r#"
        public class UniSlashEdge {
            public static void main(String[] args) {
                char c = '\uuuu0041';
                String raw = "\\u0041";
                System.out.println(c + ":" + raw + ":" + raw.length());
            }
        }
    "#};
    let Some(out) = compile_and_run_jvm(&[("UniSlashEdge.java", src)], "UniSlashEdge") else {
        return;
    };
    assert_eq!(out, "A:\\u0041:6\n");
}

#[test]
fn edge_empty_compilation_unit_and_semicolon_only_declarations() {
    let _ = assert_compiles_ok(&[("Empty.java", ";\n")]);
    let _ = assert_compiles_ok(&[(
        "EmptyMembers.java",
        "public class EmptyMembers { ; ; ; static {} {} }\n",
    )]);
}
