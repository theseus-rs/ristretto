//! Layer 4 tests for LSP-reusable incremental `Workspace` and `Analysis` query APIs, including
//! exact multi-line `classic` & `annotated` rendering of workspace diagnostics.

use crate::harness::{openjdk_25_home, shared_classpath};
use indoc::indoc;
use ristretto_compiler::{
    ColorMode, CompilerOptions, CompletionKind, ErrorFormat, MemoryFileSystem, SemanticTokenKind,
    SourceFile, SourceVersion, SymbolKind, TargetVersion, TextSize, Workspace, render_diagnostics,
};
use std::path::Path;
use std::sync::Arc;

fn make_workspace() -> Option<Workspace> {
    let jdk_home = openjdk_25_home()?;
    let cp = shared_classpath()?;
    let opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        ..CompilerOptions::default()
    };
    Some(Workspace::with_classpath(opts, cp))
}

#[test]
fn switch_queries_include_labels_and_guards() {
    let Some(mut ws) = make_workspace() else {
        return;
    };
    let src = "class Main {
        static final int KEY=1;
        int f(int i, Object o){
            switch(i){ case KEY: break; }
            int v=switch(i){case KEY -> 1; default -> 2;};
            return switch(o){case String s when s.isEmpty() -> s.length(); default -> v;};
        }
    }";
    ws.set_file("Main.java", src);
    let a = ws.analysis();
    assert_eq!(a.all_diagnostics(), []);
    let id = a.file_id(Path::new("Main.java")).expect("id");
    for (usage, decl, kind) in [
        ("KEY:", "KEY=", SemanticTokenKind::Property),
        ("KEY ->", "KEY=", SemanticTokenKind::Property),
        ("s.isEmpty", "s when", SemanticTokenKind::Variable),
    ] {
        let offset = TextSize::try_from(src.find(usage).expect("usage")).expect("offset");
        assert_eq!(
            a.definition_at(id, offset).expect(usage).range.start as usize,
            src.find(decl).expect("decl")
        );
        assert!(a.hover_at(id, offset).is_some());
        assert_eq!(a.references(id, offset).len(), 3);
        assert!(
            a.semantic_tokens(id)
                .iter()
                .any(|t| t.range.start == offset && t.kind == kind)
        );
    }
}

#[test]
fn member_completions_observe_inheritance_and_access() {
    let Some(mut ws) = make_workspace() else {
        return;
    };
    ws.set_file(
        "p/Parent.java",
        "package p; public class Parent {
        public int number; protected int secret; int pkg;
        public void inherited(){} public void overridden(){} private void hidden(){}
    }",
    );
    ws.set_file(
        "p/Child.java",
        "package p; public class Child extends Parent {
        private int internal; private void helper(){} public void overridden(){}
    }",
    );
    let src = "class Main {int f(p.Child child){return child.number;}}";
    ws.set_file("Main.java", src);
    let a = ws.analysis();
    assert_eq!(a.all_diagnostics(), []);
    let id = a.file_id(Path::new("Main.java")).expect("id");
    let offset = TextSize::try_from(src.find("number").expect("member")).expect("offset");
    let items = a.completions_at(id, offset);
    for name in ["number", "inherited", "overridden"] {
        assert_eq!(
            items.iter().filter(|c| c.label == name).count(),
            1,
            "{name}: {items:?}"
        );
    }
    for name in ["secret", "pkg", "hidden", "internal", "helper"] {
        assert!(!items.iter().any(|c| c.label == name), "{name}: {items:?}");
    }
}

