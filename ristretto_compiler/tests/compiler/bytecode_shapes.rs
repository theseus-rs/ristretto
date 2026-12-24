//! Disassembled bytecode-shape verification and differential runtime parity tests
//! ensuring peephole/CFG optimization, `javac`-grade switch lowering, `StringConcatFactory`
//! lowering, minimal `max_locals`, deduplicated `LineNumberTable`, and synthetic cleanup.

use crate::harness::{assert_compiles_with_version, run_differential};
use ristretto_classfile::ClassFile;
use ristretto_classfile::attributes::{Attribute, Instruction};
use ristretto_compiler::SourceVersion;
use std::fmt::Write as _;

fn method_code<'a>(
    cf: &'a ClassFile<'a>,
    name: &str,
) -> (u16, u16, &'a [Instruction], &'a [Attribute]) {
    for m in &cf.methods {
        let mname = cf
            .constant_pool
            .try_get_utf8(m.name_index)
            .expect("method name utf8")
            .to_rust_string();
        if mname == name {
            for attr in &m.attributes {
                if let Attribute::Code {
                    max_stack,
                    max_locals,
                    code,
                    attributes,
                    ..
                } = attr
                {
                    return (
                        *max_stack,
                        *max_locals,
                        code.as_slice(),
                        attributes.as_slice(),
                    );
                }
            }
        }
    }
    panic!("method {name:?} with Code attribute not found");
}

fn has_bsm_method(cf: &ClassFile<'_>, owner: &str, name: &str) -> bool {
    for attr in &cf.attributes {
        if let Attribute::BootstrapMethods { methods, .. } = attr {
            for bsm in methods {
                if let Ok((_, ref_idx)) = cf
                    .constant_pool
                    .try_get_method_handle(bsm.bootstrap_method_ref)
                    && let Ok((cls_idx, nat_idx)) = cf.constant_pool.try_get_method_ref(*ref_idx)
                    && let Ok(cls_name) = cf.constant_pool.try_get_class(*cls_idx)
                    && let Ok((mname_idx, _)) = cf.constant_pool.try_get_name_and_type(*nat_idx)
                    && let Ok(mname) = cf.constant_pool.try_get_utf8(*mname_idx)
                    && cls_name.to_rust_string() == owner
                    && mname.to_rust_string() == name
                {
                    return true;
                }
            }
        }
    }
    false
}

#[test]
fn bytecode_peepholes_zero_cmp_iinc_checkcast_and_lnt_dedup() {
    let src = r#"
import java.util.*;

public class PeepholeShapes {
    public static int zeroBranchRight(int x) {
        if (x == 0) return 1;
        if (x < 0) return -1;
        return 2;
    }

    public static int zeroBranchLeft(int x) {
        if (0 < x) return 1;
        if (0 == x) return 0;
        return -1;
    }

    public static int compoundIinc(int i) {
        i += 5;
        i -= 2;
        i += 500;
        return i;
    }

    public static CharSequence wideningCast(String s, Map<String, String> m) {
        m.put("a", s);
        String n = (String) null;
        return (CharSequence) s;
    }

    public static int reuseTempSlots(Object lock, int x) {
        int a;
        synchronized (lock) {
            a = x + 1;
        }
        int b;
        synchronized (lock) {
            b = a + 2;
        }
        return b;
    }

    public static int singleLine(int a, int b) {
        return (a + 0) * 1 + (b - 0);
    }

    public static void main(String[] args) {
        Map<String, String> m = new HashMap<>();
        System.out.println(zeroBranchRight(0) + "," + zeroBranchRight(-5) + "," + zeroBranchRight(5));
        System.out.println(zeroBranchLeft(5) + "," + zeroBranchLeft(0) + "," + zeroBranchLeft(-5));
        System.out.println(compoundIinc(10));
        System.out.println(wideningCast("hi", m) + ":" + m.get("a"));
        System.out.println(reuseTempSlots(new Object(), 7));
        System.out.println(singleLine(3, 4));
    }
}
"#;
    let Some(diff) = run_differential(
        &[("PeepholeShapes.java", src)],
        "PeepholeShapes",
        SourceVersion::Java25,
        &[],
        |_| {},
    ) else {
        return;
    };
    let cf = diff.ristretto_cf("PeepholeShapes");

    // 1. Zero-comparison branches use single-operand `if*`, never `iconst_0` + `if_icmp*`.
    for mname in ["zeroBranchRight", "zeroBranchLeft"] {
        let (_, _, code, _) = method_code(&cf, mname);
        assert!(
            code.iter().any(|i| matches!(
                i,
                Instruction::Ifeq(_)
                    | Instruction::Ifne(_)
                    | Instruction::Iflt(_)
                    | Instruction::Ifge(_)
                    | Instruction::Ifgt(_)
                    | Instruction::Ifle(_)
            )),
            "{mname} must use single-operand zero branch"
        );
        assert!(
            !code.iter().any(|i| matches!(
                i,
                Instruction::If_icmpeq(_)
                    | Instruction::If_icmpne(_)
                    | Instruction::If_icmplt(_)
                    | Instruction::If_icmpge(_)
                    | Instruction::If_icmpgt(_)
                    | Instruction::If_icmple(_)
            )),
            "{mname} must not emit two-operand if_icmp* against 0: {code:?}"
        );
    }

    // 2. `i += 5`, `i -= 2`, `i += 500` emit `iinc` / `iinc_w` with zero `iadd`/`isub`.
    let (_, _, iinc_code, _) = method_code(&cf, "compoundIinc");
    assert!(
        iinc_code.contains(&Instruction::Iinc(0, 5)),
        "expected Iinc(0, 5), got {iinc_code:?}"
    );
    assert!(
        iinc_code.contains(&Instruction::Iinc(0, -2)),
        "expected Iinc(0, -2), got {iinc_code:?}"
    );
    assert!(
        iinc_code.contains(&Instruction::Iinc_w(0, 500)),
        "expected Iinc_w(0, 500), got {iinc_code:?}"
    );
    assert!(
        !iinc_code
            .iter()
            .any(|i| matches!(i, Instruction::Iadd | Instruction::Isub)),
        "compoundIinc should not fall back to iadd/isub: {iinc_code:?}"
    );

    // 3. Widening `(CharSequence) s`, `(String) null`, and discarded `m.put(...)` emit ZERO checkcast.
    let (_, _, cast_code, _) = method_code(&cf, "wideningCast");
    assert!(
        !cast_code
            .iter()
            .any(|i| matches!(i, Instruction::Checkcast(_))),
        "wideningCast should contain zero redundant checkcast instructions: {cast_code:?}"
    );

    // 4. Algebraic peepholes eliminate `+ 0`, `* 1`, `- 0`.
    let (_, _, alg_code, alg_attrs) = method_code(&cf, "singleLine");
    assert!(
        !alg_code
            .iter()
            .any(|i| matches!(i, Instruction::Imul | Instruction::Isub)),
        "singleLine should eliminate `* 1` and `- 0`: {alg_code:?}"
    );
    // Deduplicated LineNumberTable has no consecutive duplicate line numbers.
    for attr in alg_attrs {
        if let Attribute::LineNumberTable { line_numbers, .. } = attr {
            for win in line_numbers.windows(2) {
                assert!(win.len() > 1);
                assert_ne!(
                    win[0].line_number, win[1].line_number,
                    "LineNumberTable must not contain consecutive identical line numbers"
                );
            }
        }
    }

    // 5. Sequential synchronized blocks reuse temp lock/exception slots (compact max_locals).
    let (_, ris_locals, _, _) = method_code(&cf, "reuseTempSlots");
    let (_, jdk_locals, _, _) = method_code(&diff.openjdk_cf("PeepholeShapes"), "reuseTempSlots");
    assert!(
        ris_locals <= jdk_locals,
        "reuseTempSlots max_locals ({ris_locals}) should be <= OpenJDK ({jdk_locals})"
    );
}

