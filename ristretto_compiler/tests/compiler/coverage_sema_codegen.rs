//! Targeted semantic analysis, AST lowering, lexer/parser, classfile reader, and bytecode
//! emission coverage tests exercising Java 1.4–25 language constructs and edge cases.

use crate::harness::{make_compiler, openjdk_25_home, shared_classpath};
use ristretto_compiler::classpath::BinaryClassInfo;
use ristretto_compiler::{
    ColorMode, Compiler, CompilerOptions, ErrorFormat, SourceUnit, SourceVersion, TargetVersion,
};
use std::fmt::Write as _;

fn compile_ok_verified(
    sources: &[(&str, &str)],
    version: SourceVersion,
) -> Option<std::collections::BTreeMap<String, Vec<u8>>> {
    let cp = shared_classpath()?;
    let jdk_home = openjdk_25_home()?;
    let opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_version: version,
        target_version: TargetVersion(version),
        verify_bytecode: true,
        parameters: true,
        debug_info: ristretto_compiler::DebugInfo::all(),
        ..CompilerOptions::default()
    };
    let compiler = Compiler::with_classpath(opts, cp);
    let units: Vec<SourceUnit> = sources
        .iter()
        .map(|(p, s)| SourceUnit::new(*p, *s))
        .collect();
    match compiler.compile_sources(&units) {
        Ok(out) => Some(out.classes),
        Err(e) => panic!("expected verified compilation to succeed, got:\n{e}"),
    }
}

#[test]
fn local_and_nested_types_inside_local_and_anon_classes() {
    let src = r#"
import java.util.*;

public class LocalAndNested {
    static class Outer {
        class Inner {
            int val() { return 1; }
        }
    }

    public int runAll(int captured) {
        // Local class containing nested class, interface, enum, record, and annotation
        class LocalBox<T> {
            class NestedCls<U> extends ArrayList<U> implements Runnable {
                @Override
                public void run() {}
            }
            interface NestedIface<V> extends Comparable<V> {}
            enum NestedEnum { A, B }
            record NestedRec<W>(W item) implements Runnable {
                @Override
                public void run() {}
            }
            @interface NestedAnn {
                String value() default "x";
            }
            int x;
            LocalBox(int x) { this.x = x + captured; }
            int get() { return x; }
        }

        // Local interface, local enum, local record, and local annotation directly in method body
        interface LocalIface<E> extends java.io.Serializable {
            E produce();
        }
        enum LocalEnum {
            ONE, TWO;
            int label() { return ordinal() + 1; }
        }
        record LocalRec(int k, String... tags) {
            int count() { return k + tags.length; }
        }
        @interface LocalAnn {
            int id() default 0;
        }
        @SuppressWarnings("all")
        class AnnotatedLocal {
            int v() { return 5; }
        }

        // Anonymous diamond class (generates erased bridge method!)
        Comparator<String> cmp = new Comparator<>() {
            @Override
            public int compare(String a, String b) {
                return a.compareTo(b);
            }
        };

        // Qualified anonymous class (`outer.new Inner() { ... }`)
        Outer outer = new Outer();
        Outer.Inner qAnon = outer.new Inner() {
            @Override
            int val() { return 99 + captured; }
        };

        // Anonymous class with nested member types
        Runnable r = new Runnable() {
            class AnonNested {}
            @Override
            public void run() {
                Object o = new AnonNested();
                if (o == null) throw new RuntimeException();
            }
        };
        r.run();

        LocalIface<String> li = () -> "p";
        LocalEnum[] vals = LocalEnum.values();
        LocalEnum e1 = LocalEnum.valueOf("ONE");
        LocalRec lr = new LocalRec(2, new String[]{"a", "b"});

        return new LocalBox<String>(1).get()
            + cmp.compare("a", "b")
            + qAnon.val()
            + li.produce().length()
            + vals.length
            + e1.label()
            + lr.count()
            + new AnnotatedLocal().v();
    }
}
"#;
    let Some(classes) = compile_ok_verified(&[("LocalAndNested.java", src)], SourceVersion::Java25)
    else {
        return;
    };
    assert!(classes.contains_key("LocalAndNested"));
}