#[test]
fn workspace_incremental_diagnostics_exact_rendering_and_recovery() {
    let Some(mut ws) = make_workspace() else {
        return;
    };

    let broken = "public class Main {\n    int x = \"wrong\";\n}\n";
    ws.set_file("Main.java", broken);
    let snap1 = ws.analysis();
    let main_id = snap1.file_id(Path::new("Main.java")).expect("file_id");
    let diags: Vec<_> = snap1.diagnostics(main_id).into_iter().cloned().collect();
    assert_eq!(diags.len(), 1);

    let sf = SourceFile::new(main_id, "Main.java", broken);
    assert_eq!(
        render_diagnostics(
            &diags,
            std::slice::from_ref(&sf),
            ErrorFormat::Classic,
            ColorMode::Never
        ),
        indoc! {r#"
            Main.java:2: error: incompatible types: java.lang.String cannot be converted to int
                int x = "wrong";
                        ^
            1 error
        "#}
    );
    assert_eq!(
        render_diagnostics(&diags, &[sf], ErrorFormat::Annotated, ColorMode::Never),
        indoc! {r#"
            error[J0210]: incompatible types: required `int`, provided `java.lang.String`
             --> Main.java:2:13
              |
            2 |     int x = "wrong";
              |             ^^^^^^^
              |
              = help: parse the string with `Integer.parseInt(...)`
            2 |     int x = Integer.parseInt("wrong");
              |             +++++++++++++++++       +

            error: aborting due to 1 previous error
        "#}
    );

    ws.set_file("Main.java", "public class Main {\n    int x = 42;\n}\n");
    let snap2 = ws.analysis();
    let main_id2 = snap2.file_id(Path::new("Main.java")).expect("file_id");
    assert_eq!(main_id, main_id2);
    assert!(
        snap2.diagnostics(main_id2).is_empty(),
        "expected zero diagnostics after fix, got: {:?}",
        snap2.diagnostics(main_id2)
    );
}

#[test]
fn workspace_definition_type_hover_references_symbols_and_semantic_tokens() {
    let Some(mut ws) = make_workspace() else {
        return;
    };

    let greeter_src = r#"package demo;
// Greeter utility
public class Greeter {
    public static final String PREFIX = "Hello, ";

    public Greeter() {}

    public static String greet(String name) {
        return PREFIX + name;
    }
}
"#;
    let main_src = r#"package demo;

public class Main {
    public static void main(String[] args) {
        String message = Greeter.greet("Ristretto");
        int len = message.length();
        System.out.println(message + len);
    }
}
"#;

    ws.set_file("demo/Greeter.java", greeter_src);
    ws.set_file("demo/Main.java", main_src);

    let analysis = ws.analysis();
    assert!(
        analysis.all_diagnostics().is_empty(),
        "unexpected workspace diagnostics: {:?}",
        analysis.all_diagnostics()
    );

    let greeter_id = analysis
        .file_id(Path::new("demo/Greeter.java"))
        .expect("greeter id");
    let main_id = analysis
        .file_id(Path::new("demo/Main.java"))
        .expect("main id");

    let msg_use_off =
        TextSize::try_from(main_src.find("message.length()").expect("find")).expect("u32");
    let msg_ty = analysis
        .type_at(main_id, msg_use_off)
        .expect("type_at message");
    assert_eq!(msg_ty.to_string(), "java.lang.String");

    let greet_call_off =
        TextSize::try_from(main_src.find("greet(\"Ristretto\")").expect("find")).expect("u32");
    let greet_def = analysis
        .definition_at(main_id, greet_call_off)
        .expect("definition_at greet");
    assert_eq!(greet_def.file, greeter_id);

    let hover_msg = analysis
        .hover_at(main_id, msg_use_off)
        .expect("hover_at message");
    assert!(hover_msg.label.contains("String"), "hover={hover_msg:?}");

    let hover_call = analysis
        .hover_at(main_id, greet_call_off)
        .expect("hover_at greet");
    assert!(
        hover_call.label.contains("greet"),
        "hover_call={hover_call:?}"
    );

    let refs = analysis.references(main_id, msg_use_off);
    assert!(
        refs.len() >= 2,
        "expected >=2 references to `message`, got {refs:?}"
    );

    let symbols = analysis.document_symbols(greeter_id);
    assert_eq!(symbols.len(), 1);
    assert_eq!(symbols[0].name, "Greeter");
    assert_eq!(symbols[0].kind, SymbolKind::Class);
    assert!(
        symbols[0]
            .children
            .iter()
            .any(|s| s.name == "PREFIX" && s.kind == SymbolKind::Field)
    );
    assert!(
        symbols[0]
            .children
            .iter()
            .any(|s| s.name == "Greeter" && s.kind == SymbolKind::Constructor)
    );
    assert!(
        symbols[0]
            .children
            .iter()
            .any(|s| s.name == "greet" && s.kind == SymbolKind::Method)
    );

    let tokens = analysis.semantic_tokens(greeter_id);
    assert!(tokens.iter().any(|t| t.kind == SemanticTokenKind::Comment));
    assert!(tokens.iter().any(|t| t.kind == SemanticTokenKind::Keyword));
    assert!(tokens.iter().any(|t| t.kind == SemanticTokenKind::String));
    assert!(tokens.iter().any(|t| t.kind == SemanticTokenKind::Type));
}

#[test]
fn workspace_member_and_scope_completions_and_vfs() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let vfs = Arc::new(MemoryFileSystem::new());
    let src = r#"public class Comp {
    public static void main(String[] args) {
        String s = "hello";
        s.
    }
}
"#;
    vfs.set_text("Comp.java", src);
    let opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        ..CompilerOptions::default()
    };
    let mut ws = Workspace::new(opts, vfs).expect("workspace");
    ws.load_file("Comp.java").expect("load_file");
    let analysis = ws.analysis();
    let fid = analysis.file_id(Path::new("Comp.java")).expect("file_id");

    let dot_off = TextSize::try_from(src.find("s.").expect("find") + 2).expect("u32");
    let completions = analysis.completions_at(fid, dot_off);
    assert!(
        completions
            .iter()
            .any(|c| c.label == "length" && c.kind == CompletionKind::Method),
        "expected `String.length` in member completions, got {} items: {:?}",
        completions.len(),
        completions.iter().take(10).collect::<Vec<_>>()
    );

    assert!(ws.remove_file(Path::new("Comp.java")));
    assert!(ws.analysis().file_id(Path::new("Comp.java")).is_none());
}

