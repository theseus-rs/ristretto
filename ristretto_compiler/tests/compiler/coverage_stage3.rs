//! Additional semantic analysis, generic overload/inference, lambda checked-exception
//! inference, wildcard bounds, module-import visibility, flow-analysis, and dead-branch
//! codegen coverage tests.

use crate::harness::{openjdk_25_home, shared_classpath};
use ristretto_compiler::lexer;
use ristretto_compiler::parser;
use ristretto_compiler::sema::{check, enter, env, flow};
use ristretto_compiler::span::{FileId, SourceFile};
use ristretto_compiler::{
    Compiler, CompilerOptions, DiagnosticBag, LintOptions, SourceUnit, SourceVersion,
};

fn compile_with_opts(
    opts: CompilerOptions,
    sources: &[(&str, &str)],
) -> ristretto_compiler::Result<ristretto_compiler::CompileOutput> {
    let Some(cp) = shared_classpath() else {
        return Ok(ristretto_compiler::CompileOutput {
            classes: std::collections::BTreeMap::new(),
            diagnostics: Vec::new(),
            rendered_diagnostics: String::new(),
        });
    };
    let compiler = Compiler::with_classpath(opts, cp);
    let units: Vec<SourceUnit> = sources
        .iter()
        .map(|(p, s)| SourceUnit::new(*p, *s))
        .collect();
    compiler.compile_sources(&units)
}

#[test]
fn generic_lambda_checked_exception_inference_all_stmts_and_exprs() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let src = r#"
import java.io.*;
import java.util.function.*;

public class LambdaThrowsInference {
    @FunctionalInterface
    interface Throwing<E extends Exception> {
        int run() throws E;
    }

    static <E extends Exception> int invoke(Throwing<E> fn) throws E {
        return fn.run();
    }

    static int risky(int x) throws IOException {
        if (x < 0) throw new IOException("neg");
        return x;
    }

    static <E extends Exception> int genericRisky(int x) throws E {
        return x;
    }

    static class Outer {
        class Inner {
            Inner(int x) throws IOException {
                if (x < 0) throw new IOException("ctor");
            }
        }
    }

    int exerciseAll(int n, Object lock, Closeable res, Outer outer, int[] arr) throws IOException {
        // 1. Expression-body lambda inferring E = IOException
        int r0 = invoke(() -> risky(n));

        // 2. Method reference to generic method with unconstrained throws type var E -> RuntimeException
        IntUnaryOperator unconstMref = LambdaThrowsInference::genericRisky;
        r0 += unconstMref.applyAsInt(n);

        // 3. Block-body lambda exercising EVERY statement & expression arm in collect_*_thrown_checked
        int r1 = invoke(() -> {
            int acc = 0;
            synchronized (lock) {
                acc += risky(n);
            }
            if (n == 1) {
                throw new IOException("direct");
            } else if (n == 2) {
                acc += risky(2);
            }
            while (acc < 0) { acc += risky(1); }
            do { acc += 1; } while (acc < 0);
            for (int i = 0; i < 1; i++) { acc += risky(i); }
            int j = 0;
            for (j = 0; j < 1; j++) { acc += j; }
            for (int v : new int[] { risky(0), 2 }) { acc += v; }
            lbl: {
                if (acc < 0) break lbl;
            }
            try (Closeable c1 = res; res) {
                if (n == 3) throw new FileNotFoundException("caught");
            } catch (FileNotFoundException e) {
                acc += 3;
            } finally {
                acc += 4;
            }
            // Statement switch with throw, block, expr, stmts, guard
            switch (lock) {
                case String s when s.length() > 0 -> throw new IOException(s);
                case Integer iv -> { acc += iv; }
                case Long lv -> acc = acc + lv.intValue();
                default -> {}
            }
            switch (n) {
                case 1:
                    acc += risky(1);
                    break;
                default:
                    break;
            }
            assert acc >= 0 : "ok";

            // Expressions: qualified NewClass, binary, assign, arrayAccess, unary, paren, cast,
            // instanceof, fieldAccess, conditional, newArray, arrayInit, switch expr, methodRef
            Outer.Inner inner = outer.new Inner(risky(0));
            int[] created = new int[risky(1)];
            int[] initArr = { risky(0), 1 };
            acc += (int) ((arr[risky(0)] + created.length + initArr[0]) * 1);
            acc = (n > 0 ? risky(1) : risky(2)) + (inner instanceof Outer.Inner ? 1 : 0);
            int swVal = switch (lock) {
                case String s when s.length() > 1 -> throw new IOException(s);
                case Integer iv -> { yield risky(iv); }
                case Long lv -> risky(lv.intValue());
                default -> { yield 0; }
            };
            IntSupplier boundRef = (outer.toString())::length;
            return acc + swVal + boundRef.getAsInt();
        });
        return r0 + r1;
    }
}
"#;
    let out = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            verify_bytecode: true,
            ..CompilerOptions::default()
        },
        &[("LambdaThrowsInference.java", src)],
    )
    .expect("compile LambdaThrowsInference");
    assert!(out.classes.contains_key("LambdaThrowsInference"));
}

#[test]
fn overload_specificity_wildcard_capture_poly_compat_and_dead_branches() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let src = r#"
import java.util.*;
import java.util.function.*;

public class OverloadsAndPoly {
    interface I1 { Object m(String s); }
    interface I2 { String m(String s); }
    interface AbsI { int k(int x); }
    interface DefI extends AbsI { default int k(int x) { return x; } }
    interface D1 { default String d(int x) { return "d"; } }
    static class BaseD { public String d(int x) { return "c"; } }

    // select_most_specific intersection / multiple-bound tie-breaking (all-abstract, unique non-abstract, class vs default)
    static <T extends I1 & I2> String tieAllAbstract(T x) { return x.m("a"); }
    static <T extends AbsI & DefI> int tieUniqueNonAbstract(T x) { return x.k(1); }
    static <T extends BaseD & D1> String tieClassVsDefault(T x) { return x.d(1); }

    // is_decl_param_more_specific_or_eq: exact vs TypeVar, TypeVar vs TypeVar, Array vs Array, parameterized List<...>
    static class SpecBase {
        static <T> int specList(List<T> xs, Object o) { return 2; }
        static int specWild(List<? extends CharSequence> xs, Object o) { return 2; }
        static int specWild2(List<?> xs, Object o) { return 3; }
        static <T> int specArr(T[] xs) { return 2; }
        static <T> int specTv(T x, Object o) { return 2; }
    }
    static class SpecSub extends SpecBase {
        static int specList(List<String> xs, String o) { return 1; }
        static int specWild(List<String> xs, String o) { return 1; }
        static int specWild2(List<String> xs, String o) { return 1; }
        static int specArr(String[] xs) { return 1; }
        static <T extends CharSequence> int specTv(T x, String o) { return 1; }
    }

    // wildcard_capture_compatible
    static <T> void capturePair(List<T> list, T elem) {}

    // is_poly_compatible for Switch, Conditional, Paren, NewClass diamond
    static int pick(int x) { return x; }
    static int pick(String s) { return s.length(); }
    static int pick(List<String> xs) { return xs.size(); }

    // Dead branch with local and anonymous classes (collect_dead_branch_classes_stmt)
    static int deadBranches(int n) {
        if (false) {
            class DeadLocal {
                int v() { return 1; }
            }
            Runnable r = new Runnable() {
                @Override
                public void run() {}
            };
            if (n > 0) {
                r.run();
                return new DeadLocal().v();
            }
        }
        return n;
    }