#[test]
fn lambdas_overloads_method_refs_capture_and_switches() {
    let src = r#"
import java.util.*;
import java.util.function.*;

public class LambdaOverloadSwitch {
    interface VarFmt {
        String apply(String fmt, Object... args);
    }

    static <T> T identity(T x) { return x; }
    static <T> T firstOf(List<T> list) { return list.get(0); }
    static String formatVar(String fmt, Object... args) { return fmt + args.length; }
    static String submit(Runnable r) { r.run(); return "void"; }
    static <T> T submit(Supplier<T> s) { return s.get(); }
    static <S> S pairRefine(Function<S, Integer> fn, S item) {
        int _ = fn.apply(item);
        return item;
    }

    class InnerCtor {
        int v = 3;
    }

    void doNothing() {}

    public int testAll(int cap, Object any, List<? extends Number> wildNums) {
        // Void vs value lambda overload disambiguation (expr & block forms)
        String s1 = submit(() -> doNothing());
        int v1 = submit(() -> 42);
        int v2 = submit(() -> {
            try {
                switch (cap) {
                    case 1 -> { return 10; }
                    default -> { return 20; }
                }
            } catch (RuntimeException ex) {
                return 30;
            } finally {
                doNothing();
            }
        });
        int v3 = submit(() -> {
            switch (cap) {
                case 1: return 1;
                default: return 2;
            }
        });

        // Generic method ref, varargs method ref, raw generic constructor ref, inner constructor ref
        Function<String, String> idRef = LambdaOverloadSwitch::identity;
        VarFmt varRef = LambdaOverloadSwitch::formatVar;
        Supplier<ArrayList<String>> ctorRef = ArrayList::new;
        Supplier<InnerCtor> innerRef = InnerCtor::new;

        // Capture conversion on wildcard list
        Number n = firstOf(wildNums);

        // Two-arg poly refinement where arg 0 lambda depends on arg 1 type
        String refined = pairRefine(s -> s.length(), "hello");

        // Lambda capturing `cap` inside switch expr/stmt, try/catch/finally, local class ctor, nested class
        IntSupplier deepCap = () -> {
            class CapLocal {
                int k;
                CapLocal(int p) { this.k = p + cap; }
                class DeepNested { int m() { return cap; } }
            }
            int acc = new CapLocal(1).k + new CapLocal(1).new DeepNested().m();
            int sw1 = switch (any) {
                case String st when st.length() > cap -> st.length() + cap;
                case Integer iv -> { yield iv + cap; }
                case null -> throw new NullPointerException("null" + cap);
                default -> cap;
            };
            int sw2 = switch (cap) {
                case 1:
                    yield cap + 1;
                default:
                    yield cap + 2;
            };
            Supplier<InnerCtor> innerInLambda = InnerCtor::new;
            return acc + sw1 + sw2 + innerInLambda.get().v;
        };

        // Value-context pattern instanceof (not inside `if`)
        boolean isStr = any instanceof String patStr && patStr.length() > 0;
        boolean isPatVal = any instanceof String ps;

        // Labeled non-loop block + labeled breaks from nested if/while/synchronized/try/catch/finally/switch
        int out = 0;
        lblBlock: {
            if (cap == 99) {
                out = 1;
                break lblBlock;
            }
            out = 2;
        }
        outer1:
        while (true) {
            try {
                synchronized (this) {
                    if (cap > 0) {
                        break outer1;
                    } else {
                        break outer1;
                    }
                }
            } catch (RuntimeException ex) {
                break outer1;
            } finally {
                out += 1;
            }
        }
        outer2:
        while (true) {
            switch (cap) {
                case 1 -> { break outer2; }
                default -> { break outer2; }
            }
        }
        outer3:
        while (true) {
            switch (cap) {
                case 1:
                    break outer3;
                default:
                    break outer3;
            }
        }
        outer4:
        for (int i = 0; i < 3; i++) {
            for (int j = 0; j < 3; j++) {
                if (j == 1) continue outer4;
            }
        }
        int fi = 0;
        outer5:
        for (fi = 0; fi < 2; fi++) {
            if (fi == 1) break outer5;
        }

        return s1.length() + v1 + v2 + v3 + idRef.apply("a").length()
            + varRef.apply("f", 1, 2).length()
            + ctorRef.get().size() + innerRef.get().v
            + (n == null ? 0 : n.intValue()) + refined.length()
            + deepCap.getAsInt() + (isStr ? 1 : 0) + (isPatVal ? 1 : 0) + out + fi;
    }
}
"#;
    let Some(classes) =
        compile_ok_verified(&[("LambdaOverloadSwitch.java", src)], SourceVersion::Java25)
    else {
        return;
    };
    assert!(classes.contains_key("LambdaOverloadSwitch"));
}

