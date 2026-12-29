//! Final-polish semantic coverage tests targeting `sema/enter.rs`, `sema/env.rs`,
//! `sema/flow.rs`, `sema/hierarchy_check.rs`, and `sema/pipeline.rs`.

use crate::harness::{make_compiler, openjdk_25_home, shared_classpath};
use ristretto_compiler::{
    ColorMode, Compiler, CompilerOptions, Error, ErrorFormat, SourceUnit, SourceVersion,
    TargetVersion, Workspace,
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

#[test]
fn test_sema_multi_module_pipeline_workspace_and_access_errors() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let Some(cp) = shared_classpath() else {
        return;
    };

    // 1. Valid multi-module compilation with qualified exports, transitive JDK requires,
    // anonymous diamond class inside a module, and >16 classes (triggers parallel hierarchy check).
    let mut valid_sources: Vec<(String, String)> = vec![
        (
            "mod.a/module-info.java".into(),
            "module mod.a {\n    requires transitive java.logging;\n    exports p.pub;\n    exports p.qual to mod.b;\n}\n".into(),
        ),
        (
            "mod.a/p/pub/Pub.java".into(),
            r#"package p.pub;
import java.util.ArrayList;
public class Pub {
    public static class Nested {}
    public ArrayList<String> makeAnon() {
        return new ArrayList<>() {
            @Override public String toString() { return "anon"; }
        };
    }
}
"#.into(),
        ),
        (
            "mod.a/p/qual/Qual.java".into(),
            "package p.qual;\npublic class Qual { public static int v() { return 1; } }\n".into(),
        ),
        (
            "mod.a/p/priv/Priv.java".into(),
            "package p.priv;\npublic class Priv { public static int v() { return 2; } }\n".into(),
        ),
        (
            "mod.b/module-info.java".into(),
            "module mod.b {\n    requires mod.a;\n}\n".into(),
        ),
        (
            "mod.b/q/UseB.java".into(),
            r#"package q;
import java.util.logging.Logger;
import p.pub.Pub;
import p.qual.Qual;
public class UseB {
    Pub.Nested n;
    Logger log = Logger.getLogger("b");
    int f() { return Qual.v() + new Pub().makeAnon().size(); }
}
"#.into(),
        ),
    ];
    // Add 18 small classes in mod.b so class_jobs crosses the parallel threshold in sema/pipeline.rs
    for i in 0..18 {
        valid_sources.push((
            format!("mod.b/q/Extra{i}.java"),
            format!("package q;\npublic class Extra{i} {{ public int id() {{ return {i}; }} }}\n"),
        ));
    }

    let opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        error_format: ErrorFormat::Annotated,
        color_mode: ColorMode::Never,
        ..CompilerOptions::default()
    };

    // Compile via Compiler (exercises sema/pipeline.rs parallel & apply_anon_super_overrides)
    let compiler = Compiler::with_classpath(opts.clone(), cp.clone());
    let units: Vec<SourceUnit> = valid_sources
        .iter()
        .map(|(p, s)| SourceUnit::new(p.as_str(), s.as_str()))
        .collect();
    if let Err(err) = compiler.compile_sources(&units) {
        panic!("valid multi-module build failed:\n{err}");
    }

    // Analyze via Workspace (enables track_type_uses in multi-module sema/pipeline.rs!)
    let mut ws = Workspace::with_classpath(opts, cp);
    for (p, s) in &valid_sources {
        ws.set_file(p.as_str(), s.as_str());
    }
    let analysis = ws.analysis();
    assert!(
        analysis
            .all_diagnostics()
            .iter()
            .all(|d| d.severity != ristretto_compiler::Severity::Error),
        "unexpected workspace errors: {:?}",
        analysis.all_diagnostics()
    );

    // 2. Module access error paths in sema/env.rs & sema/check.rs:
    // - mod.c does not read mod.a (ModuleNotRead)
    // - mod.d reads mod.a, accesses p.qual (not exported to mod.d) and p.priv (unexported)
    // - mod.d accesses unnamed-module class (UnnamedModule)
    let err_sources = [
        (
            "mod.a/module-info.java",
            "module mod.a {\n    exports p.pub;\n    exports p.qual to mod.b;\n}\n",
        ),
        (
            "mod.a/p/pub/Pub.java",
            "package p.pub;\npublic class Pub { public static void ping() {} }\n",
        ),
        (
            "mod.a/p/qual/Qual.java",
            "package p.qual;\npublic class Qual { public static void ping() {} }\n",
        ),
        (
            "mod.a/p/priv/Priv.java",
            "package p.priv;\npublic class Priv { public static void ping() {} }\n",
        ),
        ("mod.c/module-info.java", "module mod.c {}\n"),
        (
            "mod.c/c/UseC.java",
            "package c;\nimport p.pub.Pub;\npublic class UseC { void f() { Pub.ping(); } }\n",
        ),
        (
            "mod.d/module-info.java",
            "module mod.d {\n    requires mod.a;\n}\n",
        ),
        (
            "mod.d/d/UseD.java",
            "package d;
import p.qual.Qual;
import p.priv.Priv;
import u.UnnamedCls;
public class UseD {
    void f() {
        Qual.ping();
        Priv.ping();
        UnnamedCls.ping();
    }
}
",
        ),
        (
            "u/UnnamedCls.java",
            "package u;\npublic class UnnamedCls { public static void ping() {} }\n",
        ),
    ];
    let _ = compile_err(&err_sources, SourceVersion::Java25);
}