    int exercise(
        List<String> ls,
        List<? super String> lsup,
        List<?> lwild,
        String[] sa,
        boolean flag,
        int n
    ) {
        int total = SpecSub.specList(ls, "a")
            + SpecSub.specWild(ls, "a")
            + SpecSub.specWild2(ls, "a")
            + SpecSub.specArr(sa)
            + SpecSub.specTv("hi", "a");
        capturePair(lsup, "ok");
        capturePair(lwild, null);

        // Poly switch, conditional, paren, and diamond in overloaded calls
        total += pick(switch (n) {
            case 1 -> "one";
            default -> { yield "other"; }
        });
        total += pick((flag ? new ArrayList<>() : new LinkedList<>()));
        total += pick(new ArrayList<>());
        total += deadBranches(n);
        return total;
    }
}
"#;
    let out = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            verify_bytecode: true,
            ..CompilerOptions::default()
        },
        &[("OverloadsAndPoly.java", src)],
    )
    .expect("compile OverloadsAndPoly");
    assert!(out.classes.contains_key("OverloadsAndPoly"));
}

#[test]
fn wildcard_bounds_visibility_imports_modules_and_flow_diagnostics() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };

    // 1. Wildcard bounds (upper/lower valid & invalid, parameterized bound) + local primitive wildcard bounds
    let wild_bounds_src = "
import java.util.*;
public class WildBounds {
    static class NumBox<T extends Number> {}
    static class ParamBox<T extends List<String>> {}
    NumBox<? extends Integer> ok1;
    NumBox<? extends Runnable> ok2;
    NumBox<? extends String> bad1;
    NumBox<? super Integer> ok3;
    NumBox<? super String> bad2;
    ParamBox<? super ArrayList<?>> ok4;

    void localWilds() {
        List<? extends int> p1 = null;
        List<? super int> p2 = null;
        if (p1 == null && p2 == null) {}
    }
}
";
    let err_wild = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            ..CompilerOptions::default()
        },
        &[("WildBounds.java", wild_bounds_src)],
    )
    .expect_err("wildcard bound errors expected");
    assert!(err_wild.to_string().contains("not within bounds"));

    // 2. Ambiguous single-static and static-on-demand field imports
    let amb_a = "package p; public class A { public static final int X = 1; }\n";
    let amb_b = "package p; public class B { public static final int X = 2; }\n";
    let amb_single = "import static p.A.X; import static p.B.X; public class AmbS { int v = X; }\n";
    let amb_od = "import static p.A.*; import static p.B.*; public class AmbOD { int v = X; }\n";
    assert!(
        compile_with_opts(
            CompilerOptions {
                java_home: Some(jdk_home.clone()),
                ..CompilerOptions::default()
            },
            &[
                ("p/A.java", amb_a),
                ("p/B.java", amb_b),
                ("AmbS.java", amb_single),
                ("AmbOD.java", amb_od),
            ],
        )
        .is_err()
    );

    // 3. On-demand nested-type accessibility (private/protected/package/public) + `import module`
    let outer_pkg = "
package p1;
public class Outer {
    private static class Priv {}
    protected static class Prot { public Prot() {} }
    static class Pkg {}
    public static class Pub {}
}
";
    let sub_pkg = "
package p2;
import p1.Outer.*;
import module java.sql;
public class SubUser extends p1.Outer {
    Prot prot = new Prot();
    Pub pub = new Pub();
    Connection conn;
}
";
    let out_sub = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            ..CompilerOptions::default()
        },
        &[("p1/Outer.java", outer_pkg), ("p2/SubUser.java", sub_pkg)],
    )
    .expect("compile SubUser with protected/public on-demand and import module");
    assert!(out_sub.classes.contains_key("p2.SubUser"));

    // 4. Flow diagnostics: fallthrough lint, non-final field in TWR, missing return in lambda & local class, local record compact ctor
    let flow_warn_src = "
public class FlowFallthrough {
    int f(int x) {
        int r = 0;
        switch (x) {
            case 1:
                r += 1;
            case 2:
                r += 2;
                break;
            default:
                r += 3;
        }
        record LocalRec(int v) {
            LocalRec {
                if (v < 0) throw new IllegalArgumentException();
            }
        }
        return r + new LocalRec(1).v();
    }
}
";
    let out_ft = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            lint: LintOptions {
                all: true,
                ..LintOptions::default()
            },
            ..CompilerOptions::default()
        },
        &[("FlowFallthrough.java", flow_warn_src)],
    )
    .expect("compile FlowFallthrough");
    assert!(
        out_ft
            .diagnostics
            .iter()
            .any(|d| d.message.contains("fall-through"))
    );

    let flow_err_src = "
import java.io.Closeable;
import java.util.function.IntSupplier;

public class FlowErrs {
    Closeable nonFinalField;

    void badTwr() throws Exception {
        try (nonFinalField) {}
    }

    void missingReturns() {
        IntSupplier s = () -> {
            int x = 1;
        };
        class LocalMissing {
            int compute() {
                int y = 2;
            }
        }
        if (s == null) new LocalMissing();
    }
}
";
    let err_flow = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            ..CompilerOptions::default()
        },
        &[("FlowErrs.java", flow_err_src)],
    )
    .expect_err("flow errors expected");
    let rendered = err_flow.to_string();
    assert!(rendered.contains("try-with-resources"));
    assert!(rendered.contains("missing return statement"));

    // 5. Direct helper calls for low-level sema entrypoints (`enter::resolve_simple_type_name`,
    //    `check::check_unit`, `flow::check_flow`, `SymbolTable::package_exists`,
    //    and `module_reads` transitive closure fallback)
    if let Some(cp) = shared_classpath() {
        let mut bag = DiagnosticBag::new();
        let fid = FileId(0);
        let sf = SourceFile::new(
            fid,
            "Direct.java",
            "public class Direct { int f() { return 1; } }\n",
        );
        let stream = lexer::lex(fid, &sf.text, SourceVersion::Java25, &mut bag);
        let cu = parser::parse(fid, &sf.text, &stream, SourceVersion::Java25, &mut bag);
        let files = vec![sf];
        let units = vec![cu];
        let mut table = env::SymbolTable::new(cp);
        enter::enter_types(&units, &files, &mut table, &mut bag);
        assert_eq!(
            enter::resolve_simple_type_name("String", "Direct", fid, &table).as_deref(),
            Some("java/lang/String")
        );
        assert!(table.package_exists("java/lang"));
        assert!(!table.package_exists("no/such/pkg"));

        let (sema, check_diags) =
            check::check_unit(&units[0], &files[0], &table, SourceVersion::Java25);
        bag.extend(check_diags.into_vec());
        flow::check_flow(&units[0], &files[0], &sema, &table, &mut bag);
        assert!(!bag.has_errors());
    }
    let _ = jdk_home;
}

#[test]
fn const_ternary_dead_branch_walkers_pattern_switches_and_check_edges() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };

    // 1. Constant conditional promotions (const_eval.rs), pattern switches with String/Enum/primitive
    //    constants (emit_body.rs), nested local capture forwarding, lambda super::/Inner::new/switch
    //    captures, parameterized sealed switch disjoint subtype skipping, explicit-param generic lambda,
    //    and comprehensive dead-branch AST walker (emit_body.rs:4732-5005)
    let src = r#"
import java.io.Closeable;
import java.util.*;
import java.util.function.*;