#[test]
fn workspace_cross_file_edit_breaks_and_restores_dependent_file_exact_diagnostics() {
    let Some(mut ws) = make_workspace() else {
        return;
    };
    let lib_ok = "public class Lib {\n    public static int value() { return 1; }\n}\n";
    let app_src = "public class App {\n    int x = Lib.value();\n}\n";
    ws.set_file("Lib.java", lib_ok);
    ws.set_file("App.java", app_src);
    assert_eq!(ws.analysis().all_diagnostics(), []);

    // Change `Lib.value()` return type from `int` to `String` -> `App.java` gets an exact type error!
    ws.set_file(
        "Lib.java",
        "public class Lib {\n    public static String value() { return \"str\"; }\n}\n",
    );
    let broken = ws.analysis();
    let app_id = broken.file_id(Path::new("App.java")).expect("App id");
    let app_diags: Vec<_> = broken.diagnostics(app_id).into_iter().cloned().collect();
    let app_sf = SourceFile::new(app_id, "App.java", app_src);

    assert_eq!(
        render_diagnostics(
            &app_diags,
            std::slice::from_ref(&app_sf),
            ErrorFormat::Classic,
            ColorMode::Never
        ),
        indoc! {"
            App.java:2: error: incompatible types: java.lang.String cannot be converted to int
                int x = Lib.value();
                        ^
            1 error
        "}
    );
    assert_eq!(
        render_diagnostics(
            &app_diags,
            &[app_sf],
            ErrorFormat::Annotated,
            ColorMode::Never
        ),
        indoc! {"
            error[J0210]: incompatible types: required `int`, provided `java.lang.String`
             --> App.java:2:13
              |
            2 |     int x = Lib.value();
              |             ^^^^^^^^^^^
              |
              = help: parse the string with `Integer.parseInt(...)`
            2 |     int x = Integer.parseInt(Lib.value());
              |             +++++++++++++++++           +

            error: aborting due to 1 previous error
        "}
    );

    // Restore `Lib.java` -> diagnostics vanish cleanly across both files.
    ws.set_file("Lib.java", lib_ok);
    assert_eq!(ws.analysis().all_diagnostics(), []);
}

#[test]
fn workspace_out_of_order_inserts_and_removals_preserve_file_ids() {
    let Some(mut ws) = make_workspace() else {
        return;
    };
    ws.set_file(
        "Zebra.java",
        "public class Zebra { public static int stripes() { return 42; } }\n",
    );
    let snap1 = ws.analysis();
    let zebra_id1 = snap1.file_id(Path::new("Zebra.java")).expect("Zebra id");

    let alpha_src = "public class Alpha { int n = Zebra.stripes(); }\n";
    ws.set_file("Alpha.java", alpha_src);
    let snap2 = ws.analysis();
    let zebra_id2 = snap2.file_id(Path::new("Zebra.java")).expect("Zebra id");
    let alpha_id2 = snap2.file_id(Path::new("Alpha.java")).expect("Alpha id");
    assert_eq!(zebra_id1, zebra_id2, "Zebra FileId must remain stable");
    assert_eq!(snap2.all_diagnostics(), []);

    let call_off = u32::try_from(alpha_src.find("stripes").expect("stripes")).expect("u32");
    let def = snap2
        .definition_at(alpha_id2, call_off)
        .expect("definition for Zebra.stripes");
    assert_eq!(def.file, zebra_id2);

    assert!(ws.remove_file(Path::new("Zebra.java")));
    ws.set_file("Alpha.java", "public class Alpha { int n = 7; }\n");
    let snap3 = ws.analysis();
    let alpha_id3 = snap3.file_id(Path::new("Alpha.java")).expect("Alpha id");
    assert_eq!(alpha_id2, alpha_id3);
    assert_eq!(snap3.all_diagnostics(), []);
    assert_ne!(
        snap3.document_symbols(alpha_id3),
        [] as [ristretto_compiler::DocumentSymbol; 0]
    );
    assert_ne!(
        snap3.semantic_tokens(alpha_id3),
        [] as [ristretto_compiler::SemanticToken; 0]
    );
}

#[test]
fn workspace_normalizes_path_keys_consistently() {
    let Some(mut ws) = make_workspace() else {
        return;
    };
    ws.set_file("./pkg/Alpha.java", "package pkg; public class Alpha {}");
    let snap1 = ws.analysis();
    assert_eq!(snap1.all_diagnostics(), []);
    let id1 = snap1.file_id(Path::new("pkg/Alpha.java")).expect("norm id");
    assert_eq!(snap1.file_id(Path::new("./pkg/Alpha.java")), Some(id1));
    assert_eq!(snap1.file_id(Path::new("pkg\\Alpha.java")), Some(id1));

    // Overwriting via unnormalized alias must update the same FileId (no duplicate class error).
    ws.set_file(
        "pkg\\./Alpha.java",
        "package pkg; public class Alpha { int v = 1; }",
    );
    let snap2 = ws.analysis();
    assert_eq!(snap2.all_diagnostics(), []);
    assert_eq!(snap2.file_id(Path::new("pkg/Alpha.java")), Some(id1));

    assert!(ws.remove_file(Path::new("./pkg/Alpha.java")));
    assert!(ws.analysis().file_id(Path::new("pkg/Alpha.java")).is_none());
}

#[test]
fn workspace_level1_anon_super_override_change_does_not_corrupt_cache() {
    let Some(mut ws) = make_workspace() else {
        return;
    };
    ws.set_file(
        "Outer.java",
        "public class Outer {
            public static class A { public class Inner { public int v() { return 1; } } }
            public static class B { public class Inner { public String v() { return \"s\"; } } }
        }",
    );
    ws.set_file(
        "Helper.java",
        "public class Helper { static int n() { return 1; } }",
    );
    ws.set_file(
        "Maker.java",
        "public class Maker {
            static int f(Outer.A a, Outer.B b) {
                return a.new Inner() { int call() { return v(); } }.call();
            }
        }",
    );
    let snap1 = ws.analysis();
    assert_eq!(snap1.all_diagnostics(), []);

    // Edit BOTH Helper.java (body-only) and Maker.java (same-width qualifier `a` -> `b` so
    // `header_hash` stays identical while `anon_super_overrides` changes!).
    ws.set_file(
        "Helper.java",
        "public class Helper { static int n() { return 2; } }",
    );
    ws.set_file(
        "Maker.java",
        "public class Maker {
            static int f(Outer.A a, Outer.B b) {
                return b.new Inner() { int call() { return v(); } }.call();
            }
        }",
    );
    let snap2 = ws.analysis();
    assert!(
        !snap2.all_diagnostics().is_empty(),
        "switching qualified anonymous super from Outer.A.Inner to Outer.B.Inner must report type error"
    );

    // Reverting back to `a` must cleanly recover with zero diagnostics.
    ws.set_file(
        "Maker.java",
        "public class Maker {
            static int f(Outer.A a, Outer.B b) {
                return a.new Inner() { int call() { return v(); } }.call();
            }
        }",
    );
    let snap3 = ws.analysis();
    assert_eq!(snap3.all_diagnostics(), []);
}

#[test]
fn workspace_extract_file_deps_does_not_intern_transient_tokens() {
    let Some(mut ws) = make_workspace() else {
        return;
    };
    let unique = "transient_lsp_token_never_parsed_9f8e7d6c";
    // After a syntax error (`class {`), the trailing token is lexed as an `Ident` token
    // (seen by `extract_file_deps`) without being parsed as a valid declaration/reference AST node.
    ws.set_file("Broken.java", format!("class Broken {{}} 123 {unique}"));
    assert!(
        ristretto_compiler::Symbol::lookup(unique).is_none(),
        "extract_file_deps must not intern transient identifier tokens into the global Symbol table"
    );
}

#[test]
fn workspace_multi_module_waves_bridges_and_anon_overrides() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let mem = MemoryFileSystem::new();
    mem.set_text(
        "mods/mod.a/wild/Extra.java",
        "package wild; public class Extra {}\n",
    );
    mem.set_text(
        "mods/mod.a/ext/Hidden.java",
        "package ext; public class Hidden {}\n",
    );
    let opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        module_source_path: vec!["mods".into()],
        ..CompilerOptions::default()
    };
    let mut ws = Workspace::new(opts, Arc::new(mem)).expect("workspace");
    ws.set_file(
        "mods/mod.a/module-info.java",
        "module mod.a {\n    exports a to mod.b;\n    exports ext;\n    opens a to mod.b;\n    uses a.Svc;\n    provides a.Svc with a.SvcImpl;\n}\n",
    );
    ws.set_file(
        "mods/mod.a/a/Svc.java",
        "package a;\nimport wild.*;\n@interface InnerA { int[] value(); }\n@interface OuterA { InnerA value(); }\n@OuterA(@InnerA({1, 2}))\npublic interface Svc { Object get(); }\n",
    );
    ws.set_file(
        "mods/mod.a/a/SvcImpl.java",
        "package a;\npublic class SvcImpl implements Svc {\n    public String get() { return \"ok\"; }\n    public class SubInner {}\n}\n",
    );
    for i in 0..14 {
        ws.set_file(
            format!("mods/mod.a/a/Extra{i}.java"),
            format!("package a; public class Extra{i} {{}}\n"),
        );
    }
    ws.set_file(
        "mods/mod.b/module-info.java",
        "module mod.b { requires mod.a; }\n",
    );
    ws.set_file(
        "mods/mod.b/b/Use.java",
        "package b;\nimport a.SvcImpl;\npublic class Use {\n    Object run(SvcImpl outer) {\n        class Local { int v = 1; }\n        SvcImpl.SubInner anon = outer.new SubInner() { int k = 2; };\n        return new Local().v + anon.toString().length();\n    }\n}\n",
    );
    // Cyclic modules exercise the cycle-breaking branch in wave scheduling.
    ws.set_file(
        "mods/mod.c/module-info.java",
        "module mod.c { requires mod.d; }\n",
    );
    ws.set_file("mods/mod.c/c/C.java", "package c; public class C {}\n");
    ws.set_file(
        "mods/mod.d/module-info.java",
        "module mod.d { requires mod.c; }\n",
    );
    ws.set_file("mods/mod.d/d/D.java", "package d; public class D {}\n");

    let snap = ws.analysis();
    let use_id = snap
        .file_id(Path::new("mods/mod.b/b/Use.java"))
        .expect("Use id");
    assert_ne!(
        snap.semantic_tokens(use_id),
        [] as [ristretto_compiler::SemanticToken; 0]
    );

    // Also trigger `apply_anon_super_overrides` in a single-module workspace.
    let Some(mut single_ws) = make_workspace() else {
        return;
    };
    single_ws.set_file(
        "Outer.java",
        "public class Outer {\n    public class Inner {}\n    Inner make(Outer o) { return o.new Inner() { int x = 1; }; }\n}\n",
    );
    assert_eq!(single_ws.analysis().all_diagnostics(), []);
}