#[test]
fn enum_varargs_static_on_demand_package_info_module_info_and_binary_record() {
    let consts_src = r#"
package mypkg;
public class Consts {
    public static final int MAGIC = 777;
    public static final String GREETING = "hello";
}
"#;
    let pkg_info = "
@Deprecated
package mypkg;
";
    let user_src = r#"
package mypkg;
import static mypkg.Consts.*;

public enum VarEnum {
    ALPHA("a", "b"),
    BETA();

    final String[] tags;
    VarEnum(String... tags) {
        this.tags = tags;
    }

    public static int useImported() {
        return MAGIC + GREETING.length() + ALPHA.tags.length + BETA.tags.length;
    }
}
"#;
    let rec_src = "
package mypkg;
import java.util.List;
public record GenericRec<T>(T first, List<T> items) {}
";
    let mod_src = "
module mypkg.app {
    requires java.base;
    exports mypkg to other.mod;
    opens mypkg to other.mod;
    uses java.lang.Runnable;
    provides java.lang.Runnable with mypkg.Impl;
}
";
    let impl_src = "
package mypkg;
public class Impl implements Runnable {
    @Override
    public void run() {}
}
";
    let Some(classes) = compile_ok_verified(
        &[
            ("mypkg/package-info.java", pkg_info),
            ("mypkg/Consts.java", consts_src),
            ("mypkg/VarEnum.java", user_src),
            ("mypkg/GenericRec.java", rec_src),
            ("mypkg/Impl.java", impl_src),
            ("module-info.java", mod_src),
        ],
        SourceVersion::Java25,
    ) else {
        return;
    };
    assert!(classes.contains_key("mypkg.VarEnum"));
    assert!(classes.contains_key("module-info"));

    // Exercise `BinaryClassInfo::parse` on a real generic Record `.class` file (hits Record + Signature attribute parsing!)
    let rec_bytes = classes.get("mypkg.GenericRec").expect("GenericRec bytes");
    let info = BinaryClassInfo::parse(rec_bytes, Some("mypkg.app".to_string()))
        .expect("parse binary GenericRec");
    assert_eq!(info.record_components.len(), 2);
    assert!(info.record_components[0].signature.is_some());
    assert!(info.record_components[1].signature.is_some());

    // Exercise `BinaryClassInfo::parse` on `module-info.class` (hits `opens`, `uses`, `provides` parsing!)
    let mod_bytes = classes.get("module-info").expect("module-info bytes");
    let mod_info = BinaryClassInfo::parse(mod_bytes, None).expect("parse module-info");
    let module = mod_info.module.expect("module attr");
    assert!(!module.opens.is_empty());
    assert_ne!(module.uses, [] as [String; 0]);
    assert_ne!(module.provides, [] as [(String, Vec<String>); 0]);

    // Exercise annotation element value parsing (`c` class, `@` nested annotation, `[` array, `e` enum)
    let ann_src = "
import java.lang.annotation.*;
@Retention(RetentionPolicy.RUNTIME)
@interface SubAnn { int k() default 1; }
@Retention(RetentionPolicy.RUNTIME)
@interface RichAnn {
    Class<?> cls();
    SubAnn nested();
    int[] arr();
    RetentionPolicy pol();
}
@RichAnn(cls = String.class, nested = @SubAnn(k = 7), arr = {1, 2}, pol = RetentionPolicy.RUNTIME)
public class AnnotatedHost {}
";
    let Some(ann_classes) =
        compile_ok_verified(&[("AnnotatedHost.java", ann_src)], SourceVersion::Java25)
    else {
        return;
    };
    let host_bytes = ann_classes.get("AnnotatedHost").expect("AnnotatedHost");
    let host_info = BinaryClassInfo::parse(host_bytes, None).expect("parse AnnotatedHost");
    assert_ne!(
        host_info.annotations,
        [] as [ristretto_compiler::classpath::BinaryAnnotation; 0]
    );
}

