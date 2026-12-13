//! Java 25 compatibility regressions.
use super::{file_options, main_body, run};
use crate::harness::{
    assert_both_reject, assert_both_reject_multi, assert_compiles_ok, shared_classpath,
};
use ristretto_compiler::{
    Compiler, CompilerOptions, Error, MemoryFileSystem, SourceUnit, SourceVersion, TextSize,
    Workspace,
};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

fn reject(src: &str) {
    assert_both_reject(src, "Main.java", src);
}

#[test]
fn enum_overload() {
    run(
        "enum E { A(2), B(3L); E(long n){System.out.print(1);} E(int n){System.out.print(2);} }
    class Main {public static void main(String[] a){System.out.print(E.A);}}",
        "21A",
    );
    run(
        "enum E { A, B(1,2); E(int... xs){ System.out.print(xs.length); } }
        class Main { public static void main(String[] args){ System.out.print(E.B); } }",
        "02B",
    );
}

#[test]
fn qualified_enum_label() {
    run(
        "enum E { A,B }
         class Main {
             static int f(Object o){return switch(o){case E.A -> 1; default -> 2;};}
             public static void main(String[] a){System.out.print(f(E.A)); System.out.print(f(E.B));}
         }",
        "12",
    );
}

#[test]
fn local_record() {
    run(
        "class Main {void f(){record R(int x){} System.out.print(new R(1).x());}
    public static void main(String[] a){new Main().f();}}",
        "1",
    );
}

#[test]
fn local_enum() {
    main_body(
        "enum E { A,B } System.out.print(E.A);System.out.print(E.B.ordinal());",
        "A1",
    );
}

#[test]
fn sibling_captures() {
    main_body(
        "int v=5;
         class L {int get(){return v;}}
         class N {int get(){return new L().get();}}
         System.out.print(new N().get());
         System.out.print(new Object(){int get(){return new L().get();}}.get());",
        "55",
    );
}

#[test]
fn iterable_bound() {
    run(
        "class Main {
             static <T extends Iterable<Integer>> void f(T xs){for(long x:xs)System.out.print(x);}
             public static void main(String[] a){f(java.util.List.of(1,2));}
         }",
        "12",
    );
}

#[test]
fn enclosing_instance() {
    reject("class Main { class Inner {} public static void main(String[] a){new Inner();} }");
    reject("class Main { static class Inner {} void f(){new Main().new Inner();} }");
    assert_compiles_ok(&[(
        "Main.java",
        "class Main {class Inner {} static void f(){new Main().new Inner();} }",
    )]);
}

#[test]
fn type_visibility() {
    for client in [
        "class Main {void g(){p.Secret.f();}}",
        "import p.Secret; class Main {Secret s;}",
        "class Main {p.Owner.Hidden h;}",
        "import p.Owner.Hidden; class Main {Hidden h;}",
        "import p.Secret.*; class Main {}",
        "class Main {void f(p.Owner o){o.new PrivateInner();}}",
    ] {
        assert_both_reject_multi(
            "type visibility",
            &[
                (
                    "p/Owner.java",
                    "package p; class Secret {public static void f(){}} public class Owner {private static class Hidden {} private class PrivateInner { public PrivateInner() {} }}",
                ),
                ("Main.java", client),
            ],
            SourceVersion::Java25,
            None,
        );
    }
}

#[test]
fn pattern_fallthrough() {
    main_body(
        r#"Object o="abc";switch(o){case String s:System.out.print("s");case Integer _:System.out.print("i");default:System.out.print("d");}"#,
        "sid",
    );
}

#[test]
fn primitive_preview_requires_opt_in() {
    for (ty, label) in [
        ("boolean", "true"),
        ("long", "1L"),
        ("double", "1.0"),
        ("float", "1f"),
    ] {
        reject(&format!(
            "class Main {{int f({ty} x){{return switch(x){{case {label} -> 1;default -> 0;}};}}}}"
        ));
    }
}

#[test]
fn missing_enum_constructor() {
    for constant in ["A", "A()"] {
        reject(&format!("enum Main {{ {constant}; Main(int n){{}} }}"));
    }
}

#[test]
fn explicit_enum_allocation() {
    reject("enum Main {A; static Main make(){return new Main();}}");
}

#[test]
fn qualified_generic_inner() {
    run(
        r#"class Main {class X<T>{T val; X(T v){val=v;}} public static void main(String[] a){String s = new Main().new X<String>("hi").val;System.out.print(s);}}"#,
        "hi",
    );
    reject("class Main {class X<T>{X(T v){}} void f(){this.new X<String>(42);}}");
    reject("class Main {class X<T extends Number>{} void f(){this.new X<String>();}}");
}