#[test]
fn bytecode_switches_int_string_enum_and_pattern_lowering() {
    let src = r#"
public class SwitchShapes {
    enum Color { RED, GREEN, BLUE }
    sealed interface Expr permits Num, Pair {}
    record Num(int v) implements Expr {}
    record Pair(int a, int b) implements Expr {}

    public static int oneCaseInt(int x) {
        switch (x) {
            case 7: return 10;
            default: return 20;
        }
    }

    public static int denseInt(int x) {
        return switch (x) {
            case 0 -> 10;
            case 1 -> 20;
            case 2 -> 30;
            case 3 -> 40;
            default -> -1;
        };
    }

    public static int sparseInt(int x) {
        return switch (x) {
            case 1 -> 10;
            case 1000 -> 20;
            case 100000 -> 30;
            default -> -1;
        };
    }

    public static int stringSwitch(String s) {
        // Includes hash-collision pair "Aa" and "BB" plus fallthrough and case null.
        int acc = 0;
        switch (s) {
            case null: return -1;
            case "Aa": acc += 1;
            case "BB": acc += 2; break;
            case "alpha": return 10;
            case "beta": return 20;
            default: return 99;
        }
        return acc;
    }

    public static int enumSwitch(Color c) {
        return switch (c) {
            case null -> -1;
            case RED -> 1;
            case GREEN -> 2;
            case BLUE -> 3;
        };
    }

    public static int patternSwitch(Expr e) {
        return switch (e) {
            case null -> -1;
            case Num(int v) when v > 10 -> v * 2;
            case Num(int v) -> v;
            case Pair(int a, int b) -> a + b;
        };
    }

    public static void main(String[] args) {
        System.out.println(oneCaseInt(7) + "," + oneCaseInt(8));
        System.out.println(denseInt(2) + "," + sparseInt(1000));
        System.out.println(stringSwitch(null) + "," + stringSwitch("Aa") + "," + stringSwitch("BB") + "," + stringSwitch("beta") + "," + stringSwitch("other"));
        System.out.println(enumSwitch(null) + "," + enumSwitch(Color.RED) + "," + enumSwitch(Color.BLUE));
        System.out.println(patternSwitch(null) + "," + patternSwitch(new Num(20)) + "," + patternSwitch(new Num(5)) + "," + patternSwitch(new Pair(3, 4)));
    }
}
"#;
    let Some(diff) = run_differential(
        &[("SwitchShapes.java", src)],
        "SwitchShapes",
        SourceVersion::Java25,
        &[],
        |_| {},
    ) else {
        return;
    };
    let cf = diff.ristretto_cf("SwitchShapes");

    // 1-case int switch uses `if_icmpeq`, NOT tableswitch/lookupswitch.
    let (_, _, one_code, _) = method_code(&cf, "oneCaseInt");
    assert!(
        !one_code.iter().any(|i| matches!(
            i,
            Instruction::Tableswitch(_) | Instruction::Lookupswitch(_)
        )),
        "1-case int switch should emit if_icmpeq, not switch table: {one_code:?}"
    );

    // Dense int switch uses `tableswitch`; sparse int switch uses `lookupswitch`.
    let (_, _, dense_code, _) = method_code(&cf, "denseInt");
    assert!(
        dense_code
            .iter()
            .any(|i| matches!(i, Instruction::Tableswitch(_))),
        "denseInt should emit Tableswitch"
    );
    let (_, _, sparse_code, _) = method_code(&cf, "sparseInt");
    assert!(
        sparse_code
            .iter()
            .any(|i| matches!(i, Instruction::Lookupswitch(_))),
        "sparseInt should emit Lookupswitch"
    );

    // String switch uses `hashCode` + `tableswitch`/`lookupswitch`.
    let (_, _, str_code, _) = method_code(&cf, "stringSwitch");
    assert!(
        str_code.iter().any(|i| matches!(
            i,
            Instruction::Tableswitch(_) | Instruction::Lookupswitch(_)
        )),
        "stringSwitch should dispatch on hashCode via switch table"
    );

    // Enum switch on Java 25 uses `SwitchBootstraps.enumSwitch` + `Tableswitch`.
    let (_, _, enum_code, _) = method_code(&cf, "enumSwitch");
    assert!(
        enum_code
            .iter()
            .any(|i| matches!(i, Instruction::Invokedynamic(_)))
            && enum_code
                .iter()
                .any(|i| matches!(i, Instruction::Tableswitch(_))),
        "enumSwitch on Java 25 must emit invokedynamic + tableswitch"
    );
    assert!(
        has_bsm_method(&cf, "java/lang/runtime/SwitchBootstraps", "enumSwitch"),
        "expected SwitchBootstraps.enumSwitch BSM"
    );

    // Pattern switch on Java 25 uses `SwitchBootstraps.typeSwitch` + `Tableswitch`.
    let (_, _, pat_code, _) = method_code(&cf, "patternSwitch");
    assert!(
        pat_code
            .iter()
            .any(|i| matches!(i, Instruction::Invokedynamic(_)))
            && pat_code
                .iter()
                .any(|i| matches!(i, Instruction::Tableswitch(_))),
        "patternSwitch on Java 25 must emit invokedynamic + tableswitch"
    );
    assert!(
        has_bsm_method(&cf, "java/lang/runtime/SwitchBootstraps", "typeSwitch"),
        "expected SwitchBootstraps.typeSwitch BSM"
    );
}