#[test]
fn generic_ctor_qualified_super_diamond_class_and_local_wildcards() {
    let src = "
import java.util.*;

public class AdvancedGenericsAndLocals {
    static class ParamOuter<T> {
        class Inner {
            T get() { return null; }
        }
    }

    static class SubInner extends ParamOuter<String>.Inner {
        SubInner(ParamOuter<String> outer) {
            outer.super();
        }
    }

    // Generic constructor containing a local class
    <E extends Number> AdvancedGenericsAndLocals(E seed) {
        class CtorLocal extends ArrayList<E> implements Runnable {
            @Override
            public void run() {}
        }
        record CtorRec(int v) implements Runnable {
            @Override
            public void run() {}
        }
        new CtorLocal().run();
        new CtorRec(seed.intValue()).run();
    }

    ParamOuter<String>.Inner outerInnerField;

    public int checkAll(Object any) {
        class Loc<X> { X v; }
        List<?> l1 = null;
        List<? extends Loc<String>> l2 = null;
        List<? super Loc<String>> l3 = null;
        Loc<?> l4 = null;

        // Diamond anonymous class extending a generic CLASS (ArrayList)
        ArrayList<String> anonList = new ArrayList<>() {
            @Override
            public int size() { return super.size() + 1; }
        };

        // Guarded switch statement (exercises `enter::scan_stmt` arm.guard + `check_switch`)
        int res = 0;
        switch (any) {
            case String s when s.length() > 1 -> res = s.length();
            default -> res = 0;
        }
        return anonList.size() + res
            + (l1 == null ? 0 : 1) + (l2 == null ? 0 : 1)
            + (l3 == null ? 0 : 1) + (l4 == null ? 0 : 1)
            + (outerInnerField == null ? 0 : 1);
    }
}
";
    let Some(classes) = compile_ok_verified(
        &[("AdvancedGenericsAndLocals.java", src)],
        SourceVersion::Java25,
    ) else {
        return;
    };
    assert!(classes.contains_key("AdvancedGenericsAndLocals"));
    assert!(classes.contains_key("AdvancedGenericsAndLocals$SubInner"));

    // Error-recovery coverage: lambda without functional target (expr & block) + unresolved local generic type
    let Some(compiler) = make_compiler(
        SourceVersion::Java25,
        None,
        ErrorFormat::Classic,
        ColorMode::Never,
    ) else {
        return;
    };
    let bad = "
class BadLambdaTarget {
    void m() {
        class Loc {}
        Object a = () -> 1;
        Object b = () -> { int x = 1; };
        NoSuchGeneric<Loc> c = null;
    }
}
";
    assert!(
        compiler
            .compile_sources(&[SourceUnit::new("BadLambdaTarget.java", bad)])
            .is_err()
    );
}