#[test]
fn implicit_constructor_visibility() {
    assert_compiles_ok(&[
        (
            "p/Base.java",
            "package p; public class Base {protected static class N {}}",
        ),
        (
            "Child.java",
            "class Child extends p.Base {static class Sub extends N {}}",
        ),
    ]);
    run(
        "class Main {private static class Holder {} public static void main(String[] a)throws Exception{System.out.print(java.lang.reflect.Modifier.isPrivate(Holder.class.getDeclaredConstructor().getModifiers()));}}",
        "true",
    );
}

#[test]
fn pattern_group_scope() {
    main_body(
        "Object o=42;switch(o){case String s:System.out.print(s);break;case Integer s:System.out.print(s);break;default:break;}",
        "42",
    );
    reject(
        "class Main {void f(Object o){switch(o){case String s:break;default:System.out.print(s);}}}",
    );
    main_body(
        "Object o=42; switch(o){case String s:int n=1; break; case Integer i:n=i;System.out.print(n); break;default:break;}",
        "42",
    );
}

#[test]
fn throw_arm() {
    reject(r#"class Main {void f(int i){switch(i){default -> throw "boom";}}}"#);
}

#[test]
fn generic_record_pattern() {
    run(
        r#"record Box<T>(T value){} class Main {public static void main(String[] a){Box<String> b=new Box<>("abc");if(b instanceof Box(var s))System.out.print(s.length());}}"#,
        "3",
    );
    run(
        r#"interface Source<T> {}
        record Box<T>(T value) implements Source<T> {}
        class Main {
            public static void main(String[] args){
                Source<String> box=new Box<>("abc");
                switch(box){case Box(var s) -> System.out.print(s.length()); default -> {}}
            }
        }"#,
        "3",
    );
}

#[test]
fn compact_varargs() {
    run(
        r#"record R(String... xs){R{}} class Main {public static void main(String[] a){System.out.print(new R("abc").xs()[0]);}}"#,
        "abc",
    );
}

#[test]
fn record_canonical() {
    reject("record Main(int x){Main(int n){this.x=n;}}");
    reject("public record Main(int x){ Main {} }");
    reject("public record Main(int x){ Main(int x){this.x=x;} }");
}

#[test]
fn record_accessor() {
    for decl in [
        r#"public String x(){return "hi";}"#,
        "int x(){return x;}",
        "public static int x(){return 1;}",
    ] {
        reject(&format!("record Main(int x){{{decl}}}"));
    }
}

#[test]
fn record_fields() {
    reject("record Main(String x){int y;}");
    assert_compiles_ok(&[("Main.java", "record Main(String x){static int y;}")]);
}

#[test]
fn anonymous_diamond() {
    assert_both_reject_multi(
        "diamond",
        &[(
            "Main.java",
            "class Main {Object x=new java.util.ArrayList<>(){};}",
        )],
        SourceVersion::Java8,
        Some(SourceVersion::Java8),
    );
}

#[test]
fn initializer_completion() {
    for block in ["static {throw new RuntimeException();}", "{while(true){}}"] {
        reject(&format!("class Main {{{block}}}"));
    }
}

#[test]
fn literal_underflow() {
    for n in ["1e-500", "1e-50f", "0x1p-2000", "0x1p-200f", "0x1p-1075"] {
        reject(&format!("class Main {{double x={n};}}"));
    }
    assert_compiles_ok(&[(
        "Main.java",
        "class Main {double[] x={0e-500,0x0p-500f,1.4e-45f,4.9e-324,
                    0x1.8p-1075,0x1p-1074,0x1p-149f,7.006492321624086e-46f};}",
    )]);
}

#[test]
fn processor_modules() {
    for args in [
        vec!["--processor-module-path", "processors.jar"],
        vec!["--processor-module-path=processors.jar"],
    ] {
        assert!(
            CompilerOptions::parse_javac_args(&args)
                .expect("processor options")
                .requires_jvm_plugins_or_processors()
        );
    }
}

#[test]
fn source_target_equals() {
    let opts =
        CompilerOptions::parse_javac_args(&["--source=17", "--target=17"]).expect("versions");
    assert_eq!(opts.source_version, SourceVersion::Java17);
    assert_eq!(opts.target_version.0, SourceVersion::Java17);
    assert!(CompilerOptions::parse_javac_args(&["--source=17", "--release=17"]).is_err());
}

#[test]
fn nonexistent_export() {
    assert_both_reject(
        "exports",
        "module-info.java",
        "module bad {exports missing;}",
    );
}

fn write(root: &Path, name: &str, src: &str) -> PathBuf {
    let path = root.join(name);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(&path, src).expect("write source");
    path
}