public class Stage4Edges {
    // Compile-time constant conditional promotions (const_eval.rs:593-658)
    static final boolean C_BOOL = true ? true : false;
    static final String C_STR = true ? "a" : "b";
    static final byte C_B1 = true ? (byte) 1 : 2;
    static final byte C_B2 = false ? 2 : (byte) 1;
    static final short C_S1 = true ? (short) 1 : (byte) 2;
    static final short C_S2 = false ? (byte) 2 : (short) 1;
    static final short C_S3 = true ? (short) 1 : 100;
    static final char C_CH1 = true ? 'a' : 65;
    static final char C_CH2 = false ? 65 : 'b';
    static final int C_I1 = true ? (byte) 1 : 100000;
    static final long C_L1 = true ? 1L : 2;
    static final float C_F1 = true ? 1.0f : 2L;
    static final double C_D1 = true ? 1.0 : 2.0f;

    enum Color { RED, BLUE }

    sealed interface Box<T> permits IntBox, StrBox {}
    record IntBox(int x) implements Box<Integer> {}
    record StrBox(String s) implements Box<String> {}

    class MemberInner {
        int val() { return 7; }
    }

    static <T, R> R applyFn(Function<T, R> fn, T input) {
        return fn.apply(input);
    }

    static int evalBox(Box<String> b) {
        // JLS §14.11.1.1: IntBox implements Box<Integer>, disjoint from Box<String>, so omitted!
        return switch (b) {
            case StrBox sb -> sb.s().length();
        };
    }

    int switchesAndCaptures(Object obj, long lv, int captured, Closeable res, int[] arr) throws Exception {
        // Pattern switch on Object with guarded String + qualified Enum constant + type pattern
        int r = switch (obj) {
            case String s when s.equals("hello") -> 10;
            case Color.RED -> 20;
            case String s -> s.length();
            default -> 0;
        };

        // Guarded long comparisons without relying on primitive switch preview syntax.
        r += switch (Long.valueOf(lv)) {
            case Long n when n == 1L -> 1;
            case Long n when n == 2L -> 2;
            case Long other -> other.intValue();
        };

        // Explicit-param lambda inside generic method call
        r += applyFn((String s) -> s.length(), "abc");

        // Nested local class forwarding an outer method local through captured_local_fields
        class OuterLocal {
            int makeInner() {
                class InnerLocal {
                    int read() { return captured + 1; }
                }
                return new InnerLocal().read();
            }
        }
        r += new OuterLocal().makeInner();

        // Lambdas capturing `this` via super::toString, MemberInner::new, and switch expr
        Supplier<String> supRef = () -> {
            Supplier<String> inner = super::toString;
            Supplier<MemberInner> ctorRef = MemberInner::new;
            int sw = switch (captured) {
                case 1 -> ctorRef.get().val();
                default -> 0;
            };
            return inner.get() + sw;
        };
        r += supRef.get().length();

        // Exhaustive dead-branch walker (collect_dead_branch_classes_stmt & _expr)
        if (false) {
            int localInDead = 1;
            if (localInDead > 0) {
                localInDead += 1;
            } else {
                localInDead += 2;
            }
            while (localInDead < 0) { localInDead++; }
            do { localInDead--; } while (localInDead > 0);
            for (int i = 0; i < 1; i++) { localInDead += i; }
            int j = 0;
            for (j = 0; j < 1; j++) { localInDead += j; }
            for (int v : new int[] { 1, 2 }) { localInDead += v; }
            synchronized (this) {
                localInDead += 1;
            }
            try (Closeable c = res; res) {
                localInDead += 1;
            } catch (RuntimeException ex) {
                localInDead += 2;
            } finally {
                localInDead += 3;
            }
            switch (obj) {
                case String s when s.length() > 0 -> { localInDead += s.length(); }
                case Integer iv -> localInDead = localInDead + iv;
                case Long lv2 -> throw new RuntimeException();
                default -> {}
            }
            switch (captured) {
                case 1:
                    localInDead += 1;
                    break;
                default:
                    break;
            }
            lbl: {
                if (localInDead < 0) break lbl;
            }
            assert localInDead >= 0 : "dead";

            // Expressions inside dead branch
            int[] created = new int[localInDead + 1];
            int[] initArr = { 1, arr[0] };
            int swExpr = switch (obj) {
                case String s when s.length() > 1 -> s.length();
                case Integer iv -> { yield iv; }
                case Long lv2 -> throw new RuntimeException();
                default -> 0;
            };
            int cond = (obj instanceof String ? ((String) obj).length() : (-(created.length + initArr[0])));
            Runnable deadAnon = new Runnable() {
                @Override
                public void run() {}
            };
            class DeadLocalCls {
                int k() { return swExpr + cond; }
            }
            deadAnon.run();
            return new DeadLocalCls().k();
        }
        return r + (C_BOOL ? C_STR.length() : 0) + C_B1 + C_B2 + C_S1 + C_S2 + C_S3 + C_CH1 + C_CH2 + C_I1 + (int) C_L1 + (int) C_F1 + (int) C_D1;
    }
}
"#;
    let out = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            verify_bytecode: true,
            ..CompilerOptions::default()
        },
        &[("Stage4Edges.java", src)],
    )
    .expect("compile Stage4Edges");
    assert!(out.classes.contains_key("Stage4Edges"));

    // 2. Negative check.rs edges:
    //    - Local type table active with primitive type args `List<int>`, `List<? extends int>`, `List<? super int>`
    //    - Ambiguous type reference inside method body with local type table active
    //    - Extending non-static inner class without enclosing instance
    //    - Method reference throwing checked exception not allowed by SAM
    let dup1 = "package dp1; public class Dup {}\n";
    let dup2 = "package dp2; public class Dup {}\n";
    let neg_edges = "
import java.io.IOException;
import java.util.*;
import dp1.*;
import dp2.*;

public class CheckNegEdges {
    class NonStaticInner {}
    static class BadExtend extends NonStaticInner {}

    static void throwsIo() throws IOException {}

    void localChecks() {
        class LocalAnchor {}
        LocalAnchor la = new LocalAnchor();
        List<int> p0 = null;
        List<? extends int> p1 = null;
        List<? super int> p2 = null;
        Dup amb = null;
        Runnable badRef = CheckNegEdges::throwsIo;
        if (la == null && p0 == null && p1 == null && p2 == null && amb == null && badRef == null) {}
    }
}
";
    let err = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            ..CompilerOptions::default()
        },
        &[
            ("dp1/Dup.java", dup1),
            ("dp2/Dup.java", dup2),
            ("CheckNegEdges.java", neg_edges),
        ],
    )
    .expect_err("negative check edges expected");
    let rendered = err.to_string();
    assert!(rendered.contains("enclosing instance"));
    assert!(rendered.contains("ambiguous"));
    assert!(rendered.contains("unreported exception"));
}

#[test]
fn parser_generic_ctors_receiver_params_varargs_specificity_and_flow_polish() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };

    // 1. Generic explicit constructor calls (<T>this / <T>super), receiver parameters,
    //    annotated & sealed local classes, record explicit canonical + delegating constructors,
    //    deprecated field unqualified access, static-on-demand constant folding,
    //    switch expression fallthrough lint, labeled while(true) reachability with break in catch/finally,
    //    and varargs overload specificity expansion (select_most_specific expand_params)
    let consts_src = "package cpkg; public class Consts { public static final int BASE_C = 10; }\n";
    let main_src = r#"
import static cpkg.Consts.*;
import java.util.*;

public class Stage5Polish {
    public static final int DERIVED_C = BASE_C + 5;

    static class GenBase {
        <T> GenBase(T x) {}
    }

    static class GenSub extends GenBase {
        <T> GenSub(T x) {
            <T>super(x);
        }
        GenSub() {
            <String>this("hello");
        }
    }

