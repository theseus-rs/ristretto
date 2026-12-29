//! Deep-polish coverage tests closing remaining high-value clusters across
//! `sema/enter.rs`, `sema/env.rs`, `sema/check.rs`, `codegen/emit_class.rs`,
//! `classpath/index.rs`, `vfs.rs`, and `span.rs`.

use crate::harness::{make_compiler, shared_classpath};
use ahash::AHashMap;
use ristretto_compiler::ast::{Ident, TypeRef, TypeSegment};
use ristretto_compiler::sema::enter::resolve_type_ref;
use ristretto_compiler::sema::env::SymbolTable;
use ristretto_compiler::types::Type;
use ristretto_compiler::{
    ColorMode, DiagnosticBag, ErrorFormat, FileId, LineIndex, MemoryFileSystem, NativeFileSystem,
    OverlayFileSystem, SourceUnit, SourceVersion, Span, Symbol, VirtualFileSystem,
};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use tempfile::tempdir;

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

#[test]
fn test_direct_resolve_type_ref_and_long_package_names() {
    let Some(cp) = shared_classpath() else {
        return;
    };
    let mut table = SymbolTable::new(cp);
    let mut diags = DiagnosticBag::new();
    let tv_scope = AHashMap::new();
    let span = Span::SYNTHETIC;

    let named = |parts: &[&str]| TypeRef::Named {
        segments: parts
            .iter()
            .map(|p| TypeSegment {
                annotations: Vec::new(),
                name: Ident {
                    name: Symbol::intern(p),
                    span,
                },
                type_args: None,
            })
            .collect(),
        span,
    };

    // 1. TypeRef::Intersection (sema/enter.rs resolve_type_ref_full)
    let inter = TypeRef::Intersection(
        vec![
            named(&["java", "lang", "Runnable"]),
            named(&["java", "io", "Serializable"]),
        ],
        span,
    );
    let res_inter = resolve_type_ref(&inter, "", FileId(0), &tv_scope, &table, &mut diags);
    assert!(matches!(res_inter, Type::Intersection(_)));

    // 2. TypeRef::Union (sema/enter.rs resolve_type_ref_full)
    let union = TypeRef::Union(
        vec![
            named(&["java", "io", "IOException"]),
            named(&["java", "lang", "IllegalArgumentException"]),
        ],
        span,
    );
    let res_union = resolve_type_ref(&union, "", FileId(0), &tv_scope, &table, &mut diags);
    assert!(matches!(res_union, Type::Intersection(_)));

    // 3. TypeRef::Wildcard and Named "<error>"
    let wild = TypeRef::Wildcard {
        annotations: Vec::new(),
        bound: None,
        span,
    };
    assert_eq!(
        resolve_type_ref(&wild, "", FileId(0), &tv_scope, &table, &mut diags),
        Type::object()
    );
    assert_eq!(
        resolve_type_ref(
            &named(&["<error>"]),
            "",
            FileId(0),
            &tv_scope,
            &table,
            &mut diags
        ),
        Type::Error
    );

    // 4. Simple java.lang lookup with NO import scope registered for FileId(99)
    let str_res = resolve_type_ref(
        &named(&["String"]),
        "",
        FileId(99),
        &tv_scope,
        &table,
        &mut diags,
    );
    assert_eq!(str_res, Type::string());

    // 5. Scoped non-class type in tv_scope (e.g. Type::Primitive or Type::Array)
    let mut tv_with_arr = AHashMap::new();
    tv_with_arr.insert(
        Symbol::intern("ArrAlias"),
        Type::Array(Arc::new(Type::string())),
    );
    let arr_res = resolve_type_ref(
        &named(&["ArrAlias"]),
        "",
        FileId(0),
        &tv_with_arr,
        &table,
        &mut diags,
    );
    assert!(matches!(arr_res, Type::Array(_)));

    // 6. SymbolTable::get_source_class_mut on missing class
    assert!(table.get_source_class_mut("no/such/Class").is_none());

    // 7. Long package name > 260 bytes exercises with_pkg_class heap fallback in sema/enter.rs
    let seg = "longpkgsegmentname";
    let long_pkg = (0..16)
        .map(|i| format!("{seg}{i}"))
        .collect::<Vec<_>>()
        .join(".");
    let long_path = format!("{}/LongCls.java", long_pkg.replace('.', "/"));
    let long_src =
        format!("package {long_pkg};\npublic class LongCls {{ LongCls self; String s; }}\n");
    compile_ok(&[(&long_path, &long_src)], SourceVersion::Java25);
}