fn library(root: &Path) -> Option<PathBuf> {
    let classes = assert_compiles_ok(&[("p/A.java", "package p; public class A {}")])?;
    let jar = root.join("lib-1.jar");
    let mut z = zip::ZipWriter::new(fs::File::create(&jar).expect("jar"));
    for (name, bytes) in [
        (
            "META-INF/MANIFEST.MF",
            b"Manifest-Version: 1.0\r\nAutomatic-Module-Name: sample.library\r\n\r\n".as_slice(),
        ),
        ("p/A.class", &classes["p.A"]),
    ] {
        z.start_file(name, zip::write::SimpleFileOptions::default())
            .expect("entry");
        z.write_all(bytes).expect("data");
    }
    z.finish().expect("finish");
    Some(jar)
}

#[test]
fn explicit_import() {
    let tmp = tempfile::tempdir().expect("dir");
    let root = tmp.path();
    let Some(jar) = library(root) else { return };
    write(root, "pkg/A.java", "package pkg; broken");
    write(
        root,
        "Use.java",
        "package pkg; import p.A; class Use {A a;}",
    );
    let out = Compiler::new(CompilerOptions {
        class_path: vec![jar],
        source_path: vec![root.to_owned()],
        ..file_options(root)
    })
    .expect("compiler")
    .compile_files()
    .expect("explicit import");
    assert_eq!(out.classes.len(), 1);
}

#[test]
fn memory_dependencies() {
    let Some(cp) = shared_classpath() else { return };
    let vfs = Arc::new(MemoryFileSystem::new());
    vfs.set_text("src/dep/Other.java", "package dep; public class Other {}");
    for generate in [true, false] {
        let compiler = Compiler::with_classpath(
            CompilerOptions {
                source_path: vec!["src".into()],
                implicit_class_generation: generate,
                ..CompilerOptions::default()
            },
            cp.clone(),
        )
        .with_vfs(vfs.clone());
        let out = compiler
            .compile_sources(&[SourceUnit::new(
                "Main.java",
                "import dep.Other; class Main {Other x;}",
            )])
            .expect("in memory");
        assert!(out.classes.contains_key("Main"));
        assert_eq!(out.classes.contains_key("dep.Other"), generate);
    }
}

#[test]
fn wildcard_jars() {
    let tmp = tempfile::tempdir().expect("dir");
    let root = tmp.path();
    let Some(_) = library(root) else { return };
    Compiler::new(CompilerOptions {
        class_path: vec![root.join("*")],
        ..file_options(root)
    })
    .expect("compiler")
    .compile_sources(&[SourceUnit::new("Use.java", "class Use {p.A a;}")])
    .expect("wildcard");
}

#[test]
fn module_source_dependencies() {
    let Some(cp) = shared_classpath() else { return };
    let tmp = tempfile::tempdir().expect("dir");
    let root = tmp.path();
    write(
        root,
        "m.one/module-info.java",
        "module m.one {exports p; exports q;}",
    );
    write(
        root,
        "m.one/q/Unused.java",
        "package q; public class Unused {}",
    );
    write(root, "unrelated/module-info.java", "broken");
    write(root, "m.one/p/A.java", "package p; public class A {}");
    write(
        root,
        "m.two/module-info.java",
        "module m.two {requires m.one;}",
    );
    let src = write(
        root,
        "m.two/test/B.java",
        "package test; import p.A; public class B {A a;}",
    );
    let out = root.join("out");
    Compiler::with_classpath(
        CompilerOptions {
            module_source_path: vec![root.to_owned()],
            output_dir: Some(out.clone()),
            ..CompilerOptions::default()
        },
        cp,
    )
    .compile_paths(&[src])
    .expect("source modules");
    for file in [
        "m.one/module-info.class",
        "m.two/module-info.class",
        "m.one/p/A.class",
        "m.two/test/B.class",
    ] {
        assert!(out.join(file).is_file(), "{file}");
    }
    assert!(!out.join("m.one/q/Unused.class").exists());
}

#[test]
fn private_packages_per_module() {
    let Some(cp) = shared_classpath() else { return };
    let tmp = tempfile::tempdir().expect("dir");
    let root = tmp.path();
    let mut paths = vec![];
    for name in ["one", "two"] {
        paths.push(write(
            root,
            &format!("{name}/module-info.java"),
            &format!("module {name} {{}}"),
        ));
        paths.push(write(
            root,
            &format!("{name}/internal/X.java"),
            &format!("package internal; class X {{int {name}; int get(X x){{return x.{name};}}}}"),
        ));
    }
    let out = root.join("out");
    Compiler::with_classpath(
        CompilerOptions {
            module_source_path: vec![root.to_owned()],
            output_dir: Some(out.clone()),
            ..CompilerOptions::default()
        },
        cp,
    )
    .compile_paths(&paths)
    .expect("distinct types");
    for name in ["one", "two"] {
        let bytes = fs::read(out.join(name).join("internal/X.class")).expect("class");
        assert!(bytes.windows(name.len()).any(|w| w == name.as_bytes()));
    }
}