    // Receiver parameters on instance method and inner class constructor
    int recvMethod(Stage5Polish this, int x) {
        return x + 1;
    }
    class InnerRecv {
        InnerRecv(Stage5Polish Stage5Polish.this, int x) {}
    }

    // Record with explicit canonical constructor and delegating constructor
    record ExplicitRec(int x, String s) {
        ExplicitRec(int x, String s) {
            this.x = x;
            this.s = s;
        }
        ExplicitRec(int x) {
            this(x, "");
        }
    }

    // Deprecated field accessed unqualified under deprecation lint
    @Deprecated
    int oldField = 3;

    // Varargs overloads exercising select_most_specific expand_params & fixed-prefix tie-break
    static int va(Object... xs) { return 1; }
    static int va(String... xs) { return 2; }
    static int va2(Object... xs) { return 1; }
    static int va2(String first, Object... rest) { return 2; }

    int runAll(int n) {
        int r = oldField + DERIVED_C + recvMethod(1);
        r += new GenSub().hashCode() + new InnerRecv(2).hashCode();
        r += new ExplicitRec(1).x() + new ExplicitRec(2, "b").x();
        r += va("a", "b") + va2("a", "b", "c");

        // Annotated local class + sealed/non-sealed local lookahead
        @SuppressWarnings("all")
        final class AnnotatedLocal {
            int k() { return 1; }
        }
        r += new AnnotatedLocal().k();

        // Switch expression colon-style fallthrough warning
        int sw = switch (n) {
            case 1:
                r += 1;
            case 2:
                yield r + 2;
            default:
                yield r + 3;
        };

        // Labeled while(true) with statement after it so contains_labeled_break walks catch & finally
        outer1:
        while (true) {
            try {
                if (n == 99) throw new RuntimeException();
            } catch (RuntimeException e) {
                break outer1;
            }
        }
        r += 1;

        outer2:
        while (true) {
            try {
                r += 1;
            } finally {
                break outer2;
            }
        }
        r += sw;

        outer3:
        while (true) {
            switch (n) {
                case 1:
                    break outer3;
                default:
                    break;
            }
        }
        return r + 1;
    }
}
"#;
    let out = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            deprecation: true,
            lint: LintOptions {
                all: true,
                ..LintOptions::default()
            },
            verify_bytecode: true,
            ..CompilerOptions::default()
        },
        &[
            ("cpkg/Consts.java", consts_src),
            ("Stage5Polish.java", main_src),
        ],
    )
    .expect("compile Stage5Polish");
    assert!(out.classes.contains_key("Stage5Polish"));
    assert!(
        out.diagnostics
            .iter()
            .any(|d| d.message.contains("fall-through"))
    );
    assert!(
        out.diagnostics
            .iter()
            .any(|d| d.message.contains("deprecated"))
    );

    // 2. Negative polish: single-segment invalid import, primitive explicit method type arg,
    //    ambiguous type in expression position, inaccessible private/package/protected on-demand nested types
    let dup1 = "package dp1; public class Dup { public static final int V = 1; }\n";
    let dup2 = "package dp2; public class Dup { public static final int V = 2; }\n";
    let vis_outer = "
package vp1;
public class VisOuter {
    private static class Priv {}
    protected static class Prot {}
    static class Pkg {}
    public static class Pub {}
}
";
    let neg_src = "
package vp2;
import NoSuchSingleTop;
import dp1.*;
import dp2.*;
import vp1.VisOuter.*;

public class NegStage5 {
    <T> T id(T x) { return x; }

    void check() {
        int a = Dup.V;
        Object b = this.<int>id(1);
        Priv p1 = null;
        Prot p2 = null;
        Pkg p3 = null;
        Pub p4 = null;
        if (a == 0 && b == null && p1 == null && p2 == null && p3 == null && p4 == null) {}
    }
}
";
    let err = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            ..CompilerOptions::default()
        },
        &[
            ("dp1/Dup.java", dup1),
            ("dp2/Dup.java", dup2),
            ("vp1/VisOuter.java", vis_outer),
            ("vp2/NegStage5.java", neg_src),
        ],
    )
    .expect_err("NegStage5 errors expected");
    let rendered = err.to_string();
    assert!(rendered.contains("NoSuchSingleTop"));
    assert!(rendered.contains("ambiguous"));
    assert!(rendered.contains("required: reference"));

    // 3. Multi-file nested-package `compile_files()` hitting `write_file_with_dir_fallback`
    let dir = tempfile::tempdir().expect("tempdir");
    let src_path = dir.path().join("NestedOut.java");
    std::fs::write(&src_path, "package a.b.c; public class NestedOut {}\n").expect("write");
    let out_dir = dir.path().join("out_not_yet_created");
    let comp = Compiler::new(CompilerOptions {
        java_home: Some(jdk_home.clone()),
        output_dir: Some(out_dir.clone()),
        source_files: vec![src_path],
        ..CompilerOptions::default()
    })
    .expect("comp");
    let _ = comp.compile_files().expect("compile NestedOut");
    assert!(out_dir.join("a/b/c/NestedOut.class").is_file());
}

#[test]
fn all_remaining_sema_diagnostics_module_checks_annotations_and_lints() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };

    // 1. Module directive diagnostics (java.base requires, duplicate requires, cycles, duplicate exports/opens, duplicate module)
    let mod_base = "module java.base { requires java.sql; }\n";
    let mod_a = "open module m.a { requires java.sql; requires java.sql; requires m.b; exports p; exports p; exports p to m.b, m.b; opens p; opens p; opens p to m.b, m.b; }\n";
    let mod_b = "module m.b { requires m.a; }\n";
    let mod_b_dup = "module m.b { requires java.base; }\n";
    let pkg_p = "package p; public class P {}\n";
    let err_mod = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            ..CompilerOptions::default()
        },
        &[
            ("base/module-info.java", mod_base),
            ("a/module-info.java", mod_a),
            ("b1/module-info.java", mod_b),
            ("b2/module-info.java", mod_b_dup),
            ("a/p/P.java", pkg_p),
        ],
    )
    .expect_err("module errors expected");
    let mod_msg = err_mod.to_string();
    assert!(mod_msg.contains("java.base"));
    assert!(mod_msg.contains("duplicate requires"));
    assert!(mod_msg.contains("cyclic dependence"));
    assert!(mod_msg.contains("duplicate exports"));
    assert!(mod_msg.contains("duplicate opens"));
    assert!(mod_msg.contains("duplicate module"));

    // 2. Lint warnings: empty statement after if, redundant cast, division by zero, deprecated field
    let lint_src = "
public class AllLintWarns {
    @Deprecated
    int depField = 1;