#[test]
fn assert_messages_compound_concat_try_expr_casting_and_qualified_super_ref() {
    let src = r#"
import java.util.*;
import java.util.function.*;

public class EmitBodyAndCheckEdges {
    interface VarStr {
        String call(String... xs);
    }

    static class Parent {
        String tag() { return "parent"; }
    }

    static class Child extends Parent {
        class Inner {
            String callOuterSuper() {
                Supplier<String> sup = Child.super::tag;
                return sup.get();
            }
        }
    }

    static String fmtVar(String fmt, Object... args) {
        return fmt + args.length;
    }

    public int runEdges(
        int cap,
        boolean z,
        char c,
        byte b,
        short s,
        int i,
        long j,
        float f,
        double d,
        Object o,
        AutoCloseable existingRes
    ) throws Exception {
        // Assert with every primitive and object message descriptor
        assert z : z;
        assert z : c;
        assert z : b;
        assert z : s;
        assert z : i;
        assert z : j;
        assert z : f;
        assert z : d;
        assert z : o;

        // Compound `+=` String concatenation for every primitive & object type
        String acc = "";
        acc += z;
        acc += c;
        acc += b;
        acc += s;
        acc += i;
        acc += j;
        acc += f;
        acc += d;
        acc += "str";
        acc += o;

        // Java 9 try-with-resources using existing effectively-final expression
        try (existingRes) {
            acc += "res";
        }

        // Labeled do-while and labeled switch (exercises `emit_labeled_loop` `other` branch)
        lblDo:
        do {
            if (cap == 0) break lblDo;
            break lblDo;
        } while (true);

        lblSw:
        switch (cap) {
            case 1 -> { break lblSw; }
            default -> {}
        }

        // Narrowing reference + unboxing cast & boxed widening
        int unboxedI = (int) o;
        long unboxedL = (long) o;
        double unboxedD = (double) o;
        boolean unboxedZ = (boolean) o;
        Integer boxedInt = 5;
        long widenedFromBox = boxedInt;
        double widenedDouble = boxedInt;

        // Interface method reference (both bound & unbound)
        CharSequence cs = acc;
        IntSupplier boundIface = cs::length;
        Function<CharSequence, Integer> unboundIface = CharSequence::length;

        // Varargs method ref with 0 and 2 trailing args + lambda with varargs param
        Function<String, String> vref0 = EmitBodyAndCheckEdges::fmtVar;
        BiFunction<String, Integer, String> vref1 = EmitBodyAndCheckEdges::fmtVar;
        VarStr vlam = (String... xs) -> "" + xs.length;

        // Cast of poly switch expression
        Supplier<String> polySw = (Supplier<String>) switch (cap) {
            case 1 -> () -> "one";
            default -> () -> "other";
        };

        // Local class with `this(...)` delegating ctor capturing outer local
        class DelegatingLocal {
            final int val;
            DelegatingLocal() {
                this(10);
            }
            DelegatingLocal(int delta) {
                this.val = delta + cap;
            }
        }

        // Lambda capturing `cap` inside assert message
        Runnable assertLam = () -> {
            assert cap >= 0 : cap;
        };
        assertLam.run();

        Child.Inner ci = new Child().new Inner();

        return acc.length()
            + unboxedI
            + (int) unboxedL
            + (int) unboxedD
            + (unboxedZ ? 1 : 0)
            + (int) widenedFromBox
            + (int) widenedDouble
            + boundIface.getAsInt()
            + unboundIface.apply(cs)
            + vref0.apply("a").length()
            + vref1.apply("a", 1).length()
            + vlam.call("x", "y").length()
            + polySw.get().length()
            + new DelegatingLocal().val
            + ci.callOuterSuper().length();
    }
}
"#;
    let Some(classes) = compile_ok_verified(
        &[("EmitBodyAndCheckEdges.java", src)],
        SourceVersion::Java25,
    ) else {
        return;
    };
    assert!(classes.contains_key("EmitBodyAndCheckEdges"));
}