#[test]
fn resolved_modules() {
    let Some(classes) = assert_compiles_ok(&[
        ("module-info.java", "module m.one {exports p;}"),
        ("p/A.java", "package p; public class A {}"),
    ]) else {
        return;
    };
    let tmp = tempfile::tempdir().expect("dir");
    let root = tmp.path();
    let m = root.join("mods/m.one");
    fs::create_dir_all(m.join("p")).expect("module");
    fs::write(m.join("module-info.class"), &classes["module-info"]).expect("descriptor");
    fs::write(m.join("p/A.class"), &classes["p.A"]).expect("class");
    for add in [false, true] {
        let opts = CompilerOptions {
            module_path: vec![root.join("mods")],
            add_modules: if add { vec!["m.one".into()] } else { vec![] },
            ..file_options(root)
        };
        let result = Compiler::new(opts)
            .expect("compiler")
            .compile_sources(&[SourceUnit::new("Use.java", "import p.A; class Use {A a;}")]);
        if add {
            result.expect("resolved");
        } else {
            assert!(matches!(result, Err(Error::CompilationFailed { .. })));
        }
    }
}

#[test]
fn manifest_module_name() {
    let tmp = tempfile::tempdir().expect("dir");
    let root = tmp.path();
    let Some(jar) = library(root) else { return };
    Compiler::new(CompilerOptions {
        module_path: vec![jar],
        ..file_options(root)
    })
    .expect("compiler")
    .compile_sources(&[
        SourceUnit::new(
            "module-info.java",
            "module use.lib {requires sample.library;}",
        ),
        SourceUnit::new("test/Use.java", "package test; class Use {p.A a;}"),
    ])
    .expect("manifest module");
}

fn offset(s: &str, name: &str) -> TextSize {
    TextSize::try_from(s.find(name).expect("name")).expect("offset")
}

#[test]
fn declaration_references() {
    let Some(cp) = shared_classpath() else { return };
    let mut ws = Workspace::with_classpath(CompilerOptions::default(), cp);
    let src = "class Main {int field; int run(int param){int value=param;return field+value;} int f(){return run(2);}}";
    ws.set_file("Main.java", src);
    let a = ws.analysis();
    let id = a.file_id(Path::new("Main.java")).expect("id");
    for name in ["value", "param", "field", "run"] {
        let refs = a.references(id, offset(src, name));
        assert_eq!(refs.len(), 2, "{name} {refs:?}");
        assert_eq!(
            refs,
            a.references(
                id,
                TextSize::try_from(src.rfind(name).expect("use")).expect("pos")
            )
        );
    }
}

#[test]
fn resource_expressions() {
    let Some(cp) = shared_classpath() else { return };
    let mut ws = Workspace::with_classpath(CompilerOptions::default(), cp);
    let src = "class Main {AutoCloseable open(){return null;} void f(AutoCloseable other)throws Exception{try(var r=open();other){}}}";
    ws.set_file("Main.java", src);
    let a = ws.analysis();
    let id = a.file_id(Path::new("Main.java")).expect("id");
    for name in ["open", "other"] {
        let pos = TextSize::try_from(src.rfind(name).expect("use")).expect("pos");
        assert!(
            a.definition_at(id, pos)
                .expect("definition")
                .range
                .contains(offset(src, name))
        );
        assert_eq!(
            a.type_at(id, pos).expect("type").to_string(),
            "java.lang.AutoCloseable"
        );
        assert!(a.hover_at(id, pos).is_some());
        assert_eq!(a.references(id, pos).len(), 2);
    }
}

#[test]
fn private_bound_references() {
    run(
        r#"import java.util.function.Supplier;
        interface I {
            private String value() { return "I"; }
            default Supplier<String> method() { return this::value; }
        }
        class Main implements I {
            static class Nested { private String value() { return "N"; } }
            public static void main(String[] args) {
                Supplier<String> ref = new Nested()::value;
                System.out.print(ref.get());
                System.out.print(new Main().method().get());
            }
        }"#,
        "NI",
    );
}

#[test]
fn local_constructor_reference() {
    main_body(
        "int n=args.length+3;
        class B { int f(){return n;} }
        java.util.function.Supplier<B> factory=B::new;
        System.out.print(factory.get().f());",
        "3",
    );
}

#[test]
fn inherited_local_capture() {
    main_body(
        "int n=args.length+3;
        class B { int f(){return n;} }
        class C extends B {}
        class D extends C {}
        System.out.print(new C().f()); System.out.print(new D().f());",
        "33",
    );
}