#[test]
fn bytecode_java8_enum_switch_map_class_and_execution() {
    let src = r#"
public class EnumSwitch8 {
    enum Dir { NORTH, EAST, SOUTH, WEST }

    public static int step(Dir d) {
        switch (d) {
            case NORTH: return 1;
            case EAST:  return 2;
            case SOUTH: return 3;
            default:    return 4;
        }
    }

    public static void main(String[] args) {
        System.out.println(step(Dir.NORTH) + "," + step(Dir.SOUTH) + "," + step(Dir.WEST));
    }
}
"#;
    let Some(diff) = run_differential(
        &[("EnumSwitch8.java", src)],
        "EnumSwitch8",
        SourceVersion::Java8,
        &["--release", "8"],
        |opts| opts.release = Some(SourceVersion::Java8),
    ) else {
        return;
    };
    assert!(
        diff.ristretto_classes.contains_key("EnumSwitch8$SwitchMap"),
        "Java 8 enum switch must emit synthetic $SwitchMap holder class, got {:?}",
        diff.ristretto_classes.keys().collect::<Vec<_>>()
    );
    let cf = diff.ristretto_cf("EnumSwitch8");
    let (_, _, code, _) = method_code(&cf, "step");
    assert!(
        code.iter()
            .any(|i| matches!(i, Instruction::Tableswitch(_))),
        "Java 8 enum switch should lower to Tableswitch"
    );
}

#[test]
fn bytecode_string_concat_compound_tags_chunking_and_java8_coalescing() {
    // 1. Java 25: `s += rhs`, `\u0001`/`\u0002` tag literals, and >200-slot chunked concat all use StringConcatFactory!
    let mut big_args = String::new();
    let mut big_expr = String::from("\"start:\"");
    let mut big_call = String::new();
    for i in 0..105 {
        if i > 0 {
            big_args.push_str(", ");
            big_call.push_str(", ");
        }
        let _ = write!(big_args, "long v{i}");
        let _ = write!(big_expr, " + v{i}");
        let _ = write!(big_call, "{i}L");
    }
    let src = format!(
        r#"
public class ConcatShapes {{
    public static String compound(String s, int n) {{
        s += ":";
        s += n;
        return s;
    }}

    public static String withTags(int x) {{
        return "\u0001a\u0002" + x + "\u0002b\u0001";
    }}

    public static String huge({big_args}) {{
        return {big_expr};
    }}

    public static void main(String[] args) {{
        System.out.println(compound("hi", 42));
        System.out.println(withTags(7).length());
        System.out.println(huge({big_call}).length());
    }}
}}
"#
    );
    let Some(diff) = run_differential(
        &[("ConcatShapes.java", &src)],
        "ConcatShapes",
        SourceVersion::Java25,
        &[],
        |_| {},
    ) else {
        return;
    };
    let cf = diff.ristretto_cf("ConcatShapes");
    assert!(
        has_bsm_method(
            &cf,
            "java/lang/invoke/StringConcatFactory",
            "makeConcatWithConstants"
        ),
        "ConcatShapes must use StringConcatFactory"
    );
    for mname in ["compound", "withTags", "huge"] {
        let (_, _, code, _) = method_code(&cf, mname);
        let indy_count = code
            .iter()
            .filter(|i| matches!(i, Instruction::Invokedynamic(_)))
            .count();
        assert!(
            indy_count >= 1,
            "{mname} must use invokedynamic StringConcatFactory"
        );
        if mname == "huge" {
            assert!(
                indy_count >= 2,
                "210-slot concat must chunk into >=2 invokedynamic calls (got {indy_count})"
            );
        }
        assert!(
            !code.iter().any(|i| matches!(i, Instruction::New(_))),
            "{mname} should not allocate StringBuilder on Java 25"
        );
    }

    // 2. Java 8: adjacent compile-time constants coalesce into a single StringBuilder.append(String).
    let j8_src = r#"
public class Concat8 {
    static final String P = "ab";
    static final int N = 3;
    public static String build(int x) {
        return x + P + N + "cd";
    }
}
"#;
    let Some(classes8) =
        assert_compiles_with_version(&[("Concat8.java", j8_src)], SourceVersion::Java8)
    else {
        return;
    };
    let cf8 = ClassFile::from_bytes(classes8["Concat8"].as_slice()).expect("parse Concat8");
    let (_, _, c8, _) = method_code(&cf8, "build");
    let append_calls = c8
        .iter()
        .filter(|i| {
            if let Instruction::Invokevirtual(idx) = i
                && let Ok((_, nat)) = cf8.constant_pool.try_get_method_ref(*idx)
                && let Ok((ni, _)) = cf8.constant_pool.try_get_name_and_type(*nat)
                && let Ok(name) = cf8.constant_pool.try_get_utf8(*ni)
            {
                return name.to_rust_string() == "append";
            }
            false
        })
        .count();
    assert_eq!(
        append_calls, 2,
        "Java 8 StringBuilder should coalesce `P + N + \"cd\"` into 1 append(String) after append(int)"
    );
}

#[test]
fn bytecode_synthetic_cleanup_array_ctor_dedup_deserializer_switch_and_scoped_asserts() {
    let src = r#"
import java.io.*;
import java.util.function.*;

public class SyntheticShapes {
    interface SerFn extends Function<Integer, Integer>, Serializable {}

    static final Runnable ANON_WITH_ASSERT = new Runnable() {
        public void run() {
            assert true;
        }
    };

    public static String[] makeA(IntFunction<String[]> f) { return f.apply(2); }
    public static String[] makeB(IntFunction<String[]> f) { return f.apply(3); }

    public static int useArrayCtors() {
        return makeA(String[]::new).length + makeB(String[]::new).length;
    }

    public static int roundTrip(SerFn fn, int x) throws Exception {
        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        try (ObjectOutputStream oos = new ObjectOutputStream(baos)) {
            oos.writeObject(fn);
        }
        try (ObjectInputStream ois = new ObjectInputStream(new ByteArrayInputStream(baos.toByteArray()))) {
            SerFn restored = (SerFn) ois.readObject();
            return restored.apply(x);
        }
    }

    public static void main(String[] args) throws Exception {
        ANON_WITH_ASSERT.run();
        SerFn f1 = x -> x + 1;
        SerFn f2 = x -> x * 2;
        SerFn f3 = x -> x - 3;
        System.out.println(useArrayCtors() + "," + roundTrip(f1, 5) + "," + roundTrip(f2, 5) + "," + roundTrip(f3, 5));
    }
}
"#;
    let Some(diff) = run_differential(
        &[("SyntheticShapes.java", src)],
        "SyntheticShapes",
        SourceVersion::Java25,
        &[],
        |_| {},
    ) else {
        return;
    };
    let cf = diff.ristretto_cf("SyntheticShapes");

    // 1. Multiple `String[]::new` method references share a SINGLE synthetic array-ctor helper.
    let arr_helpers = cf
        .methods
        .iter()
        .filter(|m| {
            cf.constant_pool
                .try_get_utf8(m.name_index)
                .is_ok_and(|n| n.to_rust_string().starts_with("lambda$useArrayCtors$"))
        })
        .count();
    assert_eq!(
        arr_helpers, 1,
        "expected exactly 1 deduplicated String[]::new helper method, found {arr_helpers}"
    );

    // 2. `$deserializeLambda$` with 3 serializable lambdas uses `Lookupswitch` on impl method name hash.
    let (_, _, deser_code, _) = method_code(&cf, "$deserializeLambda$");
    assert!(
        deser_code
            .iter()
            .any(|i| matches!(i, Instruction::Lookupswitch(_))),
        "$deserializeLambda$ with >=2 sites must use Lookupswitch dispatch"
    );

    // 3. Outer class has NO `$assertionsDisabled` field because `assert` lives only in the anonymous class!
    let outer_has_assert_field = cf.fields.iter().any(|f| {
        cf.constant_pool
            .try_get_utf8(f.name_index)
            .is_ok_and(|n| n.to_rust_string() == "$assertionsDisabled")
    });
    assert!(
        !outer_has_assert_field,
        "outer class must not synthesize $assertionsDisabled for asserts only inside an anonymous class"
    );
}