#[test]
fn binary_record_classpath_nested_generics_c_arrays_annotated_module_and_ast_helpers() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    // 1. Compile a generic Record to disk, then compile a second unit importing it as a binary class
    //    (exercises `sema/env.rs` binary record component loading L665-677!)
    let dir = tempfile::tempdir().expect("tempdir");
    let rec_out = dir.path().join("rec_classes");
    let rec_src = dir.path().join("BinRec.java");
    std::fs::write(
        &rec_src,
        "package binpkg; public record BinRec<T>(T value, int count) {}",
    )
    .expect("write BinRec");
    let rec_opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        output_dir: Some(rec_out.clone()),
        source_files: vec![rec_src],
        ..CompilerOptions::default()
    };
    let _ = Compiler::new(rec_opts)
        .expect("compiler")
        .compile_files()
        .expect("compile BinRec");

    let user_src = r#"
import binpkg.BinRec;
import java.util.*;

public class UseBinRec {
    // Nested `>>>` and `>>` generic closings (exercises parser `pending_gt` splitting!)
    List<List<List<String>>> triple = null;
    Map<String, List<List<Integer>>> doubleGt = null;

    // C-style array declarators on method return and enhanced-for
    int cStyleReturn(int arr[])[] {
        return arr;
    }

    public int run(BinRec<String> br, int[][] mat) {
        @SuppressWarnings(value = "unchecked")
        class AnnLocal {
            int k() { return 1; }
        }
        int sum = 0;
        for (int row[] : mat) {
            sum += row.length;
        }
        for (var row : mat) {
            sum += row.length;
        }
        if (br instanceof BinRec(String v, int c)) {
            sum += v.length() + c;
        }
        return sum + new AnnLocal().k()
            + (triple == null ? 0 : 1)
            + (doubleGt == null ? 0 : 1)
            + cStyleReturn(new int[0]).length;
    }
}
"#;
    let user_opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        class_path: vec![rec_out],
        verify_bytecode: true,
        ..CompilerOptions::default()
    };
    let user_comp = Compiler::new(user_opts).expect("user compiler");
    let out = user_comp
        .compile_sources(&[SourceUnit::new("UseBinRec.java", user_src)])
        .expect("compile UseBinRec");
    assert!(out.classes.contains_key("UseBinRec"));

    // Annotated module-info (`@Deprecated module ...`) exercises `parser/engine.rs` leading annotations
    let mod_out = user_comp
        .compile_sources(&[SourceUnit::new(
            "module-info.java",
            "@Deprecated module ann.mod { requires java.base; }",
        )])
        .expect("annotated module");
    assert!(mod_out.classes.contains_key("module-info"));

    // Exercise `TypeDecl::modifiers()` and `SymbolTable` ID/class queries directly
    let mut bag = ristretto_compiler::DiagnosticBag::new();
    let sample = "public class A { private int p; protected int q; } interface B {} enum C { X } @interface D {} record E(int x) {}";
    let fid = ristretto_compiler::FileId(0);
    let sf = ristretto_compiler::SourceFile::new(fid, "Decls.java", sample);
    let toks = ristretto_compiler::lexer::lex(fid, sample, SourceVersion::Java25, &mut bag);
    let unit =
        ristretto_compiler::parser::parse(fid, sample, &toks, SourceVersion::Java25, &mut bag);
    if let ristretto_compiler::ast::CompilationUnitKind::Ordinary(decls) = &unit.kind {
        for d in decls {
            assert!(d.modifiers().is_some());
        }
    }
    let err_decl = ristretto_compiler::ast::TypeDecl::Error(ristretto_compiler::Span::SYNTHETIC);
    assert!(err_decl.modifiers().is_none());
    let sema = ristretto_compiler::sema::analyze(
        &[unit],
        &[sf],
        user_comp.classpath().clone(),
        SourceVersion::Java25,
        &mut bag,
    );
    let cid = sema.symbols.get_source_class_id("A").expect("A id");
    assert_eq!(
        sema.symbols
            .get_source_class_id_sym(ristretto_compiler::Symbol::intern("A")),
        Some(cid)
    );
    let cls = sema.symbols.class_by_id(cid).expect("class_by_id");
    assert!(cls.fields[0].is_private());
    assert!(cls.fields[1].is_protected());
    assert!(!cls.fields[0].is_public());
}