#[test]
fn static_nesting_boundary() {
    for read in ["x", "f()"] {
        reject(&format!(
            "class T {{ int x; int f(){{return x;}} static class S {{ class Inner {{int get(){{return {read};}}}} }} }}"
        ));
        reject(&format!(
            "class T {{ int x; int f(){{return x;}} static class S {{ int get(){{return {read};}} }} }}"
        ));
    }
    assert_compiles_ok(&[(
        "T.java",
        "class T { static int x; static class S {int n; class Inner { int get(){return n+x;} }} }",
    )]);
}

#[test]
fn invalid_field_modifiers() {
    for src in [
        "class T {final volatile int x=1;}",
        "interface T {volatile int x=1;}",
        "interface T {private int x=1;}",
        "class T {public private int x;}",
        "class T {synchronized int x;}",
    ] {
        reject(src);
    }
}

#[test]
fn diamond_receiver_primitive_result() {
    main_body(
        "System.out.println(new java.util.ArrayList<>().size());",
        "0",
    );
}

#[test]
fn array_clone_method_references() {
    main_body(
        "int[] a={4}; java.util.function.Function<int[],int[]> f=int[]::clone;
        java.util.function.Supplier<int[]> g=a::clone;
        int[] b=f.apply(a); int[] c=g.get(); a[0]=9;
        System.out.print(b[0]+c[0]);",
        "8",
    );
}

#[test]
fn polymorphic_null_descriptor() {
    run("import java.lang.invoke.*; class Main {public static void main(String[] a) throws Throwable {
        MethodHandle mh=MethodHandles.identity(Void.class);
        System.out.print((Void)mh.invokeExact(null)==null);
    }}", "true");
}

#[test]
fn polymorphic_call_context() {
    for stmt in ["String s=mh.invokeExact();", "take(mh.invokeExact());"] {
        reject(&format!(
            "class T {{ void take(String s){{}} void f(java.lang.invoke.MethodHandle mh) throws Throwable {{ {stmt} }} }}"
        ));
    }
    run(
        r#"import java.lang.invoke.*; class Main {public static void main(String[] a) throws Throwable {
        MethodHandle mh=MethodHandles.constant(String.class,"ok");
        String s=(String)mh.invokeExact();
        System.out.print(s);
        MethodHandles.empty(MethodType.methodType(void.class)).invokeExact();
    }}"#,
        "ok",
    );
}