#[test]
fn bytecode_shared_enum_switch_map_and_nullable_enum_indy() {
    let src = r#"
public class EnumSwitchOpt {
    enum Color { RED, GREEN, BLUE }

    static int outerSwitch(Color c) {
        return switch (c) {
            case RED -> 10;
            case GREEN -> 20;
            case BLUE -> 30;
        };
    }

    static class Inner {
        static int innerSwitch(Color c) {
            switch (c) {
                case BLUE: return 3;
                case RED: return 1;
                default: return 2;
            }
        }
    }

    static int nullableSwitch(Color c) {
        return switch (c) {
            case null -> -1;
            case RED -> 100;
            default -> 200;
        };
    }

    public static void main(String[] args) {
        for (Color c : Color.values()) {
            System.out.println(outerSwitch(c) + "," + Inner.innerSwitch(c) + "," + nullableSwitch(c));
        }
        System.out.println(nullableSwitch(null));
    }
}
"#;
    let Some(diff) = run_differential(
        &[("EnumSwitchOpt.java", src)],
        "EnumSwitchOpt",
        SourceVersion::Java25,
        &[],
        |_| {},
    ) else {
        return;
    };

    // Classic enum switches on Java 25 use shared `$SwitchMap` tableswitch (no invokedynamic).
    let outer_cf = diff.ristretto_cf("EnumSwitchOpt");
    let (_, _, outer_code, _) = method_code(&outer_cf, "outerSwitch");
    assert!(
        !outer_code
            .iter()
            .any(|i| matches!(i, Instruction::Invokedynamic(_))),
        "classic enum switch should use $SwitchMap tableswitch, not SwitchBootstraps indy"
    );
    assert!(
        outer_code
            .iter()
            .any(|i| matches!(i, Instruction::Tableswitch(_))),
        "classic enum switch should lower to tableswitch"
    );

    let inner_cf = diff.ristretto_cf("EnumSwitchOpt$Inner");
    let (_, _, inner_code, _) = method_code(&inner_cf, "innerSwitch");
    assert!(
        !inner_code
            .iter()
            .any(|i| matches!(i, Instruction::Invokedynamic(_))),
        "nested class classic enum switch should share the top-level $SwitchMap holder"
    );

    // Nullable enum switch on Java 25 retains SwitchBootstraps.enumSwitch invokedynamic.
    let (_, _, null_code, _) = method_code(&outer_cf, "nullableSwitch");
    assert!(
        null_code
            .iter()
            .any(|i| matches!(i, Instruction::Invokedynamic(_))),
        "nullable enum switch should use SwitchBootstraps.enumSwitch invokedynamic"
    );

    // Only ONE synthetic `$SwitchMap` holder class is emitted across outer + nested classes.
    let switch_map_holders: Vec<&String> = diff
        .ristretto_classes
        .keys()
        .filter(|k| {
            k.starts_with("EnumSwitchOpt$")
                && k != &"EnumSwitchOpt$Color"
                && k != &"EnumSwitchOpt$Inner"
        })
        .collect();
    assert_eq!(
        switch_map_holders.len(),
        1,
        "outer and nested classes must share a single $SwitchMap holder class, found {switch_map_holders:?}"
    );
}