    int warnAll(boolean flag, String str) {
        if (flag);
        String same = (String) str;
        int z = 10 / 0;
        return depField + same.length() + z;
    }
}
";
    let out_lint = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            deprecation: true,
            lint: LintOptions {
                all: true,
                ..LintOptions::default()
            },
            ..CompilerOptions::default()
        },
        &[("AllLintWarns.java", lint_src)],
    )
    .expect("compile AllLintWarns");
    let diag_joined: String = out_lint
        .diagnostics
        .iter()
        .map(|d| d.message.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(diag_joined.contains("empty statement"));
    assert!(diag_joined.contains("redundant cast"));
    assert!(diag_joined.contains("division by zero"));
    assert!(diag_joined.contains("deprecated"));

    // 3. Comprehensive negative semantic checks (annotations, labels, switch, lambdas, method refs, assignments, imports, non-generic type args)
    let neg_all = r#"
import module no.such.mod;
import static no.such.pkg.Cls.*;
import java.util.function.*;

@interface ReqAnn {
    int a();
    int b();
}

@String
@ReqAnn(a = 1, a = 2, nope = 3)
@ReqAnn(a = {1, 2})
public class AllSemaErrors {
    String<Integer> badParam;
    final int finalField = 1;

    void voidFn() {}

    int checks(boolean cond, int n, Object obj, int[] arr) {
        blk: {
            if (cond) continue blk;
            if (!cond) continue noSuchLbl;
        }
        dupLbl: {
            dupLbl: {
                if (cond) break dupLbl;
            }
        }
        for (1 + 2; cond; 3 + 4) {}

        int swRet = switch (n) {
            default -> { return 1; }
        };
        yield 1;
        int v = voidFn();

        switch (obj) {
            case null -> {}
            case null -> {}
            case Object any -> {}
            default -> {}
            default -> {}
        }
        switch (n) {
            default -> 1 + 2;
        }

        var badLam = () -> 1;
        Function<String, Integer> badLamP = (Integer x) -> x;
        IntSupplier badLamR = () -> "notInt";
        var badMref = String::length;
        IntFunction<String> badArrRef = int[]::new;

        (1 + 2) = 3;
        String = null;
        java.lang.String = null;
        this.finalField = 2;
        arr.length = 5;
        final int fv = 1;
        fv++;
        (1 + 2)++;
        return swRet + v + (badLam == null && badLamP == null && badLamR == null && badMref == null && badArrRef == null ? 0 : 1);
    }
}
"#;
    let err_all = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            ..CompilerOptions::default()
        },
        &[("AllSemaErrors.java", neg_all)],
    )
    .expect_err("AllSemaErrors expected");
    let msg = err_all.to_string();
    assert!(msg.contains("module not found"));
    assert!(msg.contains("does not take parameters"));
    assert!(msg.contains("undefined label"));
    assert!(msg.contains("not a loop label"));
    assert!(msg.contains("duplicate default"));
    assert!(msg.contains("lambda expression not expected"));
    assert!(msg.contains("method reference not expected"));
    assert!(msg.contains("cannot assign a value to final variable"));
}

#[test]
fn inner_classes_preserve_static_and_visibility_modifiers() {
    use ristretto_classfile::ClassFile;
    use ristretto_classfile::attributes::{Attribute, NestedClassAccessFlags};

    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let src = "
package p;
public record OuterRec(long id) {
    public record Input(String title, boolean completed) {}
    public enum Kind { A, B }
    public interface Api {}
    private static class PrivStatic {}
    protected class ProtInner {}
    public class PubInner {}
}
";
    let compiled = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            ..CompilerOptions::default()
        },
        &[("p/OuterRec.java", src)],
    )
    .expect("compile OuterRec");

    let mut flags_by_class = std::collections::HashMap::new();
    for bytes in compiled.classes.values() {
        let cf = ClassFile::from_bytes(bytes).expect("parse classfile");
        for attr in &cf.attributes {
            if let Attribute::InnerClasses { classes, .. } = attr {
                for ic in classes {
                    if let Ok(name) = cf.constant_pool.try_get_class(ic.class_info_index) {
                        flags_by_class.insert(name.to_string(), ic.access_flags);
                    }
                }
            }
        }
    }

    let input_flags = flags_by_class["p/OuterRec$Input"];
    assert!(input_flags.contains(NestedClassAccessFlags::PUBLIC));
    assert!(input_flags.contains(NestedClassAccessFlags::STATIC));
    assert!(input_flags.contains(NestedClassAccessFlags::FINAL));

    let kind_flags = flags_by_class["p/OuterRec$Kind"];
    assert!(kind_flags.contains(NestedClassAccessFlags::PUBLIC));
    assert!(kind_flags.contains(NestedClassAccessFlags::STATIC));
    assert!(kind_flags.contains(NestedClassAccessFlags::ENUM));

    let api_flags = flags_by_class["p/OuterRec$Api"];
    assert!(api_flags.contains(NestedClassAccessFlags::PUBLIC));
    assert!(api_flags.contains(NestedClassAccessFlags::STATIC));
    assert!(api_flags.contains(NestedClassAccessFlags::INTERFACE));

    let priv_flags = flags_by_class["p/OuterRec$PrivStatic"];
    assert!(priv_flags.contains(NestedClassAccessFlags::PRIVATE));
    assert!(priv_flags.contains(NestedClassAccessFlags::STATIC));

    let prot_flags = flags_by_class["p/OuterRec$ProtInner"];
    assert!(prot_flags.contains(NestedClassAccessFlags::PROTECTED));
    assert!(!prot_flags.contains(NestedClassAccessFlags::STATIC));

    let pub_inner_flags = flags_by_class["p/OuterRec$PubInner"];
    assert!(pub_inner_flags.contains(NestedClassAccessFlags::PUBLIC));
    assert!(!pub_inner_flags.contains(NestedClassAccessFlags::STATIC));
}

#[test]
fn java8_concat_capture_lambda_recheck_and_flow_init_coverage() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };

    // 1. Java 8 compound string concatenation covering every StringBuilder.append overload
    //    plus Java 8 enum switch map helper class generation.
    let java8_src = "
package p8;
public class Java8Concat {
    enum Color { RED, GREEN, BLUE }
    public static String concatAll(boolean z, char c, byte b, short sh, int i, long j, float f, double d, String s, Object o) {
        String r = \"\";
        r += z;
        r += c;
        r += b;
        r += sh;
        r += i;
        r += j;
        r += f;
        r += d;
        r += s;
        r += o;
        Object obj = \"x\";
        obj += s;
        return r + obj;
    }
    public static int switchEnum(Color c) {
        switch (c) {
            case RED: return 1;
            case GREEN: return 2;
            default: return 3;
        }
    }
}
";
    let out8 = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            release: Some(SourceVersion::Java8),
            source_version: SourceVersion::Java8,
            target_version: ristretto_compiler::TargetVersion(SourceVersion::Java8),
            ..CompilerOptions::default()
        },
        &[("p8/Java8Concat.java", java8_src)],
    )
    .expect("compile Java8Concat");
    assert!(out8.classes.contains_key("p8.Java8Concat"));

    // 2. Wildcard capture conversion in generic/varargs calls + lambda-first inference recheck.
    let capture_src = "
import java.util.List;
import java.util.function.Function;
public class CaptureAndLambda {
    static <T> T pick(List<T> a, T b) { return b; }
    @SafeVarargs
    static <T> int countLists(List<T>... lists) { return lists.length; }
    static <T> int applyFirst(Function<T, Integer> fn, List<T> list) {
        return list.isEmpty() ? 0 : fn.apply(list.get(0));
    }
    static void test(List<? super Integer> supInt, List<? extends Number> extNum, List<?> wild, List<String> strs) {
        Object a = pick(supInt, Integer.valueOf(1));
        Object b = pick(wild, null);
        int c = countLists(extNum);
        int d = applyFirst(s -> s.length(), strs);
        if (a == null && b == null && c == 0 && d == 0) {}
    }
}
";
    let _ = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            ..CompilerOptions::default()
        },
        &[("CaptureAndLambda.java", capture_src)],
    )
    .expect("compile CaptureAndLambda");

    // 3. Flow diagnostics: unassigned blank final field in explicit ctor + anonymous class
    //    instance initializer throwing unconditionally and unassigned blank final field.
    let flow_err_src = "