#[test]
fn pattern_after_loop() {
    for stmt in [
        "while (!(x instanceof String s)) {throw new Error();}",
        "for (;!(x instanceof String s);) {throw new Error();}",
        "do {int i=0;} while (!(x instanceof String s));",
        "while (!(x instanceof String s)) {while(true){break;} throw new Error();}",
    ] {
        main_body(
            &format!(r#"Object x="abc"; {stmt} System.out.print(s.length());"#),
            "3",
        );
    }
    reject("class T {int f(Object x){while(!(x instanceof String s)){break;} return s.length();}}");
}

#[test]
fn initializer_simple_names() {
    for fields in [
        "int x=x;",
        "static int x=y; static int y=5;",
        "int x=y,y=1;",
        "{int t=y;} int y;",
        "static {int t=y;} static int y;",
    ] {
        reject(&format!("class T {{ {fields} }}"));
    }
    assert_compiles_ok(&[(
        "T.java",
        "class T { int x=this.y; {y=2;} int y; static int a=T.b; static int b; }",
    )]);
}

#[test]
fn static_type_parameter_scope() {
    for member in [
        "static T value;",
        "static T get(T x){return x;}",
        "static void f(){T v=null;}",
        "static { T x=null; }",
    ] {
        reject(&format!("class Box<T> {{ {member} }}"));
    }
    assert_compiles_ok(&[(
        "Box.java",
        "class Box<T> {static <T> T get(T x){return x;} T v;}",
    )]);
}

#[test]
fn parameterized_name_clash() {
    reject(
        "import java.util.*; class S {void m(List<String> v){}} class T extends S {void m(List<Integer> v){}}",
    );
    assert_compiles_ok(&[(
        "T.java",
        "import java.util.*; class S<T> {void m(List<T> v){}} class T extends S<String> {void m(List<String> v){}} class U extends S<String>{void m(List v){}}",
    )]);
}

#[test]
fn inherited_interface_instantiations() {
    reject(
        "interface A<T>{} interface B extends A<Integer>{} interface C extends A<String>{} class D implements B,C{}",
    );
    assert_compiles_ok(&[(
        "T.java",
        "interface A<T>{} interface B<X> extends A<X>{} interface C extends A<String>{} class T implements B<String>,C{}",
    )]);
}

#[test]
fn unrelated_default_and_abstract() {
    let interfaces = "interface I {int f();} interface J {default int f(){return 2;}}";
    reject(&format!("{interfaces} class T implements I,J {{}}"));
    assert_compiles_ok(&[(
        "T.java",
        &format!("{interfaces} class T implements I,J {{public int f(){{return 1;}}}}"),
    )]);
}

#[test]
fn object_method_default() {
    reject("interface T {default String toString(){return null;}}");
    assert_compiles_ok(&[("T.java", "interface T {int hashCode();}")]);
}

#[test]
fn instance_qualified_static_interface_call() {
    reject("interface I {static void f(){}} class T implements I {void g(){((I)this).f();}}");
    assert_compiles_ok(&[(
        "T.java",
        "interface I {static void f(){}} class T {static void h(){} void g(){I.f(); this.h();}}",
    )]);
}

#[test]
fn generic_exception() {
    reject("class T<X> extends Exception {}");
    reject("class S extends RuntimeException {} class T<X> extends S {}");
}

#[test]
fn explicit_record_superclass() {
    reject(
        "class T extends Record {public boolean equals(Object x){return false;} public int hashCode(){return 0;} public String toString(){return null;}}",
    );
    assert_compiles_ok(&[("T.java", "record T(int x) {}")]);
}

#[test]
fn direct_long_float_promotion() {
    main_body(
        "long x=4611686293305294849L; System.out.print(x+0.0f==4611686293305294849L+0.0f);",
        "true",
    );
}

#[test]
fn folded_decimal_strings() {
    main_body(
        r#"System.out.print("" + 3201572.25f + "," + 2000000.25f);"#,
        "3201572.2,2000000.2",
    );
}

#[test]
fn folded_subnormal_strings() {
    main_body(
        r#"System.out.print("" + 3.0E-45f + "," + 4.2E-45f + "," + 1.0E-323);"#,
        "2.8E-45,4.2E-45,9.9E-324",
    );
}

#[test]
fn equals_form_paths() {
    let opts =
        CompilerOptions::parse_javac_args(&["--processor-path=.", "--module-source-path=src"])
            .expect("inline paths");
    assert_eq!(opts.processor_path, [PathBuf::from(".")]);
    assert_eq!(opts.module_source_path, [PathBuf::from("src")]);
}

#[test]
fn manifest_dependencies() {
    let tmp = tempfile::tempdir().expect("dir");
    let root = tmp.path();
    let Some(_) = library(root) else { return };
    let first = root.join("first path/p");
    fs::create_dir_all(&first).expect("class directory");
    let classes =
        assert_compiles_ok(&[("p/A.java", "package p; public class A { public int n; }")])
            .expect("first definition");
    fs::write(first.join("A.class"), &classes["p.A"]).expect("class");
    for (name, cp) in [
        ("app.jar", "middle.jar"),
        ("middle.jar", "app.jar first%20path/ lib-\r\n 1.jar"),
    ] {
        let mut zip = zip::ZipWriter::new(fs::File::create(root.join(name)).expect("jar"));
        zip.start_file(
            "META-INF/MANIFEST.MF",
            zip::write::SimpleFileOptions::default(),
        )
        .expect("manifest");
        write!(zip, "Manifest-Version: 1.0\r\nClass-Path: {cp}\r\n\r\n").expect("write");
        zip.finish().expect("finish");
    }
    Compiler::new(CompilerOptions {
        class_path: vec![root.join("app.jar")],
        ..file_options(root)
    })
    .expect("compiler")
    .compile_sources(&[SourceUnit::new(
        "Use.java",
        "class Use { int f(p.A a){return a.n;} }",
    )])
    .expect("manifest class path in order");
    fs::remove_file(first.join("A.class")).expect("remove first class");
    Compiler::new(CompilerOptions {
        class_path: vec![root.join("app.jar")],
        ..file_options(root)
    })
    .expect("compiler")
    .compile_sources(&[SourceUnit::new("Use.java", "class Use { p.A a; }")])
    .expect("transitive manifest archive");
}

fn implicit_sources(src: &str, deps: &[(&str, &str)], expected: &str) {
    let Some(cp) = shared_classpath() else { return };
    let tmp = tempfile::tempdir().expect("dir");
    let root = tmp.path();
    for &(name, content) in deps {
        write(root, name, content);
    }
    let main = write(root, "Use.java", src);
    let out = Compiler::with_classpath(
        CompilerOptions {
            source_path: vec![root.to_owned()],
            ..file_options(root)
        },
        cp,
    )
    .compile_paths(&[main])
    .expect("discover dependencies");
    assert!(
        out.classes.contains_key(expected),
        "{:?}",
        out.classes.keys()
    );
}

#[test]
fn implicit_method_reference() {
    implicit_sources(
        "class Use { java.util.function.Supplier<Integer> f=X::m; }",
        &[("X.java", "class X {static Integer m(){return 1;}}")],
        "X",
    );
}

#[test]
fn implicit_nested_import() {
    let dep = [(
        "p/A.java",
        "package p; public class A {public static class B {public static class C{}}}",
    )];
    implicit_sources("import p.A.*; class Use {B b;}", &dep, "p.A");
    implicit_sources("import p.A.B.C; class Use {C c;}", &dep, "p.A");
}

#[test]
fn implicit_annotation_values() {
    let deps = [
        ("A.java", "@interface A {int[] value();}"),
        ("B.java", "class B {static final int X=1;}"),
        ("C.java", "@interface C {A value();}"),
    ];
    implicit_sources("@A(B.X) class Use {}", &deps, "B");
    implicit_sources("@C(@A({B.X})) class Use {}", &deps, "B");
}

#[test]
fn shadowed_wildcard_source() {
    for main in [
        "import p.*; class Use {class A{} A a;}",
        "import p.*; class Use<A> {A a;}",
        "import p.*; class Use {<A> A f(A a){return a;}}",
        "import p.*; class Use {void m(){class A{} A a;}}",
    ] {
        implicit_sources(
            main,
            &[("A.java", "broken"), ("p/A.java", "package p; broken")],
            "Use",
        );
    }
    implicit_sources(
        "import p.*; class Use {A a;}",
        &[("A.java", "class A {}"), ("p/A.java", "package p; broken")],
        "A",
    );
}

#[test]
fn module_root_relative_arguments() {
    let Some(cp) = shared_classpath() else { return };
    let tmp = tempfile::tempdir_in(".").expect("dir");
    let root = tmp.path().canonicalize().expect("absolute");
    let relative = Path::new(tmp.path().file_name().expect("dir name"));
    let mut paths = vec![];
    for m in ["one", "two"] {
        paths.push(write(
            relative,
            &format!("{m}/module-info.java"),
            &format!("module {m} {{}}"),
        ));
        paths.push(write(
            relative,
            &format!("{m}/p/A.java"),
            "package p; class A {}",
        ));
    }
    for fast in [false, true] {
        let out = root.join(if fast { "fast" } else { "regular" });
        let compiler = Compiler::with_classpath(
            CompilerOptions {
                module_source_path: if fast {
                    vec![root.clone(), relative.to_owned()]
                } else {
                    vec![root.clone()]
                },
                source_files: paths.clone(),
                output_dir: Some(out.clone()),
                ..CompilerOptions::default()
            },
            cp.clone(),
        );
        if fast {
            compiler.compile_files_fast_exit().expect("fast");
        } else {
            compiler.compile_files().expect("full");
        }
        for m in ["one", "two"] {
            assert!(out.join(m).join("module-info.class").is_file());
            assert!(out.join(m).join("p/A.class").is_file());
        }
        assert!(!out.join("module-info.class").exists());
    }
}

#[test]
fn invalid_module_ownership() {
    let Some(cp) = shared_classpath() else { return };
    let tmp = tempfile::tempdir().expect("dir");
    let root = tmp.path();
    let compiler = Compiler::with_classpath(
        CompilerOptions {
            module_source_path: vec![root.join("src")],
            output_dir: Some(root.join("out")),
            ..CompilerOptions::default()
        },
        cp,
    );
    for path in ["src/a/pkg/A.java", "other/a/pkg/A.java"] {
        let src = write(root, path, "package pkg; class A {}");
        assert!(
            matches!(
                compiler.compile_paths(&[src]),
                Err(Error::CompilationFailed { .. })
            ),
            "{path}"
        );
    }
    let descriptor = write(root, "src/a/module-info.java", "module b {}");
    assert!(compiler.compile_paths(&[descriptor]).is_err());
}

#[test]
fn unnamed_package_in_module() {
    let Some(cp) = shared_classpath() else { return };
    let tmp = tempfile::tempdir().expect("dir");
    let root = tmp.path();
    let inputs = [
        write(root, "m/module-info.java", "module m {}"),
        write(root, "m/A.java", "public class A {}"),
    ];
    let compiler = Compiler::with_classpath(
        CompilerOptions {
            module_source_path: vec![root.to_owned()],
            output_dir: Some(root.join("out")),
            ..CompilerOptions::default()
        },
        cp,
    );
    assert!(
        matches!(compiler.compile_paths(&inputs),Err(Error::CompilationFailed{rendered,..}) if rendered.contains("unnamed package"))
    );
}

#[test]
fn platform_package() {
    crate::harness::assert_compiles_with_version(
        &[("T.java", "package java.lang; class T {}")],
        SourceVersion::Java8,
    );
    reject("package java.lang; class T {}");
    assert_both_reject_multi(
        "java.base",
        &[
            ("module-info.java", "module m {}"),
            ("java/lang/T.java", "package java.lang; class T {}"),
        ],
        SourceVersion::Java25,
        None,
    );
}

#[test]
fn indirect_constructor_captures() {
    for body in [
        "class C {B make(){java.util.function.Supplier<B> f=B::new;return f.get();}} System.out.print(new C().make().f());",
        "java.util.function.Supplier<java.util.function.Supplier<B>> f=()->B::new;System.out.print(f.get().get().f());",
        "B b=new B(){};System.out.print(b.f());",
    ] {
        main_body(
            &format!("int n=args.length+7;class B {{int f(){{return n;}}}} {body}"),
            "7",
        );
    }
    main_body(
        "int n=args.length+7;class B {B(int x){System.out.print(x);} int f(){return n;}} class C extends B { C(int n){super(n);} C(){this(42);} } System.out.print(new C().f());",
        "427",
    );
    main_body(
        "long n=args.length+5; int j=args.length+1;class B {B(int...xs){System.out.print(n+j+xs.length);}} java.util.function.BiFunction<Integer,Integer,B> f=B::new;f.apply(2,3);",
        "8",
    );
    run(
        "class Main {int x=4;void go(int n){class L{int y;L(int y){this.y=y;} int v(){return x+n+y;}} java.util.function.IntFunction<L> f=L::new;System.out.print(f.apply(9).v());} public static void main(String[] args){new Main().go(6);}}",
        "19",
    );
}

#[test]
fn polymorphic_statement_expressions() {
    run("import java.lang.invoke.*;class Main{public static void main(String[] args)throws Throwable {
        MethodHandle mh=MethodHandles.empty(MethodType.methodType(void.class));
        int i=0;for(mh.invokeExact();i<1;mh.invokeExact()){i++;}System.out.print(i);}}","1");
}