#[test]
fn bytecode_slot_reuse_const_final_elision_stack_yield_sync_and_record_mandated() {
    let src = r#"
public class BytecodeOptShapes {
    public record Pair(int a, String b) {}

    public record CompactPair(int a, String b) {
        public CompactPair {
            if (a < 0) a = 0;
        }
    }

    static int constFinalAndUnnamed(int[] arr) {
        final int FACTOR = 10;
        final String TAG = "ok";
        int _ = arr.length;
        int sum = 0;
        for (int _ : arr) {
            sum += FACTOR + TAG.length();
        }
        return sum;
    }

    static int stackYieldSwitch(int x) {
        return switch (x) {
            case 1 -> 10;
            case 2 -> { yield 20; }
            default -> 30;
        };
    }

    static int tryYieldSwitch(int x) {
        return switch (x) {
            case 1 -> {
                try {
                    yield 11;
                } finally {
                    // exercises Slot yield target when try/finally is present
                }
            }
            default -> 22;
        };
    }

    static int patternSlotReuse(Object o) {
        if (o instanceof String s) {
            return s.length();
        }
        if (o instanceof Pair(int a, _)) {
            return a;
        }
        return -1;
    }

    static int counter = 0;

    static int syncConstReturn(Object lock) {
        synchronized (lock) {
            return 42;
        }
    }

    static int syncWithWork(Object lock) {
        synchronized (lock) {
            counter++;
            return 42;
        }
    }

    static int foldBranches(boolean flag) {
        if (false) {
            Runnable dead = new Runnable() {
                public void run() {}
            };
        }
        int a = true ? 7 : 99;
        boolean b = flag ? true : false;
        boolean c = flag ? false : true;
        return a + (b ? 1 : 0) + (c ? 2 : 0);
    }

    static int sequentialDeadScopes(int n) {
        int acc = 0;
        {
            int a = n + 1;
            int b = a * 2;
            acc += b;
        }
        {
            String s = "len:" + n;
            acc += s.length();
        }
        if (n > 0) {
            acc += 5;
        }
        return acc;
    }

    static class ClosingRes implements AutoCloseable {
        final String id;
        final boolean failClose;
        ClosingRes(String id, boolean failClose) {
            this.id = id;
            this.failClose = failClose;
        }
        public void close() {
            System.out.println("close:" + id);
            if (failClose) throw new RuntimeException("close-fail:" + id);
        }
    }

    static String twrExistingAndSuppressed() {
        ClosingRes existing = new ClosingRes("ext", false);
        try (existing; ClosingRes inner = new ClosingRes("in", true)) {
            throw new RuntimeException("body-fail");
        } catch (RuntimeException e) {
            return e.getMessage() + "|sup=" + e.getSuppressed().length;
        }
    }

    public static void main(String[] args) {
        System.out.println(constFinalAndUnnamed(new int[]{1, 2, 3}));
        System.out.println(stackYieldSwitch(1) + "," + stackYieldSwitch(2) + "," + stackYieldSwitch(9));
        System.out.println(tryYieldSwitch(1) + "," + tryYieldSwitch(2));
        System.out.println(patternSlotReuse("hello") + "," + patternSlotReuse(new Pair(9, "x")) + "," + patternSlotReuse(123));
        System.out.println(syncConstReturn(new Object()) + "," + syncWithWork(new Object()));
        System.out.println(foldBranches(true) + "," + foldBranches(false));
        System.out.println(sequentialDeadScopes(4) + "," + sequentialDeadScopes(0));
        System.out.println(twrExistingAndSuppressed());
        System.out.println(new CompactPair(-5, "z"));
    }
}
"#;
    let Some(diff) = run_differential(
        &[("BytecodeOptShapes.java", src)],
        "BytecodeOptShapes",
        SourceVersion::Java25,
        &[],
        |_| {},
    ) else {
        return;
    };

    let cf = diff.ristretto_cf("BytecodeOptShapes");

    // 1. Stack-yield switch expression allocates NO extra yield slot (`max_locals == 1` for param `x`).
    let (_, stack_yield_locals, _, _) = method_code(&cf, "stackYieldSwitch");
    assert_eq!(
        stack_yield_locals, 1,
        "branch-only switch expression should yield on stack with max_locals == 1, got {stack_yield_locals}"
    );

    // 2. Constant `final` locals and unnamed `_` variables are elided from local slots.
    let (_, const_unnamed_locals, _, _) = method_code(&cf, "constFinalAndUnnamed");
    assert!(
        const_unnamed_locals <= 5,
        "constant final and unnamed `_` locals should be elided, got max_locals={const_unnamed_locals}"
    );

    // 3. `synchronized (lock) { return 42; }` elides the temp return slot (`max_locals <= 2`),
    //    and `synchronized (lock) { counter++; return 42; }` has the JVMS §3.14 self-covering handler.
    let (_, sync_locals, sync_code, _) = method_code(&cf, "syncConstReturn");
    assert!(
        sync_locals <= 2,
        "syncConstReturn should elide temp return slot (max_locals <= 2), got {sync_locals}"
    );
    assert!(
        sync_code
            .iter()
            .any(|i| matches!(i, Instruction::Bipush(42))),
        "constant return value 42 should be pushed directly after monitorexit"
    );
    let sync_exc = cf
        .methods
        .iter()
        .find(|m| {
            cf.constant_pool
                .try_get_utf8(m.name_index)
                .is_ok_and(|n| n.to_rust_string() == "syncWithWork")
        })
        .and_then(|m| {
            m.attributes.iter().find_map(|a| {
                if let Attribute::Code {
                    exception_table, ..
                } = a
                {
                    Some(exception_table.as_slice())
                } else {
                    None
                }
            })
        })
        .expect("syncWithWork Code attribute");
    assert!(
        sync_exc
            .iter()
            .any(|e| e.range_pc.start == e.handler_pc && e.catch_type == 0),
        "synchronized block must include JVMS §3.14 self-covering monitorexit exception handler: {sync_exc:?}"
    );

    // 4. Dead-branch anonymous class inside `while (false)` is still emitted cleanly.
    assert!(
        diff.ristretto_classes.contains_key("BytecodeOptShapes$1"),
        "anonymous class inside constant-false loop must still be emitted"
    );

    // 5. Implicit canonical & compact record constructors mark parameters `MANDATED`.
    for rec_name in ["BytecodeOptShapes$Pair", "BytecodeOptShapes$CompactPair"] {
        let rcf = diff.ristretto_cf(rec_name);
        let init = rcf
            .methods
            .iter()
            .find(|m| {
                rcf.constant_pool
                    .try_get_utf8(m.name_index)
                    .is_ok_and(|n| n.to_rust_string() == "<init>")
            })
            .expect("record canonical constructor");
        let params_attr = init.attributes.iter().find_map(|a| {
            if let Attribute::MethodParameters { parameters, .. } = a {
                Some(parameters)
            } else {
                None
            }
        });
        let params = params_attr.expect("MethodParameters attribute on record canonical ctor");
        assert_eq!(params.len(), 2);
        for p in params {
            assert!(
                p.access_flags.contains(
                    ristretto_classfile::attributes::MethodParameterAccessFlags::MANDATED
                ),
                "record {rec_name} canonical constructor parameter must have ACC_MANDATED"
            );
        }
    }
}

mod code_type_annotations {
    use super::method_code;
    use crate::harness::{assert_compiles_ok, openjdk_25_home, run_verified};
    use ristretto_classfile::ClassFile;
    use ristretto_classfile::attributes::{Attribute, Instruction, TargetType};

    const SOURCE: &str = r#"import java.lang.annotation.*;
import java.io.StringReader;
@Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) @interface V {}
@Target(ElementType.TYPE_USE) @interface H {}
@Target(ElementType.LOCAL_VARIABLE) @interface L {}
class D {
    static String straight(Object a) {
        @L @V @H String x = (@V @H String) a;
        return new @V @H String(x);
    }
    static boolean test(Object a) {
        try {
            if (a == null) throw new IllegalArgumentException();
            return a instanceof @V @H String;
        } catch (@V @H IllegalArgumentException e) { return false; }
    }
    static int resource() throws Exception {
        try (@V @H StringReader r = new java.io.StringReader("y")) { return r.read(); }
    }
    public static void main(String[] args) throws Exception {
        System.out.print(straight("x") + test("x") + test(null) + resource());
    }
}"#;

    const REFERENCES: &str = r#"import java.lang.annotation.*;