#[test]
fn test_sema_enter_local_pending_nested_imports_and_constants() {
    // 1. Local/pending nested class paths, generic outer local class, enum constant nested class,
    // fixed-point hierarchy dependencies with wildcards/arrays/intersections/owners,
    // wildcard capture in owner subst, functional interface method merging & throws intersection.
    let ok_src = r#"
import java.io.FileNotFoundException;
import java.io.IOException;
import java.io.Serializable;
import java.util.List;

// Forward-referenced hierarchy with arrays, owners, wildcards, intersections
class FwdChild extends FwdBase<FwdLeaf[], FwdOuter<FwdLeaf>.In, FwdLeaf> {}
class FwdOuter<A> {
    class In {
        A value() { return null; }
    }
}
class FwdBase<X, Y, Z extends Runnable & Comparable<Z>> {}
final class FwdLeaf implements Runnable, Comparable<FwdLeaf> {
    public void run() {}
    public int compareTo(FwdLeaf o) { return 0; }
}

// Re-abstracting a default method and intersecting throws in functional interfaces
interface DefI {
    default Object work() throws IOException { return null; }
}
interface ReAbsI extends DefI {
    @Override String work() throws FileNotFoundException;
}
interface ThrowsA { void go() throws IOException; }
interface ThrowsB { void go() throws FileNotFoundException; }
interface ThrowsMerged extends ThrowsA, ThrowsB {}

// Raw superclass override equivalence
class RawSup<T> {
    void take(T x) {}
}
class RawSub extends RawSup {
    @Override void take(Object x) {}
}

enum EnumWithNestedInConst {
    ONE {
        class InsideConst {
            int k() { return 1; }
        }
        int use() { return new InsideConst().k(); }
    };
}

class ConstShadow {
    static class Inner {
        static final int K = 10;
    }
    static final int VAL = Inner.K + 1;
}

class TopSuperForLocal {
    static class FromSuper {}
}
interface TopIfaceForLocal {
    class FromIface {}
}

class OuterGeneric<T> {
    void localAndPending(FwdOuter<? extends Number>.In wildIn) {
        Number n = wildIn.value();
        class LocalUsingOuter {
            T field;
        }
        class LocalSub extends TopSuperForLocal implements TopIfaceForLocal {
            class OwnNested {}
            OwnNested o;
            FromSuper a;
            FromIface b;
        }
        LocalSub.OwnNested o2 = null;
        LocalSub.FromSuper c = null;
        LocalSub.FromIface d = null;
        ThrowsMerged tm = () -> { throw new FileNotFoundException(); };
        ReAbsI ra = () -> "ok";
        LocalSub ls = new LocalSub();
        LocalUsingOuter luo = new LocalUsingOuter();
        int _ = (n == null ? 0 : n.intValue()) + tm.hashCode() + ra.hashCode() + ls.hashCode() + luo.hashCode()
            + (o2 == null && c == null && d == null ? 0 : 1);
    }
}
"#;
    compile_ok(&[("EnterOk.java", ok_src)], SourceVersion::Java25);

    // 2. Package-private nested type inherited via same-package intermediate superclass
    // (and rejected when bridged through another package: is_inherited_nested_accessible_via_super)
    // + static import owner rebinding
    let pkg_nested_ok = [
        (
            "p1/BaseA.java",
            "package p1;\npublic class BaseA { static class PkgNested {} public static class PubNested {} }\n",
        ),
        (
            "p1/SameMid.java",
            "package p1;\npublic class SameMid extends BaseA {}\n",
        ),
        (
            "p1/SubOk.java",
            "package p1;\npublic class SubOk extends SameMid { PkgNested ok; }\n",
        ),
        (
            "p2/MidB.java",
            "package p2;\npublic class MidB extends p1.BaseA {}\n",
        ),
        (
            "p2/UseImport.java",
            "package p2;\nimport p2.MidB.*;\nimport static p2.MidB.PubNested;\npublic class UseImport { PubNested pn; }\n",
        ),
    ];
    compile_ok(&pkg_nested_ok, SourceVersion::Java25);

    let pkg_nested_bridged_err = [
        (
            "p1/BaseA.java",
            "package p1;\npublic class BaseA { static class PkgNested {} }\n",
        ),
        (
            "p2/MidB.java",
            "package p2;\npublic class MidB extends p1.BaseA {}\n",
        ),
        (
            "p1/SubBad.java",
            "package p1;\npublic class SubBad extends p2.MidB { PkgNested bad; }\n",
        ),
    ];
    let _ = compile_err(&pkg_nested_bridged_err, SourceVersion::Java25);

    // 3. Enter error paths:
    // - duplicate enum constant inside local enum
    // - ambiguous inherited nested type from two superinterfaces
    // - duplicate single-static import of nested types
    // - package-private nested type inaccessible from other package
    // - unresolved java.util/java/javax type suggestions
    // - wrong type argument count (1 expected vs 2 provided), primitive type arg, cyclic const field
    let enter_errs = [
        (
            "p1/Holder1.java",
            "package p1;\npublic class Holder1 { public static class Dup {} }\n",
        ),
        (
            "p2/Holder2.java",
            "package p2;\npublic class Holder2 { public static class Dup {} }\n",
        ),
        (
            "p1/PkgBase.java",
            "package p1;\npublic class PkgBase { static class Hidden {} }\n",
        ),
        (
            "p2/EnterErr.java",
            "package p2;
import static p1.Holder1.Dup;
import static p2.Holder2.Dup;

interface AmbA { class Shared {} }
interface AmbB { class Shared {} }

class AmbigSub implements AmbA, AmbB {
    Shared s;
    AmbigSub.Shared s2;
}

class CrossPkgSub extends p1.PkgBase {
    Hidden h;
}

class EnterErr {
    static final int CYC_A = CYC_B;
    static final int CYC_B = CYC_A;

    java.util.List<String, Integer> tooMany;
    java.util.List<int> primArg;
    ArrayList missingUtil;
    BigDecimal missingMath;
    JFrame missingSwing;

    void localDupEnum() {
        enum LE { X, X }
    }
}
",
        ),
    ];
    let _ = compile_err(&enter_errs, SourceVersion::Java25);
}