#[test]
fn array_reference_parameters() {
    for declaration in [
        "Supplier<int[]> f=int[]::new;",
        "Function<String,int[]> f=int[]::new;",
        "Function<long[],int[]> f=int[]::clone;",
        "Supplier<int[]> f=int[]::clone;",
    ] {
        reject(&format!(
            "import java.util.function.*; class T {{ {declaration} }}"
        ));
    }
    main_body(
        "java.util.function.Function<Integer,int[]> f=int[]::new;System.out.print(f.apply(3).length);",
        "3",
    );
}

#[test]
fn initializer_and_generic_context() {
    reject("class T {java.util.function.Supplier<Integer> x=()->y; int y;}");
    reject("interface I { int x; }");
    reject("class A<T>{class X extends Exception {}}");
    assert_compiles_ok(&[("A.java", "class A<T>{static class X extends Exception {}}")]);
}

#[test]
fn inherited_method_conflicts() {
    reject(
        "import java.util.*; interface A {void f(List<Integer> x);} interface B {void f(List<String> x);} interface C extends A,B {}",
    );
    reject(
        "import java.util.*; class A {public void f(List<String> x){}} interface B {void f(List<Integer> x);} class C extends A implements B {}",
    );
    reject(
        "interface A{default int f(){return 1;}} interface B extends A{int f();} class C implements B{}",
    );
    assert_compiles_ok(&[(
        "T.java",
        "interface A{int f();} interface B extends A{default int f(){return 1;}} class T implements B{}",
    )]);
    assert_compiles_ok(&[(
        "T.java",
        "interface T {default Object clone(){return null;}}",
    )]);
    assert_compiles_ok(&[(
        "T.java",
        "class A {<T> T f(T x){return x;}} class T extends A {<U> U f(U x){return x;}}",
    )]);
}

#[test]
fn superclass_method_precedence() {
    for src in [
        "interface A {default int f(){return 1;}} abstract class B {public abstract int f();} class C extends B implements A{}",
        "class A {void f(){}} abstract class B extends A {abstract void f();} class C extends B {}",
        "interface A {void f();} class B {void f(){}} class C extends B implements A{}",
        "interface A {void f();} class B {protected void f(){}} class C extends B implements A{}",
    ] {
        reject(src);
    }
    assert_compiles_ok(&[(
        "T.java",
        "interface A {void f();} class B {public void f(){}} class T extends B implements A{}",
    )]);
}

#[test]
fn interface_array_factory() {
    run("interface I {static java.util.function.IntFunction<int[]> f(){return int[]::new;}}
        class Main {public static void main(String[] args){System.out.print(I.f().apply(5).length);}}","5");
}

#[test]
fn annotation_dependencies_outside_members() {
    let deps = [
        ("A.java", "@interface A {int value();}"),
        ("B.java", "class B {static final int X=1;}"),
    ];
    for src in [
        "@interface Use {int value() default B.X;}",
        "enum Use {@A(B.X) X}",
        "class Use { void f(){@A(B.X) int n=1;} }",
    ] {
        implicit_sources(src, &deps, "B");
    }
}