import java.util.function.*;
@Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) @interface V {}
class D {
    <T> D() {}
    static <T> Object id(Object x) { return x; }
    static void f() {
        Supplier<D> a = @V D::<@V String>new;
        Function<Object,Object> b = @V D::<@V String>id;
        D.<@V Long>id(new <@V Integer>D());
    }
    static int loop(String[] args) {
        for (@V String s : args) { if (!s.isEmpty()) return s.length(); }
        return 0;
    }
    public static void main(String[] args) { f(); System.out.print(loop(new String[]{"yes"})); }
}"#;

    #[test]
    fn references_and_explicit_type_arguments() {
        let Some(classes) = assert_compiles_ok(&[("D.java", REFERENCES)]) else {
            return;
        };
        let class = ClassFile::from_bytes(classes["D"].as_slice()).expect("parse D");
        let (_, _, code, attrs) = method_code(&class, "f");
        let annotations = attrs
            .iter()
            .find_map(|a| match a {
                Attribute::RuntimeVisibleTypeAnnotations {
                    type_annotations, ..
                } => Some(type_annotations),
                _ => None,
            })
            .expect("missing reference annotations");
        let mut targets = Vec::new();
        for annotation in annotations {
            let tag = annotation.target_type.target_type();
            let (TargetType::TypeArgument {
                type_argument_index: 0,
                offset,
                ..
            }
            | TargetType::Offset { offset, .. }) = annotation.target_type
            else {
                panic!("unexpected target {annotation:?}")
            };
            let mut pc = 0;
            let instruction = code.iter().find(|ins| {
                let found = pc == usize::from(offset);
                pc += ins.byte_len(pc);
                found
            });
            if matches!(tag, 0x48 | 0x49) {
                assert!(matches!(instruction, Some(Instruction::New(_))));
            } else {
                assert!(matches!(instruction, Some(Instruction::Invokedynamic(_))));
            }
            targets.push(tag);
        }
        targets.sort_unstable();
        assert_eq!([0x45, 0x46, 0x48, 0x49, 0x4a, 0x4b], targets.as_slice());
        if let Some(home) = openjdk_25_home() {
            assert_eq!("3", run_verified(home, &classes, "D"));
        }
    }

    #[test]
    fn enhanced_for_element() {
        let Some(classes) = assert_compiles_ok(&[("D.java", REFERENCES)]) else {
            return;
        };
        let class = ClassFile::from_bytes(classes["D"].as_slice()).expect("parse D");
        let (_, _, _, attrs) = method_code(&class, "loop");
        assert!(attrs.iter().any(|a| matches!(
            a, Attribute::RuntimeVisibleTypeAnnotations { type_annotations, .. }
            if type_annotations.len() == 1 && type_annotations[0].target_type.target_type() == 0x40
        )));
    }

    const BINDINGS: &str = r#"import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) @interface V {}
class D {
    static String pattern(Object o) {
        if (o instanceof @V String s) return s;
        return "";
    }
    static Object array() {
        return new @V String[1];
    }
    static Object direct(Object o) throws Exception {
        try { if (o == null) throw new IllegalArgumentException(); return o; }
        catch (@V IllegalArgumentException | @V ArithmeticException ex) { return ex; }
    }
}"#;

    fn binding_targets(method: &str) -> Vec<TargetType> {
        let classes = assert_compiles_ok(&[("D.java", BINDINGS)]).expect("compiled bindings");
        let class = ClassFile::from_bytes(classes["D"].as_slice()).expect("parse bindings");
        let (_, _, _, attrs) = method_code(&class, method);
        let annotations = attrs
            .iter()
            .find_map(|attr| match attr {
                Attribute::RuntimeVisibleTypeAnnotations {
                    type_annotations, ..
                } => Some(type_annotations),
                _ => None,
            })
            .expect("missing annotations on binding");
        if method == "array" {
            assert_eq!(1, annotations[0].type_path.len());
            assert_eq!(0, annotations[0].type_path[0].type_path_kind);
        }
        annotations.iter().map(|a| a.target_type.clone()).collect()
    }

    #[test]
    fn pattern_binds_annotated_local() {
        if openjdk_25_home().is_none() {
            return;
        }
        let targets = binding_targets("pattern");
        let [
            TargetType::LocalVar {
                local_variable_targets,
                ..
            },
        ] = targets.as_slice()
        else {
            panic!("unexpected pattern target {targets:?}")
        };
        assert_eq!(1, local_variable_targets[0].index);
        assert!(local_variable_targets[0].length > 0);
    }

    #[test]
    fn array_element_path_and_multi_catch_ordinals() {
        if openjdk_25_home().is_none() {
            return;
        }
        assert_eq!(
            [TargetType::Offset {
                target_type: 0x44,
                offset: 0
            }],
            binding_targets("array").as_slice()
        );
        assert_eq!(
            [
                TargetType::Catch {
                    target_type: 0x42,
                    exception_table_index: 0
                },
                TargetType::Catch {
                    target_type: 0x42,
                    exception_table_index: 1
                }
            ],
            binding_targets("direct").as_slice()
        );
    }

    fn check_target(method: &str, tag: u8) {
        let Some(classes) = assert_compiles_ok(&[("D.java", SOURCE)]) else {
            return;
        };
        let class = ClassFile::from_bytes(classes["D"].as_slice()).expect("parse D");
        let (_, max_locals, instructions, attrs) = method_code(&class, method);
        let mut pc = 0;
        let mut at = Vec::new();
        for ins in instructions {
            at.push((pc, ins));
            pc += ins.byte_len(pc);
        }
        let code_len = pc;
        for (visible, descriptor) in [(true, "LV;"), (false, "LH;")] {
            let annotations = attrs
                .iter()
                .find_map(|a| match a {
                    Attribute::RuntimeVisibleTypeAnnotations {
                        type_annotations, ..
                    } if visible => Some(type_annotations),
                    Attribute::RuntimeInvisibleTypeAnnotations {
                        type_annotations, ..
                    } if !visible => Some(type_annotations),
                    _ => None,
                })
                .expect("missing Code type annotations");
            let matching: Vec<_> = annotations
                .iter()
                .filter(|a| a.target_type.target_type() == tag)
                .collect();
            assert_eq!(
                1,
                matching.len(),
                "target {tag:#04x} in {method}: {annotations:?}"
            );
            let ann = matching[0];
            assert_eq!(
                descriptor,
                class
                    .constant_pool
                    .try_get_utf8(ann.type_index)
                    .expect("descriptor")
                    .to_rust_string()
            );
            let insn = |offset: u16| {
                at.iter()
                    .find(|(i, _)| *i == usize::from(offset))
                    .map(|(_, ins)| *ins)
            };
            match &ann.target_type {
                TargetType::Offset {
                    offset,
                    target_type: 0x43,
                } => assert!(matches!(insn(*offset), Some(Instruction::Instanceof(_)))),
                TargetType::Offset {
                    offset,
                    target_type: 0x44,
                } => assert!(matches!(insn(*offset), Some(Instruction::New(_)))),
                TargetType::TypeArgument {
                    offset,
                    type_argument_index: 0,
                    ..
                } => assert!(matches!(insn(*offset), Some(Instruction::Checkcast(_)))),
                TargetType::LocalVar {
                    local_variable_targets,
                    ..
                } => {
                    let [range] = local_variable_targets.as_slice() else {
                        panic!("bad ranges: {local_variable_targets:?}")
                    };
                    assert!(range.index < max_locals && range.length > 0);
                    assert!(usize::from(range.start_pc) + usize::from(range.length) <= code_len);
                    if tag == 0x40 {
                        assert_eq!(1, range.index);
                        assert!(matches!(insn(range.start_pc), Some(Instruction::New(_))));
                    } else {
                        assert_eq!(0, range.index);
                    }
                }
                TargetType::Catch {
                    exception_table_index,
                    ..
                } => assert_eq!(0, *exception_table_index),
                ty => panic!("invalid target {ty:?}"),
            }
        }
        if let Some(home) = openjdk_25_home() {
            assert_eq!("xtruefalse121", run_verified(home, &classes, "D"));
        }
    }

    #[test]
    fn cast() {
        check_target("straight", 0x47);
    }
    #[test]
    fn allocation() {
        check_target("straight", 0x44);
    }
    #[test]
    fn local_without_debug() {
        check_target("straight", 0x40);
    }
    #[test]
    fn resource_local() {
        check_target("resource", 0x41);
    }
    #[test]
    fn type_test_after_branch() {
        check_target("test", 0x43);
    }
    #[test]
    fn exception_parameter() {
        check_target("test", 0x42);
    }
}