public class FlowFinalErrs {
    final int missingInCtor;
    FlowFinalErrs() {}
    void makeAnons() {
        Object a = new Object() {
            final int uninit;
            {
                throw new RuntimeException();
            }
        };
        Object b = new Object() {
            final int uninit2;
        };
        if (a == null && b == null) {}
    }
}
";
    let err = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            ..CompilerOptions::default()
        },
        &[("FlowFinalErrs.java", flow_err_src)],
    )
    .expect_err("expected flow errors");
    let msg = err.to_string();
    assert!(msg.contains("might not have been initialized"));
    assert!(msg.contains("initializer must be able to complete normally"));
}

#[test]
fn sema_diagnostics_annotations_records_modules_and_imports_coverage() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };

    // 1. Ambiguous type in type position, invalid @interface elements, repeatable+container coexistence,
    //    compact ctor restrictions across all stmt/expr forms, non-canonical record ctor, invalid
    //    record patterns, void switch expr arm, lambda arity & void SAM errors, enum protected ctor,
    //    diamond on non-generic, uninitialized static final, unreachable switch case stmt.
    let dup1 = "package amb1; public class Dup {}\n";
    let dup2 = "package amb2; public class Dup {}\n";
    let errs_src = r#"
import amb1.*;
import amb2.*;
import java.lang.annotation.Repeatable;

@interface BadAnn {
    int withParam(int x);
    int withThrows() throws Exception;
    <T> int withTypeParam();
    Object badReturn();
}

@Repeatable(TagBox.class)
@interface Tag {}
@interface TagBox { Tag[] value(); }

@Tag @Tag @TagBox({})
class BothRepeatableAndContainer {}

record BadRec(int x, int y) {
    BadRec {
        if (x < 0) {
            this.x = 0;
            return;
        } else {
            int tmp = y;
        }
        while (x < -10) {
            int a = 1;
        }
        do {
            int d0 = 0;
        } while (false);
        for (int i = 0; i < 1; i++) {
            synchronized (this) {
                int b = i;
            }
        }
        lbl:
        for (int v : new int[] { 1 }) {
            try {
                switch (v) {
                    case 1 -> {
                        (this.y) = ((1 + 2) > 0 ? -1 : 1);
                    }
                    default -> throw new RuntimeException();
                }
            } catch (RuntimeException e) {
                int c = 0;
            } finally {
                int d = 0;
            }
        }
        switch (x) {
            case 0:
                int e = 0;
                break;
            default:
                break;
        }
    }
    BadRec(String s) {}
}

enum BadEnum {
    A;
    protected BadEnum() {}
}

class MiscErrors {
    static final int UNINIT_STATIC_FINAL;

    void voidFn() {}

    int test(Object o, int k) {
        Dup d = null;
        String s = new String<>("hi");
        if (o instanceof String(int a)) {}
        if (o instanceof BadRec(int onlyOne)) {}
        Runnable r1 = (x) -> {};
        Runnable r2 = () -> 42;
        int swv = switch (k) {
            default -> voidFn();
        };
        switch (k) {
            case 1:
                return 1;
            case 2:
                return 2;
                int dead = 3;
            default:
                return swv + (d == null ? 0 : 1) + s.length() + (r1 == r2 ? 0 : 1);
        }
    }
}
"#;
    let err = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            ..CompilerOptions::default()
        },
        &[
            ("amb1/Dup.java", dup1),
            ("amb2/Dup.java", dup2),
            ("MiscErrors.java", errs_src),
        ],
    )
    .expect_err("expected semantic errors");
    let rendered = err.to_string();
    assert!(rendered.contains("ambiguous"));
    assert!(rendered.contains("annotation type element cannot have parameters"));
    assert!(rendered.contains("annotation type element cannot declare exceptions"));
    assert!(rendered.contains("annotation type element cannot have type parameters"));
    assert!(rendered.contains("repeatable annotation"));
    assert!(rendered.contains("compact constructor must not have return statements"));
    assert!(rendered.contains("constructor is not canonical"));
    assert!(rendered.contains("invalid record pattern"));
    assert!(rendered.contains("void"));
    assert!(rendered.contains("does not take parameters"));
    assert!(rendered.contains("protected not allowed"));
    assert!(rendered.contains("UNINIT_STATIC_FINAL"));
    assert!(rendered.contains("unreachable statement"));

    // 2. Inaccessible imports (inherited private nested, package-private static single & wildcard)
    let p1_base = "package imp1; public class Base { private static class PrivNested {} }\n";
    let p1_sub = "package imp1; public class Sub extends Base {}\n";
    let p1_pkg = "package imp1; class PkgHidden { public static final int X = 1; }\n";
    let p2_bad_imp = "
package imp2;
import imp1.Sub.PrivNested;
import static imp1.PkgHidden.X;
import static imp1.PkgHidden.*;
public class BadImps {}
";
    let imp_err = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            ..CompilerOptions::default()
        },
        &[
            ("imp1/Base.java", p1_base),
            ("imp1/Sub.java", p1_sub),
            ("imp1/PkgHidden.java", p1_pkg),
            ("imp2/BadImps.java", p2_bad_imp),
        ],
    )
    .expect_err("expected inaccessible import errors");
    assert!(imp_err.to_string().contains("not visible"));

    // 3. Module directive errors: self-requires, duplicate provides, valid provider() factory, invalid provider
    let mod_self = "
module m.self {
    requires m.self;
    provides mpkg.Svc with mpkg.GoodFactory, mpkg.BadProv;
    provides mpkg.Svc with mpkg.GoodFactory;
}
";
    let mod_svc = "package mpkg; public interface Svc {}\n";
    let mod_good = "package mpkg; public class GoodFactory { public static Svc provider() { return null; } }\n";
    let mod_bad = "package mpkg; public class BadProv { private BadProv() {} }\n";
    let mod_err = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            ..CompilerOptions::default()
        },
        &[
            ("m.self/module-info.java", mod_self),
            ("m.self/mpkg/Svc.java", mod_svc),
            ("m.self/mpkg/GoodFactory.java", mod_good),
            ("m.self/mpkg/BadProv.java", mod_bad),
        ],
    )
    .expect_err("expected module directive errors");
    let mrendered = mod_err.to_string();
    assert!(mrendered.contains("cyclic dependence"));
    assert!(mrendered.contains("duplicate provides"));
    assert!(mrendered.contains("invalid service provider"));

    // 4. Positive: implicit sealed classes/interfaces in same unit, deprecated field lint warning,
    //    nested annotated sealed/non-sealed classes, local class, nested generics `>>=`/`>>>`.
    let pos_src = r#"
import java.util.List;
import java.util.Map;

sealed class ImplicitSealed {}
final class ImplicitSub extends ImplicitSealed {}
sealed interface ImplicitI {}
final class ImplicitImpl implements ImplicitI {}

public class PosExtras {
    @Deprecated
    static int OLD_FIELD = 7;

    @SuppressWarnings("all")
    static sealed class NestedSealed permits NestedSub {}
    static non-sealed class NestedSub extends NestedSealed {}

    int useAll(Map<String, List<List<Integer>>> nested) {
        @SuppressWarnings("all")
        class LocalHelper {}
        NestedSealed ls = new NestedSub();
        LocalHelper lh = new LocalHelper();
        int shift = 16;
        shift >>= 1;
        return OLD_FIELD + shift + (nested == null ? 0 : nested.size()) + (ls == null ? 0 : 1) + (lh == null ? 0 : 0);
    }
}
"#;
    let out = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            deprecation: true,
            lint: LintOptions {
                all: true,
                ..LintOptions::default()
            },
            verify_bytecode: true,
            ..CompilerOptions::default()
        },
        &[("PosExtras.java", pos_src)],
    )
    .expect("compile PosExtras");
    assert!(out.classes.contains_key("PosExtras"));
    assert!(
        out.diagnostics
            .iter()
            .any(|d| d.message.contains("OLD_FIELD") && d.message.contains("deprecated"))
    );
}