#[test]
fn test_three_module_inheritance_shadowed_const_and_ambiguous_pkg_fqn() {
    // 1. 3-module transitive inheritance chain exercises lookup_dependency_ancestors_arc
    // and compute_strict_ancestors_for_cls in sema/env.rs
    let three_mods = [
        ("mod.a/module-info.java", "module mod.a { exports pa; }\n"),
        (
            "mod.a/pa/BaseA.java",
            "package pa; public class BaseA { public int a() { return 1; } }\n",
        ),
        (
            "mod.b/module-info.java",
            "module mod.b { requires transitive mod.a; exports pb; }\n",
        ),
        (
            "mod.b/pb/MidB.java",
            "package pb; public class MidB extends pa.BaseA { public int b() { return a() + 1; } }\n",
        ),
        (
            "mod.c/module-info.java",
            "module mod.c { requires mod.b; }\n",
        ),
        (
            "mod.c/pc/LeafC.java",
            "package pc; public class LeafC extends pb.MidB { public int c() { return a() + b(); } }\n",
        ),
    ];
    compile_ok(&three_mods, SourceVersion::Java25);

    // 2. Ambiguous nested type name that is ALSO a valid FQN package prefix (resolve_type_name_checked_full)
    // + shadowed constant field expression (sema/enter.rs evaluate)
    // + diamond on generic inner class + cast fallback + local class subclass implicit super with captures
    let sources = [
        (
            "dup/Real.java",
            "package dup;\npublic class Real { public int v = 1; }\n",
        ),
        (
            "DeepEdge.java",
            r#"import java.io.Serializable;
import java.util.ArrayList;
import java.util.List;
import java.util.function.Supplier;

interface HasDup1 { class dup {} }
interface HasDup2 { class dup {} }

class ShadowConst {
    static class Inner {
        static final int K = 7;
    }
    static Inner Inner = new Inner();
    static final int X = ShadowConst.Inner.K;
}

class GenOuter<A> {
    class GenInner<B> {
        GenInner(A a, B b) {}
        <C> GenInner(A a, B b, C c) {}
    }

    static <T> void acceptOuterInner(GenOuter<T>.GenInner<String> gi, Supplier<T> sup) {}

    void testInnerDiamondAndCast(A aVal, int cap) {
        GenOuter<A>.GenInner<Integer> g1 = new GenInner<>(aVal, 1);
        GenOuter<A>.GenInner<Integer> g2 = new GenInner<>(aVal, 1, 2.0);
        GenOuter<String>.GenInner<Integer> g3 = new GenOuter<String>().new GenInner<>("a", 1);
        Object castDiamond = (Serializable) new ArrayList<>();
        GenOuter<String>.GenInner<String> gs = new GenOuter<String>().new GenInner<>("x", "y");
        acceptOuterInner(gs, () -> "z");

        // Subclass of local class capturing `cap` with implicit super()
        class LocalBase {
            int read() { return cap; }
        }
        class LocalChild extends LocalBase {}
        int _ = g1.hashCode() + g2.hashCode() + g3.hashCode() + castDiamond.hashCode() + new LocalChild().read();
    }
}

class DeepEdge implements HasDup1, HasDup2 {
    dup.Real field = new dup.Real();
    int use() { return field.v + ShadowConst.X; }
}
"#,
        ),
    ];
    compile_ok(&sources, SourceVersion::Java25);
}

#[test]
fn test_vfs_overlay_symlinks_and_line_index_edges() {
    let dir = tempdir().expect("tempdir");

    // 1. NativeFileSystem::read_dir_typed with symlink to file & symlink to dir
    let real_file = dir.path().join("real.java");
    let real_dir = dir.path().join("real_dir");
    fs::write(&real_file, "class Real {}").expect("write");
    fs::create_dir_all(&real_dir).expect("mkdir");
    #[cfg(unix)]
    {
        let _ = std::os::unix::fs::symlink(&real_file, dir.path().join("link_file.java"));
        let _ = std::os::unix::fs::symlink(&real_dir, dir.path().join("link_dir"));
    }
    let native = NativeFileSystem;
    let typed = native.read_dir_typed(dir.path()).expect("read_dir_typed");
    assert!(typed.len() >= 2);

    // 2. MemoryFileSystem::read_dir_typed on "." (exercises strip_cur_dir empty branch)
    let mem = MemoryFileSystem::new();
    mem.set_text("Top.java", "class Top {}");
    mem.set_text("sub/Sub.java", "package sub; class Sub {}");
    let mem_entries = mem.read_dir_typed(Path::new(".")).expect("mem root");
    assert!(
        !mem_entries.is_empty(),
        "expected entries in memory VFS root"
    );

    // 3. OverlayFileSystem::read_dir merging base + overlay
    let overlay_mem = MemoryFileSystem::new();
    overlay_mem.set_text(dir.path().join("overlay_only.java"), "class OverlayOnly {}");
    let overlay = OverlayFileSystem::new(overlay_mem, Arc::new(NativeFileSystem));
    let merged = overlay.read_dir(dir.path()).expect("overlay read_dir");
    assert!(merged.len() >= 3);

    // 4. LineIndex edges (\r\n, standalone \r, \n, empty trailing line) — 1-based line numbers
    let text = "a\r\nb\rc\n";
    let idx = LineIndex::new(text);
    assert_eq!(
        idx.line_col(text, ristretto_compiler::TextSize::from(0u32))
            .line,
        1
    );
    assert_eq!(
        idx.line_col(text, ristretto_compiler::TextSize::from(3u32))
            .line,
        2
    );
    assert_eq!(
        idx.line_col(text, ristretto_compiler::TextSize::from(5u32))
            .line,
        3
    );
    assert_eq!(
        idx.line_col(text, ristretto_compiler::TextSize::from(7u32))
            .line,
        4
    );

    // 5. CompileOutput::into_emitted on multi-module output (driver.rs:97)
    let Some(compiler) = make_compiler(
        SourceVersion::Java25,
        None,
        ErrorFormat::Classic,
        ColorMode::Never,
    ) else {
        return;
    };
    let out = compiler
        .compile_sources(&[
            SourceUnit::new("m1/module-info.java", "module m1 { exports p; }"),
            SourceUnit::new("m1/p/A.java", "package p; public class A {}"),
            SourceUnit::new("m2/module-info.java", "module m2 { exports p; }"),
            SourceUnit::new("m2/p/A.java", "package p; public class A {}"),
        ])
        .expect("two modules with same class name should compile");
    let emitted = out.into_emitted();
    assert!(emitted.len() >= 2);
}