#[test]
fn wide_locals_gt_eq_splitting_binary_flags_and_compound_ops() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };

    // 1. Wide local variable slots (>255) for int/long/float/double/ref + Fload_0/Fstore_0/Fstore_3
    let mut pad_locals = String::new();
    for idx in 0..260 {
        let _ = writeln!(pad_locals, "        int p{idx} = {idx};");
    }
    let wide_src = format!(
        r#"
public class WideAndOps {{
    int fi = 1;
    long fl = 1L;
    float ff = 1.0f;
    double fd = 1.0;
    byte fb = 1;
    short fs = 1;
    char fc = 'a';

    static float floatSlot0And3(float a, int b, int c, float d) {{
        a = 1.5f;
        d = 2.5f;
        return a + d + b + c;
    }}

    public double wideLocals() {{
{pad_locals}
        int wi = 10;
        long wl = 20L;
        float wf = 30.0f;
        double wd = 40.0;
        String ws = "ok";
        wi += 1;
        wl += 1L;
        wf += 1.0f;
        wd += 1.0;
        return p0 + p259 + wi + wl + wf + wd + ws.length();
    }}

    public double compoundAndIncDec(int[] ia, long[] la, float[] fa, double[] da, byte[] ba, short[] sa, char[] ca, boolean cond) {{
        ia[0] += 2; ia[0]++; ++ia[0]; ia[0]--; --ia[0];
        la[0] += 2L; la[0]++; ++la[0]; la[0]--; --la[0];
        fa[0] += 2.0f; fa[0]++; ++fa[0]; fa[0]--; --fa[0];
        da[0] += 2.0; da[0]++; ++da[0]; da[0]--; --da[0];
        ba[0] += 1; ba[0]++; ++ba[0];
        sa[0] += 1; sa[0]++; ++sa[0];
        ca[0] += 1; ca[0]++; ++ca[0];
        fi += 1; fi++; ++fi; fi--; --fi;
        fl += 1L; fl++; ++fl; fl--; --fl;
        ff += 1.0f; ff++; ++ff; ff--; --ff;
        fd += 1.0; fd++; ++fd; fd--; --fd;
        fb += 1; fb++; ++fb;
        fs += 1; fs++; ++fs;
        fc += 1; fc++; ++fc;

        // Intersection cast to functional interface (hits `env::resolve_functional_interface` Intersection arm!)
        Object r = (java.io.Serializable & Runnable) () -> {{}};
        if (r == null) return 0.0;

        // Synchronized + try-finally early return/break/continue cleanup paths
        int acc = 0;
        for (int k = 0; k < 3; k++) {{
            synchronized (this) {{
                if (k == 0) continue;
                if (k == 2) break;
                acc += k;
            }}
        }}
        try {{
            if (cond) return acc + floatSlot0And3(1f, 2, 3, 4f);
        }} finally {{
            acc += 10;
        }}
        return acc + ia[0] + la[0] + fa[0] + da[0] + ba[0] + sa[0] + ca[0]
            + fi + fl + ff + fd + fb + fs + fc;
    }}
}}
"#
    );
    let Some(classes) =
        compile_ok_verified(&[("WideAndOps.java", &wide_src)], SourceVersion::Java25)
    else {
        return;
    };
    assert!(classes.contains_key("WideAndOps"));

    // 2. Binary class with `boolean` constant + private/protected nested classes loaded from `-cp`
    let dir = tempfile::tempdir().expect("tempdir");
    let lib_out = dir.path().join("lib");
    let lib_src = dir.path().join("BinFlags.java");
    std::fs::write(
        &lib_src,
        "
package flagpkg;
public abstract class BinFlags {
    public static final boolean ENABLED = true;
    private static final class PrivInner {}
    protected static class ProtInner {
        public ProtInner() {}
    }
}
",
    )
    .expect("write BinFlags");
    let _ = Compiler::new(CompilerOptions {
        java_home: Some(jdk_home.clone()),
        output_dir: Some(lib_out.clone()),
        source_files: vec![lib_src],
        ..CompilerOptions::default()
    })
    .expect("lib compiler")
    .compile_files()
    .expect("compile BinFlags");

    let bin_bytes = std::fs::read(lib_out.join("flagpkg/BinFlags.class")).expect("read BinFlags");
    let bin_info = BinaryClassInfo::parse(&bin_bytes, None).expect("parse BinFlags");
    assert!(bin_info.is_public());
    assert!(bin_info.is_abstract());
    assert!(!bin_info.is_final());

    let use_comp = Compiler::new(CompilerOptions {
        java_home: Some(jdk_home.clone()),
        class_path: vec![lib_out],
        ..CompilerOptions::default()
    })
    .expect("use compiler");
    let use_out = use_comp
        .compile_sources(&[SourceUnit::new(
            "UseFlags.java",
            "
import flagpkg.BinFlags;
public class UseFlags extends BinFlags {
    static final boolean F = BinFlags.ENABLED;
    BinFlags.ProtInner pi = new BinFlags.ProtInner();
}
",
        )])
        .expect("compile UseFlags");
    assert!(use_out.classes.contains_key("UseFlags"));
    assert!(
        use_comp
            .classpath()
            .load_class("flagpkg/BinFlags$PrivInner")
            .is_some()
    );

    // 3. Exercise `parser/engine.rs` `>=`, `>>=`, `>>>=` token splitting during error recovery
    let Some(err_comp) = make_compiler(
        SourceVersion::Java25,
        None,
        ErrorFormat::Classic,
        ColorMode::Never,
    ) else {
        return;
    };
    let split_gt_src = "