#[test]
fn sema_inference_capture_codegen_and_string_concat_coverage() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };

    // 1. Wildcard capture compatibility, later-poly-arg lambda diagnostic recheck,
    //    intersection casts, Object += String, indy concat >60k chunk flush & \u0001/\u0002 tags,
    //    switch containing assert, all primitive arrays.
    let big_a = "a".repeat(35_000);
    let big_b = "b".repeat(35_000);
    let src = format!(
        r#"
import java.io.Serializable;
import java.util.List;
import java.util.function.Consumer;
import java.util.function.Supplier;

public class CodegenAndInfer {{
    static <T> void capConsume(List<T> a, T b) {{}}
    static <T extends Number> void capBounded(List<T> a, T b) {{}}
    static <T> void refineLater(Consumer<T> first, Supplier<T> second) {{}}

    static void checkInference(
        List<?> wild,
        List<? super Integer> supInt,
        List<? extends Integer> extInt
    ) {{
        capConsume(wild, null);
        capConsume(supInt, Integer.valueOf(1));
        capBounded(extInt, null);
        refineLater(s -> {{ int n = s.length(); if (n < 0) throw new RuntimeException(); }}, () -> "hello");
        Object inter = (Serializable & Comparable<String>) "hi";
        Runnable r = (Runnable & Serializable) () -> {{}};
        try {{
            if (inter == null) throw new IllegalArgumentException();
            if (r == null) throw new IllegalStateException();
        }} catch (IllegalArgumentException | IllegalStateException e) {{
            Object o = new Object();
            o += "suffix";
            if (o == null) throw e;
        }}
    }}

    static String bigConcat(int x) {{
        String s1 = "{big_a}" + x + "{big_b}" + x;
        String s2 = "\u0001tag\u0002" + x + "\u0001more\u0002";
        return s1 + s2;
    }}

    static int primArrays() {{
        boolean[] ba = new boolean[1];
        byte[] bya = new byte[1];
        char[] ca = new char[1];
        short[] sa = new short[1];
        int[] ia = new int[1];
        long[] la = new long[1];
        float[] fa = new float[1];
        double[] da = new double[1];
        return ba.length + bya.length + ca.length + sa.length + ia.length + la.length + fa.length + da.length;
    }}
}}

class SwitchAssertOnly {{
    static int check(int k) {{
        switch (k) {{
            case 1 -> {{ assert k > 0; }}
            case 2 -> throw new RuntimeException();
            default -> {{}}
        }}
        switch (k) {{
            case 3:
                assert k == 3;
                break;
            default:
                break;
        }}
        return switch (k) {{
            case 1 -> 10;
            default -> 20;
        }};
    }}
}}
"#
    );
    let out = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            verify_bytecode: true,
            ..CompilerOptions::default()
        },
        &[("CodegenAndInfer.java", &src)],
    )
    .expect("compile CodegenAndInfer");
    assert!(out.classes.contains_key("CodegenAndInfer"));
    assert!(out.classes.contains_key("SwitchAssertOnly"));

    // 2. Module --add-exports override between two source modules (hits sema/env.rs export_override)
    let prov_mod = "module m.prov { exports pubpkg; }\n";
    let prov_pub = "package pubpkg; public class Pub {}\n";
    let prov_hid = "package hidpkg; public class Hidden { public static int v() { return 42; } }\n";
    let cons_mod = "module m.cons { requires m.prov; }\n";
    let cons_use = "package conspkg; import hidpkg.Hidden; public class UseHidden { public static int f() { return Hidden.v(); } }\n";
    let mod_compiler = Compiler::new(CompilerOptions {
        java_home: Some(jdk_home.clone()),
        add_exports: vec![ristretto_compiler::options::AddExport {
            source_module: "m.prov".to_string(),
            package: "hidpkg".to_string(),
            target_module: "m.cons".to_string(),
        }],
        verify_bytecode: true,
        ..CompilerOptions::default()
    })
    .expect("compiler with --add-exports");
    let mod_out = mod_compiler
        .compile_sources(&[
            SourceUnit::new("m.prov/module-info.java", prov_mod),
            SourceUnit::new("m.prov/pubpkg/Pub.java", prov_pub),
            SourceUnit::new("m.prov/hidpkg/Hidden.java", prov_hid),
            SourceUnit::new("m.cons/module-info.java", cons_mod),
            SourceUnit::new("m.cons/conspkg/UseHidden.java", cons_use),
        ])
        .expect("compile with --add-exports");
    assert!(mod_out.classes.contains_key("conspkg.UseHidden"));
}

#[test]
fn java8_private_access_bridges_and_scanner_crlf_coverage() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };

    // 1. Java 8 target (no NestMates) exercising private_access.rs synthetic accessors
    //    across nested classes in class, interface, and enum + constant bodies.
    let priv_src = r#"
public class PrivOuter {
    private int pi = 1;
    private long pl = 2L;
    private float pf = 3.0f;
    private double pd = 4.0;
    private String ps = "a";
    private static int si = 10;

    private PrivOuter(int x) {
        this.pi = x;
    }

    private int manyArgs(int a, int b, int c, long d, float e, double f) {
        return a + b + c + (int) d + (int) e + (int) f + pi;
    }

    public static class Nested {
        public int touch() {
            PrivOuter o = new PrivOuter(5);
            o.pi += 2;
            o.pi++;
            o.pl += 3L;
            o.pf += 1.5f;
            o.pd += 2.5;
            o.ps = o.ps + "b";
            si += 1;
            return o.manyArgs(1, 2, 3, 4L, 5.0f, 6.0) + o.pi + (int) o.pl + (int) o.pf + (int) o.pd + o.ps.length() + si;
        }
    }

    interface NestedIface {
        class Impl {
            int ping() { return si; }
        }
    }

    enum NestedEnum {
        ONE {
            int val() { return si; }
        };
        private int ev = 9;
        abstract int val();
        static class Helper {
            int read(NestedEnum e) { return e.ev; }
        }
    }
}
"#;
    let out8 = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            release: Some(SourceVersion::Java8),
            source_version: SourceVersion::Java8,
            target_version: ristretto_compiler::TargetVersion(SourceVersion::Java8),
            verify_bytecode: true,
            ..CompilerOptions::default()
        },
        &[("PrivOuter.java", priv_src)],
    )
    .expect("compile Java 8 PrivOuter");
    assert!(out8.classes.contains_key("PrivOuter"));
    assert!(out8.classes.contains_key("PrivOuter$Nested"));

    // 2. CRLF text blocks with line continuation, float exponents, and decode_string_literal
    let crlf_src = "public class CrlfText {\r\n    String tb = \"\"\"\r\n        hello\\\r\n        world\\s\r\n        \"\"\";\r\n    float f1 = 1.5e+2f;\r\n    double d1 = 2.5e-2;\r\n    float hf = 0x1.0p2f;\r\n}\r\n";
    let out25 = compile_with_opts(
        CompilerOptions {
            java_home: Some(jdk_home.clone()),
            verify_bytecode: true,
            ..CompilerOptions::default()
        },
        &[("CrlfText.java", crlf_src)],
    )
    .expect("compile CrlfText");
    assert!(out25.classes.contains_key("CrlfText"));
    assert_eq!(
        lexer::decode_string_literal("\"hi\\n\"", SourceVersion::Java25).expect("decode"),
        "hi\n"
    );
}