mod annotation_paths {
    use crate::harness::{assert_both_reject, assert_compiles_ok, run_differential};
    use ristretto_classfile::ClassFile;
    use ristretto_classfile::attributes::{Attribute, TargetType};
    use ristretto_compiler::SourceVersion;

    const MARK: &str = "import java.lang.annotation.*;
        import java.lang.reflect.*;
        @Retention(RetentionPolicy.RUNTIME) @Target(ElementType.TYPE_USE) @interface A {}";

    fn compare(src: &str, parameters: bool) {
        let input = format!("{MARK}\n{src}");
        let flags: &[&str] = if parameters { &["-parameters"] } else { &[] };
        let _ = run_differential(
            &[("T.java", &input)],
            "T",
            SourceVersion::Java25,
            flags,
            |o| {
                o.parameters = parameters;
            },
        );
    }

    #[test]
    fn unused_branch_local() {
        compare(
            "class T { public static void main(String[] args) {
            @A int unused;
            if (args.length > 0) System.out.print(1);
        }}",
            false,
        );
    }

    #[test]
    fn unused_straight_local() {
        compare(
            "class T { public static void main(String[] args) {
            @A long unused;
            System.out.print(1);
        }}",
            false,
        );
    }

    #[test]
    fn implicit_enclosing_type() {
        compare(
            r#"class T {
            class I {}
            @A I f;
            T.@A I g;
            public static void main(String[] args) throws Exception {
                for (String n : new String[]{"f", "g"}) {
                    AnnotatedType t=T.class.getDeclaredField(n).getAnnotatedType();
                    System.out.print(t.isAnnotationPresent(A.class));
                    System.out.print(t.getAnnotatedOwnerType().isAnnotationPresent(A.class));
                }
            }
        }"#,
            false,
        );
    }

    #[test]
    fn implicit_generic_enclosing_type() {
        compare(
            r#"class T {
            class I<X> { class N<Y> {} }
            I<@A String> f;
            I<@A String>.N<@A Long> g;
            public static void main(String[] args) throws Exception {
                for (String n : new String[]{"f","g"}) {
                    AnnotatedParameterizedType t = (AnnotatedParameterizedType) T.class.getDeclaredField(n).getAnnotatedType();
                    System.out.print(t.getAnnotatedActualTypeArguments()[0].isAnnotationPresent(A.class));
                }
            }
        }"#,
            false,
        );
    }

    #[test]
    fn implicit_inner_methods() {
        compare(
            r#"class T {
            class I {}
            @A I m(@A I x){ return x; }
            public static void main(String[] args) throws Exception {
                Method m = T.class.getDeclaredMethod("m", I.class);
                System.out.print(m.getAnnotatedReturnType().isAnnotationPresent(A.class));
                System.out.print(m.getAnnotatedParameterTypes()[0].isAnnotationPresent(A.class));
            }
        }"#,
            false,
        );
    }

    const CAPTURE: &str = "class T {
        public static void main(String[] args) {
            int n = args.length;
            class L {
                L(@A String x) { System.out.print(n); }
            }
            for (AnnotatedType t : L.class.getDeclaredConstructors()[0].getAnnotatedParameterTypes()) {
                if (t.isAnnotationPresent(A.class)) System.out.print(t.getType().getTypeName());
            }
        }
    }";

    #[test]
    fn captured_constructor() {
        compare(CAPTURE, false);
    }

    #[test]
    fn captured_constructor_with_parameters() {
        compare(CAPTURE, true);
    }

    #[test]
    fn local_annotation_class_literal() {
        compare(
            "@Retention(RetentionPolicy.RUNTIME) @interface Tag { Class<?> value(); }
        class T { public static void main(String[] args) {
            class L {}
            @Tag(L.class) class M {}
            System.out.print(M.class.getAnnotation(Tag.class).value() == L.class);
        }}",
            false,
        );
    }

    #[test]
    fn shadowing_annotation_class_literal() {
        compare(
            "@Retention(RetentionPolicy.RUNTIME) @interface Tag { Class<?> value(); }
        class L {}
        class T { public static void main(String[] args) {
            class L {}
            @Tag(L.class) class M {}
            System.out.print(M.class.getAnnotation(Tag.class).value() == L.class);
        }}",
            false,
        );
    }

    #[test]
    fn trailing_return_dimensions() {
        compare(
            r#"class T {
            java.util.List<@A String> m()[] {return null;}
            public static void main(String[] args) throws Exception {
                AnnotatedArrayType a=(AnnotatedArrayType)T.class.getDeclaredMethod("m").getAnnotatedReturnType();
                AnnotatedParameterizedType t=(AnnotatedParameterizedType)a.getAnnotatedGenericComponentType();
                System.out.print(t.getAnnotatedActualTypeArguments()[0].isAnnotationPresent(A.class));
            }
        }"#,
            false,
        );
    }

    #[test]
    fn array_creation_paths() {
        let input = format!(
            "{MARK}
            class T {{
                static Object f(){{return new int @A [1];}}
                static Object g(){{return new String[2] @A [];}}
                static Object h(){{return new @A String[2][];}}
            }}"
        );
        let Some(classes) = assert_compiles_ok(&[("T.java", &input)]) else {
            return;
        };
        let cf = ClassFile::from_bytes(classes["T"].as_slice()).expect("T.class");
        for (name, expected) in [("f", 0), ("g", 1), ("h", 2)] {
            let (_, _, _, attrs) = super::method_code(&cf, name);
            let paths: Vec<_> = attrs
                .iter()
                .filter_map(|a| {
                    if let Attribute::RuntimeVisibleTypeAnnotations {
                        type_annotations, ..
                    } = a
                    {
                        Some(type_annotations)
                    } else {
                        None
                    }
                })
                .flatten()
                .filter_map(|ann| {
                    matches!(
                        ann.target_type,
                        TargetType::Offset {
                            target_type: 0x44,
                            ..
                        }
                    )
                    .then_some(ann.type_path.len())
                })
                .collect();
            assert_eq!(paths, [expected], "{name}");
        }
    }

    #[test]
    fn method_annotation_after_static_field() {
        compare(
            r#"@Retention(RetentionPolicy.RUNTIME) @interface V { int value(); }
        class T {
            final int n = 5;
            static int m = 4;
            @V(n) public void f() {}
            public static void main(String[] args) throws Exception {
                System.out.print(T.class.getMethod("f").getAnnotation(V.class).value());
            }
        }"#,
            false,
        );
    }

    #[test]
    fn static_method_annotation_after_instance_field() {
        let _ = assert_both_reject(
            "static method",
            "T.java",
            r#"@interface V { String value(); }
            class T { final String s="a"; @V(s) static void f() {} }"#,
        );
    }

    #[test]
    fn package_qualifier() {
        let _ = assert_both_reject(
            "package annotation",
            "T.java",
            &format!("{MARK} class T {{ @A java.lang.String f; }}"),
        );
    }

    #[test]
    fn static_qualifier() {
        let _ = assert_both_reject(
            "static qualifier",
            "T.java",
            &format!("{MARK} class T {{ static class S {{}} @A T.S f; }}"),
        );
    }

    #[test]
    fn capture_in_instance_method() {
        compare("class T {
            void inspect(int n) {
                class L {
                    L(@A String x) { System.out.print(n); }
                }
                for (AnnotatedType t : L.class.getDeclaredConstructors()[0].getAnnotatedParameterTypes()) {
                    if (t.isAnnotationPresent(A.class)) System.out.print(t.getType().getTypeName());
                }
            }
            public static void main(String[] args) { new T().inspect(42); }
        }", true);
    }

    #[test]
    fn member_constructor() {
        compare("class T {
            class I { I(@A String x) {} }
            public static void main(String[] args) {
                for (AnnotatedType t : I.class.getDeclaredConstructors()[0].getAnnotatedParameterTypes()) {
                    if (t.isAnnotationPresent(A.class)) System.out.print(t.getType().getTypeName());
                }
            }
        }", true);
    }

    #[test]
    fn annotation_context_after_static_field() {
        compare(
            r#"@Retention(RetentionPolicy.RUNTIME) @interface V { int value(); }
            class T {
                final int n = 5;
                static int m = 4;
                @V(n) public int f;
                static int j = 2;
                @V(n) public T() {}
                public static void main(String[] args) throws Exception {
                    System.out.print(T.class.getField("f").getAnnotation(V.class).value());
                    System.out.print(T.class.getConstructor().getAnnotation(V.class).value());
                }
            }"#,
            false,
        );
    }

    #[test]
    fn local_class_array_literal() {
        compare(
            "@Retention(RetentionPolicy.RUNTIME) @interface Tag { Class<?> value(); }
        class T { public static void main(String[] args) {
            class L {}
            @Tag(L[][].class) class M {}
            System.out.print(M.class.getAnnotation(Tag.class).value() == L[][].class);
        }}",
            false,
        );
    }

    #[test]
    fn legal_qualified_declaration_annotation() {
        compare(
            r#"@Target({ElementType.FIELD, ElementType.TYPE_USE})
            @Retention(RetentionPolicy.RUNTIME) @interface Both {}
            class T {
                @Both java.lang.String f;
                java.lang.@A String g;
                public static void main(String[] args) throws Exception {
                    Field f = T.class.getDeclaredField("f");
                    System.out.print(f.isAnnotationPresent(Both.class));
                    System.out.print(f.getAnnotatedType().isAnnotationPresent(Both.class));
                    System.out.print(T.class.getDeclaredField("g").getAnnotatedType().isAnnotationPresent(A.class));
                }
            }"#,
            false,
        );
    }

    #[test]
    fn package_in_formal_type() {
        let _ = assert_both_reject(
            "formal type",
            "T.java",
            &format!("{MARK} class T {{ void f(@A java.lang.String s) {{}} }}"),
        );
    }

    #[test]
    fn static_qualifier_in_argument() {
        let _ = assert_both_reject(
            "argument",
            "T.java",
            &format!("{MARK} class T {{ static class S {{}} java.util.List<@A T.S> xs; }}"),
        );
    }

    #[test]
    fn legal_outer_type_use() {
        compare(
            r#"class T {
            class I {}
            @A T.I f;
            public static void main(String[] args) throws Exception {
                AnnotatedType t = T.class.getDeclaredField("f").getAnnotatedType();
                System.out.print(t.isAnnotationPresent(A.class));
                System.out.print(t.getAnnotatedOwnerType().isAnnotationPresent(A.class));
            }
        }"#,
            false,
        );
    }

    #[test]
    fn no_target_on_type_argument() {
        let _ = assert_both_reject(
            "type argument",
            "T.java",
            "@interface A{} class T { java.util.List<@A String> xs; }",
        );
    }

    #[test]
    fn no_target_on_type_parameter() {
        compare(
            "@Retention(RetentionPolicy.RUNTIME) @interface B{} class T<@B X> {
            public static void main(String[] args) {
                System.out.print(T.class.getTypeParameters()[0].isAnnotationPresent(B.class));
            }
        }",
            false,
        );
    }

    #[test]
    fn type_use_only_on_void() {
        let _ = assert_both_reject(
            "void return",
            "T.java",
            &format!("{MARK} class T {{ @A void f(){{}} }}"),
        );
    }

    #[test]
    fn annotation_on_void_method_is_only_a_declaration() {
        compare(
            r#"@Target({ElementType.METHOD,ElementType.TYPE_USE})
            @Retention(RetentionPolicy.RUNTIME) @interface Both {}
            class T {
                @Both void f() {}
                public static void main(String[] args) throws Exception {
                    Method m = T.class.getDeclaredMethod("f");
                    System.out.print(m.isAnnotationPresent(Both.class));
                    System.out.print(m.getAnnotatedReturnType().isAnnotationPresent(Both.class));
                }
            }"#,
            false,
        );
    }

    #[test]
    fn duplicate_target() {
        let _ = assert_both_reject(
            "duplicate target",
            "T.java",
            "import java.lang.annotation.*;
            @Target({ElementType.TYPE,ElementType.TYPE}) @interface A{}",
        );
    }

    #[test]
    fn enum_annotation_value_in_parentheses() {
        compare(
            "enum E { V }
        @Retention(RetentionPolicy.RUNTIME) @interface B { E value(); }
        @B((E.V)) class T { public static void main(String[] args) {
            System.out.print(T.class.getAnnotation(B.class).value());
        }}",
            false,
        );
    }

    #[test]
    fn parenthesized_class_literal() {
        let _ = assert_both_reject(
            "class literal",
            "T.java",
            "@interface D {Class<?> value();}
            @D((String.class)) class T {}",
        );
    }

    #[test]
    fn parenthesized_annotation_meta_values() {
        compare(
            r#"@Target((ElementType.FIELD)) @Retention((RetentionPolicy.RUNTIME)) @interface B {}
        class T {
            @B int f;
            public static void main(String[] args) throws Exception {
                System.out.print(T.class.getDeclaredField("f").isAnnotationPresent(B.class));
            }
        }"#,
            false,
        );
    }
}