import java.util.List;
class SplitGt {
    List<String>=null;
    List<List<String>>=null;
    List<List<List<String>>>=null;
}
";
    assert!(
        err_comp
            .compile_sources(&[SourceUnit::new("SplitGt.java", split_gt_src)])
            .is_err()
    );
}

#[test]
fn large_mutf8_string_const_unicode_surrogates_and_java8_string_concat() {
    // Build a >65535-byte compile-time constant string containing NUL, ASCII, 2-byte, 3-byte, and 4-byte chars
    // so `emit_large_string_const` and all branches of `mutf8_char_len` execute!
    let chunk = "a".repeat(20_000);
    let big_src = format!(
        r#"
public class BigStr {{
    // Surrogate pair unicode escape + non-ASCII char in same file exercises unicode preprocessor
    static final String EMOJI = "\uD83D\uDE00\u0000é€😀";
    static final String HUGE = "{chunk}" + "{chunk}" + "{chunk}" + "é€😀\u0000" + "{chunk}";
    public static int len() {{
        return EMOJI.length() + HUGE.length();
    }}
}}
"#
    );
    let Some(classes) = compile_ok_verified(&[("BigStr.java", &big_src)], SourceVersion::Java25)
    else {
        return;
    };
    assert!(classes.contains_key("BigStr"));

    // Java 8 `-source 8 -target 8` StringBuilder concatenation for every primitive & ref type
    let Some(compiler8) = make_compiler(
        SourceVersion::Java8,
        None,
        ErrorFormat::Classic,
        ColorMode::Never,
    ) else {
        return;
    };
    let j8_src = r#"
public class J8Concat {
    public static String join(boolean z, char c, byte b, short s, int i, long j, float f, double d, String str, Object o) {
        return "" + z + c + b + s + i + j + f + d + str + o;
    }
}
"#;
    let out8 = compiler8
        .compile_sources(&[SourceUnit::new("J8Concat.java", j8_src)])
        .expect("java 8 concat compiles");
    assert!(out8.classes.contains_key("J8Concat"));
}