#[test]
fn driver_verbose_parser_recovery_and_scanner_edge_cases() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };

    // 1. Driver verbose mode (both compile_sources and compile_files) + nested output dir creation.
    let dir = tempfile::tempdir().expect("tempdir");
    let src_path = dir.path().join("VerboseDemo.java");
    std::fs::write(
        &src_path,
        "\u{FEFF}public class VerboseDemo {\n    double d = .5;\n    double e = .25e2;\n    public static int value() { return 1; }\n}\n\x1A",
    )
    .expect("write VerboseDemo.java");
    let nested_out = dir.path().join("deep/nested/out");
    let verbose_opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_files: vec![src_path],
        output_dir: Some(nested_out.clone()),
        verbose: true,
        proc_mode: ristretto_compiler::ProcMode::None,
        ..CompilerOptions::default()
    };
    let compiler = Compiler::new(verbose_opts).expect("verbose compiler");
    let out = compiler.compile_files().expect("compile_files verbose");
    assert!(out.rendered_diagnostics.contains("[parsing "));
    assert!(out.rendered_diagnostics.contains("[loading "));
    assert!(
        out.rendered_diagnostics
            .contains("[wrote VerboseDemo.class]")
    );
    assert!(nested_out.join("VerboseDemo.class").is_file());

    // `compile_files_fast_exit` verbose path returns rendered diagnostics.
    let verbose_report = compiler
        .compile_files_fast_exit()
        .expect("compile_files_fast_exit verbose");
    assert!(verbose_report.contains("[wrote VerboseDemo.class]"));

    // 2. Parser declarations, virtual `>>=` token splitting, annotated compact source files, and recovery.
    let bad_sources = [
        ("OpenErr.java", "open class OpenErr {}\n"),
        ("BadRecord.java", "record BadRecord(int x int y) {}\n"),
        ("VoidArr.java", "class VoidArr { void m()[] {} }\n"),
        ("BadParamList.java", "class BadParamList { void m {} }\n"),
        (
            "UnclosedBracket.java",
            "class UnclosedBracket { int[] a = new int[1; }\n",
        ),
        (
            "UnclosedGeneric.java",
            "class UnclosedGeneric { java.util.List<String x; }\n",
        ),
        (
            "CompactAnnotated.java",
            "@Deprecated\n@SuppressWarnings(\"all\")\nvoid main() { int x = 1; }\n@Deprecated sealed class Inner permits Sub {}\nfinal class Sub extends Inner {}\n;;;\n",
        ),
        ("CompactWithErr.java", "void main() {}\n123;\n"),
        (
            "ReceiverAnn.java",
            "@interface RAnn {}\nclass ReceiverAnn { void m(@RAnn ReceiverAnn this) {} }\n",
        ),
        (
            "SplitShiftEq.java",
            "import java.util.*;\nclass SplitShiftEq { List<List<String>>=null; }\n",
        ),
    ];
    for (name, src) in bad_sources {
        let _ = compile_with_opts(
            CompilerOptions {
                java_home: Some(jdk_home.clone()),
                error_format: ristretto_compiler::ErrorFormat::Annotated,
                color_mode: ristretto_compiler::ColorMode::Never,
                ..CompilerOptions::default()
            },
            &[(name, src)],
        );
    }
}

#[test]
fn sourcepath_large_batch_parallel_candidate_scan() {
    use std::io::Write;
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let sp0 = root.join("sp0");
    let sp1 = root.join("sp1");
    let sp2 = root.join("sp2");
    std::fs::create_dir_all(sp0.join("p/snippet-files")).expect("sp0");
    std::fs::create_dir_all(sp1.join("p")).expect("sp1");
    std::fs::create_dir_all(&sp2).expect("sp2");
    std::fs::write(sp0.join("p/package-info.java"), "package p;\n").expect("pkg-info");
    std::fs::write(sp0.join("module-info.java"), "module demo {}\n").expect("mod-info");
    std::fs::write(sp0.join("p/snippet-files/Skip.java"), "class Skip {}\n").expect("skip");
    std::fs::write(
        sp1.join("p/ExtraDep.java"),
        "package p; public class ExtraDep { public static int v() { return 7; } }\n",
    )
    .expect("ExtraDep");
    std::fs::write(sp2.join("RootOnly.java"), "public class RootOnly {}\n").expect("RootOnly");

    let zip_path = root.join("src_archive.zip");
    {
        let f = std::fs::File::create(&zip_path).expect("zip");
        let mut zw = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default();
        zw.start_file("zippkg/FromZip.java", opts).expect("start");
        zw.write_all(b"package zippkg; public class FromZip {}\n")
            .expect("write");
        zw.finish().expect("finish");
    }

    let mut source_files = Vec::with_capacity(260);
    let src_dir = root.join("src");
    std::fs::create_dir_all(src_dir.join("p")).expect("src/p");
    for i in 0..260 {
        let p = src_dir.join(format!("p/Batch{i}.java"));
        let body = if i == 0 {
            "package p;\npublic class Batch0 { int x = ExtraDep.v(); }\n".to_string()
        } else {
            format!("package p;\npublic class Batch{i} {{}}\n")
        };
        std::fs::write(&p, body).expect("write batch file");
        source_files.push(p);
    }

    let out_dir = root.join("out");
    let opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_files,
        source_path: vec![src_dir, sp0, sp1, sp2, zip_path],
        source_path_specified: true,
        output_dir: Some(out_dir.clone()),
        ..CompilerOptions::default()
    };
    let out = Compiler::new(opts)
        .expect("compiler")
        .compile_files()
        .expect("compile large batch");
    assert_eq!(out.diagnostics, []);
    assert!(out_dir.join("p/Batch0.class").is_file());
    assert!(out_dir.join("p/ExtraDep.class").is_file());
}

#[test]
fn generic_superinterface_cast_and_expr_pattern_matching_coverage() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        enable_preview: true,
        source_version: SourceVersion::Java25,
        target_version: ristretto_compiler::TargetVersion(SourceVersion::Java25),
        ..CompilerOptions::default()
    };

    // 1. JLS §5.5.1 provably-distinct shared generic superinterface cast + non-distinct cast.
    let cast_err = compile_with_opts(
        opts.clone(),
        &[(
            "CastCheck.java",
            "
            interface A<T> {}
            interface B<T> extends A<T> {}
            interface C<T> extends A<T> {}
            interface Plain {}
            class CastCheck {
                C<Integer> bad(B<String> b) { return (C<Integer>) b; }
                C<String> ok(B<String> b) { return (C<String>) b; }
                Plain plain(Object o) { return (Plain) o; }
            }
            ",
        )],
    );
    assert!(cast_err.is_err());

    // 2. Pattern matching on `this`, method-call expressions, unnamed patterns, records, and primitives.
    let pat_ok = compile_with_opts(
        opts,
        &[(
            "ExprPatterns.java",
            r#"
            record Box(int v) {}
            class Base {
                Object obj() { return "hi"; }
                int run() {
                    int total = 0;
                    if (this instanceof Sub s) { total += s.tag(); }
                    if (obj() instanceof String s) { total += s.length(); }
                    if (obj() instanceof String _) { total += 1; }
                    if (obj() instanceof Object o) { total += o.hashCode() & 1; }
                    if (obj() instanceof Box(int v)) { total += v; }
                    if (obj() instanceof Box(var v)) { total += v; }
                    if (obj() instanceof Box(_)) { total += 2; }
                    return total;
                }
            }
            class Sub extends Base { int tag() { return 3; } }
            "#,
        )],
    )
    .expect("pat_ok");
    assert_eq!(pat_ok.diagnostics, []);
    assert!(pat_ok.classes.contains_key("Base"));
}