#[test]
fn test_sema_flow_prologues_nested_switch_captures_and_large_varset() {
    // 1. Valid flow cases:
    // - nested inner class with blank final + instance initializer + flexible ctor prologue + @SuppressWarnings
    // - > 64 local variables (promotes VarBitSet Small -> Large in insert, remove, union_with)
    // - continue inside try-finally
    let mut big_locals = String::from(
        r#"
class OuterFlowOk {
    class InnerFlow {
        final int a;
        final int b;
        static final int S = 1;
        { a = 10; }
        @SuppressWarnings("unchecked")
        InnerFlow() {
            b = 20;
            super();
        }
        @SuppressWarnings("unchecked")
        InnerFlow(int v) {
            this();
        }
        @SuppressWarnings("unchecked")
        void m() {}
    }

    int continueInTryFinally(int n) {
        int acc = 0;
        for (int i = 0; i < n; i++) {
            try {
                if (i == 1) continue;
                acc += i;
            } finally {
                acc += 1;
            }
        }
        return acc;
    }

    int over64Locals(boolean flag) {
"#,
    );
    for i in 0..72 {
        let _ = writeln!(big_locals, "        final int v{i};");
    }
    big_locals.push_str("        if (flag) {\n");
    for i in 0..72 {
        let _ = writeln!(big_locals, "            v{i} = {i};");
    }
    big_locals.push_str("        } else {\n");
    for i in 0..72 {
        let _ = writeln!(big_locals, "            v{i} = {};", i + 1);
    }
    big_locals.push_str("        }\n        int sum = 0;\n");
    for i in 0..72 {
        let _ = writeln!(big_locals, "        sum += v{i};");
    }
    big_locals.push_str("        return sum;\n    }\n}\n");
    compile_ok(&[("OuterFlowOk.java", &big_locals)], SourceVersion::Java25);

    // 2. Flow error cases:
    // - prologue assigns final field that instance initializer also assigns (apply_inst_init)
    // - prologue diverges before super()
    // - unreachable statement in colon-style switch expression arm (check_switch_expr)
    // - compound assign / inc / plain assign on captured var in lambda and switch guard
    // - override_allows_checked_exception across deep super/interface chain + private/static
    let flow_errs = "
import java.io.IOException;

interface DeepBase {
    void act();
}
interface DeepMid extends DeepBase {}
class DeepSuper implements DeepMid {
    public void act() {}
}

class FlowErrs extends DeepSuper {
    final int dupFinal;
    { dupFinal = 1; }
    FlowErrs() {
        dupFinal = 2;
        super();
    }
    FlowErrs(boolean diverge) {
        if (true) throw new RuntimeException();
        super();
    }

    int unreachableInSwitchExpr(int k) {
        return switch (k) {
            case 1:
                yield 1;
                int dead = 2;
            default:
                yield 0;
        };
    }

    void badCaptureWrites(Object o) {
        int x = 0;
        int y = 0;
        Runnable r = () -> {
            x += 1;
            y = 2;
        };
        int z = switch (o) {
            case String s when (x++) > 0 -> 1;
            default -> 0;
        };
        r.run();
        int _ = z;
    }

    @Override
    public void act() {
        throw new IOException();
    }

    private void privThrow() {
        throw new IOException();
    }

    static void statThrow() {
        throw new IOException();
    }
}
";
    if let Some(err) = compile_err(&[("FlowErrs.java", flow_errs)], SourceVersion::Java25) {
        assert!(
            err.contains("might already have been assigned"),
            "got:\n{err}"
        );
        assert!(err.contains("unreachable statement"), "got:\n{err}");
    }
}

#[test]
fn test_sema_hierarchy_check_overrides_clashes_visibility_and_sealed() {
    // 1. Valid complex overrides exercising same_type_jls (arrays, owners, wildcards),
    // erased_form / return_substitutable, and public super exposure across packages
    let ok_files = [
        (
            "p1/PubBase.java",
            "package p1;\nclass PkgBase { public void exposed() {} }\npublic class PubBase extends PkgBase {}\n",
        ),
        (
            "p2/PubSub.java",
            "package p2;\npublic class PubSub extends p1.PubBase {}\n",
        ),
        (
            "p2/GenOverrides.java",
            "package p2;
import java.util.List;

class OuterH<T> {
    class Inner {}
}

class BaseH<T> {
    void arrMethod(T[] xs) {}
    void innerMethod(OuterH<String>.Inner in) {}
    void wildMethod(List<? extends Number> a, List<? super Integer> b) {}
    <U> void genToRaw(U x) {}
}

class SubH extends BaseH<String> {
    @Override void arrMethod(String[] xs) {}
    @Override void innerMethod(OuterH<String>.Inner in) {}
    @Override void wildMethod(List<? extends Number> a, List<? super Integer> b) {}
    @Override void genToRaw(Object x) {}
}
",
        ),
    ];
    compile_ok(&ok_files, SourceVersion::Java25);

    // 2. Hierarchy errors:
    // - name clash: inherited methods with same erasure and non-subsignatures
    // - reducing visibility to private / package-private
    // - sealed class/interface permit errors (cross-package / non-extending class)
    let err_files = [
        (
            "p1/SealedHost.java",
            "package p1;
import java.util.List;

interface ClashA { void clash(List<String> xs); }
interface ClashB { void clash(List<Integer> xs); }
class ClashImpl implements ClashA, ClashB {}

class VisSuper {
    public void pubM() {}
    protected void protM() {}
}
class VisSub extends VisSuper {
    private void pubM() {}
    void protM() {}
}

public sealed class SealedHost permits Unrelated, p2.OtherPkgSub {}
final class Unrelated {}
public sealed interface SealedIface permits UnrelatedIface {}
class UnrelatedIface {}
",
        ),
        (
            "p2/OtherPkgSub.java",
            "package p2;\npublic final class OtherPkgSub extends p1.SealedHost {}\n",
        ),
    ];
    if let Some(err) = compile_err(&err_files, SourceVersion::Java25) {
        assert!(err.contains("name clash"), "got:\n{err}");
    }
}
